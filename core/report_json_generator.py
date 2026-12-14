
import hashlib
import itertools
import json
import logging
import os
import shutil
import uuid
import xml.etree.ElementTree as ET
from collections.abc import Callable, Iterator
from typing import Any

from core import rust_core_toolbox as toolbox
from core.visual_mapper import _mapear_tipo_visual_python

logger = logging.getLogger(__name__)


def _seeded_ids(seed: bytes) -> Iterator[str]:
    for counter in itertools.count():
        raw = bytearray(hashlib.sha256(seed + counter.to_bytes(8, "big")).digest()[:10])
        raw[6] = (raw[6] & 0x0F) | 0x40
        raw[8] = (raw[8] & 0x3F) | 0x80
        yield raw.hex()


def _gen_visual_id() -> str:
    return uuid.uuid4().hex[:20]


def _legacy_report_python(tableau_xml_path: str, seed: bytes) -> dict[str, Any] | None:
    try:
        tree = ET.parse(tableau_xml_path)
        root = tree.getroot()
    except Exception as e:
        logger.error(f"Error parseando Tableau: {e}")
        return None
    return _build_legacy_report(root, _seeded_ids(seed).__next__)


def _legacy_report_rust(tableau_xml_path: str, seed: bytes) -> dict[str, Any] | None:
    try:
        content = toolbox.read_xml_text(tableau_xml_path)
    except OSError as e:
        logger.error(f"Error parseando Tableau: {e}")
        return None
    result = toolbox.attempt(
        "report_json_generate_legacy", {"content": content, "id_seed": seed.hex()}
    )
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "xml_parse":
            logger.error(f"Error parseando Tableau: {result.detail.get('message')}")
            return None
        if result.code == "float_value":
            raise ValueError(f"could not convert string to float: {result.detail.get('value')!r}")
        if result.code == "xpath_name":
            ET.Element("workbook").find(f".//worksheet[@name='{result.detail.get('name')}']")
        raise toolbox.unexpected(result)
    return toolbox.require(result, dict, "report")


def generate_legacy_report(
    report_folder: str,
    tableau_xml_path: str,
    semantic_model_name: str,
    project_name: str = "MigratedReport",
) -> str:
    logger.info(f"Generando report.json legacy para {project_name}")

    seed = os.urandom(32)
    report_json = toolbox.dispatch(
        "report_json_generate_legacy",
        lambda: _legacy_report_python(tableau_xml_path, seed),
        lambda: _legacy_report_rust(tableau_xml_path, seed),
    )
    if report_json is None:
        return ""

    output_path = os.path.join(report_folder, "report.json")
    with open(output_path, "w", encoding="utf-8") as f:
        json.dump(report_json, f, indent=2, ensure_ascii=False)

    logger.info(f"report.json generado: {len(report_json['sections'])} páginas")
    return output_path


def _build_legacy_report(root: ET.Element, next_id: Callable[[], str]) -> dict[str, Any]:
    worksheets = root.findall(".//worksheet")
    dashboards = root.findall(".//dashboard")

    sections = []

    ordinal = 0
    for dash in dashboards:
        dash_name = dash.get("name", "Dashboard")
        page_id = next_id()

        zones = dash.findall(".//zone")
        visual_containers = []

        for zone in zones:
            ws_name = zone.get("name")
            if ws_name:
                ws = root.find(f".//worksheet[@name='{ws_name}']")
                if ws is not None and len(ws):
                    visual = _create_legacy_visual(ws, zone, next_id)
                    if visual:
                        visual_containers.append(visual)

        section = {
            "config": "{}",
            "displayName": dash_name,
            "displayOption": 3,
            "filters": "[]",
            "height": 720.00,
            "name": page_id,
            "ordinal": ordinal,
            "visualContainers": visual_containers,
            "width": 1280.00,
        }
        sections.append(section)
        ordinal += 1

    dash_ws_names = set()
    for dash in dashboards:
        for zone in dash.findall(".//zone"):
            if zone.get("name"):
                dash_ws_names.add(zone.get("name"))

    for ws in worksheets:
        ws_name = ws.get("name")
        if ws_name and ws_name not in dash_ws_names and not ws_name.startswith("tooltip"):
            page_id = next_id()
            visual = _create_legacy_visual(ws, None, next_id)

            if visual:
                section = {
                    "config": "{}",
                    "displayName": ws_name,
                    "displayOption": 3,
                    "filters": "[]",
                    "height": 720.00,
                    "name": page_id,
                    "ordinal": ordinal,
                    "visualContainers": [visual],
                    "width": 1280.00,
                }
                sections.append(section)
                ordinal += 1

    config_obj = {
        "version": "5.66",
        "themeCollection": {
            "baseTheme": {
                "name": "CY24SU10",
                "type": 2,
                "version": {"visual": "1.8.97", "report": "2.0.97", "page": "1.3.97"},
            }
        },
        "activeSectionIndex": 0,
        "defaultDrillFilterOtherVisuals": True,
        "linguisticSchemaSyncVersion": 2,
        "settings": {
            "useNewFilterPaneExperience": True,
            "allowChangeFilterTypes": True,
            "useStylableVisualContainerHeader": True,
            "queryLimitOption": 6,
            "exportDataMode": 1,
            "useDefaultAggregateDisplayName": True,
            "useEnhancedTooltips": True,
        },
    }

    return {
        "config": json.dumps(config_obj, ensure_ascii=False),
        "layoutOptimization": 0,
        "resourcePackages": [
            {
                "resourcePackage": {
                    "disabled": False,
                    "items": [
                        {"name": "CY24SU10", "path": "BaseThemes/CY24SU10.json", "type": 202}
                    ],
                    "name": "SharedResources",
                    "type": 2,
                }
            }
        ],
        "sections": sections,
    }


def _clean_table_name(ds_elem: ET.Element) -> str:
    raw_name = ds_elem.get("caption", ds_elem.get("name", ""))
    clean = raw_name.replace("[", "").replace("]", "").replace(".", "").strip()
    return clean[:50]


def _clean_column_name(tableau_field: str) -> str:
    field = tableau_field.strip("[]")

    if ":" in field:
        parts = field.split(":")
        if len(parts) >= 2:
            candidates = [p for p in parts if p not in ("none", "nk", "qk", "ok")]
            if candidates:
                field = candidates[0]
            else:
                field = parts[0]

    field = field.replace(".", " ").strip()
    return field


def _extract_tableau_fields(ws: ET.Element) -> tuple[list[str], list[str], list[str], str]:
    rows_shelf = []
    cols_shelf = []
    measures = []
    table_name = "Data"

    datasources = ws.findall(".//datasource")
    if datasources:
        ds = datasources[0]
        ds_name = ds.get("name", "")
        if not ds_name.startswith("Parameters"):
            table_name = _clean_table_name(ds)

    def extract_from_shelf(text: str) -> list[str]:
        found = []
        if not text:
            return found

        text = text.replace("] [", "][")

        tokens = text.strip("[]").split("][")

        for token in tokens:
            if "].[" in f"[{token}]":
                parts = token.split("].[")
                col_part = parts[-1].strip("]")
            else:
                col_part = token

            clean = _clean_column_name(col_part)
            if clean and clean != "Measure Names":
                found.append(clean)
        return found

    for row in ws.findall(".//rows"):
        rows_shelf.extend(extract_from_shelf(row.text))

    for col in ws.findall(".//cols"):
        cols_shelf.extend(extract_from_shelf(col.text))

    for encoding in ws.findall(".//encoding"):
        field_elem = encoding.find(".//column")
        if field_elem is not None:
            raw_col = field_elem.get("name", "")
            parts = raw_col.split("].[")
            col_part = parts[-1].strip("]") if len(parts) > 1 else raw_col.strip("[]")
            clean_col = _clean_column_name(col_part)

            if clean_col and clean_col not in rows_shelf and clean_col not in cols_shelf:
                if clean_col != "Measure Names":
                    measures.append(clean_col)

    return (
        list(dict.fromkeys(rows_shelf)),
        list(dict.fromkeys(cols_shelf)),
        list(dict.fromkeys(measures)),
        table_name,
    )


def _create_data_bindings(
    pbi_type: str,
    rows_shelf: list[str],
    cols_shelf: list[str],
    measures: list[str],
    table_name: str,
) -> tuple[dict, dict]:
    safe_table = table_name.replace("'", "").replace('"', "")
    alias = safe_table[0].lower() if safe_table else "t"

    projections = {}
    selects = []

    def add_select(field_name, is_measure=False):
        ref_name = f"{safe_table}.{field_name}"
        if any(s["Name"] == ref_name for s in selects):
            return

        if is_measure:
            selects.append(
                {
                    "Aggregation": {
                        "Expression": {
                            "Column": {
                                "Expression": {"SourceRef": {"Source": alias}},
                                "Property": field_name,
                            }
                        },
                        "Function": 0,
                    },
                    "Name": ref_name,
                    "NativeReferenceName": field_name,
                }
            )
        else:
            selects.append(
                {
                    "Column": {
                        "Expression": {"SourceRef": {"Source": alias}},
                        "Property": field_name,
                    },
                    "Name": ref_name,
                    "NativeReferenceName": field_name,
                }
            )

    def add_projection(role, field_name, active=False):
        if role not in projections:
            projections[role] = []

        entry = {"queryRef": f"{safe_table}.{field_name}"}
        if active:
            entry["active"] = True
        projections[role].append(entry)

    if pbi_type in ["pivotTable", "tableEx"]:
        for f in rows_shelf:
            add_select(f)
            add_projection("Rows", f, active=True)

        for f in cols_shelf:
            add_select(f)
            add_projection("Columns", f, active=True)

        if not measures and not rows_shelf and not cols_shelf:
            pass

        current_measures = measures if measures else []

        if pbi_type == "tableEx":
            for f in rows_shelf + cols_shelf + current_measures:
                add_select(f)
                add_projection("Values", f)
        else:
            for m in current_measures:
                add_select(m, is_measure=True)
                add_projection("Values", m)

    elif pbi_type in [
        "clusteredColumnChart",
        "lineChart",
        "areaChart",
        "clusteredBarChart",
        "scatterChart",
    ]:

        x_fields = cols_shelf if cols_shelf else rows_shelf

        y_fields = rows_shelf if cols_shelf else measures

        if x_fields:
            cat = x_fields[0]
            add_select(cat)
            add_projection("Category", cat, active=True)

        if y_fields:
            metrics = [f for f in y_fields if f not in x_fields]
            if not metrics and measures:
                metrics = measures

            for m in metrics[:1]:
                add_select(m, is_measure=True)
                add_projection("Y", m)

    elif pbi_type == "card":
        candidates = measures + rows_shelf + cols_shelf
        if candidates:
            f = candidates[0]
            add_select(f, is_measure=True)
            add_projection(
                "Data", f
            )

    else:
        for f in rows_shelf + cols_shelf + measures:
            add_select(f)
            add_projection("Values", f)

    if selects:
        prototype_query = {
            "Version": 2,
            "From": [{"Name": alias, "Entity": safe_table, "Type": 0}],
            "Select": selects,
        }
        return projections, prototype_query
    else:
        return {}, {}


def _create_legacy_visual(
    ws: ET.Element, zone: ET.Element | None, next_id: Callable[[], str] = _gen_visual_id
) -> dict[str, Any] | None:
    ws_name = ws.get("name", "Visual")

    graph_style = ws.find(".//style/graph")
    mark_type = "bar"

    if graph_style is not None and graph_style.get("type"):
        mark_type = graph_style.get("type")
    else:
        mark_elem = ws.find(".//mark")
        if mark_elem is not None:
            mark_type = mark_elem.get("class", "bar")

    pbi_type = _mapear_tipo_visual_python(mark_type)

    rows_shelf, cols_shelf, measures, table_name = _extract_tableau_fields(ws)

    if pbi_type in ("tableEx", "table"):

        if cols_shelf:
            pbi_type = "pivotTable"
        elif len(rows_shelf) > 1:
            pbi_type = "pivotTable"

    projections, prototype_query = _create_data_bindings(
        pbi_type, rows_shelf, cols_shelf, measures, table_name
    )

    SCALE = 100.0
    x, y, w, h = 20, 100, 600, 400
    if zone is not None:
        x = float(zone.get("x", "2000")) / SCALE
        y = float(zone.get("y", "10000")) / SCALE
        w = max(100, float(zone.get("w", "60000")) / SCALE)
        h = max(80, float(zone.get("h", "40000")) / SCALE)

    visual_id = next_id()

    single_visual = {
        "visualType": pbi_type,
        "drillFilterOtherVisuals": True,
        "objects": {},
        "vcObjects": {
            "title": [
                {
                    "properties": {
                        "show": {"expr": {"Literal": {"Value": "true"}}},
                        "text": {"expr": {"Literal": {"Value": f"'{ws_name}'"}}},
                    }
                }
            ]
        },
    }

    if prototype_query:
        single_visual["projections"] = projections
        single_visual["prototypeQuery"] = prototype_query

    visual_config = {
        "name": visual_id,
        "layouts": [
            {
                "id": 0,
                "position": {
                    "x": x,
                    "y": y,
                    "z": 0,
                    "width": w,
                    "height": h,
                    "tabOrder": 0,
                },
            }
        ],
        "singleVisual": single_visual,
    }

    return {
        "config": json.dumps(visual_config, ensure_ascii=False),
        "filters": "[]",
        "height": h,
        "width": w,
        "x": x,
        "y": y,
        "z": 0.00,
    }


def remove_pbir_structure(report_folder: str) -> None:
    pages_dir = os.path.join(report_folder, "definition", "pages")
    if os.path.exists(pages_dir):
        shutil.rmtree(pages_dir, ignore_errors=True)
        logger.info(f"Eliminada estructura PBIR: {pages_dir}")

    definition_dir = os.path.join(report_folder, "definition")
    if os.path.exists(definition_dir) and not os.listdir(definition_dir):
        os.rmdir(definition_dir)
