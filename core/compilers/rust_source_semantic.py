from __future__ import annotations

import itertools
import json
import logging
import math
import os
import subprocess
import threading
import time
from collections.abc import Callable, Iterator, Mapping
from dataclasses import dataclass, fields, is_dataclass
from enum import Enum
from pathlib import Path
from typing import Any

from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode

PROTOCOL = "dataviz.source_semantic.v1"
MAX_BYTES = 2 * 1024 * 1024
MAX_NODES = 40_000
MAX_DEPTH = 48
MAX_STRING = 16_384
MAX_ITEMS = 4096
MAX_WORK = 500_000
TIMEOUT_SECONDS = 5.0
_logger = logging.getLogger(__name__)
_ATTRIBUTES = (
    "datatype",
    "role",
    "aggregation",
    "formula",
    "group_mapping",
    "group_source",
    "table_calc",
    "security_policy",
    "set_target",
    "default_members",
    "value",
)


class RustSourceSemanticError(ValueError):
    pass


@dataclass(frozen=True)
class _RawSet:
    raw: Mapping[str, Any]


def _node_values(node: SourceNode) -> Iterator[Any]:
    yield from (node.node_id, node.kind, node.name, node.origin_tag)
    for key in _ATTRIBUTES:
        if node.kind not in {NodeKind.FIELD, NodeKind.CALCULATION, NodeKind.PARAMETER}:
            break
        if node.kind is NodeKind.PARAMETER and node.attributes.get("security_policy"):
            break
        if key in node.attributes:
            if key == "table_calc" and isinstance(node.attributes[key], Mapping):
                if any(
                    name not in {"ordering_type", "order_fields"} for name in node.attributes[key]
                ):
                    raise RustSourceSemanticError(
                        "Source-semantic window metadata key is unsupported."
                    )
            yield key
            yield node.attributes[key]
    yield from node.children
    if node.origin_tag == "set" and isinstance(node.raw_payload, Mapping):
        yield _RawSet(node.raw_payload)


def _dataclass_values(node: Any) -> Iterator[Any]:
    for item in fields(node):
        yield getattr(node, item.name)


def _dataclass_instance(node: Any) -> bool:
    return is_dataclass(node) and not isinstance(node, type)


def dispatch(view: Any, ast: SourceAST, oracle: Callable[..., SemanticModel]) -> SemanticModel:
    mode = os.environ.get("DATAVIZ_SOURCE_SEMANTIC_MODE", "python")
    if mode == "python":
        return oracle(view, ast)
    if mode not in {"rust", "shadow"}:
        raise RustSourceSemanticError("Source-semantic mode must be python, shadow or rust.")
    if mode == "rust":
        return compile_native(view, ast)
    try:
        original = oracle(view, ast)
    except Exception:
        _logger.info("rust_source_semantic status=python_error")
        raise
    try:
        native = compile_native(view, ast)
        status = "match" if _same(native.to_dict(), original.to_dict()) else "mismatch"
    except Exception:
        status = "rejected"
    _logger.info("rust_source_semantic status=%s", status)
    return original


def _bounded(value: Any, deadline: float, usage: list[int] | None = None) -> None:
    active: set[int] = set()
    stack: list[tuple[Iterator[Any], int, int | None]] = [(iter((value,)), 0, None)]
    count, size = usage if usage is not None else (0, 0)
    source_items = 0
    while stack:
        iterator, depth, identity = stack[-1]
        try:
            node = next(iterator)
        except StopIteration:
            stack.pop()
            if identity is not None:
                active.remove(identity)
            continue
        count += 1
        if count > MAX_NODES or depth > MAX_DEPTH or time.monotonic() > deadline:
            raise RustSourceSemanticError("Source-semantic structural or deadline budget exceeded.")
        if isinstance(node, Enum):
            node = node.value
        children: Iterator[Any] | None = None
        marker = id(node)
        if isinstance(node, SourceNode):
            if node.kind in {NodeKind.FIELD, NodeKind.CALCULATION, NodeKind.PARAMETER}:
                source_items += 1
                if source_items > MAX_ITEMS:
                    raise RustSourceSemanticError("Source-semantic source item budget exceeded.")
            if len(node.children) > MAX_ITEMS:
                raise RustSourceSemanticError("Source-semantic AST child budget exceeded.")
            children = _node_values(node)
        elif isinstance(node, _RawSet):
            marker = id(node.raw)
            children = _raw_values(node.raw)
        elif _dataclass_instance(node):
            children = _dataclass_values(node)
        elif isinstance(node, Mapping):
            if len(node) > MAX_ITEMS:
                raise RustSourceSemanticError("Source-semantic mapping budget exceeded.")
            children = itertools.chain.from_iterable(node.items())
        elif isinstance(node, (tuple, list)):
            if len(node) > MAX_ITEMS:
                raise RustSourceSemanticError("Source-semantic collection budget exceeded.")
            children = iter(node)
        elif node is None or type(node) is bool:
            size += 8
        elif type(node) is int:
            if int(node).bit_length() > 3398:
                raise RustSourceSemanticError("Source-semantic integer budget exceeded.")
            size += len(str(node)) + 16
        elif type(node) is float:
            if not math.isfinite(float(node)):
                raise RustSourceSemanticError("Source-semantic nonfinite number is unsupported.")
            size += 48
        elif isinstance(node, str):
            if len(node) > MAX_STRING:
                raise RustSourceSemanticError("Source-semantic string budget exceeded.")
            try:
                size += len(node.encode("utf-8")) * 6 + 32
            except UnicodeError:
                raise RustSourceSemanticError(
                    "Source-semantic Unicode encoding is unsupported."
                ) from None
        else:
            raise RustSourceSemanticError("Source-semantic value type is unsupported.")
        if size > MAX_BYTES or count * 512 + size * 8 > 32 * 1024 * 1024:
            raise RustSourceSemanticError("Source-semantic memory budget exceeded.")
        if children is not None:
            if marker in active:
                raise RustSourceSemanticError("Source-semantic cycle is unsupported.")
            active.add(marker)
            stack.append((children, depth + 1, marker))
    if usage is not None:
        usage[:] = [count, size]


def _raw_values(raw: Any) -> Iterator[Any]:
    if isinstance(raw, Mapping):
        attrib = raw.get("attrib")
        if isinstance(attrib, Mapping):
            yield attrib.get("function", "")
        children = raw.get("children")
        if isinstance(children, (list, tuple)):
            if len(children) > MAX_ITEMS:
                raise RustSourceSemanticError("Source-semantic raw set child budget exceeded.")
            for child in children:
                if isinstance(child, Mapping):
                    yield _RawSet(child)


def _raw_set(raw: Any) -> dict[str, Any] | None:
    if not isinstance(raw, Mapping):
        return None
    attrib = raw.get("attrib")
    children = raw.get("children")
    return {
        "function": str(attrib.get("function", "")) if isinstance(attrib, Mapping) else "",
        "children": [_raw_set(child) for child in children]
        if isinstance(children, (list, tuple))
        else [],
    }


def _value(value: Any) -> list[Any]:
    if value is None:
        return ["null", None]
    if type(value) is bool:
        return ["boolean", value]
    if type(value) is int:
        return ["integer", str(value)]
    if type(value) is float:
        return ["decimal", repr(value)]
    if isinstance(value, str):
        return ["string", value]
    if isinstance(value, (tuple, list)):
        return [
            "tuple" if isinstance(value, tuple) else "sequence",
            [_value(item) for item in value],
        ]
    if isinstance(value, Mapping):
        return ["mapping", [[_value(key), _value(item)] for key, item in value.items()]]
    raise RustSourceSemanticError("Source-semantic scalar encoding is unsupported.")


def _unvalue(value: list[Any]) -> Any:
    tag, payload = value
    if tag == "null":
        return None
    if tag in {"boolean", "string"}:
        return payload
    if tag == "integer":
        return int(payload)
    if tag == "decimal":
        return float(payload)
    if tag == "sequence":
        return [_unvalue(item) for item in payload]
    if tag == "tuple":
        return tuple(_unvalue(item) for item in payload)
    if tag == "mapping":
        return {_unvalue(key): _unvalue(item) for key, item in payload}
    raise RustSourceSemanticError("Source-semantic scalar tag is unsupported.")


def _expression(expression: Expression) -> dict[str, Any]:
    return {
        "kind": expression.kind,
        "value": _value(expression.value),
        "data_type": expression.data_type.value,
        "name": expression.name,
        "entity": expression.entity,
        "op": expression.op,
        "distinct": expression.distinct,
        "children": [_expression(child) for child in expression.children],
    }


def _request(
    view: Any, ast: SourceAST, deadline: float
) -> tuple[dict[str, Any], dict[int, Exception]]:
    from core.compilers import ast_render_plan as source

    usage = [0, 0]
    _bounded(ast.root, deadline, usage)
    if len(view.datasources) > 128:
        raise RustSourceSemanticError("Source-semantic datasource budget exceeded.")
    selected = iter(view.datasources)
    for node in ast.root.children:
        if node.kind is NodeKind.DATASOURCE and next(selected, None) is not node:
            raise RustSourceSemanticError("Source-semantic view differs from its source AST.")
    if next(selected, None) is not None:
        raise RustSourceSemanticError("Source-semantic view contains an extra datasource.")
    errors: dict[int, Exception] = {}
    proofs: dict[int, Expression] = {}
    datasources = []
    total = 0
    for datasource in view.datasources:
        children = []
        for node in datasource.children:
            if node.kind not in {NodeKind.FIELD, NodeKind.CALCULATION, NodeKind.PARAMETER}:
                continue
            if node.kind is NodeKind.PARAMETER and node.attributes.get("security_policy"):
                continue
            total += 1
            if total > MAX_ITEMS:
                raise RustSourceSemanticError(
                    "Source-semantic field/metric/parameter budget exceeded."
                )
            attributes = node.attributes
            proof: Expression | None = None
            supported = True
            failed = False
            if node.kind is NodeKind.CALCULATION:
                formula = str(attributes.get("formula") or "")
                if formula:
                    try:
                        source.parse_tableau_formula(formula)
                    except Exception:
                        supported = False
                if supported:
                    try:
                        proof = source._calculation_expression(node)
                    except Exception as exc:
                        failed = True
                        errors[total] = exc
            default = None
            if node.kind is NodeKind.PARAMETER and node.origin_tag != "set":
                default = source._parameter_default(attributes.get("value"))
                _bounded(default, deadline, usage)
            if proof is not None:
                _bounded(proof, deadline, usage)
                proofs[total] = proof
            children.append(
                {
                    "index": total,
                    "kind": node.kind.value,
                    "name": node.name,
                    "datatype": str(attributes.get("datatype") or ""),
                    "role": str(attributes.get("role", "")),
                    "aggregation": str(attributes.get("aggregation") or "sum").strip().casefold(),
                    "is_set": node.origin_tag == "set",
                    "security": bool(attributes.get("security_policy")),
                    "target": source._logical_field_name(str(attributes.get("set_target") or "")),
                    "members": _value(tuple(attributes.get("default_members", ())))
                    if node.origin_tag == "set"
                    else _value(None),
                    "raw_set": _raw_set(node.raw_payload) if node.origin_tag == "set" else None,
                    "default": _value(default),
                    "supported": supported,
                    "failed": failed,
                    "proof": None,
                }
            )
        datasources.append({"name": datasource.name, "children": children})
    request = {
        "protocol": PROTOCOL,
        "name": ast.root.name or "tableau_model",
        "datasources": datasources,
    }
    _work(request, proofs)
    for datasource in datasources:
        for child in datasource["children"]:
            if child["index"] in proofs:
                child["proof"] = _expression(proofs[child["index"]])
    _bounded(request, deadline)
    return request, errors


def _work(request: dict[str, Any], proofs: Mapping[int, Expression]) -> None:
    members = nodes = 0
    dependencies: dict[str, set[str]] = {}
    for ds in request["datasources"]:
        for child in ds["children"]:
            if child["is_set"]:
                members += (
                    len(child["members"][1]) if child["members"][0] in {"tuple", "sequence"} else 0
                )
            pending = [proofs[child["index"]]] if child["index"] in proofs else []
            refs: set[str] = set()
            while pending:
                proof = pending.pop()
                nodes += 1
                if proof.kind in {"field_ref", "measure_ref"}:
                    refs.add(proof.name)
                pending.extend(proof.children)
            dependencies[child["name"].strip("[]")] = refs
    if nodes * max(1, members) > MAX_WORK:
        raise RustSourceSemanticError("Source-semantic expansion work budget exceeded.")
    work = 0
    heights: dict[str, int] = {}
    for name in dependencies:
        if name in heights:
            continue
        active = {name}
        stack: list[tuple[str, Iterator[str], int]] = [(name, iter(dependencies[name]), 1)]
        while stack:
            current, references, height = stack[-1]
            work += 1
            if len(stack) > 24 or height > 24 or work > MAX_WORK:
                raise RustSourceSemanticError("Source-semantic dependency budget exceeded.")
            try:
                reference = next(references)
            except StopIteration:
                heights[current] = height
                active.remove(current)
                stack.pop()
                if stack:
                    parent, pending, parent_height = stack[-1]
                    stack[-1] = (parent, pending, max(parent_height, height + 1))
                continue
            if reference in active or reference not in dependencies:
                continue
            if reference in heights:
                height = max(height, heights[reference] + 1)
                if height > 24:
                    raise RustSourceSemanticError("Source-semantic dependency depth exceeded.")
                stack[-1] = (current, references, height)
            else:
                active.add(reference)
                stack.append((reference, iter(dependencies[reference]), 1))


def _invoke(payload: bytes, deadline: float) -> bytes:
    raw = os.environ.get("DATAVIZ_SOURCE_SEMANTIC_BINARY", "")
    binary = Path(raw)
    if (
        not raw
        or not binary.is_absolute()
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustSourceSemanticError(
            "Source-semantic binary requires an absolute server-owned executable path."
        )
    if len(payload) > MAX_BYTES or time.monotonic() > deadline:
        raise RustSourceSemanticError("Source-semantic input budget exceeded.")
    environment = {
        key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP") if key in os.environ
    }
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            shell=False,
            env=environment,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError:
        raise RustSourceSemanticError("Source-semantic process could not start.") from None
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout
    output = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            pending = memoryview(payload)
            while pending:
                count = stdin.write(pending)
                if count is None or count <= 0:
                    break
                pending = pending[count:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read() -> None:
        try:
            while chunk := stdout.read(min(65_536, MAX_BYTES + 1 - len(output))):
                output.extend(chunk)
                if len(output) > MAX_BYTES:
                    flooded.set()
                    break
        except (OSError, ValueError):
            pass

    writer = threading.Thread(target=write, daemon=True)
    reader = threading.Thread(target=read, daemon=True)
    writer.start()
    reader.start()
    try:
        while process.poll() is None:
            if flooded.is_set() or time.monotonic() > deadline:
                raise RustSourceSemanticError("Source-semantic process exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise RustSourceSemanticError("Source-semantic process failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise RustSourceSemanticError("Source-semantic response exceeded its budget.")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustSourceSemanticError("Source-semantic duplicate JSON key.")
        result[key] = value
    return result


def _response(raw: bytes, deadline: float) -> dict[str, Any]:
    if len(raw) > MAX_BYTES:
        raise RustSourceSemanticError("Source-semantic response byte budget exceeded.")
    depth = count = 0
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
            count += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            count += 1
        if depth < 0 or depth > MAX_DEPTH or count > MAX_NODES:
            raise RustSourceSemanticError("Source-semantic response structural budget exceeded.")
    if depth or quoted:
        raise RustSourceSemanticError("Source-semantic malformed response.")
    try:
        result = json.loads(raw, object_pairs_hook=_pairs, parse_constant=_reject_constant)
    except (ValueError, UnicodeError, RecursionError):
        raise RustSourceSemanticError("Source-semantic invalid JSON response.") from None
    _bounded(result, deadline)
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise RustSourceSemanticError("Source-semantic response protocol mismatch.")
    return result


def _reject_constant(value: str) -> None:
    raise RustSourceSemanticError("Source-semantic nonfinite JSON number.")


def _same(left: Any, right: Any) -> bool:
    if isinstance(left, Enum):
        left = left.value
    if isinstance(right, Enum):
        right = right.value
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        if all(isinstance(key, str) for key in left) and all(isinstance(key, str) for key in right):
            return left.keys() == right.keys() and all(_same(left[key], right[key]) for key in left)
        return len(left) == len(right) and all(
            _same(a, b) and _same(left[a], right[b]) for a, b in zip(left, right, strict=True)
        )
    if isinstance(left, (tuple, list)) and isinstance(right, (tuple, list)):
        return len(left) == len(right) and all(
            _same(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _proof(raw: dict[str, Any]) -> Expression:
    return Expression(
        kind=raw["kind"],
        value=_unvalue(raw["value"]),
        data_type=DataType(raw["data_type"]),
        name=raw["name"],
        entity=raw["entity"],
        op=raw["op"],
        distinct=raw["distinct"],
        children=tuple(_proof(child) for child in raw["children"]),
    )


def _verify(
    request: dict[str, Any],
    body: Any,
    errors: Mapping[int, Exception] | None = None,
    error_index: int | None = None,
) -> SemanticModel:
    from core.compilers import ast_render_plan as source

    sets: dict[str, tuple[str, tuple[object, ...] | None, bool]] = {}
    field_types: dict[str, DataType] = {}
    for ds in request["datasources"]:
        for child in ds["children"]:
            name = child["name"].strip("[]")
            if child["kind"] == "field":
                field_types[name] = source._data_type(child["datatype"])
            if child["kind"] == "parameter" and child["is_set"] and not child["security"]:
                pending = [child["raw_set"]]
                dynamic = False
                while pending:
                    raw = pending.pop()
                    if raw is not None:
                        dynamic |= raw["function"].casefold() == "end"
                        pending.extend(raw["children"])
                sets[name] = (
                    child["target"],
                    None if dynamic else _unvalue(child["members"]),
                    dynamic,
                )
    entities: list[Entity] = []
    metrics: list[Metric] = []
    parameters: list[Parameter] = []
    metric_names: set[str] = set()
    parameter_names: set[str] = set()
    for ds in request["datasources"]:
        model_fields: list[Field] = []
        for child in ds["children"]:
            name = child["name"].strip("[]")
            datatype = source._data_type(child["datatype"])
            if child["kind"] == "field":
                if name.lower().startswith("__tableau_internal_object_id__"):
                    continue
                model_fields.append(Field(name, datatype, source_column=name))
                if child["role"].lower() != "measure" or name in metric_names:
                    continue
                expression = Expression(kind="field_ref", name=name)
            elif child["kind"] == "calculation":
                if name in metric_names or not child["supported"]:
                    continue
                if child["failed"] or child["proof"] is None:
                    if (
                        errors is not None
                        and error_index is not None
                        and error_index == child["index"]
                        and error_index in errors
                    ):
                        exc = errors[error_index]
                        raise RuntimeError(
                            f"calculation {name!r} is supported but failed to compile: {exc}"
                        ) from exc
                    raise RustSourceSemanticError(
                        "Source-semantic worker accepted a failed calculation."
                    )
                try:
                    expression = source._resolve_set_refs(_proof(child["proof"]), sets)
                except Exception as exc:
                    raise RuntimeError(
                        f"calculation {name!r} is supported but failed to compile: {exc}"
                    ) from exc
                if child["role"].lower() == "dimension":
                    model_fields.append(Field(name, datatype, expression=expression))
                    continue
            elif child["kind"] == "parameter":
                if child["security"] or name in parameter_names:
                    continue
                parameter_names.add(name)
                target, members, _ = sets.get(name, ("", (), False))
                parameters.append(
                    Parameter(
                        name=name,
                        data_type=field_types.get(target, DataType.UNKNOWN)
                        if child["is_set"]
                        else datatype,
                        is_set=child["is_set"],
                        default_value=members if child["is_set"] else _unvalue(child["default"]),
                    )
                )
                continue
            else:
                raise RustSourceSemanticError("Source-semantic unexpected source kind.")
            if child["kind"] == "field" or not source._has_aggregate(expression):
                expression = Expression(
                    kind="agg", name=source._default_aggregation(child), children=(expression,)
                )
            metrics.append(
                Metric(name, expression, entity=ds["name"].strip("[]"), data_type=datatype)
            )
            metric_names.add(name)
        if model_fields or any(child["kind"] == "calculation" for child in ds["children"]):
            entities.append(Entity(name=ds["name"].strip("[]"), fields=model_fields))
    by_entity = {
        entity.name: {item.name: item.data_type for item in entity.fields} for entity in entities
    }
    by_name: dict[str, set[DataType]] = {}
    for entity in entities:
        for item in entity.fields:
            by_name.setdefault(item.name, set()).add(item.data_type)
    field_types_by_name = {name: frozenset(values) for name, values in by_name.items()}
    parameter_types = {item.name: item.data_type for item in parameters}
    metric_types = {item.name: item.data_type for item in metrics}

    def expression_dict(expression: Expression, current: str = "") -> dict[str, Any]:
        resolved = source._resolve_semantic_refs(expression, metric_names, current_metric=current)
        return _expression(
            source._annotate_expression_types(
                resolved,
                field_types_by_entity=by_entity,
                field_types_by_name=field_types_by_name,
                parameter_types=parameter_types,
                metric_types=metric_types,
            )
        )

    expected = {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": request["name"],
        "entities": [
            {
                "name": entity.name,
                "grain": None,
                "description": "",
                "hidden": False,
                "fields": [
                    {
                        "name": item.name,
                        "data_type": item.data_type.value,
                        "is_key": False,
                        "nullable": True,
                        "hidden": False,
                        "description": "",
                        "source_column": item.source_column,
                        "expression": expression_dict(item.expression)
                        if item.expression is not None
                        else None,
                    }
                    for item in entity.fields
                ],
            }
            for entity in entities
        ],
        "relationships": [],
        "metrics": [
            {
                "name": item.name,
                "expression": expression_dict(item.expression, item.name),
                "entity": item.entity,
                "data_type": item.data_type.value,
                "format_string": "",
                "description": "",
                "hidden": False,
            }
            for item in metrics
        ],
        "parameters": [
            {
                "name": item.name,
                "data_type": item.data_type.value,
                "is_set": item.is_set,
                "default_value": _value(item.default_value),
                "allowed_values": [],
                "expression": None,
                "description": "",
            }
            for item in parameters
        ],
        "filters": [],
        "rls_intents": [],
        "description": "Compiled directly from Tableau SourceAST.",
    }
    if not _same(body, expected):
        raise RustSourceSemanticError(
            "Source-semantic output disagrees with source identities or expression proofs."
        )

    def decode(expression: dict[str, Any]) -> None:
        expression["value"] = _unvalue(expression["value"])
        for child in expression["children"]:
            decode(child)

    for entity in body["entities"]:
        for item in entity["fields"]:
            if item["expression"] is not None:
                decode(item["expression"])
    for item in body["metrics"]:
        decode(item["expression"])
    for item in body["parameters"]:
        item["default_value"] = _unvalue(item["default_value"])
    return SemanticModel.from_dict(body)


def compile_native(view: Any, ast: SourceAST) -> SemanticModel:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    request, errors = _request(view, ast, deadline)
    payload = json.dumps(request, ensure_ascii=True, allow_nan=False, separators=(",", ":")).encode(
        "ascii"
    )
    response = _response(_invoke(payload, deadline), deadline)
    if response.get("status") == "calculation_error" and set(response) == {
        "protocol",
        "status",
        "index",
    }:
        index = response["index"]
        if type(index) is int and index in errors:
            _verify(request, None, errors, index)
    if set(response) != {"protocol", "status", "model"} or response["status"] != "ok":
        raise RustSourceSemanticError("Source-semantic worker rejected the request.")
    result = _verify(request, response["model"])
    if time.monotonic() > deadline:
        raise RustSourceSemanticError("Source-semantic verification deadline exceeded.")
    return result
