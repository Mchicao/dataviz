from __future__ import annotations

import logging
import math
import secrets
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

if TYPE_CHECKING:
    from core.visual_creator import VisualMapper

PROTOCOL = "dataviz.visual_creator.v1"
MODE_ENV = "DATAVIZ_VISUAL_CREATOR_MODE"
BINARY_ENV = "DATAVIZ_VISUAL_CREATOR_BINARY"
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 64 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_REQUEST_DEPTH = 48
MAX_REQUEST_NODES = 1_000_000
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 4_000_000
MAX_ITEMS = 65_536
MAX_INT = 2**64 - 1
MIN_INT = -(2**63)
TIMEOUT_SECONDS = 10.0
SHEET_KEYS = (
    "Tipo_Visual",
    "Campos_Filas",
    "Campos_Columnas",
    "Campos_Medidas",
    "Campos_Medidas_Filas",
    "Campos_Medidas_Columnas",
    "Texto_Titulo",
    "Nombre_Hoja",
    "Nombre",
    "Fuente_Datos",
    "Encodings",
    "Etiquetas_Campos",
    "Filtros",
    "Orden",
)
POOL_LIST_KEYS = (
    "Campos_Filas",
    "Campos_Columnas",
    "Campos_Medidas",
    "Campos_Medidas_Filas",
    "Campos_Medidas_Columnas",
    "Filtros",
)
POOL_ENCODING_ROLES = ("color", "detail", "lod", "size", "tooltip", "text", "path")

_logger = logging.getLogger(__name__)
_T = TypeVar("_T")
_R = TypeVar("_R")


class RustVisualCreatorError(ValueError):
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
    "rust_visual_creator",
    "Visual creator",
    RustVisualCreatorError,
    _limits,
    logger=_logger,
    messages={Failure.NO_PIPES: "{label} process pipes are unavailable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-visual-creator", BINARY_ENV, RustVisualCreatorError, "Visual creator"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _check_request(value: Any) -> None:
    pending: list[tuple[Any, int]] = [(value, 0)]
    nodes = 0
    while pending:
        item, depth = pending.pop()
        nodes += 1
        if depth > MAX_REQUEST_DEPTH or nodes > MAX_REQUEST_NODES:
            raise RustVisualCreatorError("Visual creator request nesting budget exceeded.")
        if item is None or type(item) in (str, bool):
            continue
        if type(item) is int:
            if not MIN_INT <= item <= MAX_INT:
                raise RustVisualCreatorError("Visual creator request integer is out of range.")
        elif type(item) is float:
            if not math.isfinite(item):
                raise RustVisualCreatorError("Visual creator request contains non-finite number.")
        elif type(item) is dict:
            if len(item) > MAX_ITEMS or any(type(key) is not str for key in item):
                raise RustVisualCreatorError("Visual creator request object is not JSON-safe.")
            pending.extend((child, depth + 1) for child in item.values())
        elif type(item) is list:
            if len(item) > MAX_ITEMS:
                raise RustVisualCreatorError("Visual creator request list budget exceeded.")
            pending.extend((child, depth + 1) for child in item)
        else:
            raise RustVisualCreatorError("Visual creator request value is not JSON-safe.")


def _encode(request: dict[str, Any]) -> bytes:
    _check_request(request)
    return _BRIDGE.encode(request)


def _execute(payload: bytes, keys: frozenset[str]) -> dict[str, Any]:
    response = parse_response(_invoke(payload, time.monotonic() + TIMEOUT_SECONDS))
    status = response.get("status")
    if status == "ok":
        if set(response) != {"protocol", "status", *keys}:
            raise RustVisualCreatorError("Visual creator response shape is invalid.")
        return response
    _BRIDGE.rejected(response)


def _request(op: str, **fields: Any) -> bytes:
    return _encode({"protocol": PROTOCOL, "op": op, **fields})


def _project_sheet(sheet: Any) -> dict[str, Any]:
    if not isinstance(sheet, dict):
        raise RustVisualCreatorError("Visual creator sheet must be a dict.")
    return {key: sheet[key] for key in SHEET_KEYS if key in sheet}


def _mapper_state(mapper: VisualMapper) -> dict[str, Any]:
    return {
        "sheet": _project_sheet(mapper.hoja),
        "tabla_pbi": mapper.tabla_pbi,
        "columnas_map": mapper.columnas_map,
        "measures_map": mapper.measures_map,
        "pbi_type": mapper.pbi_type,
        "dropped_fields": list(mapper.dropped_fields),
    }


def _str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustVisualCreatorError(f"Visual creator {name} must be a list.")
    if any(type(item) is not str for item in value):
        raise RustVisualCreatorError(f"Visual creator {name} must contain strings.")
    return value


def _visual(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict) or not isinstance(value.get("visual"), dict):
        raise RustVisualCreatorError("Visual creator visual payload is invalid.")
    return value


def filter_name_pool(size: int) -> list[str]:
    return [secrets.token_hex(10) for _ in range(size)]


def filter_name_pool_size(sheet: Any) -> int:
    if not isinstance(sheet, dict):
        return 0
    size = sum(len(v) for key in POOL_LIST_KEYS if isinstance(v := sheet.get(key), list))
    encodings = sheet.get("Encodings")
    if isinstance(encodings, dict):
        size += sum(
            len(v) for role in POOL_ENCODING_ROLES if isinstance(v := encodings.get(role), list)
        )
    return size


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
            if list(a.keys()) != list(b.keys()):
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def _dispatch(
    build: Callable[[], bytes],
    oracle: Callable[[], _T],
    native: Callable[[bytes], _R],
    observe: Callable[[_T], _R],
    apply: Callable[[_R], _T],
) -> _T:
    mode = configured_mode()
    if mode == "python":
        return oracle()
    if mode == "rust":
        return apply(native(build()))
    try:
        payload: bytes | None = build()
    except Exception:
        payload = None

    def shadow_native() -> Any:
        if payload is None:
            raise RustVisualCreatorError("Visual creator request could not be built.")
        return native(payload)

    def equivalent(result: Any, original: Any) -> bool:
        return _same(result, observe(original))

    return _BRIDGE.shadow(oracle, shadow_native, equivalent=equivalent)


def _identity(value: _T) -> _T:
    return value


def _native_pbi_type(payload: bytes) -> str:
    pbi_type = _execute(payload, frozenset({"pbi_type"}))["pbi_type"]
    if type(pbi_type) is not str:
        raise RustVisualCreatorError("Visual creator pbi_type must be a str.")
    return pbi_type


def dispatch_map_visual_type(sheet: Any, oracle: Callable[[], str]) -> str:
    return _dispatch(
        lambda: _request("map_visual_type", sheet=_project_sheet(sheet)),
        oracle,
        _native_pbi_type,
        _identity,
        _identity,
    )


def _native_field_name(payload: bytes) -> tuple[str | None, list[str]]:
    response = _execute(payload, frozenset({"field", "dropped_fields"}))
    field = response["field"]
    if field is not None and type(field) is not str:
        raise RustVisualCreatorError("Visual creator field must be a str or null.")
    return field, _str_list(response["dropped_fields"], "dropped_fields")


def dispatch_get_pbi_field_name(
    mapper: VisualMapper, tableau_field: str, oracle: Callable[[], str | None]
) -> str | None:
    def apply(native: tuple[str | None, list[str]]) -> str | None:
        mapper.dropped_fields[:] = native[1]
        return native[0]

    return _dispatch(
        lambda: _request(
            "get_pbi_field_name", mapper=_mapper_state(mapper), tableau_field=tableau_field
        ),
        oracle,
        _native_field_name,
        lambda original: (original, mapper.dropped_fields),
        apply,
    )


def _native_visual(payload: bytes) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    response = _execute(payload, frozenset({"visual", "all_filters", "dropped_fields"}))
    filters = response["all_filters"]
    if not isinstance(filters, list) or not all(isinstance(item, dict) for item in filters):
        raise RustVisualCreatorError("Visual creator all_filters payload is invalid.")
    return (
        _visual(response["visual"]),
        filters,
        _str_list(response["dropped_fields"], "dropped_fields"),
    )


def dispatch_get_visual_json(
    mapper: VisualMapper,
    position: tuple[Any, Any, Any, Any, Any],
    oracle: Callable[[list[str]], dict[str, Any]],
) -> dict[str, Any]:
    x, y, w, h, z = position
    names = filter_name_pool(filter_name_pool_size(mapper.hoja))

    def apply(
        native: tuple[dict[str, Any], list[dict[str, Any]], list[str]],
    ) -> dict[str, Any]:
        visual, filters, dropped = native
        mapper.all_filters = filters
        mapper.dropped_fields[:] = dropped
        if "filterConfig" in visual:
            visual["filterConfig"]["filters"] = mapper.all_filters
        return visual

    return _dispatch(
        lambda: _request(
            "get_visual_json",
            mapper=_mapper_state(mapper),
            visual_id=mapper.visual_id,
            x=x,
            y=y,
            width=w,
            height=h,
            z=z,
            filter_names=names,
        ),
        lambda: oracle(names),
        _native_visual,
        lambda original: (original, mapper.all_filters, mapper.dropped_fields),
        apply,
    )


def _native_container(payload: bytes) -> dict[str, Any]:
    return _visual(_execute(payload, frozenset({"visual"}))["visual"])


def dispatch_build_textbox_json(
    fields: dict[str, Any], oracle: Callable[[], dict[str, Any]]
) -> dict[str, Any]:
    return _dispatch(
        lambda: _request("build_textbox_json", **fields),
        oracle,
        _native_container,
        _identity,
        _identity,
    )


def dispatch_build_slicer_json(
    fields: dict[str, Any], oracle: Callable[[], dict[str, Any]]
) -> dict[str, Any]:
    return _dispatch(
        lambda: _request("build_slicer_json", **fields),
        oracle,
        _native_container,
        _identity,
        _identity,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustVisualCreatorError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_build_slicer_json",
    "dispatch_build_textbox_json",
    "dispatch_get_pbi_field_name",
    "dispatch_get_visual_json",
    "dispatch_map_visual_type",
    "filter_name_pool",
    "filter_name_pool_size",
    "parse_response",
]
