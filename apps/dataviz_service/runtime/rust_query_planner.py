from __future__ import annotations

import json
import logging
import time
from collections.abc import Callable, Iterable
from dataclasses import replace
from pathlib import Path
from typing import Any, TypeVar

from apps.dataviz_service.runtime import query_planner as planner_module
from core.contracts.query_ast import QueryPolicy, QuerySpec
from core.contracts.semantic_ir import Expression, SemanticModel
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_query_planner.v1"
MODE_ENV = "DATAVIZ_SERVICE_QUERY_PLANNER_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_QUERY_PLANNER_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 16
MAX_RESPONSE_NODES = 100_000
MAX_EXPRESSION_NODES = 1_000_000
TIMEOUT_SECONDS = 10.0

_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceQueryPlannerError(RuntimeError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_service_query_planner",
    "Service query planner",
    RustServiceQueryPlannerError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-query-planner", BINARY_ENV, RustServiceQueryPlannerError, "Service query planner",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustServiceQueryPlannerError("Service query planner request budget exceeded.")
    deadline = time.monotonic() + TIMEOUT_SECONDS
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def _reject_constant(_value: str) -> Any:
    raise RustServiceQueryPlannerError("Service query planner response contains non-finite number.")


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustServiceQueryPlannerError(
                "Service query planner response contains duplicate keys."
            )
        result[key] = value
    return result


def parse_response(raw: bytes) -> dict[str, Any]:
    if not raw or len(raw) > MAX_RESPONSE_BYTES:
        raise RustServiceQueryPlannerError("Service query planner response budget exceeded.")
    depth = 0
    nodes = 1
    quoted = False
    escaped = False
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
            nodes += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            nodes += 1
        if depth < 0 or depth > MAX_DEPTH or nodes > MAX_RESPONSE_NODES:
            raise RustServiceQueryPlannerError(
                "Service query planner response nesting budget exceeded."
            )
    if depth != 0 or quoted:
        raise RustServiceQueryPlannerError("Service query planner response is malformed JSON.")
    try:
        envelope = json.loads(
            raw.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
        )
    except RustServiceQueryPlannerError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustServiceQueryPlannerError(
            "Service query planner response is invalid JSON."
        ) from None
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustServiceQueryPlannerError("Service query planner response protocol mismatch.")
    status = envelope.get("status")
    if status == "rejected":
        if set(envelope) != {"protocol", "status", "reason"} or type(envelope["reason"]) is not str:
            raise RustServiceQueryPlannerError("Service query planner rejection shape is invalid.")
        raise RustServiceQueryPlannerError("Service query planner worker rejected the request.")
    if status == "policy_violation":
        if (
            set(envelope) != {"protocol", "status", "message"}
            or type(envelope["message"]) is not str
        ):
            raise RustServiceQueryPlannerError(
                "Service query planner policy violation shape is invalid."
            )
        return envelope
    if status != "ok" or set(envelope) != {"protocol", "status", "result"}:
        raise RustServiceQueryPlannerError("Service query planner response shape is invalid.")
    if not isinstance(envelope["result"], dict):
        raise RustServiceQueryPlannerError("Service query planner result payload is invalid.")
    return envelope


def _text(value: object) -> str:
    if type(value) is not str:
        raise RustServiceQueryPlannerError("Service query planner requires string identifiers.")
    return value


def _limit(value: object) -> int | None:
    if value is not None and type(value) is not int:
        raise RustServiceQueryPlannerError("Service query planner limits must be integers.")
    return value


def _strings(values: Iterable[object]) -> list[str]:
    return sorted(_text(value) for value in values)


class _NodeTable:
    def __init__(self) -> None:
        self.rows: list[list[Any]] = []
        self._index: dict[int, int] = {}
        self._keep: list[Expression] = []

    def add(self, root: object) -> int:
        if not isinstance(root, Expression):
            raise RustServiceQueryPlannerError("Service query planner requires Expression nodes.")
        active: set[int] = set()
        stack: list[tuple[Expression, bool]] = [(root, False)]
        while stack:
            expression, expanded = stack.pop()
            key = id(expression)
            if key in self._index:
                continue
            if expanded:
                active.discard(key)
                self._index[key] = len(self.rows)
                self._keep.append(expression)
                self.rows.append(
                    [
                        _text(expression.kind),
                        _text(expression.name),
                        _text(expression.entity),
                        [self._index[id(child)] for child in expression.children],
                    ]
                )
                continue
            if key in active:
                raise RustServiceQueryPlannerError("Service query planner expression has a cycle.")
            if len(active) + len(self.rows) >= MAX_EXPRESSION_NODES:
                raise RustServiceQueryPlannerError(
                    "Service query planner expression node budget exceeded."
                )
            active.add(key)
            stack.append((expression, True))
            for child in reversed(expression.children):
                if not isinstance(child, Expression):
                    raise RustServiceQueryPlannerError(
                        "Service query planner requires Expression nodes."
                    )
                if id(child) in active:
                    raise RustServiceQueryPlannerError(
                        "Service query planner expression has a cycle."
                    )
                if id(child) not in self._index:
                    stack.append((child, False))
        return self._index[id(root)]

    def add_all(self, roots: Iterable[object]) -> list[int]:
        return [self.add(root) for root in roots]


def _query_parts(table: _NodeTable, query: QuerySpec) -> dict[str, Any]:
    return {
        "select": [[_text(item.alias), table.add(item.expression)] for item in query.select],
        "filters": table.add_all(item.expression for item in query.filters),
        "selections": table.add_all(item.expression for item in query.selections),
        "group_by": table.add_all(query.group_by),
    }


def _call(operation: str, **fields: Any) -> dict[str, Any]:
    request = {"protocol": PROTOCOL, "op": operation, **fields}
    return parse_response(_invoke(_BRIDGE.encode(request)))


def has_calculated_query_fields_native(
    query: QuerySpec, model: SemanticModel | None, dataset_name: str
) -> bool:
    if not isinstance(query, QuerySpec):
        raise RustServiceQueryPlannerError("Service query planner requires a QuerySpec.")
    table = _NodeTable()
    entities: list[list[Any]] = []
    metrics: list[list[Any]] = []
    if model is not None:
        entities = [
            [
                _text(entity.name),
                [[_text(field.name), field.expression is not None] for field in entity.fields],
            ]
            for entity in model.entities
        ]
        if any(has_expression for _name, fields in entities for _field, has_expression in fields):
            metrics = [
                [_text(metric.name), table.add(metric.expression)] for metric in model.metrics
            ]
    parts = _query_parts(table, query)
    parts["sort_by"] = table.add_all(item.expression for item in query.sort_by)
    envelope = _call(
        "has_calculated_query_fields",
        nodes=table.rows,
        model_present=model is not None,
        entities=entities,
        metrics=metrics,
        dataset_name=_text(dataset_name),
        **parts,
    )
    result = envelope.get("result")
    if (
        envelope["status"] != "ok"
        or not isinstance(result, dict)
        or set(result) != {"calculated"}
        or type(result["calculated"]) is not bool
    ):
        raise RustServiceQueryPlannerError("Service query planner calculated result is invalid.")
    return result["calculated"]


def plan_native(policy: QueryPolicy, query: QuerySpec) -> planner_module.PlannedQuery:
    if not isinstance(query, QuerySpec) or not isinstance(policy, QueryPolicy):
        raise RustServiceQueryPlannerError(
            "Service query planner requires a QuerySpec and a QueryPolicy."
        )
    inspected: list[Any] = [
        query,
        *query.select,
        *query.filters,
        *query.selections,
        *query.group_by,
        *query.sort_by,
    ]
    raw_attributes = [
        [attr for attr in planner_module._RAW_ATTRS if hasattr(node, attr)] for node in inspected
    ]
    table = _NodeTable()
    parts = _query_parts(table, query)
    envelope = _call(
        "plan",
        nodes=table.rows,
        raw_attributes=raw_attributes,
        policy={
            "allowed_datasources": _strings(policy.allowed_datasources),
            "allowed_fields": _strings(policy.allowed_fields),
            "denied_fields": _strings(policy.denied_fields),
            "max_limit": _limit(policy.max_limit),
            "default_limit": _limit(policy.default_limit),
            "require_non_empty_select": bool(policy.require_non_empty_select),
            "reject_raw_expressions": bool(policy.reject_raw_expressions),
        },
        from_datasource=_text(query.from_datasource),
        limit=_limit(query.limit),
        **parts,
    )
    if envelope["status"] == "policy_violation":
        raise planner_module.PolicyViolationError(envelope["message"])
    result = envelope["result"]
    applied = result.get("applied")
    new_limit = result.get("limit")
    if (
        set(result) != {"limit", "applied"}
        or (new_limit is not None and type(new_limit) is not int)
        or not isinstance(applied, list)
        or len(applied) > 1
        or any(type(note) is not str for note in applied)
    ):
        raise RustServiceQueryPlannerError("Service query planner plan result is invalid.")
    if new_limit == query.limit:
        return planner_module.PlannedQuery(query=query, applied=tuple(applied), policy=policy)
    return planner_module.PlannedQuery(
        query=replace(query, limit=new_limit), applied=tuple(applied), policy=policy
    )


def _same_plan(
    left: planner_module.PlannedQuery, right: planner_module.PlannedQuery, query: Any
) -> bool:
    return (
        left == right
        and left.policy is right.policy
        and (left.query is query) == (right.query is query)
    )


def _dispatch(
    python_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[_T, _T], bool],
) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(),
        python_call,
        native_call,
        policy=ShadowPolicy(compared_errors=(planner_module.PolicyViolationError,), error_attrs=("args",)),
        equivalent=same,
    )


def has_calculated_query_fields(
    query: QuerySpec, model: SemanticModel | None, dataset_name: str
) -> bool:
    return _dispatch(
        lambda: planner_module._has_calculated_query_fields_python(query, model, dataset_name),
        lambda: has_calculated_query_fields_native(query, model, dataset_name),
        lambda native, original: type(native) is type(original) and native == original,
    )


def plan(policy: QueryPolicy, query: QuerySpec) -> planner_module.PlannedQuery:
    return _dispatch(
        lambda: planner_module.QueryPlanner._plan_python(policy, query),
        lambda: plan_native(policy, query),
        lambda native, original: _same_plan(native, original, query),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceQueryPlannerError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "has_calculated_query_fields",
    "has_calculated_query_fields_native",
    "parse_response",
    "plan",
    "plan_native",
]
