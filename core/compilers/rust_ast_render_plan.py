from __future__ import annotations

import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable, Mapping
from dataclasses import replace
from datetime import date
from pathlib import Path
from typing import Any, Literal

from core.compilers import ast_render_plan as source
from core.compilers.base import SCHEMA_VERSION as PLAN_SCHEMA_VERSION
from core.compilers.base import DestinationPlan
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_SCHEMA_VERSION
from core.compilers.render_plan import ForecastSpec, InteractionSpec, RenderPlan, VisualSpec
from core.compilers.rust_source_semantic import _same
from core.contracts.interaction_ir import SCHEMA_VERSION as INTERACTION_SCHEMA_VERSION
from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    CrossFilterRule,
    DrillSpec,
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import SCHEMA_VERSION as PRESENTATION_SCHEMA_VERSION
from core.contracts.presentation_ir import (
    ContainerKind,
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import SCHEMA_VERSION as SEMANTIC_SCHEMA_VERSION
from core.contracts.semantic_ir import (
    Capability,
    DataType,
    Expression,
    Filter,
    Metric,
    SemanticIR,
    SemanticModel,
    Support,
    walk_expression,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode

PROTOCOL = "dataviz.ast_render_plan.v4"
MAX_BYTES = 4 * 1024 * 1024
MAX_NODES = 100_000
MAX_DEPTH = 64
MAX_VALUE_DEPTH = 16
MAX_STRING = 65_536
MAX_ITEMS = 4096
TIMEOUT_SECONDS = 10.0
_logger = logging.getLogger(__name__)
_INTEGER = re.compile(r"-?(0|[1-9][0-9]{0,1299})")
_DESCRIPTION = "SourceAST-derived neutral DataVIZ render plan"
_DASHBOARD_KEYS = ("controls", "hierarchy_navigators")
_ZONE_KEYS = (
    "name",
    "type",
    "type-v2",
    "x",
    "y",
    "w",
    "width",
    "h",
    "height",
    "z_order",
    "floating",
    "hidden-by-user",
    "id",
)
_WORKSHEET_KEYS = (
    "datasources",
    "title",
    "columns",
    "rows",
    "measures",
    "measure_columns",
    "measure_rows",
    "encodings",
    "sorts",
    "mark_type",
)
_FORECAST_KEYS = (
    "enabled",
    "period",
    "confidence_level",
    "ignore_last",
    "fill_missing",
    "model_family",
    "prediction_intervals",
)
_FILTER_KEYS = (
    "filter_type",
    "class",
    "type",
    "filter_kind",
    "relative_date",
    "manual_reason",
    "operator",
    "values",
)
_ACTION_KEYS = ("command", "type", "target_url", "source_dashboard", "source_worksheet")
_METADATA_KEYS = [
    "source",
    "drill_paths",
    "navigation_contracts",
    "semantic_ir",
    "calculated_fields",
    "diagnostics",
    "source_counts",
    "limits",
]

Oracle = Callable[..., source.SourceASTCompilation]


class RustAstRenderPlanError(ValueError):
    pass


def _fail(message: str) -> RustAstRenderPlanError:
    return RustAstRenderPlanError(f"AST render-plan {message}.")


def dispatch(
    source_ast: SourceAST,
    view: Any,
    semantic_model: SemanticModel,
    oracle: Oracle,
    *,
    origin: str,
    destination_name: str,
) -> source.SourceASTCompilation:
    mode = os.environ.get("DATAVIZ_AST_RENDER_PLAN_MODE", "python")
    if mode == "python":
        return oracle(
            source_ast, view, semantic_model, origin=origin, destination_name=destination_name
        )
    if mode not in {"rust", "shadow"}:
        raise _fail("mode must be python, shadow or rust")
    if mode == "rust":
        return compile_native(
            source_ast, view, semantic_model, origin=origin, destination_name=destination_name
        )
    try:
        original = oracle(
            source_ast, view, semantic_model, origin=origin, destination_name=destination_name
        )
    except Exception:
        _logger.info("rust_ast_render_plan status=python_error")
        raise
    try:
        native = compile_native(
            source_ast, view, semantic_model, origin=origin, destination_name=destination_name
        )
        status = "match" if same_compilation(native, original) else "mismatch"
    except Exception:
        status = "rejected"
    _logger.info("rust_ast_render_plan status=%s", status)
    return original


def same_compilation(left: source.SourceASTCompilation, right: source.SourceASTCompilation) -> bool:
    return all(
        _same(a.to_dict(), b.to_dict())
        for a, b in (
            (left.semantic_model, right.semantic_model),
            (left.capability_report, right.capability_report),
            (left.presentation_ir, right.presentation_ir),
            (left.interaction_ir, right.interaction_ir),
            (left.render_plan, right.render_plan),
        )
    )


class _Budget:
    __slots__ = ("deadline", "nodes", "size")

    def __init__(self, deadline: float) -> None:
        self.deadline = deadline
        self.nodes = 0
        self.size = 0

    def spend(self, size: int) -> None:
        self.nodes += 1
        self.size += size
        if self.nodes > MAX_NODES or self.size > MAX_BYTES or time.monotonic() > self.deadline:
            raise _fail("admission budget exceeded")


def _text(value: object, budget: _Budget) -> str:
    if type(value) is not str or len(value) > MAX_STRING:
        raise _fail("text identity is unsupported")
    try:
        size = len(value.encode("utf-8"))
    except UnicodeError:
        raise _fail("text encoding is unsupported") from None
    budget.spend(size * 6 + 8)
    return value


def _tag(value: Any, budget: _Budget, depth: int = 0, path: frozenset[int] = frozenset()) -> Any:
    if depth > MAX_VALUE_DEPTH:
        raise _fail("value depth exceeded")
    budget.spend(8)
    if value is None:
        return ["null", None]
    if type(value) is bool:
        return ["boolean", value]
    if type(value) is int:
        if value.bit_length() > 4096:
            raise _fail("integer bound exceeded")
        text = str(value)
        budget.spend(len(text))
        return ["integer", text]
    if type(value) is float:
        if not math.isfinite(value):
            raise _fail("nonfinite number is unsupported")
        return ["decimal", repr(value)]
    if type(value) is str:
        return ["string", _text(value, budget)]
    if isinstance(value, (Mapping, list, tuple)):
        if id(value) in path:
            raise _fail("cycle is unsupported")
        if len(value) > MAX_ITEMS:
            raise _fail("collection bound exceeded")
        inner = path | {id(value)}
        if isinstance(value, Mapping):
            return [
                "mapping",
                [
                    [_tag(key, budget, depth + 1, inner), _tag(item, budget, depth + 1, inner)]
                    for key, item in value.items()
                ],
            ]
        return [
            "tuple" if isinstance(value, tuple) else "sequence",
            [_tag(item, budget, depth + 1, inner) for item in value],
        ]
    raise _fail("value type is unsupported")


def _attrs(node: SourceNode, keys: tuple[str, ...], budget: _Budget) -> Any:
    attributes = node.attributes
    return _tag({key: attributes[key] for key in keys if key in attributes}, budget)


def _expression(expression: Expression, budget: _Budget, depth: int = 0) -> dict[str, Any]:
    if depth > 24:
        raise _fail("expression depth exceeded")
    return {
        "kind": _text(expression.kind, budget),
        "value": _tag(expression.value, budget),
        "data_type": expression.data_type.value,
        "name": _text(expression.name, budget),
        "entity": _text(expression.entity, budget),
        "op": _text(expression.op, budget),
        "distinct": bool(expression.distinct),
        "children": [_expression(child, budget, depth + 1) for child in expression.children],
    }


def _admit(ast: SourceAST, view: Any, budget: _Budget) -> list[SourceNode]:
    ordered: list[SourceNode] = []
    stack: list[tuple[Any, int, frozenset[int]]] = [(ast.root, 0, frozenset())]
    while stack:
        node, depth, path = stack.pop()
        if not isinstance(node, SourceNode) or id(node) in path or depth > MAX_DEPTH:
            raise _fail("source tree is unsupported")
        if not isinstance(node.attributes, Mapping) or not isinstance(node.children, tuple):
            raise _fail("source node shape is unsupported")
        if len(node.children) > MAX_ITEMS or len(ordered) >= MAX_NODES:
            raise _fail("source tree budget exceeded")
        _text(node.name, budget)
        _text(node.origin_tag, budget)
        ordered.append(node)
        inner = path | {id(node)}
        stack.extend((child, depth + 1, inner) for child in reversed(node.children))
    top = ast.root.children
    expected = {
        "dashboards": [n for n in top if n.kind is NodeKind.PAGE and n.origin_tag == "dashboard"],
        "worksheets": [n for n in top if n.kind is NodeKind.PAGE and n.origin_tag == "worksheet"],
        "datasources": [n for n in top if n.kind is NodeKind.DATASOURCE],
        "calculations": [n for n in ordered if n.kind is NodeKind.CALCULATION],
        "parameters": [n for n in ordered if n.kind is NodeKind.PARAMETER],
        "filters": [n for n in ordered if n.kind is NodeKind.FILTER],
        "actions": [n for n in ordered if n.origin_tag == "action"],
    }
    for name, nodes in expected.items():
        actual = getattr(view, name)
        if len(nodes) > MAX_ITEMS or len(actual) != len(nodes):
            raise _fail("view differs from its source AST")
        if any(left is not right for left, right in zip(actual, nodes, strict=True)):
            raise _fail("view differs from its source AST")
    return ordered


def _preorder(node: SourceNode) -> list[SourceNode]:
    ordered: list[SourceNode] = []
    stack = [node]
    while stack:
        current = stack.pop()
        ordered.append(current)
        stack.extend(reversed(current.children))
    return ordered


def _unnamed(node: SourceNode, budget: _Budget) -> list[Any]:
    for key, value in node.attributes.items():
        if type(key) is not str:
            raise _fail("attribute key type is unsupported")
        if key.endswith("}unnamed"):
            return [_tag(value, budget)]
    return []


def _top_n(node: SourceNode, budget: _Budget) -> Any:
    try:
        clause = source._top_n_clause(node.attributes)
    except Exception:
        return "error"
    if clause is None:
        return None
    sort_key, limit = clause
    if type(limit) is not int or limit <= 0 or limit.bit_length() > 4096:
        raise _fail("top-n limit is unsupported")
    return {
        "expression": _expression(sort_key.expression, budget),
        "direction": sort_key.direction,
        "limit": str(limit),
    }


def _classification(node: SourceNode) -> Any:
    if node.attributes.get("group_mapping") is not None:
        return None
    status, reason = source._classify_formula(str(node.attributes.get("formula") or ""))
    return {"supported": status is Support.SUPPORTED, "reason": reason}


def _model(model: SemanticModel, budget: _Budget) -> dict[str, Any]:
    fields = [
        item for entity in model.entities for item in entity.fields if item.expression is not None
    ]
    if max(len(model.metrics), len(model.parameters), len(fields)) > MAX_ITEMS:
        raise _fail("semantic model budget exceeded")
    return {
        "metrics": [
            {
                "name": _text(metric.name, budget),
                "aggregation": _text(metric.expression.name, budget)
                if metric.expression.kind == "agg" else "",
                "entity": _text(metric.entity, budget),
            }
            for metric in model.metrics
        ],
        "parameters": [
            {
                "name": _text(parameter.name, budget),
                "is_set": bool(parameter.is_set),
                "default": "none"
                if parameter.default_value is None
                else ("filled" if parameter.default_value else "empty"),
            }
            for parameter in model.parameters
        ],
        "fields": [
            {
                "name": _text(item.name, budget),
                "sets": [
                    _text(node.name, budget)
                    for node in walk_expression(item.expression)
                    if node.kind == "set_membership"
                ]
                if item.expression is not None
                else [],
            }
            for item in fields
        ],
    }


def _request(
    ast: SourceAST, view: Any, model: SemanticModel, origin: str, deadline: float
) -> dict[str, Any]:
    budget = _Budget(deadline)
    _admit(ast, view, budget)
    filter_index = {id(node): index for index, node in enumerate(view.filters)}
    provenance = ast.provenance
    return {
        "protocol": PROTOCOL,
        "origin": _text(origin, budget),
        "today": date.today().toordinal(),
        "source": {
            "schema_version": _text(ast.schema_version, budget),
            "origin_kind": _text(ast.origin_kind.value, budget),
            "artifact_path": _text(provenance.artifact_path if provenance else "", budget),
            "artifact_hash": _text(provenance.artifact_hash if provenance else "", budget),
            "semantic_schema_version": SEMANTIC_SCHEMA_VERSION,
        },
        "model": _model(model, budget),
        "dashboards": [
            {
                "name": dashboard.name,
                "attributes": _attrs(view.dashboard_with_controls(dashboard), _DASHBOARD_KEYS, budget),
                "zones": [
                    {"name": zone.name, "attributes": _attrs(zone, _ZONE_KEYS, budget)}
                    for zone in _preorder(dashboard)
                    if zone.kind is NodeKind.LAYOUT_ZONE
                ],
            }
            for dashboard in view.dashboards
        ],
        "worksheets": [
            {
                "name": worksheet.name,
                "attributes": _attrs(worksheet, _WORKSHEET_KEYS, budget),
                "mark": next(
                    (child.name for child in worksheet.children if child.kind is NodeKind.VISUAL),
                    "",
                ),
                "forecast": next(
                    (
                        _attrs(child, _FORECAST_KEYS, budget)
                        for child in worksheet.children
                        if child.kind is NodeKind.FORECAST
                    ),
                    None,
                ),
                "filters": [
                    filter_index[id(child)]
                    for child in worksheet.children
                    if child.kind is NodeKind.FILTER
                ],
            }
            for worksheet in view.worksheets
        ],
        "datasources": [
            {
                "name": datasource.name,
                "attributes": _attrs(datasource, ("caption", "drill_paths"), budget),
                "fields": [
                    {
                        "name": child.name,
                        "attributes": _attrs(child, ("caption", "default-format"), budget),
                        "unnamed": _unnamed(child, budget),
                    }
                    for child in datasource.children
                    if child.kind in {NodeKind.FIELD, NodeKind.CALCULATION}
                ],
            }
            for datasource in view.datasources
        ],
        "calculations": [
            {
                "name": node.name,
                "attributes": _attrs(node, ("formula", "datatype"), budget),
                "grouped": node.attributes.get("group_mapping") is not None,
                "classification": _classification(node),
            }
            for node in view.calculations
        ],
        "parameters": [
            {
                "name": node.name,
                "attributes": _attrs(node, ("caption", "alias", "value"), budget),
                "secured": bool(node.attributes.get("security_policy")),
            }
            for node in view.parameters
        ],
        "filters": [
            {
                "name": node.name,
                "attributes": _attrs(node, _FILTER_KEYS, budget),
                "top_n": _top_n(node, budget),
            }
            for node in view.filters
        ],
        "actions": [
            {"name": node.name, "attributes": _attrs(node, _ACTION_KEYS, budget)}
            for node in view.actions
        ],
    }


def _scan(raw: bytes) -> None:
    if not raw or len(raw) > MAX_BYTES:
        raise _fail("byte budget exceeded")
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
            continue
        if byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
            count += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            count += 1
        if depth < 0 or depth > MAX_DEPTH or count > MAX_NODES:
            raise _fail("structural budget exceeded")
    if depth or quoted:
        raise _fail("malformed JSON")


def _invoke(payload: bytes, deadline: float) -> bytes:
    raw = os.environ.get("DATAVIZ_AST_RENDER_PLAN_BINARY", "")
    binary = Path(raw)
    if (
        not raw
        or not binary.is_absolute()
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise _fail("binary requires an absolute server-owned executable path")
    if len(payload) > MAX_BYTES or time.monotonic() > deadline:
        raise _fail("input budget exceeded")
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
        raise _fail("process could not start") from None
    stdin, stdout = process.stdin, process.stdout
    if stdin is None or stdout is None:
        process.kill()
        process.wait()
        raise _fail("process pipes are unavailable")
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
            try:
                stdin.close()
            except OSError:
                pass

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
                raise _fail("process exceeded its budget")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise _fail("process failed")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        for stream in (stdin, stdout):
            try:
                stream.close()
            except OSError:
                pass
    if flooded.is_set() or writer.is_alive() or reader.is_alive() or not output:
        raise _fail("response exceeded its budget")
    return bytes(output)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise _fail("duplicate JSON key")
        result[key] = value
    return result


def _reject_constant(value: str) -> None:
    raise _fail("nonfinite JSON number")


def _response(raw: bytes) -> dict[str, Any]:
    _scan(raw)
    try:
        result = json.loads(raw, object_pairs_hook=_pairs, parse_constant=_reject_constant)
    except (ValueError, UnicodeError, RecursionError) as exc:
        if isinstance(exc, RustAstRenderPlanError):
            raise
        raise _fail("invalid JSON response") from None
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise _fail("response protocol mismatch")
    return result


def _str(value: Any) -> str:
    if type(value) is not str:
        raise _fail("response string expected")
    return value


def _int(value: Any) -> int:
    if type(value) is not int:
        raise _fail("response integer expected")
    return value


def _float(value: Any) -> float:
    if type(value) is not float:
        raise _fail("response float expected")
    return value


def _bool(value: Any) -> bool:
    if type(value) is not bool:
        raise _fail("response boolean expected")
    return value


def _list(value: Any) -> list[Any]:
    if type(value) is not list or len(value) > MAX_NODES:
        raise _fail("response list expected")
    return value


def _obj(value: Any, *keys: str) -> dict[str, Any]:
    if type(value) is not dict or list(value) != list(keys):
        raise _fail("response shape mismatch")
    return value


def _untag(value: Any, depth: int = 0) -> Any:
    if depth > MAX_VALUE_DEPTH or type(value) is not list or len(value) != 2:
        raise _fail("tagged value expected")
    tag, payload = value
    if tag == "null" and payload is None:
        return None
    if tag == "boolean" and type(payload) is bool:
        return payload
    if tag == "string" and type(payload) is str:
        return payload
    if tag == "integer" and type(payload) is str and _INTEGER.fullmatch(payload):
        return int(payload)
    if tag == "decimal" and type(payload) is str and len(payload) <= 64:
        try:
            number = float(payload)
        except ValueError:
            raise _fail("decimal value is invalid") from None
        if math.isfinite(number):
            return number
    if tag in {"sequence", "tuple"} and type(payload) is list:
        items = [_untag(item, depth + 1) for item in payload]
        return items if tag == "sequence" else tuple(items)
    if tag == "mapping" and type(payload) is list:
        result: dict[Any, Any] = {}
        for entry in payload:
            if type(entry) is not list or len(entry) != 2:
                raise _fail("mapping entry expected")
            key = _untag(entry[0], depth + 1)
            try:
                duplicate = key in result
            except TypeError:
                raise _fail("mapping key is unhashable") from None
            if duplicate:
                raise _fail("mapping key is duplicated")
            result[key] = _untag(entry[1], depth + 1)
        return result
    raise _fail("tagged value is invalid")


def _expr(raw: Any, depth: int = 0) -> Expression:
    if depth > 32:
        raise _fail("expression depth exceeded")
    item = _obj(raw, "kind", "value", "data_type", "name", "entity", "op", "distinct", "children")
    return Expression(
        kind=_str(item["kind"]),
        value=_untag(item["value"]),
        data_type=DataType(_str(item["data_type"])),
        name=_str(item["name"]),
        entity=_str(item["entity"]),
        op=_str(item["op"]),
        distinct=_bool(item["distinct"]),
        children=tuple(_expr(child, depth + 1) for child in _list(item["children"])),
    )


def _direction(value: Any) -> Literal["asc", "desc"]:
    direction = _str(value)
    if direction == "asc":
        return "asc"
    if direction == "desc":
        return "desc"
    raise _fail("sort direction is invalid")


def _aggregation(value: Any) -> str | None:
    if value is not None and _str(value) not in {"avg", "year", "count", "count_distinct"}:
        raise _fail("invalid binding aggregation")
    return value


def _query(raw: Any, metrics: Mapping[str, Metric]) -> QuerySpec:
    item = _obj(raw, "from_datasource", "select", "filters", "group_by", "sort_by", "limit")
    limit = item["limit"]
    if limit is not None and not (type(limit) is str and _INTEGER.fullmatch(limit)):
        raise _fail("query limit is invalid")
    return QuerySpec(
        from_datasource=_str(item["from_datasource"]),
        select=[
            SelectItem(expression=source.binding_expression(
                _expr(entry["expression"]), _aggregation(entry["aggregation"]), metrics,
            ), alias=_str(entry["alias"]))
            for entry in (_obj(value, "expression", "alias", "aggregation") for value in _list(item["select"]))
        ],
        filters=[
            Predicate(
                op=_str(entry["op"]),
                expression=_expr(entry["expression"]),
                values=[_untag(value) for value in _list(entry["values"])],
            )
            for entry in (
                _obj(value, "op", "expression", "values") for value in _list(item["filters"])
            )
        ],
        group_by=[_expr(value) for value in _list(item["group_by"])],
        sort_by=[
            SortKey(expression=_expr(entry["expression"]), direction=_direction(entry["direction"]))
            for entry in (
                _obj(value, "expression", "direction") for value in _list(item["sort_by"])
            )
        ],
        limit=None if limit is None else int(limit),
    )


def _geometry(raw: Any) -> dict[str, Any]:
    if type(raw) is dict and list(raw) == ["layout_mode"]:
        if raw["layout_mode"] != "tiled":
            raise _fail("geometry mode is invalid")
        return {"layout_mode": "tiled"}
    visibility = {"visibility": "hidden"} if type(raw) is dict and raw.get("visibility") == "hidden" else {}
    item = _obj(raw, "x", "y", "width", "height", "z_index", "layout_mode", *visibility)
    if item["layout_mode"] not in {"tiled", "floating"}:
        raise _fail("geometry mode is invalid")
    return {
        "x": _float(item["x"]),
        "y": _float(item["y"]),
        "width": _float(item["width"]),
        "height": _float(item["height"]),
        "z_index": _int(item["z_index"]),
        "layout_mode": _str(item["layout_mode"]),
        **visibility,
    }


def _forecast(raw: Any) -> ForecastSpec:
    item = _obj(
        raw,
        "time_field",
        "value_field",
        "period",
        "horizon",
        "confidence_level",
        "ignore_last",
        "fill_missing",
        "seasonal",
        "prediction_intervals",
    )
    return ForecastSpec(
        time_field=_str(item["time_field"]),
        value_field=_str(item["value_field"]),
        period=_str(item["period"]),
        horizon=_int(item["horizon"]),
        confidence_level=_float(item["confidence_level"]),
        ignore_last=_int(item["ignore_last"]),
        fill_missing=_bool(item["fill_missing"]),
        seasonal=_bool(item["seasonal"]),
        prediction_intervals=_bool(item["prediction_intervals"]),
    )


def _visual(raw: Any, metrics: Mapping[str, Metric]) -> VisualSpec:
    item = _obj(
        raw,
        "name",
        "kind",
        "page",
        "title",
        "data_roles",
        "geometry",
        "query",
        "forecast",
        "liveness_policy",
        "format_string",
    )
    roles = item["data_roles"]
    if type(roles) is not dict:
        raise _fail("data roles are invalid")
    return VisualSpec(
        name=_str(item["name"]),
        kind=_str(item["kind"]),
        data_roles={_str(key): _str(value) for key, value in roles.items()},
        page=_str(item["page"]),
        title=_str(item["title"]),
        geometry=_geometry(item["geometry"]),
        query=None if item["query"] is None else _query(item["query"], metrics),
        forecast=None if item["forecast"] is None else _forecast(item["forecast"]),
        liveness_policy=_str(item["liveness_policy"]),
        format_string=None if item["format_string"] is None else _str(item["format_string"]),
    )


def _interaction(raw: Any) -> InteractionSpec:
    item = _obj(raw, "name", "source", "target", "kind", "data_role", "values")
    return InteractionSpec(
        name=_str(item["name"]),
        source=_str(item["source"]),
        target=_str(item["target"]),
        kind=_str(item["kind"]),
        data_role=_str(item["data_role"]),
        values=tuple(_untag(value) for value in _list(item["values"])),
    )


def _filter(raw: Any) -> Filter:
    item = _obj(raw, "name", "target", "operator", "values", "applies_to")
    return Filter(
        name=_str(item["name"]),
        target=_expr(item["target"]),
        operator=_str(item["operator"]),
        values=[_untag(value) for value in _list(item["values"])],
        applies_to=[_str(value) for value in _list(item["applies_to"])],
    )


def _presentation_visual(raw: Any) -> VisualPresentation:
    item = _obj(raw, "visual_id", "intent", "title", "geometry", "bindings")
    geometry = _obj(item["geometry"], "x", "y", "width", "height", "z_index", "layout_mode")
    return VisualPresentation(
        visual_id=_str(item["visual_id"]),
        intent=VisualIntentKind(_str(item["intent"])),
        title=_str(item["title"]),
        geometry=VisualGeometry(
            x=_float(geometry["x"]),
            y=_float(geometry["y"]),
            width=_float(geometry["width"]),
            height=_float(geometry["height"]),
            z_index=_int(geometry["z_index"]),
            layout_mode=ContainerKind(_str(geometry["layout_mode"])),
        ),
        bindings=tuple(
            DataBinding(
                binding_id=_str(entry["binding_id"]),
                field_name=_str(entry["field_name"]),
                aggregation=_aggregation(entry["aggregation"]),
                role=FieldRole(_str(entry["role"])),
                display_name=_str(entry["display_name"]),
            )
            for entry in (
                _obj(value, "binding_id", "field_name", "aggregation", "role", "display_name")
                for value in _list(item["bindings"])
            )
        ),
    )


def _presentation_page(raw: Any) -> PagePresentation:
    item = _obj(raw, "page_id", "name", "display_name", "visuals")
    return PagePresentation(
        page_id=_str(item["page_id"]),
        name=_str(item["name"]),
        display_name=_str(item["display_name"]),
        visuals=tuple(_presentation_visual(value) for value in _list(item["visuals"])),
    )


def _interaction_page(raw: Any) -> PageInteractionSpec:
    item = _obj(raw, "page_id", "filters", "cross_filters", "drills")
    conditions = (
        _obj(
            value,
            "filter_id",
            "name",
            "target_field",
            "operator",
            "values",
            "scope",
            "target_visual_ids",
            "is_interactive_slicer",
        )
        for value in _list(item["filters"])
    )
    rules = (
        _obj(value, "rule_id", "source_visual_id", "target_visual_ids", "behavior")
        for value in _list(item["cross_filters"])
    )
    drills = (
        _obj(value, "drill_id", "target_visual_id", "hierarchy_levels")
        for value in _list(item["drills"])
    )
    return PageInteractionSpec(
        page_id=_str(item["page_id"]),
        filters=tuple(
            FilterCondition(
                filter_id=_str(entry["filter_id"]),
                name=_str(entry["name"]),
                target_field=_str(entry["target_field"]),
                operator=FilterOperator(_str(entry["operator"])),
                values=tuple(_untag(value) for value in _list(entry["values"])),
                scope=FilterScope(_str(entry["scope"])),
                target_visual_ids=tuple(_str(value) for value in _list(entry["target_visual_ids"])),
                is_interactive_slicer=_bool(entry["is_interactive_slicer"]),
            )
            for entry in conditions
        ),
        cross_filters=tuple(
            CrossFilterRule(
                rule_id=_str(entry["rule_id"]),
                source_visual_id=_str(entry["source_visual_id"]),
                target_visual_ids=tuple(_str(value) for value in _list(entry["target_visual_ids"])),
                behavior=CrossFilterBehavior(_str(entry["behavior"])),
            )
            for entry in rules
        ),
        drills=tuple(
            DrillSpec(
                drill_id=_str(entry["drill_id"]),
                target_visual_id=_str(entry["target_visual_id"]),
                hierarchy_levels=tuple(_str(value) for value in _list(entry["hierarchy_levels"])),
            )
            for entry in drills
        ),
    )


def _verify_capabilities(
    view: Any, request: dict[str, Any], capabilities: list[Capability]
) -> None:
    expected = [
        *(("dashboard", node.name) for node in view.dashboards),
        *(("worksheet", node.name) for node in view.worksheets),
        *(("datasource", node.name) for node in view.datasources),
        *(("calculated_field", node.name) for node in view.calculations),
        *(
            (
                "source_security_policy" if node.attributes.get("security_policy") else "parameter",
                node.name,
            )
            for node in view.parameters
        ),
        *(("filter", node.name) for node in view.filters),
        *(("action", node.name) for node in view.actions),
    ]
    if [(item.kind, item.name) for item in capabilities] != expected:
        raise _fail("capabilities disagree with source identities")
    counters: dict[str, int] = {}
    for item in capabilities:
        if item.source_index != counters.get(item.kind, 0):
            raise _fail("capability indices disagree with source order")
        counters[item.kind] = item.source_index + 1
    calculated = [item for item in capabilities if item.kind == "calculated_field"]
    for item, calculation in zip(calculated, request["calculations"], strict=True):
        proof = calculation["classification"]
        if proof is not None and not proof["supported"]:
            if (item.status, item.reason) != (Support.UNSUPPORTED, proof["reason"]):
                raise _fail("calculation capability disagrees with its formula proof")
        elif item.status is not Support.SUPPORTED:
            raise _fail("calculation capability disagrees with its formula proof")


def _verify_structure(
    view: Any,
    visuals: list[VisualSpec],
    interactions: list[InteractionSpec],
    presentation: list[PagePresentation],
    pages: list[PageInteractionSpec],
) -> None:
    page_ids = [page.page_id for page in presentation]
    dashboards = [node.name for node in view.dashboards]
    worksheets = {node.name for node in view.worksheets}
    if (
        page_ids != [page.page_id for page in pages]
        or page_ids[: len(dashboards)] != dashboards
        or any(page not in worksheets for page in page_ids[len(dashboards) :])
    ):
        raise _fail("pages disagree with source identities")
    placed = [(page.page_id, visual.visual_id) for page in presentation for visual in page.visuals]
    if placed != [(visual.page, visual.name) for visual in visuals]:
        raise _fail("presentation disagrees with render-plan visuals")
    for index, (page_id, name) in enumerate(placed):
        standalone = page_ids.index(page_id) >= len(dashboards)
        if (standalone and name != page_id) or (
            not standalone and not name.startswith(f"{page_id}::")
        ):
            raise _fail(f"visual {index} disagrees with its page identity")
    names = {visual.name for visual in visuals}
    if any(item.source not in names or item.target not in names for item in interactions):
        raise _fail("interaction references an unknown visual")
    for page in pages:
        local = {visual.name for visual in visuals if visual.page == page.page_id}
        if any(drill.target_visual_id not in local for drill in page.drills) or any(
            rule.source_visual_id not in local for rule in page.cross_filters
        ):
            raise _fail("page interaction references an unknown visual")


def _verify_metadata(
    ast: SourceAST,
    view: Any,
    metadata: Any,
    capability_report: SemanticIR,
    safe: Any,
    origin: str,
) -> None:
    if type(metadata) is not dict or list(metadata) != _METADATA_KEYS:
        raise _fail("metadata shape mismatch")
    capabilities = capability_report.to_dict()["capabilities"]
    calculated = [item for item in capabilities if item["kind"] == "calculated_field"]
    counts = {
        "dashboards": len(view.dashboards),
        "worksheets": len(view.worksheets),
        "datasources": len(view.datasources),
        "calculations": len(view.calculations),
        "parameters": len(view.parameters),
        "filters": len(view.filters),
        "capabilities": len(capabilities),
    }
    fields = _list(metadata["calculated_fields"])
    if (
        metadata["source"] != source._source_metadata(ast)
        or metadata["semantic_ir"] != capability_report.to_dict()
        or metadata["diagnostics"]
        != [item for item in capabilities if item["status"] != "supported"]
        or metadata["source_counts"] != counts
        or [_obj(item, "name", "formula", "datatype", "status")["name"] for item in fields]
        != [node.name for node in view.calculations]
        or [item["status"] for item in fields] != [item["status"] for item in calculated]
        or any(
            type(item["formula"]) is not str or type(item["datatype"]) is not str for item in fields
        )
        or any(type(item) is not str for item in _list(metadata["limits"]))
        or safe != source._safe_source_metadata(ast, origin)
    ):
        raise _fail("metadata disagrees with source identities")
    datasources = {node.name for node in view.datasources}
    dashboards = {node.name for node in view.dashboards}
    for path in _list(metadata["drill_paths"]):
        item = _obj(path, "name", "levels", "datasource")
        if item["datasource"] not in datasources or len(_list(item["levels"])) < 2:
            raise _fail("drill path disagrees with source identities")
    for contract in _list(metadata["navigation_contracts"]):
        if type(contract) is not dict or contract.get("page_id") not in dashboards:
            raise _fail("navigation contract disagrees with source identities")


def _verify_formats(view: Any, visuals: list[VisualSpec]) -> None:
    allowed = {
        source._tableau_format_string(node.attributes.get("default-format"))
        for datasource in view.datasources
        for node in datasource.children
        if node.kind in {NodeKind.FIELD, NodeKind.CALCULATION}
    }
    kinds = source._SCALAR_FORMAT_KINDS | source._SHARED_FORMAT_KINDS
    if any(
        visual.format_string is not None
        and (visual.format_string not in allowed or visual.kind not in kinds)
        for visual in visuals
    ):
        raise _fail("visual format strings disagree with source formats")


def _expected_filters(visuals: list[VisualSpec]) -> list[Filter]:
    return [
        Filter(
            name=f"{visual.name}::filter_{index}",
            target=replace(predicate.expression, entity=visual.query.from_datasource),
            operator=predicate.op,
            values=list(predicate.values),
            applies_to=[f"visual:{visual.name}"],
        )
        for visual in visuals
        if visual.query is not None
        for index, predicate in enumerate(visual.query.filters)
    ]


def _build(
    ast: SourceAST,
    view: Any,
    model: SemanticModel,
    request: dict[str, Any],
    response: dict[str, Any],
    origin: str,
    destination_name: str,
) -> source.SourceASTCompilation:
    if response.get("status") != "ok":
        raise _fail("worker rejected the request")
    body = _obj(
        response,
        "protocol",
        "status",
        "capabilities",
        "visuals",
        "interactions",
        "filters",
        "presentation_pages",
        "interaction_pages",
        "metadata",
        "safe_metadata",
    )
    capabilities = [
        Capability(
            kind=_str(entry["kind"]),
            name=_str(entry["name"]),
            status=Support(_str(entry["status"])),
            reason=_str(entry["reason"]),
            source_index=_int(entry["source_index"]),
        )
        for entry in (
            _obj(value, "kind", "name", "status", "reason", "source_index")
            for value in _list(body["capabilities"])
        )
    ]
    _verify_capabilities(view, request, capabilities)
    capability_report = SemanticIR(
        schema_version=SEMANTIC_SCHEMA_VERSION,
        source_schema_version=ast.schema_version,
        capabilities=capabilities,
    )
    metrics = {metric.name: metric for metric in model.metrics}
    visuals = [_visual(value, metrics) for value in _list(body["visuals"])]
    interactions = [_interaction(value) for value in _list(body["interactions"])]
    presentation_pages = [_presentation_page(value) for value in _list(body["presentation_pages"])]
    interaction_pages = [_interaction_page(value) for value in _list(body["interaction_pages"])]
    _verify_structure(view, visuals, interactions, presentation_pages, interaction_pages)
    _verify_formats(view, visuals)
    filters = [_filter(value) for value in _list(body["filters"])]
    if filters != _expected_filters(visuals):
        raise _fail("semantic filters disagree with visual queries")
    metadata = body["metadata"]
    safe = body["safe_metadata"]
    _verify_metadata(ast, view, metadata, capability_report, safe, origin)
    render_plan = RenderPlan(
        schema_version=RENDER_PLAN_SCHEMA_VERSION,
        visuals=visuals,
        interactions=interactions,
        description=_DESCRIPTION,
        metadata=metadata,
    )
    destination = DestinationPlan(
        schema_version=PLAN_SCHEMA_VERSION,
        destination=destination_name,
        origin=origin,
        source_model="tableau_source_ast",
        source_schema_version=ast.schema_version,
        body=render_plan.to_dict(),
    )
    presentation_ir = PresentationIR(
        schema_version=PRESENTATION_SCHEMA_VERSION,
        doc_id=ast.root.name,
        title=ast.root.name,
        pages=source._qualified_pages(presentation_pages, visuals, model),
        metadata=dict(safe),
    )
    presentation_ir.validate()
    interaction_ir = InteractionIR(
        schema_version=INTERACTION_SCHEMA_VERSION,
        doc_id=ast.root.name,
        pages=tuple(interaction_pages),
        metadata=dict(safe),
    )
    interaction_ir.validate()
    return source.SourceASTCompilation(
        replace(model, filters=filters),
        capability_report,
        presentation_ir,
        interaction_ir,
        destination,
    )


def compile_native(
    source_ast: SourceAST,
    view: Any,
    semantic_model: SemanticModel,
    *,
    origin: str,
    destination_name: str,
) -> source.SourceASTCompilation:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    try:
        request = _request(source_ast, view, semantic_model, origin, deadline)
        payload = json.dumps(
            request, ensure_ascii=True, allow_nan=False, separators=(",", ":")
        ).encode("ascii")
    except RecursionError:
        raise _fail("admission recursion budget exceeded") from None
    _scan(payload)
    response = _response(_invoke(payload, deadline))
    result = _build(source_ast, view, semantic_model, request, response, origin, destination_name)
    if time.monotonic() > deadline:
        raise _fail("verification deadline exceeded")
    return result
