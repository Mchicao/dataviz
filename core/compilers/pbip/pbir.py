
from __future__ import annotations

import hashlib
from typing import TYPE_CHECKING, Any

from core.compilers.pbip.rust_pbir import (
    dispatch_page_id,
    dispatch_render_page_json,
    dispatch_render_pages_json,
    dispatch_render_report_json,
    dispatch_render_version_json,
    dispatch_render_visual_json,
    dispatch_visual_id,
)

if TYPE_CHECKING:
    from core.contracts.presentation_ir import PagePresentation, PresentationIR, VisualPresentation

_SCHEMA_VERSION = (
    "https://developer.microsoft.com/json-schemas/fabric/item/report/"
    "definition/versionMetadata/1.0.0/schema.json"
)
_SCHEMA_REPORT = (
    "https://developer.microsoft.com/json-schemas/fabric/item/report/"
    "definition/report/3.1.0/schema.json"
)
_SCHEMA_PAGES = (
    "https://developer.microsoft.com/json-schemas/fabric/item/report/"
    "definition/pagesMetadata/1.0.0/schema.json"
)
_SCHEMA_PAGE = (
    "https://developer.microsoft.com/json-schemas/fabric/item/report/"
    "definition/page/2.0.0/schema.json"
)
_SCHEMA_VISUAL = (
    "https://developer.microsoft.com/json-schemas/fabric/item/report/"
    "definition/visualContainer/2.5.0/schema.json"
)

_VISUAL_TYPE_MAP: dict[str, tuple[str, bool]] = {
    "bar": ("clusteredBarChart", True),
    "column": ("clusteredColumnChart", True),
    "line": ("lineChart", True),
    "area": ("areaChart", True),
    "scatter": ("scatterChart", True),
    "pie": ("pieChart", True),
    "donut": ("doughnutChart", True),
    "treemap": ("treemap", True),
    "map": ("azureMap", True),
    "table": ("tableEx", True),
    "pivot_matrix": ("pivotTable", True),
    "waterfall": ("waterfallChart", True),
    "slicer_filter": ("slicer", True),
    "text_box": ("textbox", True),
    "image": ("image", True),
    "kpi_card": ("card", False),
    "heatmap": ("tableEx", False),
    "gauge": ("card", False),
    "container": ("group", False),
    "custom_visual": ("textbox", False),
}


def _hex_id(*parts: str, length: int = 20) -> str:
    digest = hashlib.sha256("\x1f".join(parts).encode("utf-8")).hexdigest()
    return digest[:length]


def _page_id_python(page_name: str) -> str:
    return _hex_id("page", page_name)


def page_id(page_name: str) -> str:
    return dispatch_page_id(page_name, _page_id_python)


def _visual_id_python(page_name: str, visual_id_value: str) -> str:
    return _hex_id("visual", page_name, visual_id_value)


def visual_id(page_name: str, visual_id_value: str) -> str:
    return dispatch_visual_id(page_name, visual_id_value, _visual_id_python)


def _render_version_json_python() -> dict[str, Any]:
    return {"$schema": _SCHEMA_VERSION, "version": "2.0.0"}


def render_version_json() -> dict[str, Any]:
    return dispatch_render_version_json(_render_version_json_python)


def _render_report_json_python(
    display_name: str,
    presentation: PresentationIR | None,
    *,
    filters_annotation: list[dict[str, Any]],
) -> dict[str, Any]:
    _ = display_name, presentation
    doc: dict[str, Any] = {
        "$schema": _SCHEMA_REPORT,
        "themeCollection": {
            "baseTheme": {
                "name": "CY24SU10",
                "reportVersionAtImport": {
                    "visual": "1.8.97",
                    "report": "2.0.97",
                    "page": "1.3.97",
                },
                "type": "SharedResources",
            }
        },
        "settings": {
            "useStylableVisualContainerHeader": True,
            "useEnhancedTooltips": True,
            "useDefaultAggregateDisplayName": True,
        },
    }
    if filters_annotation:
        doc["filterConfig"] = {"filters": filters_annotation}
    return doc


def render_report_json(
    display_name: str,
    presentation: PresentationIR | None,
    *,
    filters_annotation: list[dict[str, Any]],
) -> dict[str, Any]:
    return dispatch_render_report_json(
        display_name,
        presentation,
        filters_annotation,
        _render_report_json_python,
    )


def _render_pages_json_python(page_ids: list[str]) -> dict[str, Any]:
    return {
        "$schema": _SCHEMA_PAGES,
        "pageOrder": page_ids,
        "activePageName": page_ids[0] if page_ids else "",
    }


def render_pages_json(page_ids: list[str]) -> dict[str, Any]:
    return dispatch_render_pages_json(page_ids, _render_pages_json_python)


def _render_page_json_python(
    page: PagePresentation,
    pid: str,
    *,
    bridge_filters: list[dict[str, Any]] | None = None,
    visual_interactions: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    doc: dict[str, Any] = {
        "$schema": _SCHEMA_PAGE,
        "name": pid,
        "displayName": page.display_name or page.name,
        "width": int(page.width),
        "height": int(page.height),
        "displayOption": "FitToPage",
    }
    if bridge_filters:
        doc["filterConfig"] = {"filters": bridge_filters}
    if visual_interactions:
        doc["visualInteractions"] = visual_interactions
    return doc


def render_page_json(
    page: PagePresentation,
    pid: str,
    *,
    bridge_filters: list[dict[str, Any]] | None = None,
    visual_interactions: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    return dispatch_render_page_json(
        page,
        pid,
        bridge_filters,
        visual_interactions,
        _render_page_json_python,
    )


def _position(visual: VisualPresentation) -> dict[str, int]:
    geom = visual.geometry
    return {
        "x": int(round(geom.x)),
        "y": int(round(geom.y)),
        "z": int(geom.z_index),
        "width": int(round(geom.width)),
        "height": int(round(geom.height)),
        "tabOrder": 0,
    }


def _projection(binding: dict[str, Any]) -> dict[str, Any]:
    source = {"SourceRef": {"Entity": binding["table"]}}
    if binding["kind"] == "aggregation":
        agg_name = binding.get("aggregation")
        function = (
            {"sum": 0, "avg": 1, "count": 2, "min": 3, "max": 4}.get(agg_name, 0)
            if isinstance(agg_name, str)
            else 0
        )
        field = {
            "Aggregation": {
                "Expression": {
                    "Column": {
                        "Expression": source,
                        "Property": binding["name"],
                    }
                },
                "Function": function,
            }
        }
        aggregate_name = {0: "Sum", 1: "Average", 2: "Count", 3: "Min", 4: "Max"}[
            function
        ]
        query_ref = f"{aggregate_name}({binding['table']}.{binding['name']})"
    elif binding["kind"] == "measure":
        field = {
            "Measure": {
                "Expression": source,
                "Property": binding["name"],
            }
        }
        query_ref = f"{binding['table']}.{binding['name']}"
    else:
        field = {
            "Column": {
                "Expression": source,
                "Property": binding["name"],
            }
        }
        query_ref = f"{binding['table']}.{binding['name']}"
    return {
        "field": field,
        "queryRef": query_ref,
        "nativeQueryRef": binding["name"],
        "active": True,
    }


def _query_state(resolved_bindings: list[dict[str, Any]], visual_type: str) -> dict[str, Any]:
    projections = [
        (binding, _projection(binding))
        for binding in resolved_bindings
        if binding["kind"] in {"column", "measure", "aggregation"}
    ]
    if not projections:
        return {}
    if visual_type in {"tableEx", "pivotTable", "slicer", "card"}:
        return {"Values": {"projections": [item for _, item in projections]}}
    categories = [item for binding, item in projections if binding["kind"] == "column"]
    values = [
        item for binding, item in projections if binding["kind"] in {"measure", "aggregation"}
    ]
    state: dict[str, Any] = {}
    category_bucket = "Group" if visual_type == "treemap" else "Category"
    value_bucket = (
        "Values" if visual_type == "treemap" else "Size" if visual_type == "azureMap" else "Y"
    )
    if categories:
        state[category_bucket] = {"projections": categories}
    if values:
        state[value_bucket] = {"projections": values}
    if not state and projections:
        state["Values"] = {"projections": [item for _, item in projections]}
    return state


def _visual_objects(visual_type: str) -> dict[str, Any]:
    hidden_axis_title = [
        {"properties": {"showAxisTitle": {"expr": {"Literal": {"Value": "false"}}}}}
    ]
    if visual_type in {
        "clusteredBarChart",
        "clusteredColumnChart",
        "lineChart",
        "areaChart",
        "scatterChart",
    }:
        return {
            "categoryAxis": hidden_axis_title,
            "valueAxis": hidden_axis_title,
        }
    if visual_type == "card":
        return {
            "categoryLabels": [
                {"properties": {"show": {"expr": {"Literal": {"Value": "false"}}}}}
            ]
        }
    return {}


def _render_visual_json_python(
    page: PagePresentation,
    visual: VisualPresentation,
    resolved_bindings: list[dict[str, Any]],
    *,
    filters: list[dict[str, Any]] | None = None,
) -> tuple[dict[str, Any], list[str]]:
    notes: list[str] = []
    intent = str(visual.intent.value) if hasattr(visual.intent, "value") else str(visual.intent)
    mapped = _VISUAL_TYPE_MAP.get(intent)
    vid = _visual_id_python(page.name, visual.visual_id)

    if mapped is None:
        notes.append(f"intent visual desconocido {intent!r}: degradado a textbox")
        return _textbox_fallback(vid, visual, intent, reason=f"unknown intent {intent!r}"), notes

    visual_type, is_native = mapped
    if not is_native:
        notes.append(f"intent {intent!r} aproximado como {visual_type!r}")

    position = _position(visual)
    query_state = _query_state(resolved_bindings, visual_type)

    if not query_state and visual_type not in {"textbox", "image", "group"}:
        notes.append(
            f"visual {intent!r} sin bindings resueltos: degradado a textbox con bindings preservados"
        )
        return _textbox_fallback(vid, visual, intent, reason="unresolved bindings"), notes

    visual_doc: dict[str, Any] = {
        "$schema": _SCHEMA_VISUAL,
        "name": vid,
        "position": position,
        "visual": {
            "visualType": visual_type,
            "objects": _visual_objects(visual_type),
        },
    }
    title_objects = _title_objects(visual)
    if title_objects:
        visual_doc["visual"]["visualContainerObjects"] = title_objects
    if query_state:
        visual_doc["visual"]["query"] = {"queryState": query_state}
    if filters:
        visual_doc["filterConfig"] = {"filters": filters}
    return visual_doc, notes


def render_visual_json(
    page: PagePresentation,
    visual: VisualPresentation,
    resolved_bindings: list[dict[str, Any]],
    *,
    filters: list[dict[str, Any]] | None = None,
) -> tuple[dict[str, Any], list[str]]:
    return dispatch_render_visual_json(
        page,
        visual,
        resolved_bindings,
        filters,
        _render_visual_json_python,
    )


def _title_objects(visual: VisualPresentation) -> dict[str, Any]:
    if not visual.title:
        return {}
    return {
        "title": [
            {
                "properties": {
                    "text": {"expr": {"Literal": {"Value": f"'{visual.title}'"}}},
                    "show": {"expr": {"Literal": {"Value": "true"}}},
                    "titleWrap": {"expr": {"Literal": {"Value": "true"}}},
                }
            }
        ],
        "subTitle": [
            {"properties": {"show": {"expr": {"Literal": {"Value": "false"}}}}}
        ],
    }


def _textbox_fallback(
    vid: str, visual: VisualPresentation, intent: str, *, reason: str
) -> dict[str, Any]:
    position = _position(visual)
    message = visual.title or f"[bridge] visual neutro '{intent}' pendiente de autorÃ­a"
    return {
        "$schema": _SCHEMA_VISUAL,
        "name": vid,
        "position": position,
        "visual": {
            "visualType": "textbox",
            "objects": {
                "general": [
                    {
                        "properties": {
                            "paragraphs": [
                                {
                                    "textRuns": [
                                        {
                                            "value": f"{message}\n[{reason}]",
                                            "textStyle": {
                                                "fontFamily": "Segoe UI",
                                                "fontSize": "14px",
                                            },
                                        }
                                    ]
                                }
                            ]
                        }
                    }
                ]
            },
        },
    }

__all__ = [
    "page_id",
    "render_page_json",
    "render_pages_json",
    "render_report_json",
    "render_version_json",
    "render_visual_json",
    "visual_id",
]
