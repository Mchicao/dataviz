from __future__ import annotations

import json
import logging
import math
import time
from collections.abc import Mapping
from dataclasses import dataclass, replace
from enum import Enum
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Expression,
    SemanticModel,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi.dax_engine import (
    MAX_FORMULA_BYTES,
    DaxEngineError,
    validate_expression,
)
from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.importers.powerbi.ir_compiler import PowerBIAstCompiler

PROTOCOL = "dataviz.powerbi_ir_compiler.v1"
MODE_ENV = "DATAVIZ_POWERBI_IR_COMPILER_MODE"
BINARY_ENV = "DATAVIZ_POWERBI_IR_COMPILER_BINARY"
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 24 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_NODES = 100_000
MAX_JSON_NODES = 1_500_000
MAX_DEPTH = 64
MAX_RESPONSE_DEPTH = 80
MAX_ITEMS = 65_536
MAX_EXPRESSION_NODES = 100_000
TIMEOUT_SECONDS = 12.0
_ORACLE_ERRORS: dict[str, type[Exception]] = {
    "DaxEngineError": DaxEngineError,
    "ValueError": ValueError,
    "KeyError": KeyError,
    "TypeError": TypeError,
    "OverflowError": OverflowError,
}
_RELEVANT_ATTRS = frozenset(
    {
        "neutral_parameter_table",
        "neutral_parameter_measure",
        "tmdl_data_type",
        "expression",
        "is_key",
        "is_hidden",
        "source_column",
        "snapshot_whole_days",
        "summarize_by",
        "format_string",
        "description",
        "from_table",
        "to_table",
        "from_columns",
        "to_columns",
        "cardinality",
        "cross_filter",
        "is_active",
        "join_key_mode",
        "kind",
        "data_type",
        "is_set",
        "default_value",
        "allowed_values",
        "source_kind",
        "source_expression",
    }
)
_logger = logging.getLogger(__name__)


class RustPowerBIIRCompilerError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        None,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_powerbi_ir_compiler",
    "PowerBI IR compiler",
    RustPowerBIIRCompilerError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def dispatch(compiler: PowerBIAstCompiler, ast: SourceAST) -> tuple[SemanticModel, list[str]]:
    return _BRIDGE.dispatch(
        _BRIDGE.mode(MODE_ENV),
        lambda: compiler._compile_python(ast),
        lambda: compile_native(compiler, ast),
        equivalent=_equivalent,
    )


def _equivalent(
    native: tuple[SemanticModel, list[str]], original: tuple[SemanticModel, list[str]]
) -> bool:
    return _same(native[0].to_dict(), original[0].to_dict()) and _same(
        list(native[1]), list(original[1])
    )


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if isinstance(a, Enum):
            a = a.value
        if isinstance(b, Enum):
            b = b.value
        if type(a) is float and type(b) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping) and isinstance(b, Mapping):
            if a.keys() != b.keys():
                return False
            pending.extend((a[key], b[key]) for key in a)
        elif isinstance(a, (tuple, list)) and isinstance(b, (tuple, list)):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif type(a) is not type(b) or a != b:
            return False
    return True


@dataclass
class _Text:
    fold: dict[str, str]
    lower: dict[str, str]
    escapes: dict[str, str]
    digits: dict[str, str]
    size: int = 0

    def __call__(self, value: str) -> str:
        if not isinstance(value, str) or len(value) > MAX_STRING:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler text budget exceeded.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustPowerBIIRCompilerError(
                "PowerBI IR compiler text encoding is unsupported."
            ) from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler request budget exceeded.")
        if value.isascii() and value.isprintable():
            return value
        for character in set(value):
            if not character.isascii():
                self.fold[character] = character.casefold()
                self.lower[character] = character.lower()
                if character.isdecimal():
                    self.digits[character] = str(int(character))
            if not character.isprintable():
                self.escapes[character] = repr(character)[1:-1]
        return value


def _sanitize_json(value: Any, text: _Text, counter: list[int]) -> Any:
    if value is None or type(value) is bool:
        counter[0] += 1
        if counter[0] > MAX_JSON_NODES:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler structural budget exceeded.")
        return value
    if type(value) is int:
        counter[0] += 1
        if counter[0] > MAX_JSON_NODES or value.bit_length() > 3398:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler integer budget exceeded.")
        return value
    if type(value) is float:
        counter[0] += 1
        if counter[0] > MAX_JSON_NODES or not math.isfinite(value):
            raise RustPowerBIIRCompilerError("PowerBI IR compiler nonfinite number is unsupported.")
        return value
    if type(value) is str:
        counter[0] += 1
        if counter[0] > MAX_JSON_NODES:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler structural budget exceeded.")
        return text(value)
    if type(value) in (list, tuple, dict):
        root_out: Any = {} if type(value) is dict else []
        pending: list[tuple[Any, Any, int, frozenset[int]]] = [
            (value, root_out, 0, frozenset({id(value)}))
        ]
        while pending:
            src, dst, depth, path = pending.pop()
            counter[0] += 1
            if counter[0] > MAX_JSON_NODES or depth > MAX_DEPTH:
                raise RustPowerBIIRCompilerError("PowerBI IR compiler structural budget exceeded.")
            if type(src) in (list, tuple):
                if len(src) > MAX_ITEMS:
                    raise RustPowerBIIRCompilerError(
                        "PowerBI IR compiler collection budget exceeded."
                    )
                for item in src:
                    if item is None or type(item) is bool:
                        counter[0] += 1
                        dst.append(item)
                    elif type(item) is int:
                        counter[0] += 1
                        if item.bit_length() > 3398:
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler integer budget exceeded."
                            )
                        dst.append(item)
                    elif type(item) is float:
                        counter[0] += 1
                        if not math.isfinite(item):
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler nonfinite number is unsupported."
                            )
                        dst.append(item)
                    elif type(item) is str:
                        counter[0] += 1
                        dst.append(text(item))
                    elif type(item) in (list, tuple, dict):
                        if id(item) in path:
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler cycle is unsupported."
                            )
                        child_dst: Any = {} if type(item) is dict else []
                        dst.append(child_dst)
                        pending.append((item, child_dst, depth + 1, path | {id(item)}))
                    else:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler value type is unsupported."
                        )
                    if counter[0] > MAX_JSON_NODES:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler structural budget exceeded."
                        )
            elif type(src) is dict:
                if len(src) > MAX_ITEMS:
                    raise RustPowerBIIRCompilerError(
                        "PowerBI IR compiler collection budget exceeded."
                    )
                for key, item in src.items():
                    if type(key) is not str:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler keys must be strings."
                        )
                    k = text(key)
                    if item is None or type(item) is bool:
                        counter[0] += 1
                        dst[k] = item
                    elif type(item) is int:
                        counter[0] += 1
                        if item.bit_length() > 3398:
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler integer budget exceeded."
                            )
                        dst[k] = item
                    elif type(item) is float:
                        counter[0] += 1
                        if not math.isfinite(item):
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler nonfinite number is unsupported."
                            )
                        dst[k] = item
                    elif type(item) is str:
                        counter[0] += 1
                        dst[k] = text(item)
                    elif type(item) in (list, tuple, dict):
                        if id(item) in path:
                            raise RustPowerBIIRCompilerError(
                                "PowerBI IR compiler cycle is unsupported."
                            )
                        child_dst = {} if type(item) is dict else []
                        dst[k] = child_dst
                        pending.append((item, child_dst, depth + 1, path | {id(item)}))
                    else:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler value type is unsupported."
                        )
                    if counter[0] > MAX_JSON_NODES:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler structural budget exceeded."
                        )
        return root_out
    raise RustPowerBIIRCompilerError("PowerBI IR compiler value type is unsupported.")


def _admit_nodes(root: SourceNode, text: _Text) -> list[SourceNode]:
    ordered: list[SourceNode] = []
    stack: list[tuple[Any, int, frozenset[int]]] = [(root, 1, frozenset())]
    while stack:
        node, depth, path = stack.pop()
        if not isinstance(node, SourceNode) or id(node) in path or depth > MAX_DEPTH:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler source tree is unsupported.")
        if not isinstance(node.attributes, Mapping) or not isinstance(node.children, tuple):
            raise RustPowerBIIRCompilerError("PowerBI IR compiler source node shape is invalid.")
        if len(node.children) > MAX_ITEMS or len(ordered) >= MAX_NODES:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler node budget exceeded.")
        text(node.name)
        text(node.origin_tag)
        ordered.append(node)
        inner = path | {id(node)}
        stack.extend((child, depth + 1, inner) for child in reversed(node.children))
    return ordered


def _expr_to_json(expression: Expression, text: _Text) -> dict[str, Any]:
    root_out: dict[str, Any] = {}
    pending: list[tuple[Expression, dict[str, Any], int]] = [(expression, root_out, 1)]
    count = 0
    while pending:
        expr, target, depth = pending.pop()
        count += 1
        if depth > MAX_DEPTH or count > MAX_EXPRESSION_NODES:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler expression budget exceeded.")
        val = expr.value
        if val is not None:
            if type(val) is str:
                val = text(val)
            elif type(val) is float and not math.isfinite(val):
                raise RustPowerBIIRCompilerError(
                    "PowerBI IR compiler nonfinite expression literal."
                )
            elif type(val) is int and val.bit_length() > 3398:
                raise RustPowerBIIRCompilerError(
                    "PowerBI IR compiler expression integer budget exceeded."
                )
            elif type(val) not in (bool, int, float, str):
                raise RustPowerBIIRCompilerError(
                    "PowerBI IR compiler expression literal type is unsupported."
                )
        children_out: list[dict[str, Any]] = []
        target["kind"] = text(expr.kind)
        target["value"] = val
        target["data_type"] = expr.data_type.value
        target["name"] = text(expr.name)
        target["entity"] = text(expr.entity)
        target["op"] = text(expr.op)
        target["distinct"] = bool(expr.distinct)
        target["children"] = children_out
        for child in expr.children:
            child_dict: dict[str, Any] = {}
            children_out.append(child_dict)
            pending.append((child, child_dict, depth + 1))
    return root_out


def _lowered_proofs(nodes: list[SourceNode], text: _Text) -> dict[str, Any]:
    from core.importers.powerbi.ir_compiler import (
        _data_type,
        _expression_text,
        _lower_dax_batch,
    )

    entity_names = {
        n.name
        for n in nodes
        if n.kind is NodeKind.DATASOURCE
        and n.origin_tag == "table"
        and not n.attributes.get("neutral_parameter_table")
    }
    measure_names: dict[str, str] = {}
    measure_count = 0
    for n in nodes:
        if (
            n.kind is NodeKind.CALCULATION
            and n.origin_tag == "measure"
            and not n.attributes.get("neutral_parameter_measure")
        ):
            measure_count += 1
            measure_names[n.name.casefold()] = n.name
    if len(measure_names) != measure_count:
        return {}

    qualified_references: dict[tuple[str, str], Expression] = {}
    column_types: dict[tuple[str, str], DataType] = {}
    calculated_names: set[tuple[str, str]] = set()
    for node in nodes:
        if node.name not in entity_names or node.origin_tag != "table":
            continue
        for child in node.children:
            if child.origin_tag == "calculated_column":
                cf = (node.name.casefold(), child.name.casefold())
                if cf in calculated_names:
                    return {}
                calculated_names.add(cf)
            if child.origin_tag in {"column", "calculated_column"}:
                reference = Expression(kind="field_ref", entity=node.name, name=child.name)
                column_types[(node.name, child.name)] = _data_type(
                    child.attributes.get("tmdl_data_type", "")
                )
            elif child.origin_tag == "measure" and not child.attributes.get(
                "neutral_parameter_measure"
            ):
                reference = Expression(kind="measure_ref", name=child.name)
            else:
                continue
            key = (node.name.casefold(), child.name.casefold())
            if key in qualified_references:
                return {}
            qualified_references[key] = reference

    expression_nodes = [
        (idx, node)
        for idx, node in enumerate(nodes)
        if node.origin_tag in {"measure", "calculated_column"}
        and not node.attributes.get("neutral_parameter_measure")
    ]
    bounded_nodes: list[tuple[int, str]] = []
    for idx, node in expression_nodes:
        formula = _expression_text(node)
        if len(formula) <= MAX_FORMULA_BYTES and len(formula.encode("utf-8")) <= MAX_FORMULA_BYTES:
            bounded_nodes.append((idx, formula))

    if not bounded_nodes:
        return {}

    lowered = _lower_dax_batch(
        [formula for _idx, formula in bounded_nodes],
        measure_names,
        qualified_references,
        column_types,
    )
    return {
        str(idx): (_expr_to_json(expr, text) if expr is not None else None)
        for (idx, _formula), expr in zip(bounded_nodes, lowered, strict=True)
    }


def _request(ast: SourceAST, nodes: list[SourceNode], text: _Text) -> bytes:
    counter = [0]
    position = {id(node): index for index, node in enumerate(nodes)}
    lowered = _lowered_proofs(nodes, text)
    serialized_nodes: list[dict[str, Any]] = []
    for node in nodes:
        attrs: dict[str, Any] = {}
        for key in _RELEVANT_ATTRS:
            if key in node.attributes:
                attrs[text(key)] = _sanitize_json(node.attributes[key], text, counter)
        raw_expr: Any = None
        if (
            node.origin_tag == "calculated_column"
            and node.attributes.get("expression") is None
            and isinstance(node.raw_payload, Mapping)
        ):
            candidate = node.raw_payload.get("expression")
            if isinstance(candidate, str) or (
                isinstance(candidate, list) and all(isinstance(line, str) for line in candidate)
            ):
                raw_expr = _sanitize_json(candidate, text, counter)
        serialized_nodes.append(
            {
                "k": node.kind.value,
                "t": text(node.origin_tag),
                "n": text(node.name),
                "a": attrs,
                "re": raw_expr,
                "c": [position[id(child)] for child in node.children],
            }
        )
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "model_schema_version": MODEL_SCHEMA_VERSION,
        "root_name": text(ast.root.name),
        "nodes": serialized_nodes,
        "lowered": lowered,
        "fold": text.fold,
        "lower": text.lower,
        "escapes": text.escapes,
        "digits": text.digits,
    }
    try:
        payload = json.dumps(
            request, ensure_ascii=True, allow_nan=False, separators=(",", ":")
        ).encode("ascii")
    except (TypeError, ValueError, RecursionError):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler request is not encodable.") from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler request budget exceeded.")
    return payload


def _binary() -> Path:
    return configured_rust_binary(
        "dataviz-powerbi-ir-compiler",
        BINARY_ENV,
        RustPowerBIIRCompilerError,
        "PowerBI IR compiler",
        check_override_parents=False,
        empty_override_uses_default=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = _binary()
    limits = replace(_limits(), max_request_bytes=max(MAX_REQUEST_BYTES, len(payload)))
    return _BRIDGE.invoke(payload, deadline, binary=binary, limits=limits)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler duplicate JSON key.")
        result[key] = value
    return result


def _reject_constant(_value: str) -> Any:
    raise RustPowerBIIRCompilerError("PowerBI IR compiler nonfinite JSON number.")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler nonfinite JSON number.")
    return value


def _response(raw: bytes) -> dict[str, Any]:
    if len(raw) > MAX_RESPONSE_BYTES:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler response budget exceeded.")
    depth = 0
    quoted = escaped = False
    for byte in raw:
        if quoted:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                quoted = False
        elif byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
        elif byte in (125, 93):
            depth -= 1
        if depth < 0 or depth > MAX_RESPONSE_DEPTH:
            raise RustPowerBIIRCompilerError(
                "PowerBI IR compiler response structural budget exceeded."
            )
    if depth or quoted:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler malformed response.")
    try:
        result = json.loads(
            raw,
            object_pairs_hook=_pairs,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except RustPowerBIIRCompilerError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler invalid JSON response.") from None
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler response protocol mismatch.")
    return result


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        error = (
            _ORACLE_ERRORS.get(response["class"]) if isinstance(response["class"], str) else None
        )
        if error is not None and isinstance(response["message"], str):
            raise error(response["message"])
    _BRIDGE.rejected(response)


def _expected_description(notes: list[str]) -> str:
    if not notes:
        return "Compiled from Power BI Source AST (best-effort)."
    return "Compiled from Power BI Source AST (best-effort). Approximations:\n - " + "\n - ".join(
        notes
    )


def _verify_invariants(
    ast: SourceAST,
    nodes: list[SourceNode],
    model: SemanticModel,
    model_dict: dict[str, Any],
    notes: list[str],
) -> None:
    if model.schema_version != MODEL_SCHEMA_VERSION:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler schema version mismatch.")
    if model.name != (ast.root.name or "powerbi_model"):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler model name mismatch.")
    if model.filters or model.rls_intents:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler unexpected filters or RLS intents.")
    if model.description != _expected_description(notes):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler description disagrees with notes.")

    declared_entities = [
        n.name
        for n in nodes
        if n.kind is NodeKind.DATASOURCE
        and n.origin_tag == "table"
        and not n.attributes.get("neutral_parameter_table")
    ]
    if [e.name for e in model.entities] != declared_entities:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler entity identities disagree.")
    entity_set = set(declared_entities)

    declared_columns: dict[str, set[str]] = {}
    for n in nodes:
        if n.kind is NodeKind.DATASOURCE and n.origin_tag == "table" and n.name in entity_set:
            cols = declared_columns.setdefault(n.name, set())
            for child in n.children:
                if child.kind in (NodeKind.FIELD, NodeKind.CALCULATION) and child.origin_tag in (
                    "column",
                    "calculated_column",
                ):
                    cols.add(child.name)
    for entity in model.entities:
        if {f.name for f in entity.fields} != declared_columns.get(entity.name, set()):
            raise RustPowerBIIRCompilerError("PowerBI IR compiler field identities disagree.")
        for field in entity.fields:
            if field.expression is not None:
                if field.expression.kind == "opaque":
                    if field.expression.name != "dax" or field.expression.children:
                        raise RustPowerBIIRCompilerError(
                            "PowerBI IR compiler opaque field expression is invalid."
                        )
                else:
                    validate_expression(field.expression)

    declared_measures = {
        n.name
        for n in nodes
        if n.kind is NodeKind.CALCULATION
        and n.origin_tag == "measure"
        and not n.attributes.get("neutral_parameter_measure")
    }
    all_columns = {col for cols in declared_columns.values() for col in cols}
    for metric in model.metrics:
        if metric.name not in declared_measures and metric.name not in all_columns:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler metric identity disagrees.")
        if metric.expression.kind == "opaque":
            if metric.expression.name != "dax" or metric.expression.children:
                raise RustPowerBIIRCompilerError(
                    "PowerBI IR compiler opaque metric expression is invalid."
                )
        else:
            validate_expression(metric.expression)

    declared_relationships = {
        n.name: n.attributes.get("join_key_mode", "exact")
        for n in nodes
        if n.kind is NodeKind.RELATIONSHIP and n.origin_tag == "relationship"
    }
    for rel in model.relationships:
        if (
            rel.name not in declared_relationships
            or rel.from_entity not in entity_set
            or rel.to_entity not in entity_set
            or rel.join_key_mode != declared_relationships[rel.name]
        ):
            raise RustPowerBIIRCompilerError("PowerBI IR compiler relationship identity disagrees.")
    emitted_date_part = {
        rel.name for rel in model.relationships if rel.join_key_mode == "date_part"
    }
    if any(
        mode == "date_part" and name not in emitted_date_part
        for name, mode in declared_relationships.items()
    ):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler dropped a date_part relationship.")

    declared_parameters = {n.name for n in nodes if n.kind is NodeKind.PARAMETER}
    for param in model.parameters:
        if param.name not in declared_parameters:
            raise RustPowerBIIRCompilerError("PowerBI IR compiler parameter identity disagrees.")

    if not _same(model.to_dict(), model_dict):
        raise RustPowerBIIRCompilerError(
            "PowerBI IR compiler output disagrees with the IR contracts."
        )


def _reconstruct(
    compiler: PowerBIAstCompiler,
    ast: SourceAST,
    nodes: list[SourceNode],
    response: dict[str, Any],
) -> tuple[SemanticModel, list[str]]:
    if set(response) != {"protocol", "status", "model", "notes"}:
        raise RustPowerBIIRCompilerError("PowerBI IR compiler response shape is invalid.")
    notes = response["notes"]
    if not isinstance(notes, list) or not all(isinstance(note, str) for note in notes):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler notes shape is invalid.")
    model_dict = response["model"]
    if not isinstance(model_dict, dict):
        raise RustPowerBIIRCompilerError("PowerBI IR compiler model payload must be an object.")
    try:
        model = SemanticModel.from_dict(model_dict)
    except (KeyError, AttributeError, TypeError, ValueError) as exc:
        raise RustPowerBIIRCompilerError(
            "PowerBI IR compiler response does not satisfy the IR contracts."
        ) from exc
    _verify_invariants(ast, nodes, model, model_dict, notes)
    compiler._notes = list(notes)
    return model, list(notes)


def compile_native(compiler: PowerBIAstCompiler, ast: SourceAST) -> tuple[SemanticModel, list[str]]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    text = _Text({}, {}, {}, {})
    nodes = _admit_nodes(ast.root, text)
    payload = _request(ast, nodes, text)
    response = _response(_invoke(payload, deadline))
    if response.get("status") != "ok":
        _fail(response)
    return _reconstruct(compiler, ast, nodes, response)


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustPowerBIIRCompilerError",
    "compile_native",
    "dispatch",
]
