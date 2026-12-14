from __future__ import annotations

import json
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any

from apps.dataviz_service.knowledge.postgres_registry import (
    PostgresKnowledgeRegistry,
    SemanticProjectionResult,
)
from apps.dataviz_service.knowledge.registry import (
    KnowledgeRegistry,
    RegistrationConflict,
)
from apps.dataviz_service.knowledge.rust_projection import resolve_sqlite_projection_plan
from core.contracts.knowledge import (
    SCHEMA_VERSION,
    KnowledgeAsset,
    MetricRegistryEntry,
    SemanticEntity,
)
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import SemanticModel

__all__ = [
    "SQLiteSemanticProjectionResult",
    "register_semantic_assets",
    "sync_semantic_model",
]


def _iso(value: datetime) -> str:
    return value.astimezone(UTC).isoformat()


@dataclass(frozen=True)
class SQLiteSemanticProjectionResult:

    ir_checksum: str
    semantic_asset: KnowledgeAsset
    tables: tuple[KnowledgeAsset, ...]
    columns: tuple[KnowledgeAsset, ...]
    metric_assets: tuple[KnowledgeAsset, ...]
    semantic_entities: tuple[SemanticEntity, ...]
    metric_entries: tuple[MetricRegistryEntry, ...]
    formula_node_paths: tuple[str, ...]
    dimension_node_paths: tuple[str, ...]


def _sqlite_semantic_entity(
    registry: KnowledgeRegistry,
    entity: SemanticEntity,
) -> SemanticEntity:
    conn = registry._conn
    conn.execute(
        """INSERT OR IGNORE INTO knowledge_semantic_entities(
               schema_version, entity_id, tenant_id, ir_version, node_path,
               entity_type, grain, created_at, created_by
           ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)""",
        (
            SCHEMA_VERSION,
            entity.entity_id,
            entity.tenant_id,
            entity.ir_version,
            entity.node_path,
            entity.entity_type.value,
            entity.grain,
            _iso(entity.created_at),
            entity.created_by,
        ),
    )
    row = conn.execute(
        """SELECT schema_version, entity_id, tenant_id, ir_version, node_path,
                  entity_type, grain, created_at, created_by
           FROM knowledge_semantic_entities
           WHERE tenant_id = ? AND ir_version = ? AND node_path = ?""",
        (entity.tenant_id, entity.ir_version, entity.node_path),
    ).fetchone()
    assert row is not None
    stored = SemanticEntity(
        schema_version=row[0],
        entity_id=row[1],
        tenant_id=row[2],
        ir_version=row[3],
        node_path=row[4],
        entity_type=row[5],
        grain=row[6],
        created_at=datetime.fromisoformat(row[7]),
        created_by=row[8],
    )
    if stored.model_dump(exclude={"entity_id", "created_at", "created_by"}) != entity.model_dump(
        exclude={"entity_id", "created_at", "created_by"}
    ):
        raise RegistrationConflict("semantic entity replay changed payload")
    return stored


def _sqlite_metric_entry(
    registry: KnowledgeRegistry,
    metric: MetricRegistryEntry,
) -> MetricRegistryEntry:
    conn = registry._conn
    conn.execute(
        """INSERT OR IGNORE INTO knowledge_metric_registry(
               schema_version, metric_id, tenant_id, asset_id, ir_version,
               node_path, metric_checksum, owner, certification, certified_by,
               certified_at, grain, default_filter_context, created_at, created_by
           ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)""",
        (
            SCHEMA_VERSION,
            metric.metric_id,
            metric.tenant_id,
            metric.asset_id,
            metric.ir_version,
            metric.node_path,
            metric.metric_checksum,
            metric.owner,
            metric.certification.value,
            metric.certified_by,
            None if metric.certified_at is None else _iso(metric.certified_at),
            metric.grain,
            None
            if metric.default_filter_context is None
            else json.dumps(metric.default_filter_context, sort_keys=True, separators=(",", ":")),
            _iso(metric.created_at),
            metric.created_by,
        ),
    )
    row = conn.execute(
        """SELECT schema_version, metric_id, tenant_id, asset_id, ir_version,
                  node_path, metric_checksum, owner, certification, certified_by,
                  certified_at, grain, default_filter_context, created_at, created_by
           FROM knowledge_metric_registry
           WHERE tenant_id = ? AND ir_version = ? AND node_path = ?""",
        (metric.tenant_id, metric.ir_version, metric.node_path),
    ).fetchone()
    assert row is not None
    stored = MetricRegistryEntry(
        schema_version=row[0],
        metric_id=row[1],
        tenant_id=row[2],
        asset_id=row[3],
        ir_version=row[4],
        node_path=row[5],
        metric_checksum=row[6],
        owner=row[7],
        certification=row[8],
        certified_by=row[9],
        certified_at=None if row[10] is None else datetime.fromisoformat(row[10]),
        grain=row[11],
        default_filter_context=None if row[12] is None else json.loads(row[12]),
        created_at=datetime.fromisoformat(row[13]),
        created_by=row[14],
    )
    if stored.model_dump(exclude={"metric_id", "created_at", "created_by"}) != metric.model_dump(
        exclude={"metric_id", "created_at", "created_by"}
    ):
        raise RegistrationConflict("metric registry replay changed payload")
    return stored


def _project_sqlite_semantic_model(
    registry: KnowledgeRegistry,
    *,
    model: SemanticModel,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    default_owner: str | None,
    expected_ir_version: str | None,
) -> SQLiteSemanticProjectionResult:
    owner = default_owner or created_by
    now = datetime.now(UTC)
    plan = resolve_sqlite_projection_plan(
        model=model,
        tenant_id=tenant_id,
        origin_kind=origin_kind,
        created_by=created_by,
        owner=owner,
        observed_at=now,
        expected_ir_version=expected_ir_version,
    )

    tables: list[KnowledgeAsset] = []
    columns: list[KnowledgeAsset] = []
    metric_assets: list[KnowledgeAsset] = []
    semantic_entities: list[SemanticEntity] = []
    metric_entries: list[MetricRegistryEntry] = []

    with registry._tx():
        semantic_asset = registry.register_semantic_model(
            model=model,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            ir_checksum=plan.ir_checksum,
        )
        if isinstance(semantic_asset, tuple):
            semantic_asset = semantic_asset[0]
        if semantic_asset.asset_id != plan.semantic_asset.asset_id:
            plan = resolve_sqlite_projection_plan(
                model=model,
                tenant_id=tenant_id,
                origin_kind=origin_kind,
                created_by=created_by,
                owner=owner,
                observed_at=now,
                expected_ir_version=expected_ir_version,
                semantic_asset_id_override=semantic_asset.asset_id,
            )

        for table in plan.tables:
            tables.append(registry.register_asset(table, actor=created_by))
        for column in plan.columns:
            columns.append(registry.register_asset(column, actor=created_by))
        for entity in plan.semantic_entities:
            semantic_entities.append(_sqlite_semantic_entity(registry, entity))
        for metric_asset, metric_entry in zip(plan.metric_assets, plan.metric_entries, strict=True):
            stored_metric_asset = registry.register_asset(metric_asset, actor=created_by)
            metric_assets.append(stored_metric_asset)
            resolved_entry = (
                metric_entry
                if stored_metric_asset.asset_id == metric_entry.asset_id
                else metric_entry.model_copy(update={"asset_id": stored_metric_asset.asset_id})
            )
            metric_entries.append(_sqlite_metric_entry(registry, resolved_entry))

    return SQLiteSemanticProjectionResult(
        ir_checksum=plan.ir_checksum,
        semantic_asset=semantic_asset,
        tables=tuple(tables),
        columns=tuple(columns),
        metric_assets=tuple(metric_assets),
        semantic_entities=tuple(semantic_entities),
        metric_entries=tuple(metric_entries),
        formula_node_paths=plan.formula_node_paths,
        dimension_node_paths=plan.dimension_node_paths,
    )


def register_semantic_assets(
    registry: KnowledgeRegistry | PostgresKnowledgeRegistry,
    *,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    semantic_model: SemanticModel | None = None,
    canonical_version_id: str | None = None,
    ir_version: str | None = None,
    default_owner: str | None = None,
) -> SQLiteSemanticProjectionResult | SemanticProjectionResult:
    if isinstance(registry, PostgresKnowledgeRegistry):
        if canonical_version_id is None:
            raise ValueError("canonical_version_id is required for PostgreSQL Knowledge sync")
        if semantic_model is not None:
            raise ValueError(
                "PostgreSQL Knowledge sync resolves SemanticModel from the durable canonical version"
            )
        result = registry.project_canonical_version(
            tenant_id=tenant_id,
            version_id=canonical_version_id,
            origin_kind=origin_kind,
            created_by=created_by,
            default_owner=default_owner,
        )
        if ir_version is not None and result.ir_checksum != ir_version:
            raise ValueError("ir_version does not match the durable canonical version checksum")
        return result

    if isinstance(registry, KnowledgeRegistry):
        if semantic_model is None:
            raise ValueError("semantic_model is required for SQLite Knowledge sync")
        if canonical_version_id is not None:
            raise ValueError("canonical_version_id is not supported by the legacy SQLite Knowledge schema")
        return _project_sqlite_semantic_model(
            registry,
            model=semantic_model,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            default_owner=default_owner,
            expected_ir_version=ir_version,
        )

    raise TypeError("registry must be KnowledgeRegistry or PostgresKnowledgeRegistry")


def sync_semantic_model(
    registry: KnowledgeRegistry | PostgresKnowledgeRegistry,
    **kwargs: Any,
) -> SQLiteSemanticProjectionResult | SemanticProjectionResult:
    return register_semantic_assets(registry, **kwargs)
