from __future__ import annotations

import base64
import gzip
import json
import logging
import math
import re
import time
import zlib
from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from datetime import date, datetime
from decimal import Decimal
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.compilers.pbip.dax import expression_to_dax
from core.contracts.semantic_ir import Expression
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.contracts.dataset import Dataset
    from core.contracts.semantic_ir import Entity, Metric, Parameter, SemanticModel

PROTOCOL = "dataviz.pbip_tmdl.v1"
MODE_ENV = "DATAVIZ_PBIP_TMDL_MODE"
BINARY_ENV = "DATAVIZ_PBIP_TMDL_BINARY"
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 32 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 8 * 1024 * 1024
MAX_ITEMS = 500_000
MAX_REQUEST_DEPTH = 48
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
MAX_VALUE_NODES = 4_000_000
TIMEOUT_SECONDS = 15.0

_ORACLE_ERRORS: dict[str, type[Exception]] = {
    "ValueError": ValueError,
    "AssertionError": AssertionError,
}
_PAYLOAD_LINE_RE = re.compile(
    r'\t\t\t\tPayload = Binary\.FromText\("([A-Za-z0-9+/=]+)", BinaryEncoding\.Base64\),'
)
_logger = logging.getLogger(__name__)


class RustPbipTmdlError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_pbip_tmdl",
    "PBIP TMDL",
    RustPbipTmdlError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-pbip-tmdl", BINARY_ENV, RustPbipTmdlError, "PBIP TMDL"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        error = (
            _ORACLE_ERRORS.get(response["class"]) if isinstance(response["class"], str) else None
        )
        if error is not None and isinstance(response["message"], str):
            raise error(response["message"])
    _BRIDGE.rejected(response)


@dataclass
class _Text:
    escapes: dict[str, str]
    size: int = 0

    def __call__(self, value: str, name: str = "text") -> str:
        if type(value) is not str:
            raise RustPbipTmdlError(f"PBIP TMDL {name} must be a str.")
        if len(value) > MAX_STRING:
            raise RustPbipTmdlError(f"PBIP TMDL {name} exceeds string budget.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustPbipTmdlError(f"PBIP TMDL {name} encoding is unsupported.") from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustPbipTmdlError("PBIP TMDL request budget exceeded.")
        if value.isascii() and value.isprintable():
            return value
        for character in set(value):
            if not character.isprintable():
                self.escapes[character] = repr(character)[1:-1]
        return value


def _require_str(value: Any, name: str, text: _Text | None = None) -> str:
    if type(value) is not str:
        raise RustPbipTmdlError(f"PBIP TMDL {name} must be a str.")
    if text is not None:
        return text(value, name)
    if len(value) > MAX_STRING:
        raise RustPbipTmdlError(f"PBIP TMDL {name} exceeds string budget.")
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustPbipTmdlError(f"PBIP TMDL {name} must be a bool.")
    return value


def _serialize_json_cell(
    value: Any,
    text: _Text,
    counter: list[int],
    depth: int = 0,
    path: frozenset[int] = frozenset(),
) -> Any:
    if depth > MAX_REQUEST_DEPTH:
        raise RustPbipTmdlError("PBIP TMDL value depth budget exceeded.")
    counter[0] += 1
    if counter[0] > MAX_VALUE_NODES:
        raise RustPbipTmdlError("PBIP TMDL value node budget exceeded.")
    if value is None:
        return None
    if isinstance(value, bool):
        return bool(value)
    if isinstance(value, int):
        int_val = int(value)
        if int_val < -(1 << 63) or int_val > (1 << 64) - 1:
            raise RustPbipTmdlError("PBIP TMDL integer exceeds 64-bit JSON range.")
        return int_val
    if isinstance(value, float):
        fval = float(value)
        if not math.isfinite(fval):
            return None
        return fval
    if isinstance(value, str):
        return text(str(value), "json_string")
    if isinstance(value, (list, tuple)):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipTmdlError("PBIP TMDL value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipTmdlError("PBIP TMDL collection budget exceeded.")
        inner_path = path | {obj_id}
        return [
            _serialize_json_cell(item, text, counter, depth + 1, inner_path) for item in value
        ]
    if isinstance(value, dict):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipTmdlError("PBIP TMDL value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipTmdlError("PBIP TMDL collection budget exceeded.")
        inner_path = path | {obj_id}
        out: dict[str, Any] = {}
        for key, item in value.items():
            out[text(str(key), "json_key")] = _serialize_json_cell(
                item, text, counter, depth + 1, inner_path
            )
        return out
    if isinstance(value, (date, datetime)):
        return text(value.isoformat(), "iso_date")
    if isinstance(value, Decimal):
        fval = float(value)
        if not math.isfinite(fval):
            return None
        return fval
    if isinstance(value, bytes):
        return text(base64.b64encode(value).decode("ascii"), "bytes_b64")
    isoformat = getattr(value, "isoformat", None)
    if callable(isoformat):
        return text(str(isoformat()), "iso_value")
    return text(str(value), "str_value")


def _expression_is_string(expr: Expression) -> bool:
    data_type = getattr(expr.data_type, "value", expr.data_type)
    if str(data_type) == "string":
        return True
    if expr.kind == "literal" and isinstance(expr.value, str):
        return True
    if expr.kind == "binary" and expr.op == "concat":
        return True
    if expr.kind == "binary" and expr.op == "add":
        return any(_expression_is_string(child) for child in expr.children)
    return False


def _coerce_string_add_to_concat(expr: Expression, *, force_root: bool = False) -> Expression:
    children = tuple(_coerce_string_add_to_concat(child) for child in expr.children)
    resolved = replace(expr, children=children) if children != expr.children else expr
    if (
        resolved.kind == "binary"
        and resolved.op == "add"
        and (force_root or _expression_is_string(resolved))
    ):
        return replace(resolved, op="concat")
    return resolved


def _extract_tmdl_response(response: dict[str, Any], op: str) -> tuple[str, list[str]]:
    if set(response) != {"protocol", "status", "tmdl", "notes"}:
        raise RustPbipTmdlError(f"PBIP TMDL {op} response shape is invalid.")
    tmdl_text = response["tmdl"]
    notes = response["notes"]
    if type(tmdl_text) is not str:
        raise RustPbipTmdlError(f"PBIP TMDL {op} tmdl payload must be a str.")
    if not isinstance(notes, list) or not all(type(note) is str for note in notes):
        raise RustPbipTmdlError(f"PBIP TMDL {op} notes shape is invalid.")
    return tmdl_text, list(notes)


def render_table_tmdl_native(
    entity: Entity,
    dataset: Dataset,
    measures: list[Metric] | None = None,
    parameters: list[Parameter] | None = None,
    parameter_definition: Parameter | None = None,
) -> tuple[str, list[str]]:
    text = _Text(escapes={})
    counter = [0]

    entity_name = _require_str(getattr(entity, "name", None), "entity.name", text)
    raw_fields = getattr(entity, "fields", None)
    if not isinstance(raw_fields, (list, tuple)) or len(raw_fields) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL entity.fields must be a sequence.")

    _require_str(getattr(dataset, "name", None), "dataset.name", text)
    raw_columns = getattr(dataset, "columns", None)
    if not isinstance(raw_columns, (list, tuple)) or len(raw_columns) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL dataset.columns must be a sequence.")
    columns_payload = [_require_str(col, "dataset.column", text) for col in raw_columns]
    materialized_columns = set(columns_payload)

    raw_rows = getattr(dataset, "rows", None)
    if not isinstance(raw_rows, (list, tuple)) or len(raw_rows) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL dataset.rows must be a sequence.")
    rows_payload: list[list[Any]] = []
    for row in raw_rows:
        if not isinstance(row, Mapping):
            raise RustPbipTmdlError("PBIP TMDL dataset row must be a mapping.")
        rows_payload.append([_serialize_json_cell(row.get(col), text, counter) for col in columns_payload])

    active_measures = measures or []
    if not isinstance(active_measures, (list, tuple)) or len(active_measures) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL measures must be a sequence.")

    active_parameters = parameters or []
    if not isinstance(active_parameters, (list, tuple)) or len(active_parameters) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL parameters must be a sequence.")

    fields_payload: list[dict[str, Any]] = []
    unsupported_type_seen = False
    for field in raw_fields:
        field_name = _require_str(getattr(field, "name", None), "field.name", text)
        raw_dt = getattr(field, "data_type", None)
        dt_str = _require_str(getattr(raw_dt, "value", raw_dt), "field.data_type", text)
        is_key = _require_bool(getattr(field, "is_key", None), "field.is_key")
        hidden = _require_bool(getattr(field, "hidden", None), "field.hidden")
        description = _require_str(getattr(field, "description", None), "field.description", text)
        expr = getattr(field, "expression", None)
        is_materialized = expr is not None or field_name in materialized_columns
        if is_materialized and dt_str in {"unknown", "variant"}:
            unsupported_type_seen = True
        if expr is not None:
            if not isinstance(expr, Expression):
                raise RustPbipTmdlError("PBIP TMDL field.expression must be Expression or None.")
            if not unsupported_type_seen:
                resolved_expr = (
                    _coerce_string_add_to_concat(expr, force_root=True)
                    if dt_str == "string"
                    else expr
                )
                dax_text, dax_notes = expression_to_dax(resolved_expr, default_entity=entity_name)
                dax_val: str | None = _require_str(dax_text, "field.dax", text)
                notes_val = [_require_str(n, "field.dax_note", text) for n in dax_notes]
            else:
                dax_val = ""
                notes_val = []
            has_expression = True
        else:
            has_expression = False
            dax_val = None
            notes_val = []
        fields_payload.append(
            {
                "name": field_name,
                "data_type": dt_str,
                "is_key": is_key,
                "hidden": hidden,
                "description": description,
                "has_expression": has_expression,
                "dax": dax_val,
                "dax_notes": notes_val,
            }
        )

    measures_payload: list[dict[str, Any]] = []
    for measure in active_measures:
        m_name = _require_str(getattr(measure, "name", None), "measure.name", text)
        m_entity = _require_str(getattr(measure, "entity", None), "measure.entity", text)
        m_format = _require_str(
            getattr(measure, "format_string", None), "measure.format_string", text
        )
        m_hidden = _require_bool(getattr(measure, "hidden", None), "measure.hidden")
        m_expr = getattr(measure, "expression", None)
        if not isinstance(m_expr, Expression):
            raise RustPbipTmdlError("PBIP TMDL measure.expression must be an Expression.")
        if not unsupported_type_seen:
            dax_text, dax_notes = expression_to_dax(m_expr, default_entity=m_entity)
            m_dax = _require_str(dax_text, "measure.dax", text)
            m_notes = [_require_str(n, "measure.dax_note", text) for n in dax_notes]
        else:
            m_dax = ""
            m_notes = []
        measures_payload.append(
            {
                "name": m_name,
                "format_string": m_format,
                "hidden": m_hidden,
                "dax": m_dax,
                "dax_notes": m_notes,
            }
        )

    parameters_payload: list[dict[str, Any]] = []
    for parameter in active_parameters:
        p_name = _require_str(getattr(parameter, "name", None), "parameter.name", text)
        default = getattr(parameter, "default_value", None)
        if isinstance(default, list):
            default = None
        if not unsupported_type_seen:
            default_dax, _ = expression_to_dax(Expression(kind="literal", value=default))
            p_dax = _require_str(default_dax, "parameter.default_dax", text)
        else:
            p_dax = ""
        parameters_payload.append({"name": p_name, "default_dax": p_dax})

    param_def_payload: dict[str, Any] | None
    if parameter_definition is None:
        param_def_payload = None
    else:
        raw_pdt = getattr(parameter_definition, "data_type", None)
        pdt_str = _require_str(
            getattr(raw_pdt, "value", raw_pdt), "parameter_definition.data_type", text
        )
        raw_allowed = getattr(parameter_definition, "allowed_values", None)
        if not isinstance(raw_allowed, (list, tuple)) or len(raw_allowed) > MAX_ITEMS:
            raise RustPbipTmdlError(
                "PBIP TMDL parameter_definition.allowed_values must be a sequence."
            )
        param_def_payload = {
            "name": _require_str(
                getattr(parameter_definition, "name", None), "parameter_definition.name", text
            ),
            "data_type": pdt_str,
            "is_set": _require_bool(
                getattr(parameter_definition, "is_set", None), "parameter_definition.is_set"
            ),
            "default_value": _serialize_json_cell(
                getattr(parameter_definition, "default_value", None), text, counter
            ),
            "allowed_values": [_serialize_json_cell(v, text, counter) for v in raw_allowed],
            "description": _require_str(
                getattr(parameter_definition, "description", None),
                "parameter_definition.description",
                text,
            ),
        }

    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_table_tmdl",
            "entity": {"name": entity_name, "fields": fields_payload},
            "dataset": {"columns": columns_payload, "rows": rows_payload},
            "measures": measures_payload,
            "parameters": parameters_payload,
            "parameter_definition": param_def_payload,
            "escapes": text.escapes,
        }
    )
    return _extract_tmdl_response(response, "render_table_tmdl")


def render_relationships_tmdl_native(model: SemanticModel) -> tuple[str, list[str]]:
    text = _Text(escapes={})
    raw_rels = getattr(model, "relationships", None)
    if not isinstance(raw_rels, (list, tuple)) or len(raw_rels) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL model.relationships must be a sequence.")
    rels_payload: list[dict[str, Any]] = []
    for rel in raw_rels:
        raw_from = getattr(rel, "from_fields", None)
        if not isinstance(raw_from, (list, tuple)) or len(raw_from) > MAX_ITEMS:
            raise RustPbipTmdlError("PBIP TMDL relationship.from_fields must be a sequence.")
        raw_to = getattr(rel, "to_fields", None)
        if not isinstance(raw_to, (list, tuple)) or len(raw_to) > MAX_ITEMS:
            raise RustPbipTmdlError("PBIP TMDL relationship.to_fields must be a sequence.")
        raw_card = getattr(rel, "cardinality", None)
        raw_cf = getattr(rel, "cross_filter", None)
        rels_payload.append(
            {
                "name": _require_str(getattr(rel, "name", None), "relationship.name", text),
                "from_entity": _require_str(
                    getattr(rel, "from_entity", None), "relationship.from_entity", text
                ),
                "from_fields": [_require_str(f, "relationship.from_field", text) for f in raw_from],
                "to_entity": _require_str(
                    getattr(rel, "to_entity", None), "relationship.to_entity", text
                ),
                "to_fields": [_require_str(f, "relationship.to_field", text) for f in raw_to],
                "cardinality": _require_str(
                    getattr(raw_card, "value", raw_card), "relationship.cardinality", text
                ),
                "cross_filter": _require_str(
                    getattr(raw_cf, "value", raw_cf), "relationship.cross_filter", text
                ),
                "active": _require_bool(getattr(rel, "active", None), "relationship.active"),
                "join_key_mode": _require_str(
                    getattr(rel, "join_key_mode", "exact"), "relationship.join_key_mode", text
                ),
            }
        )
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_relationships_tmdl",
            "relationships": rels_payload,
            "escapes": text.escapes,
        }
    )
    return _extract_tmdl_response(response, "render_relationships_tmdl")


def render_model_tmdl_native(
    model: SemanticModel,
    extra_table_names: tuple[str, ...] = (),
    *,
    relationship_strategy: str = "",
) -> tuple[str, list[str]]:
    text = _Text(escapes={})
    raw_entities = getattr(model, "entities", None)
    if not isinstance(raw_entities, (list, tuple)) or len(raw_entities) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL model.entities must be a sequence.")
    entity_names = [
        _require_str(getattr(entity, "name", None), "entity.name", text)
        for entity in raw_entities
    ]
    raw_rels = getattr(model, "relationships", None)
    if not isinstance(raw_rels, (list, tuple)) or len(raw_rels) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL model.relationships must be a sequence.")
    if not isinstance(extra_table_names, (list, tuple)) or len(extra_table_names) > MAX_ITEMS:
        raise RustPbipTmdlError("PBIP TMDL extra_table_names must be a sequence.")
    extra_names = [_require_str(name, "extra_table_name", text) for name in extra_table_names]
    strategy_val = _require_str(relationship_strategy, "relationship_strategy", text)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_model_tmdl",
            "entity_names": entity_names,
            "has_relationships": bool(raw_rels),
            "extra_table_names": extra_names,
            "relationship_strategy": strategy_val,
            "escapes": text.escapes,
        }
    )
    return _extract_tmdl_response(response, "render_model_tmdl")


def _same_json(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if list(a.keys()) != list(b.keys()):
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def _reject_constant(_value: str) -> Any:
    raise RustPbipTmdlError("PBIP TMDL response contains non-finite number.")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise RustPbipTmdlError("PBIP TMDL response contains non-finite number.")
    return value


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustPbipTmdlError("PBIP TMDL response contains duplicate keys.")
        result[key] = value
    return result


def _same_payload_line(left_line: str, right_line: str) -> bool:
    left_match = _PAYLOAD_LINE_RE.fullmatch(left_line)
    right_match = _PAYLOAD_LINE_RE.fullmatch(right_line)
    if left_match is None or right_match is None:
        return False
    try:
        left_raw = gzip.decompress(base64.b64decode(left_match.group(1), validate=True))
        right_raw = gzip.decompress(base64.b64decode(right_match.group(1), validate=True))
    except (ValueError, OSError, EOFError, zlib.error):
        return False
    if left_raw == right_raw:
        return True
    try:
        left_docs = json.loads(
            left_raw.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
        right_docs = json.loads(
            right_raw.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except (RustPbipTmdlError, ValueError, UnicodeError, RecursionError):
        return False
    return _same_json(left_docs, right_docs)


def _same_tmdl(left: tuple[str, list[str]], right: tuple[str, list[str]]) -> bool:
    if type(left) is not tuple or type(right) is not tuple or len(left) != 2 or len(right) != 2:
        return False
    if type(left[0]) is not str or type(right[0]) is not str:
        return False
    if type(left[1]) is not list or type(right[1]) is not list or len(left[1]) != len(right[1]):
        return False
    if not all(
        type(a) is str and type(b) is str and a == b for a, b in zip(left[1], right[1], strict=True)
    ):
        return False
    if left[0] == right[0]:
        return True
    left_lines = left[0].split("\n")
    right_lines = right[0].split("\n")
    if len(left_lines) != len(right_lines):
        return False
    for left_line, right_line in zip(left_lines, right_lines, strict=True):
        if left_line == right_line:
            continue
        if not _same_payload_line(left_line, right_line):
            return False
    return True


def _dispatch(
    oracle_call: Callable[[], tuple[str, list[str]]],
    native_call: Callable[[], tuple[str, list[str]]],
) -> tuple[str, list[str]]:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same_tmdl)


def dispatch_render_table_tmdl(
    entity: Entity,
    dataset: Dataset,
    measures: list[Metric] | None,
    parameters: list[Parameter] | None,
    parameter_definition: Parameter | None,
    oracle: Callable[..., tuple[str, list[str]]],
) -> tuple[str, list[str]]:
    return _dispatch(
        lambda: oracle(
            entity,
            dataset,
            measures=measures,
            parameters=parameters,
            parameter_definition=parameter_definition,
        ),
        lambda: render_table_tmdl_native(
            entity,
            dataset,
            measures=measures,
            parameters=parameters,
            parameter_definition=parameter_definition,
        ),
    )


def dispatch_render_relationships_tmdl(
    model: SemanticModel,
    oracle: Callable[[SemanticModel], tuple[str, list[str]]],
) -> tuple[str, list[str]]:
    return _dispatch(
        lambda: oracle(model),
        lambda: render_relationships_tmdl_native(model),
    )


def dispatch_render_model_tmdl(
    model: SemanticModel,
    extra_table_names: tuple[str, ...],
    relationship_strategy: str,
    oracle: Callable[..., tuple[str, list[str]]],
) -> tuple[str, list[str]]:
    return _dispatch(
        lambda: oracle(
            model,
            extra_table_names,
            relationship_strategy=relationship_strategy,
        ),
        lambda: render_model_tmdl_native(
            model,
            extra_table_names,
            relationship_strategy=relationship_strategy,
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_REQUEST_DEPTH",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_VALUE_NODES",
    "MODE_ENV",
    "PROTOCOL",
    "RustPbipTmdlError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_render_model_tmdl",
    "dispatch_render_relationships_tmdl",
    "dispatch_render_table_tmdl",
    "parse_response",
    "render_model_tmdl_native",
    "render_relationships_tmdl_native",
    "render_table_tmdl_native",
]
