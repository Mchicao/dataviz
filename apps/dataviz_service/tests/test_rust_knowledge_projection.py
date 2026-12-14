from __future__ import annotations

import hashlib
import json
import logging
import os
import random
import sqlite3
import subprocess
import sys
import uuid
from collections.abc import Iterator, Mapping
from contextlib import contextmanager, nullcontext
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import Mock, patch

import pytest

from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge import rust_projection
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.registry import (
    KnowledgeRegistry,
    RegistrationConflict,
    canonical_semantic_checksum,
)
from apps.dataviz_service.storage import knowledge_sync
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.storage.knowledge_sync import (
    SQLiteSemanticProjectionResult,
    register_semantic_assets,
    sync_semantic_model,
)
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.knowledge import (
    MetricCertification,
    SemanticEntityType,
)
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Grain,
    Metric,
    Relationship,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = Path(
    os.environ.get("DATAVIZ_TEST_KNOWLEDGE_PROJECTION_BINARY", str(workspace_binary("dataviz-knowledge-projection")))
).resolve()

RAW_DAX = "VAR X = UNSUPPORTEDFUNCTION(Facts[Units])\nRETURN X"
EPOCH = datetime(2026, 11, 13, 1, 0, 0, tzinfo=UTC)


def _uuid5(*parts: str) -> str:
    return str(uuid.uuid5(uuid.NAMESPACE_URL, "\x1f".join(parts)))


def _node_sha256(payload: dict[str, Any]) -> str:
    blob = json.dumps(payload, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(blob.encode("utf-8")).hexdigest()


def _sqlite_sha256(model: SemanticModel) -> str:
    return hashlib.sha256(model.to_json(indent=None).encode("utf-8")).hexdigest()


def _rich_model(label: str = "Sales", *, opaque_desc: str = "Synthetic source calculation") -> SemanticModel:
    revenue_ref = Expression(kind="field_ref", entity="Sales", name="Revenue")
    cost_ref = Expression(kind="field_ref", entity="Sales", name="Cost")
    gross_margin = Expression(
        kind="binary",
        op="sub",
        children=(
            Expression(kind="agg", name="sum", children=(revenue_ref,)),
            Expression(kind="agg", name="sum", children=(cost_ref,)),
        ),
    )
    large_literal = Expression(kind="literal", value=2**65, data_type=DataType.INTEGER)
    neg_zero_literal = Expression(kind="literal", value=-0.0, data_type=DataType.DECIMAL)
    sci_literal = Expression(kind="literal", value=1e25, data_type=DataType.DECIMAL)
    small_sci_literal = Expression(kind="literal", value=1e-5, data_type=DataType.DECIMAL)
    derived_expr = Expression(
        kind="binary",
        op="add",
        children=(revenue_ref, Expression(kind="literal", value=5.0, data_type=DataType.DECIMAL)),
    )
    opaque_expr = Expression(kind="opaque", name="dax", value=RAW_DAX)
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name=f"Model_{label}_Cañón",
        description="Canonical model with mixed numerics & opaque DAX",
        entities=[
            Entity(
                name="Sales",
                description="Sales table cañón",
                grain=Grain(fields=["Market", "Channel"]),
                fields=[
                    Field(name="Market", data_type=DataType.STRING),
                    Field(name="Channel", data_type=DataType.STRING),
                    Field(name="Revenue", data_type=DataType.DECIMAL, description="Gross revenue"),
                    Field(name="Cost", data_type=DataType.DECIMAL),
                    Field(name="Derived", data_type=DataType.DECIMAL, expression=derived_expr),
                    Field(
                        name="Opaque",
                        data_type=DataType.DECIMAL,
                        description=opaque_desc,
                        expression=opaque_expr,
                    ),
                ],
            ),
            Entity(
                name="Geo",
                description="",
                fields=[Field(name="Country", data_type=DataType.STRING)],
            ),
        ],
        relationships=[
            Relationship(
                name="SalesToGeo",
                from_entity="Sales",
                from_fields=["Market"],
                to_entity="Geo",
                to_fields=["Country"],
            )
        ],
        metrics=[
            Metric(
                name="GrossMargin",
                expression=gross_margin,
                data_type=DataType.DECIMAL,
                description="Margin metric",
            ),
            Metric(name="BigIntMetric", expression=large_literal, data_type=DataType.INTEGER),
            Metric(name="NegZeroMetric", expression=neg_zero_literal, data_type=DataType.DECIMAL),
            Metric(name="LargeFloatMetric", expression=sci_literal, data_type=DataType.DECIMAL),
            Metric(name="SmallFloatMetric", expression=small_sci_literal, data_type=DataType.DECIMAL),
        ],
    )


def _three_ir(
    semantic: SemanticModel,
    *,
    doc_id: str = "doc-synth-1",
    interaction_doc_id: str | None = None,
    checksum_override: str | None = None,
) -> tuple[PresentationIR, InteractionIR, str]:
    presentation = PresentationIR(
        doc_id=doc_id,
        title="Synthetic Report",
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=interaction_doc_id or doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    checksum = checksum_override or publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    return presentation, interaction, checksum


def _set_mode(monkeypatch: pytest.MonkeyPatch, mode: str, binary: Path | str | None = BINARY) -> None:
    if mode in {"rust", "shadow"} and binary is BINARY and not BINARY.is_file():
        pytest.fail("Built rust/knowledge-projection binary is missing.")
    monkeypatch.setenv(rust_projection.MODE_ENV, mode)
    if binary is None:
        monkeypatch.delenv(rust_projection.BINARY_ENV, raising=False)
    else:
        monkeypatch.setenv(rust_projection.BINARY_ENV, str(binary))


@pytest.fixture
def sqlite_registry() -> Iterator[KnowledgeRegistry]:
    conn = sqlite3.connect(":memory:")
    reg = KnowledgeRegistry(conn)
    try:
        yield reg
    finally:
        conn.close()


class FakePgKnowledgeCursor:
    def __init__(self) -> None:
        self.versions: dict[tuple[str, str], dict[str, Any]] = {}
        self.assets: dict[tuple[str, str, str], dict[str, Any]] = {}
        self.assets_by_id: dict[tuple[str, str], dict[str, Any]] = {}
        self.semantic_entities: dict[tuple[str, str, str], dict[str, Any]] = {}
        self.metrics: dict[tuple[str, str, str], dict[str, Any]] = {}
        self.executed: list[str] = []
        self._one: Any = None
        self._many: list[Any] = []

    def add_version(
        self,
        *,
        tenant_id: str,
        version_id: str,
        semantic: SemanticModel,
        presentation: PresentationIR,
        interaction: InteractionIR,
        checksum: str,
        project_id: str = "proj-1",
        version_number: int = 1,
    ) -> None:
        self.versions[(tenant_id, version_id)] = {
            "id": version_id,
            "project_id": project_id,
            "version_number": version_number,
            "checksum": checksum,
            "semantic_model": semantic.to_dict(),
            "presentation_ir": presentation.to_dict(),
            "interaction_ir": interaction.to_dict(),
        }

    def snapshot(self) -> tuple[int, int, int]:
        return len(self.assets), len(self.semantic_entities), len(self.metrics)

    def execute(self, sql: str, params: tuple[Any, ...] = ()) -> None:
        normalized = " ".join(sql.split())
        self.executed.append(normalized)
        self._one = None
        self._many = []

        if "FROM versions" in normalized and "WHERE tenant_id=%s AND id=%s" in normalized:
            self._one = self.versions.get((params[0], params[1]))
            return

        if "SELECT * FROM knowledge_assets WHERE tenant_id=%s AND asset_kind=%s AND natural_key=%s" in normalized:
            self._one = self.assets.get((params[0], params[1], params[2]))
            return

        if "SELECT * FROM knowledge_assets WHERE tenant_id=%s AND asset_id=%s" in normalized:
            self._one = self.assets_by_id.get((params[0], params[1]))
            return

        if "SELECT asset_id FROM knowledge_assets WHERE tenant_id=%s AND asset_kind='semantic_model' AND canonical_version_id=%s" in normalized:
            tenant_id, version_id = params
            for row in self.assets.values():
                if (
                    row["tenant_id"] == tenant_id
                    and row["asset_kind"] == "semantic_model"
                    and row["canonical_version_id"] == version_id
                ):
                    self._one = {"asset_id": row["asset_id"]}
                    return
            return

        if normalized.startswith("INSERT INTO knowledge_assets("):
            row = {
                "schema_version": params[0],
                "asset_id": params[1],
                "tenant_id": params[2],
                "asset_kind": params[3],
                "natural_key": params[4],
                "display_name": params[5],
                "description": params[6],
                "content_fingerprint": params[7],
                "origin_kind": params[8],
                "canonical_version_id": params[9],
                "first_seen_at": params[10],
                "last_seen_at": params[11],
                "state": params[12],
                "created_by": params[13],
            }
            self.assets[(row["tenant_id"], row["asset_kind"], row["natural_key"])] = row
            self.assets_by_id[(row["tenant_id"], row["asset_id"])] = row
            self._one = row
            return

        if normalized.startswith("INSERT INTO knowledge_semantic_entities("):
            key = (params[2], params[3], params[5])
            if key not in self.semantic_entities:
                self.semantic_entities[key] = {
                    "schema_version": params[0],
                    "entity_id": params[1],
                    "tenant_id": params[2],
                    "canonical_version_id": params[3],
                    "ir_version": params[4],
                    "node_path": params[5],
                    "entity_type": params[6],
                    "grain": params[7],
                    "created_at": params[8],
                    "created_by": params[9],
                }
            return

        if "FROM knowledge_semantic_entities WHERE tenant_id=%s AND canonical_version_id=%s AND node_path=%s" in normalized:
            self._one = self.semantic_entities.get((params[0], params[1], params[2]))
            return

        if normalized.startswith("INSERT INTO knowledge_metric_registry("):
            key = (params[2], params[4], params[6])
            if key not in self.metrics:
                raw_ctx = params[13]
                parsed_ctx = None if raw_ctx is None else getattr(raw_ctx, "adapted", raw_ctx)
                self.metrics[key] = {
                    "schema_version": params[0],
                    "metric_id": params[1],
                    "tenant_id": params[2],
                    "asset_id": params[3],
                    "canonical_version_id": params[4],
                    "ir_version": params[5],
                    "node_path": params[6],
                    "metric_checksum": params[7],
                    "owner": params[8],
                    "certification": params[9],
                    "certified_by": params[10],
                    "certified_at": params[11],
                    "grain": params[12],
                    "default_filter_context": parsed_ctx,
                    "created_at": params[14],
                    "created_by": params[15],
                }
            return

        if "FROM knowledge_metric_registry WHERE tenant_id=%s AND canonical_version_id=%s AND node_path=%s" in normalized:
            self._one = self.metrics.get((params[0], params[1], params[2]))
            return

        raise AssertionError(f"Unexpected SQL on fake cursor: {normalized}")

    def fetchone(self) -> Any:
        return self._one

    def fetchall(self) -> list[Any]:
        return list(self._many)


def _make_fake_pg_registry(
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[PostgresKnowledgeRegistry, FakePgKnowledgeCursor]:
    def fail(name: str):
        def raiser(*args: Any, **kwargs: Any) -> Any:
            raise AssertionError(f"{name} must not be called")

        return raiser

    monkeypatch.setattr(pg.psycopg2, "connect", fail("psycopg2.connect"))
    monkeypatch.setattr(pg, "ThreadedConnectionPool", fail("ThreadedConnectionPool"))
    store = object.__new__(pg.PostgresStore)
    store._snapshot_storage = None
    cursor = FakePgKnowledgeCursor()

    @contextmanager
    def transaction(tenant_id: str):
        del tenant_id
        yield cursor

    monkeypatch.setattr(store, "transaction", transaction)
    return PostgresKnowledgeRegistry(store), cursor


def _sqlite_row_counts(registry: KnowledgeRegistry, tenant_id: str) -> tuple[int, int, int]:
    assets = registry._conn.execute(
        "SELECT count(*) FROM knowledge_assets WHERE tenant_id = ?", (tenant_id,)
    ).fetchone()[0]
    entities = registry._conn.execute(
        "SELECT count(*) FROM knowledge_semantic_entities WHERE tenant_id = ?", (tenant_id,)
    ).fetchone()[0]
    metrics = registry._conn.execute(
        "SELECT count(*) FROM knowledge_metric_registry WHERE tenant_id = ?", (tenant_id,)
    ).fetchone()[0]
    return int(assets), int(entities), int(metrics)


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_sqlite_projection_matches_independent_oracle_and_handles_replay(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
    mode: str,
) -> None:
    _set_mode(monkeypatch, mode)
    model = _rich_model("SQLiteOracle")
    expected_checksum = _sqlite_sha256(model)
    expected_semantic_key = f"semantic:{expected_checksum}"
    expected_semantic_id = _uuid5("tenant-a", "semantic_model", expected_semantic_key)
    payload = model.to_dict()

    calls = 0
    real_invoke = rust_projection._invoke

    def counting_invoke(raw: bytes, cfg: Any) -> bytes:
        nonlocal calls
        calls += 1
        return real_invoke(raw, cfg)

    monkeypatch.setattr(rust_projection, "_invoke", counting_invoke)

    projected = register_semantic_assets(
        sqlite_registry,
        tenant_id="tenant-a",
        origin_kind=OriginKind.POWER_BI,
        created_by="user:alice",
        default_owner="user:fin-owner",
        semantic_model=model,
    )
    assert isinstance(projected, SQLiteSemanticProjectionResult)

    assert calls == (0 if mode == "python" else 1)
    assert projected.ir_checksum == expected_checksum
    assert projected.semantic_asset.asset_id == expected_semantic_id
    assert projected.semantic_asset.natural_key == expected_semantic_key
    assert [t.display_name for t in projected.tables] == ["Sales", "Geo"]
    assert len(projected.columns) == 7
    assert len(projected.metric_assets) == 5
    assert len(projected.semantic_entities) == 2 + 7 + 1
    assert len(projected.metric_entries) == 5

    opaque_col = next(c for c in projected.columns if c.display_name == "Opaque")
    assert opaque_col.description == (
        "Opaque DAX calculated column; neutral execution unavailable. Synthetic source calculation"
    )
    assert opaque_col.natural_key == f"{expected_semantic_id}:entities/Sales/fields/Opaque"
    assert opaque_col.asset_id == _uuid5("tenant-a", "column", opaque_col.natural_key)

    sales_payload = next(item for item in payload["entities"] if item["name"] == "Sales")
    sales_table = next(t for t in projected.tables if t.display_name == "Sales")
    assert sales_table.content_fingerprint == _node_sha256(sales_payload)

    big_metric_payload = next(item for item in payload["metrics"] if item["name"] == "BigIntMetric")
    big_metric = next(m for m in projected.metric_assets if m.display_name == "BigIntMetric")
    assert big_metric.content_fingerprint == _node_sha256(big_metric_payload)
    assert big_metric.asset_id == _uuid5(
        "tenant-a", "metric", f"{expected_semantic_id}:metrics/BigIntMetric"
    )

    gm_entry = next(e for e in projected.metric_entries if e.node_path == "metrics/GrossMargin")
    assert gm_entry.metric_id == _uuid5("tenant-a", "metric", expected_checksum, "metrics/GrossMargin")
    assert gm_entry.owner == "user:fin-owner"
    assert gm_entry.certification is MetricCertification.NONE
    assert gm_entry.certified_by is None

    table_entity = next(e for e in projected.semantic_entities if e.node_path == "entities/Sales")
    assert table_entity.entity_type is SemanticEntityType.TABLE
    assert table_entity.grain == "Market,Channel"

    rel_entity = next(
        e for e in projected.semantic_entities if e.node_path == "relationships/SalesToGeo"
    )
    assert rel_entity.entity_type is SemanticEntityType.RELATIONSHIP

    assert projected.formula_node_paths == (
        "entities/Sales/fields/Derived/expression",
        "entities/Sales/fields/Opaque/expression",
    )
    assert projected.dimension_node_paths == (
        "entities/Sales/fields/Market",
        "entities/Sales/fields/Channel",
        "entities/Sales/fields/Revenue",
        "entities/Sales/fields/Cost",
        "entities/Geo/fields/Country",
    )
    assert _sqlite_row_counts(sqlite_registry, "tenant-a") == (1 + 2 + 7 + 5, 10, 5)

    replay = sync_semantic_model(
        sqlite_registry,
        tenant_id="tenant-a",
        origin_kind=OriginKind.POWER_BI,
        created_by="user:bob",
        default_owner="user:fin-owner",
        semantic_model=model,
    )
    assert replay.semantic_asset.asset_id == projected.semantic_asset.asset_id
    assert replay.tables == projected.tables
    assert replay.columns == projected.columns
    assert replay.metric_assets == projected.metric_assets
    assert replay.semantic_entities == projected.semantic_entities
    assert replay.metric_entries == projected.metric_entries
    assert _sqlite_row_counts(sqlite_registry, "tenant-a") == (1 + 2 + 7 + 5, 10, 5)

    with pytest.raises(RegistrationConflict, match="origin"):
        sync_semantic_model(
            sqlite_registry,
            tenant_id="tenant-a",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:bob",
            default_owner="user:fin-owner",
            semantic_model=model,
        )


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_postgres_projection_via_real_registry_method_with_fake_cursor(
    monkeypatch: pytest.MonkeyPatch,
    mode: str,
) -> None:
    _set_mode(monkeypatch, mode)
    pg_registry, cursor = _make_fake_pg_registry(monkeypatch)
    semantic = _rich_model("PgOracle")
    presentation, interaction, expected_checksum = _three_ir(semantic)
    expected_semantic_id = _uuid5("tenant-pg", "semantic_model", expected_checksum)
    cursor.add_version(
        tenant_id="tenant-pg",
        version_id="ver-1",
        semantic=semantic,
        presentation=presentation,
        interaction=interaction,
        checksum=expected_checksum,
    )

    calls = 0
    real_invoke = rust_projection._invoke

    def counting_invoke(raw: bytes, cfg: Any) -> bytes:
        nonlocal calls
        calls += 1
        return real_invoke(raw, cfg)

    monkeypatch.setattr(rust_projection, "_invoke", counting_invoke)

    result = pg_registry.project_canonical_version(
        tenant_id="tenant-pg",
        version_id="ver-1",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:author",
        default_owner="user:pg-owner",
    )

    assert calls == (0 if mode == "python" else 1)
    assert result.canonical_version_id == "ver-1"
    assert result.ir_checksum == expected_checksum
    assert result.semantic_asset.asset_id == expected_semantic_id
    assert result.semantic_asset.natural_key == f"semantic:{expected_checksum}"

    opaque_col = next(c for c in result.columns if c.display_name == "Opaque")
    assert opaque_col.description == "Synthetic source calculation"
    assert opaque_col.asset_id == _uuid5(
        "tenant-pg", "column", f"{expected_semantic_id}:entities/Sales/fields/Opaque"
    )
    assert cursor.snapshot() == (1 + 2 + 7 + 5, 10, 5)

    replay = pg_registry.project_canonical_version(
        tenant_id="tenant-pg",
        version_id="ver-1",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:author",
        default_owner="user:pg-owner",
    )
    assert replay.tables == result.tables
    assert replay.columns == result.columns
    assert replay.metric_assets == result.metric_assets
    assert replay.semantic_entities == result.semantic_entities
    assert replay.metric_entries == result.metric_entries
    assert cursor.snapshot() == (1 + 2 + 7 + 5, 10, 5)

    with pytest.raises(RegistrationConflict, match="origin_kind"):
        pg_registry.project_canonical_version(
            tenant_id="tenant-pg",
            version_id="ver-1",
            origin_kind=OriginKind.POWER_BI,
            created_by="user:author",
            default_owner="user:pg-owner",
        )


def test_dual_tenant_isolation_same_model_produces_distinct_ids(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
) -> None:
    _set_mode(monkeypatch, "rust")
    model = _rich_model("Shared")
    alpha = register_semantic_assets(
        sqlite_registry,
        tenant_id="tenant-alpha",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:alice",
        semantic_model=model,
    )
    beta = register_semantic_assets(
        sqlite_registry,
        tenant_id="tenant-beta",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:bob",
        semantic_model=model,
    )
    assert alpha.ir_checksum == beta.ir_checksum
    assert alpha.semantic_asset.asset_id != beta.semantic_asset.asset_id
    assert {a.asset_id for a in alpha.tables}.isdisjoint({b.asset_id for b in beta.tables})
    assert {a.asset_id for a in alpha.columns}.isdisjoint({b.asset_id for b in beta.columns})
    assert {e.entity_id for e in alpha.semantic_entities}.isdisjoint(
        {e.entity_id for e in beta.semantic_entities}
    )
    assert {m.metric_id for m in alpha.metric_entries}.isdisjoint(
        {m.metric_id for m in beta.metric_entries}
    )

    pg_registry, cursor = _make_fake_pg_registry(monkeypatch)
    pres, inter, checksum = _three_ir(model)
    cursor.add_version(
        tenant_id="tenant-alpha",
        version_id="v1",
        semantic=model,
        presentation=pres,
        interaction=inter,
        checksum=checksum,
    )
    cursor.add_version(
        tenant_id="tenant-beta",
        version_id="v1",
        semantic=model,
        presentation=pres,
        interaction=inter,
        checksum=checksum,
    )
    pg_a = pg_registry.project_canonical_version(
        tenant_id="tenant-alpha",
        version_id="v1",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:alice",
    )
    pg_b = pg_registry.project_canonical_version(
        tenant_id="tenant-beta",
        version_id="v1",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:bob",
    )
    assert pg_a.semantic_asset.asset_id != pg_b.semantic_asset.asset_id
    assert pg_a.tables[0].asset_id != pg_b.tables[0].asset_id


def test_grain_200_char_boundary_and_unicode_native_boundary(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
) -> None:
    part_a = "g" + ("a" * 98)
    part_b = "h" + ("b" * 99)
    part_b_over = "h" + ("b" * 100)
    ok_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="GrainBoundary",
        entities=[
            Entity(
                name="Facts",
                fields=[
                    Field(name=part_a, data_type=DataType.STRING),
                    Field(name=part_b, data_type=DataType.STRING),
                ],
                grain=Grain(fields=[part_a, part_b]),
            )
        ],
    )
    bad_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="GrainBoundaryOver",
        entities=[
            Entity(
                name="Facts",
                fields=[
                    Field(name=part_a, data_type=DataType.STRING),
                    Field(name=part_b_over, data_type=DataType.STRING),
                ],
                grain=Grain(fields=[part_a, part_b_over]),
            )
        ],
    )
    for mode in ("python", "shadow", "rust"):
        _set_mode(monkeypatch, mode)
        ok_res = register_semantic_assets(
            sqlite_registry,
            tenant_id=f"t-ok-{mode}",
            origin_kind=OriginKind.UNKNOWN,
            created_by="user:test",
            semantic_model=ok_model,
        )
        assert len(ok_res.semantic_entities[0].grain or "") == 200
        with pytest.raises(ValueError, match="200 chars"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id=f"t-bad-{mode}",
                origin_kind=OriginKind.UNKNOWN,
                created_by="user:test",
                semantic_model=bad_model,
            )
        assert _sqlite_row_counts(sqlite_registry, f"t-bad-{mode}") == (0, 0, 0)

    assert BINARY.is_file()
    for char_count, expected_code in ((150, "invalid_natural_key"), (201, "grain_too_long")):
        unicode_name = "é" * char_count
        req = {
            "protocol": 1,
            "source_kind": "sqlite",
            "tenant_id": "tenant-u",
            "origin_kind": "tableau",
            "created_by": "user:test",
            "owner": "user:test",
            "observed_at": EPOCH.isoformat(),
            "canonical_version_id": None,
            "expected_ir_version": None,
            "semantic_asset_id_override": None,
            "semantic_model": {
                "schema_version": MODEL_SCHEMA_VERSION,
                "name": "UnicodeGrain",
                "description": "",
                "entities": [
                    {
                        "name": "Facts",
                        "description": "",
                        "hidden": False,
                        "grain": {"fields": [unicode_name], "description": ""},
                        "fields": [
                            {
                                "name": unicode_name,
                                "data_type": "string",
                                "is_key": False,
                                "nullable": True,
                                "hidden": False,
                                "description": "",
                                "source_column": "",
                                "expression": None,
                            }
                        ],
                    }
                ],
                "relationships": [],
                "metrics": [],
                "parameters": [],
                "filters": [],
                "rls_intents": [],
            },
            "presentation_ir": None,
            "interaction_ir": None,
        }
        proc = subprocess.run(
            [str(BINARY)],
            input=json.dumps(req, ensure_ascii=False).encode("utf-8"),
            capture_output=True,
            check=True,
        )
        decoded = json.loads(proc.stdout)
        assert decoded["status"] == "rejected"
        assert decoded["code"] == expected_code


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_version_and_natural_key_mismatches_fail_before_writes(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
    mode: str,
) -> None:
    _set_mode(monkeypatch, mode)
    model = _rich_model("Mismatch")
    with pytest.raises(ValueError, match="checksum"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-bad-ir",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=model,
            ir_version="0" * 64,
        )
    assert _sqlite_row_counts(sqlite_registry, "tenant-bad-ir") == (0, 0, 0)

    bad_entity_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="BadPath",
        entities=[Entity(name="Sales West", fields=[Field(name="Units", data_type=DataType.INTEGER)])],
    )
    with pytest.raises(ValueError, match="natural key"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-bad-key",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=bad_entity_model,
        )
    assert _sqlite_row_counts(sqlite_registry, "tenant-bad-key") == (0, 0, 0)

    pg_registry, cursor = _make_fake_pg_registry(monkeypatch)
    pres, inter, _ = _three_ir(bad_entity_model)
    cursor.add_version(
        tenant_id="tenant-pg-bad",
        version_id="v1",
        semantic=bad_entity_model,
        presentation=pres,
        interaction=inter,
        checksum=publication_version_checksum(bad_entity_model.to_dict(), pres.to_dict(), inter.to_dict()),
    )
    with pytest.raises(ValueError, match="natural key"):
        pg_registry.project_canonical_version(
            tenant_id="tenant-pg-bad",
            version_id="v1",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
        )
    assert cursor.snapshot() == (0, 0, 0)

    tampered_pres, tampered_inter, _ = _three_ir(model)
    cursor.add_version(
        tenant_id="tenant-pg-tamper",
        version_id="v2",
        semantic=model,
        presentation=tampered_pres,
        interaction=tampered_inter,
        checksum="f" * 64,
    )
    with pytest.raises(ValueError, match="checksum"):
        pg_registry.project_canonical_version(
            tenant_id="tenant-pg-tamper",
            version_id="v2",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
        )
    assert cursor.snapshot() == (0, 0, 0)


def test_opaque_calculated_fields_mock_parity_in_rust_mode(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _set_mode(monkeypatch, "rust")
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="OpaqueParity",
        entities=[
            Entity(
                name="Facts",
                fields=[
                    Field(name="Key", data_type=DataType.INTEGER),
                    Field(name="Units", data_type=DataType.INTEGER),
                    Field(
                        name="Opaque",
                        data_type=DataType.INTEGER,
                        description="Synthetic source calculation",
                        expression=Expression(kind="opaque", name="dax", value=RAW_DAX),
                    ),
                    Field(
                        name="Derived",
                        data_type=DataType.INTEGER,
                        expression=Expression(
                            kind="binary",
                            op="add",
                            children=(
                                Expression(kind="field_ref", entity="Facts", name="Units"),
                                Expression(kind="literal", value=1, data_type=DataType.INTEGER),
                            ),
                        ),
                    ),
                ],
            )
        ],
        metrics=[
            Metric(
                name="TotalUnits",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", entity="Facts", name="Units"),),
                ),
                data_type=DataType.INTEGER,
            )
        ],
    )
    registry = Mock(spec=KnowledgeRegistry)
    registry._tx.return_value = nullcontext()
    registry.register_asset.side_effect = lambda asset, **kwargs: asset
    registry.register_semantic_model.return_value = SimpleNamespace(
        asset_id="11111111-1111-4111-8111-111111111111"
    )
    with (
        patch.object(knowledge_sync, "_sqlite_semantic_entity", side_effect=lambda reg, ent: ent),
        patch.object(knowledge_sync, "_sqlite_metric_entry", side_effect=lambda reg, entry: entry),
    ):
        projected = register_semantic_assets(
            registry,
            tenant_id="tenant",
            origin_kind=OriginKind.POWER_BI,
            created_by="synthetic-test",
            semantic_model=model,
        )
    assert isinstance(projected, SQLiteSemanticProjectionResult)
    column = next(col for col in projected.columns if col.display_name == "Opaque")
    assert (
        column.description
        == "Opaque DAX calculated column; neutral execution unavailable. Synthetic source calculation"
    )
    assert column.natural_key == "11111111-1111-4111-8111-111111111111:entities/Facts/fields/Opaque"
    assert "entities/Facts/fields/Opaque/expression" in projected.formula_node_paths
    assert "entities/Facts/fields/Opaque" not in projected.dimension_node_paths
    assert all(entry.certification is MetricCertification.NONE for entry in projected.metric_entries)


def test_rust_mode_fails_closed_on_binary_and_response_anomalies(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
) -> None:
    model = _rich_model("FailClosed")

    _set_mode(monkeypatch, "rust", None)
    with pytest.raises(rust_projection.RustProjectionError, match="unavailable"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-fail",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=model,
        )
    assert _sqlite_row_counts(sqlite_registry, "tenant-fail") == (0, 0, 0)

    monkeypatch.setenv(rust_projection.MODE_ENV, "rust")
    monkeypatch.setenv(rust_projection.BINARY_ENV, "relative/knowledge-projection.exe")
    with pytest.raises(ValueError, match="absolute"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-fail",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=model,
        )

    _set_mode(monkeypatch, "rust", BINARY)
    monkeypatch.setattr(Path, "is_symlink", lambda self: self == BINARY)
    with pytest.raises(rust_projection.RustProjectionError, match="unavailable"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-fail",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=model,
        )
    monkeypatch.undo()
    _set_mode(monkeypatch, "rust", BINARY)

    with patch.object(
        rust_projection, "_invoke", side_effect=rust_projection.RustProjectionError("binary failed")
    ):
        with pytest.raises(rust_projection.RustProjectionError, match="binary failed"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )
    assert _sqlite_row_counts(sqlite_registry, "tenant-fail") == (0, 0, 0)

    with patch.object(
        rust_projection, "_invoke", side_effect=rust_projection.RustProjectionError("deadline exceeded")
    ):
        with pytest.raises(rust_projection.RustProjectionError, match="deadline"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )

    with patch.object(rust_projection, "_invoke", return_value=b"x" * (rust_projection.MAX_OUTPUT_BYTES + 1)):
        with pytest.raises(rust_projection.RustProjectionError, match="byte budget"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )

    with patch.object(rust_projection, "_invoke", return_value=b'{"protocol":1,"protocol":1,"status":"ok"}'):
        with pytest.raises(rust_projection.RustProjectionError, match="malformed JSON"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )

    baseline = json.loads(
        rust_projection._invoke(
            rust_projection._request_bytes(
                source_kind="sqlite",
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                owner="user:alice",
                observed_at=EPOCH,
                canonical_version_id=None,
                expected_ir_version=None,
                semantic_asset_id_override=None,
                semantic=model,
                presentation=None,
                interaction=None,
                config=rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY),
            ),
            rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY),
        )
    )

    tampered_cert = json.loads(json.dumps(baseline))
    tampered_cert["metric_entries"][0]["certification"] = "certified"
    tampered_cert["metric_entries"][0]["certified_by"] = "user:reviewer"
    tampered_cert["metric_entries"][0]["certified_at"] = EPOCH.isoformat()
    with patch.object(
        rust_projection, "_invoke", return_value=json.dumps(tampered_cert).encode("utf-8")
    ):
        with pytest.raises(rust_projection.RustProjectionError, match="coherence"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )
    assert _sqlite_row_counts(sqlite_registry, "tenant-fail") == (0, 0, 0)

    tampered_tenant = json.loads(json.dumps(baseline))
    tampered_tenant["tables"][0]["tenant_id"] = "other-tenant"
    with patch.object(
        rust_projection, "_invoke", return_value=json.dumps(tampered_tenant).encode("utf-8")
    ):
        with pytest.raises(rust_projection.RustProjectionError, match="coherence"):
            register_semantic_assets(
                sqlite_registry,
                tenant_id="tenant-fail",
                origin_kind=OriginKind.TABLEAU,
                created_by="user:alice",
                semantic_model=model,
            )
    assert _sqlite_row_counts(sqlite_registry, "tenant-fail") == (0, 0, 0)


def test_shadow_mode_preserves_python_result_and_exception_with_bounded_logs(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
    caplog: pytest.LogCaptureFixture,
) -> None:
    model = _rich_model("ShadowMarkerProbe", opaque_desc="Synthetic clean calc")
    probe_marker = "Model_ShadowMarkerProbe_Cañón"

    _set_mode(monkeypatch, "shadow", None)
    caplog.set_level(logging.INFO, logger=rust_projection.__name__)
    result = register_semantic_assets(
        sqlite_registry,
        tenant_id="tenant-shadow-ok",
        origin_kind=OriginKind.POWER_BI,
        created_by="user:alice",
        semantic_model=model,
    )
    assert result.ir_checksum == canonical_semantic_checksum(model)
    assert _sqlite_row_counts(sqlite_registry, "tenant-shadow-ok") == (1 + 2 + 7 + 5, 10, 5)
    shadow_records = [r for r in caplog.records if r.message == "knowledge_projection_shadow_status"]
    assert len(shadow_records) == 1
    assert getattr(shadow_records[0], "status") == "rust_error"
    assert getattr(shadow_records[0], "identical") is False
    serialized_log = json.dumps(
        {
            "msg": shadow_records[0].message,
            "source_kind": getattr(shadow_records[0], "source_kind"),
            "status": getattr(shadow_records[0], "status"),
            "identical": getattr(shadow_records[0], "identical"),
            "asset_count": getattr(shadow_records[0], "asset_count"),
        }
    )
    assert probe_marker not in serialized_log
    assert RAW_DAX not in serialized_log
    assert "tenant-shadow-ok" not in serialized_log
    assert probe_marker not in caplog.text
    assert RAW_DAX not in caplog.text
    assert "tenant-shadow-ok" not in caplog.text

    caplog.clear()
    _set_mode(monkeypatch, "shadow", BINARY)
    with pytest.raises(ValueError, match="checksum"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-shadow-err",
            origin_kind=OriginKind.POWER_BI,
            created_by="user:alice",
            semantic_model=model,
            ir_version="0" * 64,
        )
    assert _sqlite_row_counts(sqlite_registry, "tenant-shadow-err") == (0, 0, 0)
    err_records = [r for r in caplog.records if r.message == "knowledge_projection_shadow_status"]
    assert len(err_records) == 1
    assert getattr(err_records[0], "status") == "python_error"
    assert getattr(err_records[0], "identical") is True


@pytest.mark.parametrize("source_kind", ["sqlite", "postgres"])
@pytest.mark.parametrize("mutation", ["table_id", "column_id", "metric_id", "entity_id", "entry_id",
                                     "table_hash", "column_hash", "metric_hash"])
def test_native_projection_rejects_forged_identity_and_fingerprint_before_writes(
    monkeypatch, sqlite_registry, source_kind, mutation,
):
    _set_mode(monkeypatch, "rust")
    model = _rich_model("ForgedIdentity")
    real_invoke = rust_projection._invoke

    def corrupt(payload, config):
        response = json.loads(real_invoke(payload, config))
        collection, field = {
            "table_id": ("tables", "asset_id"),
            "column_id": ("columns", "asset_id"),
            "metric_id": ("metric_assets", "asset_id"),
            "entity_id": ("semantic_entities", "entity_id"),
            "entry_id": ("metric_entries", "metric_id"),
            "table_hash": ("tables", "content_fingerprint"),
            "column_hash": ("columns", "content_fingerprint"),
            "metric_hash": ("metric_assets", "content_fingerprint"),
        }[mutation]
        response[collection][0][field] = "f" * 64 if field == "content_fingerprint" else str(uuid.UUID(int=1))
        if mutation == "metric_id":
            response["metric_entries"][0]["asset_id"] = response[collection][0][field]
        if mutation == "metric_hash":
            response["metric_entries"][0]["metric_checksum"] = response[collection][0][field]
        return json.dumps(response).encode()

    monkeypatch.setattr(rust_projection, "_invoke", corrupt)
    if source_kind == "sqlite":
        with pytest.raises(rust_projection.RustProjectionError):
            register_semantic_assets(sqlite_registry, tenant_id="tenant-forgery",
                                     origin_kind=OriginKind.TABLEAU, created_by="user:alice",
                                     semantic_model=model)
        assert _sqlite_row_counts(sqlite_registry, "tenant-forgery") == (0, 0, 0)
    else:
        registry, cursor = _make_fake_pg_registry(monkeypatch)
        presentation, interaction, checksum = _three_ir(model)
        cursor.add_version(tenant_id="tenant-forgery", version_id="v1", semantic=model,
                           presentation=presentation, interaction=interaction, checksum=checksum)
        with pytest.raises(rust_projection.RustProjectionError):
            registry.project_canonical_version(tenant_id="tenant-forgery", version_id="v1",
                                               origin_kind=OriginKind.TABLEAU, created_by="user:alice")
        assert not any(sql.startswith("INSERT") for sql in cursor.executed)


def test_projection_error_does_not_echo_worker_supplied_code():
    marker = "private-worker-content"
    raw = json.dumps({"protocol": 1, "status": "invalid", "code": marker, "message": marker}).encode()
    with pytest.raises(rust_projection.RustProjectionError) as caught:
        rust_projection._parse_response(raw, config=rust_projection.KnowledgeProjectionConfig())
    assert marker not in str(caught.value)


def test_sqlite_plan_rejects_self_consistent_forged_root_checksum(monkeypatch):
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="Empty")
    real_invoke = rust_projection._invoke

    def corrupt(payload, config):
        response = json.loads(real_invoke(payload, config))
        response["ir_checksum"] = "f" * 64
        response["semantic_asset"]["natural_key"] = f"semantic:{'f' * 64}"
        response["semantic_asset"]["content_fingerprint"] = "f" * 64
        response["semantic_asset"]["asset_id"] = _uuid5("tenant-a", "semantic_model", f"semantic:{'f' * 64}")
        return json.dumps(response).encode()

    monkeypatch.setattr(rust_projection, "_invoke", corrupt)
    with pytest.raises(rust_projection.RustProjectionError):
        rust_projection.resolve_sqlite_projection_plan(
            model=model, tenant_id="tenant-a", origin_kind=OriginKind.TABLEAU,
            created_by="user:alice", owner="user:alice", observed_at=EPOCH,
            config=rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY),
        )


def test_rust_planning_does_not_call_python_projection_oracle(monkeypatch):
    monkeypatch.setattr(rust_projection, "_build_python_plan", Mock(side_effect=AssertionError("Python oracle ran.")))
    plan = rust_projection.resolve_sqlite_projection_plan(
        model=_rich_model("NativeOnly"), tenant_id="tenant-a", origin_kind=OriginKind.TABLEAU,
        created_by="user:alice", owner="user:alice", observed_at=EPOCH,
        config=rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY),
    )
    assert len(plan.tables) == 2
    assert len(plan.columns) == 7
    assert len(plan.metric_entries) == 5


def test_config_caps_reconciled_with_rust_budget() -> None:
    assert rust_projection.MAX_INPUT_BYTES == 16 * 1024 * 1024
    assert rust_projection.MAX_OUTPUT_BYTES == 32 * 1024 * 1024
    assert rust_projection.DEFAULT_TIMEOUT_SECONDS == 15.0
    assert rust_projection.MAX_NODES == 2_000_000
    assert rust_projection.MAX_JSON_DEPTH == 128
    assert rust_projection.MAX_AST_DEPTH == 64
    assert rust_projection.MAX_ENTITIES == 2_048
    assert rust_projection.MAX_FIELDS == 16_384
    assert rust_projection.MAX_RELATIONSHIPS == 4_096
    assert rust_projection.MAX_METRICS == 4_096

    exact = rust_projection.KnowledgeProjectionConfig(
        mode="rust",
        binary=BINARY,
        timeout_seconds=15.0,
        max_input_bytes=16 * 1024 * 1024,
        max_output_bytes=32 * 1024 * 1024,
    )
    assert exact.timeout_seconds == 15.0

    for bad_timeout in (0.0, -1.0, 15.001, 30.0, float("nan"), float("inf"), True, False):
        with pytest.raises(ValueError, match="timeout"):
            rust_projection.KnowledgeProjectionConfig(timeout_seconds=bad_timeout)

    for bad_input in (255, 16 * 1024 * 1024 + 1, True):
        with pytest.raises(ValueError, match="max_input_bytes"):
            rust_projection.KnowledgeProjectionConfig(max_input_bytes=bad_input)

    for bad_output in (255, 32 * 1024 * 1024 + 1, False):
        with pytest.raises(ValueError, match="max_output_bytes"):
            rust_projection.KnowledgeProjectionConfig(max_output_bytes=bad_output)


def test_shadow_mode_with_invalid_binary_config_preserves_python_behavior(
    monkeypatch: pytest.MonkeyPatch,
    sqlite_registry: KnowledgeRegistry,
    caplog: pytest.LogCaptureFixture,
) -> None:
    model = _rich_model("ShadowInvalidConfig")
    monkeypatch.setenv(rust_projection.MODE_ENV, "shadow")
    monkeypatch.setenv(rust_projection.BINARY_ENV, "relative/bad-knowledge.exe")
    caplog.set_level(logging.INFO, logger=rust_projection.__name__)

    ok_res = register_semantic_assets(
        sqlite_registry,
        tenant_id="tenant-shadow-cfg-ok",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:alice",
        semantic_model=model,
    )
    assert ok_res.ir_checksum == canonical_semantic_checksum(model)
    records = [r for r in caplog.records if r.message == "knowledge_projection_shadow_status"]
    assert len(records) == 1
    assert getattr(records[0], "status") == "rust_error"
    assert getattr(records[0], "identical") is False
    assert "relative/bad-knowledge.exe" not in caplog.text

    caplog.clear()
    with pytest.raises(ValueError, match="checksum"):
        register_semantic_assets(
            sqlite_registry,
            tenant_id="tenant-shadow-cfg-err",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            semantic_model=model,
            ir_version="0" * 64,
        )
    err_records = [r for r in caplog.records if r.message == "knowledge_projection_shadow_status"]
    assert len(err_records) == 1
    assert getattr(err_records[0], "status") == "python_error"
    assert getattr(err_records[0], "identical") is False

    pg_registry, cursor = _make_fake_pg_registry(monkeypatch)
    pres, inter, checksum = _three_ir(model)
    cursor.add_version(
        tenant_id="tenant-pg-shadow-cfg",
        version_id="v1",
        semantic=model,
        presentation=pres,
        interaction=inter,
        checksum=checksum,
    )
    caplog.clear()
    pg_res = pg_registry.project_canonical_version(
        tenant_id="tenant-pg-shadow-cfg",
        version_id="v1",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:alice",
    )
    assert pg_res.ir_checksum == checksum
    pg_records = [r for r in caplog.records if r.message == "knowledge_projection_shadow_status"]
    assert len(pg_records) == 1
    assert getattr(pg_records[0], "status") == "rust_error"
    assert getattr(pg_records[0], "identical") is False


def test_request_bytes_streaming_matches_json_dumps_byte_for_byte() -> None:
    semantic = _rich_model("StreamingParity")
    presentation = PresentationIR(
        doc_id="doc-stream-1",
        title="Streaming Cañón",
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
        metadata={"nested": {"flag": True, "counts": [1, 2, -0.0, 1e25, 1e-5, None]}},
    )
    interaction = InteractionIR(
        doc_id="doc-stream-1",
        pages=(PageInteractionSpec(page_id="page-1"),),
        metadata={"mode": "default"},
    )
    cfg = rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY)

    streamed = rust_projection._request_bytes(
        source_kind="postgres",
        tenant_id="tenant-stream",
        origin_kind=OriginKind.POWER_BI,
        created_by="user:alice",
        owner="user:owner",
        observed_at=EPOCH,
        canonical_version_id="ver-stream",
        expected_ir_version="a" * 64,
        semantic_asset_id_override=None,
        semantic=semantic,
        presentation=presentation,
        interaction=interaction,
        config=cfg,
    )
    eager = json.dumps(
        {
            "protocol": rust_projection.PROTOCOL,
            "source_kind": "postgres",
            "tenant_id": "tenant-stream",
            "origin_kind": OriginKind.POWER_BI.value,
            "created_by": "user:alice",
            "owner": "user:owner",
            "observed_at": EPOCH.astimezone(UTC).isoformat(),
            "canonical_version_id": "ver-stream",
            "expected_ir_version": "a" * 64,
            "semantic_asset_id_override": None,
            "semantic_model": semantic.to_dict(),
            "presentation_ir": presentation.to_dict(),
            "interaction_ir": interaction.to_dict(),
        },
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
    ).encode("utf-8")
    assert streamed == eager


def test_request_bytes_preflight_rejects_hazards_before_to_dict_or_invoke(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    forbid_to_dict = Mock(side_effect=AssertionError("to_dict must not run"))
    monkeypatch.setattr(SemanticModel, "to_dict", forbid_to_dict)
    monkeypatch.setattr(PresentationIR, "to_dict", forbid_to_dict)
    monkeypatch.setattr(InteractionIR, "to_dict", forbid_to_dict)
    monkeypatch.setattr(rust_projection, "_invoke", Mock(side_effect=AssertionError("_invoke must not run")))

    cfg = rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY, max_input_bytes=65_536)

    def build_request(
        semantic: SemanticModel,
        presentation: PresentationIR | None = None,
        interaction: InteractionIR | None = None,
    ) -> bytes:
        return rust_projection._request_bytes(
            source_kind="sqlite" if presentation is None else "postgres",
            tenant_id="tenant-preflight",
            origin_kind=OriginKind.TABLEAU,
            created_by="user:alice",
            owner="user:alice",
            observed_at=EPOCH,
            canonical_version_id=None,
            expected_ir_version=None,
            semantic_asset_id_override=None,
            semantic=semantic,
            presentation=presentation,
            interaction=interaction,
            config=cfg,
        )

    cyc_expr = Expression(kind="literal", value=1, data_type=DataType.INTEGER)
    object.__setattr__(cyc_expr, "children", (cyc_expr,))
    cyc_model = SemanticModel.__new__(SemanticModel)
    for k, v in {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "CyclicExpr",
        "entities": [],
        "relationships": [],
        "metrics": [Metric(name="M", expression=cyc_expr)],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": "",
    }.items():
        object.__setattr__(cyc_model, k, v)
    with pytest.raises(rust_projection.RustProjectionUnsupported):
        build_request(cyc_model)

    cyc_dict: dict[str, Any] = {}
    cyc_dict["self"] = cyc_dict
    cyc_pres = PresentationIR(doc_id="doc-cyc")
    object.__setattr__(cyc_pres, "metadata", cyc_dict)
    base_sem = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="Base")
    with pytest.raises(rust_projection.RustProjectionUnsupported):
        build_request(base_sem, cyc_pres, InteractionIR(doc_id="doc-cyc"))

    deep_expr = Expression(kind="literal", value=1, data_type=DataType.INTEGER)
    for _ in range(64):
        deep_expr = Expression(kind="unary", op="neg", children=(deep_expr,))
    deep_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Ast65",
        metrics=[Metric(name="M", expression=deep_expr, data_type=DataType.INTEGER)],
    )
    with pytest.raises(rust_projection.RustProjectionError, match="depth budget"):
        build_request(deep_model)

    deep_map: dict[str, Any] = {"leaf": "ok"}
    for _ in range(135):
        deep_map = {"nest": deep_map}
    deep_pres = PresentationIR(doc_id="doc-deep", metadata=deep_map)
    with pytest.raises(rust_projection.RustProjectionError, match="JSON depth"):
        build_request(base_sem, deep_pres, InteractionIR(doc_id="doc-deep"))

    dag_node = Expression(kind="literal", value=1, data_type=DataType.INTEGER)
    for _ in range(22):
        dag_node = Expression(kind="binary", op="add", children=(dag_node, dag_node))
    dag_model = SemanticModel.__new__(SemanticModel)
    for k, v in {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "DiamondDag",
        "entities": [],
        "relationships": [],
        "metrics": [Metric(name="M", expression=dag_node, data_type=DataType.INTEGER)],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": "",
    }.items():
        object.__setattr__(dag_model, k, v)
    with pytest.raises(rust_projection.RustProjectionError, match="budget"):
        build_request(dag_model)

    too_many_entities = SemanticModel.__new__(SemanticModel)
    for k, v in {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "TooManyEntities",
        "entities": [
            Entity(name=f"E{i}", fields=[Field(name="Id", data_type=DataType.INTEGER)])
            for i in range(rust_projection.MAX_ENTITIES + 1)
        ],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": "",
    }.items():
        object.__setattr__(too_many_entities, k, v)
    with pytest.raises(rust_projection.RustProjectionError, match="entity cardinality"):
        build_request(too_many_entities)

    too_many_fields = SemanticModel.__new__(SemanticModel)
    for k, v in {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "TooManyFields",
        "entities": [
            Entity(
                name="Big",
                fields=[
                    Field(name=f"F{i}", data_type=DataType.INTEGER)
                    for i in range(rust_projection.MAX_FIELDS + 1)
                ],
            )
        ],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": "",
    }.items():
        object.__setattr__(too_many_fields, k, v)
    with pytest.raises(rust_projection.RustProjectionError, match="field cardinality"):
        build_request(too_many_fields)

    oversized_str_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="HugeStr",
        description="x" * 100_000,
    )
    with pytest.raises(rust_projection.RustProjectionError, match="byte budget"):
        build_request(oversized_str_model)

    escaped_flood_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="EscapedFlood",
        description="\x00" * 20_000,
    )
    with pytest.raises(rust_projection.RustProjectionError, match="byte budget"):
        build_request(escaped_flood_model)

    secret = "SECRET-MARKER-DO-NOT-ECHO"

    class SecretUnsupported:
        def __repr__(self) -> str:
            return secret

    bad_obj_pres = PresentationIR(doc_id="doc-bad")
    object.__setattr__(bad_obj_pres, "metadata", {"bad": SecretUnsupported()})
    with pytest.raises(rust_projection.RustProjectionUnsupported) as err_obj:
        build_request(base_sem, bad_obj_pres, InteractionIR(doc_id="doc-bad"))
    assert secret not in str(err_obj.value)

    bad_key_pres = PresentationIR(doc_id="doc-key")
    object.__setattr__(bad_key_pres, "metadata", {123: secret})
    with pytest.raises(rust_projection.RustProjectionUnsupported) as err_key:
        build_request(base_sem, bad_key_pres, InteractionIR(doc_id="doc-key"))
    assert secret not in str(err_key.value)

    nan_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="NaNModel",
        metrics=[
            Metric(
                name="M",
                expression=Expression(kind="literal", value=float("nan"), data_type=DataType.DECIMAL),
                data_type=DataType.DECIMAL,
            )
        ],
    )
    with pytest.raises(rust_projection.RustProjectionUnsupported):
        build_request(nan_model)

    huge_int_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="HugeInt",
        metrics=[
            Metric(
                name="M",
                expression=Expression(kind="literal", value=10**4300, data_type=DataType.INTEGER),
                data_type=DataType.INTEGER,
            )
        ],
    )
    with pytest.raises(rust_projection.RustProjectionUnsupported):
        build_request(huge_int_model)

    surrogate_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Surrogate",
        description="\ud800",
    )
    with pytest.raises(rust_projection.RustProjectionUnsupported):
        build_request(surrogate_model)


def test_real_binary_survives_max_safe_ast_depth_without_stack_inflation() -> None:
    expr = Expression(kind="literal", value=1, data_type=DataType.INTEGER)
    for _ in range(60):
        expr = Expression(kind="unary", op="neg", children=(expr,))
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Depth60Safe",
        metrics=[Metric(name="M", expression=expr, data_type=DataType.INTEGER)],
    )
    cfg = rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY)
    plan = rust_projection.resolve_sqlite_projection_plan(
        model=model,
        tenant_id="tenant-depth60",
        origin_kind=OriginKind.TABLEAU,
        created_by="user:alice",
        owner="user:alice",
        observed_at=EPOCH,
        config=cfg,
    )
    assert plan.ir_checksum == canonical_semantic_checksum(model)
    assert len(plan.metric_assets) == 1


def test_randomized_differential_parity_between_rust_and_python_oracle() -> None:
    rng = random.Random(20261113)
    cfg = rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY)

    for case_idx in range(6):
        entity_count = rng.randint(1, 3)
        entities: list[Entity] = []
        for e_idx in range(entity_count):
            field_count = rng.randint(1, 4)
            fields_list: list[Field] = []
            for f_idx in range(field_count):
                expr: Expression | None = None
                if f_idx == field_count - 1 and rng.choice([True, False]):
                    if rng.choice([True, False]):
                        expr = Expression(kind="opaque", name="dax", value=f"VAL_{case_idx}_{f_idx}")
                    else:
                        expr = Expression(kind="literal", value=rng.randint(-100, 100), data_type=DataType.INTEGER)
                fields_list.append(
                    Field(
                        name=f"Field_{e_idx}_{f_idx}",
                        data_type=rng.choice([DataType.STRING, DataType.INTEGER, DataType.DECIMAL]),
                        description="" if rng.choice([True, False]) else f"Desc_{case_idx}_{f_idx}",
                        expression=expr,
                    )
                )
            grain = Grain(fields=[fields_list[0].name]) if rng.choice([True, False]) else None
            entities.append(
                Entity(
                    name=f"Entity_{e_idx}",
                    fields=fields_list,
                    grain=grain,
                    description="" if rng.choice([True, False]) else f"Table_{e_idx}",
                )
            )
        metrics = [
            Metric(
                name=f"Metric_{m_idx}",
                expression=Expression(
                    kind="literal",
                    value=rng.choice([rng.randint(-(2**65), 2**65), round(rng.uniform(-1000.0, 1000.0), 4)]),
                    data_type=DataType.DECIMAL,
                ),
                data_type=DataType.DECIMAL,
                description=f"MDesc_{m_idx}",
            )
            for m_idx in range(rng.randint(0, 3))
        ]
        model = SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION,
            name=f"RandModel_{case_idx}",
            entities=entities,
            metrics=metrics,
            description=f"Rand_{case_idx}",
        )
        origin = rng.choice([OriginKind.TABLEAU, OriginKind.POWER_BI, OriginKind.UNKNOWN])

        py_sql = rust_projection.plan_sqlite_projection_python(
            model=model,
            tenant_id=f"tenant-rand-{case_idx}",
            origin_kind=origin,
            created_by="user:rand",
            owner="user:owner",
            observed_at=EPOCH,
        )
        rs_sql = rust_projection.resolve_sqlite_projection_plan(
            model=model,
            tenant_id=f"tenant-rand-{case_idx}",
            origin_kind=origin,
            created_by="user:rand",
            owner="user:owner",
            observed_at=EPOCH,
            config=cfg,
        )
        assert rs_sql == py_sql

        pres, inter, checksum = _three_ir(model, doc_id=f"doc-rand-{case_idx}")
        py_pg = rust_projection.plan_postgres_projection_python(
            semantic=model,
            presentation=pres,
            interaction=inter,
            declared_checksum=checksum,
            tenant_id=f"tenant-rand-{case_idx}",
            version_id=f"ver-{case_idx}",
            origin_kind=origin,
            created_by="user:rand",
            owner="user:owner",
            observed_at=EPOCH,
        )
        rs_pg = rust_projection.resolve_postgres_projection_plan(
            semantic=model,
            presentation=pres,
            interaction=inter,
            declared_checksum=checksum,
            tenant_id=f"tenant-rand-{case_idx}",
            version_id=f"ver-{case_idx}",
            origin_kind=origin,
            created_by="user:rand",
            owner="user:owner",
            observed_at=EPOCH,
            config=cfg,
        )
        assert rs_pg == py_pg


@pytest.mark.parametrize("limit", ["nodes", "memory"])
@pytest.mark.parametrize("stage", ["preflight", "encoding"])
def test_wide_mapping_admission_precedes_item_materialization(monkeypatch, limit, stage):
    class WideMapping(Mapping):
        def __len__(self):
            return 1000

        def __iter__(self):
            raise AssertionError("Mapping iterated before width admission.")

        def __getitem__(self, key):
            return None

    if limit == "nodes":
        monkeypatch.setattr(rust_projection, "MAX_NODES", 100)
    else:
        monkeypatch.setattr(rust_projection, "MAX_MEMORY_BYTES", 1, raising=False)
    model = SemanticModel(MODEL_SCHEMA_VERSION, "Wide")
    with pytest.raises(rust_projection.RustProjectionError, match=limit):
        if stage == "preflight":
            rust_projection._preflight_request((("wide", WideMapping()),), model, 16 * 1024 * 1024)
        else:
            rust_projection._encode_bounded_request((("wide", WideMapping()),), 16 * 1024 * 1024)


@pytest.mark.parametrize(("failure", "message"), [("timeout", "deadline"), ("crash", "binary failed"), ("flood", "output byte budget")])
def test_real_projection_worker_failure_cleanup(monkeypatch, failure, message):
    original = subprocess.Popen
    processes = []
    code = {
        "timeout": "import time; time.sleep(30)",
        "crash": "import sys; sys.exit(7)",
        "flood": "import sys; sys.stdout.buffer.write(b'x' * 1000000); sys.stdout.flush()",
    }[failure]

    def launch(args, **kwargs):
        process = original([sys.executable, "-c", code], **kwargs)
        processes.append(process)
        return process

    monkeypatch.setattr(subprocess, "Popen", launch)
    cfg = rust_projection.KnowledgeProjectionConfig(mode="rust", binary=BINARY,
                                                   timeout_seconds=0.15 if failure == "timeout" else 10.0,
                                                   max_output_bytes=512)
    with pytest.raises(rust_projection.RustProjectionError, match=message):
        rust_projection._invoke(b"{}", cfg)
    assert len(processes) == 1
    assert processes[0].poll() is not None
    assert processes[0].stdin.closed
    assert processes[0].stdout.closed
