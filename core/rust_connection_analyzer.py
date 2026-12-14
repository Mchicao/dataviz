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
    from core.connection_analyzer import (
        ConnectionAnalysis,
        CustomSQLIssue,
        WorkbookConnectionAnalysis,
    )

PROTOCOL = "dataviz.connection_analyzer.v1"
MODE_ENV = "DATAVIZ_CONNECTION_ANALYZER_MODE"
BINARY_ENV = "DATAVIZ_CONNECTION_ANALYZER_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_XML_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_ISSUE_KEYS = frozenset({"issue_type", "severity", "description", "suggestion"})
_DATASOURCE_KEYS = frozenset(
    {
        "datasource_name",
        "datasource_caption",
        "connection_type",
        "table_name",
        "schema_name",
        "server",
        "database",
        "custom_sql",
        "issues",
    }
)
_ANALYSIS_KEYS = frozenset({"file_path", "datasources"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustConnectionAnalyzerError(ValueError):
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
    "rust_connection_analyzer",
    "Connection analyzer",
    RustConnectionAnalyzerError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-connection-analyzer", BINARY_ENV, RustConnectionAnalyzerError, "Connection analyzer",
        check_override_parents=False,
    )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    rel = path.relative_to(anchor)
    cur = anchor
    if cur.is_symlink() or _is_junction(cur):
        raise RustConnectionAnalyzerError("Connection analyzer must not traverse symlinks.")
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink() or _is_junction(cur):
            raise RustConnectionAnalyzerError("Connection analyzer must not traverse symlinks.")


def _read_regular_xml(path: Path) -> str:
    try:
        st = path.lstat()
    except OSError:
        raise RustConnectionAnalyzerError("Connection analyzer failed to stat XML file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustConnectionAnalyzerError(
            "Connection analyzer requires a regular non-symlink XML file."
        )
    if st.st_size > MAX_XML_BYTES:
        raise RustConnectionAnalyzerError("Connection analyzer XML file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustConnectionAnalyzerError("Connection analyzer failed to read XML file.") from None
    if len(raw_bytes) > MAX_XML_BYTES:
        raise RustConnectionAnalyzerError("Connection analyzer XML file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustConnectionAnalyzerError("Connection analyzer XML must be valid UTF-8.") from None


def _read_bounded_workbook_xml(file_path: str) -> str:
    if not isinstance(file_path, str) or not file_path or "\x00" in file_path:
        raise RustConnectionAnalyzerError("Connection analyzer file_path must be a valid string.")
    path = Path(file_path)
    if path.is_symlink() or _is_junction(path) or any(_is_junction(p) for p in path.parents):
        raise RustConnectionAnalyzerError(
            "Connection analyzer requires a regular non-symlink workbook file."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustConnectionAnalyzerError(
            "Connection analyzer workbook file does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustConnectionAnalyzerError(
            "Connection analyzer requires a regular non-symlink workbook file."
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
        except RustConnectionAnalyzerError:
            raise
        except (OSError, ValueError, zipfile.BadZipFile):
            raise RustConnectionAnalyzerError(
                "Connection analyzer failed to extract TWBX workbook."
            ) from None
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
        raise RustConnectionAnalyzerError(f"Connection analyzer {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustConnectionAnalyzerError(f"Connection analyzer {name} must be a str or None.")
    return value


def _reconstruct_issue(payload: Any) -> CustomSQLIssue:
    from core.connection_analyzer import CustomSQLIssue

    if not isinstance(payload, dict) or set(payload) != _ISSUE_KEYS:
        raise RustConnectionAnalyzerError("Connection analyzer issue payload shape is invalid.")
    return CustomSQLIssue(
        issue_type=_require_str(payload["issue_type"], "issue_type"),
        severity=_require_str(payload["severity"], "severity"),
        description=_require_str(payload["description"], "description"),
        suggestion=_require_str(payload["suggestion"], "suggestion"),
    )


def _reconstruct_datasource(payload: Any) -> ConnectionAnalysis:
    from core.connection_analyzer import ConnectionAnalysis, ConnectionType

    if not isinstance(payload, dict) or set(payload) != _DATASOURCE_KEYS:
        raise RustConnectionAnalyzerError(
            "Connection analyzer datasource payload shape is invalid."
        )
    conn_type_str = _require_str(payload["connection_type"], "connection_type")
    try:
        connection_type = ConnectionType(conn_type_str)
    except ValueError:
        raise RustConnectionAnalyzerError(
            "Connection analyzer connection_type value is invalid."
        ) from None
    raw_issues = payload["issues"]
    if not isinstance(raw_issues, list) or len(raw_issues) > MAX_ITEMS:
        raise RustConnectionAnalyzerError("Connection analyzer issues payload is invalid.")
    issues = [_reconstruct_issue(item) for item in raw_issues]
    return ConnectionAnalysis(
        datasource_name=_require_str(payload["datasource_name"], "datasource_name"),
        datasource_caption=_require_str(payload["datasource_caption"], "datasource_caption"),
        connection_type=connection_type,
        table_name=_require_opt_str(payload["table_name"], "table_name"),
        schema_name=_require_opt_str(payload["schema_name"], "schema_name"),
        server=_require_opt_str(payload["server"], "server"),
        database=_require_opt_str(payload["database"], "database"),
        custom_sql=_require_opt_str(payload["custom_sql"], "custom_sql"),
        issues=issues,
    )


def _reconstruct_analysis(payload: Any, expected_file_path: str) -> WorkbookConnectionAnalysis:
    from core.connection_analyzer import WorkbookConnectionAnalysis

    if not isinstance(payload, dict) or set(payload) != _ANALYSIS_KEYS:
        raise RustConnectionAnalyzerError("Connection analyzer analysis payload shape is invalid.")
    file_path = _require_str(payload["file_path"], "file_path")
    if file_path != expected_file_path:
        raise RustConnectionAnalyzerError("Connection analyzer file_path mismatch.")
    raw_datasources = payload["datasources"]
    if not isinstance(raw_datasources, list) or len(raw_datasources) > MAX_ITEMS:
        raise RustConnectionAnalyzerError("Connection analyzer datasources payload is invalid.")
    datasources = [_reconstruct_datasource(item) for item in raw_datasources]
    return WorkbookConnectionAnalysis(file_path=file_path, datasources=datasources)


def _serialize_analysis(analysis: WorkbookConnectionAnalysis) -> dict[str, Any]:
    from core.connection_analyzer import ConnectionType

    if not hasattr(analysis, "file_path") or not hasattr(analysis, "datasources"):
        raise RustConnectionAnalyzerError(
            "Connection analyzer analysis must be a WorkbookConnectionAnalysis."
        )
    file_path = analysis.file_path
    if type(file_path) is not str:
        raise RustConnectionAnalyzerError("Connection analyzer file_path must be a str.")
    datasources = analysis.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustConnectionAnalyzerError("Connection analyzer datasources must be a list.")
    serialized_ds: list[dict[str, Any]] = []
    for ds in datasources:
        if not isinstance(ds.connection_type, ConnectionType):
            raise RustConnectionAnalyzerError(
                "Connection analyzer connection_type must be a ConnectionType."
            )
        if not isinstance(ds.issues, list) or len(ds.issues) > MAX_ITEMS:
            raise RustConnectionAnalyzerError("Connection analyzer issues must be a list.")
        serialized_issues = [
            {
                "issue_type": _require_str(issue.issue_type, "issue_type"),
                "severity": _require_str(issue.severity, "severity"),
                "description": _require_str(issue.description, "description"),
                "suggestion": _require_str(issue.suggestion, "suggestion"),
            }
            for issue in ds.issues
        ]
        serialized_ds.append(
            {
                "datasource_name": _require_str(ds.datasource_name, "datasource_name"),
                "datasource_caption": _require_str(ds.datasource_caption, "datasource_caption"),
                "connection_type": ds.connection_type.value,
                "table_name": _require_opt_str(ds.table_name, "table_name"),
                "schema_name": _require_opt_str(ds.schema_name, "schema_name"),
                "server": _require_opt_str(ds.server, "server"),
                "database": _require_opt_str(ds.database, "database"),
                "custom_sql": _require_opt_str(ds.custom_sql, "custom_sql"),
                "issues": serialized_issues,
            }
        )
    return {"file_path": file_path, "datasources": serialized_ds}


def analyze_custom_sql_native(sql: str) -> list[CustomSQLIssue]:
    if type(sql) is not str:
        raise RustConnectionAnalyzerError("Connection analyzer sql must be a str.")
    if len(sql.encode("utf-8")) > MAX_STRING:
        raise RustConnectionAnalyzerError("Connection analyzer sql budget exceeded.")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "evaluate_custom_sql",
            "sql": sql,
        }
    )
    if set(response) != {"protocol", "status", "issues"}:
        raise RustConnectionAnalyzerError("Connection analyzer custom SQL response shape is invalid.")
    raw_issues = response["issues"]
    if not isinstance(raw_issues, list) or len(raw_issues) > MAX_ITEMS:
        raise RustConnectionAnalyzerError("Connection analyzer custom SQL issues invalid.")
    return [_reconstruct_issue(item) for item in raw_issues]


def analyze_connections_native(file_path: str) -> WorkbookConnectionAnalysis:
    xml = _read_bounded_workbook_xml(file_path)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "analyze_twb_xml",
            "file_path": file_path,
            "xml": xml,
        }
    )
    if set(response) != {"protocol", "status", "analysis"}:
        raise RustConnectionAnalyzerError("Connection analyzer workbook response shape is invalid.")
    return _reconstruct_analysis(response["analysis"], file_path)


def generate_connection_report_native(analysis: WorkbookConnectionAnalysis) -> str:
    payload = _serialize_analysis(analysis)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_connection_report",
            "analysis": payload,
        }
    )
    if set(response) != {"protocol", "status", "report"} or type(response["report"]) is not str:
        raise RustConnectionAnalyzerError("Connection analyzer report response shape is invalid.")
    return response["report"]


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def dispatch_analyze_custom_sql(
    sql: str,
    oracle: Callable[[str], list[CustomSQLIssue]],
) -> list[CustomSQLIssue]:
    return _dispatch(
        lambda: oracle(sql),
        lambda: analyze_custom_sql_native(sql),
    )


def dispatch_analyze_connections(
    file_path: str,
    oracle: Callable[[str], WorkbookConnectionAnalysis],
) -> WorkbookConnectionAnalysis:
    return _dispatch(
        lambda: oracle(file_path),
        lambda: analyze_connections_native(file_path),
    )


def dispatch_generate_connection_report(
    analysis: WorkbookConnectionAnalysis,
    oracle: Callable[[WorkbookConnectionAnalysis], str],
) -> str:
    return _dispatch(
        lambda: oracle(analysis),
        lambda: generate_connection_report_native(analysis),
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
    "RustConnectionAnalyzerError",
    "TIMEOUT_SECONDS",
    "analyze_connections_native",
    "analyze_custom_sql_native",
    "configured_binary",
    "configured_mode",
    "dispatch_analyze_connections",
    "dispatch_analyze_custom_sql",
    "dispatch_generate_connection_report",
    "generate_connection_report_native",
    "parse_response",
]
