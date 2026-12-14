from __future__ import annotations

import copy
import logging
import re
import time
import xml.etree.ElementTree as ET
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.tableau_parser import TableauWorkbookIR, TableauZone

PROTOCOL = "dataviz.tableau_parser.v1"
MODE_ENV = "DATAVIZ_TABLEAU_PARSER_MODE"
BINARY_ENV = "DATAVIZ_TABLEAU_PARSER_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 2_000_000
TIMEOUT_SECONDS = 15.0

_REASON = re.compile(r"^[a-z0-9_]{1,64}$")
_LAYOUT_KEYS = ("x", "y", "width", "height", "z_order")
_ZONE_KEYS = (
    "worksheet_name",
    "order",
    "x",
    "y",
    "width",
    "height",
    "z_order",
    "floating",
    "show_title",
)
_DASHBOARD_KEYS = ("name", "zones", "controls", "objects", "title")
_IR_KEYS = ("dashboards", "standalone", "worksheet_details")
_DETAIL_STRINGS = ("Nombre_Hoja", "Tipo_Marca", "Tipo_Visual", "Fuente_Datos", "Texto_Titulo")
_DETAIL_LISTS = (
    "Campos_Filas",
    "Campos_Columnas",
    "Campos_Medidas",
    "Campos_Medidas_Filas",
    "Campos_Medidas_Columnas",
    "Paneles_Medidas",
)
_DETAIL_KEYS = (
    "Nombre_Hoja",
    "Tipo_Marca",
    "Tipo_Visual",
    "Fuente_Datos",
    "Campos_Filas",
    "Campos_Columnas",
    "Campos_Medidas",
    "Campos_Medidas_Filas",
    "Campos_Medidas_Columnas",
    "Paneles_Medidas",
    "Orden",
    "Etiquetas_Campos",
    "Encodings",
    "Filtros",
    "Texto_Titulo",
)
_FILTER_KEYS = (
    "field",
    "kind",
    "values",
    "operator",
    "minimum",
    "maximum",
    "context",
    "tableau_class",
)
_FILTER_STRINGS = ("field", "kind", "operator", "minimum", "maximum", "tableau_class")
_CONTROL_KEYS = {
    "year_filter": ("Tipo", "Fuente_Datos", "Campo_Base", "Campo", "Valor", "Titulo", "Layout"),
    "categorical_filter": ("Tipo", "Fuente_Datos", "Campo", "Valor", "Titulo", "Layout"),
    "parameter": ("Tipo", "Parametro", "Valor", "Opciones", "Titulo", "Layout"),
}
_DATASOURCE_KEYS = (
    "Fuente_Datos_Tableau",
    "DataSource_Name_Internal",
    "Tipo",
    "Nombre_Tabla_Redshift",
    "Query_SQL_Completa",
    "Server",
    "Database",
    "Schema",
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustTableauParserError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_tableau_parser",
    "Tableau parser",
    RustTableauParserError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-tableau-parser", BINARY_ENV, RustTableauParserError, "Tableau parser",
        check_override_parents=False,
    )


def _xml_text(element: Any) -> str:
    if not isinstance(element, ET.Element):
        raise RustTableauParserError("Tableau parser requires an XML element.")
    detached = copy.copy(element)
    detached.tail = None
    text = ET.tostring(detached, encoding="unicode").replace("\r", "&#13;")
    if len(text) > MAX_XML_BYTES or len(text.encode("utf-8")) > MAX_XML_BYTES:
        raise RustTableauParserError("Tableau parser XML exceeds byte budget.")
    return text


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    status = response.get("status")
    if status == "ok" and tuple(response) == ("protocol", "status", "result"):
        return response["result"]
    if status == "rejected" and tuple(response) == ("protocol", "status", "reason"):
        reason = response["reason"]
        if isinstance(reason, str) and _REASON.fullmatch(reason):
            raise RustTableauParserError(f"Tableau parser worker rejected the request: {reason}.")
    raise RustTableauParserError("Tableau parser worker returned an unsupported response.")


def _invalid(detail: str) -> RustTableauParserError:
    return RustTableauParserError(f"Tableau parser {detail} payload is invalid.")


def _keys(value: Any, keys: tuple[str, ...], detail: str) -> dict[str, Any]:
    if not isinstance(value, dict) or tuple(value) != keys:
        raise _invalid(detail)
    return value


def _str(value: Any, detail: str) -> str:
    if type(value) is not str:
        raise _invalid(detail)
    return value


def _list(value: Any, detail: str) -> list[Any]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise _invalid(detail)
    return value


def _str_list(value: Any, detail: str) -> list[str]:
    for item in _list(value, detail):
        _str(item, detail)
    return value


def _str_map(value: Any, detail: str) -> dict[str, str]:
    if not isinstance(value, dict) or len(value) > MAX_ITEMS:
        raise _invalid(detail)
    for item in value.values():
        _str(item, detail)
    return value


def _int(value: Any, detail: str) -> int:
    if type(value) is not int:
        raise _invalid(detail)
    return value


def _bool(value: Any, detail: str) -> bool:
    if type(value) is not bool:
        raise _invalid(detail)
    return value


def _layout(value: Any) -> dict[str, int]:
    layout = _keys(value, _LAYOUT_KEYS, "layout")
    for item in layout.values():
        _int(item, "layout")
    return layout


def _filter(value: Any) -> dict[str, Any]:
    item = _keys(value, _FILTER_KEYS, "filter")
    for key in _FILTER_STRINGS:
        _str(item[key], "filter")
    _str_list(item["values"], "filter")
    _bool(item["context"], "filter")
    return item


def _worksheet_details(value: Any) -> dict[str, Any]:
    details = _keys(value, _DETAIL_KEYS, "worksheet")
    for key in _DETAIL_STRINGS:
        _str(details[key], "worksheet")
    for key in _DETAIL_LISTS:
        _str_list(details[key], "worksheet")
    order = details["Orden"]
    if order != {}:
        _str_map(_keys(order, ("Campo", "Direccion"), "sort"), "sort")
    _str_map(details["Etiquetas_Campos"], "worksheet")
    encodings = details["Encodings"]
    if not isinstance(encodings, dict) or len(encodings) > MAX_ITEMS:
        raise _invalid("encodings")
    for fields in encodings.values():
        _str_list(fields, "encodings")
    for item in _list(details["Filtros"], "worksheet"):
        _filter(item)
    return details


def _control(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise _invalid("control")
    kind = value.get("Tipo")
    keys = _CONTROL_KEYS.get(kind) if type(kind) is str else None
    if keys is None:
        raise _invalid("control")
    control = _keys(value, keys, "control")
    for key in keys:
        if key == "Layout":
            _layout(control[key])
        elif key == "Opciones":
            for option in _list(control[key], "control"):
                _str_map(_keys(option, ("value", "label"), "control"), "control")
        elif key == "Valor" and control["Tipo"] == "year_filter":
            if type(control[key]) not in (int, str):
                raise _invalid("control")
        else:
            _str(control[key], "control")
    return control


def _web_object(value: Any) -> dict[str, Any]:
    item = _keys(value, ("Tipo", "Url", "Layout"), "object")
    if item["Tipo"] != "web":
        raise _invalid("object")
    _str(item["Url"], "object")
    _layout(item["Layout"])
    return item


def _dashboard_title(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    title = _keys(value, ("Texto", "Layout"), "title")
    _str(title["Texto"], "title")
    _layout(title["Layout"])
    return title


def _optional_int(value: Any, detail: str) -> int | None:
    return None if value is None else _int(value, detail)


def _zone(value: Any, details: dict[str, dict[str, Any]]) -> TableauZone:
    from core.tableau_parser import TableauWorksheet, TableauZone

    zone = _keys(value, _ZONE_KEYS, "zone")
    name = _str(zone["worksheet_name"], "zone")
    worksheet = details.get(name)
    return TableauZone(
        worksheet_name=name,
        order=_int(zone["order"], "zone"),
        x=_optional_int(zone["x"], "zone"),
        y=_optional_int(zone["y"], "zone"),
        width=_optional_int(zone["width"], "zone"),
        height=_optional_int(zone["height"], "zone"),
        z_order=_int(zone["z_order"], "zone"),
        floating=_bool(zone["floating"], "zone"),
        show_title=_bool(zone["show_title"], "zone"),
        worksheet=TableauWorksheet.from_details(worksheet) if worksheet is not None else None,
    )


def workbook_ir_native(root: Any, *, typed: bool) -> TableauWorkbookIR:
    from core.tableau_parser import TableauDashboard, TableauWorkbookIR

    result = _execute(
        {"protocol": PROTOCOL, "op": "workbook_ir", "xml": _xml_text(root), "typed": typed}
    )
    payload = _keys(result, _IR_KEYS, "workbook")
    raw_details = payload["worksheet_details"]
    if not isinstance(raw_details, dict) or len(raw_details) > MAX_ITEMS:
        raise _invalid("workbook")
    if raw_details and not typed:
        raise _invalid("workbook")
    details = {name: _worksheet_details(item) for name, item in raw_details.items()}
    dashboards = []
    for raw in _list(payload["dashboards"], "workbook"):
        dashboard = _keys(raw, _DASHBOARD_KEYS, "dashboard")
        dashboards.append(
            TableauDashboard(
                name=_str(dashboard["name"], "dashboard"),
                zones=[_zone(item, details) for item in _list(dashboard["zones"], "dashboard")],
                controls=[_control(item) for item in _list(dashboard["controls"], "dashboard")],
                objects=[_web_object(item) for item in _list(dashboard["objects"], "dashboard")],
                title=_dashboard_title(dashboard["title"]),
            )
        )
    standalone: list[dict[str, Any]] = []
    for name in _str_list(payload["standalone"], "workbook"):
        if not typed:
            standalone.append({"Nombre_Hoja": name})
        elif name in details:
            standalone.append(details[name])
        else:
            raise _invalid("workbook")
    return TableauWorkbookIR(dashboards=dashboards, standalone_worksheets=standalone)


def worksheet_info_native(
    worksheet: Any, mapa_datasources: Any, workbook_root: Any
) -> dict[str, Any] | None:
    if not isinstance(mapa_datasources, Mapping) or len(mapa_datasources) > MAX_ITEMS:
        raise RustTableauParserError("Tableau parser datasource map must be a mapping.")
    datasources: dict[str, str] = {}
    for key, value in mapa_datasources.items():
        if type(key) is not str or type(value) is not str:
            raise RustTableauParserError("Tableau parser datasource map must map str to str.")
        datasources[key] = value
    result = _execute(
        {
            "protocol": PROTOCOL,
            "op": "worksheet_info",
            "worksheet_xml": _xml_text(worksheet),
            "datasources": datasources,
            "workbook_xml": None if workbook_root is None else _xml_text(workbook_root),
        }
    )
    return None if result is None else _worksheet_details(result)


def dashboard_title_native(dashboard: Any, zones_root: Any) -> dict[str, Any] | None:
    result = _execute(
        {
            "protocol": PROTOCOL,
            "op": "dashboard_title",
            "dashboard_xml": _xml_text(dashboard),
            "zones_xml": _xml_text(zones_root),
        }
    )
    return _dashboard_title(result)


def datasources_native(root: Any) -> list[str]:
    result = _execute({"protocol": PROTOCOL, "op": "datasources", "xml": _xml_text(root)})
    names = _str_list(result, "datasources")
    if len(set(names)) != len(names):
        raise _invalid("datasources")
    return names


def detailed_datasources_native(root: Any) -> list[dict[str, Any]]:
    result = _execute({"protocol": PROTOCOL, "op": "detailed_datasources", "xml": _xml_text(root)})
    connections = []
    for item in _list(result, "datasource"):
        connection = _keys(item, _DATASOURCE_KEYS, "datasource")
        for key in _DATASOURCE_KEYS:
            value = connection[key]
            if not (key == "Nombre_Tabla_Redshift" and value is None):
                _str(value, "datasource")
        connections.append(connection)
    return connections


def dashboards_structure_native(root: Any) -> list[dict[str, Any]]:
    result = _execute({"protocol": PROTOCOL, "op": "dashboards_structure", "xml": _xml_text(root)})
    dashboards = []
    for item in _list(result, "dashboard structure"):
        dashboard = _keys(item, ("name", "sheets"), "dashboard structure")
        for value in [dashboard["name"], *_list(dashboard["sheets"], "dashboard structure")]:
            if value is not None:
                _str(value, "dashboard structure")
        dashboards.append(dashboard)
    return dashboards


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if list(a) != list(b):
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            pending.extend((getattr(a, f), getattr(b, f)) for f in a.__dataclass_fields__)
        elif a != b:
            return False
    return True


def _same_set(left: Any, right: Any) -> bool:
    return (
        type(left) is list
        and type(right) is list
        and len(left) == len(right)
        and set(left) == set(right)
    )


def _same_structure(left: Any, right: Any) -> bool:
    return (
        type(left) is list
        and type(right) is list
        and len(left) == len(right)
        and all(
            type(a) is dict
            and type(b) is dict
            and list(a) == list(b) == ["name", "sheets"]
            and a["name"] == b["name"]
            and _same_set(a["sheets"], b["sheets"])
            for a, b in zip(left, right, strict=True)
        )
    )


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[Any, Any], bool] = _same,
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=same)


def dispatch_datasources(root: Any, oracle: Callable[[], list[str]]) -> list[str]:
    return _dispatch(oracle, lambda: datasources_native(root), _same_set)


def dispatch_detailed_datasources(
    root: Any, oracle: Callable[[], list[dict[str, Any]]]
) -> list[dict[str, Any]]:
    return _dispatch(oracle, lambda: detailed_datasources_native(root))


def dispatch_dashboards_structure(
    root: Any, oracle: Callable[[], list[dict[str, Any]]]
) -> list[dict[str, Any]]:
    return _dispatch(oracle, lambda: dashboards_structure_native(root), _same_structure)


def dispatch_workbook_ir(
    root: Any, oracle: Callable[[], TableauWorkbookIR], *, typed: bool
) -> TableauWorkbookIR:
    return _dispatch(oracle, lambda: workbook_ir_native(root, typed=typed))


def dispatch_worksheet_info(
    worksheet: Any,
    mapa_datasources: Any,
    workbook_root: Any,
    oracle: Callable[[], dict[str, Any] | None],
) -> dict[str, Any] | None:
    return _dispatch(
        oracle, lambda: worksheet_info_native(worksheet, mapa_datasources, workbook_root)
    )


def dispatch_dashboard_title(
    dashboard: Any, zones_root: Any, oracle: Callable[[], dict[str, Any] | None]
) -> dict[str, Any] | None:
    return _dispatch(oracle, lambda: dashboard_title_native(dashboard, zones_root))


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustTableauParserError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dashboard_title_native",
    "dashboards_structure_native",
    "datasources_native",
    "detailed_datasources_native",
    "dispatch_dashboard_title",
    "dispatch_dashboards_structure",
    "dispatch_datasources",
    "dispatch_detailed_datasources",
    "dispatch_workbook_ir",
    "dispatch_worksheet_info",
    "parse_response",
    "workbook_ir_native",
    "worksheet_info_native",
]
