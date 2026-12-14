from __future__ import annotations

import logging
import os
import stat
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

PROTOCOL = "dataviz.datasource_mapper.v1"
MODE_ENV = "DATAVIZ_DATASOURCE_MAPPER_MODE"
BINARY_ENV = "DATAVIZ_DATASOURCE_MAPPER_BINARY"
MAX_TMDL_BYTES = 4 * 1024 * 1024
MAX_TOTAL_TMDL_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_TOTAL_TMDL_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustDatasourceMapperError(ValueError):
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
    "rust_datasource_mapper",
    "Datasource mapper",
    RustDatasourceMapperError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-datasource-mapper", BINARY_ENV, RustDatasourceMapperError, "Datasource mapper"
    )


def _check_path_safe(path: Path) -> None:
    if (
        path.is_symlink()
        or _is_junction(path)
        or any(p.is_symlink() or _is_junction(p) for p in path.parents)
    ):
        raise RustDatasourceMapperError(
            "Datasource mapper must not traverse symlinks or junctions."
        )


def _read_bounded_tmdl_files(carpeta_semantic_model: str) -> list[dict[str, str]]:
    if type(carpeta_semantic_model) is not str or not carpeta_semantic_model or "\x00" in carpeta_semantic_model:
        raise RustDatasourceMapperError(
            "Datasource mapper semantic model path must be a valid string."
        )
    root = Path(carpeta_semantic_model)
    _check_path_safe(root)
    try:
        root_st = root.lstat()
    except OSError:
        return []
    if stat.S_ISLNK(root_st.st_mode):
        raise RustDatasourceMapperError(
            "Datasource mapper must not traverse symlinks or junctions."
        )
    if not stat.S_ISDIR(root_st.st_mode):
        return []

    carpeta_tablas: Path | None = None
    for parts in (("definition", "tables"), ("tables",)):
        cur = root
        found_st: os.stat_result | None = None
        for part in parts:
            cur = cur / part
            if cur.is_symlink() or _is_junction(cur):
                raise RustDatasourceMapperError(
                    "Datasource mapper must not traverse symlinks or junctions."
                )
            try:
                cur_st = cur.lstat()
            except OSError:
                found_st = None
                break
            if stat.S_ISLNK(cur_st.st_mode):
                raise RustDatasourceMapperError(
                    "Datasource mapper must not traverse symlinks or junctions."
                )
            found_st = cur_st
        if found_st is not None:
            if not stat.S_ISDIR(found_st.st_mode):
                raise RustDatasourceMapperError(
                    "Datasource mapper tables path must be a directory."
                )
            carpeta_tablas = cur
            break

    if carpeta_tablas is None:
        return []

    try:
        entries = os.listdir(carpeta_tablas)
    except OSError:
        raise RustDatasourceMapperError(
            "Datasource mapper failed to list tables directory."
        ) from None
    if len(entries) > MAX_ITEMS:
        raise RustDatasourceMapperError("Datasource mapper directory item budget exceeded.")

    total_bytes = 0
    tmdl_files: list[dict[str, str]] = []
    for archivo in entries:
        if not archivo.endswith(".tmdl"):
            continue
        file_path = carpeta_tablas / archivo
        if file_path.is_symlink() or _is_junction(file_path):
            raise RustDatasourceMapperError(
                "Datasource mapper requires a regular non-symlink TMDL file."
            )
        try:
            st = file_path.lstat()
        except OSError:
            raise RustDatasourceMapperError(
                "Datasource mapper failed to stat TMDL file."
            ) from None
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            raise RustDatasourceMapperError(
                "Datasource mapper requires a regular non-symlink TMDL file."
            )
        if st.st_size > MAX_TMDL_BYTES or total_bytes + st.st_size > MAX_TOTAL_TMDL_BYTES:
            raise RustDatasourceMapperError("Datasource mapper TMDL byte budget exceeded.")
        try:
            with file_path.open("rb") as stream:
                raw_bytes = stream.read(MAX_TMDL_BYTES + 1)
        except OSError:
            raise RustDatasourceMapperError(
                "Datasource mapper failed to read TMDL file."
            ) from None
        if len(raw_bytes) > MAX_TMDL_BYTES or total_bytes + len(raw_bytes) > MAX_TOTAL_TMDL_BYTES:
            raise RustDatasourceMapperError("Datasource mapper TMDL byte budget exceeded.")
        total_bytes += len(raw_bytes)
        try:
            content = raw_bytes.decode("utf-8")
        except UnicodeDecodeError:
            raise RustDatasourceMapperError(
                "Datasource mapper TMDL file must be valid UTF-8."
            ) from None
        tmdl_files.append({"filename": archivo, "content": content})
    return tmdl_files


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustDatasourceMapperError(f"Datasource mapper {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustDatasourceMapperError(f"Datasource mapper {name} must be a str or None.")
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustDatasourceMapperError(f"Datasource mapper {name} must be a list.")
    return [_require_str(item, f"{name}[]") for item in value]


def _require_str_map(value: Any, name: str) -> dict[str, str]:
    if not isinstance(value, dict) or len(value) > MAX_ITEMS:
        raise RustDatasourceMapperError(f"Datasource mapper {name} must be a dict.")
    return {
        _require_str(k, f"{name} key"): _require_str(v, f"{name}[{k!r}]")
        for k, v in value.items()
    }


def _validate_dict(value: Any, name: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise RustDatasourceMapperError(f"Datasource mapper {name} must be a dict.")
    return value


def _validate_opt_str_map(value: Any, name: str) -> dict[str, str] | None:
    if value is None:
        return None
    return _require_str_map(value, name)


def _extract_table_names(tablas_pbi: Any) -> list[str]:
    if not isinstance(tablas_pbi, dict) or len(tablas_pbi) > MAX_ITEMS:
        raise RustDatasourceMapperError("Datasource mapper tablas_pbi must be a dict.")
    return [_require_str(key, "tablas_pbi key") for key in tablas_pbi.keys()]


def _validate_datasources_list(datasources_tableau: Any) -> list[dict[str, Any]]:
    if not isinstance(datasources_tableau, list) or len(datasources_tableau) > MAX_ITEMS:
        raise RustDatasourceMapperError("Datasource mapper datasources_tableau must be a list.")
    return [_validate_dict(ds, "datasources_tableau[]") for ds in datasources_tableau]


def extraer_tabla_redshift_de_datasource_native(datasource: dict[str, Any]) -> str | None:
    validated = _validate_dict(datasource, "datasource")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "extraer_tabla_redshift_de_datasource",
            "datasource": validated,
        }
    )
    if set(response) != {"protocol", "status", "table"}:
        raise RustDatasourceMapperError("Datasource mapper redshift response shape is invalid.")
    return _require_opt_str(response["table"], "table")


def leer_tablas_semantic_model_native(carpeta_semantic_model: str) -> dict[str, list[str]]:
    tmdl_files = _read_bounded_tmdl_files(carpeta_semantic_model)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "leer_tablas_semantic_model",
            "tmdl_files": tmdl_files,
        }
    )
    if set(response) != {"protocol", "status", "tables"}:
        raise RustDatasourceMapperError("Datasource mapper tables response shape is invalid.")
    raw_tables = response["tables"]
    if not isinstance(raw_tables, dict) or len(raw_tables) > MAX_ITEMS:
        raise RustDatasourceMapperError("Datasource mapper tables payload is invalid.")
    return {
        _require_str(table_name, "table_name"): _require_str_list(cols, f"tables[{table_name!r}]")
        for table_name, cols in raw_tables.items()
    }


def leer_tipos_objetos_semantic_model_native(
    carpeta_semantic_model: str,
) -> dict[str, dict[str, str]]:
    tmdl_files = _read_bounded_tmdl_files(carpeta_semantic_model)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "leer_tipos_objetos_semantic_model",
            "tmdl_files": tmdl_files,
        }
    )
    if set(response) != {"protocol", "status", "types"}:
        raise RustDatasourceMapperError("Datasource mapper types response shape is invalid.")
    raw_types = response["types"]
    if not isinstance(raw_types, dict) or len(raw_types) > MAX_ITEMS:
        raise RustDatasourceMapperError("Datasource mapper types payload is invalid.")
    return {
        _require_str(table_name, "table_name"): _require_str_map(kinds, f"types[{table_name!r}]")
        for table_name, kinds in raw_types.items()
    }


def mapear_datasource_a_tabla_pbi_native(
    nombre_interno_ds: str,
    datasource_info: dict[str, Any],
    tablas_pbi: dict[str, list[str]],
    mapeo_manual: dict[str, str] | None = None,
) -> str | None:
    ds_name = _require_str(nombre_interno_ds, "nombre_interno_ds")
    ds_info = _validate_dict(datasource_info, "datasource_info")
    table_names = _extract_table_names(tablas_pbi)
    manual = _validate_opt_str_map(mapeo_manual, "mapeo_manual")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "mapear_datasource_a_tabla_pbi",
            "nombre_interno_ds": ds_name,
            "datasource_info": ds_info,
            "table_names": table_names,
            "mapeo_manual": manual,
        }
    )
    if set(response) != {"protocol", "status", "table"}:
        raise RustDatasourceMapperError("Datasource mapper mapping response shape is invalid.")
    return _require_opt_str(response["table"], "table")


def crear_mapa_completo_datasources_native(
    datasources_tableau: list[dict[str, Any]],
    carpeta_semantic_model: str,
    mapeo_manual: dict[str, str] | None = None,
) -> tuple[dict[str, str], dict[str, dict[str, str]]]:
    ds_list = _validate_datasources_list(datasources_tableau)
    tmdl_files = _read_bounded_tmdl_files(carpeta_semantic_model)
    manual = _validate_opt_str_map(mapeo_manual, "mapeo_manual")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "crear_mapa_completo_datasources",
            "datasources_tableau": ds_list,
            "tmdl_files": tmdl_files,
            "mapeo_manual": manual,
        }
    )
    if set(response) != {"protocol", "status", "mapa_fuentes", "columnas_por_tabla"}:
        raise RustDatasourceMapperError("Datasource mapper full-map response shape is invalid.")
    mapa_fuentes = _require_str_map(response["mapa_fuentes"], "mapa_fuentes")
    raw_cols = response["columnas_por_tabla"]
    if not isinstance(raw_cols, dict) or len(raw_cols) > MAX_ITEMS:
        raise RustDatasourceMapperError(
            "Datasource mapper columnas_por_tabla payload is invalid."
        )
    columnas_por_tabla = {
        _require_str(table_name, "table_name"): _require_str_map(
            cols, f"columnas_por_tabla[{table_name!r}]"
        )
        for table_name, cols in raw_cols.items()
    }
    return mapa_fuentes, columnas_por_tabla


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


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_extraer_tabla_redshift_de_datasource(
    datasource: dict[str, Any],
    oracle: Callable[[dict[str, Any]], str | None],
) -> str | None:
    return _dispatch(
        lambda: oracle(datasource),
        lambda: extraer_tabla_redshift_de_datasource_native(datasource),
    )


def dispatch_leer_tablas_semantic_model(
    carpeta_semantic_model: str,
    oracle: Callable[[str], dict[str, list[str]]],
) -> dict[str, list[str]]:
    return _dispatch(
        lambda: oracle(carpeta_semantic_model),
        lambda: leer_tablas_semantic_model_native(carpeta_semantic_model),
    )


def dispatch_leer_tipos_objetos_semantic_model(
    carpeta_semantic_model: str,
    oracle: Callable[[str], dict[str, dict[str, str]]],
) -> dict[str, dict[str, str]]:
    return _dispatch(
        lambda: oracle(carpeta_semantic_model),
        lambda: leer_tipos_objetos_semantic_model_native(carpeta_semantic_model),
    )


def dispatch_mapear_datasource_a_tabla_pbi(
    nombre_interno_ds: str,
    datasource_info: dict[str, Any],
    tablas_pbi: dict[str, list[str]],
    mapeo_manual: dict[str, str] | None,
    oracle: Callable[
        [str, dict[str, Any], dict[str, list[str]], dict[str, str] | None], str | None
    ],
) -> str | None:
    return _dispatch(
        lambda: oracle(nombre_interno_ds, datasource_info, tablas_pbi, mapeo_manual),
        lambda: mapear_datasource_a_tabla_pbi_native(
            nombre_interno_ds, datasource_info, tablas_pbi, mapeo_manual
        ),
    )


def dispatch_crear_mapa_completo_datasources(
    datasources_tableau: list[dict[str, Any]],
    carpeta_semantic_model: str,
    mapeo_manual: dict[str, str] | None,
    oracle: Callable[
        [list[dict[str, Any]], str, dict[str, str] | None],
        tuple[dict[str, str], dict[str, dict[str, str]]],
    ],
) -> tuple[dict[str, str], dict[str, dict[str, str]]]:
    return _dispatch(
        lambda: oracle(datasources_tableau, carpeta_semantic_model, mapeo_manual),
        lambda: crear_mapa_completo_datasources_native(
            datasources_tableau, carpeta_semantic_model, mapeo_manual
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_TMDL_BYTES",
    "MAX_TOTAL_TMDL_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustDatasourceMapperError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "crear_mapa_completo_datasources_native",
    "dispatch_crear_mapa_completo_datasources",
    "dispatch_extraer_tabla_redshift_de_datasource",
    "dispatch_leer_tablas_semantic_model",
    "dispatch_leer_tipos_objetos_semantic_model",
    "dispatch_mapear_datasource_a_tabla_pbi",
    "extraer_tabla_redshift_de_datasource_native",
    "leer_tablas_semantic_model_native",
    "leer_tipos_objetos_semantic_model_native",
    "mapear_datasource_a_tabla_pbi_native",
    "parse_response",
]
