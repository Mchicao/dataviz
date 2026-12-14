from __future__ import annotations

import logging
import os
import stat
import time
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from core.filter_analyzer import FilterAnalysis, FilterInfo

PROTOCOL = "dataviz.filter_analyzer.v1"
MODE_ENV = "DATAVIZ_FILTER_ANALYZER_MODE"
BINARY_ENV = "DATAVIZ_FILTER_ANALYZER_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_XML_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_FILTER_INFO_KEYS = frozenset(
    {
        "column",
        "filter_type",
        "values",
        "min_value",
        "max_value",
        "sheets_using",
    }
)
_FILTER_ANALYSIS_KEYS = frozenset(
    {
        "datasource_name",
        "filters",
        "suggested_where",
        "potential_reduction",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustFilterAnalyzerError(ValueError):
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
    "rust_filter_analyzer",
    "Filter analyzer",
    RustFilterAnalyzerError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-filter-analyzer", BINARY_ENV, RustFilterAnalyzerError, "Filter analyzer",
        check_override_parents=False,
    )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    rel = path.relative_to(anchor)
    cur = anchor
    if cur.is_symlink() or _is_junction(cur):
        raise RustFilterAnalyzerError("Filter analyzer must not traverse symlinks.")
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink() or _is_junction(cur):
            raise RustFilterAnalyzerError("Filter analyzer must not traverse symlinks.")


def _read_regular_xml(path: Path) -> str:
    try:
        st = path.lstat()
    except OSError:
        raise RustFilterAnalyzerError("Filter analyzer failed to stat XML file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustFilterAnalyzerError("Filter analyzer requires a regular non-symlink XML file.")
    if st.st_size > MAX_XML_BYTES:
        raise RustFilterAnalyzerError("Filter analyzer XML file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustFilterAnalyzerError("Filter analyzer failed to read XML file.") from None
    if len(raw_bytes) > MAX_XML_BYTES:
        raise RustFilterAnalyzerError("Filter analyzer XML file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustFilterAnalyzerError("Filter analyzer XML must be valid UTF-8.") from None


def _read_bounded_workbook_xml(file_path: str) -> str:
    if not isinstance(file_path, str) or not file_path or "\x00" in file_path:
        raise RustFilterAnalyzerError("Filter analyzer file_path must be a valid string.")
    path = Path(file_path)
    if path.is_symlink() or _is_junction(path) or any(_is_junction(p) for p in path.parents):
        raise RustFilterAnalyzerError(
            "Filter analyzer requires a regular non-symlink workbook file."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustFilterAnalyzerError("Filter analyzer workbook file does not exist.") from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustFilterAnalyzerError(
            "Filter analyzer requires a regular non-symlink workbook file."
        )
    if file_path.lower().endswith(".twbx"):
        from core.twbx_extractor import cleanup_temp_dir, extract_twb_from_twbx

        temp_dir = ""
        try:
            with path.open("rb") as stream:
                twb_path_str, temp_dir = extract_twb_from_twbx(stream)
            twb_path = Path(twb_path_str).resolve()
            temp_root = Path(temp_dir).resolve()
            _check_no_symlink_chain(twb_path, temp_root)
            return _read_regular_xml(twb_path)
        except RustFilterAnalyzerError:
            raise
        except (OSError, ValueError, zipfile.BadZipFile):
            raise RustFilterAnalyzerError("Filter analyzer failed to extract TWBX workbook.") from None
        finally:
            if temp_dir:
                cleanup_temp_dir(temp_dir)
    return _read_regular_xml(path)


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
        raise RustFilterAnalyzerError(f"Filter analyzer {name} must be a str.")
    if len(value.encode("utf-8")) > MAX_STRING:
        raise RustFilterAnalyzerError(f"Filter analyzer {name} budget exceeded.")
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustFilterAnalyzerError(f"Filter analyzer {name} must be a list.")
    return [_require_str(item, name) for item in value]


def _reconstruct_filter_info(payload: Any) -> FilterInfo:
    from core.filter_analyzer import FilterInfo

    if not isinstance(payload, dict) or set(payload) != _FILTER_INFO_KEYS:
        raise RustFilterAnalyzerError("Filter analyzer filter info payload shape is invalid.")
    return FilterInfo(
        column=_require_str(payload["column"], "column"),
        filter_type=_require_str(payload["filter_type"], "filter_type"),
        values=_require_str_list(payload["values"], "values"),
        min_value=_require_str(payload["min_value"], "min_value"),
        max_value=_require_str(payload["max_value"], "max_value"),
        sheets_using=_require_str_list(payload["sheets_using"], "sheets_using"),
    )


def _reconstruct_filter_analysis(payload: Any) -> FilterAnalysis:
    from core.filter_analyzer import FilterAnalysis

    if not isinstance(payload, dict) or set(payload) != _FILTER_ANALYSIS_KEYS:
        raise RustFilterAnalyzerError("Filter analyzer analysis payload shape is invalid.")
    raw_filters = payload["filters"]
    if not isinstance(raw_filters, list) or len(raw_filters) > MAX_ITEMS:
        raise RustFilterAnalyzerError("Filter analyzer filters payload is invalid.")
    filters = [_reconstruct_filter_info(item) for item in raw_filters]
    return FilterAnalysis(
        datasource_name=_require_str(payload["datasource_name"], "datasource_name"),
        filters=filters,
        suggested_where=_require_str(payload["suggested_where"], "suggested_where"),
        potential_reduction=_require_str(payload["potential_reduction"], "potential_reduction"),
    )


def _serialize_analyses(analyses: list[FilterAnalysis]) -> list[dict[str, Any]]:
    if not isinstance(analyses, list) or len(analyses) > MAX_ITEMS:
        raise RustFilterAnalyzerError("Filter analyzer analyses must be a list.")
    serialized: list[dict[str, Any]] = []
    for analysis in analyses:
        if (
            not hasattr(analysis, "datasource_name")
            or not hasattr(analysis, "filters")
            or not hasattr(analysis, "suggested_where")
            or not hasattr(analysis, "potential_reduction")
        ):
            raise RustFilterAnalyzerError("Filter analyzer item must be a FilterAnalysis.")
        raw_filters = analysis.filters
        if not isinstance(raw_filters, list) or len(raw_filters) > MAX_ITEMS:
            raise RustFilterAnalyzerError("Filter analyzer filters must be a list.")
        serialized_filters: list[dict[str, Any]] = []
        for f in raw_filters:
            if (
                not hasattr(f, "column")
                or not hasattr(f, "filter_type")
                or not hasattr(f, "values")
                or not hasattr(f, "min_value")
                or not hasattr(f, "max_value")
                or not hasattr(f, "sheets_using")
            ):
                raise RustFilterAnalyzerError("Filter analyzer filter item must be a FilterInfo.")
            serialized_filters.append(
                {
                    "column": _require_str(f.column, "column"),
                    "filter_type": _require_str(f.filter_type, "filter_type"),
                    "values": _require_str_list(f.values, "values"),
                    "min_value": _require_str(f.min_value, "min_value"),
                    "max_value": _require_str(f.max_value, "max_value"),
                    "sheets_using": _require_str_list(f.sheets_using, "sheets_using"),
                }
            )
        serialized.append(
            {
                "datasource_name": _require_str(analysis.datasource_name, "datasource_name"),
                "filters": serialized_filters,
                "suggested_where": _require_str(analysis.suggested_where, "suggested_where"),
                "potential_reduction": _require_str(
                    analysis.potential_reduction, "potential_reduction"
                ),
            }
        )
    return serialized


def analyze_filters_native(file_path: str) -> list[FilterAnalysis]:
    xml = _read_bounded_workbook_xml(file_path)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "analyze_twb_xml",
            "xml": xml,
        }
    )
    if set(response) != {"protocol", "status", "analyses"}:
        raise RustFilterAnalyzerError("Filter analyzer response shape is invalid.")
    raw_analyses = response["analyses"]
    if not isinstance(raw_analyses, list) or len(raw_analyses) > MAX_ITEMS:
        raise RustFilterAnalyzerError("Filter analyzer analyses payload is invalid.")
    return [_reconstruct_filter_analysis(item) for item in raw_analyses]


def get_common_date_filters_native(analyses: list[FilterAnalysis]) -> dict[str, set[str]]:
    payload = _serialize_analyses(analyses)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "get_common_date_filters",
            "analyses": payload,
        }
    )
    if set(response) != {"protocol", "status", "date_filters"}:
        raise RustFilterAnalyzerError("Filter analyzer date filters response shape is invalid.")
    raw_map = response["date_filters"]
    if not isinstance(raw_map, dict) or len(raw_map) > MAX_ITEMS:
        raise RustFilterAnalyzerError("Filter analyzer date_filters payload is invalid.")
    result: dict[str, set[str]] = {}
    for key, values in raw_map.items():
        col = _require_str(key, "date_filter_column")
        result[col] = set(_require_str_list(values, "date_filter_values"))
    return result


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def dispatch_analyze_filters(
    file_path: str,
    oracle: Callable[[str], list[FilterAnalysis]],
) -> list[FilterAnalysis]:
    return _dispatch(
        lambda: oracle(file_path),
        lambda: analyze_filters_native(file_path),
    )


def dispatch_get_common_date_filters(
    analyses: list[FilterAnalysis],
    oracle: Callable[[list[FilterAnalysis]], dict[str, set[str]]],
) -> dict[str, set[str]]:
    return _dispatch(
        lambda: oracle(analyses),
        lambda: get_common_date_filters_native(analyses),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustFilterAnalyzerError",
    "TIMEOUT_SECONDS",
    "analyze_filters_native",
    "configured_binary",
    "configured_mode",
    "dispatch_analyze_filters",
    "dispatch_get_common_date_filters",
    "get_common_date_filters_native",
    "parse_response",
]
