
from __future__ import annotations

import math
import re
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from datetime import date, timedelta
from fractions import Fraction
from graphlib import CycleError, TopologicalSorter
from typing import Any, Literal

from core.compilers.base import SCHEMA_VERSION as PLAN_SCHEMA_VERSION
from core.compilers.base import DestinationPlan
from core.compilers.render_plan import (
    _COUNT_AGGREGATIONS,
    _FORMAT_PRESERVING_AGGREGATIONS,
    _SCALAR_FORMAT_KINDS,
    _SHARED_FORMAT_KINDS,
    ForecastSpec,
    InteractionSpec,
    RenderPlan,
    VisualSpec,
    binding_expression,
)
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_SCHEMA_VERSION
from core.compilers.tableau_formula import filter_dependencies, parse_tableau_formula
from core.contracts.interaction_ir import (
    SCHEMA_VERSION as INTERACTION_SCHEMA_VERSION,
)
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
from core.contracts.presentation_ir import (
    SCHEMA_VERSION as PRESENTATION_SCHEMA_VERSION,
)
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
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Capability,
    DataType,
    Entity,
    Expression,
    Field,
    Filter,
    Metric,
    Parameter,
    SemanticIR,
    SemanticModel,
    Support,
    walk_expression,
)
from core.contracts.semantic_ir import (
    SCHEMA_VERSION as SEMANTIC_SCHEMA_VERSION,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode, walk_source_node

_MARK_TO_VISUAL_KIND: dict[str, str] = {
    "bar": "bar",
    "column": "column",
    "line": "line",
    "area": "area",
    "pie": "pie",
    "donut": "donut",
    "scatter": "scatter",
    "heatmap": "heatmap",
    "map": "map",
    "multipolygon": "map",
    "textbox": "text_box",
    "text": "text_box",
}

_BINDING_SOURCES: tuple[tuple[str, str], ...] = (
    ("columns", "x_axis"),
    ("rows", "y_axis"),
    ("measures", "value"),
    ("measure_columns", "series"),
    ("measure_rows", "value"),
)

_ENCODING_ROLES: dict[str, str] = {
    "color": "color",
    "detail": "detail",
    "geometry": "shape",
    "label": "label",
    "lod": "detail",
    "path": "series",
    "size": "size",
    "text": "label",
}

_KIND_TO_INTENT: dict[str, str] = {
    "bar": "bar",
    "column": "column",
    "line": "line",
    "area": "area",
    "pie": "pie",
    "donut": "donut",
    "scatter": "scatter",
    "heatmap": "heatmap",
    "treemap": "treemap",
    "map": "map",
    "kpi": "kpi_card",
    "table": "table",
    "matrix": "pivot_matrix",
    "text_box": "text_box",
    "slicer": "slicer_filter",
    "card": "kpi_card",
}

_ROLE_TO_FIELD_ROLE: dict[str, str] = {
    "x_axis": "x_axis",
    "y_axis": "y_axis",
    "value": "value",
    "series": "series",
    "color": "color",
    "size": "size",
    "label": "label",
    "filter_target": "filter_target",
    "tooltip": "tooltip",
    "row": "row",
    "column": "column",
}


@dataclass(frozen=True)
class SourceASTCompilation:

    semantic_model: SemanticModel
    capability_report: SemanticIR
    presentation_ir: PresentationIR
    interaction_ir: InteractionIR
    render_plan: DestinationPlan


def _as_list(value: object) -> list[str]:
    if not isinstance(value, (list, tuple)):
        return []
    return [str(item) for item in value if str(item).strip()]


def _add_role(roles: dict[str, str], role: str, value: str) -> None:
    if not value:
        return
    if any(
        existing == value and (key == role or key.startswith(f"{role}_"))
        for key, existing in roles.items()
    ):
        return
    key = role
    index = 1
    while key in roles:
        index += 1
        key = f"{role}_{index}"
    roles[key] = value


def _classify_formula(formula: str) -> tuple[Support, str]:
    if not formula:
        return Support.UNSUPPORTED, "Empty Tableau calculation cannot be executed"
    try:
        parse_tableau_formula(formula)
    except Exception:
        return Support.UNSUPPORTED, "Formula is outside the executable neutral grammar"
    return Support.SUPPORTED, ""


def _classify_filter(
    raw_type: str, attributes: Mapping[str, Any] | None = None
) -> tuple[Support, str]:

    filter_attributes = attributes or {}
    filter_kind = str(filter_attributes.get("filter_kind") or "")
    if filter_kind == "relative_date" and _relative_date_bounds(filter_attributes) is not None:
        return Support.SUPPORTED, ""
    if filter_kind == "top_n" and _top_n_clause(filter_attributes) is not None:
        return Support.SUPPORTED, ""
    manual_reason = str(filter_attributes.get("manual_reason") or "").strip()
    if manual_reason:
        return Support.UNSUPPORTED, manual_reason
    if not raw_type:
        return Support.SUPPORTED, ""
    if "ACTION" in raw_type.upper():
        return (
            Support.UNSUPPORTED,
            "Action filter has no direct Power BI equivalent",
        )
    return Support.SUPPORTED, ""


def _resolve_measure_name(
    clean: str,
    measures: set[str],
    datasource: str | None = None,
) -> str | None:
    if datasource:
        qualified = f"{datasource}.{clean}"
        if qualified in measures:
            return qualified
    if clean in measures:
        return clean
    return None


def _worksheet_datasource(
    attrs: Mapping[str, Any],
    default_datasource: str | None,
) -> str | None:
    datasources = [
        str(value)
        for value in _as_list(attrs.get("datasources"))
        if value and str(value) != "Parameters"
    ]
    return datasources[0] if len(datasources) == 1 else default_datasource


def _neutral_ref(
    clean: str,
    measures: set[str],
    calculated_fields: set[str],
    parameters: set[str],
    datasource: str | None = None,
) -> str:
    resolved_measure = _resolve_measure_name(clean, measures, datasource)
    if resolved_measure is not None:
        return f"measure:{resolved_measure}"
    if clean in parameters:
        return f"parameter:{clean}"
    if clean in calculated_fields:
        return f"field:{clean}"
    return f"field:{clean}"

_TABLEAU_VIRTUAL_FIELDS = {
    "Forecast Indicator",
    "Geometry (generated)",
    "Latitude (generated)",
    "Longitude (generated)",
    "Measure Names",
    "Measure Values",
    "Multiple Values",
}


def _logical_field_name(name: str) -> str:
    raw = name.strip()
    clean = raw.rsplit("].[", 1)[-1].strip("[]").lstrip(":")
    parts = clean.split(":")
    for index in range(len(parts) - 1, 0, -1):
        if parts[index].lower() in {"nk", "ok", "qk", "uk"}:
            return parts[index - 1]
    return clean


def _measure_names_filter_refs(
    filter_node: SourceNode,
    supported_measures: set[str],
    datasource: str | None = None,
) -> tuple[str, ...]:
    if _logical_field_name(filter_node.name) != "Measure Names":
        return ()
    if str(filter_node.attributes.get("operator") or "") not in {"eq", "in"}:
        return ()
    values = filter_node.attributes.get("values")
    if not isinstance(values, list) or not values:
        return ()
    resolved = tuple(
        _resolve_measure_name(_logical_field_name(str(value)), supported_measures, datasource)
        for value in values
    )
    if any(name is None for name in resolved):
        return ()
    return tuple(f"measure:{name}" for name in dict.fromkeys(resolved) if name is not None)


def _has_virtual_encoding(attrs: Mapping[str, Any], virtual_field: str) -> bool:
    encodings = attrs.get("encodings")
    if not isinstance(encodings, Mapping):
        return False
    return any(
        _logical_field_name(str(field_name)) == virtual_field
        for fields in encodings.values()
        for field_name in _as_list(fields)
    )

_QUALIFIED_TITLE_EXPR = re.compile(r"\[([^\[\]]+)\]\.\[([^\[\]]+)\]")
_FIELD_TITLE_EXPR = re.compile(r"\[([^\[\]]+)\]")
_TECHNICAL_TITLE_ONLY = re.compile(
    r"^\s*<\s*\[[^\]]+\]\.\[[^\]]+\]\s*>\s*$", re.DOTALL
)
_BARE_TABLEAU_FIELD = re.compile(
    r"^(none|yr|mn|wk|dy|sum|avg|min|max|attr|cnt|count|cntd):(.+):(nk|ok|qk)$",
    re.IGNORECASE,
)
_BINDING_OPERATIONS = {
    "avg": "avg", "yr": "year", "cnt": "count", "count": "count", "cntd": "count_distinct",
}


def _last_meaningful_segment(value: str) -> str:
    parts = [part.strip() for part in value.split("::") if part.strip()]
    return next((part for part in reversed(parts) if not part.isdigit()), value)


def _tableau_field_title(segments: str) -> str:
    parts = [part.strip() for part in segments.split(":") if part.strip()]
    if len(parts) >= 3:
        return ":".join(parts[1:-1])
    if len(parts) == 2:
        return parts[1]
    return parts[0] if parts else ""


def _display_title(
    raw: object,
    fallback_name: str = "",
    parameter_display_values: Mapping[str, str] | None = None,
) -> str:
    raw_text = str(raw or "").strip()
    parameter_values = parameter_display_values or {}
    parameter_placeholder = any(
        match.group(1).strip().casefold() == "parameters"
        and _tableau_field_title(match.group(2)) in parameter_values
        for match in _QUALIFIED_TITLE_EXPR.finditer(raw_text)
    )
    source = (
        fallback_name
        if fallback_name and _TECHNICAL_TITLE_ONLY.fullmatch(raw_text) and not parameter_placeholder
        else raw_text or fallback_name
    )
    base = _last_meaningful_segment(source)
    if not base:
        return ""
    unwrapped = base[1:-1].strip() if base.startswith("<") and base.endswith(">") else base
    bare = _BARE_TABLEAU_FIELD.fullmatch(unwrapped)
    if bare:
        return bare.group(2).strip()
    def qualified_title(match: re.Match[str]) -> str:
        field = _tableau_field_title(match.group(2))
        if match.group(1).strip().casefold() == "parameters":
            return parameter_values.get(field, field)
        return field

    resolved = _QUALIFIED_TITLE_EXPR.sub(qualified_title, unwrapped)
    resolved = _FIELD_TITLE_EXPR.sub(
        lambda match: parameter_values.get(
            _tableau_field_title(match.group(1)),
            _tableau_field_title(match.group(1)),
        ),
        resolved,
    )
    cleaned = re.sub(r"\s+", " ", re.sub(r"[<>]", " ", resolved)).strip(" >+,;/|-<")
    return cleaned or base


def _field_metadata_by_datasource(
    view: _ASTView,
) -> tuple[dict[str, dict[str, str]], dict[str, dict[str, str]]]:
    lookups: dict[str, dict[str, str]] = {}
    display_names: dict[str, dict[str, str]] = {}
    for datasource in view.datasources:
        internal_names: set[str] = set()
        caption_candidates: dict[str, set[str]] = {}
        captions_by_name: dict[str, set[str]] = {}
        for node in datasource.children:
            if node.kind not in {NodeKind.FIELD, NodeKind.CALCULATION}:
                continue
            internal = _logical_field_name(node.name)
            internal_names.add(internal)
            attrs = node.attributes
            unnamed = next(
                (str(value).strip() for key, value in attrs.items() if key.endswith("}unnamed")),
                "",
            )
            caption = str(attrs.get("caption") or "").strip()
            if unnamed and re.fullmatch(r"[A-Za-z]+\([^)]*\)", caption):
                caption = unnamed
            display_name = caption or unnamed
            if display_name:
                caption_candidates.setdefault(display_name, set()).add(internal)
                captions_by_name.setdefault(internal, set()).add(display_name)

        lookup = {name: name for name in internal_names}
        lookup.update(
            {
                caption: next(iter(candidates))
                for caption, candidates in caption_candidates.items()
                if caption not in internal_names and len(candidates) == 1
            }
        )
        lookups[datasource.name] = lookup
        display_names[datasource.name] = {
            name: next(iter(captions))
            for name, captions in captions_by_name.items()
            if len(captions) == 1
        }
    return lookups, display_names


def _unique_parameter_metadata(view: _ASTView) -> tuple[dict[str, str], dict[str, str]]:
    internal_names = {_logical_field_name(parameter.name) for parameter in view.parameters}
    aliases: dict[str, set[str]] = {}
    captions_by_name: dict[str, set[str]] = {}
    for parameter in view.parameters:
        internal = _logical_field_name(parameter.name)
        caption = str(parameter.attributes.get("caption") or "").strip()
        if caption:
            aliases.setdefault(caption, set()).add(internal)
            captions_by_name.setdefault(internal, set()).add(caption)
    lookup = {name: name for name in internal_names}
    lookup.update(
        {
            caption: next(iter(candidates))
            for caption, candidates in aliases.items()
            if caption not in internal_names and len(candidates) == 1
        }
    )
    display_names = {
        name: next(iter(captions))
        for name, captions in captions_by_name.items()
        if len(captions) == 1
    }
    return lookup, display_names


def _parameter_display_values(view: _ASTView) -> dict[str, str]:
    candidates: dict[str, set[str]] = {}
    for parameter in view.parameters:
        name = _logical_field_name(parameter.name)
        alias = str(parameter.attributes.get("alias") or "").strip()
        value = alias or str(parameter.attributes.get("value") or "").strip()
        if value:
            candidates.setdefault(name, set()).add(value)
    return {
        name: next(iter(values))
        for name, values in candidates.items()
        if len(values) == 1
    }


def _datasource_for_reference(view: _ASTView, value: object) -> str:
    raw = str(value or "").strip()
    if not raw:
        return ""
    exact = next((datasource.name for datasource in view.datasources if datasource.name == raw), "")
    if exact:
        return exact
    caption_matches = [
        datasource.name
        for datasource in view.datasources
        if str(datasource.attributes.get("caption") or "").strip() == raw
    ]
    if len(caption_matches) == 1:
        return caption_matches[0]
    worksheet = next((worksheet for worksheet in view.worksheets if worksheet.name == raw), None)
    if worksheet is not None:
        dependencies = _as_list(worksheet.attributes.get("datasources"))
        if len(dependencies) == 1:
            return dependencies[0]
    datasources = [datasource.name for datasource in view.datasources if datasource.name != "Parameters"]
    return datasources[0] if len(datasources) == 1 else ""


def _shift_month(value: date, months: int) -> date:
    month_index = value.year * 12 + value.month - 1 + months
    year, month_zero = divmod(month_index, 12)
    return date(year, month_zero + 1, 1)


def _period_start(reference: date, period: str) -> date | None:
    if period == "day":
        return reference
    if period == "week":
        return reference - timedelta(days=reference.weekday())
    if period == "month":
        return reference.replace(day=1)
    if period == "quarter":
        return date(reference.year, ((reference.month - 1) // 3) * 3 + 1, 1)
    if period == "year":
        return date(reference.year, 1, 1)
    return None


def _shift_period(value: date, period: str, count: int) -> date:
    if period == "day":
        return value + timedelta(days=count)
    if period == "week":
        return value + timedelta(weeks=count)
    if period == "month":
        return _shift_month(value, count)
    if period == "quarter":
        return _shift_month(value, count * 3)
    return date(value.year + count, 1, 1)


def _relative_date_bounds(
    attributes: Mapping[str, Any], reference: date | None = None
) -> tuple[str, str] | None:
    spec = attributes.get("relative_date")
    if not isinstance(spec, Mapping):
        return None
    period = str(spec.get("period") or "").lower()
    current_start = _period_start(reference or date.today(), period)
    if current_start is None:
        return None
    try:
        first = int(spec.get("first_period") or 0)
        last = int(spec.get("last_period") or 0)
    except (TypeError, ValueError):
        return None
    if first > last:
        first, last = last, first
    lower = _shift_period(current_start, period, first)
    upper = _shift_period(current_start, period, last + 1) - timedelta(days=1)
    return lower.isoformat(), upper.isoformat()


def _top_n_clause(attributes: Mapping[str, Any]) -> tuple[SortKey, int] | None:
    spec = attributes.get("top_n")
    if not isinstance(spec, Mapping):
        return None
    count = spec.get("count")
    if isinstance(count, bool) or not isinstance(count, (str, int, float)):
        return None
    try:
        limit = int(count)
    except (TypeError, ValueError):
        return None
    expression_text = str(spec.get("expression") or "").strip()
    if limit <= 0 or not expression_text:
        return None
    try:
        expression = parse_tableau_formula(expression_text)
    except Exception:
        return None
    raw_direction = str(spec.get("direction") or "").lower()
    direction: Literal["asc", "desc"]
    if raw_direction == "asc":
        direction = "asc"
    elif raw_direction == "desc":
        direction = "desc"
    else:
        direction = "asc" if str(spec.get("end") or "top").lower() == "bottom" else "desc"
    return SortKey(expression=expression, direction=direction), limit


def _visual_query(
    datasource: str | None,
    roles: Mapping[str, str],
    field_names: Mapping[str, str],
    metrics: Mapping[str, Metric],
    projections: Mapping[str, tuple[str, str | None]],
    filters: list[SourceNode] | None = None,
) -> QuerySpec | None:
    if not datasource or not roles:
        return None
    select: list[SelectItem] = []
    group_by: list[Expression] = []
    seen: set[str] = set()
    for reference in roles.values():
        if reference in seen or ":" not in reference:
            continue
        seen.add(reference)
        kind, name = reference.split(":", 1)
        if not name or kind not in {"field", "measure", "parameter"}:
            continue
        source, aggregation = projections.get(reference, (name, None))
        if kind == "measure" and source not in metrics:
            return None
        expression_kind = {
            "field": "field_ref",
            "measure": "measure_ref",
            "parameter": "parameter_ref",
        }[kind]
        expression = binding_expression(
            Expression(kind=expression_kind, name=source), aggregation, metrics
        )
        select.append(SelectItem(expression=expression, alias=name))
        if kind == "field" and expression.kind != "agg":
            group_by.append(expression)
    predicates: list[Predicate] = []
    sort_by: list[SortKey] = []
    limit: int | None = None
    for filter_node in filters or []:
        logical_name = _logical_field_name(filter_node.name)
        field_name = field_names.get(logical_name, logical_name)
        relative_bounds = _relative_date_bounds(filter_node.attributes)
        if relative_bounds is not None:
            predicates.append(
                Predicate(
                    op="between",
                    expression=Expression(kind="field_ref", name=field_name),
                    values=list(relative_bounds),
                )
            )
            continue
        top_n = _top_n_clause(filter_node.attributes)
        if top_n is not None:
            sort_key, top_limit = top_n
            sort_expression = sort_key.expression
            if (
                sort_expression.kind == "agg"
                and len(sort_expression.children) == 1
                and sort_expression.children[0].kind == "field_ref"
            ):
                resolved_sort = _resolve_measure_name(
                    sort_expression.children[0].name, set(metrics), datasource
                )
                if resolved_sort is not None:
                    sort_key = replace(
                        sort_key,
                        expression=Expression(
                            kind="measure_ref", name=resolved_sort
                        ),
                    )
            sort_by.append(sort_key)
            limit = top_limit if limit is None else min(limit, top_limit)
            continue
        operator = str(filter_node.attributes.get("operator") or "")
        values = filter_node.attributes.get("values")
        if (
            operator
            not in {
                "eq",
                "ne",
                "gt",
                "gte",
                "lt",
                "lte",
                "in",
                "not_in",
                "between",
                "contains",
                "not_contains",
                "starts_with",
                "not_starts_with",
                "ends_with",
                "not_ends_with",
            }
            or not isinstance(values, list)
            or not values
        ):
            continue
        if logical_name in _TABLEAU_VIRTUAL_FIELDS:
            continue
        predicates.append(
            Predicate(
                op=operator,
                expression=Expression(kind="field_ref", name=field_name),
                values=values,
            )
        )
    return QuerySpec(
        from_datasource=datasource,
        select=select,
        filters=predicates,
        group_by=group_by,
        sort_by=sort_by,
        limit=limit,
    )


def _bindings(
    attrs: Mapping[str, Any],
    field_names: Mapping[str, str],
    measures: set[str],
    calculated_fields: set[str],
    parameters: set[str],
    filters: list[SourceNode] | None = None,
    datasource: str | None = None,
    projections: dict[str, tuple[str, str | None]] | None = None,
    forecast_enabled: bool = False,
) -> dict[str, str]:
    roles: dict[str, str] = {}

    def bind(role: str, field_name: str, logical_name: str) -> None:
        reference = _neutral_ref(
            field_names.get(logical_name, logical_name),
            measures,
            calculated_fields,
            parameters,
            datasource,
        )
        if projections is not None:
            match = _BARE_TABLEAU_FIELD.fullmatch(field_name.rsplit("].[", 1)[-1].strip("[]"))
            operation = _BINDING_OPERATIONS.get(match[1].lower()) if match else None
            if forecast_enabled and operation == "year" and not any(
                ref.startswith("field:") and ref != reference for ref in roles.values()
            ):
                operation = None
            source = reference.partition(":")[2]
            projection = (source, operation)
            if reference in projections and projections[reference] != projection:
                reference = f"{reference}__{operation or 'value'}"
                if reference in projections and projections[reference] != projection:
                    raise ValueError("binding aliases collide")
            projections[reference] = projection
        _add_role(roles, role, reference)

    for source_key, role in _BINDING_SOURCES:
        for field_name in _as_list(attrs.get(source_key)):
            logical_name = _logical_field_name(field_name)
            if logical_name not in _TABLEAU_VIRTUAL_FIELDS:
                bind(role, field_name, logical_name)
    encodings = attrs.get("encodings")
    if isinstance(encodings, Mapping):
        for encoding, fields in encodings.items():
            role = _ENCODING_ROLES.get(str(encoding).lower(), "detail")
            for field_name in _as_list(fields):
                logical_name = _logical_field_name(field_name)
                if logical_name not in _TABLEAU_VIRTUAL_FIELDS:
                    bind(role, field_name, logical_name)
                    continue
                if logical_name == "Measure Names":
                    for filter_node in filters or []:
                        for reference in _measure_names_filter_refs(
                            filter_node, measures, datasource
                        ):
                            _add_role(roles, role, reference)
    return roles


def _visual_kind(
    mark_type: str,
    attrs: Mapping[str, Any],
    roles: Mapping[str, str] | None = None,
) -> str:
    raw = str(mark_type or attrs.get("mark_type") or "").lower()
    if raw in {"text", "textbox"} and roles:
        references = {reference for reference in roles.values() if not reference.startswith("parameter:")}
        if references:
            return "kpi" if len(references) == 1 and next(iter(references)).startswith("measure:") else "table"
    mapped = _MARK_TO_VISUAL_KIND.get(raw) if raw != "automatic" else None
    if mapped:
        return mapped
    rows = _as_list(attrs.get("rows"))
    columns = _as_list(attrs.get("columns"))
    measures = _as_list(attrs.get("measures"))
    encodings = attrs.get("encodings")
    encoding_channels = (
        {str(channel).lower() for channel, values in encodings.items() if _as_list(values)}
        if isinstance(encodings, Mapping)
        else set()
    )
    encoding_values = (
        [value for values in encodings.values() for value in _as_list(values)]
        if isinstance(encodings, Mapping)
        else []
    )
    has_quantitative_encoding = any(
        any(marker in value.casefold() for marker in (":qk", "sum:", "avg:", "min:", "max:"))
        for value in encoding_values
    )
    row_text = " ".join(rows).casefold()
    column_text = " ".join(columns).casefold()
    if "latitude" in row_text and "longitude" in column_text:
        return "map"
    if "longitude" in row_text and "latitude" in column_text:
        return "map"
    if "geometry" in encoding_channels:
        return "map"
    scatter_mark = raw in {"circle", "shape"} or (
        raw == "automatic" and bool({"lod", "detail"} & encoding_channels)
    )
    if scatter_mark:
        row_is_quantitative = any(
            marker in row_text for marker in (":qk", "sum:", "avg:", "min:", "max:")
        )
        column_is_quantitative = any(
            marker in column_text for marker in (":qk", "sum:", "avg:", "min:", "max:")
        )
        if row_is_quantitative and column_is_quantitative:
            return "scatter"
    if "size" in encoding_channels:
        return "treemap"
    shelf_fields = [*rows, *columns]
    has_quantitative_shelf = any(
        any(marker in field.lower() for marker in (":qk", "sum:", "avg:", "min:", "max:"))
        for field in shelf_fields
    )
    if shelf_fields and has_quantitative_shelf:
        return "bar"
    has_measure_role = any(
        str(reference).startswith("measure:") for reference in (roles or {}).values()
    )
    if (
        not shelf_fields
        and (has_quantitative_encoding or has_measure_role)
        and encoding_channels <= {"text", "label", "lod", "color"}
    ):
        return "kpi"
    if not shelf_fields and encoding_channels <= {"text", "label"} and encoding_channels:
        return "text_box"
    if not shelf_fields and "label" in encoding_channels and "color" in encoding_channels:
        return "kpi"
    title = str(attrs.get("title") or "").strip()
    if title and not rows and not columns and not measures and not encoding_channels:
        return "text_box"
    if measures and not rows and not columns:
        return "kpi"
    return "table"


def _geometry(zone_attrs: Mapping[str, Any], *, normalized: bool = False) -> dict[str, Any]:
    x = float(zone_attrs.get("x", 0) or 0)
    y = float(zone_attrs.get("y", 0) or 0)
    width = float(zone_attrs.get("w", zone_attrs.get("width", 0)) or 0)
    height = float(zone_attrs.get("h", zone_attrs.get("height", 0)) or 0)
    if normalized:
        x, width = x * 1280.0 / 100000.0, width * 1280.0 / 100000.0
        y, height = y * 720.0 / 100000.0, height * 720.0 / 100000.0
    return {
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "z_index": int(zone_attrs.get("z_order", 0) or 0),
        "layout_mode": "floating" if zone_attrs.get("floating") else "tiled",
        **({"visibility": "hidden"} if str(zone_attrs.get("hidden-by-user")).lower() == "true" else {}),
    }


def _mark_type(worksheet: SourceNode) -> str:
    for child in worksheet.children:
        if child.kind is NodeKind.VISUAL:
            return child.name
    return ""


def _enabled_forecast(worksheet: SourceNode | None) -> SourceNode | None:
    if worksheet is None:
        return None
    return next((child for child in worksheet.children
                 if child.kind is NodeKind.FORECAST and child.attributes.get("enabled")), None)


def _forecast_spec(
    worksheet: SourceNode | None,
    roles: dict[str, str],
) -> ForecastSpec | None:
    node = _enabled_forecast(worksheet)
    if node is None:
        return None
    time_ref = next((ref for ref in roles.values() if ref.startswith("field:")), "")
    value_ref = next((ref for ref in roles.values() if ref.startswith("measure:")), "")
    if not time_ref or not value_ref:
        return None
    period = str(node.attributes.get("period", "month"))
    horizon = {"day": 7, "week": 52, "month": 12, "quarter": 4, "year": 3}[period]
    roles.update(
        {
            "color": "field:Forecast Indicator",
            "lower_bound": "field:Forecast Lower",
            "upper_bound": "field:Forecast Upper",
        }
    )
    return ForecastSpec(
        time_field=time_ref.split(":", 1)[1],
        value_field=value_ref.split(":", 1)[1],
        period=period,
        horizon=horizon,
        confidence_level=float(node.attributes.get("confidence_level", 95)),
        ignore_last=int(node.attributes.get("ignore_last", 0)),
        fill_missing=bool(node.attributes.get("fill_missing")),
        seasonal=str(node.attributes.get("model_family", "")).lower() == "auto-season",
        prediction_intervals=bool(node.attributes.get("prediction_intervals")),
    )


@dataclass(frozen=True)
class _ASTView:

    dashboards: list[SourceNode] = field(default_factory=list)
    worksheets: list[SourceNode] = field(default_factory=list)
    datasources: list[SourceNode] = field(default_factory=list)
    calculations: list[SourceNode] = field(default_factory=list)
    parameters: list[SourceNode] = field(default_factory=list)
    filters: list[SourceNode] = field(default_factory=list)
    actions: list[SourceNode] = field(default_factory=list)
    set_targets: dict[tuple[str, str], str] = field(default_factory=dict)

    def dashboard_with_controls(self, dashboard: SourceNode) -> SourceNode:
        if not self.set_targets:
            return dashboard
        controls = list(dashboard.attributes.get("controls") or [])
        for zone in walk_source_node(dashboard):
            attrs = zone.attributes
            if zone.kind is not NodeKind.LAYOUT_ZONE or str(attrs.get("type-v2") or attrs.get("type")).lower() != "setmembership":
                continue
            reference = str(attrs.get("param") or "")
            owner, _, _ = reference.rpartition("].[")
            name = _logical_field_name(reference)
            datasource = _datasource_for_reference(self, owner.removeprefix("["))
            target = self.set_targets.get((datasource, name))
            if target:
                controls.append({"field": target, "set_parameter": name, "datasource": datasource,
                                 "title": attrs.get("title") or name, "type": "setmembership",
                                 "layout": dict(attrs)})
        return replace(dashboard, attributes={**dashboard.attributes, "controls": controls})


def _build_view(ast: SourceAST) -> _ASTView:
    top = ast.root.children
    all_nodes = list(walk_source_node(ast.root))
    return _ASTView(
        dashboards=[n for n in top if n.kind is NodeKind.PAGE and n.origin_tag == "dashboard"],
        worksheets=[n for n in top if n.kind is NodeKind.PAGE and n.origin_tag == "worksheet"],
        datasources=[n for n in top if n.kind is NodeKind.DATASOURCE],
        calculations=[n for n in all_nodes if n.kind is NodeKind.CALCULATION],
        parameters=[n for n in all_nodes if n.kind is NodeKind.PARAMETER],
        filters=[n for n in all_nodes if n.kind is NodeKind.FILTER],
        actions=[n for n in all_nodes if n.origin_tag == "action"],
        set_targets={
            (ds.name, _logical_field_name(node.name)): _logical_field_name(str(node.attributes["set_target"]))
            for ds in top if ds.kind is NodeKind.DATASOURCE
            for node in ds.children if node.origin_tag == "set" and node.attributes.get("set_target")
            and not node.attributes.get("security_policy") and not _set_is_dynamic(node)
        },
    )


def _build_semantic_ir(
    view: _ASTView, ast: SourceAST, supported_measures: set[str]
) -> SemanticIR:
    capabilities: list[Capability] = []
    counters: dict[str, int] = {}
    data_sources = [ds.name for ds in view.datasources if ds.name != "Parameters"]
    default_datasource = data_sources[0] if len(data_sources) == 1 else None
    bound_virtual_filter_ids = {
        child.node_id
        for worksheet in view.worksheets
        if _has_virtual_encoding(worksheet.attributes, "Measure Names")
        for child in worksheet.children
        if child.kind is NodeKind.FILTER
        and bool(
            _measure_names_filter_refs(
                child,
                supported_measures,
                _worksheet_datasource(worksheet.attributes, default_datasource),
            )
        )
    }

    def emit(kind: str, name: str, status: Support, reason: str = "") -> None:
        source_index = counters.get(kind, 0)
        capabilities.append(
            Capability(
                kind=kind,
                name=name,
                status=status,
                reason=reason,
                source_index=source_index,
            )
        )
        counters[kind] = source_index + 1

    for db in view.dashboards:
        emit("dashboard", db.name, Support.SUPPORTED)
    for ws in view.worksheets:
        emit("worksheet", ws.name, Support.SUPPORTED)
    for ds in view.datasources:
        emit("datasource", ds.name, Support.SUPPORTED)
    for calc in view.calculations:
        formula = str(calc.attributes.get("formula") or "")
        status, reason = (
            (Support.SUPPORTED, "")
            if calc.attributes.get("group_mapping") is not None
            else _classify_formula(formula)
        )
        emit("calculated_field", calc.name, status, reason)
    for param in view.parameters:
        if param.attributes.get("security_policy"):
            emit(
                "source_security_policy",
                param.name,
                Support.MANUAL,
                "Tableau identity/user filter requires explicit RLS translation review",
            )
        else:
            emit("parameter", param.name, Support.SUPPORTED)
    for flt in view.filters:
        raw_type = str(
            flt.attributes.get("filter_type")
            or flt.attributes.get("class")
            or flt.attributes.get("type")
            or ""
        )
        if flt.node_id in bound_virtual_filter_ids:
            status, reason = Support.SUPPORTED, ""
        elif _logical_field_name(flt.name) in _TABLEAU_VIRTUAL_FIELDS:
            status, reason = (
                Support.MANUAL,
                "Tableau virtual-field filter cannot be safely lowered to visual bindings",
            )
        else:
            status, reason = _classify_filter(raw_type, flt.attributes)
        emit("filter", flt.name, status, reason)
    for action in view.actions:
        command = str(action.attributes.get("command") or "")
        action_type = str(action.attributes.get("type") or "").lower()
        target_url = str(action.attributes.get("target_url") or "")
        if command == "tsc:tsl-filter" or action_type == "filter":
            emit("action", action.name, Support.SUPPORTED)
        elif target_url:
            emit("action", action.name, Support.MANUAL, "URL action execution pending")
        elif action_type == "highlight" or command == "tsc:brush":
            emit("action", action.name, Support.MANUAL, "Highlight action rendering pending")
        else:
            emit("action", action.name, Support.UNSUPPORTED, "Unknown Tableau action semantics")

    return SemanticIR(
        schema_version=SEMANTIC_SCHEMA_VERSION,
        source_schema_version=ast.schema_version,
        capabilities=capabilities,
    )

_TABLEAU_TYPES: dict[str, DataType] = {
    "bool": DataType.BOOLEAN,
    "boolean": DataType.BOOLEAN,
    "date": DataType.DATE,
    "datetime": DataType.DATETIME,
    "integer": DataType.INTEGER,
    "int": DataType.INTEGER,
    "real": DataType.DECIMAL,
    "float": DataType.DECIMAL,
    "double": DataType.DECIMAL,
    "number": DataType.DECIMAL,
    "string": DataType.STRING,
}


def _data_type(raw: object) -> DataType:
    return _TABLEAU_TYPES.get(str(raw or "").lower(), DataType.UNKNOWN)


def _parameter_default(value: object) -> object:
    text = str(value or "").strip()
    if not text:
        return None
    try:
        expression = parse_tableau_formula(text)
    except Exception:
        return text
    return expression.value if expression.kind == "literal" else text


def _formula_expression(formula: str) -> tuple[Expression, str]:
    return parse_tableau_formula(formula), ""


def _calculation_expression(node: SourceNode) -> Expression:
    mapping = node.attributes.get("group_mapping")
    source = str(node.attributes.get("group_source") or "")
    if source and isinstance(mapping, Mapping):
        return Expression(kind="lookup_map", name=source, value=dict(mapping))
    expression = parse_tableau_formula(str(node.attributes.get("formula") or ""))
    table_calc = node.attributes.get("table_calc")
    if expression.kind == "window" and isinstance(table_calc, Mapping):
        expression = replace(expression, value=dict(table_calc))
    return expression


def _has_aggregate(expression: Expression) -> bool:
    return any(node.kind in {"agg", "lod", "window"} for node in walk_expression(expression))


def _set_is_dynamic(node: SourceNode) -> bool:
    payload = node.raw_payload
    if not isinstance(payload, Mapping):
        return False
    stack: list[object] = [payload]
    while stack:
        current = stack.pop()
        if not isinstance(current, Mapping):
            continue
        attrib = current.get("attrib")
        if isinstance(attrib, Mapping) and str(attrib.get("function", "")).casefold() == "end":
            return True
        children = current.get("children")
        if isinstance(children, (list, tuple)):
            stack.extend(children)
    return False


def _resolve_set_refs(
    expression: Expression,
    sets: Mapping[str, tuple[str, tuple[object, ...] | None, bool]],
) -> Expression:
    if expression.kind == "field_ref" and expression.name in sets:
        target, members, _is_dynamic = sets[expression.name]
        return Expression(
            kind="set_membership",
            name=expression.name,
            entity=target,
            value=members,
        )
    children = tuple(_resolve_set_refs(child, sets) for child in expression.children)
    return replace(expression, children=children) if children != expression.children else expression


def _allocate_metric_name(entity_name: str, source_name: str, used: set[str]) -> str:
    if source_name not in used:
        return source_name
    base = f"{entity_name}.{source_name}" if entity_name else source_name
    if base not in used:
        return base
    suffix = 2
    while f"{base}_{suffix}" in used:
        suffix += 1
    return f"{base}_{suffix}"


def _resolve_semantic_refs(
    expression: Expression,
    metric_names: set[str],
    *,
    current_metric: str = "",
    current_source: str = "",
    entity_metrics: Mapping[str, str] | None = None,
) -> Expression:
    children = tuple(
        _resolve_semantic_refs(
            child,
            metric_names,
            current_metric=current_metric,
            current_source=current_source,
            entity_metrics=entity_metrics,
        )
        for child in expression.children
    )
    resolved = (
        replace(expression, children=children) if children != expression.children else expression
    )
    if resolved.kind == "field_ref":
        if resolved.name == current_metric or (
            current_source and resolved.name == current_source
        ):
            return resolved
        target = entity_metrics.get(resolved.name) if entity_metrics else None
        if target is None and resolved.name in metric_names:
            target = resolved.name
        if target is not None and target != current_metric:
            return Expression(kind="measure_ref", name=target)
    return resolved


def _infer_literal_type(value: object) -> DataType:
    if isinstance(value, bool):
        return DataType.BOOLEAN
    if isinstance(value, int):
        return DataType.INTEGER
    if isinstance(value, float):
        return DataType.DECIMAL
    if isinstance(value, str):
        return DataType.STRING
    return DataType.UNKNOWN


def _annotate_expression_types(
    expression: Expression,
    *,
    field_types_by_entity: Mapping[str, Mapping[str, DataType]],
    field_types_by_name: Mapping[str, frozenset[DataType]],
    parameter_types: Mapping[str, DataType],
    metric_types: Mapping[str, DataType],
) -> Expression:
    children = tuple(
        _annotate_expression_types(
            child,
            field_types_by_entity=field_types_by_entity,
            field_types_by_name=field_types_by_name,
            parameter_types=parameter_types,
            metric_types=metric_types,
        )
        for child in expression.children
    )
    resolved = replace(expression, children=children) if children != expression.children else expression
    data_type = resolved.data_type
    if data_type is not DataType.UNKNOWN:
        return resolved
    if resolved.kind == "literal":
        data_type = _infer_literal_type(resolved.value)
    elif resolved.kind == "parameter_ref":
        data_type = parameter_types.get(resolved.name, DataType.UNKNOWN)
    elif resolved.kind == "measure_ref":
        data_type = metric_types.get(resolved.name, DataType.UNKNOWN)
    elif resolved.kind == "field_ref":
        if resolved.entity:
            data_type = field_types_by_entity.get(resolved.entity, {}).get(
                resolved.name, DataType.UNKNOWN
            )
        else:
            candidates = field_types_by_name.get(resolved.name, frozenset())
            if len(candidates) == 1:
                data_type = next(iter(candidates))
    elif resolved.kind == "set_membership":
        data_type = DataType.BOOLEAN
    elif resolved.kind == "binary" and resolved.op in {"eq", "ne", "lt", "le", "gt", "ge", "and", "or"}:
        data_type = DataType.BOOLEAN
    elif resolved.kind == "binary" and resolved.op == "concat":
        data_type = DataType.STRING
    return replace(resolved, data_type=data_type) if data_type is not resolved.data_type else resolved


def _default_aggregation(attributes: Mapping[str, Any]) -> str:
    raw = str(attributes.get("aggregation") or "sum").strip().casefold()
    return {
        "average": "avg",
        "avg": "avg",
        "count": "count",
        "countd": "count_distinct",
        "count distinct": "count_distinct",
        "median": "median",
        "min": "min",
        "minimum": "min",
        "max": "max",
        "maximum": "max",
        "sum": "sum",
    }.get(raw, "sum")


_TABLEAU_FORMAT_LITERALS = frozenset(" $%()+-")


def _tableau_format_literals(section: str, index: int) -> tuple[int, int] | None:
    percents = 0
    while index < len(section):
        symbol = section[index]
        if symbol == '"':
            end = section.find('"', index + 1)
            if end < 0 or any(item in "#0?" for item in section[index + 1:end]):
                return None
            index = end + 1
        elif symbol in _TABLEAU_FORMAT_LITERALS or not symbol.isascii():
            percents += symbol == "%"
            index += 1
        else:
            break
    return index, percents


def _tableau_format_section(section: str, percent: bool) -> bool:
    if any(token in section for token in ("e+", "e-", "E+", "E-")):
        return False
    head = _tableau_format_literals(section, 0)
    if head is None or section[head[0]:head[0] + 1] not in {"#", "0"}:
        return False
    index = head[0]
    while index < len(section) and section[index] in "#0,":
        index += 1
    if section[index:index + 1] == ".":
        index += 1
        start = index
        while index < len(section) and section[index] in "#0":
            index += 1
        if index == start:
            return False
        while index < len(section) and section[index] == ",":
            index += 1
    tail = _tableau_format_literals(section, index)
    return tail is not None and tail[0] == len(section) and (head[1] + tail[1] > 0) == percent


def _tableau_format_string(raw: object) -> str | None:
    if not isinstance(raw, str) or raw[:1] not in {"n", "c", "p"}:
        return None
    body = raw[1:]
    sections = body.split(";")
    if len(sections) > 3 or not all(
        _tableau_format_section(section, raw[0] == "p") for section in sections
    ):
        return None
    return body


def _field_formats(
    view: _ASTView, metrics: Mapping[str, Metric]
) -> dict[str, dict[str, str | None]]:
    measures = set(metrics)
    result: dict[str, dict[str, str | None]] = {}
    for datasource in view.datasources:
        entity = datasource.name.strip("[]")
        formats: dict[str, str | None] = {}
        for node in datasource.children:
            if node.kind not in {NodeKind.FIELD, NodeKind.CALCULATION}:
                continue
            name = _logical_field_name(node.name)
            translated = _tableau_format_string(node.attributes.get("default-format"))
            keys = [f"field:{name}"]
            measure = _resolve_measure_name(name, measures, datasource.name)
            if measure is not None and metrics[measure].entity == entity:
                keys.append(f"measure:{measure}")
            for key in keys:
                formats[key] = translated if formats.get(key, translated) == translated else None
        result[datasource.name] = formats
    return result


def _visual_format_string(
    kind: str,
    roles: Mapping[str, str],
    projections: Mapping[str, tuple[str, str | None]],
    formats: Mapping[str, str | None],
    metrics: Mapping[str, Metric],
) -> str | None:
    if kind not in _SCALAR_FORMAT_KINDS | _SHARED_FORMAT_KINDS:
        return None
    found: set[str] = set()
    quantities: set[tuple[str, str]] = set()
    formatted: set[tuple[str, str]] = set()
    for role, reference in roles.items():
        family = re.sub(r"_\d+$", "", role)
        if family not in _ROLE_TO_FIELD_ROLE and not (kind == "table" and family == "detail"):
            continue
        prefix, _, name = reference.partition(":")
        source, operation = projections.get(reference, (name, None))
        aggregation = operation or ""
        metric = metrics.get(source) if prefix == "measure" else None
        counted = aggregation in _COUNT_AGGREGATIONS or (
            not aggregation
            and metric is not None
            and metric.expression.kind == "agg"
            and metric.expression.name in _COUNT_AGGREGATIONS
        )
        if not counted and aggregation not in _FORMAT_PRESERVING_AGGREGATIONS and (
            aggregation or prefix != "measure"
        ):
            continue
        key = (f"{prefix}:{source}", aggregation)
        quantities.add(key)
        format_string = formats.get(key[0])
        if not counted and format_string:
            found.add(format_string)
            formatted.add(key)
    if len(found) != 1 or quantities != formatted:
        return None
    return next(iter(found))


_INDEX_PARAM_SENTINEL = "__dataviz_index__"
_INDEX_FORMULA_TOKEN = re.compile(
    r"""'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*"|//[^\r\n]*|/\*.*?\*/"""
    r"|\[Parameters\]\s*\.\s*\[[^\]]+\]|\[[^\]]+\]"
    r"|(?P<index_call>\bINDEX\s*\((?P<index_args>[^)]*)\))",
    re.IGNORECASE | re.DOTALL,
)
_INDEX_FILTER_STRIP_KEYS = frozenset(
    {"operator", "values", "filter_kind", "manual_reason", "top_n", "relative_date"}
)
_SORT_AGG_PREFIX = {
    "sum": "sum",
    "avg": "avg",
    "min": "min",
    "max": "max",
    "cnt": "count",
    "count": "count",
    "cntd": "count_distinct",
    "med": "median",
}


@dataclass(frozen=True)
class _IndexSlice:
    empty: bool = False
    all_marks: bool = False
    lo: int = 1
    hi: int | None = None


@dataclass(frozen=True)
class _ResolvedIndexClause:
    sort_by: tuple[SortKey, ...]
    offset: int | None
    limit: int | None


def _indexed_calculations_by_datasource(
    view: _ASTView,
    lookups: Mapping[str, Mapping[str, str]],
) -> tuple[dict[str, set[str]], dict[str, set[str]], dict[str, dict[str, SourceNode]]]:
    sources = [ds for ds in view.datasources if ds.name != "Parameters"]
    indexed: dict[str, set[str]] = {}
    direct_index: dict[str, set[str]] = {}
    calc_nodes: dict[str, dict[str, SourceNode]] = {}
    for ds in sources:
        lookup = lookups[ds.name]
        dependents: dict[str, set[str]] = {}
        pending: list[str] = []
        direct: set[str] = set()
        nodes_map: dict[str, SourceNode] = {}
        for calc in ds.children:
            if calc.kind is not NodeKind.CALCULATION:
                continue
            name = _logical_field_name(calc.name)
            nodes_map[name] = calc
            uses_index, refs = filter_dependencies(str(calc.attributes.get("formula", "")))
            if uses_index:
                pending.append(name)
                direct.add(name)
            for ref in refs:
                dependents.setdefault(lookup.get(ref, ref), set()).add(name)
        affected: set[str] = set()
        indexed[ds.name] = affected
        direct_index[ds.name] = direct
        calc_nodes[ds.name] = nodes_map
        while pending:
            name = pending.pop()
            if name not in affected:
                affected.add(name)
                pending.extend(dependents.get(name, ()))
    return indexed, direct_index, calc_nodes


def _worksheet_instance_map(
    worksheet: SourceNode,
    lookups: Mapping[str, Mapping[str, str]],
) -> dict[str, tuple[str, str, list[Mapping[str, Any]]]]:
    mapping: dict[str, tuple[str, str, list[Mapping[str, Any]]]] = {}
    raw_specs = worksheet.attributes.get("table_calcs", [])
    if not isinstance(raw_specs, list):
        return mapping
    for entry in raw_specs:
        if not isinstance(entry, Mapping):
            continue
        instance = str(entry.get("instance") or "").strip().strip("[]")
        column = str(entry.get("column") or "").strip()
        ds_name = str(entry.get("datasource") or "").strip()
        tcs = entry.get("table_calcs")
        if not instance or not column or not isinstance(tcs, list):
            continue
        lookup = lookups.get(ds_name, {})
        logical = _logical_field_name(column)
        resolved_col = lookup.get(logical, logical)
        mapping[instance] = (ds_name, resolved_col, [tc for tc in tcs if isinstance(tc, Mapping)])
    return mapping


def _match_index_filter_target(
    node: SourceNode,
    owner: str | None,
    instance_map: Mapping[str, tuple[str, str, list[Mapping[str, Any]]]],
    lookups: Mapping[str, Mapping[str, str]],
    indexed: Mapping[str, set[str]],
) -> tuple[str, str, list[Mapping[str, Any]]] | None:
    raw = node.name.strip()
    qualifier, _, tail_part = raw.rpartition("].[")
    tail = tail_part.strip("[]")
    if tail in instance_map:
        inst_ds, inst_col, inst_tcs = instance_map[tail]
        candidate = inst_ds if inst_ds in indexed else (owner or "")
        if candidate in indexed and inst_col in indexed[candidate]:
            return candidate, inst_col, inst_tcs
    sources_for_filter = indexed.keys() & {qualifier.lstrip("["), owner}
    logical = _logical_field_name(raw)
    for candidate in sources_for_filter or indexed.keys():
        resolved = lookups[candidate].get(logical, logical)
        if resolved in indexed[candidate]:
            return candidate, resolved, []
    return None


def _index_filter_node_ids(view: _ASTView) -> set[str]:
    if not view.filters or not any(
        "index" in str(calc.attributes.get("formula", "")).lower() for calc in view.calculations
    ):
        return set()
    lookups, _ = _field_metadata_by_datasource(view)
    indexed, _, _ = _indexed_calculations_by_datasource(view, lookups)
    if not any(indexed.values()):
        return set()
    sources = [ds for ds in view.datasources if ds.name != "Parameters"]
    default = sources[0].name if len(sources) == 1 else None
    matched: set[str] = set()
    for parent in [*sources, *view.worksheets]:
        owner = parent.name if parent.kind is NodeKind.DATASOURCE else _worksheet_datasource(
            parent.attributes, default
        )
        instance_map = (
            _worksheet_instance_map(parent, lookups) if parent.kind is NodeKind.PAGE else {}
        )
        for node in parent.children:
            if node.kind is not NodeKind.FILTER:
                continue
            if _match_index_filter_target(node, owner, instance_map, lookups, indexed) is not None:
                matched.add(node.node_id)
    return matched


def _rewrite_index_formula(formula: str) -> str:
    parts: list[str] = []
    cursor = 0
    for match in _INDEX_FORMULA_TOKEN.finditer(formula):
        if match.group("index_call") is not None:
            if (match.group("index_args") or "").strip():
                raise ValueError("INDEX() does not accept arguments")
            parts.append(formula[cursor : match.start()])
            parts.append(f"[Parameters].[{_INDEX_PARAM_SENTINEL}]")
            cursor = match.end()
    parts.append(formula[cursor:])
    return "".join(parts)


def _inline_index_expression(
    calc_name: str,
    ds_name: str,
    calc_nodes: Mapping[str, Mapping[str, SourceNode]],
    lookup: Mapping[str, str],
    direct_index: set[str],
    param_defaults: Mapping[str, object],
    param_lookup: Mapping[str, str],
    seen: frozenset[str] = frozenset(),
    depth: int = 0,
) -> tuple[Expression, set[str]]:
    if depth > 16 or calc_name in seen:
        raise ValueError(f"Cyclic or overly nested INDEX() calculation: {calc_name!r}")
    node = calc_nodes.get(ds_name, {}).get(calc_name)
    if node is None:
        raise ValueError(f"Calculation {calc_name!r} referenced in INDEX() filter is missing")
    formula = str(node.attributes.get("formula") or "").strip()
    if not formula:
        raise ValueError(f"Calculation {calc_name!r} has an empty formula")
    parsed = parse_tableau_formula(_rewrite_index_formula(formula))
    used_direct: set[str] = {calc_name} if calc_name in direct_index else set()

    def expand(expr: Expression) -> Expression:
        if expr.kind == "parameter_ref":
            if expr.name == _INDEX_PARAM_SENTINEL:
                return expr
            resolved_param = param_lookup.get(expr.name, expr.name)
            if resolved_param not in param_defaults:
                raise ValueError(f"Unresolved parameter {expr.name!r} in INDEX() filter")
            value = param_defaults[resolved_param]
            if value is not None and not isinstance(value, (bool, int, float, str)):
                raise ValueError(f"Unsupported parameter value for {expr.name!r} in INDEX() filter")
            if isinstance(value, float) and not math.isfinite(value):
                raise ValueError(f"Non-finite parameter value for {expr.name!r} in INDEX() filter")
            return Expression(kind="literal", value=value)
        if expr.kind == "field_ref":
            ref_name = lookup.get(expr.name, expr.name)
            if ref_name not in calc_nodes.get(ds_name, {}):
                raise ValueError(
                    f"INDEX() filter references non-index field {expr.name!r}, which cannot be resolved statically"
                )
            inlined, nested_direct = _inline_index_expression(
                ref_name,
                ds_name,
                calc_nodes,
                lookup,
                direct_index,
                param_defaults,
                param_lookup,
                seen | {calc_name},
                depth + 1,
            )
            used_direct.update(nested_direct)
            return inlined
        if expr.kind in {"literal", "unary", "binary", "conditional"}:
            return replace(expr, children=tuple(expand(child) for child in expr.children))
        raise ValueError(f"Unsupported expression kind {expr.kind!r} in INDEX() filter")

    return expand(parsed), used_direct


def _is_number(value: object) -> bool:
    return isinstance(value, (int, float, Fraction)) and not isinstance(value, bool)


def _to_fraction(value: object) -> Fraction:
    if isinstance(value, bool):
        raise ValueError("Boolean value is not numeric in INDEX() expression")
    if isinstance(value, Fraction):
        return value
    if isinstance(value, int):
        return Fraction(value)
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("Non-finite numeric value in INDEX() expression")
        return Fraction(value)
    raise ValueError("Non-numeric value in INDEX() expression")


def _affine_of(expr: Expression) -> tuple[Fraction, Fraction] | None:
    if expr.kind == "parameter_ref" and expr.name == _INDEX_PARAM_SENTINEL:
        return Fraction(1), Fraction(0)
    if expr.kind == "literal":
        if _is_number(expr.value):
            return Fraction(0), _to_fraction(expr.value)
        return None
    if expr.kind == "unary" and expr.op == "neg":
        inner = _affine_of(expr.children[0])
        return (-inner[0], -inner[1]) if inner is not None else None
    if expr.kind == "binary" and expr.op in {"add", "sub", "mul", "div"}:
        left = _affine_of(expr.children[0])
        right = _affine_of(expr.children[1])
        if left is None or right is None:
            return None
        if expr.op == "add":
            return left[0] + right[0], left[1] + right[1]
        if expr.op == "sub":
            return left[0] - right[0], left[1] - right[1]
        if expr.op == "mul":
            if left[0] != 0 and right[0] != 0:
                raise ValueError("Nonlinear INDEX() expression is unsupported")
            if left[0] == 0:
                return left[1] * right[0], left[1] * right[1]
            return right[1] * left[0], right[1] * left[1]
        if right[0] != 0 or right[1] == 0:
            raise ValueError("Division by non-constant or zero in INDEX() expression")
        return left[0] / right[1], left[1] / right[1]
    return None


def _contains_index_sentinel(expr: Expression) -> bool:
    return any(
        node.kind == "parameter_ref" and node.name == _INDEX_PARAM_SENTINEL
        for node in walk_expression(expr)
    )


def _add_cut_points(cut: Fraction, points: set[int]) -> None:
    floor_val = math.floor(cut)
    ceil_val = math.ceil(cut)
    for candidate in (floor_val - 1, floor_val, floor_val + 1, ceil_val, ceil_val + 1):
        if candidate >= 1:
            points.add(candidate)


def _collect_index_critical_points(
    expr: Expression,
    filter_values: list[object],
) -> list[int]:
    points: set[int] = {1}

    def visit(node: Expression) -> None:
        if node.kind == "binary" and node.op in {"eq", "ne", "lt", "le", "gt", "ge"}:
            left_aff = _affine_of(node.children[0])
            right_aff = _affine_of(node.children[1])
            if left_aff is not None and right_aff is not None:
                da = left_aff[0] - right_aff[0]
                if da != 0:
                    _add_cut_points((right_aff[1] - left_aff[1]) / da, points)
                return
            if node.op in {"eq", "ne"} and (
                (left_aff is None and right_aff is None)
                or (node.children[0].kind == "literal" and node.children[0].value is None)
                or (node.children[1].kind == "literal" and node.children[1].value is None)
            ):
                for child in node.children:
                    visit(child)
                return
            if _contains_index_sentinel(node):
                raise ValueError("Non-affine comparison on INDEX() is unsupported")
            return
        if node.kind == "binary" and node.op in {"add", "sub", "mul", "div"}:
            if _contains_index_sentinel(node) and _affine_of(node) is None:
                raise ValueError("Non-affine arithmetic on INDEX() is unsupported")
        for child in node.children:
            visit(child)

    visit(expr)
    root_aff = _affine_of(expr)
    if root_aff is not None and root_aff[0] != 0:
        for val in filter_values:
            if _is_number(val):
                _add_cut_points((_to_fraction(val) - root_aff[1]) / root_aff[0], points)
    elif _contains_index_sentinel(expr) and expr.kind not in {"binary", "unary", "conditional"}:
        raise ValueError("Unsupported top-level INDEX() expression")
    return sorted(points)


def _eval_index_expr(expr: Expression, index_value: int) -> object:
    if expr.kind == "parameter_ref" and expr.name == _INDEX_PARAM_SENTINEL:
        return Fraction(index_value)
    if expr.kind == "literal":
        return _to_fraction(expr.value) if _is_number(expr.value) else expr.value
    if expr.kind == "unary":
        val = _eval_index_expr(expr.children[0], index_value)
        if expr.op == "not":
            if val is None:
                return None
            if not isinstance(val, bool):
                raise ValueError("NOT requires a boolean operand in INDEX() expression")
            return not val
        if expr.op == "neg":
            return None if val is None else -_to_fraction(val)
        raise ValueError(f"Unsupported unary op {expr.op!r} in INDEX() expression")
    if expr.kind == "conditional":
        cond = _eval_index_expr(expr.children[0], index_value)
        if cond is not None and not isinstance(cond, bool):
            raise ValueError("Conditional predicate must be boolean in INDEX() expression")
        branch = expr.children[1] if cond is True else expr.children[2]
        return _eval_index_expr(branch, index_value)
    if expr.kind == "binary":
        op = expr.op
        if op == "and":
            left = _eval_index_expr(expr.children[0], index_value)
            right = _eval_index_expr(expr.children[1], index_value)
            if left is False or right is False:
                return False
            if left is None or right is None:
                return None
            if isinstance(left, bool) and isinstance(right, bool):
                return left and right
            raise ValueError("AND requires boolean operands in INDEX() expression")
        if op == "or":
            left = _eval_index_expr(expr.children[0], index_value)
            right = _eval_index_expr(expr.children[1], index_value)
            if left is True or right is True:
                return True
            if left is None or right is None:
                return None
            if isinstance(left, bool) and isinstance(right, bool):
                return left or right
            raise ValueError("OR requires boolean operands in INDEX() expression")
        left = _eval_index_expr(expr.children[0], index_value)
        right = _eval_index_expr(expr.children[1], index_value)
        if op in {"eq", "ne"}:
            if left is None or right is None:
                equal = left is None and right is None
                return equal if op == "eq" else not equal
            if isinstance(left, bool) != isinstance(right, bool):
                raise ValueError("Cannot compare boolean with non-boolean in INDEX() expression")
            if _is_number(left) != _is_number(right):
                raise ValueError("Cannot compare numeric with non-numeric in INDEX() expression")
            equal = left == right
            return equal if op == "eq" else not equal
        if left is None or right is None:
            return None
        if op in {"add", "sub", "mul", "div"}:
            a = _to_fraction(left)
            b = _to_fraction(right)
            if op == "add":
                return a + b
            if op == "sub":
                return a - b
            if op == "mul":
                return a * b
            if b == 0:
                return None
            return a / b
        if op in {"lt", "le", "gt", "ge"}:
            a = _to_fraction(left)
            b = _to_fraction(right)
            if op == "lt":
                return a < b
            if op == "le":
                return a <= b
            if op == "gt":
                return a > b
            return a >= b
    raise ValueError(f"Unsupported expression node {expr.kind!r} in INDEX() filter")


def _parse_numeric_bound(raw: object) -> Fraction:
    text = str(raw or "").strip()
    if not text:
        raise ValueError("Empty numeric bound in quantitative INDEX() filter")
    try:
        value = float(text) if any(ch in text for ch in ".eE") else int(text)
    except ValueError as err:
        raise ValueError(f"Invalid numeric bound {text!r} in quantitative INDEX() filter") from err
    return _to_fraction(value)


def _extract_index_filter_predicate(node: SourceNode) -> tuple[str, list[object]]:
    attrs = node.attributes
    if attrs.get("top_n") or attrs.get("relative_date") or attrs.get("filter_kind") == "wildcard":
        raise ValueError(f"Unsupported filter kind on INDEX() filter {node.name!r}")
    operator = str(attrs.get("operator") or "")
    values = attrs.get("values")
    if operator and isinstance(values, list) and values:
        if operator not in {"eq", "ne", "in", "not_in", "between", "gt", "gte", "lt", "lte"}:
            raise ValueError(f"Unsupported operator {operator!r} on INDEX() filter {node.name!r}")
        return operator, list(values)
    payload = node.raw_payload if isinstance(node.raw_payload, Mapping) else {}
    raw_attrib = payload.get("attrib") if isinstance(payload.get("attrib"), Mapping) else {}
    included = str(
        attrs.get("included-values") or raw_attrib.get("included-values") or ""
    ).strip().casefold()
    lower: Fraction | None = None
    upper: Fraction | None = None
    children = payload.get("children")
    if isinstance(children, list):
        for child in children:
            if not isinstance(child, Mapping):
                continue
            tag = str(child.get("tag") or "")
            if tag == "min" and child.get("text") is not None:
                lower = _parse_numeric_bound(child.get("text"))
            elif tag == "max" and child.get("text") is not None:
                upper = _parse_numeric_bound(child.get("text"))
    if lower is not None or upper is not None:
        if included not in {"", "in-range", "in-range-or-null"}:
            raise ValueError(
                f"Unsupported quantitative included-values {included!r} on INDEX() filter {node.name!r}"
            )
        if included == "in-range-or-null":
            raise ValueError(f"Null-inclusive quantitative INDEX() filter {node.name!r} is unsupported")
        if lower is not None and upper is not None:
            return "between", [lower, upper]
        if lower is not None:
            return "gte", [lower]
        return "lte", [upper]
    if included == "all":
        return "all", []
    raise ValueError(f"INDEX() filter {node.name!r} has no resolvable filter condition")


def _index_filter_matches(value: object, op: str, targets: list[object]) -> bool:
    if op == "all":
        return value is not None
    if value is None:
        return False
    if op in {"eq", "ne", "in", "not_in"}:
        normalized_targets: list[object] = []
        if isinstance(value, bool):
            for target in targets:
                if not isinstance(target, bool):
                    raise ValueError("Boolean INDEX() calculation compared against non-boolean filter value")
                normalized_targets.append(target)
        elif _is_number(value):
            for target in targets:
                if not _is_number(target):
                    raise ValueError("Numeric INDEX() calculation compared against non-numeric filter value")
                normalized_targets.append(_to_fraction(target))
        elif isinstance(value, str):
            for target in targets:
                if not isinstance(target, str):
                    raise ValueError("String INDEX() calculation compared against non-string filter value")
                normalized_targets.append(target)
        else:
            raise ValueError("Unsupported value type in INDEX() filter evaluation")
        if op == "eq":
            return value == normalized_targets[0]
        if op == "ne":
            return value != normalized_targets[0]
        if op == "in":
            return value in normalized_targets
        return value not in normalized_targets
    if not _is_number(value):
        raise ValueError("Range operator requires a numeric INDEX() calculation")
    num = _to_fraction(value)
    bounds = [_to_fraction(target) for target in targets]
    if op == "between":
        return bounds[0] <= num <= bounds[1]
    if op == "gt":
        return num > bounds[0]
    if op == "gte":
        return num >= bounds[0]
    if op == "lt":
        return num < bounds[0]
    if op == "lte":
        return num <= bounds[0]
    raise ValueError(f"Unsupported INDEX() filter operator: {op!r}")


def _solve_index_slice(expr: Expression, op: str, targets: list[object]) -> _IndexSlice:
    points = _collect_index_critical_points(expr, targets)
    intervals: list[tuple[int, int | None]] = []
    for idx, point in enumerate(points):
        intervals.append((point, point))
        if idx + 1 < len(points):
            next_point = points[idx + 1]
            if point + 1 <= next_point - 1:
                intervals.append((point + 1, next_point - 1))
    intervals.append((points[-1] + 1, None))

    kept: list[tuple[int, int | None]] = []
    for lo, hi in intervals:
        value = _eval_index_expr(expr, lo)
        if _index_filter_matches(value, op, targets):
            if kept and kept[-1][1] is not None and kept[-1][1] + 1 == lo:
                kept[-1] = (kept[-1][0], hi)
            else:
                kept.append((lo, hi))
    if not kept:
        return _IndexSlice(empty=True, all_marks=False, lo=1, hi=0)
    if len(kept) > 1:
        raise ValueError(
            "INDEX() filter selects a non-contiguous set of marks, which cannot be lowered to offset/limit"
        )
    lo, hi = kept[0]
    if lo == 1 and hi is None:
        return _IndexSlice(empty=False, all_marks=True, lo=1, hi=None)
    return _IndexSlice(empty=False, all_marks=False, lo=lo, hi=hi)


def _intersect_index_slices(first: _IndexSlice, second: _IndexSlice) -> _IndexSlice:
    if first.empty or second.empty:
        return _IndexSlice(empty=True, all_marks=False, lo=1, hi=0)
    if first.all_marks:
        return second
    if second.all_marks:
        return first
    lo = max(first.lo, second.lo)
    if first.hi is None:
        hi = second.hi
    elif second.hi is None:
        hi = first.hi
    else:
        hi = min(first.hi, second.hi)
    if hi is not None and lo > hi:
        return _IndexSlice(empty=True, all_marks=False, lo=1, hi=0)
    if lo == 1 and hi is None:
        return _IndexSlice(empty=False, all_marks=True, lo=1, hi=None)
    return _IndexSlice(empty=False, all_marks=False, lo=lo, hi=hi)


def _select_table_calc_spec(
    ws_table_calcs: list[Mapping[str, Any]],
    used_direct: set[str],
    calc_nodes: Mapping[str, Mapping[str, SourceNode]],
    ds_name: str,
    lookup: Mapping[str, str],
) -> Mapping[str, Any]:
    by_field: dict[str, Mapping[str, Any]] = {}
    default_ws: Mapping[str, Any] | None = None
    for tc in ws_table_calcs:
        raw_field = str(tc.get("field") or "").strip()
        if raw_field:
            logical = _logical_field_name(raw_field)
            resolved = lookup.get(logical, logical)
            by_field[resolved] = tc
        elif default_ws is None:
            default_ws = tc
    selected: list[Mapping[str, Any]] = []
    for name in sorted(used_direct):
        if name in by_field:
            selected.append(by_field[name])
        elif default_ws is not None:
            selected.append(default_ws)
        else:
            node = calc_nodes.get(ds_name, {}).get(name)
            ds_tc = (
                node.attributes.get("table_calc_spec") or node.attributes.get("table_calc")
                if node is not None
                else None
            )
            if isinstance(ds_tc, Mapping):
                selected.append(ds_tc)
            else:
                selected.append({"ordering_type": "Rows", "order_fields": []})
    if not selected:
        return default_ws or {"ordering_type": "Rows", "order_fields": []}
    first = selected[0]
    if any(spec != first for spec in selected[1:]):
        raise ValueError("Conflicting nested INDEX() compute-using specifications on worksheet")
    return first


_MEASURE_PILL_PREFIXES = frozenset(
    {
        "sum",
        "avg",
        "min",
        "max",
        "cnt",
        "count",
        "cntd",
        "med",
        "attr",
        "var",
        "varp",
        "stdev",
        "stdevp",
        "pcto",
        "cum",
        "diff",
        "pctd",
    }
)


def _is_measure_pill(raw_field: str) -> bool:
    tail = raw_field.rsplit("].[", 1)[-1].strip("[]").lstrip(":")
    parts = tail.split(":")
    return len(parts) >= 3 and parts[0].lower() in _MEASURE_PILL_PREFIXES


def _worksheet_dimension_shelves(
    worksheet: SourceNode,
    field_names: Mapping[str, str],
    supported_measures: set[str],
    calculated_fields: set[str],
    param_names: set[str],
    datasource: str,
    metrics: Mapping[str, Metric],
    projections: Mapping[str, tuple[str, str | None]],
) -> tuple[list[str], list[str], list[str], dict[str, Expression]]:
    dim_expressions: dict[str, Expression] = {}

    def dim_name_for(raw_field: str) -> str | None:
        if _is_measure_pill(raw_field):
            return None
        logical = _logical_field_name(raw_field)
        if logical in _TABLEAU_VIRTUAL_FIELDS:
            return None
        resolved = field_names.get(logical, logical)
        ref = _neutral_ref(resolved, supported_measures, calculated_fields, param_names, datasource)
        if not ref.startswith("field:"):
            return None
        source, aggregation = projections.get(ref, (resolved, None))
        expr = binding_expression(Expression(kind="field_ref", name=source), aggregation, metrics)
        if expr.kind == "agg":
            return None
        dim_expressions.setdefault(resolved, expr)
        return resolved

    col_dims: list[str] = []
    for raw in _as_list(worksheet.attributes.get("columns")):
        dim = dim_name_for(raw)
        if dim is not None and dim not in col_dims:
            col_dims.append(dim)

    row_dims: list[str] = []
    for raw in _as_list(worksheet.attributes.get("rows")):
        dim = dim_name_for(raw)
        if dim is not None and dim not in row_dims:
            row_dims.append(dim)

    pane_dims: list[str] = []
    encodings = worksheet.attributes.get("encodings")
    if isinstance(encodings, Mapping):
        for fields in encodings.values():
            for raw in _as_list(fields):
                dim = dim_name_for(raw)
                if dim is not None and dim not in col_dims and dim not in row_dims and dim not in pane_dims:
                    pane_dims.append(dim)

    return col_dims, row_dims, pane_dims, dim_expressions


def _resolve_index_addressing(
    tc_spec: Mapping[str, Any],
    col_dims: list[str],
    row_dims: list[str],
    pane_dims: list[str],
    field_names: Mapping[str, str],
) -> tuple[list[str], list[str]]:
    at_the_level = str(tc_spec.get("at_the_level") or "").strip()
    if at_the_level and at_the_level.casefold() not in {"deepest", "none"}:
        raise ValueError(f"INDEX() table calculation with at-the-level={at_the_level!r} is unsupported")
    restarting = str(tc_spec.get("restarting_every") or "").strip()
    if restarting and restarting.casefold() != "none":
        raise ValueError(f"INDEX() table calculation with restarting-every={restarting!r} is unsupported")

    all_dims = list(dict.fromkeys([*col_dims, *row_dims, *pane_dims]))
    all_set = set(all_dims)
    ordering_type = str(tc_spec.get("ordering_type") or "Rows").strip()
    key = ordering_type.casefold()

    if key == "rows":
        addressing = list(col_dims)
        partitioning = [d for d in [*row_dims, *pane_dims] if d not in set(addressing)]
        return partitioning, addressing
    if key == "columns":
        addressing = list(row_dims)
        partitioning = [d for d in [*col_dims, *pane_dims] if d not in set(addressing)]
        return partitioning, addressing
    if key in {"table", "rowsthencolumns"}:
        addressing = list(dict.fromkeys([*row_dims, *col_dims, *pane_dims]))
        return [], addressing
    if key == "columnsthenrows":
        addressing = list(dict.fromkeys([*col_dims, *row_dims, *pane_dims]))
        return [], addressing
    if key == "panerows":
        if col_dims:
            addressing = [col_dims[-1]]
            partitioning = [d for d in [*row_dims, *col_dims[:-1], *pane_dims] if d != col_dims[-1]]
            return partitioning, addressing
        return list(dict.fromkeys([*row_dims, *pane_dims])), []
    if key == "panecolumns":
        if row_dims:
            addressing = [row_dims[-1]]
            partitioning = [d for d in [*col_dims, *row_dims[:-1], *pane_dims] if d != row_dims[-1]]
            return partitioning, addressing
        return list(dict.fromkeys([*col_dims, *pane_dims])), []
    if key in {"pane", "panerowsthencolumns", "panecolumnsthenrows"}:
        if len(col_dims) <= 1 and len(row_dims) <= 1 and not pane_dims:
            addressing = (
                list(dict.fromkeys([*col_dims, *row_dims]))
                if key == "panecolumnsthenrows"
                else list(dict.fromkeys([*row_dims, *col_dims]))
            )
            return [], addressing
        raise ValueError(f"INDEX() pane ordering {ordering_type!r} requires multi-partition semantics")
    if key == "cell":
        return all_dims, []
    if key == "field":
        raw_fields: list[str] = []
        for attr_key in ("addressing_fields", "order_fields"):
            items = tc_spec.get(attr_key)
            if isinstance(items, list) and items:
                raw_fields = [str(item) for item in items if str(item).strip()]
                break
        if not raw_fields:
            single = str(tc_spec.get("ordering_field") or "").strip()
            if single:
                raw_fields = [single]
        if not raw_fields:
            raise ValueError("INDEX() Field compute-using has no addressing fields")
        addressing = []
        for raw_field in raw_fields:
            logical = _logical_field_name(raw_field)
            resolved = field_names.get(logical, logical)
            if resolved not in all_set:
                raise ValueError(
                    f"INDEX() addressing field {raw_field!r} is absent from worksheet view dimensions"
                )
            if resolved not in addressing:
                addressing.append(resolved)
        partitioning = [d for d in all_dims if d not in set(addressing)]
        return partitioning, addressing
    raise ValueError(f"Unsupported INDEX() ordering-type {ordering_type!r}")


def _worksheet_sort(
    sorts: object,
    query: QuerySpec,
    field_names: Mapping[str, str],
    measures: set[str],
    metrics: Mapping[str, Metric],
) -> SortKey | None:
    if not isinstance(sorts, list) or len(sorts) != 1 or not isinstance(sorts[0], Mapping):
        return None
    if query.sort_by or len(query.group_by) != 1 or query.group_by[0].kind != "field_ref":
        return None
    sort = sorts[0]
    direction = str(sort.get("direction") or "").strip().lower()
    if direction not in ("asc", "desc"):
        return None
    column = str(sort.get("column") or "").strip()
    using = str(sort.get("using") or "").strip()
    if any(
        "].[" in ref and ref.rsplit("].[", 1)[0].strip("[]") != query.from_datasource
        for ref in (column, using)
    ):
        return None
    dimension = query.group_by[0]
    logical = _logical_field_name(column)
    if column and field_names.get(logical, logical) != dimension.name:
        return None
    kind = sort.get("kind")
    if kind == "alphabetic" and column and not using:
        return SortKey(expression=dimension, direction=direction)
    if kind not in ("shelf", "computed", "sort") or not using:
        return None
    pill = using.rsplit("].[", 1)[-1].strip("[]")
    match = _BARE_TABLEAU_FIELD.fullmatch(pill)
    aggregate = _SORT_AGG_PREFIX.get(match[1].lower()) if match else None
    logical = _logical_field_name(using)
    name = _resolve_measure_name(field_names.get(logical, logical), measures, query.from_datasource)
    if not name or not aggregate:
        return None
    body = metrics[name].expression
    if body.kind != "agg" or body.name != aggregate:
        return None
    for item in query.select:
        if item.expression.kind == "measure_ref" and item.expression.name == name:
            return SortKey(expression=item.expression, direction=direction)
    return None


def _resolve_sort_target_expression(
    raw_using: str,
    datasource: str,
    field_names: Mapping[str, str],
    supported_measures: set[str],
    calculated_fields: set[str],
    param_names: set[str],
    metrics: Mapping[str, Metric],
    projected: Mapping[Expression, SelectItem],
) -> Expression | None:
    logical = _logical_field_name(raw_using)
    resolved = field_names.get(logical, logical)
    ref = _neutral_ref(resolved, supported_measures, calculated_fields, param_names, datasource)
    tail = raw_using.rsplit("].[", 1)[-1].strip("[]")
    match = _BARE_TABLEAU_FIELD.fullmatch(tail)
    prefix = match.group(1).lower() if match else ""
    explicit_agg = _SORT_AGG_PREFIX.get(prefix)
    operation = _BINDING_OPERATIONS.get(prefix)
    kind, name = ref.split(":", 1)
    if kind == "measure" and name in metrics:
        base_expr = binding_expression(Expression(kind="measure_ref", name=name), operation, metrics)
        if base_expr in projected:
            return base_expr
        direct_measure = Expression(kind="measure_ref", name=name)
        if direct_measure in projected:
            metric_expr = metrics[name].expression
            if explicit_agg is None or (
                metric_expr.kind == "agg" and metric_expr.name == explicit_agg
            ):
                return direct_measure
    if explicit_agg is not None:
        agg_expr = Expression(
            kind="agg",
            name=explicit_agg,
            children=(Expression(kind="field_ref", name=resolved),),
        )
        if agg_expr in projected:
            return agg_expr
        for expr in projected:
            if expr.kind == "measure_ref" and expr.name in metrics:
                metric_body = metrics[expr.name].expression
                if metric_body == agg_expr:
                    return expr
    field_expr = Expression(kind="field_ref", name=resolved)
    if field_expr in projected:
        return field_expr
    return None


def _resolve_index_sort_keys(
    worksheet: SourceNode,
    tc_spec: Mapping[str, Any],
    addressing: list[str],
    dim_expressions: Mapping[str, Expression],
    datasource: str,
    field_names: Mapping[str, str],
    supported_measures: set[str],
    calculated_fields: set[str],
    param_names: set[str],
    metrics: Mapping[str, Metric],
    select: list[SelectItem],
) -> tuple[SortKey, ...]:
    projected = {item.expression: item for item in select}
    raw_sorts = worksheet.attributes.get("sorts", [])
    sorts_by_dim: dict[str, list[Mapping[str, Any]]] = {}
    if isinstance(raw_sorts, list):
        for sort_entry in raw_sorts:
            if not isinstance(sort_entry, Mapping):
                continue
            col_raw = str(sort_entry.get("column") or "").strip()
            if not col_raw:
                continue
            logical = _logical_field_name(col_raw)
            resolved = field_names.get(logical, logical)
            sorts_by_dim.setdefault(resolved, []).append(sort_entry)

    keys: list[SortKey] = []

    def append_key(expr: Expression, direction: Literal["asc", "desc"]) -> None:
        if expr not in projected:
            raise ValueError(
                f"INDEX() sort expression {expr.name!r} is not projected in worksheet query"
            )
        if all(existing.expression != expr for existing in keys):
            keys.append(SortKey(expression=expr, direction=direction))

    tc_sort_field = str(tc_spec.get("sort_field") or "").strip()
    if tc_sort_field:
        tc_sort_order = str(tc_spec.get("sort_order") or "asc").strip().casefold()
        tc_dir: Literal["asc", "desc"] = "desc" if tc_sort_order.startswith("desc") else "asc"
        target_expr = _resolve_sort_target_expression(
            tc_sort_field,
            datasource,
            field_names,
            supported_measures,
            calculated_fields,
            param_names,
            metrics,
            projected,
        )
        if target_expr is None:
            raise ValueError(
                f"INDEX() custom sort field {tc_sort_field!r} cannot be resolved in worksheet query"
            )
        append_key(target_expr, tc_dir)
        for dim in addressing:
            append_key(dim_expressions[dim], "asc")
        return tuple(keys)

    for dim in addressing:
        dim_expr = dim_expressions[dim]
        dim_sorts = sorts_by_dim.get(dim, [])
        if not dim_sorts:
            append_key(dim_expr, "asc")
            continue
        for sort_entry in dim_sorts:
            kind = str(sort_entry.get("kind") or "").strip()
            if kind not in {"computed", "shelf", "alphabetic", "sort"}:
                raise ValueError(
                    f"INDEX() addressing dimension {dim!r} uses unsupported sort kind {kind!r}"
                )
            raw_dir = str(sort_entry.get("direction") or "asc").strip().casefold()
            direction: Literal["asc", "desc"] = "desc" if raw_dir == "desc" else "asc"
            using = str(sort_entry.get("using") or "").strip()
            if using:
                target_expr = _resolve_sort_target_expression(
                    using,
                    datasource,
                    field_names,
                    supported_measures,
                    calculated_fields,
                    param_names,
                    metrics,
                    projected,
                )
                if target_expr is None:
                    raise ValueError(
                        f"INDEX() sort measure {using!r} for dimension {dim!r} is not projected"
                    )
                append_key(target_expr, direction)
                append_key(dim_expr, "asc")
            else:
                append_key(dim_expr, direction)
    return tuple(keys)


def _strip_resolved_index_filters(
    source_ast: SourceAST,
    strip_ids: set[str],
    clauses: Mapping[str, _ResolvedIndexClause],
) -> SourceAST:
    if not strip_ids:
        return source_ast

    def rewrite(node: SourceNode) -> SourceNode:
        if node.node_id in strip_ids:
            cleaned = {
                key: value
                for key, value in node.attributes.items()
                if key not in _INDEX_FILTER_STRIP_KEYS
            }
            return replace(node, attributes=cleaned)
        if node.origin_tag == "worksheet" and node.name in clauses and clauses[node.name].sort_by:
            node = replace(node, attributes={k: v for k, v in node.attributes.items() if k != "sorts"})
        if not node.children:
            return node
        new_children = tuple(rewrite(child) for child in node.children)
        if all(new is old for new, old in zip(new_children, node.children, strict=True)):
            return node
        return replace(node, children=new_children)

    return replace(source_ast, root=rewrite(source_ast.root))


def _resolve_index_filters(
    source_ast: SourceAST,
    view: _ASTView,
    semantic_model: SemanticModel,
) -> tuple[SourceAST, _ASTView, dict[str, _ResolvedIndexClause]]:
    if not view.filters or not any(
        "index" in str(calc.attributes.get("formula", "")).lower() for calc in view.calculations
    ):
        return source_ast, view, {}
    lookups, _ = _field_metadata_by_datasource(view)
    indexed, direct_index, calc_nodes = _indexed_calculations_by_datasource(view, lookups)
    if not any(indexed.values()):
        return source_ast, view, {}

    sources = [ds for ds in view.datasources if ds.name != "Parameters"]
    default_datasource = sources[0].name if len(sources) == 1 else None

    for ds in sources:
        for node in ds.children:
            if node.kind is not NodeKind.FILTER:
                continue
            if _match_index_filter_target(node, ds.name, {}, lookups, indexed) is not None:
                raise ValueError(
                    f"Tableau datasource filter {node.name!r} on {ds.name!r} uses INDEX(), "
                    "which requires worksheet partition and order."
                )

    param_lookup, _ = _unique_parameter_metadata(view)
    param_defaults = {
        parameter.name: parameter.default_value
        for parameter in semantic_model.parameters
        if not parameter.is_set
    }
    metrics = {metric.name: metric for metric in semantic_model.metrics}
    supported_measures = set(metrics)
    calculated_fields = {
        field.name
        for entity in semantic_model.entities
        for field in entity.fields
        if field.expression is not None
    }
    param_names = {p.name.strip("[]") for p in view.parameters}

    resolved_by_worksheet: dict[str, _ResolvedIndexClause] = {}
    strip_filter_ids: set[str] = set()

    for worksheet in view.worksheets:
        owner = _worksheet_datasource(worksheet.attributes, default_datasource)
        instance_map = _worksheet_instance_map(worksheet, lookups)
        ws_filters = [child for child in worksheet.children if child.kind is NodeKind.FILTER]
        matched_filters: list[tuple[SourceNode, str, str, list[Mapping[str, Any]]]] = []
        non_index_filters: list[SourceNode] = []
        for flt in ws_filters:
            match = _match_index_filter_target(flt, owner, instance_map, lookups, indexed)
            if match is None:
                non_index_filters.append(flt)
            else:
                matched_filters.append((flt, match[0], match[1], match[2]))
        if not matched_filters:
            continue
        if not owner:
            raise ValueError(
                f"Tableau worksheet {worksheet.name!r} has an INDEX() filter without a unique datasource"
            )
        field_names = lookups.get(owner, {})
        projections: dict[str, tuple[str, str | None]] = {}
        roles = _bindings(
            worksheet.attributes,
            field_names,
            supported_measures,
            calculated_fields,
            param_names,
            non_index_filters,
            owner,
            projections,
            forecast_enabled=_enabled_forecast(worksheet) is not None,
        )
        base_query = _visual_query(
            owner, roles, field_names, metrics, projections, non_index_filters
        )
        col_dims, row_dims, pane_dims, dim_expressions = _worksheet_dimension_shelves(
            worksheet,
            field_names,
            supported_measures,
            calculated_fields,
            param_names,
            owner,
            metrics,
            projections,
        )

        combined_slice: _IndexSlice | None = None
        combined_sort: tuple[SortKey, ...] | None = None

        for flt, candidate_ds, target_calc, ws_tcs in matched_filters:
            if candidate_ds != owner:
                raise ValueError(
                    f"Tableau filter {flt.name!r} on {worksheet.name!r} uses INDEX() "
                    "from a different datasource, which cannot be partitioned or ordered."
                )
            op, targets = _extract_index_filter_predicate(flt)
            inlined_expr, used_direct = _inline_index_expression(
                target_calc,
                owner,
                calc_nodes,
                field_names,
                direct_index.get(owner, set()),
                param_defaults,
                param_lookup,
            )
            index_slice = _solve_index_slice(inlined_expr, op, targets)
            tc_spec = _select_table_calc_spec(
                ws_tcs, used_direct, calc_nodes, owner, field_names
            )
            partitioning, addressing = _resolve_index_addressing(
                tc_spec, col_dims, row_dims, pane_dims, field_names
            )

            if index_slice.empty:
                effective_slice = index_slice
                sort_keys: tuple[SortKey, ...] = ()
            elif index_slice.all_marks:
                effective_slice = index_slice
                sort_keys = ()
            elif not addressing:
                includes_one = index_slice.lo <= 1 and (
                    index_slice.hi is None or index_slice.hi >= 1
                )
                effective_slice = (
                    _IndexSlice(all_marks=True)
                    if includes_one
                    else _IndexSlice(empty=True, lo=1, hi=0)
                )
                sort_keys = ()
            else:
                if partitioning:
                    raise ValueError(
                        f"Tableau filter {flt.name!r} on {worksheet.name!r} uses INDEX() "
                        "across multiple partitions, which requires per-partition mark ordering."
                    )
                if base_query is None:
                    raise ValueError(
                        f"Tableau filter {flt.name!r} on {worksheet.name!r} uses INDEX() "
                        "on a worksheet without an executable query."
                    )
                sort_keys = _resolve_index_sort_keys(
                    worksheet,
                    tc_spec,
                    addressing,
                    dim_expressions,
                    owner,
                    field_names,
                    supported_measures,
                    calculated_fields,
                    param_names,
                    metrics,
                    base_query.select,
                )
                effective_slice = index_slice

            if combined_slice is None:
                combined_slice = effective_slice
                combined_sort = sort_keys
            else:
                if (
                    sort_keys
                    and combined_sort
                    and sort_keys != combined_sort
                    and not effective_slice.empty
                    and not effective_slice.all_marks
                    and not combined_slice.empty
                    and not combined_slice.all_marks
                ):
                    raise ValueError(
                        f"Worksheet {worksheet.name!r} combines INDEX() filters with different mark orders"
                    )
                combined_slice = _intersect_index_slices(combined_slice, effective_slice)
                if not combined_sort and sort_keys:
                    combined_sort = sort_keys
            strip_filter_ids.add(flt.node_id)

        assert combined_slice is not None
        if combined_slice.empty:
            resolved_by_worksheet[worksheet.name] = _ResolvedIndexClause(
                sort_by=combined_sort or (), offset=None, limit=0
            )
        elif not combined_slice.all_marks:
            offset = combined_slice.lo - 1 if combined_slice.lo > 1 else None
            limit = (
                None if combined_slice.hi is None else combined_slice.hi - combined_slice.lo + 1
            )
            resolved_by_worksheet[worksheet.name] = _ResolvedIndexClause(
                sort_by=combined_sort or (), offset=offset, limit=limit
            )

    normalized_ast = _strip_resolved_index_filters(source_ast, strip_filter_ids, resolved_by_worksheet)
    normalized_view = _build_view(normalized_ast) if strip_filter_ids else view
    return normalized_ast, normalized_view, resolved_by_worksheet


def _visual_worksheet_owners(view: _ASTView) -> dict[str, str]:
    worksheets_by_name = {ws.name: ws for ws in view.worksheets}

    def worksheet_zone(zone: SourceNode) -> bool:
        if zone.kind is not NodeKind.LAYOUT_ZONE:
            return False
        kind = str(zone.attributes.get("type-v2") or zone.attributes.get("type") or "").lower()
        name = str(zone.attributes.get("name") or zone.name or "")
        return kind == "worksheet" or (not kind and name in worksheets_by_name)

    owners: dict[str, str] = {}
    placed: set[str] = set()
    for db in view.dashboards:
        visual_name_counts: dict[str, int] = {}
        for zone in walk_source_node(db):
            if not worksheet_zone(zone):
                continue
            ws_ref = str(zone.attributes.get("name") or zone.name or "")
            placed.add(ws_ref)
            base_visual_name = f"{db.name}::{ws_ref}"
            occurrence = visual_name_counts.get(base_visual_name, 0)
            visual_name_counts[base_visual_name] = occurrence + 1
            visual_name = (
                base_visual_name
                if occurrence == 0
                else f"{base_visual_name}::{zone.attributes.get('id', occurrence)}"
            )
            owners[visual_name] = ws_ref
    for worksheet in view.worksheets:
        if worksheet.name not in placed:
            owners[worksheet.name] = worksheet.name
    return owners


def _apply_index_clauses(
    compilation: SourceASTCompilation,
    view: _ASTView,
    clauses: Mapping[str, _ResolvedIndexClause],
) -> SourceASTCompilation:
    if not clauses:
        return compilation
    owners = _visual_worksheet_owners(view)
    plan = RenderPlan.from_dict(compilation.render_plan.body)
    updated_visuals: list[VisualSpec] = []
    changed = False
    for visual in plan.visuals:
        ws_name = owners.get(visual.name)
        clause = clauses.get(ws_name or "")
        if clause is None or visual.query is None:
            updated_visuals.append(visual)
            continue
        query = visual.query
        if clause.limit == 0:
            new_query = replace(query, limit=0, offset=None)
        else:
            if query.sort_by and clause.sort_by and list(query.sort_by) != list(clause.sort_by):
                raise ValueError(
                    f"Visual {visual.name!r} combines an INDEX() filter with a conflicting query sort"
                )
            if query.limit is not None and clause.offset:
                raise ValueError(
                    f"Visual {visual.name!r} combines an offset INDEX() filter with an existing row limit"
                )
            sort_by = list(clause.sort_by) if clause.sort_by else list(query.sort_by)
            if query.limit is None:
                limit = clause.limit
            elif clause.limit is None:
                limit = query.limit
            else:
                limit = min(query.limit, clause.limit)
            new_query = replace(query, sort_by=sort_by, offset=clause.offset, limit=limit)
        updated_visuals.append(replace(visual, query=new_query))
        changed = True
    if not changed:
        return compilation
    updated_plan = replace(plan, visuals=updated_visuals)
    return replace(
        compilation,
        render_plan=replace(compilation.render_plan, body=updated_plan.to_dict()),
    )


def _row_filter_targets(view: _ASTView) -> dict[str, dict[str, bool]]:
    sources = [ds.name for ds in view.datasources if ds.name != "Parameters"]
    default = sources[0] if len(sources) == 1 else None
    lookups, _ = _field_metadata_by_datasource(view)
    index_filter_ids = _index_filter_node_ids(view)
    targets: dict[str, dict[str, bool]] = {}
    for worksheet in view.worksheets:
        owner = _worksheet_datasource(worksheet.attributes, default)
        if not owner:
            continue
        lookup = lookups.get(owner, {})
        for node in worksheet.children:
            if (
                node.kind is not NodeKind.FILTER
                or node.node_id in index_filter_ids
                or not (node.attributes.get("values") or node.attributes.get("relative_date"))
            ):
                continue
            raw = node.name.strip()
            qualifier, _, tail = raw.rpartition("].[")
            token = tail.strip("[]").lstrip(":")
            logical = _logical_field_name(raw)
            name = lookup.get(logical, logical)
            allowed = targets.setdefault(owner.strip("[]"), {})
            selector = re.fullmatch(r"(?:none|usr):([^:]+):[noqu]k", token, re.IGNORECASE)
            allowed[name] = (
                allowed.get(name, True)
                and (not qualifier or qualifier.lstrip("[") == owner)
                and (token == logical or (selector is not None and selector[1] == logical))
            )
    return targets


def _row_filter_dependencies(
    entity: Entity,
    calculations: Mapping[str, SourceNode | None],
    targets: Mapping[str, bool],
    metrics: Mapping[str, Metric],
    metric_names: set[str],
) -> list[Field]:
    fields = {field.name: field for field in entity.fields}
    pending = [name for name in calculations if targets.get(name) and name not in fields]
    additions: dict[str, Field] = {}
    dependencies: dict[str, set[str]] = {}
    while pending:
        name = pending.pop()
        if name in dependencies:
            continue
        refs: set[str] = set()
        dependencies[name] = refs
        if name in fields:
            row = fields[name].expression
            if row is None:
                continue
        else:
            child = calculations.get(name)
            metric = metrics.get(_resolve_measure_name(name, metric_names, entity.name) or "")
            if not targets.get(name, True) or child is None or metric is None or metric.entity != entity.name:
                return []
            if metric.expression.kind != "agg" or len(metric.expression.children) != 1:
                return []
            source = _calculation_expression(child)
            if _has_aggregate(source):
                return []
            row = metric.expression.children[0]
            if any(node.kind == "measure_ref" for node in walk_expression(row)):
                row = source
            additions[name] = Field(name, metric.data_type, expression=row)
        for node in walk_expression(row):
            if node.kind in {"agg", "lod", "window", "measure_ref"}:
                return []
            if node.kind in {"field_ref", "lookup_map", "set_membership"}:
                refs.add(node.entity if node.kind == "set_membership" else node.name)
        pending.extend(refs)
    try:
        TopologicalSorter(dependencies).prepare()
    except CycleError:
        return []
    return [additions[name] for name in calculations if name in additions]


def _with_row_filter_fields(view: _ASTView, model: SemanticModel) -> SemanticModel:
    if not view.filters or not view.calculations or not model.metrics:
        return model
    targets = _row_filter_targets(view)
    if not targets:
        return model
    metrics = {metric.name: metric for metric in model.metrics}
    names = set(metrics)
    entities = {entity.name: entity for entity in model.entities}
    updated: dict[str, Entity] = {}
    for ds in view.datasources:
        owner = ds.name.strip("[]")
        entity = entities.get(owner)
        if entity is None or owner not in targets:
            continue
        calculations: dict[str, SourceNode | None] = {}
        for child in ds.children:
            if (
                child.kind is NodeKind.CALCULATION
                and str(child.attributes.get("role", "")).lower() == "measure"
            ):
                name = child.name.strip("[]")
                calculations[name] = child if name not in calculations else None
        additions = _row_filter_dependencies(entity, calculations, targets[owner], metrics, names)
        if additions:
            updated[owner] = replace(entity, fields=[*entity.fields, *additions])
    if not updated:
        return model
    return replace(model, entities=[updated.get(entity.name, entity) for entity in model.entities])


def _build_semantic_model(view: _ASTView, ast: SourceAST) -> SemanticModel:
    from core.compilers.rust_source_semantic import dispatch

    return _with_row_filter_fields(view, dispatch(view, ast, _build_semantic_model_python))


def _build_semantic_model_python(view: _ASTView, ast: SourceAST) -> SemanticModel:
    entities: list[Entity] = []
    metrics: list[Metric] = []
    parameters: list[Parameter] = []
    seen_metrics: set[tuple[str, str]] = set()
    used_metric_names: set[str] = set()
    metrics_by_entity: dict[str, dict[str, str]] = {}
    metric_source_names: dict[str, str] = {}
    seen_parameters: set[str] = set()
    field_types: dict[str, DataType] = {
        child.name.strip("[]"): _data_type(child.attributes.get("datatype"))
        for datasource in view.datasources
        for child in datasource.children
        if child.kind is NodeKind.FIELD
    }
    sets: dict[str, tuple[str, tuple[object, ...] | None, bool]] = {}
    for datasource in view.datasources:
        for child in datasource.children:
            if (
                child.kind is NodeKind.PARAMETER
                and child.origin_tag == "set"
                and not child.attributes.get("security_policy")
            ):
                is_dynamic = _set_is_dynamic(child)
                sets[child.name.strip("[]")] = (
                    _logical_field_name(str(child.attributes.get("set_target") or "")),
                    None if is_dynamic else tuple(child.attributes.get("default_members", ())),
                    is_dynamic,
                )
    for datasource in view.datasources:
        entity_name = datasource.name.strip("[]")
        fields: list[Field] = []
        for child in datasource.children:
            name = child.name.strip("[]")
            metric_key = (entity_name, name)
            if child.kind is NodeKind.FIELD:
                if name.lower().startswith("__tableau_internal_object_id__"):
                    continue
                fields.append(
                    Field(
                        name=name,
                        data_type=_data_type(child.attributes.get("datatype")),
                        source_column=name,
                    )
                )
                if (
                    str(child.attributes.get("role", "")).lower() == "measure"
                    and metric_key not in seen_metrics
                ):
                    export_name = _allocate_metric_name(entity_name, name, used_metric_names)
                    metrics.append(
                        Metric(
                            name=export_name,
                            expression=Expression(
                                kind="agg",
                                name=_default_aggregation(child.attributes),
                                children=(Expression(kind="field_ref", name=name),),
                            ),
                            entity=entity_name,
                            data_type=_data_type(child.attributes.get("datatype")),
                        )
                    )
                    seen_metrics.add(metric_key)
                    used_metric_names.add(export_name)
                    metrics_by_entity.setdefault(entity_name, {})[name] = export_name
                    metric_source_names[export_name] = name
            elif child.kind is NodeKind.CALCULATION and metric_key not in seen_metrics:
                formula = str(child.attributes.get("formula") or "")
                if formula and _classify_formula(formula)[0] is Support.UNSUPPORTED:
                    continue
                try:
                    expression = _calculation_expression(child)
                    expression = _resolve_set_refs(expression, sets)
                except Exception as exc:
                    raise RuntimeError(
                        f"calculation {name!r} is supported but failed to compile: {exc}"
                    ) from exc
                if str(child.attributes.get("role", "")).lower() == "dimension":
                    fields.append(
                        Field(
                            name=name,
                            data_type=_data_type(child.attributes.get("datatype")),
                            expression=expression,
                        )
                    )
                else:
                    if not _has_aggregate(expression):
                        expression = Expression(
                            kind="agg",
                            name=_default_aggregation(child.attributes),
                            children=(expression,),
                        )
                    export_name = _allocate_metric_name(entity_name, name, used_metric_names)
                    metrics.append(
                        Metric(
                            name=export_name,
                            expression=expression,
                            entity=entity_name,
                            data_type=_data_type(child.attributes.get("datatype")),
                        )
                    )
                    seen_metrics.add(metric_key)
                    used_metric_names.add(export_name)
                    metrics_by_entity.setdefault(entity_name, {})[name] = export_name
                    metric_source_names[export_name] = name
            elif child.kind is NodeKind.PARAMETER:
                if child.attributes.get("security_policy"):
                    continue
                if name in seen_parameters:
                    continue
                is_set = child.origin_tag == "set"
                if is_set:
                    set_info = sets.get(name)
                    set_target = set_info[0] if set_info else ""
                    set_members = set_info[1] if set_info else ()
                    set_dynamic = set_info[2] if set_info else False
                    parameters.append(
                        Parameter(
                            name=name,
                            data_type=field_types.get(set_target, DataType.UNKNOWN),
                            is_set=True,
                            default_value=(None if set_dynamic else tuple(set_members)),
                        )
                    )
                else:
                    parameters.append(
                        Parameter(
                            name=name,
                            data_type=_data_type(child.attributes.get("datatype")),
                            default_value=_parameter_default(child.attributes.get("value")),
                        )
                    )
                seen_parameters.add(name)
        if fields or any(child.kind is NodeKind.CALCULATION for child in datasource.children):
            entities.append(Entity(name=entity_name, fields=fields))
    metric_names = {metric.name for metric in metrics}
    metrics = [
        replace(
            metric,
            expression=_resolve_semantic_refs(
                metric.expression,
                metric_names,
                current_metric=metric.name,
                current_source=metric_source_names.get(metric.name, ""),
                entity_metrics=metrics_by_entity.get(metric.entity),
            ),
        )
        for metric in metrics
    ]
    entities = [
        replace(
            entity,
            fields=[
                replace(
                    model_field,
                    expression=(
                        _resolve_semantic_refs(
                            model_field.expression,
                            metric_names,
                            entity_metrics=metrics_by_entity.get(entity.name),
                        )
                        if model_field.expression is not None
                        else None
                    ),
                )
                for model_field in entity.fields
            ],
        )
        for entity in entities
    ]
    field_types_by_entity = {
        entity.name: {field.name: field.data_type for field in entity.fields}
        for entity in entities
    }
    by_name: dict[str, set[DataType]] = {}
    for entity in entities:
        for model_field in entity.fields:
            by_name.setdefault(model_field.name, set()).add(model_field.data_type)
    field_types_by_name = {name: frozenset(types) for name, types in by_name.items()}
    parameter_types = {parameter.name: parameter.data_type for parameter in parameters}
    metric_types = {metric.name: metric.data_type for metric in metrics}
    metrics = [
        replace(
            metric,
            expression=_annotate_expression_types(
                metric.expression,
                field_types_by_entity=field_types_by_entity,
                field_types_by_name=field_types_by_name,
                parameter_types=parameter_types,
                metric_types=metric_types,
            ),
        )
        for metric in metrics
    ]
    entities = [
        replace(
            entity,
            fields=[
                replace(
                    model_field,
                    expression=(
                        _annotate_expression_types(
                            model_field.expression,
                            field_types_by_entity=field_types_by_entity,
                            field_types_by_name=field_types_by_name,
                            parameter_types=parameter_types,
                            metric_types=metric_types,
                        )
                        if model_field.expression is not None
                        else None
                    ),
                )
                for model_field in entity.fields
            ],
        )
        for entity in entities
    ]
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name=ast.root.name or "tableau_model",
        entities=entities,
        metrics=metrics,
        parameters=parameters,
        description="Compiled directly from Tableau SourceAST.",
    )


def _materialize_control_query(visual: VisualSpec, datasource: str) -> VisualSpec:
    reference = visual.data_roles.get("filter_target", "")
    if not reference.startswith("field:"):
        return visual
    name = reference.split(":", 1)[1]
    expression = Expression(kind="field_ref", name=name)
    return replace(
        visual,
        query=QuerySpec(
            from_datasource=datasource,
            select=[SelectItem(expression=expression, alias=name)],
            group_by=[expression],
        ),
    )


def _controls(
    db: SourceNode,
    db_name: str,
    sheet_visual_names: list[str],
    measures: set[str],
    calculated_fields: set[str],
    parameters: set[str],
    normalized_layout: bool,
    empty_set_fields: set[str],
    empty_set_parameters: set[str],
    parameter_display_names: Mapping[str, str] | None = None,
    *,
    view: _ASTView | None = None,
    page_datasources: set[str] | None = None,
) -> tuple[list[VisualSpec], list[InteractionSpec], list[FilterCondition]]:
    visuals: list[VisualSpec] = []
    interactions: list[InteractionSpec] = []
    conditions: list[FilterCondition] = []
    controls = (view.dashboard_with_controls(db) if view else db).attributes.get("controls", [])
    if not isinstance(controls, list):
        return visuals, interactions, conditions
    field_names_by_datasource = _field_metadata_by_datasource(view)[0] if view is not None else {}

    for index, raw in enumerate(controls):
        if not isinstance(raw, Mapping):
            continue
        control_id = f"{db_name}::control_{index}"
        field_name = str(raw.get("field") or raw.get("parameter") or "").strip()
        control_datasource = ""
        if view is not None and raw.get("field"):
            control_datasource = _datasource_for_reference(view, raw.get("datasource"))
            if not control_datasource and field_name:
                owners = [
                    datasource
                    for datasource, lookup in field_names_by_datasource.items()
                    if field_name in lookup or _logical_field_name(field_name) in lookup
                ]
                if len(owners) == 1:
                    control_datasource = owners[0]
            if not control_datasource and page_datasources and len(page_datasources) == 1:
                control_datasource = next(iter(page_datasources))
            if control_datasource:
                field_name = field_names_by_datasource.get(control_datasource, {}).get(
                    field_name, field_name
                )
        ref = (
            _neutral_ref(
                _logical_field_name(field_name),
                measures,
                calculated_fields,
                parameters,
                control_datasource or None,
            )
            if field_name
            else ""
        )
        layout = raw.get("layout")
        geometry = (
            _geometry(layout, normalized=normalized_layout) if isinstance(layout, Mapping) else {}
        )
        geometry.setdefault("layout_mode", "tiled")
        title = _display_title(raw.get("title") or raw.get("type") or "", field_name)
        authored_title = str(raw.get("title") or "").strip()
        parameter_title = (parameter_display_names or {}).get(field_name, "")
        if parameter_title and (not authored_title or _logical_field_name(authored_title) == field_name):
            title = parameter_title
        roles = {"filter_target": ref} if ref else {}
        if raw.get("set_parameter") in parameters:
            roles["value"] = f"parameter:{raw['set_parameter']}"
        visual = VisualSpec(
            name=control_id,
            kind="slicer",
            page=db_name,
            title=title,
            data_roles=roles,
            geometry=geometry,
            liveness_policy=_control_liveness_policy(
                ref, empty_set_fields, empty_set_parameters
            ),
        )
        if control_datasource:
            visual = _materialize_control_query(visual, control_datasource)
        visuals.append(visual)
        raw_values = raw.get("values")
        if isinstance(raw_values, list):
            control_values = tuple(v for v in raw_values if v is not None)
        else:
            control_values = ()
        for target in sheet_visual_names:
            interactions.append(
                InteractionSpec(
                    name=f"{control_id}->{target}",
                    source=control_id,
                    target=target,
                    kind="filter",
                    data_role=ref,
                    values=control_values,
                )
            )
        all_sentinels = {"all", "(all)", "%all%", "*"}
        condition_values = (
            ()
            if len(control_values) == 1
            and isinstance(control_values[0], str)
            and control_values[0].strip().casefold() in all_sentinels
            else control_values
        )
        condition_operator = (
            FilterOperator.IN if len(condition_values) > 1 else FilterOperator.EQUALS
        )
        conditions.append(
            FilterCondition(
                filter_id=control_id,
                name=title,
                target_field=field_name or control_id,
                operator=condition_operator,
                values=condition_values,
                scope=FilterScope.PAGE,
                target_visual_ids=tuple(sheet_visual_names),
                is_interactive_slicer=True,
            )
        )
    return visuals, interactions, conditions


def _to_visual_geometry(geometry: Mapping[str, Any]) -> VisualGeometry:
    mode_raw = geometry.get("layout_mode", "tiled")
    try:
        layout_mode = ContainerKind(mode_raw)
    except ValueError:
        layout_mode = ContainerKind.TILED
    return VisualGeometry(
        x=float(geometry.get("x", 0.0)),
        y=float(geometry.get("y", 0.0)),
        width=float(geometry.get("width", 0.0)),
        height=float(geometry.get("height", 0.0)),
        z_index=int(geometry.get("z_index", 0)),
        layout_mode=layout_mode,
    )


def _to_presentation_visual(
    visual: VisualSpec, display_names: Mapping[str, str] | None = None,
    projections: Mapping[str, tuple[str, str | None]] | None = None,
) -> VisualPresentation:
    intent_str = _KIND_TO_INTENT.get(visual.kind, "custom_visual")
    intent = VisualIntentKind(intent_str)
    bindings: list[DataBinding] = []
    for idx, (role, ref) in enumerate(visual.data_roles.items()):
        role_family = re.sub(r"_\d+$", "", role)
        if visual.kind == "table" and role_family == "detail":
            role_family = "row"
        field_role_str = _ROLE_TO_FIELD_ROLE.get(role_family)
        if field_role_str is None:
            continue
        field_name, aggregation = (projections or {}).get(ref, (ref.partition(":")[2], None))
        bindings.append(
            DataBinding(
                binding_id=f"{visual.name}::{role}_{idx}",
                field_name=field_name,
                aggregation=aggregation,
                role=FieldRole(field_role_str),
                display_name=(display_names or {}).get(field_name) or field_name,
            )
        )
    return VisualPresentation(
        visual_id=visual.name,
        intent=intent,
        title=visual.title,
        geometry=_to_visual_geometry(visual.geometry),
        bindings=tuple(bindings),
    )


def _qualified_pages(
    pages: list[PagePresentation], visuals: list[VisualSpec], model: SemanticModel,
) -> tuple[PagePresentation, ...]:
    owners: dict[str, set[str]] = {}
    for entity in model.entities:
        for item in entity.fields:
            owners.setdefault(item.name, set()).add(entity.name)
    ambiguous = {key: names for key, names in owners.items() if len(names) > 1}
    if not ambiguous and not any(v.query and v.query.sort_by and v.query.limit is None for v in visuals):
        return tuple(pages)
    specs = {visual.name: visual for visual in visuals}

    def qualify(visual: VisualPresentation) -> VisualPresentation:
        spec = specs[visual.visual_id]
        if spec.query is None:
            return visual
        datasource = spec.query.from_datasource
        sort = spec.query.sort_by[0] if spec.query.sort_by and spec.query.limit is None else None
        bindings = []
        for binding in visual.bindings:
            name = binding.field_name
            if sort and sort.expression.name == name and binding.aggregation is None:
                binding = replace(binding, sort_order=sort.direction)
                sort = None
            if datasource in ambiguous.get(name, ()) and f"field:{name}" in spec.data_roles.values():
                binding = replace(binding, field_name=f"{datasource}.{name}")
            bindings.append(binding)
        return replace(visual, bindings=tuple(bindings))

    return tuple(replace(page, visuals=tuple(map(qualify, page.visuals))) for page in pages)


def _cross_filters(
    db: SourceNode,
    actions: list[SourceNode],
    visual_names: list[str],
) -> list[CrossFilterRule]:
    rules: list[CrossFilterRule] = []
    for idx, action in enumerate(actions):
        source_dashboard = str(action.attributes.get("source_dashboard") or "")
        source_worksheet = str(action.attributes.get("source_worksheet") or "")
        if (source_dashboard and source_dashboard != db.name) or not source_worksheet:
            continue
        if action.attributes.get("target_url"):
            continue
        source_prefix = f"{db.name}::{source_worksheet}"
        source_visuals = [
            name
            for name in visual_names
            if name == source_prefix or name.startswith(f"{source_prefix}::")
        ]
        if not source_visuals:
            continue
        command = str(action.attributes.get("command") or "")
        action_type = str(action.attributes.get("type") or "")
        behavior = (
            CrossFilterBehavior.FILTER
            if command == "tsc:tsl-filter" or action_type == "filter"
            else CrossFilterBehavior.HIGHLIGHT
        )
        for source_visual in source_visuals:
            rules.append(
                CrossFilterRule(
                    rule_id=f"{db.name}::action_{idx}_{action.name}",
                    source_visual_id=source_visual,
                    target_visual_ids=tuple(name for name in visual_names if name != source_visual),
                    behavior=behavior,
                )
            )
    return rules


def _empty_set_parameters(model: SemanticModel) -> set[str]:
    return {
        parameter.name
        for parameter in model.parameters
        if parameter.is_set
        and parameter.default_value is not None
        and not parameter.default_value
    }


def _empty_set_calculations(model: SemanticModel) -> set[str]:
    empty_sets = _empty_set_parameters(model)
    return {
        model_field.name
        for entity in model.entities
        for model_field in entity.fields
        if model_field.expression is not None
        and any(
            node.kind == "set_membership" and node.name in empty_sets
            for node in walk_expression(model_field.expression)
        )
    }


def _visual_liveness_policy(
    kind: str,
    geometry: Mapping[str, Any],
    filters: list[SourceNode],
    empty_set_calculations: set[str],
) -> str:
    if kind == "text_box" or (kind == "table" and float(geometry.get("height", 48)) < 48):
        return "decorative"
    if any(
        _logical_field_name(filter_node.name) in empty_set_calculations for filter_node in filters
    ):
        return "allows_empty_state"
    return "requires_marks"


def _control_liveness_policy(
    ref: str,
    empty_set_fields: set[str],
    empty_set_parameters: set[str],
) -> str:
    kind, _, name = ref.partition(":")
    if kind == "parameter" and name in empty_set_parameters:
        return "allows_empty_state"
    if kind == "field" and name in empty_set_fields:
        return "allows_empty_state"
    return "requires_marks"


def _compile_post_semantic_python(
    source_ast: SourceAST,
    view: _ASTView,
    semantic_model: SemanticModel,
    *,
    origin: str,
    destination_name: str,
) -> SourceASTCompilation:
    metrics = {metric.name: metric for metric in semantic_model.metrics}
    supported_measures = set(metrics)
    capability_report = _build_semantic_ir(view, source_ast, supported_measures)
    empty_set_calculations = _empty_set_calculations(semantic_model)
    empty_set_parameters = _empty_set_parameters(semantic_model)
    field_lookups, field_display_names = _field_metadata_by_datasource(view)
    _, parameter_display_names = _unique_parameter_metadata(view)
    parameter_display_values = _parameter_display_values(view)
    calculated_fields = {
        field.name
        for entity in semantic_model.entities
        for field in entity.fields
        if field.expression is not None
    }
    param_names = {p.name.strip("[]") for p in view.parameters}
    data_sources = [ds.name for ds in view.datasources if ds.name != "Parameters"]
    default_datasource = data_sources[0] if len(data_sources) == 1 else None
    field_formats = _field_formats(view, metrics)

    def format_string(
        attrs: Mapping[str, Any],
        kind: str,
        roles: Mapping[str, str],
        projections: Mapping[str, tuple[str, str | None]],
    ) -> str | None:
        datasource = _worksheet_datasource(attrs, default_datasource)
        return _visual_format_string(
            kind, roles, projections, field_formats.get(datasource or "", {}), metrics
        )

    def worksheet_query(
        worksheet: SourceNode | None,
        filters: list[SourceNode],
        projections: dict[str, tuple[str, str | None]],
    ) -> tuple[dict[str, str], QuerySpec | None]:
        attrs = worksheet.attributes if worksheet else {}
        datasource = _worksheet_datasource(attrs, default_datasource)
        field_names = field_lookups.get(datasource or "", {})
        roles = _bindings(
            attrs,
            field_names,
            supported_measures,
            calculated_fields,
            param_names,
            filters,
            datasource,
            projections,
            forecast_enabled=_enabled_forecast(worksheet) is not None,
        )
        query = _visual_query(datasource, roles, field_names, metrics, projections, filters)
        if query is not None and attrs.get("sorts"):
            sort = _worksheet_sort(attrs["sorts"], query, field_names, supported_measures, metrics)
            if sort is not None:
                query = replace(query, sort_by=[sort])
        return roles, query

    def display_names_for(visual: VisualSpec) -> Mapping[str, str]:
        datasource = (
            visual.query.from_datasource if visual.query is not None else default_datasource
        )
        return field_display_names.get(datasource or "", {})

    worksheets_by_name = {ws.name: ws for ws in view.worksheets}

    def worksheet_zone(zone: SourceNode) -> bool:
        if zone.kind is not NodeKind.LAYOUT_ZONE:
            return False
        kind = str(zone.attributes.get("type-v2") or zone.attributes.get("type") or "").lower()
        name = str(zone.attributes.get("name") or zone.name or "")
        return kind == "worksheet" or (not kind and name in worksheets_by_name)

    placed_worksheets = {
        str(zone.attributes.get("name") or zone.name or "")
        for db in view.dashboards
        for zone in walk_source_node(db)
        if worksheet_zone(zone)
    }

    visuals: list[VisualSpec] = []
    interactions: list[InteractionSpec] = []
    presentation_pages: list[PagePresentation] = []
    interaction_pages: list[PageInteractionSpec] = []
    declared_drill_paths = _declared_drill_paths(view)

    for db in view.dashboards:
        db_name = db.name
        sheet_visual_names: list[str] = []
        page_visuals: list[VisualPresentation] = []

        worksheet_zones = [z for z in walk_source_node(db) if worksheet_zone(z)]
        normalized_layout = any(
            max(
                abs(float(z.attributes.get("x", 0) or 0)),
                abs(float(z.attributes.get("y", 0) or 0)),
                abs(float(z.attributes.get("w", z.attributes.get("width", 0)) or 0)),
                abs(float(z.attributes.get("h", z.attributes.get("height", 0)) or 0)),
            )
            > 5000
            for z in walk_source_node(db)
            if z.kind is NodeKind.LAYOUT_ZONE
        )
        visual_name_counts: dict[str, int] = {}
        page_datasources: set[str] = set()
        for zone in worksheet_zones:
            ws_ref = str(zone.attributes.get("name") or zone.name or "")
            ws_node = worksheets_by_name.get(ws_ref)
            attrs = ws_node.attributes if ws_node is not None else {}
            mark = _mark_type(ws_node) if ws_node is not None else ""
            base_visual_name = f"{db_name}::{ws_ref}"
            occurrence = visual_name_counts.get(base_visual_name, 0)
            visual_name_counts[base_visual_name] = occurrence + 1
            visual_name = (
                base_visual_name
                if occurrence == 0
                else f"{base_visual_name}::{zone.attributes.get('id', occurrence)}"
            )
            sheet_visual_names.append(visual_name)
            worksheet_filters = [
                child
                for child in (ws_node.children if ws_node else ())
                if child.kind is NodeKind.FILTER
            ]
            projections: dict[str, tuple[str, str | None]] = {}
            roles, query = worksheet_query(ws_node, worksheet_filters, projections)
            forecast = _forecast_spec(ws_node, roles)
            kind = "line" if forecast is not None else _visual_kind(mark, attrs, roles)
            geometry = _geometry(zone.attributes, normalized=normalized_layout)
            spec = VisualSpec(
                name=visual_name,
                kind=kind,
                page=db_name,
                title=_display_title(
                    attrs.get("title"), ws_ref, parameter_display_values
                ),
                data_roles=roles,
                geometry=geometry,
                query=query,
                forecast=forecast,
                liveness_policy=_visual_liveness_policy(
                    kind, geometry, worksheet_filters, empty_set_calculations
                ),
                format_string=format_string(attrs, kind, roles, projections),
            )
            visuals.append(spec)
            if spec.query is not None:
                page_datasources.add(spec.query.from_datasource)
            page_visuals.append(_to_presentation_visual(spec, display_names_for(spec), projections))

        control_visuals, control_interactions, conditions = _controls(
            db,
            db_name,
            sheet_visual_names,
            supported_measures,
            calculated_fields,
            param_names,
            normalized_layout,
            empty_set_calculations,
            empty_set_parameters,
            parameter_display_names,
            view=view,
            page_datasources=page_datasources,
        )
        if len(page_datasources) == 1:
            datasource = next(iter(page_datasources))
            control_visuals = [
                control if control.query is not None else _materialize_control_query(control, datasource)
                for control in control_visuals
            ]
        visuals.extend(control_visuals)
        interactions.extend(control_interactions)
        page_visuals.extend(
            _to_presentation_visual(v, display_names_for(v)) for v in control_visuals
        )
        action_cross_filters = _cross_filters(db, view.actions, sheet_visual_names)
        for rule in action_cross_filters:
            for target in rule.target_visual_ids:
                interactions.append(
                    InteractionSpec(
                        name=f"{rule.rule_id}->{target}",
                        source=rule.source_visual_id,
                        target=target,
                        kind=rule.behavior.value,
                    )
                )

        presentation_pages.append(
            PagePresentation(
                page_id=db_name,
                name=db_name,
                display_name=db.name,
                visuals=tuple(page_visuals),
            )
        )
        page_drills = _page_drills(
            db_name,
            [visual for visual in visuals if visual.page == db_name],
            declared_drill_paths,
        )
        interactions.extend(
            InteractionSpec(
                name=drill.drill_id,
                source=drill.target_visual_id,
                target=drill.target_visual_id,
                kind="drill",
            )
            for drill in page_drills
        )
        interaction_pages.append(
            PageInteractionSpec(
                page_id=db_name,
                filters=tuple(conditions),
                cross_filters=tuple(action_cross_filters),
                drills=tuple(page_drills),
            )
        )

    for worksheet in view.worksheets:
        if worksheet.name in placed_worksheets:
            continue
        worksheet_filters = [child for child in worksheet.children if child.kind is NodeKind.FILTER]
        projections = {}
        roles, query = worksheet_query(worksheet, worksheet_filters, projections)
        forecast = _forecast_spec(worksheet, roles)
        kind = (
            "line"
            if forecast is not None
            else _visual_kind(_mark_type(worksheet), worksheet.attributes, roles)
        )
        geometry = {
            "x": 0.0,
            "y": 0.0,
            "width": 1000.0,
            "height": 700.0,
            "z_index": 0,
            "layout_mode": "tiled",
        }
        visual = VisualSpec(
            name=worksheet.name,
            kind=kind,
            page=worksheet.name,
            title=_display_title(
                worksheet.attributes.get("title"),
                worksheet.name,
                parameter_display_values,
            ),
            data_roles=roles,
            geometry=geometry,
            query=query,
            forecast=forecast,
            liveness_policy=_visual_liveness_policy(
                kind, geometry, worksheet_filters, empty_set_calculations
            ),
            format_string=format_string(worksheet.attributes, kind, roles, projections),
        )
        visuals.append(visual)
        presentation_pages.append(
            PagePresentation(
                page_id=worksheet.name,
                name=worksheet.name,
                display_name=worksheet.name,
                visuals=(_to_presentation_visual(visual, display_names_for(visual), projections),),
            )
        )
        page_drills = _page_drills(worksheet.name, [visual], declared_drill_paths)
        interactions.extend(
            InteractionSpec(
                name=drill.drill_id,
                source=drill.target_visual_id,
                target=drill.target_visual_id,
                kind="drill",
            )
            for drill in page_drills
        )
        interaction_pages.append(
            PageInteractionSpec(page_id=worksheet.name, drills=tuple(page_drills))
        )

    semantic_model = replace(semantic_model, filters=[
        Filter(
            name=f"{visual.name}::filter_{index}",
            target=replace(predicate.expression, entity=visual.query.from_datasource),
            operator=predicate.op,
            values=list(predicate.values),
            applies_to=[f"visual:{visual.name}"],
        )
        for visual in visuals if visual.query is not None
        for index, predicate in enumerate(visual.query.filters)
    ])
    render_plan = RenderPlan(
        schema_version=RENDER_PLAN_SCHEMA_VERSION,
        visuals=visuals,
        interactions=interactions,
        description="SourceAST-derived neutral DataVIZ render plan",
        metadata=_metadata(source_ast, capability_report, view),
    )
    destination = DestinationPlan(
        schema_version=PLAN_SCHEMA_VERSION,
        destination=destination_name,
        origin=origin,
        source_model="tableau_source_ast",
        source_schema_version=source_ast.schema_version,
        body=render_plan.to_dict(),
    )
    safe_meta = _safe_source_metadata(source_ast, origin)
    presentation_ir = PresentationIR(
        schema_version=PRESENTATION_SCHEMA_VERSION,
        doc_id=source_ast.root.name,
        title=source_ast.root.name,
        pages=_qualified_pages(presentation_pages, visuals, semantic_model),
        metadata=dict(safe_meta),
    )
    presentation_ir.validate()
    interaction_ir = InteractionIR(
        schema_version=INTERACTION_SCHEMA_VERSION,
        doc_id=source_ast.root.name,
        pages=tuple(interaction_pages),
        metadata=dict(safe_meta),
    )
    interaction_ir.validate()
    return SourceASTCompilation(
        semantic_model, capability_report, presentation_ir, interaction_ir, destination
    )


class SourceASTRenderPlanCompiler:

    def __init__(self, *, origin: str = OriginKind.TABLEAU.value) -> None:
        allowed = {k.value for k in OriginKind}
        if origin not in allowed:
            raise ValueError(f"origin must be one of {sorted(allowed)}, got {origin!r}")
        self._origin = origin

    @property
    def origin(self) -> str:
        return self._origin

    @property
    def destination(self) -> str:
        return "dataviz_render"

    def compile(self, source_ast: SourceAST) -> SourceASTCompilation:
        if not isinstance(source_ast, SourceAST):
            raise TypeError("source_ast must be a SourceAST")
        source_ast.validate()

        view = _build_view(source_ast)
        semantic_model = _build_semantic_model(view, source_ast)
        normalized_ast, normalized_view, resolved_index_clauses = _resolve_index_filters(
            source_ast, view, semantic_model
        )
        from core.compilers.rust_ast_render_plan import dispatch

        compilation = dispatch(
            normalized_ast,
            normalized_view,
            semantic_model,
            _compile_post_semantic_python,
            origin=self._origin,
            destination_name=self.destination,
        )
        return _apply_index_clauses(compilation, view, resolved_index_clauses)

_HIERARCHY_AXIS_ROLE_RE = re.compile(r"^(x|y)_axis(?:_(\d+))?$")


def _declared_drill_paths(view: _ASTView) -> list[tuple[str, str, tuple[str, ...]]]:
    paths: list[tuple[str, str, tuple[str, ...]]] = []
    seen: set[tuple[str, str, tuple[str, ...]]] = set()
    field_names, _ = _field_metadata_by_datasource(view)
    for datasource in view.datasources:
        raw_paths = datasource.attributes.get("drill_paths", [])
        if not isinstance(raw_paths, list):
            continue
        lookup = field_names.get(datasource.name, {})
        for raw_path in raw_paths:
            if not isinstance(raw_path, Mapping):
                continue
            levels = tuple(
                lookup.get(str(level), lookup.get(_logical_field_name(str(level)), str(level)))
                for level in raw_path.get("levels", [])
                if str(level)
            )
            if len(levels) < 2:
                continue
            item = (datasource.name, str(raw_path.get("name") or ""), levels)
            if item in seen:
                continue
            seen.add(item)
            paths.append(item)
    return paths


def _axis_hierarchy_levels(visual: VisualSpec) -> tuple[str, ...]:
    families: dict[str, list[tuple[int, str]]] = {"x": [], "y": []}
    for role, reference in visual.data_roles.items():
        match = _HIERARCHY_AXIS_ROLE_RE.fullmatch(role)
        if match is None or not reference.startswith("field:"):
            continue
        families[match.group(1)].append((int(match.group(2) or 0), reference[6:]))
    chosen = families["y"] if len(families["y"]) >= len(families["x"]) else families["x"]
    if len(chosen) < 2:
        return ()
    ordered: list[str] = []
    for _index, field_name in sorted(chosen):
        if field_name not in ordered:
            ordered.append(field_name)
    return tuple(ordered) if len(ordered) >= 2 else ()


def _levels_belong_to_path(levels: tuple[str, ...], declared: tuple[str, ...]) -> bool:
    cursor = -1
    for level in levels:
        try:
            cursor = declared.index(level, cursor + 1)
        except ValueError:
            return False
    return True


def _page_drills(
    page_id: str,
    visuals: list[VisualSpec],
    declared_paths: list[tuple[str, str, tuple[str, ...]]],
) -> list[DrillSpec]:
    drills: list[DrillSpec] = []
    for visual in visuals:
        levels = _axis_hierarchy_levels(visual)
        if not levels or visual.query is None:
            continue
        datasource = visual.query.from_datasource
        if not any(
            path_datasource == datasource and _levels_belong_to_path(levels, path_levels)
            for path_datasource, _path_name, path_levels in declared_paths
        ):
            continue
        drills.append(
            DrillSpec(
                drill_id=f"{page_id}:source-drill:{visual.name}",
                target_visual_id=visual.name,
                hierarchy_levels=levels,
            )
        )
    return drills


def _hierarchy_navigation_contracts(view: _ASTView) -> list[dict[str, Any]]:
    field_names, _ = _field_metadata_by_datasource(view)
    parameter_names, _ = _unique_parameter_metadata(view)

    def resolve_parameter(value: object) -> str:
        raw = str(value or "")
        return parameter_names.get(raw, parameter_names.get(_logical_field_name(raw), raw))

    def resolve_field(value: object, datasource: str) -> str:
        raw = str(value or "")
        qualified = _QUALIFIED_TITLE_EXPR.fullmatch(raw)
        if qualified:
            datasource = _datasource_for_reference(view, qualified.group(1)) or datasource
            raw = qualified.group(2)
        lookup = field_names.get(datasource, {})
        return lookup.get(raw, lookup.get(_logical_field_name(raw), raw))

    navigators: list[dict[str, Any]] = []
    seen: set[tuple[str, str]] = set()
    for dashboard in view.dashboards:
        normalized_layout = any(
            max(
                abs(float(zone.attributes.get("x", 0) or 0)),
                abs(float(zone.attributes.get("y", 0) or 0)),
                abs(float(zone.attributes.get("w", zone.attributes.get("width", 0)) or 0)),
                abs(float(zone.attributes.get("h", zone.attributes.get("height", 0)) or 0)),
            )
            > 5000
            for zone in walk_source_node(dashboard)
            if zone.kind is NodeKind.LAYOUT_ZONE
        )
        raw_navigators = dashboard.attributes.get("hierarchy_navigators", [])
        if not isinstance(raw_navigators, list):
            continue
        for raw in raw_navigators:
            if not isinstance(raw, Mapping):
                continue
            instance_id = str(raw.get("instance_id") or "")
            config = raw.get("config", {})
            if not isinstance(config, Mapping):
                continue
            key = (dashboard.name, instance_id)
            if key in seen:
                continue
            seen.add(key)
            params = config.get("parameters", {})
            worksheet = config.get("worksheet", {})
            options = config.get("options", {})
            if not isinstance(params, Mapping) or not isinstance(worksheet, Mapping):
                continue
            raw_fields = params.get("fields", [])
            worksheet_fields = worksheet.get("fields", [])
            worksheet_datasource = _datasource_for_reference(
                view, worksheet.get("datasource")
            ) or _datasource_for_reference(view, worksheet.get("name"))
            mode = str(config.get("type") or "")
            if mode not in {"recursive", "flat"}:
                continue
            source_name = str(worksheet.get("name") or "")
            id_field = resolve_field(worksheet.get("childId"), worksheet_datasource)
            label_field = resolve_field(worksheet.get("childLabel"), worksheet_datasource)
            filter_field = resolve_field(worksheet.get("filter"), worksheet_datasource)
            selection_parameters: dict[str, Any] = {
                "path": [
                    resolve_parameter(value) for value in raw_fields if str(value)
                ]
                if isinstance(raw_fields, list)
                else [],
            }
            if params.get("childIdEnabled"):
                selection_parameters["id"] = resolve_parameter(params.get("childId"))
            if params.get("childLabelEnabled"):
                selection_parameters["label"] = resolve_parameter(params.get("childLabel"))
            depth_parameter = resolve_parameter(params.get("level"))
            if depth_parameter:
                selection_parameters["depth"] = depth_parameter
            contract: dict[str, Any] = {
                "kind": "hierarchy",
                "navigation_id": instance_id,
                "page_id": dashboard.name,
                "source_visual_id": f"{dashboard.name}::{source_name}",
                "mode": mode,
                "path_separator": str(config.get("separator") or "|"),
                "geometry": _geometry(raw.get("geometry", {}), normalized=normalized_layout)
                if isinstance(raw.get("geometry"), Mapping)
                else {},
                "data": {
                    "id_field": id_field,
                    "label_field": label_field,
                    "parent_field": resolve_field(
                        worksheet.get("parentId"), worksheet_datasource
                    ),
                    "path_fields": [
                        resolve_field(value, worksheet_datasource)
                        for value in worksheet_fields
                        if str(value)
                    ]
                    if isinstance(worksheet_fields, list)
                    else [],
                },
                "selection_parameters": selection_parameters,
                "source_selection": {
                    "listen": bool(
                        options.get("dashboardListenersEnabled", False)
                        if isinstance(options, Mapping)
                        else False
                    ),
                },
                "searchable": bool(
                    options.get("searchEnabled", False)
                    if isinstance(options, Mapping)
                    else False
                ),
            }
            if worksheet.get("enableMarkSelection") and id_field:
                contract["source_selection"]["emit_field"] = id_field
            if worksheet.get("filterEnabled") and filter_field:
                contract["filter"] = {
                    "target_field": filter_field,
                    "value_field": filter_field,
                }
            navigators.append(contract)
    return navigators


def _metadata(source_ast: SourceAST, semantic_ir: SemanticIR, view: _ASTView) -> dict[str, Any]:
    calc_caps = semantic_ir.capabilities_for("calculated_field")
    calculated_fields = [
        {
            "name": calc.name,
            "formula": str(calc.attributes.get("formula") or ""),
            "datatype": str(calc.attributes.get("datatype") or ""),
            "status": calc_caps[idx].status.value if idx < len(calc_caps) else "unsupported",
        }
        for idx, calc in enumerate(view.calculations)
    ]
    drill_paths = [
        {"name": name, "levels": list(levels), "datasource": datasource}
        for datasource, name, levels in _declared_drill_paths(view)
    ]
    return {
        "source": _source_metadata(source_ast),
        "drill_paths": drill_paths,
        "navigation_contracts": _hierarchy_navigation_contracts(view),
        "semantic_ir": semantic_ir.to_dict(),
        "calculated_fields": calculated_fields,
        "diagnostics": [
            {
                "kind": capability.kind,
                "name": capability.name,
                "status": capability.status.value,
                "reason": capability.reason,
                "source_index": capability.source_index,
            }
            for capability in semantic_ir.capabilities
            if capability.status is not Support.SUPPORTED
        ],
        "source_counts": {
            "dashboards": len(view.dashboards),
            "worksheets": len(view.worksheets),
            "datasources": len(view.datasources),
            "calculations": len(view.calculations),
            "parameters": len(view.parameters),
            "filters": len(view.filters),
            "capabilities": len(semantic_ir.capabilities),
        },
        "limits": [
            "Tableau formula execution does not occur in the RenderPlan.",
            "Manual or unsupported capabilities require a downstream adapter.",
            "The plan carries no row data nor executable connections.",
        ],
    }


def _source_metadata(source_ast: SourceAST) -> dict[str, str]:
    provenance = source_ast.provenance
    artifact_path = provenance.artifact_path if provenance else ""
    return {
        "origin": source_ast.origin_kind.value,
        "artifact_path": artifact_path,
        "artifact_name": re.split(r"[\\/]", artifact_path)[-1] if artifact_path else "",
        "artifact_hash": provenance.artifact_hash if provenance else "",
        "source_ast_schema_version": source_ast.schema_version,
    }


def _safe_source_metadata(source_ast: SourceAST, origin: str) -> dict[str, Any]:
    return {
        "origin": origin,
        "source": _source_metadata(source_ast),
    }


def compile_source_ast(source_ast: SourceAST) -> SourceASTCompilation:
    return SourceASTRenderPlanCompiler(origin=OriginKind.TABLEAU.value).compile(source_ast)

__all__ = [
    "SourceASTCompilation",
    "SourceASTRenderPlanCompiler",
    "compile_source_ast",
]
