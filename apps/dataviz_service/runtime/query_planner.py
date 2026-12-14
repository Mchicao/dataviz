
from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Any

from apps.dataviz_service.runtime.errors import DataVizRuntimeError
from core.contracts.query_ast import QueryPolicy, QuerySpec, SortKey
from core.contracts.semantic_ir import Expression, SemanticModel, walk_expression

_RAW_ATTRS: tuple[str, ...] = ("raw_sql", "raw_expr", "raw_expression", "python_code")


class PolicyViolationError(DataVizRuntimeError):
    pass


def has_calculated_query_fields(
    query: QuerySpec, model: SemanticModel | None, dataset_name: str
) -> bool:
    from apps.dataviz_service.runtime import rust_query_planner

    return rust_query_planner.has_calculated_query_fields(query, model, dataset_name)


def _has_calculated_query_fields_python(
    query: QuerySpec, model: SemanticModel | None, dataset_name: str
) -> bool:
    if model is None:
        return False
    calculated = {
        (entity.name, field.name)
        for entity in model.entities
        for field in entity.fields
        if field.expression is not None
    }
    if not calculated:
        return False
    metrics = {metric.name: metric.expression for metric in model.metrics}
    pending = [item.expression for item in query.select]
    pending.extend(item.expression for item in (*query.filters, *query.selections))
    pending.extend(query.group_by)
    aliases = {item.alias for item in query.select if item.alias}
    pending.extend(item.expression for item in query.sort_by
                   if not (item.expression.kind == "field_ref" and not item.expression.entity
                           and item.expression.name in aliases))
    seen: set[str] = set()
    visits = 0
    while pending:
        node = pending.pop()
        visits += 1
        if visits > 4096:
            return True
        if node.kind == "field_ref" and (node.entity or dataset_name, node.name) in calculated:
            return True
        if node.kind == "measure_ref" and node.name in metrics and node.name not in seen:
            seen.add(node.name)
            pending.append(metrics[node.name])
        pending.extend(node.children)
    return False


def sort_by_outputs(query: QuerySpec) -> QuerySpec:
    named = {"field_ref", "measure_ref"}
    names = [item.alias or (item.expression.name if item.expression.kind in named else "")
             for item in query.select]
    sources = {item.expression.name for item, name in zip(query.select, names, strict=True)
               if item.expression.kind in named and item.expression.name != name}

    def output(key: SortKey) -> SortKey:
        matches = {name for item, name in zip(query.select, names, strict=True) if item.expression == key.expression}
        name = next(iter(matches)) if len(matches) == 1 else ""
        if not name or names.count(name) != 1 or name in sources:
            return key
        return replace(key, expression=Expression(kind="field_ref", name=name))

    sort = [output(key) for key in query.sort_by]
    return query if sort == query.sort_by else replace(query, sort_by=sort)


@dataclass(frozen=True)
class PlannedQuery:

    query: QuerySpec
    applied: tuple[str, ...]
    policy: QueryPolicy


class QueryPlanner:

    def __init__(self, policy: QueryPolicy | None = None) -> None:
        self._policy = policy or QueryPolicy()

    @property
    def policy(self) -> QueryPolicy:
        return self._policy

    def plan(self, query: QuerySpec) -> PlannedQuery:
        from apps.dataviz_service.runtime import rust_query_planner

        return rust_query_planner.plan(self._policy, query)

    @classmethod
    def _plan_python(cls, policy: QueryPolicy, query: QuerySpec) -> PlannedQuery:
        cls._reject_raw_expressions(query, policy)
        cls._check_datasource(query, policy)
        cls._check_fields(query, policy)
        cls._check_non_empty_select(query, policy)
        new_limit, note = cls._enforce_limit(query.limit, policy)
        applied: list[str] = [note] if note else []
        if new_limit == query.limit:
            return PlannedQuery(query=query, applied=tuple(applied), policy=policy)
        rewritten = replace(query, limit=new_limit)
        return PlannedQuery(query=rewritten, applied=tuple(applied), policy=policy)

    @staticmethod
    def _reject_raw_expressions(query: QuerySpec, policy: QueryPolicy) -> None:
        if not policy.reject_raw_expressions:
            return
        nodes: list[Any] = [
            query,
            *query.select,
            *query.filters,
            *getattr(query, "selections", ()),
            *query.group_by,
            *query.sort_by,
        ]
        for node in nodes:
            leaked = [attr for attr in _RAW_ATTRS if hasattr(node, attr)]
            if leaked:
                raise PolicyViolationError(
                    f"raw expression attribute(s) {leaked!r} are forbidden in the query AST"
                )

    @staticmethod
    def _check_datasource(query: QuerySpec, policy: QueryPolicy) -> None:
        if policy.allowed_datasources and query.from_datasource not in policy.allowed_datasources:
            raise PolicyViolationError(
                f"datasource {query.from_datasource!r} not in policy allowlist "
                f"({len(policy.allowed_datasources)} allowed)"
            )

    @staticmethod
    def _check_fields(query: QuerySpec, policy: QueryPolicy) -> None:
        if not policy.allowed_fields and not policy.denied_fields:
            return
        expressions: list[Expression] = [item.expression for item in query.select]
        expressions.extend(predicate.expression for predicate in query.filters)
        expressions.extend(predicate.expression for predicate in query.selections)
        expressions.extend(query.group_by)
        referenced = [
            node.name
            for expression in expressions
            for node in walk_expression(expression)
            if node.kind == "field_ref"
        ]
        for name in referenced:
            if name in policy.denied_fields:
                raise PolicyViolationError(f"field {name!r} is denied by policy")
            if policy.allowed_fields and name not in policy.allowed_fields:
                raise PolicyViolationError(f"field {name!r} not in field allowlist")

    @staticmethod
    def _check_non_empty_select(query: QuerySpec, policy: QueryPolicy) -> None:
        if policy.require_non_empty_select and not query.select:
            raise PolicyViolationError(
                "policy requires an explicit select list (SELECT * is not allowed)"
            )
        if not query.select and (policy.allowed_fields or policy.denied_fields):
            raise PolicyViolationError(
                "field policy requires an explicit select list (SELECT * is not allowed)"
            )

    @staticmethod
    def _enforce_limit(limit: int | None, policy: QueryPolicy) -> tuple[int | None, str]:
        if limit is None:
            if policy.default_limit is not None:
                return policy.default_limit, f"default_limit applied: {policy.default_limit}"
            return None, ""
        if policy.max_limit is not None and limit > policy.max_limit:
            return policy.max_limit, f"limit clamped: {limit} -> {policy.max_limit}"
        return limit, ""

__all__ = [
    "PlannedQuery",
    "PolicyViolationError",
    "QueryPlanner",
    "sort_by_outputs",
]
