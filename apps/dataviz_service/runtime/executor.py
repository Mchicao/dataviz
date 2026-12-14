
from __future__ import annotations

import math
import re
from collections import defaultdict
from collections.abc import Mapping, Sequence
from copy import copy
from dataclasses import replace
from datetime import date, datetime, timedelta
from decimal import Decimal, localcontext
from statistics import median
from typing import Any

from apps.dataviz_service.runtime.errors import (
    OpaqueDAXExecutionUnavailableError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.runtime.rust_executor import (
    RustQueryConfig,
    datasets_match,
    execute_rust_query,
    log_shadow_status,
    shadow_status,
)
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel, walk_expression


def _sort_key(value: Any) -> tuple[int, Any]:
    return (1, 0) if value is None else (0, value)


def _sum_values(values: Sequence[Any]) -> Any:
    if not any(isinstance(value, Decimal) for value in values) or not all(
            isinstance(value, (Decimal, int)) for value in values):
        return sum(values)
    decimals = [value if isinstance(value, Decimal) else Decimal(value) for value in values]
    if any(not value.is_finite() for value in decimals):
        raise UnknownFieldError("Decimal aggregate requires finite values.")
    precision = max(value.adjusted() for value in decimals) - min(
        value.as_tuple().exponent for value in decimals) + 1 + len(str(len(decimals)))
    if precision > 128:
        raise UnknownFieldError("Decimal sum exceeds the 128-digit precision budget.")
    with localcontext() as context:
        context.prec = max(context.prec, precision)
        return sum(decimals)

_TEXT_FILTER_OPS = frozenset({
    "contains", "not_contains", "starts_with", "not_starts_with", "ends_with", "not_ends_with"})
_MISMATCH = object()


def filter_operand(value: Any, operand: Any) -> Any:
    if value is None or operand is None:
        return operand
    if isinstance(value, bool) != isinstance(operand, bool):
        return _MISMATCH
    if isinstance(value, Decimal) and isinstance(operand, float):
        return Decimal(repr(operand)) if math.isfinite(operand) else _MISMATCH
    if isinstance(value, datetime) and value.tzinfo is None and isinstance(operand, str):
        try:
            day = date.fromisoformat(operand)
        except ValueError:
            return _MISMATCH
        return datetime(day.year, day.month, day.day)
    if isinstance(value, date) and not isinstance(value, datetime) and isinstance(operand, str):
        try:
            return date.fromisoformat(operand)
        except ValueError:
            return _MISMATCH
    return operand


class QueryExecutor:

    def __init__(
        self,
        model: SemanticModel | None = None,
        parameters: Mapping[str, object] | None = None,
        runtime_parameters: Mapping[str, object] | None = None,
        *,
        principal: Principal | None = None,
        rls_roles: frozenset[str] = frozenset(),
    ) -> None:
        self._model = model
        self._principal = principal
        self._rls_roles = rls_roles
        self._active_references: set[tuple[str, str]] = set()
        self._configured_parameters = dict(parameters or {})
        self.metrics = {metric.name: metric for metric in (model.metrics if model else ())}
        self.calculated_fields = {
            model_field.name: model_field.expression
            for entity in (model.entities if model else ())
            for model_field in entity.fields
            if model_field.expression is not None
        }
        self._calculated_by_entity = {
            entity.name: {field.name: field.expression for field in entity.fields
                          if field.expression is not None}
            for entity in (model.entities if model else ())
        }
        defaults = {
            parameter.name: parameter.default_value
            for parameter in (model.parameters if model else ())
        }
        self._runtime_parameters = dict(runtime_parameters or {})
        defaults.update(self._configured_parameters)
        defaults.update(self._runtime_parameters)
        self.parameters = defaults
        self._rust_config: RustQueryConfig | None = None
        self._lod_partitions: dict[tuple[Any, ...], tuple[Any, ...]] | None = None
        self._lod_results: dict[tuple[Any, ...], tuple[Any, ...]] | None = None

    def execute(self, query: QuerySpec, dataset: Dataset) -> Dataset:
        context = copy(self)
        owner = (query.from_datasource if query.from_datasource in self._calculated_by_entity
                 else dataset.name)
        context.calculated_fields = self._calculated_by_entity.get(owner, {})
        context._active_references = set()
        context._lod_partitions = {}
        context._lod_results = {}
        return context._execute(query, dataset)

    def _execute(self, query: QuerySpec, dataset: Dataset) -> Dataset:
        if query.parameters or query.selections:
            effective = self
            merged_parameters = self._configured_parameters
            if query.parameters:
                if any(
                    self._configured_parameters.get(name) is not value
                    for name, value in query.parameters.items()
                ):
                    merged_parameters = {**self._configured_parameters, **query.parameters}
                    effective = QueryExecutor(
                        model=self._model,
                        parameters=merged_parameters,
                        runtime_parameters=self._runtime_parameters,
                        principal=self._principal,
                        rls_roles=self._rls_roles,
                    )
                    effective._rust_config = self._rust_config
                else:
                    merged_parameters = dict(self._configured_parameters)
                    merged_parameters.update(query.parameters)
            parameters_before = self.parameters
            self.parameters = {
                **parameters_before,
                **merged_parameters,
                **query.parameters,
            }
            try:
                return effective.execute(
                    QuerySpec(
                        from_datasource=query.from_datasource,
                        select=query.select,
                        filters=[*query.filters, *query.selections],
                        group_by=query.group_by,
                        sort_by=query.sort_by,
                        limit=query.limit,
                        parameters={},
                        selections=[],
                        offset=query.offset,
                    ),
                    dataset,
                )
            finally:
                self.parameters = parameters_before
        self._validate(query, dataset)
        rows = self._rls_rows(query, dataset)
        config = (
            self._rust_config
            if self._rust_config is not None
            else RustQueryConfig.from_environment()
        )
        if config.mode == "python":
            return self._compute_python(query, dataset, rows)
        if config.mode == "rust":
            return self._compute_native(query, dataset, rows, config)
        expected = self._compute_python(query, dataset, rows)
        try:
            actual = self._compute_native(query, dataset, rows, config)
        except Exception as exc:
            log_shadow_status(shadow_status(exc))
        else:
            log_shadow_status(shadow_status(None, datasets_match(expected, actual)))
        return expected

    def _compute_native(
        self,
        query: QuerySpec,
        dataset: Dataset,
        rows: list[dict[str, Any]],
        config: RustQueryConfig,
    ) -> Dataset:
        self._check_grouped_projection(query.select or self._all_columns_select(dataset), query)
        offset = query.offset or 0
        if offset:
            query = replace(query, limit=None if query.limit is None else offset + query.limit, offset=None)
        result = execute_rust_query(
            query=query,
            dataset=dataset,
            rows=rows,
            calculated_fields=self.calculated_fields,
            metrics=self.metrics,
            parameters=self.parameters,
            config=config,
        )
        return replace(result, rows=result.rows[offset:]) if offset else result

    def _check_grouped_projection(self, select: Sequence[SelectItem], query: QuerySpec) -> bool:
        grouped = any(self._contains_aggregate(item.expression) for item in select)
        if grouped and any(
            not self._contains_aggregate(item.expression)
            and self._contains_row_reference(item.expression)
            and item.expression not in query.group_by
            for item in select
        ):
            raise UnknownFieldError("cada proyección no agregada debe pertenecer a group_by")
        return grouped

    def _compute_python(
        self,
        query: QuerySpec,
        dataset: Dataset,
        rows: list[dict[str, Any]],
    ) -> Dataset:
        rows = [row for row in rows if all(self._predicate_ok(p, row) for p in query.filters)]
        select = query.select or self._all_columns_select(dataset)
        output_names = self._output_names(select)
        grouped = self._check_grouped_projection(select, query)
        if grouped or query.group_by:
            output = self._aggregate(select, output_names, query.group_by, rows)
        else:
            output = [self._project_row(select, output_names, row, rows) for row in rows]
        output = self._sort(query, select, output_names, output)
        start = query.offset or 0
        if query.limit is not None or start:
            output = output[start:None if query.limit is None else start + query.limit]
        return Dataset(name=f"{dataset.name}__result", columns=output_names, rows=tuple(output))

    def _principal_value(self, expression: Expression) -> str:
        attribute = expression.name or "id"
        if self._principal is None or attribute not in {"id", "tenant_id", "email"}:
            raise SemanticRLSUnavailableError("RLS requires a trusted identity attribute.")
        value = getattr(self._principal, attribute)
        if not isinstance(value, str) or not value.strip():
            raise SemanticRLSUnavailableError("A required RLS identity attribute is missing.")
        return value

    def _validate_rls_expression(self, expression: Expression, dataset: Dataset) -> bool:
        boolean_children = [
            self._validate_rls_expression(child, dataset) for child in expression.children
        ]
        kind = expression.kind
        if kind == "literal":
            if isinstance(expression.value, float) and not math.isfinite(expression.value):
                raise SemanticRLSUnavailableError("RLS literals must be finite.")
            return isinstance(expression.value, bool)
        if kind == "principal":
            self._principal_value(expression)
            return False
        if kind == "field_ref":
            if expression.entity not in {"", dataset.name} or not dataset.has_column(expression.name):
                raise SemanticRLSUnavailableError("RLS requires a physical field of its entity.")
            return expression.data_type.value == "boolean"
        if kind == "binary":
            if expression.op in {"eq", "ne", "lt", "le", "gt", "ge"}:
                return True
            if expression.op in {"and", "or"} and all(boolean_children):
                return True
        if kind == "unary" and expression.op == "not" and all(boolean_children):
            return True
        if kind == "func":
            arity = 2 if expression.name == "contains" else 1
            if expression.name in {"lower", "upper", "trim", "is_blank", "contains"}:
                if len(expression.children) == arity:
                    return expression.name in {"is_blank", "contains"}
        raise SemanticRLSUnavailableError("RLS expression is not safely supported.")

    def _evaluate_rls(
        self, expression: Expression, row: Mapping[str, Any],
        principal_values: dict[str, str],
    ) -> Any:
        if expression.kind == "principal":
            attribute = expression.name or "id"
            value = principal_values.get(attribute)
            if value is None:
                value = principal_values[attribute] = self._principal_value(expression)
            return value
        if expression.kind == "literal":
            return expression.value
        if expression.kind == "field_ref":
            value = row[expression.name]
            if value is not None and not isinstance(value, (str, bool, int, float)):
                raise SemanticRLSUnavailableError("RLS requires scalar field values.")
            if isinstance(value, float) and not math.isfinite(value):
                raise SemanticRLSUnavailableError("RLS field values must be finite.")
            return value
        values = [
            self._evaluate_rls(child, row, principal_values) for child in expression.children
        ]
        if expression.kind == "func":
            return self._function(expression.name, values)
        if expression.kind == "unary":
            if values[0] is None:
                return None
            if type(values[0]) is not bool:
                raise SemanticRLSUnavailableError("RLS logical operands must be boolean.")
            return not values[0]
        left, right = values
        if expression.op in {"and", "or"}:
            if any(value is not None and type(value) is not bool for value in values):
                raise SemanticRLSUnavailableError("RLS logical operands must be boolean.")
            if expression.op == "and":
                return False if any(value is False for value in values) else (
                    None if None in values else True
                )
            return True if any(value is True for value in values) else (
                None if None in values else False
            )
        if left is None or right is None:
            return None
        if isinstance(left, bool) != isinstance(right, bool):
            raise SemanticRLSUnavailableError("RLS cannot compare booleans with other scalar types.")
        return self._binary(expression.op, left, right)

    def _rls_rows(self, query: QuerySpec, dataset: Dataset) -> list[dict[str, Any]]:
        rows = list(dataset.rows)
        if self._model is None or not self._model.rls_intents:
            return rows
        if self._principal is None:
            raise SemanticRLSUnavailableError("Semantic RLS requires an authenticated principal.")
        if self._model.relationships or query.from_datasource != dataset.name:
            raise SemanticRLSUnavailableError("RLS relationship propagation is unavailable.")
        if dataset.name not in {entity.name for entity in self._model.entities}:
            raise SemanticRLSUnavailableError("RLS datasource has no canonical entity.")
        require_physical_rls_identity(self._model, dataset.name)
        policies = [policy for policy in self._model.rls_intents if policy.entity == dataset.name]
        for policy in policies:
            if not self._validate_rls_expression(policy.expression, dataset):
                raise SemanticRLSUnavailableError("RLS policy must return a boolean.")
            if any(not isinstance(role, str) or not role.strip() for role in policy.roles):
                raise SemanticRLSUnavailableError("RLS policy roles are invalid.")
        active = [policy for policy in policies if not policy.roles or self._rls_roles.intersection(policy.roles)]
        if any(policy.roles for policy in policies) and not any(policy.roles for policy in active):
            return []
        try:
            principal_values: dict[str, str] = {}
            return [row for row in rows if all(
                self._evaluate_rls(policy.expression, row, principal_values) is True
                for policy in active
            )]
        except (KeyError, TypeError, ValueError, OverflowError) as exc:
            raise SemanticRLSUnavailableError("RLS policy could not be evaluated safely.") from exc

    @staticmethod
    def _all_columns_select(dataset: Dataset) -> list[SelectItem]:
        return [
            SelectItem(Expression(kind="field_ref", name=column), alias=column)
            for column in dataset.columns
        ]

    def _validate(self, query: QuerySpec, dataset: Dataset) -> None:
        expressions = [item.expression for item in query.select]
        expressions.extend(predicate.expression for predicate in query.filters)
        expressions.extend(query.group_by)
        output_names = {self._output_name(item) for item in query.select}
        expressions.extend(
            key.expression
            for key in query.sort_by
            if not (key.expression.kind == "field_ref" and not key.expression.entity
                    and key.expression.name in output_names)
        )
        for expression in expressions:
            for node in self._walk_resolved(expression):
                if node.kind == "opaque":
                    raise OpaqueDAXExecutionUnavailableError(
                        "Opaque DAX requires an authorized DAX execution capability; "
                        "the neutral runtime will not reinterpret it."
                    )
                if (
                    node.kind == "field_ref"
                    and node.entity not in {"", dataset.name, query.from_datasource}
                ):
                    raise UnknownFieldError("Qualified field requires a resolved relationship input.")
                if (
                    node.kind == "field_ref"
                    and not dataset.has_column(node.name)
                    and node.name not in self.calculated_fields
                ):
                    raise UnknownFieldError(
                        f"campo {node.name!r} no existe en dataset {dataset.name!r}"
                    )
                if node.kind == "measure_ref" and node.name not in self.metrics:
                    raise UnknownFieldError(f"medida desconocida: {node.name!r}")
                if (
                    node.kind == "lookup_map"
                    and not dataset.has_column(node.name)
                    and node.name not in self.calculated_fields
                ):
                    raise UnknownFieldError(
                        f"campo {node.name!r} no existe en dataset {dataset.name!r}"
                    )
                if node.kind == "parameter_ref" and node.name not in self.parameters:
                    raise UnknownFieldError(f"parámetro desconocido: {node.name!r}")
                if (
                    node.kind == "set_membership"
                    and not dataset.has_column(node.entity)
                    and node.entity not in self.calculated_fields
                ):
                    raise UnknownFieldError(
                        f"campo {node.entity!r} no existe en dataset {dataset.name!r}"
                    )

    def _walk_resolved(self, expression: Expression, seen: set[str] | None = None):
        seen = seen or set()
        for node in walk_expression(expression):
            yield node
            if node.kind == "measure_ref" and node.name in self.metrics and node.name not in seen:
                seen.add(node.name)
                yield from self._walk_resolved(self.metrics[node.name].expression, seen)
            if (
                node.kind == "field_ref"
                and node.name in self.calculated_fields
                and f"field:{node.name}" not in seen
            ):
                seen.add(f"field:{node.name}")
                yield from self._walk_resolved(self.calculated_fields[node.name], seen)

    def _predicate_ok(self, predicate: Predicate, row: Mapping[str, Any]) -> bool:
        op = predicate.op
        if op == "relative_date":
            raise UnknownFieldError("Relative date predicates must be resolved before execution.")
        value = self._evaluate(predicate.expression, [row], row)
        values = predicate.values if op in _TEXT_FILTER_OPS else [
            filter_operand(value, operand) for operand in predicate.values]
        if op == "is_null":
            return value is None
        if op == "is_not_null":
            return value is not None
        if op == "eq":
            return value == values[0]
        if op == "ne":
            return value != values[0]
        if op == "in":
            return value in values
        if op == "not_in":
            return value not in values
        if value is None:
            return False
        if op in {
            "contains",
            "not_contains",
            "starts_with",
            "not_starts_with",
            "ends_with",
            "not_ends_with",
        }:
            source = str(value).casefold()
            pattern = str(values[0]).casefold()
            matches = (
                pattern in source
                if op in {"contains", "not_contains"}
                else source.startswith(pattern)
                if op in {"starts_with", "not_starts_with"}
                else source.endswith(pattern)
            )
            return not matches if op.startswith("not_") else matches
        try:
            if op == "between":
                return values[0] <= value <= values[1]
            if op == "gt":
                return value > values[0]
            if op == "gte":
                return value >= values[0]
            if op == "lt":
                return value < values[0]
            if op == "lte":
                return value <= values[0]
        except TypeError:
            return False
        raise UnknownFieldError(f"operador no implementado: {op!r}")

    def _aggregate(
        self,
        select: Sequence[SelectItem],
        output_names: Sequence[str],
        group_by: Sequence[Expression],
        rows: list[dict[str, Any]],
    ) -> list[dict[str, Any]]:
        groups: dict[tuple[Any, ...], list[dict[str, Any]]] = defaultdict(list)
        order: list[tuple[Any, ...]] = []
        if group_by:
            for row in rows:
                key = tuple(
                    self._evaluate(expr, [row], row, all_rows=rows, group_by=group_by)
                    for expr in group_by
                )
                if key not in groups:
                    order.append(key)
                groups[key].append(row)
        else:
            groups[()] = rows
            order.append(())
        reusable_windows: set[int] = set()
        for index, item in enumerate(select):
            expression = next(
                (node for node in self._walk_resolved(item.expression) if node.kind != "measure_ref"),
                None,
            )
            if (
                expression is None
                or expression.kind != "window"
                or expression.name not in {"min", "max", "sum", "size"}
            ):
                continue
            if not any(
                (node.kind == "func" and node.name in {"now", "today"})
                or (node.kind == "lookup_map" and node.name in self.calculated_fields)
                or (node.kind == "set_membership" and node.entity in self.calculated_fields)
                for dependency in (*group_by, expression)
                for node in self._walk_resolved(dependency)
            ):
                reusable_windows.add(index)
        window_values: dict[int, Any] = {}
        return [
            self._project_group(
                select, output_names, groups[key], rows, group_by, reusable_windows, window_values
            )
            for key in order
        ]

    def _project_row(
        self,
        select: Sequence[SelectItem],
        output_names: Sequence[str],
        row: dict[str, Any],
        all_rows: list[dict[str, Any]],
    ) -> dict[str, Any]:
        return {
            name: self._evaluate(item.expression, [row], row, all_rows=all_rows)
            for item, name in zip(select, output_names, strict=True)
        }

    def _project_group(
        self,
        select: Sequence[SelectItem],
        output_names: Sequence[str],
        rows: list[dict[str, Any]],
        all_rows: list[dict[str, Any]],
        group_by: Sequence[Expression],
        reusable_windows: set[int],
        window_values: dict[int, Any],
    ) -> dict[str, Any]:
        first = rows[0] if rows else {}
        output: dict[str, Any] = {}
        for index, (item, name) in enumerate(zip(select, output_names, strict=True)):
            if index in window_values:
                output[name] = window_values[index]
                continue
            value = self._evaluate(
                item.expression, rows, first, all_rows=all_rows, group_by=group_by
            )
            output[name] = value
            if index in reusable_windows:
                window_values[index] = value
        return output

    def _sort(
        self,
        query: QuerySpec,
        select: Sequence[SelectItem],
        output_names: Sequence[str],
        rows: list[dict[str, Any]],
    ) -> list[dict[str, Any]]:
        if not query.sort_by:
            return rows
        output = list(rows)
        for key in reversed(query.sort_by):
            column = next(
                (name for item, name in zip(select, output_names, strict=True)
                 if item.expression == key.expression),
                self._expression_name(key.expression),
            )
            if not column or any(column not in row for row in output):
                raise UnknownFieldError(f"ordenación fuera de columnas de salida: {column!r}")
            output.sort(
                key=lambda row, name=column: _sort_key(row.get(name)),
                reverse=key.direction == "desc",
            )
        return output

    def _evaluate(
        self,
        expression: Expression,
        rows: Sequence[Mapping[str, Any]],
        row: Mapping[str, Any],
        *,
        all_rows: Sequence[Mapping[str, Any]] | None = None,
        group_by: Sequence[Expression] = (),
    ) -> Any:
        all_rows = all_rows if all_rows is not None else rows
        kind = expression.kind
        if kind == "literal":
            return expression.value
        if kind == "field_ref":
            return self._field_value(
                expression.name, rows, row, all_rows=all_rows, group_by=group_by
            )
        if kind == "parameter_ref":
            return self.parameters[expression.name]
        if kind == "measure_ref":
            return self._evaluate_reference(
                "metric", expression.name,
                self.metrics[expression.name].expression,
                rows,
                row,
                all_rows=all_rows,
                group_by=group_by,
            )
        if kind == "principal":
            return self._principal_value(expression)
        if kind == "agg":
            return self._aggregate_expression(expression, rows, all_rows, group_by)
        if kind == "conditional":
            condition = self._evaluate(
                expression.children[0], rows, row, all_rows=all_rows, group_by=group_by
            )
            branch = expression.children[1] if condition else expression.children[2]
            return self._evaluate(branch, rows, row, all_rows=all_rows, group_by=group_by)
        if kind == "lod":
            return self._evaluate_lod(expression, rows, row, all_rows, group_by)
        if kind == "window":
            return self._evaluate_window(expression, rows, row, all_rows, group_by)
        if kind == "lookup_map":
            source = self._field_value(
                expression.name, rows, row, all_rows=all_rows, group_by=group_by
            )
            mapping = expression.value
            assert isinstance(mapping, Mapping)
            return mapping.get(str(source), source)
        if kind == "set_membership":
            members = self.parameters.get(expression.name, ())
            source = self._field_value(
                expression.entity, rows, row, all_rows=all_rows, group_by=group_by
            )
            return True if source in members else None
        if kind == "modify":
            selected = list(rows)
            for condition in expression.children[1:]:
                selected = [r for r in selected if bool(self._evaluate(condition, [r], r))]
            first = selected[0] if selected else {}
            return self._evaluate(expression.children[0], selected, first)
        values = [
            self._evaluate(child, rows, row, all_rows=all_rows, group_by=group_by)
            for child in expression.children
        ]
        if kind == "unary":
            return self._unary(expression.op, values[0])
        if kind == "binary":
            return self._binary(expression.op, values[0], values[1])
        if kind == "func":
            return self._function(expression.name, values)
        raise UnknownFieldError(f"expresión no implementada: {kind!r}")

    def _field_value(
        self,
        name: str,
        rows: Sequence[Mapping[str, Any]],
        row: Mapping[str, Any],
        *,
        all_rows: Sequence[Mapping[str, Any]],
        group_by: Sequence[Expression],
    ) -> Any:
        calculated = self.calculated_fields.get(name)
        if calculated is None:
            return row.get(name)
        return self._evaluate_reference("field", name, calculated, rows, row,
                                        all_rows=all_rows, group_by=group_by)

    def _evaluate_reference(
        self, kind: str, name: str, expression: Expression,
        rows: Sequence[Mapping[str, Any]], row: Mapping[str, Any], *,
        all_rows: Sequence[Mapping[str, Any]], group_by: Sequence[Expression],
    ) -> Any:
        key = (kind, name)
        if key in self._active_references:
            raise UnknownFieldError(f"Cyclic expression reference: {kind} {name!r}.")
        self._active_references.add(key)
        try:
            return self._evaluate(expression, rows, row, all_rows=all_rows, group_by=group_by)
        finally:
            self._active_references.remove(key)

    def _aggregate_expression(
        self, expression: Expression, rows: Sequence[Mapping[str, Any]],
        all_rows: Sequence[Mapping[str, Any]], group_by: Sequence[Expression],
    ) -> Any:
        selected = rows
        if len(expression.children) == 2:
            selected = [
                row for row in rows if bool(self._evaluate(expression.children[1], [row], row))
            ]
        operand = expression.children[0]
        if operand.kind == "lod" and operand.name == "include":
            values = self._include_values(operand, selected, all_rows, group_by)
        else:
            values = [self._evaluate(operand, [row], row) for row in selected]
        values = [value for value in values if value is not None]
        name = expression.name
        if name == "count":
            return len(values)
        if name == "count_distinct":
            return len(set(values))
        if not values:
            return None
        if name == "sum":
            return _sum_values(values)
        if name == "avg":
            return _sum_values(values) / len(values)
        if name == "min":
            return min(values)
        if name == "max":
            return max(values)
        if name == "median":
            return median(values)
        raise UnknownFieldError(f"agregación no implementada: {name!r}")

    def _lod_dimension_key(self, expression: Expression) -> tuple[str, ...] | None:
        if expression.kind == "field_ref":
            calculated = self.calculated_fields.get(expression.name)
            if calculated is not None and calculated.kind == "set_membership":
                return ("set_membership", calculated.name, calculated.entity)
            return ("field_ref", expression.name)
        if expression.kind == "set_membership":
            return ("set_membership", expression.name, expression.entity)
        return None

    def _lod_dimension_value(
        self,
        expression: Expression,
        candidate: Mapping[str, Any],
        all_rows: Sequence[Mapping[str, Any]],
    ) -> Any:
        return self._evaluate(
            expression,
            [candidate],
            candidate,
            all_rows=all_rows,
            group_by=(),
        )

    def _lod_partition_index(
        self,
        expression: Expression,
        retained: Sequence[Expression],
        all_rows: Sequence[Mapping[str, Any]],
    ) -> dict[tuple[Any, ...], list[Mapping[str, Any]]] | None:
        cache = self._lod_partitions
        if cache is None or len(all_rows) < 2:
            return None
        cache_key = (
            id(expression),
            id(all_rows),
            tuple(self._lod_dimension_key(item) for item in retained),
        )
        cached = cache.get(cache_key)
        if cached is not None and cached[0] is expression and cached[1] is all_rows:
            return cached[2]
        index: dict[tuple[Any, ...], list[Mapping[str, Any]]] = {}
        for candidate in all_rows:
            partition = tuple(
                self._lod_dimension_value(item, candidate, all_rows) for item in retained
            )
            try:
                bucket = index.setdefault(partition, [])
            except TypeError:
                return None
            bucket.append(candidate)
        cache[cache_key] = (expression, all_rows, index)
        return index

    def _include_values(
        self, expression: Expression, rows: Sequence[Mapping[str, Any]],
        all_rows: Sequence[Mapping[str, Any]], group_by: Sequence[Expression],
    ) -> list[Any]:
        retained = self._lod_retained(expression, group_by)
        keys = dict.fromkeys(
            tuple(self._lod_dimension_value(item, candidate, all_rows) for item in retained)
            for candidate in rows
        )
        return [self._lod_partition_value(expression, retained, key, all_rows) for key in keys]

    def _lod_retained(
        self, expression: Expression, group_by: Sequence[Expression],
    ) -> list[Expression]:
        dimensions = list(expression.children[1:])
        dimension_keys = [self._lod_dimension_key(item) for item in dimensions]
        if any(key is None for key in dimension_keys):
            raise UnknownFieldError("LOD dimension kind is not supported by the neutral runtime")
        if expression.name == "fixed":
            return dimensions
        group_dimensions = [item for item in group_by if self._lod_dimension_key(item) is not None]
        if expression.name == "exclude":
            return [
                item for item in group_dimensions if self._lod_dimension_key(item) not in dimension_keys
            ]
        known = {self._lod_dimension_key(item) for item in group_dimensions}
        return [
            *group_dimensions,
            *(item for item, key in zip(dimensions, dimension_keys, strict=True) if key not in known),
        ]

    def _evaluate_lod(
        self,
        expression: Expression,
        rows: Sequence[Mapping[str, Any]],
        row: Mapping[str, Any],
        all_rows: Sequence[Mapping[str, Any]],
        group_by: Sequence[Expression],
    ) -> Any:
        if expression.name == "include":
            values = self._include_values(expression, rows, all_rows, group_by)
            numeric = [value for value in values if value is not None]
            return _sum_values(numeric) if numeric else None
        retained = self._lod_retained(expression, group_by)
        current_key = tuple(
            self._lod_dimension_value(item, row, all_rows) for item in retained
        )
        return self._lod_partition_value(expression, retained, current_key, all_rows)

    def _lod_partition_value(
        self,
        expression: Expression,
        retained: Sequence[Expression],
        current_key: tuple[Any, ...],
        all_rows: Sequence[Mapping[str, Any]],
    ) -> Any:
        partitions = self._lod_partition_index(expression, retained, all_rows)
        bucket_results: dict[tuple[Any, ...], Any] | None = None
        if partitions is not None and self._lod_results is not None:
            result_key = (
                id(expression),
                id(all_rows),
                tuple(self._lod_dimension_key(item) for item in retained),
            )
            cached_results = self._lod_results.get(result_key)
            if (
                cached_results is not None
                and cached_results[0] is expression
                and cached_results[1] is all_rows
            ):
                bucket_results = cached_results[2]
            else:
                bucket_results = {}
                self._lod_results[result_key] = (expression, all_rows, bucket_results)
            try:
                if current_key in bucket_results:
                    return bucket_results[current_key]
            except TypeError:
                bucket_results = None
        if partitions is not None:
            try:
                selected = partitions.get(current_key, [])
            except TypeError:
                selected = [
                    candidate
                    for candidate in all_rows
                    if tuple(
                        self._lod_dimension_value(item, candidate, all_rows) for item in retained
                    )
                    == current_key
                ]
        else:
            selected = [
                candidate
                for candidate in all_rows
                if tuple(
                    self._lod_dimension_value(item, candidate, all_rows) for item in retained
                )
                == current_key
            ]
        body = expression.children[0]
        first = selected[0] if selected else {}
        value = self._evaluate(body, selected, first, all_rows=all_rows, group_by=retained)
        if bucket_results is not None:
            try:
                bucket_results[current_key] = value
            except TypeError:
                pass
        return value

    def _evaluate_window(
        self,
        expression: Expression,
        rows: Sequence[Mapping[str, Any]],
        row: Mapping[str, Any],
        all_rows: Sequence[Mapping[str, Any]],
        group_by: Sequence[Expression],
    ) -> Any:
        if expression.name == "size":
            if not group_by:
                return len(rows)
            return len(
                {
                    tuple(self._evaluate(item, [candidate], candidate) for item in group_by)
                    for candidate in all_rows
                }
            )
        if expression.name == "lookup":
            lookup_expression = next(iter(expression.children), None)
            if lookup_expression is None:
                raise UnknownFieldError("lookup requiere una expresión")
            offset = (
                self._evaluate(expression.children[1], rows, row)
                if len(expression.children) > 1
                else 0
            )
            if offset != 0:
                raise UnknownFieldError("lookup sólo admite offset cero en el runtime actual")
            return self._evaluate(
                lookup_expression, rows, row, all_rows=all_rows, group_by=group_by
            )
        window_expression = next(iter(expression.children), None)
        if window_expression is None:
            raise UnknownFieldError("window requiere una expresión")
        if group_by:
            buckets: dict[tuple[Any, ...], list[Mapping[str, Any]]] = defaultdict(list)
            for candidate in all_rows:
                key = tuple(self._evaluate(item, [candidate], candidate) for item in group_by)
                buckets[key].append(candidate)
            values = [
                self._evaluate(window_expression, bucket, bucket[0], all_rows=all_rows)
                for bucket in buckets.values()
            ]
        else:
            first = all_rows[0] if all_rows else {}
            values = [self._evaluate(window_expression, all_rows, first, all_rows=all_rows)]
        values = [value for value in values if value is not None]
        if not values:
            return None
        return {"min": min, "max": max, "sum": _sum_values}[expression.name](values)

    @staticmethod
    def _unary(op: str, value: Any) -> Any:
        if op == "not":
            return not bool(value)
        if op == "neg":
            return None if value is None else -value
        raise UnknownFieldError(f"operador unario no implementado: {op!r}")

    @staticmethod
    def _binary(op: str, left: Any, right: Any) -> Any:
        if op == "and":
            return bool(left) and bool(right)
        if op == "or":
            return bool(left) or bool(right)
        if op == "coalesce":
            return left if left is not None else right
        if op in {"eq", "ne"}:
            return left == right if op == "eq" else left != right
        if left is None or right is None:
            return None
        operations = {
            "add": lambda: left + right,
            "sub": lambda: left - right,
            "mul": lambda: left * right,
            "div": lambda: None if right == 0 else left / right,
            "mod": lambda: None if right == 0 else left % right,
            "gt": lambda: left > right,
            "ge": lambda: left >= right,
            "lt": lambda: left < right,
            "le": lambda: left <= right,
            "concat": lambda: f"{left}{right}",
        }
        try:
            return operations[op]()
        except (KeyError, TypeError, ValueError):
            if op not in operations:
                raise UnknownFieldError(f"operador binario no implementado: {op!r}") from None
            return None

    @staticmethod
    def _function(name: str, values: list[Any]) -> Any:
        value = values[0] if values else None
        if name == "to_integer":
            if isinstance(value, str):
                text = value.strip()
                if not text.isascii() or "_" in text:
                    return None
                try:
                    number = float(text)
                except ValueError:
                    return None
                if not math.isfinite(number):
                    return None
                value = round(number)
            if not isinstance(value, (int, float, Decimal)) or not -(2**63) <= value < 2**63:
                return None
            return int(value)
        if name == "date_diff" and len(values) == 2 and all(isinstance(v, str) for v in values):
            try:
                return (datetime.fromisoformat(values[1]) - datetime.fromisoformat(values[0])).days
            except (TypeError, ValueError) as exc:
                raise UnknownFieldError("date_diff requires compatible ISO dates.") from exc
        funcs = {
            "abs": lambda: None if value is None else abs(value),
            "round": lambda: (
                None if value is None else round(value, int(values[1]) if len(values) > 1 else 0)
            ),
            "floor": lambda: None if value is None else math.floor(value),
            "ceil": lambda: None if value is None else math.ceil(value),
            "coalesce": lambda: next((item for item in values if item is not None), None),
            "is_blank": lambda: value is None or value == "",
            "lower": lambda: None if value is None else str(value).lower(),
            "upper": lambda: None if value is None else str(value).upper(),
            "substring": lambda: (
                None
                if value is None
                else str(value)[int(values[1]) : int(values[1]) + int(values[2])]
            ),
            "length": lambda: None if value is None else len(value),
            "trim": lambda: None if value is None else str(value).strip(),
            "year": lambda: None if value is None else value.year,
            "month": lambda: None if value is None else value.month,
            "day": lambda: None if value is None else value.day,
            "quarter": lambda: None if value is None else (value.month - 1) // 3 + 1,
            "today": date.today,
            "now": datetime.now,
            "date_add": lambda: (
                None if value is None else value + timedelta(**{str(values[1]): int(values[2])})
            ),
            "date_diff": lambda: (
                None if value is None or values[1] is None else (values[1] - value).days
            ),
            "cast": lambda: value,
            "contains": lambda: False if value is None else str(values[1]) in str(value),
            "regexp_extract": lambda: (
                None
                if value is None
                else (
                    match.group(int(values[2]))
                    if (match := re.search(str(values[1]), str(value)))
                    else None
                )
            ),
            "regexp_replace": lambda: (
                None if value is None else re.sub(str(values[1]), str(values[2]), str(value))
            ),
            "split": lambda: (
                None
                if value is None
                else (
                    parts[int(values[2]) - 1]
                    if 0 < int(values[2]) <= len(parts := str(value).split(str(values[1])))
                    else None
                )
            ),
            "to_string": lambda: None if value is None else str(value),
        }
        try:
            return funcs[name]()
        except KeyError:
            raise UnknownFieldError(f"función no implementada: {name!r}") from None

    def _contains_aggregate(self, expression: Expression) -> bool:
        return any(
            node.kind == "agg"
            or (node.kind == "measure_ref" and self._metric_contains_aggregate(node.name, set()))
            for node in walk_expression(expression)
        )

    def _contains_row_reference(self, expression: Expression) -> bool:
        return any(
            node.kind in {"field_ref", "lookup_map"} for node in self._walk_resolved(expression)
        )

    def _metric_contains_aggregate(self, name: str, seen: set[str]) -> bool:
        if name in seen or name not in self.metrics:
            return False
        seen.add(name)
        expression = self.metrics[name].expression
        return any(
            node.kind == "agg"
            or (node.kind == "measure_ref" and self._metric_contains_aggregate(node.name, seen))
            for node in walk_expression(expression)
        )

    @staticmethod
    def _expression_name(expression: Expression) -> str:
        return expression.name if expression.kind in {"field_ref", "measure_ref"} else ""

    def _output_name(self, item: SelectItem) -> str:
        name = item.alias or self._expression_name(item.expression)
        if not name:
            raise UnknownFieldError("cada proyección calculada requiere alias")
        return name

    def _output_names(self, select: Sequence[SelectItem]) -> tuple[str, ...]:
        counts: dict[str, int] = {}
        output: list[str] = []
        for item in select:
            base = self._output_name(item)
            index = counts.get(base, 0)
            output.append(base if index == 0 else f"{base}_{index}")
            counts[base] = index + 1
        return tuple(output)
