from __future__ import annotations

import errno
import gc
import importlib
import importlib.metadata
import json
import math
import os
import struct
import sys
from collections import deque
from collections.abc import Callable
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from typing import Any, BinaryIO
from zipfile import ZipFile

PROTOCOL = "dataviz.pbix-model.v4"
PACKAGES = ("apsw", "kaitaistruct", "numpy", "pandas", "pbixray", "xpress8", "xpress9", "xmhuffman")
BATCH_MAGIC = b"B"
ENC_NULL_ONLY = 0
ENC_INT = 1
ENC_FLOAT64 = 2
ENC_BOOL = 3
ENC_UTF8_FLAT = 4
ENC_UTF8_DICT = 5
ENC_DATETIME = 6
MAX_BATCH_ROWS = 262_144
MAX_BATCH_BYTES = 128 * 1024 * 1024
_WORKER_CHUNK_ROWS = 65_536
_MEMORY_CAP = 2 * 1024**3
_LIMIT_ERRNOS = frozenset({errno.EMFILE, errno.ENFILE, errno.ENOMEM, errno.EFBIG})
_TYPES = {2: "string", 6: "int64", 8: "double", 9: "dateTime", 10: "decimal", 11: "boolean"}
_CARDINALITY = {1: "one", 2: "many"}
_SUMMARY = {
    1: "default",
    2: "none",
    3: "sum",
    4: "min",
    5: "max",
    6: "count",
    7: "average",
    8: "distinctCount",
}
_SECURITY_TABLES = (
    ("Role", "security_role"),
    ("RoleMembership", "security_role_membership"),
    ("TablePermission", "security_table_permission"),
    ("ColumnPermission", "security_column_permission"),
)
_MODEL_MODES = {
    1: "model_mode_direct_query",
    2: "model_mode_push",
    4: "model_mode_dual",
    5: "model_mode_direct_lake",
}
_COLUMN_STATES = {
    3: "column_state_no_data",
    4: "column_state_calc_needed",
    5: "column_state_error",
    7: "column_state_error",
    8: "column_state_error",
    10: "column_state_error",
}
_COLUMN_UNSUPPORTED_TYPES = {
    17: "column_data_type_binary",
    19: "column_data_type_unknown",
    20: "column_data_type_variant",
}
_PARTITION_TYPES = {
    1: "partition_type_query",
    3: "partition_type_none",
    5: "partition_type_entity",
    6: "partition_type_calc_group",
    7: "partition_type_inferred",
}
_PARTITION_MODES = {
    1: "partition_mode_direct_query",
    3: "partition_mode_push",
    4: "partition_mode_dual",
    5: "partition_mode_direct_lake",
}
_PARTITION_STATES = {
    3: "partition_state_no_data",
    5: "partition_state_error",
    7: "partition_state_error",
    8: "partition_state_error",
    10: "partition_state_error",
}
_MEASURE_STATES = {
    3: "measure_state_no_data",
    4: "measure_state_calc_needed",
    5: "measure_state_semantic_error",
    7: "measure_state_evaluation_error",
    8: "measure_state_dependency_error",
    10: "measure_state_syntax_error",
}
INVALID_MEASURE_REASONS: frozenset[str] = frozenset(
    {
        *_MEASURE_STATES.values(),
        "measure_state_other",
        "measure_invalid_expression",
        "measure_invalid_format",
        "measure_invalid_metadata",
    }
)
_DAX_KEYWORDS = frozenset(
    {
        "and",
        "asc",
        "at",
        "by",
        "column",
        "create",
        "define",
        "desc",
        "evaluate",
        "false",
        "in",
        "measure",
        "not",
        "or",
        "order",
        "return",
        "start",
        "table",
        "true",
        "var",
    }
)
_RELATIONSHIP_STATES = {
    3: "relationship_state_no_data",
    5: "relationship_state_error",
    7: "relationship_state_error",
    8: "relationship_state_error",
    10: "relationship_state_error",
}
DIAGNOSTICS: dict[str, frozenset[str]] = {
    "security": frozenset(detail for _, detail in _SECURITY_TABLES),
    "budget": frozenset(
        {
            "max_tables",
            "max_rows",
            "max_cells",
            "output_limit",
            "timeout",
            "invalid_max_seconds",
            "MemoryError",
            "OSError",
        }
    ),
    "unsupported": frozenset(
        {
            "metadata_source",
            "model_mode_direct_query",
            "model_mode_push",
            "model_mode_dual",
            "model_mode_direct_lake",
            "model_mode_other",
            "calculation_group",
            "model_no_tables",
            "model_no_data_tables",
            "table_no_columns",
            "table_no_partitions",
            "column_state_no_data",
            "column_state_calc_needed",
            "column_state_error",
            "column_state_other",
            "column_type_other",
            "column_data_type_binary",
            "column_data_type_variant",
            "column_data_type_unknown",
            "column_data_type_other",
            "column_summarize_by",
            "partition_type_query",
            "partition_type_none",
            "partition_type_entity",
            "partition_type_calc_group",
            "partition_type_inferred",
            "partition_type_other",
            "partition_mode_direct_query",
            "partition_mode_push",
            "partition_mode_dual",
            "partition_mode_direct_lake",
            "partition_mode_other",
            "partition_state_no_data",
            "partition_state_error",
            "partition_state_other",
            "measure_state_no_data",
            "measure_state_calc_needed",
            "measure_state_semantic_error",
            "measure_state_evaluation_error",
            "measure_state_dependency_error",
            "measure_state_syntax_error",
            "measure_state_other",
            "expression_kind_other",
            "relationship_type_other",
            "relationship_state_no_data",
            "relationship_state_error",
            "relationship_state_other",
            "relationship_active_other",
            "relationship_join_date_part_only",
            "relationship_join_on_date_other",
            "relationship_cardinality_other",
            "relationship_cross_filter_auto",
            "relationship_cross_filter_other",
            "value_encoded_base_id",
            "value_encoded_magnitude",
            "scalar_nonfinite_decimal",
            "scalar_decimal_precision",
            "scalar_bytes",
            "scalar_type_other",
        }
    ),
    "invalid": frozenset(
        {
            "invalid_path",
            "missing_data_model",
            "model_row_count",
            "empty_text",
            "duplicate_name",
            "missing_sort_by_column",
            "partition_record_count",
            "measure_unknown_table",
            "relationship_missing_endpoint",
            "schema_table_mismatch",
            "frame_column_mismatch",
            "row_count_mismatch",
            "invalid_scan_report",
            "empty_tables",
            "model_roles",
            "invalid_table_schema",
            "invalid_measure_metadata",
            "row_count_overflow",
            "invalid_row_value",
            "empty_batch",
        }
    ),
}


class _Rejected(ValueError):
    def __init__(self, code: str, detail: str | None = None) -> None:
        if code not in DIAGNOSTICS or (detail is not None and detail not in DIAGNOSTICS[code]):
            raise ValueError(f"Unknown rejection diagnostic: {code}:{detail}")
        self.code = code
        self.detail = detail
        super().__init__(code)


def _job_limit(limit: int) -> None:
    import ctypes
    from ctypes import wintypes

    class BasicLimits(ctypes.Structure):
        _fields_ = [
            ("process_time", ctypes.c_longlong),
            ("job_time", ctypes.c_longlong),
            ("flags", wintypes.DWORD),
            ("minimum_working_set", ctypes.c_size_t),
            ("maximum_working_set", ctypes.c_size_t),
            ("active_processes", wintypes.DWORD),
            ("affinity", ctypes.c_size_t),
            ("priority", wintypes.DWORD),
            ("scheduling", wintypes.DWORD),
        ]

    class Counters(ctypes.Structure):
        _fields_ = [
            (name, ctypes.c_ulonglong)
            for name in (
                "reads",
                "writes",
                "others",
                "read_bytes",
                "written_bytes",
                "other_bytes",
            )
        ]

    class ExtendedLimits(ctypes.Structure):
        _fields_ = [
            ("basic", BasicLimits),
            ("counters", Counters),
            ("process_memory", ctypes.c_size_t),
            ("job_memory", ctypes.c_size_t),
            ("peak_process_memory", ctypes.c_size_t),
            ("peak_job_memory", ctypes.c_size_t),
        ]

    job_object_extended_limit_information = 9
    job_object_limit_job_memory = 0x200
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.CreateJobObjectW.argtypes = (wintypes.LPVOID, wintypes.LPCWSTR)
    kernel32.SetInformationJobObject.argtypes = (
        wintypes.HANDLE,
        ctypes.c_int,
        wintypes.LPVOID,
        wintypes.DWORD,
    )
    kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel32.GetCurrentProcess.restype = wintypes.HANDLE
    job = kernel32.CreateJobObjectW(None, None)
    limits = ExtendedLimits()
    limits.basic.flags = job_object_limit_job_memory
    limits.job_memory = limit
    configured = job and kernel32.SetInformationJobObject(
        job, job_object_extended_limit_information, ctypes.byref(limits), ctypes.sizeof(limits)
    )
    if not (configured and kernel32.AssignProcessToJobObject(job, kernel32.GetCurrentProcess())):
        raise ctypes.WinError(ctypes.get_last_error())


def _restrict(seconds: float, *, allow_spill: bool = False) -> None:
    os.environ.update(OPENBLAS_NUM_THREADS="1", OMP_NUM_THREADS="1", MKL_NUM_THREADS="1")
    if sys.platform == "linux":
        import resource

        for kind, cap in (
            (resource.RLIMIT_AS, _MEMORY_CAP),
            (resource.RLIMIT_CPU, math.ceil(seconds)),
            (resource.RLIMIT_CORE, 0),
            (resource.RLIMIT_FSIZE, _MEMORY_CAP if allow_spill else 0),
            (resource.RLIMIT_NOFILE, 64),
        ):
            soft, hard = resource.getrlimit(kind)
            limit = min(n for n in (soft, hard, cap) if n != resource.RLIM_INFINITY)
            resource.setrlimit(kind, (limit, limit))
    elif sys.platform == "win32":
        _job_limit(_MEMORY_CAP)


def _load() -> dict[str, str]:
    importlib.import_module("core.security.credential_safety")
    for name in ("pbixray.meta", *PACKAGES):
        importlib.import_module(name)
    return {name: importlib.metadata.version(name) for name in PACKAGES}


class _Channel:
    def __init__(self, stream: BinaryIO) -> None:
        self._stream = stream

    def __call__(self, value: Any) -> None:
        data = json.dumps(
            value, separators=(",", ":"), default=_scalar, allow_nan=False, ensure_ascii=False
        )
        self._stream.write(data.encode("utf-8") + b"\n")
        self._stream.flush()

    def write_raw(self, data: bytes) -> None:
        self._stream.write(data)
        self._stream.flush()


def _writer(stream: BinaryIO) -> _Channel:
    return _Channel(stream)


def _private_channel() -> _Channel:
    target = sys.stdout.fileno()
    stream = open(os.dup(target), "wb")
    null = os.open(os.devnull, os.O_WRONLY)
    try:
        os.dup2(null, target)
    finally:
        os.close(null)
    return _writer(stream)


def _check_security(db: Any) -> None:
    for table, detail in _SECURITY_TABLES:
        if db.execute(f"SELECT 1 FROM [{table}] LIMIT 1").fetchone():
            raise _Rejected("security", detail)


def _text(value: Any) -> str:
    if not isinstance(value, str) or not value.strip() or "\0" in value:
        raise _Rejected("invalid", "empty_text")
    return value


def _unique(items: list[dict[str, Any]]) -> None:
    if len({_text(item["name"]).casefold() for item in items}) != len(items):
        raise _Rejected("invalid", "duplicate_name")


def invalid_measure_expression(reason: str) -> str:
    if reason not in INVALID_MEASURE_REASONS:
        raise ValueError(f"Unknown invalid measure reason: {reason}")
    return f'ERROR("pbix_invalid_measure:{reason}")'


def scan_dax_measure_references(
    expression: str,
    measure_names_cf: frozenset[str],
    table_columns_cf: frozenset[tuple[str, str]],
    *,
    own_table_cf: str | None = None,
) -> set[str] | None:
    refs: set[str] = set()
    qualifier: tuple[str, bool] | None = None
    saw_separator = False
    index = 0
    length = len(expression)
    while index < length:
        char = expression[index]
        if char.isspace():
            saw_separator = True
            index += 1
            continue
        if expression.startswith("--", index) or expression.startswith("//", index):
            newline = expression.find("\n", index + 2)
            index = length if newline == -1 else newline + 1
            saw_separator = True
            continue
        if expression.startswith("/*", index):
            end = expression.find("*/", index + 2)
            if end == -1:
                return None
            index = end + 2
            saw_separator = True
            continue
        if char == '"':
            qualifier = None
            saw_separator = False
            index += 1
            closed = False
            while index < length:
                if expression[index] == '"':
                    if index + 1 < length and expression[index + 1] == '"':
                        index += 2
                        continue
                    index += 1
                    closed = True
                    break
                index += 1
            if not closed:
                return None
            continue
        if char == "'":
            index += 1
            start = index
            parts: list[str] = []
            closed = False
            while index < length:
                if expression[index] == "'":
                    if index + 1 < length and expression[index + 1] == "'":
                        parts.append(expression[start : index + 1])
                        index += 2
                        start = index
                        continue
                    parts.append(expression[start:index])
                    index += 1
                    closed = True
                    break
                index += 1
            if not closed:
                return None
            qualifier = ("".join(parts).casefold(), True)
            saw_separator = False
            continue
        if char == "[":
            index += 1
            start = index
            parts = []
            closed = False
            while index < length:
                if expression[index] == "]":
                    if index + 1 < length and expression[index + 1] == "]":
                        parts.append(expression[start : index + 1])
                        index += 2
                        start = index
                        continue
                    parts.append(expression[start:index])
                    index += 1
                    closed = True
                    break
                index += 1
            if not closed:
                return None
            name_cf = "".join(parts).casefold()
            if name_cf in measure_names_cf:
                qual_cf: str | None = None
                if qualifier is not None:
                    q_name, is_quoted = qualifier
                    if is_quoted or not saw_separator or q_name not in _DAX_KEYWORDS:
                        qual_cf = q_name
                if qual_cf is not None and (qual_cf, name_cf) in table_columns_cf:
                    pass
                elif (
                    qual_cf is None
                    and own_table_cf is not None
                    and (own_table_cf, name_cf) in table_columns_cf
                ):
                    pass
                else:
                    refs.add(name_cf)
            qualifier = None
            saw_separator = False
            continue
        if char.isalpha() or char == "_":
            start = index
            index += 1
            while index < length and (expression[index].isalnum() or expression[index] in "_.$"):
                index += 1
            qualifier = (expression[start:index].casefold(), False)
            saw_separator = False
            continue
        qualifier = None
        saw_separator = False
        index += 1
    return refs


def _sanitize(model: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    from core.security.credential_safety import REDACTED, _merge_reports, sanitize_json_value

    safe, scan = sanitize_json_value(model, source="DataModel")
    scans = [scan]
    for expr in safe["expressions"]:
        name = "".join(expr["name"].split())
        parameter, report = sanitize_json_value({name: expr["expression"]}, source="Expression")
        if parameter[name] == REDACTED and expr["expression"] != REDACTED:
            scans.append(report)
            expr["expression"] = REDACTED
    return safe, _merge_reports(scans, scanned_files=1).to_dict()


def _prepare_schema(schema: Any) -> None:
    schema.loc[schema["PandasDataType"] == "bool", "PandasDataType"] = "boolean"
    encoded = schema[schema["Dictionary"].isna() & schema["HIDX"].notna()]
    for column in encoded.itertuples():
        if column.PandasDataType in ("Int64", "decimal.Decimal"):
            if not -(2**53) < int(column.BaseId) < 2**53 - 2**32:
                raise _Rejected("unsupported", "value_encoded_base_id")
            if column.Magnitude != 1:
                raise _Rejected("unsupported", "value_encoded_magnitude")


def _columns(db: Any, table_id: int, names: dict[tuple[int, int], str]) -> list[dict[str, Any]]:
    columns = []
    sorts: list[tuple[dict[str, Any], int]] = []
    for row in db.execute(
        """SELECT ID, COALESCE(ExplicitName,InferredName), Type, State, ExplicitDataType,
                  InferredDataType, SourceColumn, Expression, IsHidden, IsKey, FormatString, SummarizeBy,
                  SortByColumnID
           FROM [Column] WHERE TableID=? AND Type<>3 ORDER BY ID""",
        (table_id,),
    ):
        (
            cid,
            name,
            kind,
            state,
            explicit,
            inferred,
            source,
            expression,
            hidden,
            key,
            fmt,
            summary,
            sort_by,
        ) = row
        if state != 1:
            raise _Rejected("unsupported", _COLUMN_STATES.get(state, "column_state_other"))
        if kind not in (1, 2, 4):
            raise _Rejected("unsupported", "column_type_other")
        data_type = inferred if explicit == 1 else explicit
        if data_type not in _TYPES:
            raise _Rejected(
                "unsupported",
                _COLUMN_UNSUPPORTED_TYPES.get(data_type, "column_data_type_other"),
            )
        if summary not in _SUMMARY:
            raise _Rejected("unsupported", "column_summarize_by")
        names[table_id, cid] = _text(name)
        column = {
            "name": name,
            "dataType": _TYPES[data_type],
            "isHidden": bool(hidden),
            "isKey": bool(key),
            "formatString": fmt or "",
            "summarizeBy": _SUMMARY[summary],
        }
        if kind == 2:
            column.update(type="calculated", expression=_text(expression))
        else:
            column["sourceColumn"] = source or name
            if kind == 4:
                column["type"] = "calculatedTableColumn"
        if sort_by:
            sorts.append((column, sort_by))
        columns.append(column)
    for column, sort_by in sorts:
        if (table_id, sort_by) not in names:
            raise _Rejected("invalid", "missing_sort_by_column")
        column["sortByColumn"] = names[table_id, sort_by]
    _unique(columns)
    return columns


def _partitions(db: Any, table_id: int, *, has_columns: bool = True) -> tuple[list[dict[str, Any]], int]:
    partitions = []
    rows = 0
    for name, kind, mode, state, query, count in db.execute(
        """SELECT p.Name,p.Type,p.Mode,p.State,p.QueryDefinition,s.RecordCount
           FROM Partition p LEFT JOIN PartitionStorage ps ON ps.ID=p.PartitionStorageID
           LEFT JOIN SegmentMapStorage s ON s.ID=ps.SegmentMapStorageID
           WHERE p.TableID=? ORDER BY ps.StoragePosition""",
        (table_id,),
    ):
        if kind not in (2, 4):
            raise _Rejected("unsupported", _PARTITION_TYPES.get(kind, "partition_type_other"))
        if mode not in (0, 2):
            raise _Rejected("unsupported", _PARTITION_MODES.get(mode, "partition_mode_other"))
        if state != 1:
            raise _Rejected("unsupported", _PARTITION_STATES.get(state, "partition_state_other"))
        if has_columns:
            if type(count) is not int or count < 0:
                raise _Rejected("invalid", "partition_record_count")
            rows += count
        partitions.append(
            {
                "name": name,
                "mode": "import",
                "source": {"type": "m" if kind == 4 else "calculated", "expression": _text(query)},
            }
        )
    if not partitions:
        raise _Rejected("unsupported", "table_no_partitions")
    _unique(partitions)
    return partitions, rows


def _is_naive_temporal(value: Any) -> bool:
    return value is None or (isinstance(value, datetime) and value.tzinfo is None)


def _validate_date_part_batch(values: Any, checks: frozenset[int]) -> None:
    for col_index in checks:
        if not all(_is_naive_temporal(cell) for cell in values[:, col_index]):
            raise _Rejected("unsupported", "relationship_join_date_part_only")


def _relationships(
    db: Any,
    tables: dict[int, Any],
    names: dict[tuple[int, int], str],
) -> tuple[list[dict[str, Any]], frozenset[tuple[str, str]]]:
    result = []
    date_part_endpoints: set[tuple[str, str]] = set()
    column_types = {
        (tid, col["name"]): col["dataType"]
        for tid, table in tables.items()
        for col in table["columns"]
    }
    for row in db.execute(
        """SELECT Name,Type,State,IsActive,CrossFilteringBehavior,FromTableID,FromColumnID,
                  FromCardinality,ToTableID,ToColumnID,ToCardinality,JoinOnDateBehavior
           FROM Relationship ORDER BY ID"""
    ):
        name, kind, state, active, cross, ft, fc, fcard, tt, tc, tcard, join = row
        if kind != 1:
            raise _Rejected("unsupported", "relationship_type_other")
        if state != 1:
            raise _Rejected(
                "unsupported", _RELATIONSHIP_STATES.get(state, "relationship_state_other")
            )
        if active not in (0, 1):
            raise _Rejected("unsupported", "relationship_active_other")
        if join not in (1, 2):
            raise _Rejected("unsupported", "relationship_join_on_date_other")
        if fcard not in _CARDINALITY or tcard not in _CARDINALITY:
            raise _Rejected("unsupported", "relationship_cardinality_other")
        if cross not in (1, 2):
            raise _Rejected(
                "unsupported",
                "relationship_cross_filter_auto" if cross == 3 else "relationship_cross_filter_other",
            )
        if ft not in tables or tt not in tables or (ft, fc) not in names or (tt, tc) not in names:
            raise _Rejected("invalid", "relationship_missing_endpoint")
        from_table, from_col = tables[ft]["name"], names[ft, fc]
        to_table, to_col = tables[tt]["name"], names[tt, tc]
        relationship = {
            "name": name,
            "isActive": bool(active),
            "fromTable": from_table,
            "fromColumn": from_col,
            "toTable": to_table,
            "toColumn": to_col,
            "fromCardinality": _CARDINALITY[fcard],
            "toCardinality": _CARDINALITY[tcard],
            "crossFilteringBehavior": {1: "oneDirection", 2: "bothDirections"}[cross],
        }
        if join == 2:
            if (
                column_types.get((ft, from_col)) != "dateTime"
                or column_types.get((tt, to_col)) != "dateTime"
            ):
                raise _Rejected("unsupported", "relationship_join_date_part_only")
            relationship["joinOnDateBehavior"] = "datePartOnly"
            date_part_endpoints.update(((from_table, from_col), (to_table, to_col)))
        result.append(relationship)
    _unique(result)
    return result, frozenset(date_part_endpoints)


def _extract_metadata(
    db: Any, limits: dict[str, Any]
) -> tuple[dict[str, Any], list[int], frozenset[tuple[str, str]]]:
    _check_security(db)
    modes = list(db.execute("SELECT DefaultMode FROM Model"))
    if len(modes) != 1:
        raise _Rejected("invalid", "model_row_count")
    default_mode = modes[0][0]
    if default_mode != 0:
        raise _Rejected("unsupported", _MODEL_MODES.get(default_mode, "model_mode_other"))
    if db.execute("SELECT 1 FROM CalculationGroup LIMIT 1").fetchone():
        raise _Rejected("unsupported", "calculation_group")
    tables: dict[int, dict[str, Any]] = {}
    names: dict[tuple[int, int], str] = {}
    counts: list[int] = []
    rows = cells = 0
    for tid, name, hidden in db.execute(
        "SELECT ID,Name,IsHidden FROM [Table] WHERE SystemFlags<>1 ORDER BY ID"
    ):
        if len(tables) >= limits["max_decoder_calls"]:
            raise _Rejected("budget", "max_tables")
        columns = _columns(db, tid, names)
        partitions, count = _partitions(db, tid, has_columns=bool(columns))
        if columns:
            rows += count
            cells += count * len(columns)
            if rows > limits["max_rows"]:
                raise _Rejected("budget", "max_rows")
            if cells > limits["max_cells"]:
                raise _Rejected("budget", "max_cells")
        counts.append(count if columns else 0)
        tables[tid] = {
            "name": name,
            "isHidden": bool(hidden),
            "columns": columns,
            "measures": [],
            "partitions": partitions,
        }
    if not tables:
        raise _Rejected("unsupported", "model_no_tables")
    _unique(list(tables.values()))
    table_columns_cf = frozenset(
        (table["name"].casefold(), col["name"].casefold())
        for table in tables.values()
        for col in table["columns"]
    )
    seen_measures: set[str] = set()
    measures_by_cf: dict[str, dict[str, Any]] = {}
    raw_expressions: dict[str, str] = {}
    invalid_reasons: dict[str, str] = {}
    for tid, name, expression, fmt, hidden, state in db.execute(
        "SELECT TableID,Name,Expression,FormatString,IsHidden,State FROM Measure ORDER BY ID"
    ):
        if tid not in tables:
            raise _Rejected("invalid", "measure_unknown_table")
        measure_name = _text(name)
        name_cf = measure_name.casefold()
        table_cf = tables[tid]["name"].casefold()
        if name_cf in seen_measures or (table_cf, name_cf) in table_columns_cf:
            raise _Rejected("invalid", "duplicate_name")
        seen_measures.add(name_cf)
        invalid_reason: str | None = None
        if type(state) is not int or state != 1:
            invalid_reason = (
                _MEASURE_STATES.get(state, "measure_state_other")
                if type(state) is int
                else "measure_state_other"
            )
        elif not isinstance(expression, str) or not expression.strip() or "\0" in expression:
            invalid_reason = "measure_invalid_expression"
        elif fmt is not None and (not isinstance(fmt, str) or "\0" in fmt):
            invalid_reason = "measure_invalid_format"
        elif hidden is not None and (type(hidden) not in (int, bool) or hidden not in (0, 1)):
            invalid_reason = "measure_invalid_metadata"
        if invalid_reason is not None:
            safe_fmt = fmt if isinstance(fmt, str) and "\0" not in fmt else ""
            safe_hidden = (
                bool(hidden)
                if type(hidden) in (int, bool) and hidden in (0, 1)
                else False
            )
            measure: dict[str, Any] = {
                "name": measure_name,
                "expression": invalid_measure_expression(invalid_reason),
                "formatString": safe_fmt,
                "isHidden": safe_hidden,
                "invalidReason": invalid_reason,
            }
            invalid_reasons[name_cf] = invalid_reason
        else:
            measure = {
                "name": measure_name,
                "expression": expression,
                "formatString": fmt or "",
                "isHidden": bool(hidden),
            }
            raw_expressions[name_cf] = expression
        measures_by_cf[name_cf] = measure
        tables[tid]["measures"].append(measure)
    if invalid_reasons:
        all_measure_names_cf = frozenset(seen_measures)
        dependents: dict[str, list[str]] = {}
        queue: deque[str] = deque(invalid_reasons)
        for name_cf, expr in raw_expressions.items():
            refs = scan_dax_measure_references(expr, all_measure_names_cf, table_columns_cf)
            if refs is None:
                invalid_reasons[name_cf] = "measure_state_dependency_error"
                queue.append(name_cf)
            else:
                for target_cf in refs:
                    dependents.setdefault(target_cf, []).append(name_cf)
        while queue:
            broken_cf = queue.popleft()
            for dep_cf in dependents.get(broken_cf, ()):
                if dep_cf not in invalid_reasons:
                    invalid_reasons[dep_cf] = "measure_state_dependency_error"
                    queue.append(dep_cf)
        for dep_cf, reason in invalid_reasons.items():
            if dep_cf in raw_expressions:
                measure = measures_by_cf[dep_cf]
                measure["expression"] = invalid_measure_expression(reason)
                measure["invalidReason"] = reason
        invalid_set = frozenset(invalid_reasons)
        for table in tables.values():
            table_cf = table["name"].casefold()
            for col in table["columns"]:
                if col.get("type") != "calculated":
                    continue
                refs = scan_dax_measure_references(
                    col["expression"],
                    all_measure_names_cf,
                    table_columns_cf,
                    own_table_cf=table_cf,
                )
                if refs is None or refs & invalid_set:
                    raise _Rejected("unsupported", "column_state_error")
    for table in tables.values():
        if not table["columns"] and not table["measures"]:
            raise _Rejected("unsupported", "table_no_columns")
    if not any(table["columns"] for table in tables.values()):
        raise _Rejected("unsupported", "model_no_data_tables")
    expressions = []
    for name, kind, expression in db.execute(
        "SELECT Name,Kind,Expression FROM Expression ORDER BY ID"
    ):
        if kind != 0:
            raise _Rejected("unsupported", "expression_kind_other")
        expressions.append({"name": name, "kind": "m", "expression": _text(expression)})
    _unique(expressions)
    relationships, date_part_endpoints = _relationships(db, tables, names)
    return (
        {
            "tables": list(tables.values()),
            "relationships": relationships,
            "expressions": expressions,
        },
        counts,
        date_part_endpoints,
    )


def _metadata(db: Any, limits: dict[str, Any]) -> tuple[dict[str, Any], list[int]]:
    model, counts, _ = _extract_metadata(db, limits)
    return model, counts


def _scalar(value: Any) -> float | str:
    if isinstance(value, datetime):
        return value.isoformat()
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise _Rejected("unsupported", "scalar_nonfinite_decimal")
        if Decimal(str(float(value))) != value:
            raise _Rejected("unsupported", "scalar_decimal_precision")
        return float(value)
    if isinstance(value, (bytes, bytearray)):
        raise _Rejected("unsupported", "scalar_bytes")
    raise _Rejected("unsupported", "scalar_type_other")


def _pack_validity(null_mask: Any) -> bytes:
    import numpy as np

    return np.packbits(~null_mask, bitorder="little").tobytes()


def _encode_utf8_items(items: Any) -> tuple[bytes, bytes]:
    import numpy as np

    encoded: list[bytes] = []
    for item in items:
        if type(item) is str:
            encoded.append(item.encode("utf-8"))
        elif isinstance(item, str):
            encoded.append(str(item).encode("utf-8"))
        elif isinstance(item, (bytes, bytearray)):
            raise _Rejected("unsupported", "scalar_bytes")
        else:
            raise _Rejected("unsupported", "scalar_type_other")
    count = len(encoded)
    lengths = np.fromiter((len(b) for b in encoded), dtype=np.uint64, count=count)
    offsets = np.empty(count + 1, dtype=np.uint64)
    offsets[0] = 0
    if count:
        np.cumsum(lengths, out=offsets[1:])
    if int(offsets[-1]) > 0x7FFFFFFF:
        raise _Rejected("budget", "output_limit")
    return offsets.astype("<i4").tobytes(), b"".join(encoded)


def _encode_int_column(series: Any, count: int) -> list[bytes]:
    import numpy as np
    import pandas as pd

    arr = series.array
    if isinstance(arr, pd.arrays.IntegerArray):
        null_mask = np.asarray(arr._mask, dtype=bool)
        data = np.asarray(arr._data, dtype=np.int64)
    elif np.issubdtype(series.dtype, np.integer):
        raw = series.to_numpy(copy=False)
        if raw.dtype == np.uint64 and count and int(raw.max()) >= 2**63:
            raise ValueError("int64_overflow")
        data = raw.astype(np.int64, copy=False)
        null_mask = None
    else:
        if bool(series.isna().all()):
            return [bytes((ENC_NULL_ONLY,))]
        data = np.zeros(count, dtype=np.int64)
        null_mask = np.zeros(count, dtype=bool)
        for index, value in enumerate(series):
            if value is None or value is pd.NA or (type(value) is float and math.isnan(value)):
                null_mask[index] = True
            elif type(value) is int and -(2**63) <= value < 2**63:
                data[index] = value
            elif isinstance(value, (bytes, bytearray)):
                raise _Rejected("unsupported", "scalar_bytes")
            else:
                raise _Rejected("unsupported", "scalar_type_other")
    has_nulls = null_mask is not None and bool(null_mask.any())
    if has_nulls and bool(null_mask.all()):
        return [bytes((ENC_NULL_ONLY,))]
    valid = data[~null_mask] if has_nulls else data
    lo = int(valid.min())
    hi = int(valid.max())
    if -128 <= lo and hi <= 127:
        width, out_dtype = 1, "<i1"
    elif -32768 <= lo and hi <= 32767:
        width, out_dtype = 2, "<i2"
    elif -2147483648 <= lo and hi <= 2147483647:
        width, out_dtype = 4, "<i4"
    else:
        width, out_dtype = 8, "<i8"
    if has_nulls:
        packed = np.where(null_mask, 0, data).astype(out_dtype, copy=False)
        return [bytes((ENC_INT, 1)), _pack_validity(null_mask), bytes((width,)), packed.tobytes()]
    return [bytes((ENC_INT, 0, width)), data.astype(out_dtype, copy=False).tobytes()]


def _encode_float_column(series: Any, count: int, *, is_decimal: bool) -> list[bytes]:
    import numpy as np
    import pandas as pd

    arr = series.array
    if not is_decimal and isinstance(arr, pd.arrays.FloatingArray):
        null_mask = np.asarray(arr._mask, dtype=bool)
        data = np.asarray(arr._data, dtype=np.float64)
    elif not is_decimal and np.issubdtype(series.dtype, np.floating):
        data = series.to_numpy(dtype=np.float64, copy=False)
        null_mask = np.isnan(data)
    elif not is_decimal and isinstance(arr, pd.arrays.IntegerArray):
        null_mask = np.asarray(arr._mask, dtype=bool)
        data = np.asarray(arr._data, dtype=np.float64)
    elif not is_decimal and np.issubdtype(series.dtype, np.integer):
        data = series.to_numpy(dtype=np.float64, copy=False)
        null_mask = None
    else:
        if bool(series.isna().all()):
            return [bytes((ENC_NULL_ONLY,))]
        data = np.zeros(count, dtype="<f8")
        null_mask = np.zeros(count, dtype=bool)
        for index, value in enumerate(series):
            if value is None or value is pd.NA or (type(value) is float and math.isnan(value)):
                null_mask[index] = True
            elif isinstance(value, Decimal):
                if not value.is_finite():
                    raise _Rejected("unsupported", "scalar_nonfinite_decimal")
                converted = float(value)
                tup = value.as_tuple()
                if (
                    len(tup.digits) > 15
                    or not isinstance(tup.exponent, int)
                    or not (-200 <= tup.exponent <= 200)
                ):
                    if Decimal(str(converted)) != value:
                        raise _Rejected("unsupported", "scalar_decimal_precision")
                data[index] = 0.0 if converted == 0.0 else converted
            elif type(value) is float:
                if not math.isfinite(value):
                    raise ValueError("nonfinite_float")
                data[index] = 0.0 if value == 0.0 else value
            elif type(value) is int:
                converted = float(value)
                if is_decimal and int(converted) != value:
                    raise _Rejected("unsupported", "scalar_decimal_precision")
                data[index] = converted
            elif isinstance(value, (bytes, bytearray)):
                raise _Rejected("unsupported", "scalar_bytes")
            else:
                raise _Rejected("unsupported", "scalar_type_other")
        has_nulls = bool(null_mask.any())
        if has_nulls and bool(null_mask.all()):
            return [bytes((ENC_NULL_ONLY,))]
        if has_nulls:
            return [bytes((ENC_FLOAT64, 1)), _pack_validity(null_mask), data.tobytes()]
        return [bytes((ENC_FLOAT64, 0)), data.tobytes()]

    has_nulls = null_mask is not None and bool(null_mask.any())
    if has_nulls and bool(null_mask.all()):
        return [bytes((ENC_NULL_ONLY,))]
    valid = data[~null_mask] if has_nulls else data
    if not bool(np.isfinite(valid).all()):
        raise ValueError("nonfinite_float")
    cleaned = np.where((null_mask if has_nulls else False) | (data == 0.0), 0.0, data).astype(
        "<f8", copy=False
    )
    if has_nulls:
        return [bytes((ENC_FLOAT64, 1)), _pack_validity(null_mask), cleaned.tobytes()]
    return [bytes((ENC_FLOAT64, 0)), cleaned.tobytes()]


def _encode_bool_column(series: Any, count: int) -> list[bytes]:
    import numpy as np
    import pandas as pd

    arr = series.array
    if isinstance(arr, pd.arrays.BooleanArray):
        null_mask = np.asarray(arr._mask, dtype=bool)
        data = np.asarray(arr._data, dtype=np.uint8)
    elif series.dtype == np.bool_:
        data = series.to_numpy(dtype=np.uint8, copy=False)
        null_mask = None
    else:
        if bool(series.isna().all()):
            return [bytes((ENC_NULL_ONLY,))]
        data = np.zeros(count, dtype=np.uint8)
        null_mask = np.zeros(count, dtype=bool)
        for index, value in enumerate(series):
            if value is None or value is pd.NA or (type(value) is float and math.isnan(value)):
                null_mask[index] = True
            elif type(value) is bool:
                data[index] = 1 if value else 0
            elif isinstance(value, (bytes, bytearray)):
                raise _Rejected("unsupported", "scalar_bytes")
            else:
                raise _Rejected("unsupported", "scalar_type_other")
    has_nulls = null_mask is not None and bool(null_mask.any())
    if has_nulls and bool(null_mask.all()):
        return [bytes((ENC_NULL_ONLY,))]
    if has_nulls:
        cleaned = np.where(null_mask, 0, data).astype(np.uint8, copy=False)
        return [bytes((ENC_BOOL, 1)), _pack_validity(null_mask), cleaned.tobytes()]
    return [bytes((ENC_BOOL, 0)), data.astype(np.uint8, copy=False).tobytes()]


def _encode_string_column(
    series: Any,
    count: int,
    dict_cache: dict[int, tuple[int, bytes, bytes]],
) -> list[bytes]:
    import numpy as np
    import pandas as pd

    if isinstance(series.dtype, pd.CategoricalDtype):
        codes = series.cat.codes.to_numpy(dtype="<i4", copy=False)
        null_mask = codes < 0
        if bool(null_mask.all()):
            return [bytes((ENC_NULL_ONLY,))]
        cats = series.cat.categories
        cat_len = len(cats)
        if cat_len <= 4096 or cat_len <= count // 2:
            cache_key = id(cats)
            cached = dict_cache.get(cache_key)
            if cached is None:
                offsets_bytes, data_bytes = _encode_utf8_items(cats.tolist())
                cached = (cat_len, offsets_bytes, data_bytes)
                dict_cache[cache_key] = cached
            dlen, offsets_bytes, data_bytes = cached
            return [
                bytes((ENC_UTF8_DICT,)),
                struct.pack("<I", dlen),
                offsets_bytes,
                data_bytes,
                codes.tobytes(),
            ]
        cat_list = cats.tolist()
        has_nulls = bool(null_mask.any())
        items = ["" if code < 0 else cat_list[int(code)] for code in codes]
        offsets_bytes, data_bytes = _encode_utf8_items(items)
        if has_nulls:
            return [bytes((ENC_UTF8_FLAT, 1)), _pack_validity(null_mask), offsets_bytes, data_bytes]
        return [bytes((ENC_UTF8_FLAT, 0)), offsets_bytes, data_bytes]

    if bool(series.isna().all()):
        return [bytes((ENC_NULL_ONLY,))]
    raw_list = series.tolist()
    null_mask = np.zeros(count, dtype=bool)
    items = []
    for index, value in enumerate(raw_list):
        if value is None or value is pd.NA or (type(value) is float and math.isnan(value)):
            null_mask[index] = True
            items.append("")
        elif isinstance(value, str):
            items.append(value)
        elif isinstance(value, (bytes, bytearray)):
            raise _Rejected("unsupported", "scalar_bytes")
        else:
            raise _Rejected("unsupported", "scalar_type_other")
    has_nulls = bool(null_mask.any())
    if has_nulls and bool(null_mask.all()):
        return [bytes((ENC_NULL_ONLY,))]
    offsets_bytes, data_bytes = _encode_utf8_items(items)
    if has_nulls:
        return [bytes((ENC_UTF8_FLAT, 1)), _pack_validity(null_mask), offsets_bytes, data_bytes]
    return [bytes((ENC_UTF8_FLAT, 0)), offsets_bytes, data_bytes]


def _encode_datetime_column(
    series: Any,
    count: int,
    date_part: bool,
) -> list[bytes]:
    import numpy as np

    if bool(series.isna().all()):
        return [bytes((ENC_NULL_ONLY,))]
    if np.issubdtype(series.dtype, np.datetime64):
        raw = series.to_numpy(copy=False).view("i8")
        nat_mask = raw == np.iinfo(np.int64).min
        has_nulls = bool(nat_mask.any())
        if has_nulls and bool(nat_mask.all()):
            return [bytes((ENC_NULL_ONLY,))]
        unit, _ = np.datetime_data(series.dtype)
        valid_raw = raw[~nat_mask] if has_nulls else raw
        if unit == "s":
            unit_flag = 0
            vals = raw
        elif unit == "ms":
            if bool((valid_raw % 1000 == 0).all()):
                unit_flag = 0
                vals = np.where(nat_mask, 0, raw) // 1000
            else:
                unit_flag = 1
                vals = np.where(nat_mask, 0, raw) * 1000
        elif unit == "us":
            if bool((valid_raw % 1_000_000 == 0).all()):
                unit_flag = 0
                vals = np.where(nat_mask, 0, raw) // 1_000_000
            else:
                unit_flag = 1
                vals = raw
        elif unit == "ns":
            if bool((valid_raw % 1_000_000_000 == 0).all()):
                unit_flag = 0
                vals = np.where(nat_mask, 0, raw) // 1_000_000_000
            elif bool((valid_raw % 1000 == 0).all()):
                unit_flag = 1
                vals = np.where(nat_mask, 0, raw) // 1000
            else:
                return _encode_datetime_object_column(series, count, date_part)
        else:
            return _encode_datetime_object_column(series, count, date_part)
        cleaned = np.where(nat_mask, 0, vals).astype("<i8", copy=False) if has_nulls else vals.astype("<i8", copy=False)
        if has_nulls:
            return [
                bytes((ENC_DATETIME, 1)),
                _pack_validity(nat_mask),
                bytes((unit_flag,)),
                cleaned.tobytes(),
            ]
        return [bytes((ENC_DATETIME, 0, unit_flag)), cleaned.tobytes()]
    return _encode_datetime_object_column(series, count, date_part)


def _encode_datetime_object_column(
    series: Any,
    count: int,
    date_part: bool,
) -> list[bytes]:
    import numpy as np
    import pandas as pd

    null_mask = np.zeros(count, dtype=bool)
    items: list[str] = []
    for index, value in enumerate(series):
        if value is None or value is pd.NA or value is pd.NaT or (type(value) is float and math.isnan(value)):
            null_mask[index] = True
            items.append("")
        elif isinstance(value, datetime):
            if date_part and value.tzinfo is not None:
                raise _Rejected("unsupported", "relationship_join_date_part_only")
            items.append(value.isoformat())
        elif isinstance(value, (bytes, bytearray)):
            raise _Rejected("unsupported", "scalar_bytes")
        else:
            raise _Rejected("unsupported", "scalar_type_other")
    has_nulls = bool(null_mask.any())
    if has_nulls and bool(null_mask.all()):
        return [bytes((ENC_NULL_ONLY,))]
    offsets_bytes, data_bytes = _encode_utf8_items(items)
    if has_nulls:
        return [bytes((ENC_UTF8_FLAT, 1)), _pack_validity(null_mask), offsets_bytes, data_bytes]
    return [bytes((ENC_UTF8_FLAT, 0)), offsets_bytes, data_bytes]


def _encode_batch(
    frame: Any,
    columns: list[str],
    kinds: list[str],
    table_checks: frozenset[int],
    dict_cache: dict[int, tuple[int, bytes, bytes]],
) -> bytes:
    row_count = len(frame)
    parts: list[bytes] = []
    for col_index, (col_name, kind) in enumerate(zip(columns, kinds, strict=True)):
        series = frame[col_name]
        if kind == "int64":
            parts.extend(_encode_int_column(series, row_count))
        elif kind == "double":
            parts.extend(_encode_float_column(series, row_count, is_decimal=False))
        elif kind == "decimal":
            parts.extend(_encode_float_column(series, row_count, is_decimal=True))
        elif kind == "boolean":
            parts.extend(_encode_bool_column(series, row_count))
        elif kind == "string":
            parts.extend(_encode_string_column(series, row_count, dict_cache))
        elif kind == "dateTime":
            parts.extend(_encode_datetime_column(series, row_count, col_index in table_checks))
        else:
            raise _Rejected("unsupported", "column_data_type_other")
    payload = b"".join(parts)
    if len(payload) > MAX_BATCH_BYTES:
        raise _Rejected("budget", "output_limit")
    return BATCH_MAGIC + struct.pack("<II", row_count, len(payload)) + payload


def _decode(path: Path, limits: dict[str, Any], emit: Callable[[Any], None]) -> None:
    from pbixray import PBIXRay
    from pbixray.meta import SqliteMetadataSource

    spill_dir = limits.get("spill_dir")
    use_disk = isinstance(spill_dir, str) and bool(spill_dir)
    write_raw = getattr(emit, "write_raw", None)
    with path.open("rb") as stream:
        with ZipFile(stream) as archive:
            if archive.namelist().count("DataModel") != 1:
                raise _Rejected("invalid", "missing_data_model")
        with PBIXRay(stream, on_disk=use_disk, temp_dir=spill_dir if use_disk else None) as decoder:
            if len(decoder._data_model.decompressed_data) > _MEMORY_CAP:
                raise _Rejected("budget", "MemoryError")
            source = decoder._metadata.source
            if not isinstance(source, SqliteMetadataSource) or source._db is None:
                raise _Rejected("unsupported", "metadata_source")
            raw, counts, date_part_endpoints = _extract_metadata(source._db.conn, limits)
            model, scan = _sanitize(raw)
            _prepare_schema(source.schema_df)
            if {table["name"] for table in model["tables"] if table["columns"]} != set(
                decoder.tables
            ):
                raise _Rejected("invalid", "schema_table_mismatch")
            emit([model, counts, scan])
            for table, count in zip(model["tables"], counts, strict=True):
                if not table["columns"]:
                    continue
                columns = [col["name"] for col in table["columns"]]
                kinds = [col["dataType"] for col in table["columns"]]
                table_checks = frozenset(
                    idx
                    for idx, col in enumerate(columns)
                    if (table["name"], col) in date_part_endpoints
                )
                dict_cache: dict[int, tuple[int, bytes, bytes]] = {}
                seen = 0
                for frame in decoder.iter_table(
                    table["name"], chunk_size=_WORKER_CHUNK_ROWS, strings_as_categorical=True
                ):
                    if frame.empty:
                        continue
                    if set(frame.columns) != set(columns):
                        raise _Rejected("invalid", "frame_column_mismatch")
                    if len(frame) + seen > count:
                        raise _Rejected("invalid", "row_count_mismatch")
                    seen += len(frame)
                    if write_raw is not None:
                        write_raw(_encode_batch(frame, columns, kinds, table_checks, dict_cache))
                    else:
                        ordered = frame[columns]
                        values = ordered.to_numpy(dtype=object, copy=True)
                        values[ordered.isna().to_numpy()] = None
                        if table_checks:
                            _validate_date_part_batch(values, table_checks)
                        emit(values.tolist())
                dict_cache.clear()
                if seen != count:
                    raise _Rejected("invalid", "row_count_mismatch")
                if count >= _WORKER_CHUNK_ROWS:
                    gc.collect()


def _run(source: Path, limits: dict[str, Any], emit: Callable[[Any], None]) -> None:
    try:
        _decode(source, limits, emit)
    except _Rejected as error:
        token: dict[str, str] = {"rejected": error.code}
        if error.detail is not None:
            token["error"] = error.detail
        emit(token)
    except MemoryError:
        emit({"rejected": "budget", "error": "MemoryError"})
    except OSError as error:
        if error.errno in _LIMIT_ERRNOS:
            emit({"rejected": "budget", "error": "OSError"})
        else:
            emit({"rejected": "failed", "error": type(error).__name__})
    except Exception as error:
        emit({"rejected": "invalid", "error": type(error).__name__})


if __name__ == "__main__":
    sys.path.append(str(Path(__file__).resolve().parents[3]))
    emit = _writer(sys.stdout.buffer)
    try:
        source = Path(sys.argv[1])
        limits = json.loads(sys.stdin.buffer.read())
        spill_dir = limits.get("spill_dir")
        _restrict(limits["max_seconds"], allow_spill=isinstance(spill_dir, str) and bool(spill_dir))
        emit = _private_channel()
        versions = _load()
    except Exception as error:
        emit({"rejected": "failed", "error": type(error).__name__})
    else:
        emit({"protocol": PROTOCOL, "versions": versions})
        _run(source, limits, emit)
