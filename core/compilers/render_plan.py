
from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from typing import Any

from core.compilers.base import DestinationCompiler, DestinationPlan
from core.contracts.custom_visual import CustomVisualSpec, spec_from_properties
from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    FilterCondition,
    FilterScope,
    InteractionIR,
    NavigationKind,
)
from core.contracts.presentation_ir import (
    ContainerKind,
    FieldRole,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.query_ast import ALLOWED_FUNCS, Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import Expression, Metric, SemanticModel, walk_expression

SCHEMA_VERSION: str = "2.1.0"

NATIVE_VISUAL_KINDS: frozenset[str] = frozenset(
    {
        "table",
        "card",
        "kpi",
        "bar",
        "stacked_bar",
        "percent_stacked_bar",
        "column",
        "stacked_column",
        "percent_stacked_column",
        "line",
        "area",
        "stacked_area",
        "ribbon",
        "packed_bubbles",
        "gantt",
        "pie",
        "donut",
        "scatter",
        "treemap",
        "decomposition_tree",
        "key_influencers",
        "qna",
        "heatmap",
        "funnel",
        "histogram",
        "box_plot",
        "bullet",
        "pareto",
        "lollipop",
        "combo",
        "matrix",
        "map",
        "waterfall",
        "gauge",
        "text_box",
        "slicer",
        "custom_visual",
    }
)

ALLOWED_VISUAL_KINDS: frozenset[str] = NATIVE_VISUAL_KINDS

ALLOWED_INTERACTION_KINDS: frozenset[str] = frozenset(
    {
        "filter",
        "highlight",
        "drill",
        "page_navigation",
    }
)

_INTENT_TO_KIND: dict[str, str] = {
    "bar": "bar",
    "stacked_bar": "stacked_bar",
    "percent_stacked_bar": "percent_stacked_bar",
    "column": "column",
    "stacked_column": "stacked_column",
    "percent_stacked_column": "percent_stacked_column",
    "line": "line",
    "area": "area",
    "stacked_area": "stacked_area",
    "ribbon": "ribbon",
    "packed_bubbles": "packed_bubbles",
    "gantt": "gantt",
    "pie": "pie",
    "donut": "donut",
    "scatter": "scatter",
    "treemap": "treemap",
    "heatmap": "heatmap",
    "funnel": "funnel",
    "histogram": "histogram",
    "box_plot": "box_plot",
    "bullet": "bullet",
    "pareto": "pareto",
    "lollipop": "lollipop",
    "combo": "combo",
    "map": "map",
    "kpi_card": "kpi",
    "table": "table",
    "pivot_matrix": "matrix",
    "waterfall": "waterfall",
    "gauge": "gauge",
    "slicer_filter": "slicer",
    "text_box": "text_box",
    "container": "container",
    "image": "image",
    "custom_visual": "custom_visual",
}

_FIELD_ROLE_TO_ROLE: dict[str, str] = {role.value: role.value for role in FieldRole}

_SCALAR_FORMAT_KINDS = frozenset({"card", "kpi", "decomposition_tree"})
_SHARED_FORMAT_KINDS = frozenset({
    "area", "bar", "column", "combo", "donut", "line", "lollipop", "matrix",
    "percent_stacked_bar", "percent_stacked_column", "pie", "ribbon", "scatter",
    "stacked_area", "stacked_bar", "stacked_column", "table", "treemap", "waterfall",
})
_FORMAT_PRESERVING_AGGREGATIONS = frozenset({"sum", "avg", "min", "max", "median"})
_COUNT_AGGREGATIONS = frozenset({"count", "count_distinct"})


def _visual_format_string(
    visual: VisualPresentation, kind: str, measure_names: set[str]
) -> str | None:
    if kind in _SCALAR_FORMAT_KINDS:
        return next((
            binding.format_string
            for role in (FieldRole.VALUE, FieldRole.Y_AXIS, FieldRole.LABEL)
            for binding in visual.bindings
            if binding.role == role and binding.format_string
        ), None)
    if kind not in _SHARED_FORMAT_KINDS:
        return None
    formats: set[str] = set()
    quantities: set[tuple[str, str]] = set()
    formatted: set[tuple[str, str]] = set()
    for binding in visual.bindings:
        aggregation = binding.aggregation or ""
        counted = aggregation in _COUNT_AGGREGATIONS
        if not counted and aggregation not in _FORMAT_PRESERVING_AGGREGATIONS and (
            aggregation or binding.field_name not in measure_names
        ):
            continue
        key = (binding.field_name, aggregation)
        quantities.add(key)
        if not counted and binding.format_string:
            formats.add(binding.format_string)
            formatted.add(key)
    if len(formats) != 1 or quantities != formatted:
        return None
    return next(iter(formats))


def _coerce_mapping(value: Any) -> dict[str, str]:
    if not isinstance(value, Mapping):
        raise TypeError("data_roles must be a Mapping")
    return {str(k): str(v) for k, v in value.items()}


def _add_data_role(roles: dict[str, str], role: str, value: str) -> None:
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


def _neutral_binding_ref(
    field_name: str, measure_names: set[str], parameter_names: set[str]
) -> str:
    if field_name in measure_names:
        return f"measure:{field_name}"
    if field_name in parameter_names:
        return f"parameter:{field_name}"
    return f"field:{field_name}"


def resolve_entity_field(model: SemanticModel, name: str) -> tuple[str, str]:
    matches = [(entity.name, item.name) for entity in model.entities for item in entity.fields
               if name in {item.name, f"{entity.name}.{item.name}"}]
    if len(matches) != 1:
        raise ValueError(f"field {name!r} is missing or ambiguous")
    return matches[0]


def binding_expression(
    expression: Expression, aggregation: str | None, metrics: Mapping[str, Metric],
) -> Expression:
    if not aggregation:
        return expression
    if aggregation == "year" and expression.kind == "field_ref":
        return Expression(kind="func", name="year", children=(expression,))
    if aggregation in ALLOWED_FUNCS:
        if expression.kind == "field_ref":
            return Expression(kind="agg", name=aggregation, children=(expression,))
        if expression.kind == "measure_ref":
            metric = metrics[expression.name]
            body = metric.expression
            if body.kind == "agg" and len(body.children) == 1 and (
                body.children[0].kind == "field_ref"
                and metric.name in {body.children[0].name, f"{metric.entity}.{body.children[0].name}"}
            ):
                return replace(body, name=aggregation)
            if body.kind == "lod" and body.name == "include":
                return Expression(kind="agg", name=aggregation, children=(body,))
    raise ValueError("binding aggregation requires an allowed aggregate over a field")


def direct_lookups(model: SemanticModel) -> dict[str, list[str]]:
    lookups: dict[str, list[str]] = {}
    ambiguous: set[tuple[str, str]] = set()
    seen: set[tuple[str, str]] = set()
    for rel in model.relationships:
        if not rel.active:
            continue
        pair = (rel.from_entity, rel.to_entity)
        if pair in seen or rel.cardinality not in {"many_to_one", "one_to_one"} or rel.cross_filter != "single":
            ambiguous.add(pair)
        seen.add(pair)
    for fact, dimension in sorted(seen - ambiguous):
        lookups.setdefault(fact, []).append(dimension)
    return lookups


def _snapshot_visual_query(
    model: SemanticModel, visual: VisualPresentation, page_id: str,
    interaction: InteractionIR | None,
    semantic_scopes: Mapping[str, set[str]],
) -> tuple[dict[str, str], QuerySpec | None]:
    if "query_unavailable_reason" in visual.properties:
        raise ValueError("source query has no exact translation")
    metrics = {metric.name: metric for metric in model.metrics}
    calculated_fields = {(entity.name, item.name): item.expression
                         for entity in model.entities for item in entity.fields
                         if item.expression is not None}
    parameters = {parameter.name for parameter in model.parameters}
    sources: set[str] = set()

    def dependencies(
        expression: Expression, seen: frozenset[tuple[str, str, str]] = frozenset(),
        entity_context: str = "",
    ) -> None:
        if expression.kind == "opaque":
            raise ValueError("opaque expression cannot be executed")
        if expression.kind == "measure_ref":
            metric = metrics.get(expression.name)
            if metric is None:
                raise ValueError(f"metric {expression.name!r} is missing")
            identity = ("measure", "", metric.name)
            if identity in seen:
                raise ValueError("cyclic metric dependency")
            dependencies(metric.expression, seen | {identity}, metric.entity)
        elif expression.kind == "field_ref":
            entity = expression.entity or entity_context
            entity, field_name = resolve_entity_field(
                model, f"{entity}.{expression.name}" if entity else expression.name,
            )
            sources.add(entity)
            identity = ("field", entity, field_name)
            if identity in seen:
                raise ValueError("cyclic calculated field dependency")
            nested = calculated_fields.get((entity, field_name))
            if nested is not None:
                dependencies(nested, seen | {identity}, entity)
        for child in expression.children:
            dependencies(child, seen, entity_context)

    def resolve(name: str) -> Expression:
        if name in metrics:
            expression = Expression(kind="measure_ref", name=name)
            dependencies(expression)
            return expression
        if name in parameters:
            return Expression(kind="parameter_ref", name=name)
        entity, field_name = resolve_entity_field(model, name)
        expression = Expression(kind="field_ref", entity=entity, name=field_name)
        dependencies(expression)
        return expression

    def aggregated(expression: Expression, seen: frozenset[str] = frozenset()) -> bool:
        for node in walk_expression(expression):
            if node.kind == "agg":
                return True
            if node.kind == "measure_ref":
                reference = f"measure:{node.name}"
                nested = metrics[node.name].expression
            elif node.kind == "field_ref":
                identity = resolve_entity_field(model, f"{node.entity}.{node.name}" if node.entity else node.name)
                reference = f"field:{identity[0]}.{identity[1]}"
                nested = calculated_fields.get(identity)
            else:
                continue
            if node.kind == "field_ref" and nested is not None and nested.kind == "lod" and nested.name == "fixed":
                continue
            if nested is not None and reference not in seen and aggregated(nested, seen | {reference}):
                return True
        return False

    roles: dict[str, str] = {}
    projections: dict[str, Expression] = {}
    sort_by: list[tuple[Expression | str, str]] = []
    hidden_sorts = visual.properties.get("sort_by_columns", {})
    if not isinstance(hidden_sorts, Mapping) or not all(
        isinstance(target, str) and target for target in hidden_sorts.values()
    ):
        raise ValueError("sort_by_columns must map binding ids to field names")
    for binding in visual.bindings:
        role = binding.role.value if isinstance(binding.role, FieldRole) else str(binding.role)
        if role not in _FIELD_ROLE_TO_ROLE:
            continue
        expression = binding_expression(resolve(binding.field_name), binding.aggregation, metrics)
        reference = _neutral_binding_ref(binding.field_name, set(metrics), parameters)
        if expression.kind == "parameter_ref":
            _add_data_role(roles, role, reference)
            continue
        alias = reference.partition(":")[2]
        if alias in projections and projections[alias] != expression:
            suffix = binding.aggregation or "value"
            alias = f"{alias}__{suffix}"
            if alias in projections and projections[alias] != expression:
                raise ValueError("binding aliases collide")
            reference = f"field:{alias}"
        projections[alias] = expression
        if binding.sort_order is not None:
            if binding.sort_order not in ("asc", "desc"):
                raise ValueError("binding sort_order must be asc or desc")
            sort_by.append((hidden_sorts.get(binding.binding_id, expression), binding.sort_order))
        _add_data_role(roles, role, reference)
    if not projections:
        return roles, None
    conditions: list[FilterCondition] = []
    if interaction is not None:
        conditions.extend(interaction.global_filters)
        conditions.extend(condition for page in interaction.pages for condition in page.filters
                          if page.page_id == page_id or condition.scope == FilterScope.WORKBOOK)
    operators = {"equals": "eq", "not_equals": "ne", "greater_than": "gt", "less_than": "lt",
                 "is_not_null": "is_not_null", "relative_date": "relative_date",
                 "in": "in", "not_in": "not_in", "between": "between", "contains": "contains",
                 "not_contains": "not_contains", "starts_with": "starts_with", "not_starts_with": "not_starts_with",
                 "ends_with": "ends_with", "not_ends_with": "not_ends_with"}
    filters: list[Predicate] = []
    for semantic_filter in model.filters:
        scopes: list[str] = []
        for token in semantic_filter.applies_to:
            scope = token.strip().casefold()
            if not scope:
                raise ValueError(f"filter {semantic_filter.name!r} has an empty scope")
            if scope.startswith(("page:", "visual:")):
                prefix, _, target_id = scope.partition(":")
                scope = f"{prefix}:{target_id.strip()}"
            scopes.append(scope)
        scopes = scopes or ["report"]
        unknown_scopes = {scope for scope in scopes if scope not in semantic_scopes and not (
            scope.startswith(("page:", "visual:")) and scope.partition(":")[2].strip()
        )}
        if unknown_scopes:
            raise ValueError(f"filter {semantic_filter.name!r} has unknown scope(s): {sorted(unknown_scopes)}")
        if not any(visual.visual_id in semantic_scopes.get(scope, ()) for scope in scopes):
            continue
        target = semantic_filter.target
        if target.kind == "field_ref":
            entity, field_name = resolve_entity_field(model, f"{target.entity}.{target.name}" if target.entity else target.name)
            sources.add(entity)
            target = Expression(kind="field_ref", entity=entity, name=field_name, data_type=target.data_type)
        elif target.kind == "measure_ref":
            target = resolve(target.name)
        else:
            raise ValueError(f"filter {semantic_filter.name!r} has unsupported target kind {target.kind!r}")
        dependencies(target)
        if aggregated(target):
            raise ValueError(f"filter {semantic_filter.name!r} requires an aggregate predicate; row filters cannot represent it exactly")
        values = []
        for value in semantic_filter.values:
            if value is not None and not isinstance(value, (str, float, int)):
                raise ValueError("unsupported filter value")
            values.append(value)
        filters.append(Predicate(op=semantic_filter.operator, expression=target, values=values))
    for condition in conditions:
        if condition.scope == FilterScope.VISUAL and not condition.target_visual_ids:
            raise ValueError("visual filter requires explicit target visual ids")
        if condition.target_visual_ids and visual.visual_id not in condition.target_visual_ids:
            continue
        operator = operators.get(str(condition.operator))
        if operator is None:
            raise ValueError(f"filter operator {condition.operator!r} has no exact query translation")
        if operator in {"is_not_null", "relative_date"} or "." in condition.target_field:
            entity, field_name = resolve_entity_field(model, condition.target_field)
            target = Expression(kind="field_ref", entity=entity, name=field_name)
            dependencies(target)
        else:
            target = resolve(condition.target_field)
        filters.append(Predicate(op=operator, expression=target, values=list(condition.values)))
    grouped = any(aggregated(expression) for expression in projections.values())
    sort_keys: list[SortKey] = []
    for target, direction in sort_by:
        if isinstance(target, str):
            expression = resolve(target)
            if expression.kind != "field_ref":
                raise ValueError("sort_by_columns target must be a field")
            alias = f"__sort_{len(sort_keys)}"
            if alias in projections:
                raise ValueError("binding aliases collide")
            projections[alias] = expression
            target = expression
        sort_keys.append(SortKey(target, direction=direction))
    if not sources and len(model.entities) == 1:
        sources.add(model.entities[0].name)
    if grouped and len(sources) > 1:
        sources = {fact for fact, dimensions in direct_lookups(model).items()
                   if fact in sources and sources - {fact} <= set(dimensions)}
    if len(sources) != 1:
        raise ValueError("visual query requires exactly one unambiguous entity; cross-source joins are not inferred")
    limit = visual.properties.get("query_limit")
    if limit is not None and (not isinstance(limit, int) or isinstance(limit, bool) or limit < 0):
        raise ValueError("query_limit must be a non-negative integer")
    reduction = visual.properties.get("data_reduction")
    paged = isinstance(reduction, Mapping) and reduction.get("paged") is True
    return roles, QuerySpec(
        from_datasource=next(iter(sources)),
        select=[SelectItem(expression, alias=alias) for alias, expression in projections.items()],
        group_by=[expression for expression in projections.values() if not aggregated(expression)],
        filters=filters,
        sort_by=sort_keys,
        limit=limit,
        offset=0 if paged else None,
    )


def _custom_query(query: QuerySpec | None, spec: CustomVisualSpec | None) -> QuerySpec | None:
    if query is None or spec is None:
        return query
    points = spec.max_data_points
    return replace(query, limit=points if query.limit is None else min(query.limit, points))


def _semantic_filter_scopes(presentation: PresentationIR) -> dict[str, set[str]]:
    all_visuals = {visual.visual_id for page in presentation.pages for visual in page.visuals}
    scopes = {"report": all_visuals, "workbook": all_visuals}
    for index, page in enumerate(presentation.pages, start=1):
        visual_ids = {visual.visual_id for visual in page.visuals}
        for value in (page.page_id, page.name, page.display_name, str(index)):
            if value:
                alias = value.casefold()
                if not alias.startswith(("page:", "visual:")):
                    scopes.setdefault(alias, set()).update(visual_ids)
                scopes.setdefault(f"page:{alias}", set()).update(visual_ids)
        for visual in page.visuals:
            scopes.setdefault(f"visual:{visual.visual_id.casefold()}", set()).add(visual.visual_id)
    return scopes


def _geometry_dict(geometry: Any) -> dict[str, Any]:
    return {
        "x": geometry.x,
        "y": geometry.y,
        "width": geometry.width,
        "height": geometry.height,
        "z_index": geometry.z_index,
        "layout_mode": (
            geometry.layout_mode.value
            if isinstance(geometry.layout_mode, ContainerKind)
            else str(geometry.layout_mode)
        ),
    }


def _unsupported_diagnostic(
    kind: str, name: str, page_id: str, reason: str
) -> dict[str, str]:
    return {"kind": kind, "name": name, "page_id": page_id, "reason": reason}


@dataclass(frozen=True)
class ForecastSpec:

    time_field: str
    value_field: str
    period: str
    horizon: int
    confidence_level: float = 95.0
    ignore_last: int = 0
    fill_missing: bool = False
    seasonal: bool = True
    prediction_intervals: bool = True

    def __post_init__(self) -> None:
        if not self.time_field or not self.value_field:
            raise ValueError("forecast time_field and value_field are required")
        if self.period not in {"day", "week", "month", "quarter", "year"}:
            raise ValueError(f"forecast period not allowed: {self.period!r}")
        if self.horizon <= 0:
            raise ValueError("forecast horizon must be positive")
        if not 0 < self.confidence_level < 100:
            raise ValueError("forecast confidence_level must be between 0 and 100")
        if self.ignore_last < 0:
            raise ValueError("forecast ignore_last must be non-negative")

    def to_dict(self) -> dict[str, Any]:
        return {
            "time_field": self.time_field,
            "value_field": self.value_field,
            "period": self.period,
            "horizon": self.horizon,
            "confidence_level": self.confidence_level,
            "ignore_last": self.ignore_last,
            "fill_missing": self.fill_missing,
            "seasonal": self.seasonal,
            "prediction_intervals": self.prediction_intervals,
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ForecastSpec:
        return cls(**dict(data))


@dataclass(frozen=True)
class VisualSpec:

    name: str
    kind: str
    data_roles: Mapping[str, str] = field(default_factory=dict)
    page: str = ""
    title: str = ""
    geometry: Mapping[str, Any] = field(default_factory=dict)
    query: QuerySpec | None = None
    forecast: ForecastSpec | None = None
    liveness_policy: str = ""
    custom_spec: CustomVisualSpec | None = None
    format_string: str | None = None
    explain_by: tuple[dict[str, str], ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.name, str) or not self.name.strip():
            raise ValueError("VisualSpec.name is required")
        if not isinstance(self.kind, str) or not self.kind.strip():
            raise ValueError("VisualSpec.kind is required")
        object.__setattr__(self, "data_roles", _coerce_mapping(self.data_roles))
        if not isinstance(self.geometry, Mapping):
            raise TypeError("geometry must be a Mapping")
        object.__setattr__(self, "geometry", dict(self.geometry))
        if self.query is not None and not isinstance(self.query, QuerySpec):
            raise TypeError("query must be QuerySpec or None")
        if self.forecast is not None and not isinstance(self.forecast, ForecastSpec):
            raise TypeError("forecast must be ForecastSpec or None")
        if self.custom_spec is not None and not isinstance(self.custom_spec, CustomVisualSpec):
            raise TypeError("custom_spec must be CustomVisualSpec or None")
        if self.format_string is not None and not isinstance(self.format_string, str):
            raise TypeError("format_string must be a string or None")
        if self.liveness_policy not in {
            "",
            "requires_marks",
            "allows_empty_state",
            "decorative",
        }:
            raise ValueError("invalid liveness_policy")

    def to_dict(self) -> dict[str, Any]:
        result = {
            "name": self.name,
            "kind": self.kind,
            "data_roles": dict(self.data_roles),
            "page": self.page,
            "title": self.title,
            "geometry": dict(self.geometry),
            "query": self.query.to_dict() if self.query is not None else None,
            "forecast": self.forecast.to_dict() if self.forecast is not None else None,
        }
        if self.liveness_policy:
            result["liveness_policy"] = self.liveness_policy
        if self.custom_spec is not None:
            result["custom_spec"] = self.custom_spec.to_dict()
        if self.format_string is not None:
            result["format_string"] = self.format_string
        if self.explain_by:
            result["explain_by"] = list(self.explain_by)
        return result

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> VisualSpec:
        return cls(
            name=str(data["name"]),
            kind=data["kind"],
            data_roles=data.get("data_roles", {}),
            page=str(data.get("page", "")),
            title=str(data.get("title", "")),
            geometry=data.get("geometry", {}),
            query=(QuerySpec.from_dict(data["query"]) if data.get("query") is not None else None),
            forecast=(
                ForecastSpec.from_dict(data["forecast"])
                if data.get("forecast") is not None
                else None
            ),
            liveness_policy=str(data.get("liveness_policy", "")),
            custom_spec=(
                CustomVisualSpec.from_dict(data["custom_spec"])
                if data.get("custom_spec") is not None
                else None
            ),
            format_string=data.get("format_string"),
            explain_by=tuple(data.get("explain_by", ())),
        )


ANALYSIS_KINDS = {
    "decompositionTreeVisual": "decomposition_tree",
    "keyDriversVisual": "key_influencers",
    "qnaVisual": "qna",
}


def _analysis_plan(spec: VisualSpec) -> VisualSpec:
    query = spec.query
    if spec.kind not in {"decomposition_tree", "key_influencers"} or query is None:
        return spec
    roles = spec.data_roles
    items = {item.alias: item for item in query.select}
    target = items.get(roles.get("value", "").partition(":")[2])
    dimensions = [items.get(ref.partition(":")[2]) for role, ref in roles.items()
                  if role == "x_axis" or role.startswith("x_axis_")]
    if (not target or not dimensions or "value_2" in roles or query.limit is not None
            or any(not d or d.expression.kind != "field_ref" or d.expression not in query.group_by
                   or d == target for d in dimensions)):
        return replace(spec, query=None)
    if spec.kind == "key_influencers":
        if target.expression.kind != "field_ref" or target.expression not in query.group_by or "__observations" in items:
            return replace(spec, query=None)
        count = SelectItem(Expression(kind="agg", name="count", children=(target.expression,)), alias="__observations")
        return replace(spec, query=replace(query, select=[*query.select, count]),
                       data_roles={**roles, "observations": "field:__observations"})
    if target.expression in query.group_by or target.expression.kind not in {"agg", "measure_ref"}:
        return replace(spec, query=None)
    fields = tuple({"alias": d.alias, "name": d.expression.name, "entity": d.expression.entity}
                   for d in dimensions if d is not None)
    return replace(spec, query=replace(query, select=[target], group_by=[], sort_by=[]),
                   data_roles={"value": roles["value"]}, explain_by=fields)


@dataclass(frozen=True)
class InteractionSpec:

    name: str
    source: str
    target: str
    kind: str
    data_role: str = ""
    values: tuple[Any, ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.name, str) or not self.name.strip():
            raise ValueError("InteractionSpec.name is required")
        if not self.source or not self.target:
            raise ValueError("InteractionSpec.source and target are required")
        if self.kind not in ALLOWED_INTERACTION_KINDS:
            raise ValueError(
                f"interaction kind not allowed: {self.kind!r}; "
                f"allowlist={sorted(ALLOWED_INTERACTION_KINDS)}"
            )

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "source": self.source,
            "target": self.target,
            "kind": self.kind,
            "data_role": self.data_role,
            "values": list(self.values),
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> InteractionSpec:
        return cls(
            name=str(data["name"]),
            source=str(data["source"]),
            target=str(data["target"]),
            kind=str(data["kind"]),
            data_role=str(data.get("data_role", "")),
            values=tuple(data.get("values", ())),
        )


@dataclass(frozen=True)
class RenderPlan:

    schema_version: str
    visuals: list[VisualSpec] = field(default_factory=list)
    interactions: list[InteractionSpec] = field(default_factory=list)
    description: str = ""
    metadata: Mapping[str, Any] = field(default_factory=dict)

    def __post_init__(self) -> None:
        if self.schema_version != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, "
                f"received {self.schema_version!r}"
            )
        names: set[str] = set()
        for visual in self.visuals:
            if not isinstance(visual, VisualSpec):
                raise TypeError("visuals entries must be VisualSpec")
            if visual.name in names:
                raise ValueError(f"duplicate visual name: {visual.name!r}")
            names.add(visual.name)
        for inter in self.interactions:
            if not isinstance(inter, InteractionSpec):
                raise TypeError("interactions entries must be InteractionSpec")
        if not isinstance(self.metadata, Mapping):
            raise TypeError("metadata must be a Mapping")
        object.__setattr__(self, "metadata", dict(self.metadata))

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "schema_version": self.schema_version,
            "visuals": [v.to_dict() for v in self.visuals],
            "interactions": [i.to_dict() for i in self.interactions],
            "description": self.description,
        }
        if self.metadata:
            result["metadata"] = dict(self.metadata)
        return result

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, sort_keys=True, ensure_ascii=False)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> RenderPlan:
        received = data.get("schema_version")
        if received != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, received {received!r}"
            )
        return cls(
            schema_version=SCHEMA_VERSION,
            visuals=[VisualSpec.from_dict(v) for v in data.get("visuals", [])],
            interactions=[InteractionSpec.from_dict(i) for i in data.get("interactions", [])],
            description=str(data.get("description", "")),
            metadata=data.get("metadata", {}),
        )

    @classmethod
    def from_json(cls, text: str) -> RenderPlan:
        return cls.from_dict(json.loads(text))


class DataVIZRenderPlanCompiler(DestinationCompiler):

    @property
    def destination(self) -> str:
        return "dataviz_render"

    def compile(
        self,
        model: SemanticModel,
        presentation: PresentationIR | None = None,
        interaction: InteractionIR | None = None,
    ) -> DestinationPlan:
        from core.compilers.rust_render_plan import dispatch

        return dispatch(self, model, presentation, interaction)

    def _compile_python(
        self,
        model: SemanticModel,
        presentation: PresentationIR | None = None,
        interaction: InteractionIR | None = None,
    ) -> DestinationPlan:
        if presentation is None:
            if interaction is not None:
                raise TypeError(
                    "compile requires presentation when interaction is provided"
                )
            return self._compile_from_semantic(model)
        if not isinstance(presentation, PresentationIR):
            raise TypeError("presentation must be a PresentationIR or None")
        if interaction is not None and not isinstance(interaction, InteractionIR):
            raise TypeError("interaction must be an InteractionIR or None")
        return self._compile_from_snapshot(model, presentation, interaction)

    def _compile_from_semantic(self, model: SemanticModel) -> DestinationPlan:
        visuals: list[VisualSpec] = []
        for metric in model.metrics:
            if metric.hidden:
                continue
            visuals.append(
                VisualSpec(
                    name=f"card_{metric.name}",
                    kind="card",
                    data_roles={"value": f"measure:{metric.name}"},
                    format_string=metric.format_string or None,
                )
            )
        for entity in model.entities:
            if entity.hidden:
                continue
            roles = {
                field.name: f"entity:{entity.name}.{field.name}"
                for field in entity.fields
                if not field.hidden
            }
            visuals.append(
                VisualSpec(
                    name=f"table_{entity.name}",
                    kind="table",
                    data_roles=roles,
                )
            )
        render_plan = RenderPlan(
            schema_version=SCHEMA_VERSION,
            visuals=visuals,
            interactions=[],
        )
        return self._envelope(model, render_plan.to_dict())

    def _compile_from_snapshot(
        self,
        model: SemanticModel,
        presentation: PresentationIR,
        interaction: InteractionIR | None,
    ) -> DestinationPlan:
        measure_names = {metric.name for metric in model.metrics}
        parameter_names = {parameter.name for parameter in model.parameters}
        diagnostics: list[dict[str, str]] = []
        visuals: list[VisualSpec] = []
        semantic_scopes = _semantic_filter_scopes(presentation)

        for page in presentation.pages:
            for visual in page.visuals:
                visual_id = visual.visual_id
                if not visual.is_visible:
                    diagnostics.append(
                        _unsupported_diagnostic(
                            kind="visual",
                            name=visual_id,
                            page_id=page.page_id,
                            reason=(
                                "visual is authored hidden and cannot be "
                                "represented as a rendered visual"
                            ),
                        )
                    )
                    continue
                intent = (
                    visual.intent.value
                    if isinstance(visual.intent, VisualIntentKind)
                    else str(visual.intent)
                )
                kind = _INTENT_TO_KIND.get(intent, "custom_visual")
                if kind == "custom_visual":
                    kind = ANALYSIS_KINDS.get(str(visual.properties.get("pbir_visual_type")), kind)
                custom_spec = (
                    spec_from_properties(visual.properties)
                    if kind == "custom_visual"
                    else None
                )
                roles: dict[str, str] = {}
                for binding in visual.bindings:
                    role = (
                        binding.role.value
                        if isinstance(binding.role, FieldRole)
                        else str(binding.role)
                    )
                    if role not in _FIELD_ROLE_TO_ROLE:
                        continue
                    _add_data_role(
                        roles,
                        role,
                        _neutral_binding_ref(
                            binding.field_name, measure_names, parameter_names
                        ),
                    )
                query = None
                try:
                    roles, query = _snapshot_visual_query(model, visual, page.page_id, interaction, semantic_scopes)
                except ValueError as exc:
                    diagnostics.append(_unsupported_diagnostic(
                        kind="query", name=visual_id, page_id=page.page_id,
                        reason=f"Executable query unavailable: {exc}",
                    ))
                visuals.append(
                    VisualSpec(
                        name=visual_id,
                        kind=kind,
                        page=page.page_id,
                        title=visual.title,
                        data_roles=roles,
                        geometry=_geometry_dict(visual.geometry),
                        custom_spec=custom_spec,
                        query=_custom_query(query, custom_spec),
                        format_string=_visual_format_string(visual, kind, measure_names),
                    )
                )
                visuals[-1] = _analysis_plan(visuals[-1])

        interactions = _derived_interactions(interaction, diagnostics)

        derivation_parts = ["semantic", "presentation"]
        if interaction is not None:
            derivation_parts.append("interaction")
        metadata: dict[str, Any] = {"derivation": "+".join(derivation_parts)}
        if diagnostics:
            metadata["diagnostics"] = diagnostics
        render_plan = RenderPlan(
            schema_version=SCHEMA_VERSION,
            visuals=visuals,
            interactions=interactions,
            description="DataVIZ render plan derived from the durable three-IR snapshot",
            metadata=metadata,
        )
        return self._envelope(model, render_plan.to_dict())


def _derived_interactions(
    interaction: InteractionIR | None, diagnostics: list[dict[str, str]]
) -> list[InteractionSpec]:
    interactions: list[InteractionSpec] = []
    if interaction is None:
        return interactions

    for page in interaction.pages:
        for rule in page.cross_filters:
            if rule.behavior is CrossFilterBehavior.NONE:
                diagnostics.append(
                    _unsupported_diagnostic(
                        kind="cross_filter",
                        name=rule.rule_id,
                        page_id=page.page_id,
                        reason=(
                            "cross-filter behavior 'none' is not representable "
                            "as an interaction"
                        ),
                    )
                )
                continue
            kind = (
                rule.behavior.value
                if isinstance(rule.behavior, CrossFilterBehavior)
                else str(rule.behavior)
            )
            for target in rule.target_visual_ids:
                interactions.append(
                    InteractionSpec(
                        name=f"{rule.rule_id}->{target}",
                        source=rule.source_visual_id,
                        target=target,
                        kind=kind,
                    )
                )
        for drill in page.drills:
            interactions.append(
                InteractionSpec(
                    name=drill.drill_id,
                    source=drill.target_visual_id,
                    target=drill.target_visual_id,
                    kind="drill",
                )
            )
        for navigation in page.navigations:
            if (
                navigation.kind is NavigationKind.PAGE_NAV
                and navigation.target_page_id
            ):
                interactions.append(
                    InteractionSpec(
                        name=navigation.action_id,
                        source=navigation.trigger_source_id,
                        target=navigation.target_page_id,
                        kind="page_navigation",
                    )
                )
                continue
            diagnostics.append(
                _unsupported_diagnostic(
                    kind="navigation",
                    name=navigation.action_id,
                    page_id=page.page_id,
                    reason=(
                        f"navigation kind {navigation.kind.value!r} is not "
                        "representable as page_navigation"
                    ),
                )
            )
        for selection in page.selections:
            diagnostics.append(
                _unsupported_diagnostic(
                    kind="selection",
                    name=selection.selection_id,
                    page_id=page.page_id,
                    reason=(
                        "selection contracts are not representable as "
                        "inter-visual render-plan interactions"
                    ),
                )
            )
        for tooltip in page.tooltips:
            diagnostics.append(
                _unsupported_diagnostic(
                    kind="tooltip",
                    name=tooltip.tooltip_id,
                    page_id=page.page_id,
                    reason="tooltip behaviors are not representable in the render plan",
                )
            )
        for filter_condition in page.filters:
            diagnostics.append(
                _unsupported_diagnostic(
                    kind="filter",
                    name=filter_condition.filter_id,
                    page_id=page.page_id,
                    reason=(
                        "filter condition has no source visual; render-plan "
                        "interactions require a source->target visual pair"
                    ),
                )
            )
    for filter_condition in interaction.global_filters:
        diagnostics.append(
            _unsupported_diagnostic(
                kind="filter",
                name=filter_condition.filter_id,
                page_id="",
                reason=(
                    "global filter condition has no source visual; render-plan "
                    "interactions require a source->target visual pair"
                ),
            )
        )
    return interactions

__all__ = [
    "ALLOWED_INTERACTION_KINDS",
    "ALLOWED_VISUAL_KINDS",
    "NATIVE_VISUAL_KINDS",
    "SCHEMA_VERSION",
    "DataVIZRenderPlanCompiler",
    "ForecastSpec",
    "InteractionSpec",
    "RenderPlan",
    "VisualSpec",
]
