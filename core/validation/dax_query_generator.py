from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.query_ast import Predicate
from core.contracts.semantic_ir import Expression, SemanticModel
from core.validation.rust_dax_query_generator import (
    dispatch_generate_dax_queries,
    dispatch_generate_dax_queries_from_objects,
)


@dataclass(frozen=True)
class VisualDaxQuery:
    visual_id: str
    measure: str
    dax: str


_BINARY_DAX: dict[str, str] = {
    "add": "+",
    "sub": "-",
    "mul": "*",
    "div": "/",
    "concat": "&",
    "eq": "=",
    "ne": "<>",
    "lt": "<",
    "le": "<=",
    "gt": ">",
    "ge": ">=",
    "and": "&&",
    "or": "||",
}

_PREDICATE_SYMBOLS: dict[str, str] = {
    "eq": "=",
    "ne": "<>",
    "gt": ">",
    "gte": ">=",
    "lt": "<",
    "lte": "<=",
}

_AGG_DAX: dict[str, str] = {
    "sum": "SUM",
    "avg": "AVERAGE",
    "count": "COUNT",
    "count_distinct": "DISTINCTCOUNT",
    "min": "MIN",
    "max": "MAX",
    "median": "MEDIAN",
}

_FUNC_DAX: dict[str, str] = {
    "abs": "ABS",
    "round": "ROUND",
    "floor": "FLOOR",
    "ceil": "CEILING",
    "coalesce": "COALESCE",
    "is_blank": "ISBLANK",
    "lower": "LOWER",
    "upper": "UPPER",
    "substring": "MID",
    "length": "LEN",
    "trim": "TRIM",
    "year": "YEAR",
    "month": "MONTH",
    "day": "DAY",
    "quarter": "QUARTER",
    "date_add": "DATEADD",
    "date_diff": "DATEDIFF",
    "today": "TODAY",
    "now": "NOW",
    "contains": "CONTAINSSTRING",
    "to_string": "FORMAT",
}


def _quote(text: str) -> str:
    return "'" + text.replace("'", "''") + "'"


def _quote_string(text: str) -> str:
    return '"' + text.replace('"', '""') + '"'


def _literal(value: object) -> str:
    if value is None:
        return "BLANK()"
    if isinstance(value, bool):
        return "TRUE()" if value else "FALSE()"
    if isinstance(value, (int, float)):
        return repr(value)
    return _quote_string(str(value))


def _field_ref(expr: Expression) -> str:
    table = _quote(expr.entity) if expr.entity else ""
    return f"{table}[{expr.name}]"


def _expression(expr: Expression) -> str:
    kind = expr.kind
    if kind == "literal":
        return _literal(expr.value)
    if kind == "field_ref":
        return _field_ref(expr)
    if kind in {"parameter_ref", "measure_ref"}:
        return f"[{expr.name}]"
    if kind == "unary":
        operand = _expression(expr.children[0])
        return f"-{operand}" if expr.op == "neg" else f"NOT {operand}"
    if kind == "binary":
        left, right = (_expression(c) for c in expr.children)
        return f"({left} {_BINARY_DAX[expr.op]} {right})"
    if kind == "func":
        try:
            name = _FUNC_DAX[expr.name]
        except KeyError as exc:
            raise ValueError(f"funciÃƒÂ³n escalar sin equivalente DAX: {expr.name!r}") from exc
        args = ", ".join(_expression(c) for c in expr.children)
        return f"{name}({args})"
    if kind == "agg":
        agg = f"{_AGG_DAX[expr.name]}({_expression(expr.children[0])})"
        if len(expr.children) == 2:
            return f"CALCULATE({agg}, {_expression(expr.children[1])})"
        return agg
    if kind == "modify":
        body = _expression(expr.children[0])
        filters = ", ".join(_expression(f) for f in expr.children[1:])
        return f"CALCULATE({body}, {filters})" if filters else body
    if kind == "conditional":
        cond, true_expr, false_expr = (_expression(c) for c in expr.children)
        return f"IF({cond}, {true_expr}, {false_expr})"
    raise ValueError(f"expresiÃƒÂ³n no representable en DAX: kind={kind!r}")


def _predicate(pred: Predicate, default_entity: str = "") -> str:
    expr = pred.expression
    if expr.kind == "field_ref" and not expr.entity and default_entity:
        column = f"{_quote(default_entity)}[{expr.name}]"
    else:
        column = _expression(expr)
    op = pred.op
    if op in {"in", "not_in"}:
        values = ", ".join(_literal(v) for v in pred.values)
        condition = f"{column} IN {{{values}}}"
        return condition if op == "in" else f"NOT {condition}"
    if op == "between":
        low, high = (_literal(v) for v in pred.values)
        return f"{column} >= {low} && {column} <= {high}"
    if op in {"is_null", "is_not_null"}:
        condition = f"ISBLANK({column})"
        return condition if op == "is_null" else f"NOT {condition}"
    if op in {"contains", "not_contains", "starts_with", "ends_with"}:
        needle = _literal(pred.values[0])
        if op in {"starts_with", "ends_with"}:
            side = "LEFT" if op == "starts_with" else "RIGHT"
            condition = f"{side}({column}, LEN({needle})) = {needle}"
        else:
            condition = f"CONTAINSSTRING({column}, {needle})"
            if op == "not_contains":
                condition = f"NOT {condition}"
        return condition
    return f"{column} {_PREDICATE_SYMBOLS[op]} {_literal(pred.values[0])}"


def _grouping_columns(
    visual: VisualSpec,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> list[str]:
    columns: list[str] = []
    case_surrogates = case_surrogates or {}
    if visual.query is not None:
        for expr in visual.query.group_by:
            if expr.kind == "field_ref":
                entity = expr.entity or visual.query.from_datasource
                field_name = case_surrogates.get((entity, expr.name), expr.name)
                if entity:
                    reference = f"{_quote(entity)}[{field_name}]"
                else:
                    reference = f"[{field_name}]"
                columns.append(reference)
    for role, ref in visual.data_roles.items():
        if role == "value" or not ref.startswith("entity:"):
            continue
        qualified = ref.split(":", 1)[1]
        table, _, field = qualified.rpartition(".")
        if table and field:
            field = case_surrogates.get((table, field), field)
            columns.append(f"{_quote(table)}[{field}]")
    return list(dict.fromkeys(columns))


def _forecast_period_dax(column: str, period: str) -> tuple[str, str]:
    if period == "day":
        return column, f"({column} + 1)"
    if period == "week":
        start = f"({column} - WEEKDAY({column}, 2) + 1)"
        return start, "(__g0_start + 7)"
    if period == "month":
        return f"DATE(YEAR({column}), MONTH({column}), 1)", "EDATE(__g0_start, 1)"
    if period == "quarter":
        start = f"DATE(YEAR({column}), 1 + 3 * INT((MONTH({column}) - 1) / 3), 1)"
        return start, "EDATE(__g0_start, 3)"
    if period == "year":
        return f"DATE(YEAR({column}), 1, 1)", "DATE(YEAR(__g0_start) + 1, 1, 1)"
    raise ValueError(f"forecast period without DAX grouping support: {period!r}")


def _forecast_visual_dax(visual: VisualSpec, measure: str, filters: list[str]) -> str | None:
    forecast = visual.forecast
    query = visual.query
    if forecast is None or query is None:
        return None
    time_expr = next(
        (
            expr
            for expr in query.group_by
            if expr.kind == "field_ref" and expr.name == forecast.time_field
        ),
        None,
    )
    if time_expr is None or len(query.group_by) != 1:
        return None
    if not time_expr.entity and query.from_datasource:
        time_expr = Expression(kind="field_ref", entity=query.from_datasource, name=time_expr.name)
    column = _field_ref(time_expr)
    period_start, period_end = _forecast_period_dax(column, forecast.period)
    base_table = _quote(time_expr.entity or query.from_datasource)
    periods = f'DISTINCT(SELECTCOLUMNS({base_table}, "__g0_period", {period_start}))'
    if filters:
        periods = f"CALCULATETABLE({periods}, {', '.join(filters)})"
    period_vars = "VAR __g0_periods = " + periods
    if forecast.ignore_last:
        period_vars = (
            "VAR __g0_all_periods = "
            + periods
            + f" VAR __g0_periods = TOPN(MAX(0, COUNTROWS(__g0_all_periods) - {forecast.ignore_last}), "
            + "__g0_all_periods, [__g0_period], ASC)"
        )
    value_filters = [
        *filters,
        f"FILTER(ALL({column}), {column} >= __g0_start && {column} < {period_end})",
    ]
    value_expression = f"CALCULATE([{measure}], {', '.join(value_filters)})"
    return (
        "EVALUATE "
        + period_vars
        + " RETURN SELECTCOLUMNS("
        + 'ADDCOLUMNS(__g0_periods, "__g0_value", VAR __g0_start = [__g0_period] RETURN '
        + value_expression
        + f'), "{forecast.time_field}", [__g0_period], "value", [__g0_value])'
    )


def _visual_dax(
    visual: VisualSpec,
    measure: str,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> str:
    filters = (
        [_predicate(p, visual.query.from_datasource) for p in visual.query.filters]
        if visual.query is not None
        else []
    )
    forecast_dax = _forecast_visual_dax(visual, measure, filters)
    if forecast_dax is not None:
        return forecast_dax
    value_expression = f"[{measure}]"
    if filters:
        value_expression = f"CALCULATE({value_expression}, {', '.join(filters)})"
    columns = _grouping_columns(visual, case_surrogates)
    if columns:
        base_table = columns[0].split("[", 1)[0]
        grouping_table = (
            f"CALCULATETABLE({base_table}, {', '.join(filters)})" if filters else base_table
        )
        column_list = ", ".join(columns)
        table_expression = (
            f'SUMMARIZE({grouping_table}, {column_list}, "value", {value_expression})'
        )
        return f"EVALUATE {table_expression}"
    return f'EVALUATE ROW("value", {value_expression})'


def _resolve_visual_measure(visual: VisualSpec, known_measures: set[str]) -> str | None:
    reference = visual.data_roles.get("value", "")
    if reference.startswith("measure:"):
        measure = reference.split(":", 1)[1]
        if measure in known_measures:
            return measure
    if visual.query is not None:
        for item in visual.query.select:
            expression = getattr(item, "expression", None)
            if (
                expression is not None
                and expression.kind == "measure_ref"
                and expression.name in known_measures
            ):
                return expression.name
    return None


def _generate_dax_queries_from_objects_python(
    plan: RenderPlan,
    model: SemanticModel,
    *,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> list[VisualDaxQuery]:
    known_measures = {metric.name for metric in model.metrics}
    queries: list[VisualDaxQuery] = []
    for visual in plan.visuals:
        measure = _resolve_visual_measure(visual, known_measures)
        if measure is None:
            continue
        try:
            dax = _visual_dax(visual, measure, case_surrogates)
        except (ValueError, KeyError):
            continue
        queries.append(
            VisualDaxQuery(
                visual_id=visual.name,
                measure=measure,
                dax=dax,
            )
        )
    return queries


def _generate_dax_queries_python(
    render_plan_path: Path,
    semantic_ir_path: Path,
) -> list[VisualDaxQuery]:
    plan = RenderPlan.from_json(render_plan_path.read_text(encoding="utf-8"))
    model = SemanticModel.from_json(semantic_ir_path.read_text(encoding="utf-8"))
    return _generate_dax_queries_from_objects_python(plan, model)


def generate_dax_queries_from_objects(
    plan: RenderPlan,
    model: SemanticModel,
    *,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> list[VisualDaxQuery]:
    return dispatch_generate_dax_queries_from_objects(
        plan,
        model,
        _generate_dax_queries_from_objects_python,
        case_surrogates=case_surrogates,
    )


def generate_dax_queries(render_plan_path: Path, semantic_ir_path: Path) -> list[VisualDaxQuery]:
    return dispatch_generate_dax_queries(
        render_plan_path,
        semantic_ir_path,
        _generate_dax_queries_python,
    )


__all__ = ["VisualDaxQuery", "generate_dax_queries", "generate_dax_queries_from_objects"]
