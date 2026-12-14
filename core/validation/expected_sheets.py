from __future__ import annotations

import json
import unicodedata
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import Any

from core.validation.rust_expected_sheets import (
    dispatch_cargar_hojas,
    dispatch_extraer_hojas_esperadas,
    dispatch_normalizar,
    dispatch_obtener_hojas_extras,
    dispatch_obtener_hojas_faltantes,
    load_workbook_xml,
)

_HOJAS_GENERICAS: list[str] = []


def _override_path() -> Path:
    return Path(__file__).resolve().parents[2] / "config" / "hojas_esperadas.local.json"


def _cargar_hojas_python(override: Path | None = None) -> list:
    target = override if override is not None else _override_path()
    if target.exists():
        try:
            data = json.loads(target.read_text(encoding="utf-8"))
        except (ValueError, OSError):
            return list(_HOJAS_GENERICAS)
        if isinstance(data, list) and data and all(isinstance(hoja, str) for hoja in data):
            return data
    return list(_HOJAS_GENERICAS)


def _cargar_hojas() -> list:
    target = _override_path()
    return dispatch_cargar_hojas(
        target,
        _HOJAS_GENERICAS,
        lambda: _cargar_hojas_python(target),
    )


HOJAS_ESPERADAS = _cargar_hojas_python()


def _normalizar_python(nombre: str) -> str:
    if not nombre:
        return ""
    nombre_sin_acentos = "".join(
        c for c in unicodedata.normalize("NFD", nombre) if unicodedata.category(c) != "Mn"
    )
    return (
        nombre_sin_acentos.lower()
        .strip()
        .replace("|", "")
        .replace(".", "")
        .replace("  ", " ")
        .replace(" ", "")
    )


def normalizar(nombre: str) -> str:
    return dispatch_normalizar(nombre, _normalizar_python)


def _obtener_hojas_faltantes_python(hojas_creadas: list) -> list:
    creadas_norm = {_normalizar_python(h) for h in hojas_creadas if h}
    faltantes = []
    for hoja_esperada in HOJAS_ESPERADAS:
        hoja_norm = _normalizar_python(hoja_esperada)
        if hoja_norm not in creadas_norm:
            faltantes.append(hoja_esperada)
    return faltantes


def obtener_hojas_faltantes(hojas_creadas: list) -> list:
    return dispatch_obtener_hojas_faltantes(
        hojas_creadas,
        HOJAS_ESPERADAS,
        _obtener_hojas_faltantes_python,
    )


def _obtener_hojas_extras_python(hojas_creadas: list) -> list:
    esperadas_norm = {_normalizar_python(h) for h in HOJAS_ESPERADAS}
    extras = []
    for hoja in hojas_creadas:
        if hoja and _normalizar_python(hoja) not in esperadas_norm:
            extras.append(hoja)
    return extras


def obtener_hojas_extras(hojas_creadas: list) -> list:
    return dispatch_obtener_hojas_extras(
        hojas_creadas,
        HOJAS_ESPERADAS,
        _obtener_hojas_extras_python,
    )


def _local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _extraer_hojas_esperadas_python(source_path: str | Path) -> list[str]:
    resolved, xml = load_workbook_xml(source_path)
    try:
        root = ET.fromstring(xml)
    except ET.ParseError as exc:
        raise ValueError(f"Artefacto Tableau no parseable: {resolved}: {exc}") from exc
    if _local_name(root.tag) != "workbook":
        raise ValueError(f"Artefacto Tableau no parseable: {resolved}: root is not workbook")

    worksheet_elements = [el for el in root.iter() if _local_name(el.tag) == "worksheet"]
    worksheet_names = {
        name for ws in worksheet_elements if (name := ws.get("name"))
    }

    dashboard_order: dict[str, int] = {}
    hidden_dashboards: set[str] = set()
    hidden_worksheets: set[str] = set()
    window_elements = [el for el in root.iter() if _local_name(el.tag) == "window"]
    for index, window in enumerate(window_elements):
        w_class = (window.get("class") or "").strip().lower()
        w_name = window.get("name") or ""
        w_hidden = (window.get("hidden") or "").strip().lower() == "true"
        if w_class == "dashboard" and w_name:
            dashboard_order[w_name] = index
        if w_hidden and w_name:
            if w_class == "dashboard":
                hidden_dashboards.add(w_name)
            elif w_class in ("", "worksheet"):
                hidden_worksheets.add(w_name)

    used_worksheets: set[str] = set()
    dashboards: list[str] = []
    for dashboard in (el for el in root.iter() if _local_name(el.tag) == "dashboard"):
        zones_root = next(
            (child for child in dashboard if _local_name(child.tag) == "zones"),
            None,
        )
        if zones_root is None:
            continue
        for zone in (el for el in zones_root.iter() if _local_name(el.tag) == "zone"):
            ws_name = zone.get("name") or ""
            if not ws_name or ws_name not in worksheet_names:
                continue
            zone_type = zone.get("type")
            zone_type_v2 = zone.get("type-v2") or ""
            if zone_type_v2 in {"filter", "paramctrl", "legend", "title"}:
                continue
            if zone_type not in (None, "", "worksheet"):
                continue
            used_worksheets.add(ws_name)
        dash_name = dashboard.get("name") or "Dashboard Sin Nombre"
        dash_hidden = (
            (dashboard.get("hidden") or "").strip().lower() == "true"
            or dash_name in hidden_dashboards
        )
        if not dash_hidden:
            dashboards.append(dash_name)

    dashboards.sort(key=lambda name: dashboard_order.get(name, len(dashboard_order)))
    expected: list[str] = []
    seen: set[str] = set()
    for dash_name in dashboards:
        if dash_name not in seen:
            seen.add(dash_name)
            expected.append(dash_name)

    for worksheet in worksheet_elements:
        name = worksheet.get("name") or ""
        if not name or name in used_worksheets:
            continue
        ws_hidden = (
            (worksheet.get("hidden") or "").strip().lower() == "true"
            or name in hidden_worksheets
        )
        if ws_hidden:
            continue
        if name.startswith(("tooltip", "Tooltip", "__", "TOOLTIP")):
            continue
        if name not in seen:
            seen.add(name)
            expected.append(name)

    return expected


def extraer_hojas_esperadas(source_path: str | Path) -> list[str]:
    return dispatch_extraer_hojas_esperadas(source_path, _extraer_hojas_esperadas_python)


extract_expected_sheets: Any = extraer_hojas_esperadas
