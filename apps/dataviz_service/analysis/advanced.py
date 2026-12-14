from __future__ import annotations

import logging
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import replace
from datetime import date, datetime
from datetime import time as clock
from decimal import Decimal
from typing import Any

from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

PROTOCOL = "dataviz.advanced_analytics.v1"
BINARY_ENV = "DATAVIZ_ADVANCED_ANALYTICS_BINARY"
TIMEOUT_SECONDS = 20.0
MAX_CONTINGENCY_ROWS = 50_000
MAX_BRANCH_MEMBERS = 10_000
MAX_CANDIDATES = 12
MAX_PATH = 16
MAX_CATALOG_MEMBERS = 200
MAX_MEMBER_LOOKUPS = 24
MAX_QUESTION = 500
MAX_ANSWER_ROWS = 1000
OPERATIONS = frozenset({"key_influencers", "decomposition", "ask"})
_logger = logging.getLogger(__name__)

QueryRunner = Callable[[Sequence[QuerySpec]], list[Dataset]]


class AdvancedAnalyticsError(ValueError):
    pass


class AnalysisRequestError(ValueError):

    def __init__(self, code: str, status: int = 400) -> None:
        super().__init__(code)
        self.code = code
        self.status = status


_BRIDGE = RustBridge(
    "rust_advanced_analytics",
    "Advanced analytics",
    AdvancedAnalyticsError,
    lambda: BridgeLimits(TIMEOUT_SECONDS, 24 * 1024 * 1024, 8 * 1024 * 1024, 32, 2_000_000, 64 * 1024),
    logger=_logger,
)


def compute(request: Mapping[str, Any]) -> dict[str, Any]:
    binary = configured_rust_binary("dataviz-advanced-analytics", BINARY_ENV, AdvancedAnalyticsError,
                                    "Advanced analytics")
    raw = _BRIDGE.invoke(_BRIDGE.encode(dict(request)), time.monotonic() + TIMEOUT_SECONDS, binary=binary)
    response = _BRIDGE.decode(raw, PROTOCOL)
    if response.get("status") == "ok" and set(response) == {"protocol", "status", "result"}:
        return response["result"]
    reason = response.get("reason")
    if response.get("status") == "rejected" and isinstance(reason, str):
        raise AnalysisRequestError(f"ANALYSIS_{reason.upper()}")
    _BRIDGE.rejected(response)


def _scalar(value: Any) -> str | int | float | bool | None:
    if value is None or isinstance(value, (str, int, float, bool)):
        return value
    if isinstance(value, (date, datetime, clock)):
        return value.isoformat()
    if isinstance(value, Decimal):
        return int(value) if value == value.to_integral_value() else float(value)
    raise AnalysisRequestError("ANALYSIS_NON_SCALAR_RESULT")


def _keys(body: Mapping[str, Any], required: set[str], optional: set[str]) -> None:
    if not required <= set(body) <= required | optional:
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")


def _query(raw: Any) -> QuerySpec:
    if not isinstance(raw, Mapping):
        raise AnalysisRequestError("INVALID_ANALYSIS_QUERY")
    try:
        query = QuerySpec.from_dict(raw)
    except (KeyError, TypeError, ValueError, RecursionError):
        raise AnalysisRequestError("INVALID_ANALYSIS_QUERY") from None
    if query.limit is not None or query.offset is not None:
        raise AnalysisRequestError("INVALID_ANALYSIS_QUERY")
    return query


def _bounded(run: QueryRunner, queries: Sequence[QuerySpec], cap: int) -> list[Dataset]:
    results = run([replace(query, limit=cap + 1) for query in queries])
    if len(results) != len(queries):
        raise AnalysisRequestError("ANALYSIS_QUERY_FAILED", 502)
    if any(len(result.rows) > cap for result in results):
        raise AnalysisRequestError("ANALYSIS_INPUT_TRUNCATED", 413)
    return results


def _items(query: QuerySpec) -> dict[str, SelectItem]:
    return {item.alias: item for item in query.select if item.alias}


def _number(body: Mapping[str, Any], key: str) -> float | None:
    value = body.get(key)
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    return value


def key_influencers(body: Mapping[str, Any], run: QueryRunner) -> dict[str, Any]:
    _keys(body, {"operation", "query", "outcome", "factors", "count", "target"},
          {"alpha", "min_group", "max_depth"})
    query = _query(body["query"])
    items = _items(query)
    outcome, factors, count = body["outcome"], body["factors"], body["count"]
    if (not isinstance(outcome, str) or not isinstance(count, str) or not isinstance(factors, list)
            or not 1 <= len(factors) <= 8 or not all(isinstance(f, str) for f in factors)
            or len({outcome, count, *factors}) != len(factors) + 2):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    grouped = [items.get(alias) for alias in (outcome, *factors)]
    counter = items.get(count)
    if (any(item is None or item.expression.kind != "field_ref" for item in grouped)
            or counter is None or counter.expression.kind != "agg" or counter.expression.name != "count"
            or len(query.select) != len(factors) + 2
            or sorted(map(repr, query.group_by)) != sorted(repr(item.expression) for item in grouped if item)):
        raise AnalysisRequestError("INVALID_ANALYSIS_QUERY")
    target = body["target"]
    if target is not None and not isinstance(target, (str, int, float, bool)):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    [dataset] = _bounded(run, [replace(query, sort_by=[])], MAX_CONTINGENCY_ROWS)
    rows = [{"outcome": _scalar(row.get(outcome)), "members": [_scalar(row.get(f)) for f in factors],
             "count": _scalar(row.get(count)) or 0} for row in dataset.rows]
    request: dict[str, Any] = {"operation": "key_influencers", "factors": factors, "target": target, "rows": rows}
    for key in ("alpha", "min_group", "max_depth"):
        value = _number(body, key)
        if value is not None:
            request[key] = value
    return {"operation": "key_influencers", "result": compute(request), "input_rows": len(rows)}


def _field(raw: Any) -> Expression:
    if (not isinstance(raw, Mapping) or set(raw) - {"entity", "name"} or not isinstance(raw.get("name"), str)
            or not raw["name"] or not isinstance(raw.get("entity", ""), str)):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    return Expression(kind="field_ref", name=raw["name"], entity=raw.get("entity", ""))


def decomposition(body: Mapping[str, Any], run: QueryRunner) -> dict[str, Any]:
    _keys(body, {"operation", "query", "value", "candidates", "path"}, {"mode"})
    query = _query(body["query"])
    value = body["value"]
    items = _items(query)
    if (not isinstance(value, str) or value not in items or len(query.select) != 1 or query.group_by
            or items[value].expression.kind not in {"agg", "measure_ref"}):
        raise AnalysisRequestError("INVALID_ANALYSIS_QUERY")
    mode = body.get("mode", "high")
    candidates, path = body["candidates"], body["path"]
    if (mode not in {"high", "low"} or not isinstance(candidates, list) or not isinstance(path, list)
            or not 1 <= len(candidates) <= MAX_CANDIDATES or len(path) > MAX_PATH):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    filters = list(query.filters)
    used: set[tuple[str, str]] = set()
    for step in path:
        if not isinstance(step, Mapping) or set(step) != {"field", "value"}:
            raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
        expression = _field(step["field"])
        member = step["value"]
        if member is not None and not isinstance(member, (str, int, float, bool)):
            raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
        used.add((expression.entity, expression.name))
        filters.append(Predicate(op="is_null", expression=expression) if member is None
                       else Predicate(op="eq", expression=expression, values=[member]))
    aliases: list[str] = []
    queries: list[QuerySpec] = []
    for raw in candidates:
        if not isinstance(raw, Mapping) or set(raw) != {"alias", "field"} or not isinstance(raw["alias"], str):
            raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
        expression = _field(raw["field"])
        if (expression.entity, expression.name) in used or raw["alias"] in aliases or raw["alias"] == value:
            raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
        aliases.append(raw["alias"])
        queries.append(replace(query, filters=filters, group_by=[expression], sort_by=[],
                               select=[SelectItem(expression, alias=raw["alias"]), *query.select]))
    results = _bounded(run, queries, MAX_BRANCH_MEMBERS)
    request = {"operation": "decomposition", "mode": mode, "candidates": [
        {"alias": alias, "members": [{"value": _scalar(row.get(alias)), "metric": _scalar(row.get(value))}
                                     for row in result.rows]}
        for alias, result in zip(aliases, results, strict=True)]}
    return {"operation": "decomposition", "result": compute(request)}


def _synonyms(item: Any) -> list[str]:
    return list(getattr(item, "synonyms", ()) or ())


def _catalog(model: SemanticModel, datasource: str) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    entities = {entity.name for entity in model.entities if not entity.hidden}
    if datasource not in entities and len(entities) != 1:
        raise AnalysisRequestError("ANALYSIS_UNKNOWN_DATASOURCE")

    def scope(name: str) -> str:
        return "" if name == datasource else name

    measures = [{"name": m.name, "entity": scope(m.entity) if m.entity else "", "synonyms": _synonyms(m)}
                for m in model.metrics if not m.hidden]
    fields = [{"name": f.name, "entity": scope(e.name), "data_type": f.data_type.value, "synonyms": _synonyms(f)}
              for e in model.entities if not e.hidden for f in e.fields
              if not f.hidden and not f.name.startswith("__")]
    return measures[:200], fields[:500]


def ask(body: Mapping[str, Any], run: QueryRunner, model: SemanticModel | None) -> dict[str, Any]:
    _keys(body, {"operation", "question", "datasource"}, {"context"})
    question, datasource = body["question"], body["datasource"]
    if (not isinstance(question, str) or not question.strip() or len(question) > MAX_QUESTION
            or not isinstance(datasource, str) or not datasource):
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    if model is None:
        raise AnalysisRequestError("ANALYSIS_MODEL_UNAVAILABLE", 409)
    measures, fields = _catalog(model, datasource)
    if not measures:
        raise AnalysisRequestError("ANALYSIS_NO_MEASURES", 409)
    lookups = [f for f in fields if f["entity"] == "" and f["data_type"] in {"string", "boolean"}][:MAX_MEMBER_LOOKUPS]
    if lookups:
        member_queries = [QuerySpec(from_datasource=datasource,
                                    select=[SelectItem(Expression(kind="field_ref", name=f["name"]), alias="member")],
                                    group_by=[Expression(kind="field_ref", name=f["name"])],
                                    limit=MAX_CATALOG_MEMBERS + 1) for f in lookups]
        for field, result in zip(lookups, run(member_queries), strict=True):
            if len(result.rows) <= MAX_CATALOG_MEMBERS:
                field["members"] = [_scalar(row.get("member")) for row in result.rows]
    request = {"operation": "ask", "question": question, "datasource": datasource,
               "measures": measures, "fields": fields, "context": body.get("context")}
    result = compute(request)
    if result.get("status") != "answered":
        return {"operation": "ask", "result": result}
    try:
        planned = QuerySpec.from_dict(result["query"])
    except (KeyError, TypeError, ValueError):
        raise AnalysisRequestError("ANALYSIS_QUERY_FAILED", 502) from None
    cap = planned.limit if planned.limit is not None else MAX_ANSWER_ROWS
    [dataset] = run([replace(planned, limit=cap + 1)])
    rows = dataset.rows[:cap]
    columns = {alias: [_scalar(row.get(alias)) for row in rows] for alias in result["aliases"]}
    return {"operation": "ask", "result": result, "data": columns, "row_count": len(rows),
            "truncated": len(dataset.rows) > cap}


def execute(body: Any, run: QueryRunner, model: Callable[[], SemanticModel | None]) -> dict[str, Any]:
    if not isinstance(body, Mapping) or body.get("operation") not in OPERATIONS:
        raise AnalysisRequestError("INVALID_ANALYSIS_REQUEST")
    operation = body["operation"]
    if operation == "key_influencers":
        return key_influencers(body, run)
    if operation == "decomposition":
        return decomposition(body, run)
    return ask(body, run, model())
