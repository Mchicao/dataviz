from __future__ import annotations

from collections.abc import Sequence
from dataclasses import replace
from datetime import UTC, date, datetime

from apps.dataviz_service.runtime.errors import (
    DataVizRuntimeError,
    QueryInputTooLargeError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.rust_executor import MAX_AST_NODES
from core.contracts.query_ast import Predicate, QuerySpec, resolve_relative_dates
from core.contracts.semantic_ir import DataType, SemanticModel

_TEMPORAL_TYPES = frozenset({DataType.DATE, DataType.DATETIME})


def utc_today() -> date:
    return datetime.now(UTC).date()


def has_relative_dates(query: QuerySpec) -> bool:
    return any(predicate.op == "relative_date" for predicate in (*query.filters, *query.selections))


def _check_target(query: QuerySpec, predicate: Predicate, model: SemanticModel) -> None:
    expression = predicate.expression
    if expression.kind == "field_ref":
        owner = expression.entity or query.from_datasource
        for entity in model.entities:
            if entity.name != owner:
                continue
            for field in entity.fields:
                if (
                    field.name == expression.name
                    and field.expression is None
                    and field.data_type in _TEMPORAL_TYPES
                ):
                    return
    raise UnknownFieldError("Relative date filters require a physical date or datetime field.")


def expand_relative_date_queries(
    queries: Sequence[QuerySpec], model: SemanticModel | None, anchor: date | None = None,
) -> list[QuerySpec]:
    pending = [
        (query, predicate)
        for query in queries
        for predicate in (*query.filters, *query.selections)
        if predicate.op == "relative_date"
    ]
    if not pending:
        return list(queries)
    if model is None:
        raise UnknownFieldError("Relative date filters require a semantic model.")
    for query, predicate in pending:
        _check_target(query, predicate, model)
    try:
        windows = iter(resolve_relative_dates(
            [predicate.values for _, predicate in pending], utc_today() if anchor is None else anchor,
        ))
    except ValueError as exc:
        raise DataVizRuntimeError(str(exc)) from exc

    def expand(predicates: Sequence[Predicate]) -> list[Predicate]:
        expanded = []
        for predicate in predicates:
            if predicate.op != "relative_date":
                expanded.append(predicate)
                continue
            start, end = next(windows)
            expanded.append(Predicate("gte", predicate.expression, [start.isoformat()]))
            expanded.append(Predicate("lt", predicate.expression, [end.isoformat()]))
        return expanded

    resolved = []
    for query in queries:
        if not has_relative_dates(query):
            resolved.append(query)
            continue
        expanded = replace(query, filters=expand(query.filters), selections=expand(query.selections))
        clauses = (expanded.select, expanded.filters, expanded.group_by, expanded.sort_by, expanded.selections)
        if sum(map(len, clauses)) > MAX_AST_NODES:
            raise QueryInputTooLargeError("Resolved relative date filters exceed the query predicate budget.")
        resolved.append(expanded)
    return resolved


def expand_relative_dates(query: QuerySpec, model: SemanticModel | None, anchor: date | None = None) -> QuerySpec:
    return expand_relative_date_queries([query], model, anchor)[0]


__all__ = ["expand_relative_date_queries", "expand_relative_dates", "has_relative_dates", "utc_today"]
