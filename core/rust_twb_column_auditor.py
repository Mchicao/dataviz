from __future__ import annotations

import logging
import os
import stat
import time
import zipfile
from collections.abc import Callable, Mapping
from dataclasses import replace
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.twb_column_auditor import ColumnInfo, DatasourceAudit, WorkbookAudit

PROTOCOL = "dataviz.twb_column_auditor.v1"
MODE_ENV = "DATAVIZ_TWB_COLUMN_AUDITOR_MODE"
BINARY_ENV = "DATAVIZ_TWB_COLUMN_AUDITOR_BINARY"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_XML_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_COLUMN_KEYS = frozenset(
    {
        "name",
        "local_name",
        "data_type",
        "width",
        "aggregation",
        "is_used",
        "is_hidden",
        "is_calculated",
        "used_in_worksheets",
    }
)
_DATASOURCE_KEYS = frozenset(
    {
        "name",
        "caption",
        "table",
        "schema",
        "server",
        "database",
        "total_columns",
        "used_columns",
        "unused_columns",
        "hidden_columns",
        "connection_class",
        "custom_sql",
        "columns",
    }
)
_AUDIT_KEYS = frozenset(
    {
        "file_path",
        "workbook_name",
        "datasources",
        "worksheets_count",
        "dashboards_count",
        "total_columns",
        "total_used",
        "total_unused",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustTwbColumnAuditorError(ValueError):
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
    "rust_twb_column_auditor",
    "TWB column auditor",
    RustTwbColumnAuditorError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-twb-column-auditor", BINARY_ENV, RustTwbColumnAuditorError, "TWB column auditor"
    )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    rel = path.relative_to(anchor)
    cur = anchor
    if cur.is_symlink() or _is_junction(cur):
        raise RustTwbColumnAuditorError("TWB column auditor must not traverse symlinks.")
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink() or _is_junction(cur):
            raise RustTwbColumnAuditorError("TWB column auditor must not traverse symlinks.")


def _read_regular_xml(path: Path) -> str:
    try:
        st = path.lstat()
    except OSError:
        raise RustTwbColumnAuditorError("TWB column auditor failed to stat XML file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustTwbColumnAuditorError(
            "TWB column auditor requires a regular non-symlink XML file."
        )
    if st.st_size > MAX_XML_BYTES:
        raise RustTwbColumnAuditorError("TWB column auditor XML file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustTwbColumnAuditorError("TWB column auditor failed to read XML file.") from None
    if len(raw_bytes) > MAX_XML_BYTES:
        raise RustTwbColumnAuditorError("TWB column auditor XML file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustTwbColumnAuditorError("TWB column auditor XML must be valid UTF-8.") from None


def _read_bounded_workbook_xml(
    file_path: str, *, allow_twbx: bool = True, force_twbx: bool = False
) -> tuple[str, str]:
    if type(file_path) is not str or not file_path or "\x00" in file_path:
        raise RustTwbColumnAuditorError("TWB column auditor file_path must be a valid string.")
    path = Path(file_path)
    if (
        path.is_symlink()
        or _is_junction(path)
        or any(p.is_symlink() or _is_junction(p) for p in path.parents)
    ):
        raise RustTwbColumnAuditorError(
            "TWB column auditor requires a regular non-symlink workbook file."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustTwbColumnAuditorError(
            "TWB column auditor workbook file does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustTwbColumnAuditorError(
            "TWB column auditor requires a regular non-symlink workbook file."
        )
    if force_twbx or (allow_twbx and file_path.lower().endswith(".twbx")):
        from core.twbx_extractor import cleanup_temp_dir, extract_twb_from_twbx

        temp_dir = ""
        try:
            with path.open("rb") as stream:
                twb_path_str, temp_dir = extract_twb_from_twbx(stream)
            twb_path = Path(twb_path_str).resolve()
            temp_root = Path(temp_dir).resolve()
            _check_no_symlink_chain(twb_path, temp_root)
            return twb_path_str, _read_regular_xml(twb_path)
        except RustTwbColumnAuditorError:
            raise
        except (OSError, ValueError, zipfile.BadZipFile):
            raise RustTwbColumnAuditorError(
                "TWB column auditor failed to extract TWBX workbook."
            ) from None
        finally:
            if temp_dir:
                cleanup_temp_dir(temp_dir)
    return file_path, _read_regular_xml(path)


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
        raise RustTwbColumnAuditorError(f"TWB column auditor {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustTwbColumnAuditorError(f"TWB column auditor {name} must be a str or None.")
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustTwbColumnAuditorError(f"TWB column auditor {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustTwbColumnAuditorError(f"TWB column auditor {name} must be an int.")
    return value


def _require_opt_int(value: Any, name: str) -> int | None:
    if value is None:
        return None
    return _require_int(value, name)


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustTwbColumnAuditorError(f"TWB column auditor {name} must be a list.")
    return [_require_str(item, f"{name}[]") for item in value]


def _serialize_audit(audit: WorkbookAudit) -> dict[str, Any]:
    required_attrs = (
        "file_path",
        "workbook_name",
        "datasources",
        "worksheets_count",
        "dashboards_count",
        "total_columns",
        "total_used",
        "total_unused",
    )
    if any(not hasattr(audit, attr) for attr in required_attrs):
        raise RustTwbColumnAuditorError("TWB column auditor audit must be a WorkbookAudit.")
    datasources = audit.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustTwbColumnAuditorError("TWB column auditor audit.datasources must be a list.")
    serialized_ds: list[dict[str, Any]] = []
    for ds in datasources:
        columns = getattr(ds, "columns", None)
        if not isinstance(columns, list) or len(columns) > MAX_ITEMS:
            raise RustTwbColumnAuditorError("TWB column auditor ds.columns must be a list.")
        serialized_cols = [
            {
                "name": _require_str(getattr(col, "name", None), "column.name"),
                "local_name": _require_str(getattr(col, "local_name", None), "column.local_name"),
                "data_type": _require_str(getattr(col, "data_type", None), "column.data_type"),
                "width": _require_opt_int(getattr(col, "width", None), "column.width"),
                "aggregation": _require_opt_str(
                    getattr(col, "aggregation", None), "column.aggregation"
                ),
                "is_used": _require_bool(getattr(col, "is_used", None), "column.is_used"),
                "is_hidden": _require_bool(getattr(col, "is_hidden", None), "column.is_hidden"),
                "is_calculated": _require_bool(
                    getattr(col, "is_calculated", None), "column.is_calculated"
                ),
                "used_in_worksheets": _require_str_list(
                    getattr(col, "used_in_worksheets", None), "column.used_in_worksheets"
                ),
            }
            for col in columns
        ]
        serialized_ds.append(
            {
                "name": _require_str(getattr(ds, "name", None), "ds.name"),
                "caption": _require_str(getattr(ds, "caption", None), "ds.caption"),
                "table": _require_opt_str(getattr(ds, "table", None), "ds.table"),
                "schema": _require_opt_str(getattr(ds, "schema", None), "ds.schema"),
                "server": _require_opt_str(getattr(ds, "server", None), "ds.server"),
                "database": _require_opt_str(getattr(ds, "database", None), "ds.database"),
                "total_columns": _require_int(
                    getattr(ds, "total_columns", None), "ds.total_columns"
                ),
                "used_columns": _require_int(getattr(ds, "used_columns", None), "ds.used_columns"),
                "unused_columns": _require_int(
                    getattr(ds, "unused_columns", None), "ds.unused_columns"
                ),
                "hidden_columns": _require_int(
                    getattr(ds, "hidden_columns", None), "ds.hidden_columns"
                ),
                "connection_class": _require_opt_str(
                    getattr(ds, "connection_class", None), "ds.connection_class"
                ),
                "custom_sql": _require_opt_str(getattr(ds, "custom_sql", None), "ds.custom_sql"),
                "columns": serialized_cols,
            }
        )
    return {
        "file_path": _require_str(audit.file_path, "file_path"),
        "workbook_name": _require_str(audit.workbook_name, "workbook_name"),
        "datasources": serialized_ds,
        "worksheets_count": _require_int(audit.worksheets_count, "worksheets_count"),
        "dashboards_count": _require_int(audit.dashboards_count, "dashboards_count"),
        "total_columns": _require_int(audit.total_columns, "total_columns"),
        "total_used": _require_int(audit.total_used, "total_used"),
        "total_unused": _require_int(audit.total_unused, "total_unused"),
    }


def _reconstruct_column(payload: Any) -> ColumnInfo:
    from core.twb_column_auditor import ColumnInfo

    if not isinstance(payload, dict) or set(payload) != _COLUMN_KEYS:
        raise RustTwbColumnAuditorError("TWB column auditor column payload shape is invalid.")
    return ColumnInfo(
        name=_require_str(payload["name"], "column.name"),
        local_name=_require_str(payload["local_name"], "column.local_name"),
        data_type=_require_str(payload["data_type"], "column.data_type"),
        width=_require_opt_int(payload["width"], "column.width"),
        aggregation=_require_opt_str(payload["aggregation"], "column.aggregation"),
        is_used=_require_bool(payload["is_used"], "column.is_used"),
        is_hidden=_require_bool(payload["is_hidden"], "column.is_hidden"),
        is_calculated=_require_bool(payload["is_calculated"], "column.is_calculated"),
        used_in_worksheets=_require_str_list(
            payload["used_in_worksheets"], "column.used_in_worksheets"
        ),
    )


def _reconstruct_datasource(payload: Any) -> DatasourceAudit:
    from core.twb_column_auditor import DatasourceAudit

    if not isinstance(payload, dict) or set(payload) != _DATASOURCE_KEYS:
        raise RustTwbColumnAuditorError("TWB column auditor datasource payload shape is invalid.")
    raw_cols = payload["columns"]
    if not isinstance(raw_cols, list) or len(raw_cols) > MAX_ITEMS:
        raise RustTwbColumnAuditorError("TWB column auditor columns payload is invalid.")
    columns = [_reconstruct_column(item) for item in raw_cols]
    return DatasourceAudit(
        name=_require_str(payload["name"], "ds.name"),
        caption=_require_str(payload["caption"], "ds.caption"),
        table=_require_opt_str(payload["table"], "ds.table"),
        schema=_require_opt_str(payload["schema"], "ds.schema"),
        server=_require_opt_str(payload["server"], "ds.server"),
        database=_require_opt_str(payload["database"], "ds.database"),
        total_columns=_require_int(payload["total_columns"], "ds.total_columns"),
        used_columns=_require_int(payload["used_columns"], "ds.used_columns"),
        unused_columns=_require_int(payload["unused_columns"], "ds.unused_columns"),
        hidden_columns=_require_int(payload["hidden_columns"], "ds.hidden_columns"),
        connection_class=_require_opt_str(payload["connection_class"], "ds.connection_class"),
        custom_sql=_require_opt_str(payload["custom_sql"], "ds.custom_sql"),
        columns=columns,
    )


def _reconstruct_audit(payload: Any, expected_file_path: str) -> WorkbookAudit:
    from core.twb_column_auditor import WorkbookAudit

    if not isinstance(payload, dict) or set(payload) != _AUDIT_KEYS:
        raise RustTwbColumnAuditorError("TWB column auditor audit payload shape is invalid.")
    file_path = _require_str(payload["file_path"], "file_path")
    if file_path != expected_file_path:
        raise RustTwbColumnAuditorError("TWB column auditor file_path mismatch.")
    workbook_name = _require_str(payload["workbook_name"], "workbook_name")
    expected_workbook_name = os.path.basename(expected_file_path).replace(".twb", "")
    if workbook_name != expected_workbook_name:
        raise RustTwbColumnAuditorError("TWB column auditor workbook_name mismatch.")
    raw_ds = payload["datasources"]
    if not isinstance(raw_ds, list) or len(raw_ds) > MAX_ITEMS:
        raise RustTwbColumnAuditorError("TWB column auditor datasources payload is invalid.")
    datasources = [_reconstruct_datasource(item) for item in raw_ds]
    return WorkbookAudit(
        file_path=file_path,
        workbook_name=workbook_name,
        datasources=datasources,
        worksheets_count=_require_int(payload["worksheets_count"], "worksheets_count"),
        dashboards_count=_require_int(payload["dashboards_count"], "dashboards_count"),
        total_columns=_require_int(payload["total_columns"], "total_columns"),
        total_used=_require_int(payload["total_used"], "total_used"),
        total_unused=_require_int(payload["total_unused"], "total_unused"),
    )


def audit_twb_native(twb_path: str) -> WorkbookAudit:
    resolved_path, xml = _read_bounded_workbook_xml(twb_path, allow_twbx=False)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "audit_twb",
            "file_path": resolved_path,
            "xml": xml,
        }
    )
    if set(response) != {"protocol", "status", "audit"}:
        raise RustTwbColumnAuditorError("TWB column auditor response shape is invalid.")
    return _reconstruct_audit(response["audit"], resolved_path)


def audit_twbx_native(twbx_path: str) -> WorkbookAudit:
    extracted_twb_path, xml = _read_bounded_workbook_xml(twbx_path, force_twbx=True)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "audit_twbx",
            "file_path": extracted_twb_path,
            "xml": xml,
        }
    )
    if set(response) != {"protocol", "status", "audit"}:
        raise RustTwbColumnAuditorError("TWB column auditor response shape is invalid.")
    return _reconstruct_audit(response["audit"], extracted_twb_path)


def generate_audit_report_native(audit: WorkbookAudit) -> str:
    payload = _serialize_audit(audit)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_audit_report",
            "audit": payload,
        }
    )
    if set(response) != {"protocol", "status", "report"} or type(response["report"]) is not str:
        raise RustTwbColumnAuditorError("TWB column auditor report response shape is invalid.")
    return response["report"]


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
            if a.keys() != b.keys():
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            fields = tuple(a.__dataclass_fields__)
            pending.extend((getattr(a, f), getattr(b, f)) for f in fields)
        elif a != b:
            return False
    return True


def _same_twbx_audit(left: WorkbookAudit, right: WorkbookAudit) -> bool:
    if type(left) is not type(right):
        return False
    if os.path.basename(left.file_path) != os.path.basename(right.file_path):
        return False
    return _same(replace(left, file_path=""), replace(right, file_path=""))


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    comparator: Callable[[_T, _T], bool] = _same,
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=comparator)


def dispatch_audit_twb(
    twb_path: str,
    oracle: Callable[[str], WorkbookAudit],
) -> WorkbookAudit:
    return _dispatch(
        lambda: oracle(twb_path),
        lambda: audit_twb_native(twb_path),
    )


def dispatch_audit_twbx(
    twbx_path: str,
    oracle: Callable[[str], WorkbookAudit],
) -> WorkbookAudit:
    return _dispatch(
        lambda: oracle(twbx_path),
        lambda: audit_twbx_native(twbx_path),
        _same_twbx_audit,
    )


def dispatch_generate_audit_report(
    audit: WorkbookAudit,
    oracle: Callable[[WorkbookAudit], str],
) -> str:
    return _dispatch(
        lambda: oracle(audit),
        lambda: generate_audit_report_native(audit),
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
    "RustTwbColumnAuditorError",
    "TIMEOUT_SECONDS",
    "audit_twb_native",
    "audit_twbx_native",
    "configured_binary",
    "configured_mode",
    "dispatch_audit_twb",
    "dispatch_audit_twbx",
    "dispatch_generate_audit_report",
    "generate_audit_report_native",
    "parse_response",
]
