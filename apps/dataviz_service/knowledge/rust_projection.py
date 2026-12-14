from __future__ import annotations

import hashlib
import json
import logging
import math
import os
import subprocess
import threading
import uuid
from collections.abc import Mapping
from dataclasses import dataclass, fields, is_dataclass
from datetime import UTC, datetime
from enum import StrEnum
from pathlib import Path
from typing import Any

from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.registry import canonical_semantic_checksum
from core.contracts.interaction_ir import InteractionIR
from core.contracts.knowledge import (
    SCHEMA_VERSION,
    AssetKind,
    AssetState,
    KnowledgeAsset,
    MetricCertification,
    MetricRegistryEntry,
    SemanticEntity,
    SemanticEntityType,
)
from core.contracts.presentation_ir import PresentationIR
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import Expression, Grain, Relationship, SemanticModel

PROTOCOL = 1
MODE_ENV = "DATAVIZ_KNOWLEDGE_PROJECTION_MODE"
BINARY_ENV = "DATAVIZ_KNOWLEDGE_PROJECTION_BINARY"
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_OUTPUT_BYTES = 32 * 1024 * 1024
MAX_MEMORY_BYTES = 128 * 1024 * 1024
MAX_NODES = 2_000_000
MAX_JSON_DEPTH = 128
MAX_AST_DEPTH = 64
MAX_ENTITIES = 2_048
MAX_FIELDS = 16_384
MAX_RELATIONSHIPS = 4_096
MAX_METRICS = 4_096
DEFAULT_TIMEOUT_SECONDS = 15.0
_MAX_INT_ABS = 10**4300
_UTF8_CHUNK_CHARS = 65_536

_RESPONSE_KEYS = frozenset(
    {
        "protocol",
        "status",
        "ir_checksum",
        "semantic_asset",
        "tables",
        "columns",
        "metric_assets",
        "semantic_entities",
        "metric_entries",
        "formula_node_paths",
        "dimension_node_paths",
    }
)
_ERROR_KEYS = frozenset({"protocol", "status", "code", "message"})
_VALIDATION_SAFE_MESSAGES = {
    "checksum_mismatch": "ir_version or canonical checksum does not match content",
    "doc_id_mismatch": "canonical version presentation/interaction document identity mismatch",
    "grain_too_long": "entity grain label exceeds 200 chars",
    "invalid_natural_key": "natural key node_path is invalid",
    "invalid_tenant": "tenant_id is invalid",
    "invalid_origin": "origin_kind is invalid",
    "invalid_created_by": "created_by principal is invalid",
    "invalid_owner": "owner principal is invalid",
    "invalid_display_name": "display_name is invalid",
    "description_too_long": "description exceeds 4000 chars",
    "duplicate_entity": "duplicate entity name in semantic model",
    "duplicate_field": "duplicate field name in entity",
    "duplicate_relationship": "duplicate relationship name in semantic model",
    "duplicate_metric": "duplicate metric name in semantic model",
    "incompatible_schema_version": "semantic model schema_version is incompatible",
    "invalid_ir_version": "ir_version must be a 64-char lowercase hex SHA-256",
}

logger = logging.getLogger(__name__)


class RustProjectionError(RuntimeError):
    pass


class RustProjectionUnsupported(RustProjectionError):
    pass


class RustProjectionValidationError(ValueError):
    pass


@dataclass(frozen=True)
class KnowledgeProjectionConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS
    max_input_bytes: int = MAX_INPUT_BYTES
    max_output_bytes: int = MAX_OUTPUT_BYTES

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Knowledge projection mode must be python, shadow or rust.")
        if (
            type(self.timeout_seconds) not in (int, float)
            or not math.isfinite(self.timeout_seconds)
            or not 0 < self.timeout_seconds <= DEFAULT_TIMEOUT_SECONDS
        ):
            raise ValueError("Knowledge projection timeout must be within (0, 15] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Knowledge projection binary must be an absolute server-owned path.")
        if type(self.max_input_bytes) is not int or not 256 <= self.max_input_bytes <= MAX_INPUT_BYTES:
            raise ValueError("Knowledge projection max_input_bytes is out of bounds.")
        if type(self.max_output_bytes) is not int or not 256 <= self.max_output_bytes <= MAX_OUTPUT_BYTES:
            raise ValueError("Knowledge projection max_output_bytes is out of bounds.")

    @classmethod
    def from_environment(cls) -> KnowledgeProjectionConfig:
        binary = os.environ.get(BINARY_ENV)
        return cls(
            mode=os.environ.get(MODE_ENV, "python"),
            binary=Path(binary) if binary else None,
        )


@dataclass(frozen=True)
class PlannedKnowledgeProjection:
    source_kind: str
    ir_checksum: str
    semantic_asset: KnowledgeAsset
    tables: tuple[KnowledgeAsset, ...]
    columns: tuple[KnowledgeAsset, ...]
    metric_assets: tuple[KnowledgeAsset, ...]
    semantic_entities: tuple[SemanticEntity, ...]
    metric_entries: tuple[MetricRegistryEntry, ...]
    formula_node_paths: tuple[str, ...] = ()
    dimension_node_paths: tuple[str, ...] = ()


def _stable_uuid(*parts: str) -> str:
    return str(uuid.uuid5(uuid.NAMESPACE_URL, "\x1f".join(parts)))


def _node_checksum(payload: Mapping[str, Any]) -> str:
    blob = json.dumps(
        payload,
        sort_keys=True,
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(blob).hexdigest()


def _grain_label(grain: Grain | None) -> str | None:
    if grain is None or not grain.fields:
        return None
    label = ",".join(grain.fields)
    if len(label) > 200:
        raise ValueError("entity grain label exceeds 200 chars")
    return label


def _sqlite_column_description(field_description: str, is_opaque: bool) -> str | None:
    if is_opaque:
        return "Opaque DAX calculated column; neutral execution unavailable." + (
            f" {field_description}" if field_description else ""
        )
    return field_description or None


def _build_python_plan(
    *,
    source_kind: str,
    model: SemanticModel,
    ir_checksum: str,
    semantic_asset: KnowledgeAsset,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
) -> PlannedKnowledgeProjection:
    payload = model.to_dict()
    entity_payloads = {item["name"]: item for item in payload.get("entities", [])}
    metric_payloads = {item["name"]: item for item in payload.get("metrics", [])}

    tables: list[KnowledgeAsset] = []
    columns: list[KnowledgeAsset] = []
    metric_assets: list[KnowledgeAsset] = []
    semantic_entities: list[SemanticEntity] = []
    metric_entries: list[MetricRegistryEntry] = []
    formula_paths: list[str] = []
    dimension_paths: list[str] = []

    for entity in model.entities:
        entity_payload = entity_payloads[entity.name]
        field_payloads = {item["name"]: item for item in entity_payload.get("fields", [])}
        table_path = f"entities/{entity.name}"
        table_key = f"{semantic_asset.asset_id}:{table_path}"
        tables.append(
            KnowledgeAsset(
                asset_id=_stable_uuid(tenant_id, AssetKind.TABLE.value, table_key),
                tenant_id=tenant_id,
                asset_kind=AssetKind.TABLE,
                natural_key=table_key,
                display_name=entity.name,
                description=entity.description or None,
                content_fingerprint=_node_checksum(entity_payload),
                origin_kind=origin_kind,
                first_seen_at=observed_at,
                last_seen_at=observed_at,
                created_by=created_by,
            )
        )
        semantic_entities.append(
            SemanticEntity(
                entity_id=_stable_uuid(tenant_id, "semantic_entity", ir_checksum, table_path),
                tenant_id=tenant_id,
                ir_version=ir_checksum,
                node_path=table_path,
                entity_type=SemanticEntityType.TABLE,
                grain=_grain_label(entity.grain),
                created_at=observed_at,
                created_by=created_by,
            )
        )
        for field in entity.fields:
            field_path = f"entities/{entity.name}/fields/{field.name}"
            field_key = f"{semantic_asset.asset_id}:{field_path}"
            is_opaque = field.expression is not None and field.expression.kind == "opaque"
            description = (
                _sqlite_column_description(field.description, is_opaque)
                if source_kind == "sqlite"
                else (field.description or None)
            )
            columns.append(
                KnowledgeAsset(
                    asset_id=_stable_uuid(tenant_id, AssetKind.COLUMN.value, field_key),
                    tenant_id=tenant_id,
                    asset_kind=AssetKind.COLUMN,
                    natural_key=field_key,
                    display_name=field.name,
                    description=description,
                    content_fingerprint=_node_checksum(field_payloads[field.name]),
                    origin_kind=origin_kind,
                    first_seen_at=observed_at,
                    last_seen_at=observed_at,
                    created_by=created_by,
                )
            )
            semantic_entities.append(
                SemanticEntity(
                    entity_id=_stable_uuid(
                        tenant_id, "semantic_entity", ir_checksum, field_path
                    ),
                    tenant_id=tenant_id,
                    ir_version=ir_checksum,
                    node_path=field_path,
                    entity_type=SemanticEntityType.COLUMN,
                    created_at=observed_at,
                    created_by=created_by,
                )
            )
            if source_kind == "sqlite":
                if field.expression is None:
                    dimension_paths.append(field_path)
                else:
                    formula_paths.append(f"{field_path}/expression")

    for relationship in model.relationships:
        relationship_path = f"relationships/{relationship.name}"
        semantic_entities.append(
            SemanticEntity(
                entity_id=_stable_uuid(
                    tenant_id, "semantic_entity", ir_checksum, relationship_path
                ),
                tenant_id=tenant_id,
                ir_version=ir_checksum,
                node_path=relationship_path,
                entity_type=SemanticEntityType.RELATIONSHIP,
                created_at=observed_at,
                created_by=created_by,
            )
        )

    for metric in model.metrics:
        metric_path = f"metrics/{metric.name}"
        metric_key = f"{semantic_asset.asset_id}:{metric_path}"
        metric_asset = KnowledgeAsset(
            asset_id=_stable_uuid(tenant_id, AssetKind.METRIC.value, metric_key),
            tenant_id=tenant_id,
            asset_kind=AssetKind.METRIC,
            natural_key=metric_key,
            display_name=metric.name,
            description=metric.description or None,
            content_fingerprint=_node_checksum(metric_payloads[metric.name]),
            origin_kind=origin_kind,
            first_seen_at=observed_at,
            last_seen_at=observed_at,
            created_by=created_by,
        )
        metric_assets.append(metric_asset)
        metric_entries.append(
            MetricRegistryEntry(
                metric_id=_stable_uuid(tenant_id, "metric", ir_checksum, metric_path),
                tenant_id=tenant_id,
                asset_id=metric_asset.asset_id,
                ir_version=ir_checksum,
                node_path=metric_path,
                metric_checksum=metric_asset.content_fingerprint,
                owner=owner,
                certification=MetricCertification.NONE,
                created_at=observed_at,
                created_by=created_by,
            )
        )

    return PlannedKnowledgeProjection(
        source_kind=source_kind,
        ir_checksum=ir_checksum,
        semantic_asset=semantic_asset,
        tables=tuple(tables),
        columns=tuple(columns),
        metric_assets=tuple(metric_assets),
        semantic_entities=tuple(semantic_entities),
        metric_entries=tuple(metric_entries),
        formula_node_paths=tuple(formula_paths),
        dimension_node_paths=tuple(dimension_paths),
    )


def plan_sqlite_projection_python(
    *,
    model: SemanticModel,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    expected_ir_version: str | None = None,
    semantic_asset_id_override: str | None = None,
) -> PlannedKnowledgeProjection:
    checksum = canonical_semantic_checksum(model)
    if expected_ir_version is not None and expected_ir_version != checksum:
        raise ValueError("ir_version does not match the canonical SemanticModel checksum")
    natural_key = f"semantic:{checksum}"
    asset_id = semantic_asset_id_override or _stable_uuid(tenant_id, "semantic_model", natural_key)
    semantic_asset = KnowledgeAsset(
        asset_id=asset_id,
        tenant_id=tenant_id,
        asset_kind=AssetKind.SEMANTIC_MODEL,
        natural_key=natural_key,
        display_name=model.name,
        description=model.description or None,
        content_fingerprint=checksum,
        origin_kind=origin_kind,
        first_seen_at=observed_at,
        last_seen_at=observed_at,
        created_by=created_by,
    )
    return _build_python_plan(
        source_kind="sqlite",
        model=model,
        ir_checksum=checksum,
        semantic_asset=semantic_asset,
        tenant_id=tenant_id,
        origin_kind=origin_kind,
        created_by=created_by,
        owner=owner,
        observed_at=observed_at,
    )


def plan_postgres_projection_python(
    *,
    semantic: SemanticModel,
    presentation: PresentationIR,
    interaction: InteractionIR,
    declared_checksum: str,
    tenant_id: str,
    version_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    semantic_asset_id_override: str | None = None,
) -> PlannedKnowledgeProjection:
    del version_id
    if presentation.doc_id != interaction.doc_id:
        raise ValueError("canonical version presentation/interaction document identity mismatch")
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    if declared_checksum != checksum:
        raise ValueError("canonical version checksum does not match its durable three-IR content")
    natural_key = f"semantic:{checksum}"
    asset_id = semantic_asset_id_override or _stable_uuid(tenant_id, "semantic_model", checksum)
    semantic_asset = KnowledgeAsset(
        asset_id=asset_id,
        tenant_id=tenant_id,
        asset_kind=AssetKind.SEMANTIC_MODEL,
        natural_key=natural_key,
        display_name=semantic.name,
        description=semantic.description or None,
        content_fingerprint=checksum,
        origin_kind=origin_kind,
        first_seen_at=observed_at,
        last_seen_at=observed_at,
        created_by=created_by,
    )
    return _build_python_plan(
        source_kind="postgres",
        model=semantic,
        ir_checksum=checksum,
        semantic_asset=semantic_asset,
        tenant_id=tenant_id,
        origin_kind=origin_kind,
        created_by=created_by,
        owner=owner,
        observed_at=observed_at,
    )


def _reject_constant(token: str) -> None:
    raise ValueError(token)


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise ValueError("Nonfinite JSON number")
    return value


def _strict_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate JSON key")
        result[key] = value
    return result


def _is_sha256_hex(value: Any) -> bool:
    return (
        type(value) is str
        and len(value) == 64
        and all(ch in "0123456789abcdef" for ch in value)
    )


_PRE_VALUE = 0
_PRE_KEY = 1
_PRE_EXIT = 2

_ENC_VALUE = 0
_ENC_KEY = 1
_ENC_RAW = 2


def _coerce_mapping_key(key: Any) -> str:
    if isinstance(key, StrEnum):
        return str(key.value)
    if type(key) is str:
        return key
    raise RustProjectionUnsupported("Knowledge projection request contains unsupported mapping key.")


def _bounded_utf8_len(text: str, remaining_bytes: int) -> int:
    if len(text) > remaining_bytes:
        raise RustProjectionError("Knowledge projection input byte budget exceeded.")
    total = 0
    for idx in range(0, len(text), _UTF8_CHUNK_CHARS):
        chunk = text[idx : idx + _UTF8_CHUNK_CHARS]
        try:
            total += len(chunk.encode("utf-8"))
        except UnicodeEncodeError as exc:
            raise RustProjectionUnsupported("Knowledge projection request is unsupported.") from exc
        if total > remaining_bytes:
            raise RustProjectionError("Knowledge projection input byte budget exceeded.")
    return total


def _preflight_cardinality(semantic: SemanticModel) -> None:
    if len(semantic.entities) > MAX_ENTITIES:
        raise RustProjectionError("Knowledge projection entity cardinality budget exceeded.")
    total_fields = 0
    for entity in semantic.entities:
        total_fields += len(entity.fields)
        if total_fields > MAX_FIELDS:
            raise RustProjectionError("Knowledge projection field cardinality budget exceeded.")
    if len(semantic.relationships) > MAX_RELATIONSHIPS:
        raise RustProjectionError("Knowledge projection relationship cardinality budget exceeded.")
    if len(semantic.metrics) > MAX_METRICS:
        raise RustProjectionError("Knowledge projection metric cardinality budget exceeded.")


def _admit_pending(pending: int, additional: int, nodes: int, input_bytes: int) -> None:
    if pending + additional + nodes > MAX_NODES:
        raise RustProjectionError("Knowledge projection nodes budget exceeded.")
    if (pending + additional) * 128 + input_bytes > MAX_MEMORY_BYTES:
        raise RustProjectionError("Knowledge projection estimated memory budget exceeded.")


def _preflight_request(
    root_fields: tuple[tuple[str, Any], ...],
    semantic: SemanticModel,
    max_input_bytes: int,
) -> None:
    _preflight_cardinality(semantic)
    nodes = 1
    estimated_bytes = 2 + (len(root_fields) - 1 if root_fields else 0)
    if estimated_bytes > max_input_bytes:
        raise RustProjectionError("Knowledge projection input byte budget exceeded.")

    active_ids: set[int] = set()
    stack: list[tuple[int, Any, int, int]] = []
    for key, val in reversed(root_fields):
        stack.append((_PRE_VALUE, val, 2, 0))
        stack.append((_PRE_KEY, key, 2, 0))

    while stack:
        op, item, json_depth, ast_depth = stack.pop()
        if op == _PRE_EXIT:
            active_ids.discard(item)
            continue

        nodes += 1
        if nodes > MAX_NODES:
            raise RustProjectionError("Knowledge projection node budget exceeded.")

        if op == _PRE_KEY:
            key_str = _coerce_mapping_key(item)
            remaining = max_input_bytes - estimated_bytes - 3
            if remaining < 0:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            estimated_bytes += _bounded_utf8_len(key_str, remaining) + 3
            continue

        if item is None:
            estimated_bytes += 4
        elif isinstance(item, bool):
            estimated_bytes += 4 if item else 5
        elif isinstance(item, StrEnum) or type(item) is str:
            text = str(item.value) if isinstance(item, StrEnum) else item
            remaining = max_input_bytes - estimated_bytes - 2
            if remaining < 0:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            estimated_bytes += _bounded_utf8_len(text, remaining) + 2
        elif type(item) is int:
            abs_v = -item if item < 0 else item
            if abs_v >= _MAX_INT_ABS:
                raise RustProjectionUnsupported("Knowledge projection request contains oversized integer.")
            min_digits = (
                1
                if item == 0
                else ((abs_v.bit_length() - 1) * 30102) // 100000 + 1 + (1 if item < 0 else 0)
            )
            estimated_bytes += min_digits
        elif type(item) is float:
            if not math.isfinite(item):
                raise RustProjectionUnsupported("Knowledge projection request contains nonfinite float.")
            estimated_bytes += 3
        elif type(item) in (list, tuple):
            if json_depth > MAX_JSON_DEPTH:
                raise RustProjectionError("Knowledge projection JSON depth budget exceeded.")
            obj_id = id(item)
            if obj_id in active_ids:
                raise RustProjectionUnsupported("Knowledge projection request contains a reference cycle.")
            estimated_bytes += 2 + (len(item) - 1 if item else 0)
            if estimated_bytes > max_input_bytes:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            _admit_pending(len(stack), len(item) + 1, nodes, max_input_bytes)
            active_ids.add(obj_id)
            stack.append((_PRE_EXIT, obj_id, 0, 0))
            next_json_depth = json_depth + 1
            for elem in reversed(item):
                stack.append((_PRE_VALUE, elem, next_json_depth, ast_depth))
            continue
        elif is_dataclass(item) and not isinstance(item, type):
            if json_depth > MAX_JSON_DEPTH:
                raise RustProjectionError("Knowledge projection JSON depth budget exceeded.")
            is_expr = isinstance(item, Expression)
            next_ast_depth = ast_depth + 1 if is_expr else 0
            if next_ast_depth > MAX_AST_DEPTH:
                raise RustProjectionError("Knowledge projection AST depth budget exceeded.")
            obj_id = id(item)
            if obj_id in active_ids:
                raise RustProjectionUnsupported("Knowledge projection request contains a reference cycle.")
            dc_fields = tuple(
                f
                for f in fields(item)
                if not (
                    isinstance(item, Relationship)
                    and f.name == "join_key_mode"
                    and item.join_key_mode == "exact"
                )
            )
            estimated_bytes += 2 + (len(dc_fields) - 1 if dc_fields else 0)
            if estimated_bytes > max_input_bytes:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            _admit_pending(len(stack), len(dc_fields) * 2 + 1, nodes, max_input_bytes)
            active_ids.add(obj_id)
            stack.append((_PRE_EXIT, obj_id, 0, 0))
            next_json_depth = json_depth + 1
            for dc_field in reversed(dc_fields):
                child_ast = next_ast_depth if (is_expr and dc_field.name == "children") else 0
                stack.append((_PRE_VALUE, getattr(item, dc_field.name), next_json_depth, child_ast))
                stack.append((_PRE_KEY, dc_field.name, next_json_depth, 0))
            continue
        elif isinstance(item, Mapping):
            if json_depth > MAX_JSON_DEPTH:
                raise RustProjectionError("Knowledge projection JSON depth budget exceeded.")
            obj_id = id(item)
            if obj_id in active_ids:
                raise RustProjectionUnsupported("Knowledge projection request contains a reference cycle.")
            _admit_pending(len(stack), len(item) * 2 + 1, nodes, max_input_bytes)
            estimated_bytes += 2 + (len(item) - 1 if item else 0)
            if estimated_bytes > max_input_bytes:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            entries = list(item.items())
            active_ids.add(obj_id)
            stack.append((_PRE_EXIT, obj_id, 0, 0))
            next_json_depth = json_depth + 1
            for map_key, map_val in reversed(entries):
                stack.append((_PRE_VALUE, map_val, next_json_depth, 0))
                stack.append((_PRE_KEY, map_key, next_json_depth, 0))
            continue
        else:
            raise RustProjectionUnsupported("Knowledge projection request contains unsupported value.")

        if estimated_bytes > max_input_bytes:
            raise RustProjectionError("Knowledge projection input byte budget exceeded.")


class _BoundedJsonBuffer:
    def __init__(self, max_bytes: int) -> None:
        self.max_bytes = max_bytes
        self.buf = bytearray()

    def write_raw(self, data: bytes) -> None:
        if len(self.buf) + len(data) > self.max_bytes:
            raise RustProjectionError("Knowledge projection input byte budget exceeded.")
        self.buf.extend(data)

    def write_str(self, text: str) -> None:
        if len(text) + 2 > self.max_bytes - len(self.buf):
            raise RustProjectionError("Knowledge projection input byte budget exceeded.")
        self.write_raw(b'"')
        for idx in range(0, len(text), _UTF8_CHUNK_CHARS):
            chunk = text[idx : idx + _UTF8_CHUNK_CHARS]
            try:
                encoded = json.dumps(chunk, ensure_ascii=False, allow_nan=False).encode("utf-8")
            except (TypeError, ValueError, UnicodeError) as exc:
                raise RustProjectionUnsupported("Knowledge projection request is unsupported.") from exc
            inner = encoded[1:-1]
            if len(self.buf) + len(inner) + 1 > self.max_bytes:
                raise RustProjectionError("Knowledge projection input byte budget exceeded.")
            self.buf.extend(inner)
        self.write_raw(b'"')


def _encode_bounded_request(
    root_fields: tuple[tuple[str, Any], ...],
    max_input_bytes: int,
) -> bytes:
    buf = _BoundedJsonBuffer(max_input_bytes)
    buf.write_raw(b"{")
    stack: list[tuple[int, Any]] = [(_ENC_RAW, b"}")]
    for idx in range(len(root_fields) - 1, -1, -1):
        key, val = root_fields[idx]
        stack.append((_ENC_VALUE, val))
        stack.append((_ENC_KEY, key))
        if idx > 0:
            stack.append((_ENC_RAW, b","))

    nodes = 1
    while stack:
        op, item = stack.pop()
        if op == _ENC_RAW:
            buf.write_raw(item)
            continue
        nodes += 1
        if nodes > MAX_NODES:
            raise RustProjectionError("Knowledge projection nodes budget exceeded.")
        if op == _ENC_KEY:
            buf.write_str(_coerce_mapping_key(item))
            buf.write_raw(b":")
            continue
        if item is None:
            buf.write_raw(b"null")
        elif isinstance(item, bool):
            buf.write_raw(b"true" if item else b"false")
        elif isinstance(item, StrEnum):
            buf.write_str(str(item.value))
        elif type(item) is str:
            buf.write_str(item)
        elif type(item) is int:
            if abs(item) >= _MAX_INT_ABS:
                raise RustProjectionUnsupported("Knowledge projection request contains oversized integer.")
            buf.write_raw(str(item).encode("ascii"))
        elif type(item) is float:
            if not math.isfinite(item):
                raise RustProjectionUnsupported("Knowledge projection request contains nonfinite float.")
            buf.write_raw(json.dumps(item, allow_nan=False).encode("ascii"))
        elif type(item) in (list, tuple):
            _admit_pending(len(stack), len(item) * 2 + 1, nodes, max_input_bytes)
            buf.write_raw(b"[")
            stack.append((_ENC_RAW, b"]"))
            for idx in range(len(item) - 1, -1, -1):
                stack.append((_ENC_VALUE, item[idx]))
                if idx > 0:
                    stack.append((_ENC_RAW, b","))
        elif is_dataclass(item) and not isinstance(item, type):
            dc_fields = tuple(
                f
                for f in fields(item)
                if not (
                    isinstance(item, Relationship)
                    and f.name == "join_key_mode"
                    and item.join_key_mode == "exact"
                )
            )
            _admit_pending(len(stack), len(dc_fields) * 3 + 1, nodes, max_input_bytes)
            buf.write_raw(b"{")
            stack.append((_ENC_RAW, b"}"))
            for idx in range(len(dc_fields) - 1, -1, -1):
                dc_field = dc_fields[idx]
                stack.append((_ENC_VALUE, getattr(item, dc_field.name)))
                stack.append((_ENC_KEY, dc_field.name))
                if idx > 0:
                    stack.append((_ENC_RAW, b","))
        elif isinstance(item, Mapping):
            _admit_pending(len(stack), len(item) * 3 + 1, nodes, max_input_bytes)
            buf.write_raw(b"{")
            stack.append((_ENC_RAW, b"}"))
            entries = list(item.items())
            for idx in range(len(entries) - 1, -1, -1):
                map_key, map_val = entries[idx]
                stack.append((_ENC_VALUE, map_val))
                stack.append((_ENC_KEY, map_key))
                if idx > 0:
                    stack.append((_ENC_RAW, b","))
        else:
            raise RustProjectionUnsupported("Knowledge projection request contains unsupported value.")

    return bytes(buf.buf)


def _request_bytes(
    *,
    source_kind: str,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    canonical_version_id: str | None,
    expected_ir_version: str | None,
    semantic_asset_id_override: str | None,
    semantic: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    config: KnowledgeProjectionConfig,
) -> bytes:
    root_fields = (
        ("protocol", PROTOCOL),
        ("source_kind", source_kind),
        ("tenant_id", tenant_id),
        ("origin_kind", origin_kind.value),
        ("created_by", created_by),
        ("owner", owner),
        ("observed_at", observed_at.astimezone(UTC).isoformat()),
        ("canonical_version_id", canonical_version_id),
        ("expected_ir_version", expected_ir_version),
        ("semantic_asset_id_override", semantic_asset_id_override),
        ("semantic_model", semantic),
        ("presentation_ir", presentation),
        ("interaction_ir", interaction),
    )
    _preflight_request(root_fields, semantic, config.max_input_bytes)
    return _encode_bounded_request(root_fields, config.max_input_bytes)


def _invoke(payload: bytes, config: KnowledgeProjectionConfig) -> bytes:
    binary = config.binary
    if (
        binary is None
        or not binary.is_absolute()
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustProjectionError("Knowledge projection server binary is unavailable.")
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    output: list[bytes] = []
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            shell=False,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise RustProjectionError("Knowledge projection binary could not start.") from exc
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout

    def write_input() -> None:
        try:
            remaining = memoryview(payload)
            while remaining:
                written = stdin.write(remaining)
                if written is None or written <= 0:
                    break
                remaining = remaining[written:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, config.max_output_bytes + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > config.max_output_bytes:
                    process.kill()
                    break
        except (OSError, ValueError):
            pass
        finally:
            output.append(bytes(buffer))

    writer = threading.Thread(target=write_input, daemon=True)
    reader = threading.Thread(target=read_output, daemon=True)
    writer.start()
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=config.timeout_seconds)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustProjectionError("Knowledge projection deadline exceeded.")
    if not output or len(output[0]) > config.max_output_bytes:
        raise RustProjectionError("Knowledge projection output byte budget exceeded.")
    if process.returncode != 0:
        raise RustProjectionError("Knowledge projection binary failed.")
    return output[0]


def _parse_response(response: bytes, *, config: KnowledgeProjectionConfig) -> dict[str, Any]:
    if len(response) > config.max_output_bytes:
        raise RustProjectionError("Knowledge projection output byte budget exceeded.")
    try:
        decoded = json.loads(
            response,
            object_pairs_hook=_strict_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustProjectionError("Knowledge projection returned malformed JSON.") from exc
    if (
        not isinstance(decoded, dict)
        or type(decoded.get("protocol")) is not int
        or decoded["protocol"] != PROTOCOL
        or type(decoded.get("status")) is not str
    ):
        raise RustProjectionError("Knowledge projection returned an invalid envelope.")
    status = decoded["status"]
    if status in {"rejected", "invalid", "bounds", "unsupported"}:
        if set(decoded) != _ERROR_KEYS or type(decoded.get("code")) is not str:
            raise RustProjectionError("Knowledge projection returned malformed error envelope.")
        code = decoded["code"]
        if status == "unsupported":
            raise RustProjectionUnsupported("Rust knowledge projection does not support this request.")
        if code in _VALIDATION_SAFE_MESSAGES:
            raise RustProjectionValidationError(_VALIDATION_SAFE_MESSAGES[code])
        raise RustProjectionError(f"Rust knowledge projection returned {status}.")
    if status != "ok" or set(decoded) != _RESPONSE_KEYS:
        raise RustProjectionError("Knowledge projection returned an unexpected response shape.")
    return decoded


def _verify_and_build_plan(
    raw: dict[str, Any],
    *,
    source_kind: str,
    model: SemanticModel,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    expected_ir_checksum: str | None,
    semantic_asset_id_override: str | None,
) -> PlannedKnowledgeProjection:
    ir_checksum = raw["ir_checksum"]
    if not _is_sha256_hex(ir_checksum):
        raise RustProjectionError("Rust knowledge projection returned invalid ir_checksum.")
    if expected_ir_checksum is not None and ir_checksum != expected_ir_checksum:
        raise RustProjectionError("Rust knowledge projection ir_checksum disagrees with expected version.")

    model_payload = model.to_dict()
    entity_payloads = {item["name"]: item for item in model_payload["entities"]}
    metric_payloads = {item["name"]: item for item in model_payload["metrics"]}
    semantic_seed = f"semantic:{ir_checksum}" if source_kind == "sqlite" else ir_checksum
    expected_semantic_id = semantic_asset_id_override or _stable_uuid(
        tenant_id, "semantic_model", semantic_seed
    )

    try:
        semantic_asset = KnowledgeAsset.model_validate(raw["semantic_asset"])
        tables_raw = raw["tables"]
        columns_raw = raw["columns"]
        metric_assets_raw = raw["metric_assets"]
        entities_raw = raw["semantic_entities"]
        metric_entries_raw = raw["metric_entries"]
        formula_paths_raw = raw["formula_node_paths"]
        dimension_paths_raw = raw["dimension_node_paths"]
        if not all(
            isinstance(seq, list)
            for seq in (
                tables_raw,
                columns_raw,
                metric_assets_raw,
                entities_raw,
                metric_entries_raw,
                formula_paths_raw,
                dimension_paths_raw,
            )
        ):
            raise RustProjectionError("Rust knowledge projection plan lists must be arrays.")
        tables = tuple(KnowledgeAsset.model_validate(item) for item in tables_raw)
        columns = tuple(KnowledgeAsset.model_validate(item) for item in columns_raw)
        metric_assets = tuple(KnowledgeAsset.model_validate(item) for item in metric_assets_raw)
        semantic_entities = tuple(SemanticEntity.model_validate(item) for item in entities_raw)
        metric_entries = tuple(MetricRegistryEntry.model_validate(item) for item in metric_entries_raw)
    except RustProjectionError:
        raise
    except Exception as exc:
        raise RustProjectionError("Rust knowledge projection returned invalid contract record.") from exc

    expected_ts = observed_at.astimezone(UTC)
    if (
        semantic_asset.asset_id != expected_semantic_id
        or semantic_asset.schema_version != SCHEMA_VERSION
        or semantic_asset.tenant_id != tenant_id
        or semantic_asset.asset_kind is not AssetKind.SEMANTIC_MODEL
        or semantic_asset.natural_key != f"semantic:{ir_checksum}"
        or semantic_asset.display_name != model.name
        or semantic_asset.description != (model.description or None)
        or semantic_asset.content_fingerprint != ir_checksum
        or semantic_asset.origin_kind is not origin_kind
        or semantic_asset.state is not AssetState.ACTIVE
        or semantic_asset.first_seen_at.astimezone(UTC) != expected_ts
        or semantic_asset.last_seen_at.astimezone(UTC) != expected_ts
        or semantic_asset.created_by != created_by
        or (
            semantic_asset_id_override is not None
            and semantic_asset.asset_id != semantic_asset_id_override
        )
    ):
        raise RustProjectionError("Rust knowledge projection semantic_asset coherence check failed.")

    expected_total_fields = sum(len(entity.fields) for entity in model.entities)
    if len(tables) != len(model.entities) or len(columns) != expected_total_fields:
        raise RustProjectionError("Rust knowledge projection table/column count mismatch.")
    if len(metric_assets) != len(model.metrics) or len(metric_entries) != len(model.metrics):
        raise RustProjectionError("Rust knowledge projection metric count mismatch.")
    expected_entity_count = len(model.entities) + expected_total_fields + len(model.relationships)
    if len(semantic_entities) != expected_entity_count:
        raise RustProjectionError("Rust knowledge projection semantic_entity count mismatch.")

    expected_formula_paths: list[str] = []
    expected_dimension_paths: list[str] = []
    column_index = 0
    entity_index = 0

    for table_index, entity in enumerate(model.entities):
        table_asset = tables[table_index]
        table_path = f"entities/{entity.name}"
        table_payload = entity_payloads[entity.name]
        field_payloads = {item["name"]: item for item in table_payload["fields"]}
        if (
            table_asset.asset_id != _stable_uuid(tenant_id, "table", table_asset.natural_key)
            or table_asset.content_fingerprint != _node_checksum(table_payload)
            or table_asset.tenant_id != tenant_id
            or table_asset.asset_kind is not AssetKind.TABLE
            or table_asset.natural_key != f"{semantic_asset.asset_id}:{table_path}"
            or table_asset.display_name != entity.name
            or table_asset.description != (entity.description or None)
            or table_asset.origin_kind is not origin_kind
            or table_asset.state is not AssetState.ACTIVE
            or table_asset.first_seen_at.astimezone(UTC) != expected_ts
            or table_asset.last_seen_at.astimezone(UTC) != expected_ts
            or table_asset.created_by != created_by
        ):
            raise RustProjectionError("Rust knowledge projection table asset coherence check failed.")
        table_entity = semantic_entities[entity_index]
        entity_index += 1
        expected_grain = _grain_label(entity.grain)
        if (
            table_entity.entity_id != _stable_uuid(tenant_id, "semantic_entity", ir_checksum, table_path)
            or table_entity.tenant_id != tenant_id
            or table_entity.ir_version != ir_checksum
            or table_entity.node_path != table_path
            or table_entity.entity_type is not SemanticEntityType.TABLE
            or table_entity.grain != expected_grain
            or table_entity.created_at.astimezone(UTC) != expected_ts
            or table_entity.created_by != created_by
        ):
            raise RustProjectionError("Rust knowledge projection table entity coherence check failed.")

        for field in entity.fields:
            field_path = f"entities/{entity.name}/fields/{field.name}"
            column_asset = columns[column_index]
            column_index += 1
            is_opaque = field.expression is not None and field.expression.kind == "opaque"
            expected_desc = (
                _sqlite_column_description(field.description, is_opaque)
                if source_kind == "sqlite"
                else (field.description or None)
            )
            if (
                column_asset.asset_id != _stable_uuid(tenant_id, "column", column_asset.natural_key)
                or column_asset.content_fingerprint != _node_checksum(field_payloads[field.name])
                or column_asset.tenant_id != tenant_id
                or column_asset.asset_kind is not AssetKind.COLUMN
                or column_asset.natural_key != f"{semantic_asset.asset_id}:{field_path}"
                or column_asset.display_name != field.name
                or column_asset.description != expected_desc
                or column_asset.origin_kind is not origin_kind
                or column_asset.state is not AssetState.ACTIVE
                or column_asset.first_seen_at.astimezone(UTC) != expected_ts
                or column_asset.last_seen_at.astimezone(UTC) != expected_ts
                or column_asset.created_by != created_by
            ):
                raise RustProjectionError("Rust knowledge projection column asset coherence check failed.")
            column_entity = semantic_entities[entity_index]
            entity_index += 1
            if (
                column_entity.entity_id != _stable_uuid(tenant_id, "semantic_entity", ir_checksum, field_path)
                or column_entity.tenant_id != tenant_id
                or column_entity.ir_version != ir_checksum
                or column_entity.node_path != field_path
                or column_entity.entity_type is not SemanticEntityType.COLUMN
                or column_entity.grain is not None
                or column_entity.created_at.astimezone(UTC) != expected_ts
                or column_entity.created_by != created_by
            ):
                raise RustProjectionError("Rust knowledge projection column entity coherence check failed.")
            if source_kind == "sqlite":
                if field.expression is None:
                    expected_dimension_paths.append(field_path)
                else:
                    expected_formula_paths.append(f"{field_path}/expression")

    for relationship in model.relationships:
        rel_path = f"relationships/{relationship.name}"
        rel_entity = semantic_entities[entity_index]
        entity_index += 1
        if (
            rel_entity.entity_id != _stable_uuid(tenant_id, "semantic_entity", ir_checksum, rel_path)
            or rel_entity.tenant_id != tenant_id
            or rel_entity.ir_version != ir_checksum
            or rel_entity.node_path != rel_path
            or rel_entity.entity_type is not SemanticEntityType.RELATIONSHIP
            or rel_entity.grain is not None
            or rel_entity.created_at.astimezone(UTC) != expected_ts
            or rel_entity.created_by != created_by
        ):
            raise RustProjectionError("Rust knowledge projection relationship entity coherence check failed.")

    for metric_index, metric in enumerate(model.metrics):
        metric_path = f"metrics/{metric.name}"
        metric_asset = metric_assets[metric_index]
        metric_entry = metric_entries[metric_index]
        if (
            metric_asset.asset_id != _stable_uuid(tenant_id, "metric", metric_asset.natural_key)
            or metric_asset.content_fingerprint != _node_checksum(metric_payloads[metric.name])
            or metric_asset.tenant_id != tenant_id
            or metric_asset.asset_kind is not AssetKind.METRIC
            or metric_asset.natural_key != f"{semantic_asset.asset_id}:{metric_path}"
            or metric_asset.display_name != metric.name
            or metric_asset.description != (metric.description or None)
            or metric_asset.origin_kind is not origin_kind
            or metric_asset.state is not AssetState.ACTIVE
            or metric_asset.first_seen_at.astimezone(UTC) != expected_ts
            or metric_asset.last_seen_at.astimezone(UTC) != expected_ts
            or metric_asset.created_by != created_by
        ):
            raise RustProjectionError("Rust knowledge projection metric asset coherence check failed.")
        if (
            metric_entry.metric_id != _stable_uuid(tenant_id, "metric", ir_checksum, metric_path)
            or metric_entry.tenant_id != tenant_id
            or metric_entry.asset_id != metric_asset.asset_id
            or metric_entry.ir_version != ir_checksum
            or metric_entry.node_path != metric_path
            or metric_entry.metric_checksum != metric_asset.content_fingerprint
            or metric_entry.owner != owner
            or metric_entry.certification is not MetricCertification.NONE
            or metric_entry.certified_by is not None
            or metric_entry.certified_at is not None
            or metric_entry.grain is not None
            or metric_entry.default_filter_context is not None
            or metric_entry.created_at.astimezone(UTC) != expected_ts
            or metric_entry.created_by != created_by
        ):
            raise RustProjectionError("Rust knowledge projection metric entry coherence check failed.")

    if source_kind == "sqlite":
        if tuple(formula_paths_raw) != tuple(expected_formula_paths) or tuple(dimension_paths_raw) != tuple(
            expected_dimension_paths
        ):
            raise RustProjectionError("Rust knowledge projection field path partition mismatch.")
    elif formula_paths_raw or dimension_paths_raw:
        raise RustProjectionError("Postgres knowledge projection must not emit SQLite path partitions.")

    return PlannedKnowledgeProjection(
        source_kind=source_kind,
        ir_checksum=ir_checksum,
        semantic_asset=semantic_asset,
        tables=tables,
        columns=columns,
        metric_assets=metric_assets,
        semantic_entities=semantic_entities,
        metric_entries=metric_entries,
        formula_node_paths=tuple(formula_paths_raw),
        dimension_node_paths=tuple(dimension_paths_raw),
    )


def _plan_native(
    *,
    source_kind: str,
    semantic: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    canonical_version_id: str | None,
    expected_ir_version: str | None,
    semantic_asset_id_override: str | None,
    config: KnowledgeProjectionConfig,
) -> PlannedKnowledgeProjection:
    payload = _request_bytes(
        source_kind=source_kind,
        tenant_id=tenant_id,
        origin_kind=origin_kind,
        created_by=created_by,
        owner=owner,
        observed_at=observed_at,
        canonical_version_id=canonical_version_id,
        expected_ir_version=expected_ir_version,
        semantic_asset_id_override=semantic_asset_id_override,
        semantic=semantic,
        presentation=presentation,
        interaction=interaction,
        config=config,
    )
    if source_kind == "sqlite":
        trusted_checksum = canonical_semantic_checksum(semantic)
    else:
        if presentation is None or interaction is None or presentation.doc_id != interaction.doc_id:
            raise RustProjectionValidationError("Canonical document identity mismatch.")
        trusted_checksum = publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
        )
    if expected_ir_version is not None and expected_ir_version != trusted_checksum:
        raise RustProjectionValidationError("Canonical checksum does not match content.")
    decoded = _parse_response(_invoke(payload, config), config=config)
    return _verify_and_build_plan(
        decoded,
        source_kind=source_kind,
        model=semantic,
        tenant_id=tenant_id,
        origin_kind=origin_kind,
        created_by=created_by,
        owner=owner,
        observed_at=observed_at,
        expected_ir_checksum=trusted_checksum,
        semantic_asset_id_override=semantic_asset_id_override,
    )


def _plans_equal(left: PlannedKnowledgeProjection, right: PlannedKnowledgeProjection) -> bool:
    return left == right


def _log_shadow_status(
    *,
    source_kind: str,
    status: str,
    identical: bool,
    plan: PlannedKnowledgeProjection | None,
) -> None:
    asset_count = 0 if plan is None else 1 + len(plan.tables) + len(plan.columns) + len(plan.metric_assets)
    entity_count = 0 if plan is None else len(plan.semantic_entities)
    metric_count = 0 if plan is None else len(plan.metric_entries)
    logger.info(
        "knowledge_projection_shadow_status",
        extra={
            "source_kind": source_kind,
            "status": status,
            "identical": identical,
            "asset_count": asset_count,
            "entity_count": entity_count,
            "metric_count": metric_count,
        },
    )


def resolve_sqlite_projection_plan(
    *,
    model: SemanticModel,
    tenant_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    expected_ir_version: str | None = None,
    semantic_asset_id_override: str | None = None,
    config: KnowledgeProjectionConfig | None = None,
) -> PlannedKnowledgeProjection:
    config_exc: Exception | None = None
    active: KnowledgeProjectionConfig | None = config
    if active is None:
        env_mode = os.environ.get(MODE_ENV, "python")
        if env_mode == "python":
            return plan_sqlite_projection_python(
                model=model,
                tenant_id=tenant_id,
                origin_kind=origin_kind,
                created_by=created_by,
                owner=owner,
                observed_at=observed_at,
                expected_ir_version=expected_ir_version,
                semantic_asset_id_override=semantic_asset_id_override,
            )
        try:
            active = KnowledgeProjectionConfig.from_environment()
        except Exception as exc:
            if env_mode != "shadow":
                raise
            config_exc = exc

    if active is not None and active.mode == "python":
        return plan_sqlite_projection_python(
            model=model,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            expected_ir_version=expected_ir_version,
            semantic_asset_id_override=semantic_asset_id_override,
        )
    if active is not None and active.mode == "rust":
        return _plan_native(
            source_kind="sqlite",
            semantic=model,
            presentation=None,
            interaction=None,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            canonical_version_id=None,
            expected_ir_version=expected_ir_version,
            semantic_asset_id_override=semantic_asset_id_override,
            config=active,
        )

    py_plan: PlannedKnowledgeProjection | None = None
    py_exc: Exception | None = None
    try:
        py_plan = plan_sqlite_projection_python(
            model=model,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            expected_ir_version=expected_ir_version,
            semantic_asset_id_override=semantic_asset_id_override,
        )
    except Exception as exc:
        py_exc = exc

    native_plan: PlannedKnowledgeProjection | None = None
    native_exc: Exception | None = config_exc
    if native_exc is None:
        assert active is not None
        try:
            native_plan = _plan_native(
                source_kind="sqlite",
                semantic=model,
                presentation=None,
                interaction=None,
                tenant_id=tenant_id,
                origin_kind=origin_kind,
                created_by=created_by,
                owner=owner,
                observed_at=observed_at,
                canonical_version_id=None,
                expected_ir_version=expected_ir_version,
                semantic_asset_id_override=semantic_asset_id_override,
                config=active,
            )
        except Exception as exc:
            native_exc = exc

    if py_exc is not None:
        identical = (
            config_exc is None
            and native_exc is not None
            and not isinstance(native_exc, RustProjectionError)
        )
        _log_shadow_status(
            source_kind="sqlite",
            status="python_error",
            identical=identical,
            plan=None,
        )
        raise py_exc

    assert py_plan is not None
    identical = (
        config_exc is None
        and native_exc is None
        and native_plan is not None
        and _plans_equal(py_plan, native_plan)
    )
    _log_shadow_status(
        source_kind="sqlite",
        status="ok" if native_exc is None else "rust_error",
        identical=identical,
        plan=py_plan,
    )
    return py_plan


def resolve_postgres_projection_plan(
    *,
    semantic: SemanticModel,
    presentation: PresentationIR,
    interaction: InteractionIR,
    declared_checksum: str,
    tenant_id: str,
    version_id: str,
    origin_kind: OriginKind,
    created_by: str,
    owner: str,
    observed_at: datetime,
    semantic_asset_id_override: str | None = None,
    config: KnowledgeProjectionConfig | None = None,
) -> PlannedKnowledgeProjection:
    config_exc: Exception | None = None
    active: KnowledgeProjectionConfig | None = config
    if active is None:
        env_mode = os.environ.get(MODE_ENV, "python")
        if env_mode == "python":
            return plan_postgres_projection_python(
                semantic=semantic,
                presentation=presentation,
                interaction=interaction,
                declared_checksum=declared_checksum,
                tenant_id=tenant_id,
                version_id=version_id,
                origin_kind=origin_kind,
                created_by=created_by,
                owner=owner,
                observed_at=observed_at,
                semantic_asset_id_override=semantic_asset_id_override,
            )
        try:
            active = KnowledgeProjectionConfig.from_environment()
        except Exception as exc:
            if env_mode != "shadow":
                raise
            config_exc = exc

    if active is not None and active.mode == "python":
        return plan_postgres_projection_python(
            semantic=semantic,
            presentation=presentation,
            interaction=interaction,
            declared_checksum=declared_checksum,
            tenant_id=tenant_id,
            version_id=version_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            semantic_asset_id_override=semantic_asset_id_override,
        )
    if active is not None and active.mode == "rust":
        return _plan_native(
            source_kind="postgres",
            semantic=semantic,
            presentation=presentation,
            interaction=interaction,
            tenant_id=tenant_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            canonical_version_id=version_id,
            expected_ir_version=declared_checksum,
            semantic_asset_id_override=semantic_asset_id_override,
            config=active,
        )

    py_plan: PlannedKnowledgeProjection | None = None
    py_exc: Exception | None = None
    try:
        py_plan = plan_postgres_projection_python(
            semantic=semantic,
            presentation=presentation,
            interaction=interaction,
            declared_checksum=declared_checksum,
            tenant_id=tenant_id,
            version_id=version_id,
            origin_kind=origin_kind,
            created_by=created_by,
            owner=owner,
            observed_at=observed_at,
            semantic_asset_id_override=semantic_asset_id_override,
        )
    except Exception as exc:
        py_exc = exc

    native_plan: PlannedKnowledgeProjection | None = None
    native_exc: Exception | None = config_exc
    if native_exc is None:
        assert active is not None
        try:
            native_plan = _plan_native(
                source_kind="postgres",
                semantic=semantic,
                presentation=presentation,
                interaction=interaction,
                tenant_id=tenant_id,
                origin_kind=origin_kind,
                created_by=created_by,
                owner=owner,
                observed_at=observed_at,
                canonical_version_id=version_id,
                expected_ir_version=declared_checksum,
                semantic_asset_id_override=semantic_asset_id_override,
                config=active,
            )
        except Exception as exc:
            native_exc = exc

    if py_exc is not None:
        identical = (
            config_exc is None
            and native_exc is not None
            and not isinstance(native_exc, RustProjectionError)
        )
        _log_shadow_status(
            source_kind="postgres",
            status="python_error",
            identical=identical,
            plan=None,
        )
        raise py_exc

    assert py_plan is not None
    identical = (
        config_exc is None
        and native_exc is None
        and native_plan is not None
        and _plans_equal(py_plan, native_plan)
    )
    _log_shadow_status(
        source_kind="postgres",
        status="ok" if native_exc is None else "rust_error",
        identical=identical,
        plan=py_plan,
    )
    return py_plan
