from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass, field, replace
from typing import Any

from core.compilers.base import SCHEMA_VERSION as PLAN_SCHEMA_VERSION
from core.compilers.base import DestinationPlan
from core.compilers.render_plan import (
    ANALYSIS_KINDS,
    InteractionSpec,
    RenderPlan,
    VisualSpec,
    _analysis_plan,
    _semantic_filter_scopes,
    _snapshot_visual_query,
    _visual_format_string,
)
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_SCHEMA_VERSION
from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    CrossFilterRule,
    DrillSpec,
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    NavigationAction,
    NavigationKind,
    PageInteractionSpec,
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
from core.contracts.query_ast import QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import DataType, Expression, Field, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode, walk_source_node
from core.importers.powerbi.importer import (
    _pbir_aggregation,
    _pbir_auto_date_levels,
    _pbir_binding_token,
    _pbir_field_tokens,
    _pbir_hierarchy_columns,
    _pbir_hierarchy_level,
    _validate_pbir_projection_identities,
)
from core.importers.powerbi.ir_compiler import PowerBIAstCompiler

_PBIR_VISUAL_KIND: dict[str, str] = {
    **ANALYSIS_KINDS,
    "barChart": "bar",
    "clusteredBarChart": "bar",
    "stackedBarChart": "stacked_bar",
    "hundredPercentStackedBarChart": "percent_stacked_bar",
    "columnChart": "column",
    "clusteredColumnChart": "column",
    "stackedColumnChart": "stacked_column",
    "hundredPercentStackedColumnChart": "percent_stacked_column",
    "lineChart": "line",
    "stackedLineChart": "line",
    "ribbonChart": "ribbon",
    "areaChart": "area",
    "stackedAreaChart": "stacked_area",
    "hundredPercentStackedAreaChart": "area",
    "pieChart": "pie",
    "donutChart": "donut",
    "treemap": "treemap",
    "funnel": "funnel",
    "waterfallChart": "waterfall",
    "lineStackedColumnComboChart": "combo",
    "lineClusteredColumnComboChart": "combo",
    "filledMap": "map",
    "scatterChart": "scatter",
    "card": "card",
    "cardVisual": "card",
    "kpi": "kpi",
    "gauge": "gauge",
    "tableEx": "table",
    "matrix": "matrix",
    "pivotTable": "matrix",
    "map": "map",
    "azureMap": "map",
    "esriVisual": "map",
    "shapeMap": "map",
    "textbox": "text_box",
    "text": "text_box",
    "image": "text_box",
    "slicer": "slicer",
}

_AI_VISUAL_REASON = "Power BI AI visual has no reproducible query translation"
_WINDOW_500 = ("window", 500)
_DATA_REDUCTION_DEFAULTS: dict[str, tuple[str, int | None]] = {
    "tableEx": _WINDOW_500,
    "matrix": _WINDOW_500,
    "pivotTable": _WINDOW_500,
    "slicer": ("window", 200),
    "multiRowCard": ("window", 200),
    "barChart": _WINDOW_500,
    "clusteredBarChart": _WINDOW_500,
    "stackedBarChart": _WINDOW_500,
    "hundredPercentStackedBarChart": _WINDOW_500,
    "columnChart": _WINDOW_500,
    "clusteredColumnChart": _WINDOW_500,
    "stackedColumnChart": _WINDOW_500,
    "hundredPercentStackedColumnChart": _WINDOW_500,
    "lineStackedColumnComboChart": _WINDOW_500,
    "lineClusteredColumnComboChart": _WINDOW_500,
    "ribbonChart": _WINDOW_500,
    "pieChart": ("top", 1000),
    "donutChart": ("top", 1000),
    "filledMap": ("top", 500),
    "shapeMap": ("top", 500),
    "map": ("top", 3500),
    "azureMap": ("top", 30000),
    "funnel": ("top", 3500),
    "treemap": ("top", 500),
    "waterfallChart": ("top", 3500),
    "kpi": ("bottom", 3500),
    "lineChart": ("line_sampling", None),
    "areaChart": ("line_sampling", None),
    "stackedAreaChart": ("line_sampling", None),
    "hundredPercentStackedAreaChart": ("line_sampling", None),
    "scatterChart": ("high_density_sampling", 3500),
}
_SECONDARY_ROLES = frozenset({"series", "color", "column", "tooltip", "size", "label"})

_KIND_TO_INTENT: dict[str, str] = {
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
    "pie": "pie",
    "donut": "donut",
    "treemap": "treemap",
    "funnel": "funnel",
    "waterfall": "waterfall",
    "combo": "combo",
    "scatter": "scatter",
    "map": "map",
    "kpi": "kpi_card",
    "card": "kpi_card",
    "gauge": "gauge",
    "table": "table",
    "matrix": "pivot_matrix",
    "text_box": "text_box",
    "slicer": "slicer_filter",
}

_PROJECTION_ROLE: dict[str, str] = {
    "category": "x_axis",
    "axis": "x_axis",
    "x": "x_axis",
    "y": "y_axis",
    "values": "value",
    "value": "value",
    "data": "value",
    "series": "series",
    "legend": "color",
    "color": "color",
    "colorsaturation": "color",
    "saturation": "color",
    "tooltips": "tooltip",
    "tooltip": "tooltip",
    "size": "size",
    "radius": "size",
    "rows": "row",
    "columns": "column",
    "indicator": "value",
    "trendline": "x_axis",
    "group": "x_axis",
    "location": "x_axis",
    "y2": "comparison_metric",
    "table": "value",
    "analyze": "value",
    "target": "value",
    "explainby": "x_axis",
}

_ROLE_TO_FIELD_ROLE: dict[str, str] = {
    "x_axis": "x_axis",
    "y_axis": "y_axis",
    "value": "value",
    "series": "series",
    "color": "color",
    "size": "size",
    "label": "label",
    "tooltip": "tooltip",
    "row": "row",
    "column": "column",
    "filter_target": "filter_target",
    "comparison_metric": "comparison_metric",
}



@dataclass(frozen=True)
class PowerBIRenderPlanCompilation:
    semantic_model: SemanticModel
    presentation_ir: PresentationIR
    interaction_ir: InteractionIR
    render_plan: DestinationPlan
    notes: tuple[str, ...] = ()


def _as_float(value: Any, default: float = 0.0) -> float:
    try:
        if value is None:
            return default
        return float(value)
    except (TypeError, ValueError):
        return default


def _as_int(value: Any, default: int = 0) -> int:
    coerced = _as_float(value, float(default))
    return int(coerced)


def _visual_kind(visual_type: str) -> str:
    token = str(visual_type or "").strip()
    return _PBIR_VISUAL_KIND.get(token, token or "custom_visual")


def _intent_for(kind: str) -> str:
    return _KIND_TO_INTENT.get(kind, "custom_visual")


def _load_visual_config(raw_payload: Mapping[str, Any] | None) -> dict[str, Any]:
    if not isinstance(raw_payload, Mapping):
        return {}
    config = raw_payload.get("config")
    if isinstance(config, str):
        try:
            config = json.loads(config)
        except (ValueError, TypeError):
            return {}
    return config if isinstance(config, dict) else {}


def _normalize_queryref(ref: str) -> str:
    text = str(ref or "").strip()
    if not text:
        return ""
    wrapper, separator, body = text.partition("(")
    if (
        separator
        and text.endswith(")")
        and wrapper.strip().casefold()
        in {
            "avg",
            "average",
            "count",
            "countnonull",
            "distinctcount",
            "max",
            "min",
            "sum",
        }
    ):
        text = body[:-1].strip()
    if "[" in text and text.endswith("]"):
        return text[text.rindex("[") + 1 : -1].strip().strip("'")
    if "." in text:
        return text.rsplit(".", 1)[1].strip().strip("'")
    return text.strip("'")


def _resolve_ref(name: str, metrics: frozenset[str], field_names: frozenset[str]) -> str | None:
    clean = name.strip()
    if not clean:
        return None
    if clean in metrics:
        return f"measure:{clean}"
    if clean in field_names:
        return f"field:{clean}"
    return None


def _projections(config: Mapping[str, Any]) -> list[tuple[str, str]]:
    single = config.get("singleVisual")
    if not isinstance(single, dict):
        return []
    raw_proj = single.get("projections")
    if not isinstance(raw_proj, dict):
        return []
    pairs: list[tuple[str, str]] = []
    for role, items in raw_proj.items():
        if not isinstance(items, list):
            continue
        for item in items:
            if isinstance(item, dict):
                ref = item.get("queryRef") or item.get("ref")
                if isinstance(ref, str) and ref.strip():
                    pairs.append((str(role), ref))
    return pairs


def column_sort_by(column: SourceNode) -> str | None:
    raw = column.raw_payload if isinstance(column.raw_payload, Mapping) else {}
    properties = raw.get("properties")
    value = raw.get("sortByColumn")
    if value is None and isinstance(properties, Mapping):
        value = properties.get("sortByColumn")
    if not isinstance(value, str):
        return None
    name = value.strip()
    if len(name) >= 2 and name[0] == name[-1] == "'":
        name = name[1:-1].replace("''", "'")
    return name if name and name != column.name else None


def _projection_role(role: str, kind: str) -> str | None:
    name = role.lower()
    if kind == "map" and name in {"latitude", "longitude"}:
        return "row" if name == "latitude" else "column"
    if kind in {"bar", "stacked_bar", "percent_stacked_bar"}:
        name = {"category": "y", "axis": "y", "y": "x"}.get(name, name)
    return _PROJECTION_ROLE.get(name)


def _pbix_bindings(
    items: list[Any],
    kind: str,
    tokens: Mapping[str, list[tuple[str, str]]],
    shadows: frozenset[str],
    measures: Mapping[str, str],
) -> tuple[dict[str, str], dict[str, str]]:
    roles: dict[str, str] = {}
    aggregates: dict[str, str] = {}
    for item in items:
        if not isinstance(item, Mapping) or not all(
            isinstance(item.get(key), str) and item[key]
            for key in ("entity", "property", "role", "kind")
        ):
            return {}, {}
        entity, name = item["entity"], item["property"]
        role = _projection_role(item["role"], kind)
        aggregate = item.get("aggregation")
        if role is None:
            return {}, {}
        if item["kind"] == "Measure" and aggregate is None and measures.get(name) == entity:
            ref = f"measure:{name}"
        elif item["kind"] == "Column":
            qualified = f"{entity}.{name}"
            if qualified in shadows or tokens.get(qualified) != [(entity, name)]:
                return {}, {}
            if aggregate not in (None, "sum", "avg", "count_distinct", "min", "max", "count"):
                return {}, {}
            plain = name not in shadows and tokens.get(name) == [(entity, name)]
            token = name if plain else qualified
            ref = f"field:{token}"
        else:
            return {}, {}
        key = role
        index = 1
        while key in roles:
            index += 1
            key = f"{role}_{index}"
        roles[key] = ref
        if aggregate:
            aggregates[key] = aggregate
    return roles, aggregates


def _bindings(
    config: Mapping[str, Any],
    metrics: frozenset[str],
    field_names: frozenset[str],
    notes: list[str],
    visual_label: str,
    kind: str,
    physical: list[tuple[str, str, str | None]] | None = None,
) -> tuple[dict[str, str], dict[str, str]]:
    roles: dict[str, str] = {}
    aggregates: dict[str, str] = {}
    pairs = (
        [(role, ref, None) for role, ref in _projections(config)] if physical is None else physical
    )
    for role, ref, aggregate in pairs:
        neutral_role = _projection_role(str(role), kind)
        if neutral_role is None:
            notes.append(
                f"{visual_label}: projection role {role!r} has no neutral mapping; skipped"
            )
            continue
        resolved = (
            _resolve_ref(_normalize_queryref(ref), metrics, field_names)
            if physical is None
            else ref
        )
        if resolved is None:
            notes.append(
                f"{visual_label}: projection {role!r} -> {ref!r} not resolvable against model; skipped"
            )
            continue
        if not resolved or any(
            value == resolved and aggregates.get(key) == aggregate for key, value in roles.items()
        ):
            continue
        key = neutral_role
        index = 1
        while key in roles:
            index += 1
            key = f"{neutral_role}_{index}"
        roles[key] = resolved
        if aggregate is not None:
            aggregates[key] = aggregate
    return roles, aggregates


def _geometry(raw_payload: Mapping[str, Any] | None) -> dict[str, Any]:
    src: Mapping[str, Any] = {}
    if isinstance(raw_payload, Mapping):
        visual_container = raw_payload.get("visual_container")
        payload = visual_container if isinstance(visual_container, dict) else raw_payload
        position = payload.get("position")
        src = position if isinstance(position, dict) else payload
    width = _as_float(src.get("width"), 0.0)
    height = _as_float(src.get("height"), 0.0)
    return {
        "x": _as_float(src.get("x"), 0.0),
        "y": _as_float(src.get("y"), 0.0),
        "width": width,
        "height": height,
        "z_index": max(0, _as_int(src.get("z", src.get("zIndex", src.get("tabOrder", 0))), 0)),
        "layout_mode": "tiled",
    }


def _to_visual_geometry(geometry: Mapping[str, Any]) -> VisualGeometry:
    mode_raw = str(geometry.get("layout_mode", "tiled"))
    try:
        layout_mode = ContainerKind(mode_raw)
    except ValueError:
        layout_mode = ContainerKind.TILED
    width = _as_float(geometry.get("width"), 0.0)
    height = _as_float(geometry.get("height"), 0.0)
    return VisualGeometry(
        x=_as_float(geometry.get("x"), 0.0),
        y=_as_float(geometry.get("y"), 0.0),
        width=width,
        height=height,
        z_index=max(0, _as_int(geometry.get("z_index"), 0)),
        layout_mode=layout_mode,
    )


def _visual_query(raw: Mapping[str, Any] | None) -> Mapping[str, Any]:
    visual = raw.get("visual", {}) if isinstance(raw, Mapping) else {}
    query = visual.get("query", {}) if isinstance(visual, Mapping) else {}
    return query if isinstance(query, Mapping) else {}


def _query_state_fields(raw: Mapping[str, Any] | None) -> list[Any]:
    state = _visual_query(raw).get("queryState", {})
    return (
        [
            item.get("field")
            for bucket in state.values()
            if isinstance(bucket, Mapping)
            for item in bucket.get("projections", [])
            if isinstance(item, Mapping)
        ]
        if isinstance(state, Mapping)
        else []
    )


def _pbir_reference(
    field: Mapping[str, Any],
    tokens: Mapping[str, list[tuple[str, str]]],
    shadows: frozenset[str],
    levels: Mapping[tuple[str, ...], tuple[str, str] | None],
) -> str:
    kind = next(iter(field))
    body = field[kind]
    if kind == "HierarchyLevel":
        target = levels.get(_pbir_hierarchy_level(body))
        if target is None:
            raise ValueError(
                "Unsupported PBIR projection: HierarchyLevel has no declared physical column"
            )
        token = _pbir_binding_token(*target, tokens, shadows, qualify_shadowed=True)
        return f"field:{token}"
    if kind == "Aggregation":
        entity, name, _operation = _pbir_aggregation(body)
        return f"field:{_pbir_binding_token(entity, name, tokens, shadows, qualify_shadowed=True)}"
    name = body["Property"]
    if kind == "Measure":
        return f"measure:{name}"
    entity = body["Expression"]["SourceRef"]["Entity"]
    return f"field:{_pbir_binding_token(entity, name, tokens, shadows)}"


def _auto_date_part(table: SourceNode, name: str, date: str, depth: int = 0) -> str | None:
    matches = [
        child
        for child in table.children
        if child.origin_tag == "calculated_column" and child.name == name
    ]
    if len(matches) != 1 or depth > 2:
        return None
    text = " ".join(str(matches[0].attributes.get("expression", "")).split())
    parts = {f"YEAR([{date}])": "year", f"MONTH([{date}])": "month", f"DAY([{date}])": "day"}
    if text in parts:
        return parts[text]
    quarter = ("INT(([", "] + 2) / 3)")
    if text.startswith(quarter[0]) and text.endswith(quarter[1]):
        inner = text[len(quarter[0]) : -len(quarter[1])]
        return "quarter" if _auto_date_part(table, inner, date, depth + 1) == "month" else None
    label = ('"Qtr " & [', "]")
    if text.startswith(label[0]) and text.endswith(label[1]):
        inner = text[len(label[0]) : -len(label[1])]
        return "quarter_label" if _auto_date_part(table, inner, date, depth + 1) == "quarter" else None
    return None


def _auto_date_expression(part: str, source: Expression) -> Expression:
    if part != "quarter_label":
        return Expression(kind="func", name=part, data_type=DataType.INTEGER, children=(source,))
    quarter = Expression(
        kind="func", name="quarter", data_type=DataType.INTEGER, children=(source,)
    )
    text = Expression(kind="func", name="to_string", data_type=DataType.STRING, children=(quarter,))
    prefix = Expression(kind="literal", value="Qtr ", data_type=DataType.STRING)
    label = Expression(kind="binary", op="concat", data_type=DataType.STRING, children=(prefix, text))
    blank = Expression(kind="func", name="is_blank", data_type=DataType.BOOLEAN, children=(source,))
    missing = Expression(kind="literal", value=None, data_type=DataType.STRING)
    return Expression(
        kind="conditional", data_type=DataType.STRING, children=(blank, missing, label)
    )


def _pbir_level_targets(
    source_ast: SourceAST, model: SemanticModel
) -> tuple[dict[tuple[str, ...], tuple[str, str] | None], dict[str, list[Field]]]:
    nodes = list(walk_source_node(source_ast.root))
    targets: dict[tuple[str, ...], tuple[str, str] | None] = {
        key: None if column is None else (key[0], column)
        for key, column in _pbir_hierarchy_columns(nodes).items()
    }
    referenced = {
        _pbir_hierarchy_level(field["HierarchyLevel"])
        for node in nodes
        if node.kind is NodeKind.VISUAL
        for field in _query_state_fields(node.raw_payload)
        if isinstance(field, Mapping) and "HierarchyLevel" in field
    }
    tables: dict[str, list[SourceNode]] = {}
    for node in nodes:
        if node.origin_tag == "table":
            tables.setdefault(node.name, []).append(node)
    fields = {
        (entity.name, item.name): item for entity in model.entities for item in entity.fields
    }
    derived: dict[str, list[Field]] = {}
    for key, resolved in _pbir_auto_date_levels(nodes).items():
        targets[key] = None if resolved is None else resolved[:2]
        local_tables = tables.get(resolved[0], []) if resolved is not None else []
        if resolved is None or key not in referenced or len(local_tables) != 1:
            continue
        fact, column, _variation, _hierarchy, level = key
        local, target, date = resolved
        part = _auto_date_part(local_tables[0], target, date)
        source = fields.get((fact, column))
        declared = fields.get((local, target))
        expected = DataType.STRING if part == "quarter_label" else DataType.INTEGER
        if part is None or source is None or declared is None or declared.data_type != expected:
            continue
        name = f"{column} {level}"
        field = Field(
            name=name,
            data_type=expected,
            hidden=True,
            description=f"Power BI auto-date level {local}.{target}",
            expression=_auto_date_expression(
                part,
                Expression(kind="field_ref", entity=fact, name=column, data_type=source.data_type),
            ),
        )
        existing = fields.get((fact, name))
        if existing is None:
            fields[(fact, name)] = field
            derived.setdefault(fact, []).append(field)
        if fields[(fact, name)] == field:
            targets[key] = (fact, name)
    return targets, derived


def _pbir_field_aggregate(field: Mapping[str, Any]) -> str | None:
    return _pbir_aggregation(field["Aggregation"])[2] if "Aggregation" in field else None


def _pbir_bindings(
    raw: Mapping[str, Any] | None,
    tokens: Mapping[str, list[tuple[str, str]]],
    shadows: frozenset[str],
    levels: Mapping[tuple[str, ...], tuple[str, str] | None],
) -> list[tuple[str, str, str | None]] | None:
    state = _visual_query(raw).get("queryState")
    if not isinstance(state, Mapping) or not state:
        return None
    return [
        (
            role,
            _pbir_reference(item["field"], tokens, shadows, levels),
            _pbir_field_aggregate(item["field"]),
        )
        for role, bucket in state.items()
        for item in bucket["projections"]
    ]


def _group_ref_targets(raw: Mapping[str, Any] | None) -> list[tuple[str, str] | None]:
    targets: list[tuple[str, str] | None] = []
    for projected in _query_state_fields(raw):
        if not isinstance(projected, Mapping) or "GroupRef" not in projected:
            continue
        body = projected["GroupRef"]
        entity: Any = body
        for key in ("Expression", "SourceRef", "Entity"):
            entity = entity.get(key) if isinstance(entity, Mapping) else None
        name = body.get("Property") if isinstance(body, Mapping) else None
        targets.append(
            (entity, name) if isinstance(entity, str) and isinstance(name, str) else None
        )
    return targets


def _executable(expression: Expression | None) -> bool:
    pending = [expression]
    while pending:
        node = pending.pop()
        if node is None or node.kind == "opaque":
            return False
        pending.extend(node.children)
    return True


def _sort_keys(
    raw: Mapping[str, Any] | None,
    roles: Mapping[str, str],
    aggregates: Mapping[str, str],
    kind: str,
    notes: list[str],
    visual_label: str,
    tokens: Mapping[str, list[tuple[str, str]]],
    shadows: frozenset[str],
    levels: Mapping[tuple[str, ...], tuple[str, str] | None],
) -> list[SortKey]:
    query = _visual_query(raw)
    definition = query.get("sortDefinition")
    if definition is None:
        if kind in {"bar", "stacked_bar", "percent_stacked_bar"}:
            notes.append(
                f"{visual_label}: Power BI implicit sort is unavailable; input order preserved"
            )
        return []
    fields = _query_state_fields(raw)
    items = definition.get("sort") if isinstance(definition, Mapping) else None
    keys: list[SortKey] = []
    for item in items if isinstance(items, list) else [None]:
        field = item.get("field") if isinstance(item, Mapping) else None
        direction = item.get("direction") if isinstance(item, Mapping) else None
        expression_kind = (
            next(iter(field), "") if isinstance(field, Mapping) and len(field) == 1 else ""
        )
        reference_kind = {
            "Aggregation": "field",
            "Column": "field",
            "GroupRef": "field",
            "HierarchyLevel": "field",
            "Measure": "measure",
        }.get(expression_kind)
        if (
            not isinstance(field, Mapping)
            or field not in fields
            or direction not in ("Ascending", "Descending")
            or reference_kind is None
        ):
            notes.append(
                f"{visual_label}: unsupported PBIR sort preserved in SourceAST; no partial order applied"
            )
            return []
        reference = _pbir_reference(field, tokens, shadows, levels)
        if {aggregates.get(role) for role, ref in roles.items() if ref == reference} != {
            _pbir_field_aggregate(field)
        }:
            notes.append(
                f"{visual_label}: unsupported PBIR sort preserved in SourceAST; no partial order applied"
            )
            return []
        name = reference.split(":", 1)[1]
        keys.append(
            SortKey(
                Expression(kind=f"{reference_kind}_ref", name=name),
                direction="asc" if direction == "Ascending" else "desc",
            )
        )
    if len({(key.expression.kind, key.expression.name) for key in keys}) != len(keys):
        notes.append(
            f"{visual_label}: repeated PBIR sort key preserved in SourceAST; no partial order applied"
        )
        return []
    return keys


def _pbix_sort_keys(
    order: Any, roles: Mapping[str, str], aggregates: Mapping[str, str]
) -> list[SortKey] | None:
    if not isinstance(order, list) or not order:
        return None
    entries = list(roles.items())
    keys: list[SortKey] = []
    for item in order:
        index = item.get("index") if isinstance(item, Mapping) else None
        direction = item.get("direction") if isinstance(item, Mapping) else None
        if type(index) is not int or not 0 <= index < len(entries) or direction not in ("asc", "desc"):
            return None
        role, reference = entries[index]
        if any(
            other == reference and aggregates.get(name) != aggregates.get(role)
            for name, other in entries
        ):
            return None
        kind, name = reference.split(":", 1)
        keys.append(SortKey(Expression(kind=f"{kind}_ref", name=name), direction=direction))
    if len({(key.expression.kind, key.expression.name) for key in keys}) != len(keys):
        return None
    return keys


def _data_reduction(
    pbir_type: str,
    roles: Mapping[str, str],
    aggregates: Mapping[str, str],
    saved: Any,
    ordered: bool,
) -> dict[str, Any]:
    dimensions = [
        role for role, ref in roles.items() if ref.startswith("field:") and role not in aggregates
    ]
    default = _DATA_REDUCTION_DEFAULTS.get(pbir_type)
    if not dimensions:
        return {}
    if isinstance(saved, Mapping):
        algorithm, count, source = saved.get("algorithm"), saved.get("count"), "saved"
        secondary = saved.get("secondary") is True
        if count is None:
            count = default[1] if default is not None and default[1] is not None else 1000
    elif default is not None:
        (algorithm, count), source, secondary = default, "documented_default", False
    else:
        return {}
    secondary = secondary or any(
        (role.rpartition("_")[0] if role.rpartition("_")[2].isdigit() else role)
        in _SECONDARY_ROLES
        for role in dimensions
    )
    reduction: dict[str, Any] = {"algorithm": algorithm, "count": count, "source": source}
    if algorithm not in ("top", "window"):
        reason = "data reduction algorithm has no exact query translation"
    elif secondary:
        reason = "data reduction over several grouping axes has no exact query translation"
    elif len(dimensions) > 1 and pbir_type != "tableEx":
        reason = "data reduction over a grouping hierarchy has no exact query translation"
    elif not ordered:
        reason = "data reduction without a source sort has no deterministic query translation"
    else:
        reduction.update(applied=True, paged=algorithm == "window")
        return {"data_reduction": reduction, "query_limit": count}
    reduction.update(applied=False, reason=reason)
    return {"data_reduction": reduction}


def _build_query(
    roles: Mapping[str, str],
    model_name: str,
    sort_by: list[SortKey],
) -> QuerySpec | None:
    if not roles:
        return None
    select: list[SelectItem] = []
    group_by: list[Expression] = []
    seen: set[str] = set()
    for ref in roles.values():
        if ref in seen or ":" not in ref:
            continue
        seen.add(ref)
        kind, name = ref.split(":", 1)
        if kind == "measure":
            select.append(SelectItem(Expression(kind="measure_ref", name=name), alias=name))
        elif kind == "field":
            expr = Expression(kind="field_ref", name=name)
            select.append(SelectItem(expr, alias=name))
            group_by.append(expr)
    if not select:
        return None
    return QuerySpec(
        from_datasource=model_name,
        select=select,
        group_by=group_by,
        sort_by=sort_by,
    )


def _to_presentation_visual(
    visual: VisualSpec,
    pbir_type: str,
    metric_formats: Mapping[str, str],
    aggregates: Mapping[str, str],
    sort_columns: Mapping[str, str],
) -> VisualPresentation:
    intent = VisualIntentKind(_intent_for(visual.kind))
    sort_keys = visual.query.sort_by if visual.query else []
    sort_by_ref = {
        f"{'measure' if key.expression.kind == 'measure_ref' else 'field'}:{key.expression.name}": (
            index,
            key.direction,
        )
        for index, key in enumerate(sort_keys)
    }
    bindings: list[DataBinding] = []
    binding_priority: dict[str, int] = {}
    hidden_sorts: dict[str, str] = {}
    for idx, (role, ref) in enumerate(visual.data_roles.items()):
        field_role_str = _ROLE_TO_FIELD_ROLE.get(role)
        if field_role_str is None and role.rpartition("_")[2].isdigit():
            field_role_str = _ROLE_TO_FIELD_ROLE.get(role.rpartition("_")[0])
        if field_role_str is None:
            continue
        field_name = ref.split(":", 1)[1] if ":" in ref else ref
        priority, sort_order = sort_by_ref.get(ref, (len(sort_keys), None))
        binding_id = f"{visual.name}::{role}_{idx}"
        binding_priority[binding_id] = priority
        if sort_order is not None and aggregates.get(role) is None and ref in sort_columns:
            hidden_sorts[binding_id] = sort_columns[ref]
        bindings.append(
            DataBinding(
                binding_id=binding_id,
                field_name=field_name,
                role=FieldRole(field_role_str),
                aggregation=aggregates.get(role),
                format_string=metric_formats.get(ref) or None,
                sort_order=sort_order,
            )
        )
    return VisualPresentation(
        visual_id=visual.name,
        intent=intent,
        title=visual.title,
        geometry=_to_visual_geometry(visual.geometry),
        bindings=tuple(sorted(bindings, key=lambda binding: binding_priority[binding.binding_id])),
        properties={
            **({"pbir_visual_type": pbir_type} if pbir_type else {}),
            **({"sort_by_columns": hidden_sorts} if hidden_sorts else {}),
        },
    )


_FILTER_MISSING = object()


def _ci_get(mapping: Mapping[str, Any], key: str) -> Any:
    if key in mapping:
        return mapping[key]
    folded = key.casefold()
    for candidate, value in mapping.items():
        if isinstance(candidate, str) and candidate.casefold() == folded:
            return value
    return None


def _filter_query_payload(raw: Mapping[str, Any]) -> Mapping[str, Any]:
    nested = _ci_get(raw, "filter")
    return nested if isinstance(nested, Mapping) else raw


def _filter_column(value: Any, aliases: Mapping[str, str]) -> str | None:
    if not isinstance(value, Mapping) or len(value) != 1:
        return None
    column = value.get("Column")
    if not isinstance(column, Mapping) or len(column) != 2:
        return None
    prop, expr = column.get("Property"), column.get("Expression")
    if (
        not isinstance(prop, str)
        or not prop
        or prop.strip() != prop
        or not isinstance(expr, Mapping)
        or len(expr) != 1
    ):
        return None
    source = expr.get("SourceRef")
    if not isinstance(source, Mapping) or len(source) != 1:
        return None
    alias = source.get("Source")
    entity = aliases.get(alias) if isinstance(alias, str) else source.get("Entity")
    return f"{entity}.{prop}" if isinstance(entity, str) and entity.strip() else None


def _filter_bindings(raw: Mapping[str, Any]) -> tuple[dict[str, str], str | None] | None:
    payload = _filter_query_payload(raw)
    aliases: dict[str, str] = {}
    sources = payload.get("From", payload.get("from"))
    if isinstance(sources, list):
        for source in sources:
            if not isinstance(source, Mapping):
                return None
            alias, entity = source.get("Name"), source.get("Entity")
            kind = source.get("Type")
            if (
                not isinstance(alias, str)
                or not alias.strip()
                or alias in aliases
                or not isinstance(entity, str)
                or not entity.strip()
                or (kind is not None and (type(kind) is not int or kind != 0))
            ):
                return None
            aliases[alias] = entity
    card = None
    for key in ("field", "expression"):
        if key in raw:
            target = _filter_column(raw[key], aliases)
            if not target or (card and target != card):
                return None
            card = target
    if "target" in payload:
        target = payload["target"]
        if not isinstance(target, Mapping) or set(target) != {"table", "column"}:
            return None
        if not all(isinstance(item, str) and item.strip() for item in target.values()):
            return None
        name = f"{target['table']}.{target['column']}"
        if card and card != name:
            return None
        card = name
    return aliases, card


def _decode_pbir_literal(value: Any) -> Any:
    if not isinstance(value, str):
        return value
    token = value.strip()
    lowered = token.casefold()
    if lowered == "null":
        return None
    if lowered == "true":
        return True
    if lowered == "false":
        return False
    if len(token) >= 2 and token[0] == "'" and token[-1] == "'":
        return token[1:-1].replace("''", "'")
    if len(token) > 1 and token[-1] in {"L", "l"}:
        try:
            return int(token[:-1])
        except ValueError:
            return token
    if len(token) > 1 and token[-1] in {"D", "d", "M", "m"}:
        try:
            return float(token[:-1])
        except ValueError:
            return token
    return token


def _literal_of(entry: Any) -> Any:
    if isinstance(entry, (str, int, float, bool)) or entry is None:
        return _decode_pbir_literal(entry)
    if isinstance(entry, list):
        if len(entry) != 1:
            return _FILTER_MISSING
        return _literal_of(entry[0])
    if not isinstance(entry, Mapping) or len(entry) != 1:
        return _FILTER_MISSING
    literal = _ci_get(entry, "Literal")
    if isinstance(literal, Mapping) and len(literal) == 1:
        value = _ci_get(literal, "Value")
        if value is not None or any(
            isinstance(k, str) and k.casefold() == "value" for k in literal
        ):
            return _decode_pbir_literal(value)
    expr = _ci_get(entry, "expr")
    if isinstance(expr, Mapping):
        literal = _ci_get(expr, "literal")
        if isinstance(literal, Mapping):
            value = _ci_get(literal, "value")
            if value is not None:
                return _decode_pbir_literal(value)
    return _FILTER_MISSING


def _native_filter_clauses(raw: Mapping[str, Any]) -> list[Mapping[str, Any]] | None:
    payload = _filter_query_payload(raw)
    where = _ci_get(payload, "Where")
    if not isinstance(where, list) or not where:
        return None
    atoms: list[Mapping[str, Any]] = []
    for clause in where:
        if not isinstance(clause, Mapping):
            return None
        condition = _ci_get(clause, "Condition")
        if not isinstance(condition, Mapping):
            return None
        pending: list[Mapping[str, Any]] = [condition]
        while pending:
            current = pending.pop()
            if len(current) != 1 or len(pending) > 32 or len(atoms) >= 256:
                return None
            and_body = _ci_get(current, "And")
            if isinstance(and_body, Mapping):
                if len(and_body) != 2:
                    return None
                left = _ci_get(and_body, "Left")
                right = _ci_get(and_body, "Right")
                if not isinstance(left, Mapping) or not isinstance(right, Mapping):
                    return None
                pending.append(right)
                pending.append(left)
            else:
                atoms.append(current)
    return atoms if atoms else None


_SPAN_UNITS = ("day", "week", "month", "year")
_EMBEDDED_UNITS = (
    "day",
    "week",
    "calendar_week",
    "month",
    "calendar_month",
    "year",
    "calendar_year",
)


def _date_span(value: Any) -> tuple[int, list[tuple[int, int]]] | None:
    if not isinstance(value, dict) or set(value) != {"DateSpan"}:
        return None
    span = value["DateSpan"]
    if not isinstance(span, dict) or set(span) != {"Expression", "TimeUnit"}:
        return None
    unit = span["TimeUnit"]
    if type(unit) is not int or not 0 <= unit <= 3:
        return None
    expr = span["Expression"]
    shifts = []
    while isinstance(expr, dict) and set(expr) == {"DateAdd"}:
        add = expr["DateAdd"]
        if (
            len(shifts) >= 3
            or not isinstance(add, dict)
            or set(add) != {"Expression", "Amount", "TimeUnit"}
        ):
            return None
        amount, step = add["Amount"], add["TimeUnit"]
        if type(amount) is not int or type(step) is not int or not 0 <= step <= 3:
            return None
        shifts.append((amount, step))
        expr = add["Expression"]
    return (unit, shifts) if expr == {"Now": {}} else None


def _relative_bounds(low: Any, high: Any) -> tuple[Any, ...] | None:
    start, end = _date_span(low), _date_span(high)
    if not start or not end or start[0] != end[0]:
        return None
    span, left = start
    right = end[1]
    unit = "calendar_" + _SPAN_UNITS[span] if span else "day"
    if not left and not right:
        return "this", 1, unit, True
    if span:
        if len(left) == 1 and left[0][1] == span and right == [(-1, span)]:
            return "last", -left[0][0], unit, False
        if len(right) == 1 and right[0][1] == span and left == [(1, span)]:
            return "next", right[0][0], unit, False
        return None
    match left, right:
        case [(n, u), (1, 0)], []:
            return "last", -n, _SPAN_UNITS[u], True
        case [(n, u)], [(-1, 0)]:
            return "last", -n, _SPAN_UNITS[u], False
        case [], [(-1, 0), (n, u)]:
            return "next", n, _SPAN_UNITS[u], True
        case [(1, 0)], [(-1, 0), (n, u), (1, 0)]:
            return "next", n, _SPAN_UNITS[u], False
        case [(n, 0)], [] if n < 0:
            return "last", 1 - n, "day", True
        case [], [(n, 0)] if n > 0:
            return "next", n + 1, "day", True
        case [(1, 0)], [(n, 0)] if n > 0:
            return "next", n, "day", False
    return None


def _embedded_filter(payload: Mapping[str, Any]) -> tuple[str, tuple[Any, ...]] | None:
    kind = payload.get("filterType", payload.get("type"))
    schema = payload.get("$schema")
    if (
        type(kind) not in (int, str)
        or any(key in payload for key in ("anchor", "anchorDate", "Where", "where"))
        or ("$schema" in payload and not isinstance(schema, str))
    ):
        return None
    if kind in (0, "Advanced", "advanced"):
        if (schema is not None and not schema.endswith("#advanced")) or any(
            key in payload for key in ("value", "includeToday", "timeUnitType", "timeUnitsCount")
        ):
            return None
        if "conditions" in payload:
            if "operator" in payload or payload["conditions"] != [{"operator": "IsNotBlank"}]:
                return None
        elif payload.get("operator") != "IsNotBlank" or "value" in payload:
            return None
        return "is_not_null", ()
    if kind not in (4, "RelativeDate") or (
        schema is not None and not schema.endswith("#relativeDate")
    ):
        return None
    op, unit = payload.get("operator"), payload.get("timeUnitType")
    if type(op) not in (int, str) or type(unit) is not int or not 0 <= unit <= 6:
        return None
    direction = {
        0: "last",
        1: "this",
        2: "next",
        "InLast": "last",
        "InThis": "this",
        "InNext": "next",
    }.get(op)
    if not direction or "conditions" in payload:
        return None
    return "relative_date", (
        direction,
        payload.get("timeUnitsCount"),
        _EMBEDDED_UNITS[unit],
        payload.get("includeToday"),
    )


def _native_condition_semantics(
    condition: Mapping[str, Any],
    aliases: Mapping[str, str],
    card: str | None,
) -> tuple[str, str, tuple[Any, ...]] | None:
    not_body = _ci_get(condition, "Not")
    negated = isinstance(not_body, Mapping)
    if isinstance(not_body, Mapping):
        expression = _ci_get(not_body, "Expression")
        if len(not_body) != 1 or not isinstance(expression, Mapping) or len(expression) != 1:
            return None
        condition = expression
    kind, body = next(iter(condition.items()))
    kind = kind.casefold()
    if not isinstance(body, Mapping):
        return None
    members = {key.casefold(): value for key, value in body.items()}
    if len(members) != len(body):
        return None
    if kind == "in":
        explicit = "expressions" in members
        expressions = members.pop("expressions", None)
        if explicit and (not isinstance(expressions, list) or len(expressions) != 1):
            return None
        operand = expressions[0] if expressions else None
    else:
        key = "expression" if kind == "between" else "left"
        explicit = key in members
        operand = members.pop(key, None)
    target = _filter_column(operand, aliases) if explicit else card
    if not target or (card and target != card):
        return None
    if kind == "in" and set(members) == {"values"}:
        rows = members["values"]
        if not isinstance(rows, list) or not rows:
            return None
        values = tuple(_literal_of(entry) for entry in rows)
        if any(item is _FILTER_MISSING or isinstance(item, (list, dict)) for item in values):
            return None
        if negated and values == (None,):
            if not explicit:
                return None
            return target, "is_not_null", ()
        return target, "not_in" if negated else "in", values
    if kind == "between" and not negated and set(members) == {"lowerbound", "upperbound"}:
        low, high = members["lowerbound"], members["upperbound"]
        bounds = _relative_bounds(low, high)
        if bounds is not None:
            return (target, "relative_date", bounds) if operand is not None else None
        values = (_literal_of(low), _literal_of(high))
        if any(v is _FILTER_MISSING or v is None or isinstance(v, (list, dict)) for v in values):
            return None
        return target, "between", values
    right = _literal_of(members.get("right"))
    if right is _FILTER_MISSING or isinstance(right, (list, dict)):
        return None
    if kind == "comparison" and set(members) == {"comparisonkind", "right"}:
        comparison = members["comparisonkind"]
        if type(comparison) is not int:
            return None
        if right is None:
            raw = members["right"]
            if (
                negated
                and comparison == 0
                and operand is not None
                and isinstance(raw, Mapping)
                and len(raw) == 1
                and isinstance(_ci_get(raw, "Literal"), Mapping)
            ):
                return target, "is_not_null", ()
            return None
        if comparison == 0:
            return target, "not_equals" if negated else "equals", (right,)
        if not negated and comparison in (1, 3):
            return target, "greater_than" if comparison == 1 else "less_than", (right,)
    if kind in ("contains", "startswith") and set(members) == {"right"} and right is not None:
        op = "contains" if kind == "contains" else "starts_with"
        return target, "not_" + op if negated else op, (right,)
    return None


def _native_filter_semantics(
    raw: Mapping[str, Any],
) -> list[tuple[str, str, tuple[Any, ...]]] | None:
    bindings = _filter_bindings(raw)
    if (
        bindings is None
        or raw.get("type") == "RelativeTime"
        or raw.get("filterType") in (7, "RelativeTime")
        or "anchor" in raw
        or "anchorDate" in raw
    ):
        return None
    aliases, card = bindings
    payload = _filter_query_payload(raw)
    if any(
        key in payload
        for key in (
            "timeUnitType",
            "conditions",
            "includeToday",
            "anchor",
            "anchorDate",
            "operator",
        )
    ):
        descriptor = _embedded_filter(payload)
        if card and descriptor:
            return [(card, descriptor[0], descriptor[1])]
        return None
    clauses = _native_filter_clauses(raw)
    if not clauses:
        return None
    resolved = []
    for condition in clauses:
        semantics = _native_condition_semantics(condition, aliases, card)
        if semantics is None:
            return None
        resolved.append(semantics)
    return resolved


def _unapplied_filter_card(raw: Mapping[str, Any]) -> bool:
    return (
        isinstance(raw.get("type"), str)
        and isinstance(raw.get("field", raw.get("expression")), Mapping)
        and raw.get("filter") is None
        and "operator" not in raw
        and "conditions" not in raw
        and _ci_get(raw, "Where") is None
    )


def _filter_conditions(
    node: SourceNode,
    notes: list[str],
    *,
    scope: FilterScope,
    target_visual_ids: tuple[str, ...] = (),
    is_interactive_slicer: bool = False,
    filter_id: str | None = None,
) -> list[FilterCondition] | None:
    raw = node.raw_payload if isinstance(node.raw_payload, dict) else {}
    name = (
        _ci_get(raw, "displayName")
        or _ci_get(raw, "name")
        or _ci_get(raw, "filterId")
        or node.name
        or node.node_id
    )
    if _unapplied_filter_card(raw):
        return []
    entries = _native_filter_semantics(raw)
    if not entries:
        notes.append(f"filter {name!r}: raw predicate preserved; no exact InteractionIR operator")
        return None
    base_id = filter_id or node.node_id
    multi = len(entries) > 1
    try:
        return [
            FilterCondition(
                filter_id=f"{base_id}::{idx}" if multi else base_id,
                name=str(name),
                target_field=target,
                operator=FilterOperator(operator),
                values=values,
                scope=scope,
                target_visual_ids=target_visual_ids,
                is_interactive_slicer=is_interactive_slicer,
            )
            for idx, (target, operator, values) in enumerate(entries)
        ]
    except ValueError:
        notes.append(f"filter {name!r}: raw predicate preserved; no exact InteractionIR operator")
        return None


@dataclass(frozen=True)
class _PowerBIView:
    pages: list[SourceNode] = field(default_factory=list)
    filters: list[SourceNode] = field(default_factory=list)
    security_roles: list[SourceNode] = field(default_factory=list)


def _build_view(ast: SourceAST) -> _PowerBIView:
    nodes = list(walk_source_node(ast.root))
    return _PowerBIView(
        pages=[n for n in nodes if n.kind is NodeKind.PAGE and n.origin_tag == "page"],
        filters=[n for n in nodes if n.kind is NodeKind.FILTER and n.origin_tag == "filter"],
        security_roles=[n for n in nodes if n.origin_tag == "security_role"],
    )


def _page_filters(page: SourceNode) -> list[SourceNode]:
    return [child for child in page.children if child.kind is NodeKind.FILTER]


def _page_visuals(page: SourceNode) -> list[SourceNode]:
    return [child for child in page.children if child.kind is NodeKind.VISUAL]


def _visual_filters(visual: SourceNode) -> list[SourceNode]:
    return [child for child in visual.children if child.kind is NodeKind.FILTER]


def _page_cross_filter_rules(
    page: SourceNode,
    native_to_neutral: Mapping[str, str],
    notes: list[str],
) -> tuple[list[CrossFilterRule], set[str]]:
    raw = page.raw_payload if isinstance(page.raw_payload, Mapping) else {}
    items = _ci_get(raw, "visualInteractions")
    if not isinstance(items, list):
        return [], set()

    rules: list[CrossFilterRule] = []
    configured_sources: set[str] = set()
    behavior_map = {
        "datafilter": CrossFilterBehavior.FILTER,
        "highlightfilter": CrossFilterBehavior.HIGHLIGHT,
        "nofilter": CrossFilterBehavior.NONE,
    }
    page_id = _page_id(page)
    for idx, item in enumerate(items):
        if not isinstance(item, Mapping):
            notes.append(
                f"page {page_id!r}: visualInteraction[{idx}] is not an object; preserved raw"
            )
            continue
        source_native = str(_ci_get(item, "source") or "").strip()
        target_native = str(_ci_get(item, "target") or "").strip()
        type_token = str(_ci_get(item, "type") or "").strip()
        if source_native:
            configured_sources.add(source_native)
        if not source_native or not target_native:
            notes.append(
                f"page {page_id!r}: visualInteraction[{idx}] lacks source/target; preserved raw"
            )
            continue
        source = native_to_neutral.get(source_native)
        target = native_to_neutral.get(target_native)
        if source is None or target is None:
            notes.append(
                f"page {page_id!r}: visualInteraction[{idx}] references unknown visual; preserved raw"
            )
            continue
        if type_token.casefold() == "default":
            notes.append(
                f"page {page_id!r}: visualInteraction[{idx}] uses PBIR Default semantics; preserved raw"
            )
            continue
        behavior = behavior_map.get(type_token.casefold())
        if behavior is None:
            notes.append(
                f"page {page_id!r}: visualInteraction[{idx}] type {type_token!r} unsupported; preserved raw"
            )
            continue
        rules.append(
            CrossFilterRule(
                rule_id=f"{page_id}::pbir_interaction_{idx}",
                source_visual_id=source,
                target_visual_ids=(target,),
                behavior=behavior,
            )
        )
    return rules, configured_sources


def _visual_type(visual: SourceNode) -> str:
    token = visual.attributes.get("visual_type")
    return str(token) if isinstance(token, str) else ""


_DRILLTHROUGH_FIELD_UNAVAILABLE = "drillthrough field is unavailable"


def _pbix_action(raw: Any) -> Mapping[str, Any] | None:
    action = raw.get("pbix_action") if isinstance(raw, Mapping) else None
    return action if isinstance(action, Mapping) else None


def _lower_pbix_action(
    action: Mapping[str, Any],
    page_ids: frozenset[str],
    field_tokens: Mapping[str, list[tuple[str, str]]],
    shadows: frozenset[str],
) -> tuple[str, str | None, tuple[str, ...]]:
    reason = action.get("reason")
    if isinstance(reason, str):
        raise ValueError(reason)
    target = action.get("target_page")
    target = target if isinstance(target, str) else None
    known = target is not None and target in page_ids
    kind = action.get("kind")
    kind = kind if isinstance(kind, str) else None
    if kind == "back":
        return "back", None, ()
    if kind == "page" and known:
        return "page_nav", target, ()
    if kind == "bookmark" and (target is None or known):
        return "bookmark", target, ()
    if kind == "drillthrough" and known:
        levels: list[str] = []
        fields = action.get("fields")
        for item in fields if isinstance(fields, list) else ():
            entity = item.get("entity") if isinstance(item, Mapping) else None
            name = item.get("property") if isinstance(item, Mapping) else None
            if not isinstance(entity, str) or not isinstance(name, str):
                raise ValueError(_DRILLTHROUGH_FIELD_UNAVAILABLE)
            try:
                token = _pbir_binding_token(entity, name, field_tokens, shadows)
            except ValueError:
                raise ValueError(_DRILLTHROUGH_FIELD_UNAVAILABLE) from None
            if token not in levels:
                levels.append(token)
        if not levels:
            raise ValueError(_DRILLTHROUGH_FIELD_UNAVAILABLE)
        return "drillthrough", target, tuple(levels)
    if kind in {"page", "bookmark", "drillthrough"}:
        raise ValueError("target page is unavailable")
    raise ValueError("action kind is unsupported")


def _page_width(page: SourceNode) -> float:
    width = _as_float(page.attributes.get("width"), 0.0)
    return width if width > 0.0 else 1280.0


def _page_height(page: SourceNode) -> float:
    height = _as_float(page.attributes.get("height"), 0.0)
    return height if height > 0.0 else 720.0


def _page_id(page: SourceNode) -> str:
    raw_id = page.attributes.get("page_id")
    return str(raw_id) if isinstance(raw_id, str) and raw_id else page.name


class PowerBIRenderPlanCompiler:
    def __init__(self) -> None:
        self._semantic_compiler = PowerBIAstCompiler()

    @property
    def destination(self) -> str:
        return "dataviz_render"

    def compile(self, source_ast: SourceAST) -> PowerBIRenderPlanCompilation:
        from core.compilers.powerbi.rust_compiler import dispatch

        return dispatch(self, source_ast)

    def _prepare(self, source_ast: SourceAST) -> tuple[SemanticModel, list[str]]:
        if not isinstance(source_ast, SourceAST):
            raise TypeError("source_ast must be a SourceAST")
        if source_ast.origin_kind is not OriginKind.POWER_BI:
            raise ValueError(
                f"PowerBIRenderPlanCompiler expects a power_bi SourceAST, "
                f"got {source_ast.origin_kind!r}"
            )
        source_ast.validate()
        _validate_pbir_projection_identities(source_ast.root)
        model, notes = self._semantic_compiler.compile_with_notes(source_ast)
        _targets, derived = _pbir_level_targets(source_ast, model)
        if derived:
            model = replace(
                model,
                entities=[
                    replace(entity, fields=[*entity.fields, *derived.get(entity.name, [])])
                    for entity in model.entities
                ],
            )
        return model, notes

    def _python_compile(
        self,
        source_ast: SourceAST,
        model: SemanticModel,
        semantic_notes: list[str],
    ) -> PowerBIRenderPlanCompilation:
        notes: list[str] = []
        notes.extend(semantic_notes)

        metrics = frozenset(m.name for m in model.metrics)
        measures: dict[str, str] = {}
        metric_formats = {f"measure:{m.name}": m.format_string for m in model.metrics}
        measure_names = {m.name for m in model.metrics}
        field_names = frozenset(f.name for e in model.entities for f in e.fields)
        field_tokens = _pbir_field_tokens(
            [(entity.name, item.name) for entity in model.entities for item in entity.fields]
        )
        shadows = metrics | frozenset(p.name for p in model.parameters)
        hierarchy_columns, _derived = _pbir_level_targets(source_ast, model)
        sort_columns: dict[str, str] = {}
        for table in walk_source_node(source_ast.root):
            if table.origin_tag != "table":
                continue
            for column in table.children:
                if column.origin_tag == "measure" and column.name in metrics:
                    measures[column.name] = "" if column.name in measures else table.name
                if column.origin_tag not in {"column", "calculated_column"}:
                    continue
                sort_column = column_sort_by(column)
                if sort_column is not None:
                    try:
                        sort_columns[
                            f"field:{_pbir_binding_token(table.name, column.name, field_tokens, shadows)}"
                        ] = _pbir_binding_token(table.name, sort_column, field_tokens, shadows)
                    except ValueError:
                        pass
                format_string = column.attributes.get("format_string")
                if not format_string and isinstance(column.raw_payload, Mapping):
                    properties = column.raw_payload.get("properties")
                    if isinstance(properties, Mapping):
                        format_string = properties.get("formatString")
                if not isinstance(format_string, str) or not format_string:
                    continue
                try:
                    token = _pbir_binding_token(table.name, column.name, field_tokens, shadows)
                except ValueError:
                    continue
                metric_formats[f"field:{token}"] = format_string
        field_expressions = {
            (e.name, f.name): f.expression for e in model.entities for f in e.fields
        }

        view = _build_view(source_ast)
        for role in view.security_roles:
            notes.append(
                f"source security role {role.name!r} requires explicit RLS translation review; "
                "it is preserved in SourceAST and not lowered as a report filter"
            )

        visuals: list[VisualSpec] = []
        interactions: list[InteractionSpec] = []
        presentation_pages: list[PagePresentation] = []
        interaction_pages: list[PageInteractionSpec] = []
        raw_filters_preserved: list[dict[str, Any]] = []
        blocked_queries: dict[str, str] = {}

        page_subtree_filter_ids: set[str] = set()
        page_ids = frozenset(_page_id(page) for page in view.pages)
        for page in view.pages:
            page_id = _page_id(page)
            page_visual_names: list[str] = []
            page_presentation_visuals: list[VisualPresentation] = []
            page_visual_nodes: list[tuple[SourceNode, str, str, VisualSpec]] = []
            native_to_neutral: dict[str, str] = {}

            for visual_node in _page_visuals(page):
                pbir_type = _visual_type(visual_node)
                native_visual_id = str(visual_node.attributes.get("visual_id", visual_node.name))
                visual_name = f"{page_id}::{native_visual_id}"
                native_to_neutral[native_visual_id] = visual_name
                kind = _visual_kind(pbir_type)
                if pbir_type and pbir_type not in _PBIR_VISUAL_KIND:
                    notes.append(
                        f"{visual_name}: PBIR visualType {pbir_type!r} has no direct "
                        f"neutral kind; preserved as an unsupported intent"
                    )
                raw = visual_node.raw_payload
                pbix = raw.get("pbix_bindings") if isinstance(raw, Mapping) else None
                aggregates: dict[str, str] = {}
                if isinstance(pbix, list):
                    roles, aggregates = _pbix_bindings(pbix, kind, field_tokens, shadows, measures)
                    if not roles:
                        notes.append(f"{visual_name}: PBIX projections unavailable for this model")
                else:
                    config = _load_visual_config(visual_node.raw_payload)
                    physical = _pbir_bindings(
                        visual_node.raw_payload, field_tokens, shadows, hierarchy_columns
                    )
                    roles, aggregates = _bindings(
                        config, metrics, field_names, notes, visual_name, kind, physical
                    )
                if any(
                    target is None or not _executable(field_expressions.get(target))
                    for target in _group_ref_targets(visual_node.raw_payload)
                ):
                    notes.append(
                        f"{visual_name}: PBIR GroupRef target has no executable grouping "
                        "expression; visual bindings unavailable"
                    )
                    roles = {}
                    aggregates = {}
                if isinstance(pbix, list):
                    sort_by = []
                    if roles and "pbix_order_by" in raw:
                        pbix_sort = _pbix_sort_keys(raw["pbix_order_by"], roles, aggregates)
                        if pbix_sort is None:
                            notes.append(
                                f"{visual_name}: unsupported PBIX sort preserved in SourceAST; "
                                "no partial order applied"
                            )
                            blocked_queries[visual_name] = "source sort has no exact query translation"
                        else:
                            sort_by = pbix_sort
                    elif "pbix_order_by" not in raw and kind in {"bar", "stacked_bar", "percent_stacked_bar"}:
                        notes.append(
                            f"{visual_name}: Power BI implicit sort is unavailable; input order preserved"
                        )
                else:
                    sort_by = _sort_keys(
                        visual_node.raw_payload,
                        roles,
                        aggregates,
                        kind,
                        notes,
                        visual_name,
                        field_tokens,
                        shadows,
                        hierarchy_columns,
                    )
                    if (
                        _visual_query(visual_node.raw_payload).get("sortDefinition") is not None
                        and not sort_by
                    ):
                        blocked_queries[visual_name] = "source sort has no exact query translation"
                query = _build_query(roles, model.name, sort_by)
                spec = VisualSpec(
                    name=visual_name,
                    kind=kind,
                    page=page_id,
                    title=str(visual_node.name or ""),
                    data_roles=roles,
                    geometry=_geometry(visual_node.raw_payload),
                    query=query,
                )
                presentation_visual = _to_presentation_visual(
                    spec, pbir_type, metric_formats, aggregates, sort_columns
                )
                if pbir_type in ANALYSIS_KINDS and (kind == "qna" or not {"value", "x_axis"} <= roles.keys()):
                    blocked_queries[visual_name] = _AI_VISUAL_REASON
                elif query is not None and pbir_type not in ANALYSIS_KINDS:
                    reduction = _data_reduction(
                        pbir_type,
                        roles,
                        aggregates,
                        raw.get("pbix_data_reduction") if isinstance(raw, Mapping) else None,
                        bool(sort_by),
                    )
                    if reduction:
                        presentation_visual = replace(
                            presentation_visual,
                            properties={**presentation_visual.properties, **reduction},
                        )
                if aggregates and len(set(roles.values())) != len(roles):
                    first: dict[str, str | None] = {}
                    for role_name, reference in roles.items():
                        op = aggregates.get(role_name)
                        if first.setdefault(reference, op) != op:
                            roles[role_name] = f"{reference}__{op or 'value'}"
                    spec = replace(spec, data_roles=roles)
                spec = replace(
                    spec,
                    format_string=_visual_format_string(presentation_visual, kind, measure_names),
                )
                visuals.append(spec)
                page_visual_names.append(visual_name)
                page_visual_nodes.append((visual_node, native_visual_id, visual_name, spec))
                page_presentation_visuals.append(presentation_visual)

            explicit_cross, configured_sources = _page_cross_filter_rules(
                page, native_to_neutral, notes
            )
            page_cross: list[CrossFilterRule] = list(explicit_cross)
            for rule in explicit_cross:
                if rule.behavior not in {CrossFilterBehavior.FILTER, CrossFilterBehavior.HIGHLIGHT}:
                    continue
                kind = "highlight" if rule.behavior is CrossFilterBehavior.HIGHLIGHT else "filter"
                for target in rule.target_visual_ids:
                    interactions.append(
                        InteractionSpec(
                            name=f"{rule.rule_id}->{target}",
                            source=rule.source_visual_id,
                            target=target,
                            kind=kind,
                        )
                    )

            for _node, native_id, visual_name, slicer in page_visual_nodes:
                if slicer.kind != "slicer" or native_id in configured_sources:
                    continue
                filter_target = slicer.data_roles.get("filter_target") or next(
                    (r for r in slicer.data_roles.values() if r.startswith("field:")), ""
                )
                if not filter_target:
                    continue
                targets = [name for name in page_visual_names if name != visual_name]
                if not targets:
                    continue
                for target in targets:
                    interactions.append(
                        InteractionSpec(
                            name=f"{visual_name}->{target}",
                            source=visual_name,
                            target=target,
                            kind="filter",
                            data_role=filter_target,
                        )
                    )
                page_cross.append(
                    CrossFilterRule(
                        rule_id=f"{visual_name}::cross",
                        source_visual_id=visual_name,
                        target_visual_ids=tuple(targets),
                        behavior=CrossFilterBehavior.FILTER,
                    )
                )
                notes.append(
                    f"page {page_id!r}: default slicer->visual cross-filtering applied "
                    f"for {visual_name!r}; no explicit PBIR source rule exists"
                )

            navigations: list[NavigationAction] = []
            drills: list[DrillSpec] = []
            for visual_node, _native_id, visual_name, _spec in page_visual_nodes:
                action = _pbix_action(visual_node.raw_payload)
                if action is None:
                    continue
                try:
                    kind, target, levels = _lower_pbix_action(
                        action, page_ids, field_tokens, shadows
                    )
                except ValueError as exc:
                    notes.append(f"{visual_name}: PBIX action not lowered: {exc}")
                    continue
                if kind == "drillthrough":
                    drills.append(
                        DrillSpec(
                            drill_id=f"{visual_name}::drillthrough",
                            target_visual_id=visual_name,
                            hierarchy_levels=levels,
                            allow_drill_down=False,
                            allow_drill_up=False,
                            drill_through_page_id=target,
                        )
                    )
                    continue
                action_id = f"{visual_name}::action"
                if kind == "page_nav" and target is not None:
                    interactions.append(
                        InteractionSpec(
                            name=action_id,
                            source=visual_name,
                            target=target,
                            kind="page_navigation",
                        )
                    )
                navigations.append(
                    NavigationAction(
                        action_id=action_id,
                        trigger_source_id=visual_name,
                        kind=NavigationKind(kind),
                        target_page_id=target,
                    )
                )

            page_filter_conditions: list[FilterCondition] = []
            for filter_node in _page_filters(page):
                page_subtree_filter_ids.add(filter_node.node_id)
                conditions = _filter_conditions(filter_node, notes, scope=FilterScope.PAGE)
                if conditions is not None:
                    page_filter_conditions.extend(conditions)
                else:
                    blocked_queries.update(
                        {
                            name: "page filter has no exact query translation"
                            for name in page_visual_names
                        }
                    )
                if isinstance(filter_node.raw_payload, dict):
                    raw_filters_preserved.append(
                        {"page_id": page_id, "raw": filter_node.raw_payload}
                    )

            for visual_node, _native_id, visual_name, visual_spec in page_visual_nodes:
                visual_filter_nodes = _visual_filters(visual_node)
                if not visual_filter_nodes:
                    continue
                filter_targets = tuple(
                    target
                    for rule in page_cross
                    if rule.source_visual_id == visual_name
                    and rule.behavior is CrossFilterBehavior.FILTER
                    for target in rule.target_visual_ids
                )
                for filter_node in visual_filter_nodes:
                    page_subtree_filter_ids.add(filter_node.node_id)
                    if visual_spec.kind == "slicer":
                        conditions = _filter_conditions(
                            filter_node,
                            notes,
                            scope=FilterScope.PAGE,
                            target_visual_ids=filter_targets,
                            is_interactive_slicer=True,
                            filter_id=visual_name,
                        )
                    else:
                        conditions = _filter_conditions(
                            filter_node,
                            notes,
                            scope=FilterScope.VISUAL,
                            target_visual_ids=(visual_name,),
                        )
                    if conditions is not None:
                        page_filter_conditions.extend(conditions)
                    else:
                        blocked_queries.update(
                            {
                                name: "visual filter has no exact query translation"
                                for name in (visual_name, *filter_targets)
                            }
                        )
                    if isinstance(filter_node.raw_payload, dict):
                        raw_filters_preserved.append(
                            {
                                "page_id": page_id,
                                "visual_id": visual_name,
                                "raw": filter_node.raw_payload,
                            }
                        )

            presentation_pages.append(
                PagePresentation(
                    page_id=page_id,
                    name=page.name or page_id,
                    display_name=page.name,
                    width=_page_width(page),
                    height=_page_height(page),
                    visuals=tuple(page_presentation_visuals),
                    properties={"page_id": page_id},
                )
            )
            interaction_pages.append(
                PageInteractionSpec(
                    page_id=page_id,
                    filters=tuple(page_filter_conditions),
                    cross_filters=tuple(page_cross),
                    drills=tuple(drills),
                    navigations=tuple(navigations),
                )
            )

        global_filters: list[FilterCondition] = []
        for filter_node in view.filters:
            if filter_node.node_id in page_subtree_filter_ids:
                continue
            conditions = _filter_conditions(filter_node, notes, scope=FilterScope.WORKBOOK)
            if conditions is not None:
                global_filters.extend(conditions)
            else:
                blocked_queries.update(
                    {
                        visual.name: "report filter has no exact query translation"
                        for visual in visuals
                    }
                )
            if isinstance(filter_node.raw_payload, dict):
                raw_filters_preserved.append({"page_id": "", "raw": filter_node.raw_payload})

        presentation_ir = PresentationIR(
            doc_id=source_ast.root.name,
            title=source_ast.root.name,
            pages=tuple(
                replace(
                    page,
                    visuals=tuple(
                        replace(
                            visual,
                            properties={
                                **visual.properties,
                                "query_unavailable_reason": blocked_queries[visual.visual_id],
                            },
                        )
                        if visual.visual_id in blocked_queries
                        else visual
                        for visual in page.visuals
                    ),
                )
                for page in presentation_pages
            ),
            metadata={"origin": OriginKind.POWER_BI.value, "source": _source_metadata(source_ast)},
        )
        presentation_ir.validate()
        interaction_ir = InteractionIR(
            doc_id=source_ast.root.name,
            global_filters=tuple(global_filters),
            pages=tuple(interaction_pages),
            metadata={
                "origin": OriginKind.POWER_BI.value,
                "source": _source_metadata(source_ast),
                "raw_filters_preserved": len(raw_filters_preserved),
            },
        )
        interaction_ir.validate()
        semantic_scopes = _semantic_filter_scopes(presentation_ir)
        presentation_visuals = {
            visual.visual_id: visual for page in presentation_ir.pages for visual in page.visuals
        }
        resolved_visuals: list[VisualSpec] = []
        for visual in visuals:
            try:
                _roles, resolved_query = _snapshot_visual_query(
                    model,
                    presentation_visuals[visual.name],
                    visual.page,
                    interaction_ir,
                    semantic_scopes,
                )
            except ValueError as exc:
                notes.append(f"{visual.name}: executable PBIR query unavailable: {exc}")
                resolved_query = None
            resolved_visuals.append(_analysis_plan(replace(visual, query=resolved_query)))
        render_plan = RenderPlan(
            schema_version=RENDER_PLAN_SCHEMA_VERSION,
            visuals=resolved_visuals,
            interactions=interactions,
            description="Power BI SourceAST-derived neutral DataVIZ render plan",
            metadata=_metadata(source_ast, model, view, raw_filters_preserved, notes),
        )
        destination = DestinationPlan(
            schema_version=PLAN_SCHEMA_VERSION,
            destination=self.destination,
            origin=OriginKind.POWER_BI.value,
            source_model=model.name,
            source_schema_version=model.schema_version,
            body=render_plan.to_dict(),
        )
        return PowerBIRenderPlanCompilation(
            semantic_model=model,
            presentation_ir=presentation_ir,
            interaction_ir=interaction_ir,
            render_plan=destination,
            notes=tuple(notes),
        )


def _metadata(
    source_ast: SourceAST,
    model: SemanticModel,
    view: _PowerBIView,
    raw_filters_preserved: list[dict[str, Any]],
    diagnostics: list[str],
) -> dict[str, Any]:
    visual_count = sum(len(_page_visuals(p)) for p in view.pages)
    return {
        "source": _source_metadata(source_ast),
        "model": {
            "name": model.name,
            "schema_version": model.schema_version,
            "entities": len(model.entities),
            "metrics": len(model.metrics),
            "parameters": len(model.parameters),
            "relationships": len(model.relationships),
        },
        "source_counts": {
            "pages": len(view.pages),
            "visuals": visual_count,
            "filters": len(view.filters),
        },
        "raw_filters_preserved": raw_filters_preserved,
        "diagnostics": list(diagnostics),
        "limits": [
            "Power BI DAX is not executed in the RenderPlan; out-of-subset DAX is "
            "preserved verbatim as opaque semantic metric or field expressions.",
            "Slicer cross-filtering reflects the Power BI default page scope; edited "
            "visual interactions inside raw_payload are not yet interpreted.",
            "Categorical filter literal values are extracted best-effort; the raw "
            "filter object is always preserved in 'raw_filters_preserved'.",
            "The plan carries no row data nor executable connections.",
        ],
    }


def _source_metadata(source_ast: SourceAST) -> dict[str, str]:
    provenance = source_ast.provenance
    return {
        "origin": source_ast.origin_kind.value,
        "artifact_path": provenance.artifact_path if provenance else "",
        "artifact_hash": provenance.artifact_hash if provenance else "",
        "source_ast_schema_version": source_ast.schema_version,
    }


def compile_powerbi_render_plan(source_ast: SourceAST) -> PowerBIRenderPlanCompilation:
    return PowerBIRenderPlanCompiler().compile(source_ast)


__all__ = [
    "PowerBIRenderPlanCompilation",
    "PowerBIRenderPlanCompiler",
    "compile_powerbi_render_plan",
]
