from __future__ import annotations

import logging
import math
import os
import stat
import time
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from core.twb_schema_migrator import MigrationAlert, MigrationReport, TableMigrationStatus

PROTOCOL = "dataviz.twb_schema_migrator.v1"
MODE_ENV = "DATAVIZ_TWB_SCHEMA_MIGRATOR_MODE"
BINARY_ENV = "DATAVIZ_TWB_SCHEMA_MIGRATOR_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 40 * 1024 * 1024
MAX_RESPONSE_BYTES = 40 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 16
MAX_RESPONSE_NODES = 2_000_000
TIMEOUT_SECONDS = 10.0

_TABLE_KEYS = frozenset(
    {"datasource", "datasource_caption", "schema", "table", "server", "database"}
)
_ALERT_KEYS = frozenset({"level", "table", "message", "details"})
_STATUS_KEYS = frozenset(
    {
        "source_schema",
        "target_schema",
        "table",
        "exists_in_target",
        "has_data_in_target",
        "structure_matches",
        "source_columns",
        "target_columns",
        "missing_columns",
        "extra_columns",
        "source_row_count",
        "target_row_count",
        "row_count_diff_percent",
        "alerts",
    }
)
_REPORT_KEYS = frozenset(
    {
        "source_schema",
        "target_schema",
        "twb_path",
        "timestamp",
        "tables",
        "total_tables",
        "tables_ready",
        "tables_with_warnings",
        "tables_blocked",
        "alerts",
        "migration_possible",
        "migration_file",
    }
)
_FACT_KEYS = frozenset(
    {"table", "exists_in_target", "has_data_in_target", "comparison", "compare_error"}
)
_COMPARISON_KEYS = frozenset(
    {
        "source_columns",
        "target_columns",
        "missing_in_target",
        "extra_in_target",
        "columns_match",
        "source_row_count",
        "target_row_count",
        "row_count_diff_percent",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustTwbSchemaMigratorError(ValueError):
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
    "rust_twb_schema_migrator",
    "TWB schema migrator",
    RustTwbSchemaMigratorError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _is_link(path: Path) -> bool:
    return path.is_symlink() or _is_junction(path)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-twb-schema-migrator", BINARY_ENV, RustTwbSchemaMigratorError, "TWB schema migrator"
    )


def _read_bounded_text(file_path: Any) -> str:
    if type(file_path) is not str or not file_path or "\x00" in file_path:
        raise RustTwbSchemaMigratorError("TWB schema migrator twb_path must be a valid string.")
    path = Path(file_path)
    if _is_link(path) or any(_is_link(p) for p in path.parents):
        raise RustTwbSchemaMigratorError(
            "TWB schema migrator requires a regular non-symlink workbook file."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustTwbSchemaMigratorError(
            "TWB schema migrator workbook file does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustTwbSchemaMigratorError(
            "TWB schema migrator requires a regular non-symlink workbook file."
        )
    if st.st_size > MAX_XML_BYTES:
        raise RustTwbSchemaMigratorError("TWB schema migrator workbook exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustTwbSchemaMigratorError("TWB schema migrator failed to read workbook.") from None
    if len(raw_bytes) > MAX_XML_BYTES:
        raise RustTwbSchemaMigratorError("TWB schema migrator workbook exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustTwbSchemaMigratorError("TWB schema migrator workbook must be UTF-8.") from None


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any], result_key: str) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    status = response.get("status")
    if status == "ok" and set(response) == {"protocol", "status", result_key}:
        return response[result_key]
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    return None if value is None else _require_str(value, name)


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} must be an int.")
    return value


def _require_opt_int(value: Any, name: str) -> int | None:
    return None if value is None else _require_int(value, name)


def _require_opt_number(value: Any, name: str) -> int | float | None:
    if value is None or type(value) is int:
        return value
    if type(value) is float and math.isfinite(value):
        return value
    raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} must be a finite number.")


def _require_list(value: Any, name: str) -> list[Any]:
    if type(value) is not list or len(value) > MAX_ITEMS:
        raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} must be a bounded list.")
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    return [_require_str(item, f"{name}[]") for item in _require_list(value, name)]


def _require_keys(value: Any, keys: frozenset[str], name: str) -> dict[str, Any]:
    if type(value) is not dict or set(value) != keys:
        raise RustTwbSchemaMigratorError(f"TWB schema migrator {name} shape is invalid.")
    return value


def _table_ref(value: Any) -> dict[str, str]:
    payload = _require_keys(value, _TABLE_KEYS, "table")
    return {key: _require_str(payload[key], f"table.{key}") for key in payload}


def _serialize_comparison(value: Any) -> dict[str, Any]:
    payload = _require_keys(value, _COMPARISON_KEYS, "comparison")
    return {
        "source_columns": _require_str_list(payload["source_columns"], "source_columns"),
        "target_columns": _require_str_list(payload["target_columns"], "target_columns"),
        "missing_in_target": _require_str_list(payload["missing_in_target"], "missing_in_target"),
        "extra_in_target": _require_str_list(payload["extra_in_target"], "extra_in_target"),
        "columns_match": _require_bool(payload["columns_match"], "columns_match"),
        "source_row_count": _require_opt_int(payload["source_row_count"], "source_row_count"),
        "target_row_count": _require_opt_int(payload["target_row_count"], "target_row_count"),
        "row_count_diff_percent": _require_opt_number(
            payload["row_count_diff_percent"], "row_count_diff_percent"
        ),
    }


def _serialize_fact(value: Any) -> dict[str, Any]:
    payload = _require_keys(value, _FACT_KEYS, "fact")
    has_data = payload["has_data_in_target"]
    comparison = payload["comparison"]
    return {
        "table": _require_str(payload["table"], "fact.table"),
        "exists_in_target": _require_bool(payload["exists_in_target"], "fact.exists_in_target"),
        "has_data_in_target": None if has_data is None else _require_bool(has_data, "has_data"),
        "comparison": None if comparison is None else _serialize_comparison(comparison),
        "compare_error": _require_opt_str(payload["compare_error"], "fact.compare_error"),
    }


def _serialize_alert(alert: Any) -> dict[str, Any]:
    from core.twb_schema_migrator import AlertLevel, MigrationAlert

    if type(alert) is not MigrationAlert or type(alert.level) is not AlertLevel:
        raise RustTwbSchemaMigratorError("TWB schema migrator alert must be a MigrationAlert.")
    return {
        "level": alert.level.value,
        "table": _require_str(alert.table, "alert.table"),
        "message": _require_str(alert.message, "alert.message"),
        "details": _require_opt_str(alert.details, "alert.details"),
    }


def _serialize_status(status: Any) -> dict[str, Any]:
    from core.twb_schema_migrator import TableMigrationStatus

    if type(status) is not TableMigrationStatus:
        raise RustTwbSchemaMigratorError(
            "TWB schema migrator table must be a TableMigrationStatus."
        )
    return {
        "source_schema": _require_str(status.source_schema, "status.source_schema"),
        "target_schema": _require_str(status.target_schema, "status.target_schema"),
        "table": _require_str(status.table, "status.table"),
        "exists_in_target": _require_bool(status.exists_in_target, "exists_in_target"),
        "has_data_in_target": _require_bool(status.has_data_in_target, "has_data_in_target"),
        "structure_matches": _require_bool(status.structure_matches, "structure_matches"),
        "source_columns": _require_str_list(status.source_columns, "source_columns"),
        "target_columns": _require_str_list(status.target_columns, "target_columns"),
        "missing_columns": _require_str_list(status.missing_columns, "missing_columns"),
        "extra_columns": _require_str_list(status.extra_columns, "extra_columns"),
        "source_row_count": _require_opt_int(status.source_row_count, "source_row_count"),
        "target_row_count": _require_opt_int(status.target_row_count, "target_row_count"),
        "row_count_diff_percent": _require_opt_number(
            status.row_count_diff_percent, "row_count_diff_percent"
        ),
        "alerts": [_serialize_alert(a) for a in _require_list(status.alerts, "status.alerts")],
    }


def _serialize_report(report: Any) -> dict[str, Any]:
    from core.twb_schema_migrator import MigrationReport

    if type(report) is not MigrationReport:
        raise RustTwbSchemaMigratorError("TWB schema migrator report must be a MigrationReport.")
    return {
        "source_schema": _require_str(report.source_schema, "source_schema"),
        "target_schema": _require_str(report.target_schema, "target_schema"),
        "twb_path": _require_str(report.twb_path, "twb_path"),
        "timestamp": _require_str(report.timestamp, "timestamp"),
        "tables": [_serialize_status(t) for t in _require_list(report.tables, "tables")],
        "total_tables": _require_int(report.total_tables, "total_tables"),
        "tables_ready": _require_int(report.tables_ready, "tables_ready"),
        "tables_with_warnings": _require_int(report.tables_with_warnings, "tables_with_warnings"),
        "tables_blocked": _require_int(report.tables_blocked, "tables_blocked"),
        "alerts": [_serialize_alert(a) for a in _require_list(report.alerts, "alerts")],
        "migration_possible": _require_bool(report.migration_possible, "migration_possible"),
        "migration_file": _require_opt_str(report.migration_file, "migration_file"),
    }


def _reconstruct_alert(value: Any) -> MigrationAlert:
    from core.twb_schema_migrator import AlertLevel, MigrationAlert

    payload = _require_keys(value, _ALERT_KEYS, "alert")
    try:
        level = AlertLevel(_require_str(payload["level"], "alert.level"))
    except ValueError:
        raise RustTwbSchemaMigratorError("TWB schema migrator alert level is invalid.") from None
    return MigrationAlert(
        level,
        _require_str(payload["table"], "alert.table"),
        _require_str(payload["message"], "alert.message"),
        _require_opt_str(payload["details"], "alert.details"),
    )


def _reconstruct_status(value: Any) -> TableMigrationStatus:
    from core.twb_schema_migrator import TableMigrationStatus

    payload = _require_keys(value, _STATUS_KEYS, "table status")
    return TableMigrationStatus(
        source_schema=_require_str(payload["source_schema"], "status.source_schema"),
        target_schema=_require_str(payload["target_schema"], "status.target_schema"),
        table=_require_str(payload["table"], "status.table"),
        exists_in_target=_require_bool(payload["exists_in_target"], "exists_in_target"),
        has_data_in_target=_require_bool(payload["has_data_in_target"], "has_data_in_target"),
        structure_matches=_require_bool(payload["structure_matches"], "structure_matches"),
        source_columns=_require_str_list(payload["source_columns"], "source_columns"),
        target_columns=_require_str_list(payload["target_columns"], "target_columns"),
        missing_columns=_require_str_list(payload["missing_columns"], "missing_columns"),
        extra_columns=_require_str_list(payload["extra_columns"], "extra_columns"),
        source_row_count=_require_opt_int(payload["source_row_count"], "source_row_count"),
        target_row_count=_require_opt_int(payload["target_row_count"], "target_row_count"),
        row_count_diff_percent=_require_opt_number(
            payload["row_count_diff_percent"], "row_count_diff_percent"
        ),
        alerts=[_reconstruct_alert(a) for a in _require_list(payload["alerts"], "alerts")],
    )


def _reconstruct_report(value: Any) -> MigrationReport:
    from core.twb_schema_migrator import MigrationReport

    payload = _require_keys(value, _REPORT_KEYS, "report")
    return MigrationReport(
        source_schema=_require_str(payload["source_schema"], "source_schema"),
        target_schema=_require_str(payload["target_schema"], "target_schema"),
        twb_path=_require_str(payload["twb_path"], "twb_path"),
        timestamp=_require_str(payload["timestamp"], "timestamp"),
        tables=[_reconstruct_status(t) for t in _require_list(payload["tables"], "tables")],
        total_tables=_require_int(payload["total_tables"], "total_tables"),
        tables_ready=_require_int(payload["tables_ready"], "tables_ready"),
        tables_with_warnings=_require_int(payload["tables_with_warnings"], "tables_with_warnings"),
        tables_blocked=_require_int(payload["tables_blocked"], "tables_blocked"),
        alerts=[_reconstruct_alert(a) for a in _require_list(payload["alerts"], "alerts")],
        migration_possible=_require_bool(payload["migration_possible"], "migration_possible"),
        migration_file=_require_opt_str(payload["migration_file"], "migration_file"),
    )


def extract_tables_native(twb_path: str) -> list[dict]:
    xml = _read_bounded_text(twb_path)
    tables = _execute({"protocol": PROTOCOL, "op": "extract_tables", "xml": xml}, "tables")
    return [_table_ref(item) for item in _require_list(tables, "tables")]


def rewrite_twb_schema_native(twb_path: str, source_schema: str, target_schema: str) -> str:
    content = _read_bounded_text(twb_path)
    rewritten = _execute(
        {
            "protocol": PROTOCOL,
            "op": "rewrite_schema",
            "content": content,
            "source_schema": _require_str(source_schema, "source_schema"),
            "target_schema": _require_str(target_schema, "target_schema"),
        },
        "content",
    )
    return _require_str(rewritten, "content")


def build_migration_report_native(
    twb_path: str,
    source_schema: str,
    target_schema: str,
    timestamp: str,
    tables_info: list[dict],
    facts: list[dict],
    connection_error: str | None,
) -> MigrationReport:
    report = _execute(
        {
            "protocol": PROTOCOL,
            "op": "build_validation_report",
            "twb_path": _require_str(twb_path, "twb_path"),
            "source_schema": _require_str(source_schema, "source_schema"),
            "target_schema": _require_str(target_schema, "target_schema"),
            "timestamp": _require_str(timestamp, "timestamp"),
            "tables": [_table_ref(t) for t in _require_list(tables_info, "tables_info")],
            "facts": [_serialize_fact(f) for f in _require_list(facts, "facts")],
            "connection_error": _require_opt_str(connection_error, "connection_error"),
        },
        "report",
    )
    return _reconstruct_report(report)


def generate_migration_report_text_native(report: MigrationReport) -> str:
    text = _execute(
        {"protocol": PROTOCOL, "op": "render_report_text", "report": _serialize_report(report)},
        "text",
    )
    return _require_str(text, "text")


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def check_output_path(output_path: str) -> None:
    if configured_mode() != "rust":
        return
    path = Path(_require_str(output_path, "output_path"))
    if _is_link(path) or any(_is_link(p) for p in path.parents):
        raise RustTwbSchemaMigratorError(
            "TWB schema migrator refuses to write through a symlink or junction."
        )


def dispatch_extract_tables(twb_path: str, oracle: Callable[[str], list[dict]]) -> list[dict]:
    return _dispatch(lambda: oracle(twb_path), lambda: extract_tables_native(twb_path))


def dispatch_rewrite_twb_schema(
    twb_path: str,
    source_schema: str,
    target_schema: str,
    oracle: Callable[[str, str, str], str],
) -> str:
    return _dispatch(
        lambda: oracle(twb_path, source_schema, target_schema),
        lambda: rewrite_twb_schema_native(twb_path, source_schema, target_schema),
    )


def dispatch_build_migration_report(
    twb_path: str,
    source_schema: str,
    target_schema: str,
    timestamp: str,
    tables_info: list[dict],
    facts: list[dict],
    connection_error: str | None,
    oracle: Callable[[str, str, str, str, list[dict], list[dict], str | None], MigrationReport],
) -> MigrationReport:
    args = (twb_path, source_schema, target_schema, timestamp, tables_info, facts, connection_error)
    return _dispatch(lambda: oracle(*args), lambda: build_migration_report_native(*args))


def dispatch_generate_migration_report_text(
    report: MigrationReport, oracle: Callable[[MigrationReport], str]
) -> str:
    return _dispatch(lambda: oracle(report), lambda: generate_migration_report_text_native(report))


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_XML_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustTwbSchemaMigratorError",
    "TIMEOUT_SECONDS",
    "build_migration_report_native",
    "check_output_path",
    "configured_binary",
    "configured_mode",
    "dispatch_build_migration_report",
    "dispatch_extract_tables",
    "dispatch_generate_migration_report_text",
    "dispatch_rewrite_twb_schema",
    "extract_tables_native",
    "generate_migration_report_text_native",
    "parse_response",
    "rewrite_twb_schema_native",
]
