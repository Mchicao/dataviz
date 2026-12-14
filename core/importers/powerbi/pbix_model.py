from __future__ import annotations

import hashlib
import importlib.metadata
import io
import json
import logging
import math
import re
import struct
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, BinaryIO

from core.contracts.dataset import Dataset
from core.importers.powerbi.pbix_model_worker import (
    BATCH_MAGIC,
    DIAGNOSTICS,
    ENC_BOOL,
    ENC_DATETIME,
    ENC_FLOAT64,
    ENC_INT,
    ENC_NULL_ONLY,
    ENC_UTF8_DICT,
    ENC_UTF8_FLAT,
    INVALID_MEASURE_REASONS,
    MAX_BATCH_BYTES,
    MAX_BATCH_ROWS,
    PACKAGES,
    PROTOCOL,
    invalid_measure_expression,
    scan_dax_measure_references,
)
from core.importers.powerbi.rust_engine import RustImportFailed, _child_environment
from core.materialize_powerbi import (
    HydrationLimits,
    ParquetDataset,
    PowerBIHydration,
    SourceStatus,
    _ParquetRows,
    _TempDirLease,
)
from core.security.credential_safety import CredentialFinding, CredentialScanReport

logger = logging.getLogger("core.importers.powerbi.pbix_model")

_WORKER = Path(__file__).resolve().with_name("pbix_model_worker.py")
_REJECTIONS = {
    "invalid": "pbix_model_invalid",
    "unsupported": "pbix_model_unsupported",
    "security": "pbix_model_security",
    "budget": "pbix_model_budget",
    "failed": "pbix_model_worker_failed",
}
_EXCEPTION_NAME = re.compile(
    r"(?:[A-Z][A-Za-z0-9]{0,58})?(?:Error|Exception)|BadZip[Ff]ile|LargeZipFile|ExecTraceAbort|error"
)
_SIGKILL, _SIGXCPU, _SIGXFSZ = 9, 24, 25
_STATUS_NO_MEMORY, _STATUS_COMMITMENT_LIMIT = 0xC0000017, 0xC000012D
_BUDGET_EXITS = frozenset(
    {-_SIGKILL, -_SIGXCPU, -_SIGXFSZ, _STATUS_NO_MEMORY, _STATUS_COMMITMENT_LIMIT}
)
_FATAL_STATUS = 0xC0000000
_MEASURE_KEYS = frozenset({"name", "expression", "formatString", "isHidden", "invalidReason"})
_REAP_SECONDS = 5.0
_MAX_JSON_LINE_BYTES = 64 * 1024 * 1024
_ROW_GROUP_ROWS = 122_880
_ROW_GROUP_BYTES = 64 * 1024 * 1024
_MIN_TS_SECONDS = -62_135_596_800
_MAX_TS_SECONDS = 253_402_300_799
_MIN_TS_MICROS = _MIN_TS_SECONDS * 1_000_000
_MAX_TS_MICROS = _MAX_TS_SECONDS * 1_000_000 + 999_999
_NAIVE_TEMPORAL = (
    r"^(?:000[1-9]|00[1-9]\d|0[1-9]\d{2}|[1-9]\d{3})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])"
    r"T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,9})?$"
)
_PBIX_TO_PHYSICAL = {
    "int64": "int64",
    "double": "float64",
    "decimal": "float64",
    "boolean": "boolean",
    "string": "string",
    "dateTime": "string",
}


class PbixModelError(ValueError):
    def __init__(self, reason: str, detail: str | None = None) -> None:
        self.reason = reason
        self.detail = detail
        super().__init__(reason)


@dataclass(frozen=True)
class PbixModelHydration(PowerBIHydration):
    decoder_versions: dict[str, str] | None = None
    model_scan: CredentialScanReport = CredentialScanReport()

    def close(self) -> None:
        for dataset in self.datasets.values():
            if isinstance(dataset, ParquetDataset):
                dataset.close()


class _BoundedStream:
    def __init__(
        self,
        raw: BinaryIO,
        *,
        max_output_bytes: int,
        deadline: float,
        on_overflow: Any = None,
    ) -> None:
        self._raw = raw
        self._max_output_bytes = max_output_bytes
        self._deadline = deadline
        self._on_overflow = on_overflow
        self.bytes_read = 0
        self.first_line = b""
        self._saw_first_line = False
        self._pushback = b""

    def _account(self, count: int) -> None:
        self.bytes_read += count
        if self.bytes_read > self._max_output_bytes:
            if self._on_overflow is not None:
                self._on_overflow()
            raise RustImportFailed("output_limit")
        if time.monotonic() >= self._deadline:
            if self._on_overflow is not None:
                self._on_overflow()
            raise RustImportFailed("timeout")

    def readline(self) -> bytes:
        if time.monotonic() >= self._deadline:
            raise RustImportFailed("timeout")
        limit = min(_MAX_JSON_LINE_BYTES, self._max_output_bytes - self.bytes_read + 1)
        if limit <= 0:
            if self._on_overflow is not None:
                self._on_overflow()
            raise RustImportFailed("output_limit")
        prefix = self._pushback
        self._pushback = b""
        if prefix.endswith(b"\n"):
            line = prefix
        else:
            remaining = max(1, limit - len(prefix))
            chunk = self._raw.readline(remaining)
            line = prefix + chunk
            if chunk:
                self._account(len(chunk))
            elif prefix:
                self._account(0)
        if not self._saw_first_line:
            self.first_line = line
            self._saw_first_line = True
        if len(line) > _MAX_JSON_LINE_BYTES and not line.endswith(b"\n"):
            if self._on_overflow is not None:
                self._on_overflow()
            raise RustImportFailed("output_limit")
        return line

    def read_byte(self) -> bytes:
        if time.monotonic() >= self._deadline:
            raise RustImportFailed("timeout")
        if self._pushback:
            byte = self._pushback[:1]
            self._pushback = self._pushback[1:]
            return byte
        byte = self._raw.read(1)
        if byte:
            self._account(1)
        return byte

    def unread(self, data: bytes) -> None:
        self._pushback = data + self._pushback

    def read_exact(self, size: int) -> bytes:
        if size == 0:
            return b""
        if self.bytes_read + size > self._max_output_bytes:
            if self._on_overflow is not None:
                self._on_overflow()
            raise RustImportFailed("output_limit")
        parts: list[bytes] = []
        remaining = size
        if self._pushback:
            take = self._pushback[:remaining]
            self._pushback = self._pushback[len(take) :]
            parts.append(take)
            remaining -= len(take)
        while remaining > 0:
            if time.monotonic() >= self._deadline:
                if self._on_overflow is not None:
                    self._on_overflow()
                raise RustImportFailed("timeout")
            chunk = self._raw.read(min(remaining, 256 * 1024))
            if not chunk:
                raise EOFError("unexpected end of worker stream")
            self._account(len(chunk))
            parts.append(chunk)
            remaining -= len(chunk)
        return parts[0] if len(parts) == 1 else b"".join(parts)


class _WorkerSession:
    def __init__(self, stream: _BoundedStream, finish: Any) -> None:
        self.stream = stream
        self._finish = finish
        self._finished = False

    def finish(self) -> None:
        if not self._finished:
            self._finished = True
            self._finish()


@contextmanager
def _stream_worker(
    command: list[str],
    *,
    input_bytes: bytes,
    timeout_seconds: float,
    max_output_bytes: int,
) -> Iterator[_WorkerSession]:
    try:
        process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=_child_environment(),
            close_fds=True,
        )
    except OSError as exc:
        raise RustImportFailed("spawn_failed") from exc
    stdout = process.stdout
    stdin = process.stdin
    if stdout is None or stdin is None:
        process.kill()
        process.wait(timeout=_REAP_SECONDS)
        raise RustImportFailed("spawn_failed")

    timed_out = threading.Event()
    overflow = threading.Event()
    deadline = time.monotonic() + timeout_seconds

    def kill_worker() -> None:
        if process.poll() is None:
            try:
                process.kill()
            except OSError:
                pass

    def on_timeout() -> None:
        timed_out.set()
        kill_worker()

    def on_overflow() -> None:
        overflow.set()
        kill_worker()

    def feed() -> None:
        try:
            stdin.write(input_bytes)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

    writer = threading.Thread(target=feed, name="pbix-model-worker-stdin", daemon=True)
    watchdog = threading.Timer(timeout_seconds, on_timeout)
    writer.start()
    watchdog.start()
    bounded = _BoundedStream(
        stdout,
        max_output_bytes=max_output_bytes,
        deadline=deadline,
        on_overflow=on_overflow,
    )

    def finish() -> None:
        watchdog.cancel()
        if timed_out.is_set():
            raise RustImportFailed("timeout")
        if overflow.is_set():
            raise RustImportFailed("output_limit")
        try:
            returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.0))
        except subprocess.TimeoutExpired as exc:
            kill_worker()
            raise RustImportFailed("timeout") from exc
        if timed_out.is_set():
            raise RustImportFailed("timeout")
        if overflow.is_set():
            raise RustImportFailed("output_limit")
        if returncode != 0:
            raise RustImportFailed(
                "exit_status", returncode=returncode, output=bounded.first_line
            )

    try:
        yield _WorkerSession(bounded, finish)
    finally:
        watchdog.cancel()
        kill_worker()
        try:
            process.wait(timeout=_REAP_SECONDS)
        except subprocess.TimeoutExpired:
            logger.error("pbix_model_worker_reap_timeout")
        writer.join(_REAP_SECONDS)
        try:
            stdout.close()
        except OSError:
            pass


def _reject(code: str, error: str | None = None, *, severe: bool = False) -> PbixModelError:
    logger.log(
        logging.ERROR if code == "failed" or severe else logging.INFO,
        "pbix_model_rejected code=%s error=%s",
        code,
        error or "-",
    )
    return PbixModelError(_REJECTIONS[code], error)


def _versions() -> dict[str, str]:
    try:
        return {name: importlib.metadata.version(name) for name in PACKAGES}
    except importlib.metadata.PackageNotFoundError as error:
        raise _reject("failed", f"missing_{error.name}") from None
    except Exception as error:
        raise _reject("failed", type(error).__name__) from None


def _header(line: bytes, expected: dict[str, str]) -> bool:
    try:
        return json.loads(line) == {"protocol": PROTOCOL, "versions": expected}
    except ValueError:
        return False


def _allowed_worker_error(code: str, error: Any) -> bool:
    if error is None:
        return True
    if not isinstance(error, str):
        return False
    if code in ("security", "unsupported", "budget"):
        return error in DIAGNOSTICS[code]
    if code == "invalid":
        return error in DIAGNOSTICS["invalid"] or bool(_EXCEPTION_NAME.fullmatch(error))
    if code == "failed":
        return bool(_EXCEPTION_NAME.fullmatch(error))
    return False


def _rejection(value: Any) -> PbixModelError | None:
    if (
        not isinstance(value, dict)
        or "rejected" not in value
        or not set(value) <= {"rejected", "error"}
    ):
        return None
    code, error = value["rejected"], value.get("error")
    if code not in _REJECTIONS or not _allowed_worker_error(code, error):
        return _reject("failed", "protocol")
    return _reject(code, error)


def _terminated(failure: RustImportFailed, expected: dict[str, str]) -> PbixModelError:
    if failure.code in {"timeout", "output_limit"}:
        return _reject("budget", failure.code)
    if failure.code != "exit_status":
        return _reject("failed", failure.code)
    returncode = failure.returncode
    exit_ = f"exit_{returncode}"
    if returncode is None or not _header(failure.output.partition(b"\n")[0], expected):
        return _reject("failed", exit_)
    if returncode in _BUDGET_EXITS:
        return _reject("budget", exit_, severe=True)
    if returncode < 0 or returncode >= _FATAL_STATUS:
        return _reject("invalid", exit_, severe=True)
    return _reject("failed", exit_)


def _start(session: _WorkerSession, expected: dict[str, str]) -> None:
    line = session.stream.readline()
    if not line:
        session.finish()
        raise _reject("failed", "protocol")
    if _header(line, expected):
        return
    try:
        value = json.loads(line)
    except ValueError:
        session.finish()
        value = None
    raise _rejection(value) or _reject("failed", "protocol")


def _read_json_list(session: _WorkerSession) -> list[Any]:
    line = session.stream.readline()
    if not line:
        session.finish()
        raise _reject("failed", "protocol")
    try:
        value = json.loads(line)
    except ValueError:
        session.finish()
        raise _reject("failed", "protocol") from None
    if isinstance(value, dict):
        raise _rejection(value) or _reject("failed", "protocol")
    if not isinstance(value, list) or not value:
        raise _reject("invalid", "empty_batch")
    return value


def _valid(kind: str, value: Any) -> bool:
    if value is None:
        return True
    if kind == "int64":
        return type(value) is int and -(2**63) <= value < 2**63
    if kind in ("decimal", "double"):
        return type(value) is float and math.isfinite(value)
    if kind == "boolean":
        return type(value) is bool
    return kind in ("string", "dateTime") and isinstance(value, str)


def _is_nonempty_text(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip()) and "\0" not in value


def _verify_measures(model: dict[str, Any]) -> None:
    tables = model["tables"]
    table_columns_cf = frozenset(
        (table["name"].casefold(), col["name"].casefold())
        for table in tables
        for col in table["columns"]
    )
    seen_measures: set[str] = set()
    valid_expressions: dict[str, str] = {}
    invalid_reasons: dict[str, str] = {}
    for table in tables:
        table_cf = table["name"].casefold()
        measures = table.get("measures", [])
        if not isinstance(measures, list):
            raise _reject("invalid", "invalid_measure_metadata")
        for measure in measures:
            if not isinstance(measure, dict) or not set(measure) <= _MEASURE_KEYS:
                raise _reject("invalid", "invalid_measure_metadata")
            name = measure.get("name")
            expression = measure.get("expression")
            fmt = measure.get("formatString", "")
            hidden = measure.get("isHidden", False)
            if (
                not _is_nonempty_text(name)
                or not _is_nonempty_text(expression)
                or not isinstance(fmt, str)
                or "\0" in fmt
                or type(hidden) is not bool
            ):
                raise _reject("invalid", "invalid_measure_metadata")
            name_cf = name.casefold()
            if name_cf in seen_measures or (table_cf, name_cf) in table_columns_cf:
                raise _reject("invalid", "invalid_measure_metadata")
            seen_measures.add(name_cf)
            if "invalidReason" in measure:
                reason = measure["invalidReason"]
                if (
                    not isinstance(reason, str)
                    or reason not in INVALID_MEASURE_REASONS
                    or expression != invalid_measure_expression(reason)
                ):
                    raise _reject("invalid", "invalid_measure_metadata")
                invalid_reasons[name_cf] = reason
            else:
                valid_expressions[name_cf] = expression
    if not invalid_reasons:
        return
    all_measure_names_cf = frozenset(seen_measures)
    invalid_set = frozenset(invalid_reasons)
    for expression in valid_expressions.values():
        refs = scan_dax_measure_references(expression, all_measure_names_cf, table_columns_cf)
        if refs is None or refs & invalid_set:
            raise _reject("invalid", "invalid_measure_metadata")
    for table in tables:
        table_cf = table["name"].casefold()
        for col in table["columns"]:
            if col.get("type") != "calculated":
                continue
            col_expr = col.get("expression")
            if not isinstance(col_expr, str):
                raise _reject("invalid", "invalid_table_schema")
            refs = scan_dax_measure_references(
                col_expr,
                all_measure_names_cf,
                table_columns_cf,
                own_table_cf=table_cf,
            )
            if refs is None or refs & invalid_set:
                raise _reject("unsupported", "column_state_error")
    logger.info(
        "pbix_model_invalid_measures count=%d reasons=%s",
        len(invalid_reasons),
        ",".join(sorted(set(invalid_reasons.values()))),
    )


def _date_part_endpoints(model: dict[str, Any]) -> frozenset[tuple[str, str]]:
    column_types = {
        (table["name"], col["name"]): col["dataType"]
        for table in model["tables"]
        for col in table["columns"]
    }
    endpoints: set[tuple[str, str]] = set()
    for rel in model.get("relationships") or ():
        behavior = rel.get("joinOnDateBehavior")
        if behavior is None:
            continue
        if behavior != "datePartOnly":
            raise _reject("invalid", "invalid_table_schema")
        for endpoint in ((rel["fromTable"], rel["fromColumn"]), (rel["toTable"], rel["toColumn"])):
            if column_types.get(endpoint) != "dateTime":
                raise _reject("unsupported", "relationship_join_date_part_only")
            endpoints.add(endpoint)
    return frozenset(endpoints)


def _require_naive_temporal(arr: Any) -> None:
    import pyarrow as pa
    import pyarrow.compute as pc

    values = arr.drop_null()
    if not len(values):
        return
    if pc.all(pc.match_substring_regex(values, _NAIVE_TEMPORAL)).as_py() is not True:
        raise _reject("unsupported", "relationship_join_date_part_only")
    try:
        pc.utf8_slice_codeunits(values, 0, 10).cast(pa.date32())
    except (pa.ArrowInvalid, pa.ArrowNotImplementedError):
        raise _reject("unsupported", "relationship_join_date_part_only") from None


def _arrow_type(kind: str) -> Any:
    import pyarrow as pa

    mapping = {
        "int64": pa.int64(),
        "double": pa.float64(),
        "decimal": pa.float64(),
        "boolean": pa.bool_(),
        "string": pa.string(),
        "dateTime": pa.string(),
    }
    if kind not in mapping:
        raise _reject("invalid", "invalid_table_schema")
    return mapping[kind]


def _arrow_table_schema(columns: tuple[str, ...], kinds: tuple[str, ...]) -> Any:
    import pyarrow as pa

    return pa.schema(
        [
            pa.field(name, _arrow_type(kind), nullable=True)
            for name, kind in zip(columns, kinds, strict=True)
        ]
    )


def _update_datetime_string_flags(arr: Any, col_index: int, nonnull_whole: list[bool]) -> None:
    import pyarrow.compute as pc

    if arr.null_count:
        nonnull_whole[col_index] = False
    if not nonnull_whole[col_index]:
        return
    ends = pc.ends_with(arr, "T00:00:00")
    t_count = pc.equal(pc.count_substring(arr, "T"), 1)
    if pc.all(pc.and_(ends, t_count)).as_py() is False:
        nonnull_whole[col_index] = False


def _decode_json_batch(
    batch: list[Any],
    kinds: tuple[str, ...],
    arrow_schema: Any,
    nonnull_whole: list[bool],
) -> Any:
    import pyarrow as pa

    col_count = len(kinds)
    cols: list[list[Any]] = [[] for _ in range(col_count)]
    for row in batch:
        if not isinstance(row, list) or len(row) != col_count:
            raise _reject("invalid", "invalid_row_value")
        for col_index, (kind, cell) in enumerate(zip(kinds, row, strict=True)):
            if not _valid(kind, cell):
                raise _reject("invalid", "invalid_row_value")
            if kind in ("decimal", "double") and cell == 0.0:
                cell = 0.0
            elif kind == "dateTime" and (
                cell is None or not (cell.endswith("T00:00:00") and cell.count("T") == 1)
            ):
                nonnull_whole[col_index] = False
            cols[col_index].append(cell)
    arrays = [
        pa.array(values, type=arrow_schema.field(i).type) for i, values in enumerate(cols)
    ]
    return pa.RecordBatch.from_arrays(arrays, schema=arrow_schema)


def _decode_binary_batch(
    session: _WorkerSession,
    kinds: tuple[str, ...],
    arrow_schema: Any,
    seen: int,
    expected_rows: int,
    nonnull_whole: list[bool],
) -> Any:
    import numpy as np
    import pyarrow as pa
    import pyarrow.compute as pc

    try:
        header = session.stream.read_exact(8)
    except EOFError:
        session.finish()
        raise _reject("failed", "protocol") from None
    row_count, payload_bytes = struct.unpack("<II", header)
    if row_count == 0:
        raise _reject("invalid", "empty_batch")
    if row_count > MAX_BATCH_ROWS:
        raise _reject("invalid", "invalid_row_value")
    if seen + row_count > expected_rows:
        raise _reject("invalid", "row_count_overflow")
    if payload_bytes > MAX_BATCH_BYTES:
        raise _reject("budget", "output_limit")
    try:
        payload = session.stream.read_exact(payload_bytes)
    except EOFError:
        session.finish()
        raise _reject("failed", "protocol") from None
    view = memoryview(payload)
    cursor = 0
    bitmap_bytes = (row_count + 7) // 8

    def take(length: int) -> memoryview:
        nonlocal cursor
        end = cursor + length
        if length < 0 or end > payload_bytes:
            raise _reject("invalid", "invalid_row_value")
        segment = view[cursor:end]
        cursor = end
        return segment

    def take_byte() -> int:
        return take(1)[0]

    def read_validity() -> tuple[Any, Any | None]:
        has_nulls = take_byte()
        if has_nulls not in (0, 1):
            raise _reject("invalid", "invalid_row_value")
        if has_nulls == 0:
            return None, None
        raw_bitmap = take(bitmap_bytes)
        mask_bits = np.unpackbits(
            np.frombuffer(raw_bitmap, dtype=np.uint8), bitorder="little"
        )[:row_count]
        return pa.py_buffer(raw_bitmap), mask_bits.astype(bool, copy=False)

    arrays: list[Any] = []
    for col_index, kind in enumerate(kinds):
        encoding = take_byte()
        if encoding == ENC_NULL_ONLY:
            arrays.append(pa.nulls(row_count, type=arrow_schema.field(col_index).type))
            if kind == "dateTime":
                nonnull_whole[col_index] = False
            continue
        if encoding == ENC_INT:
            if kind != "int64":
                raise _reject("invalid", "invalid_row_value")
            val_buf, _ = read_validity()
            width = take_byte()
            int_types = {1: pa.int8(), 2: pa.int16(), 4: pa.int32(), 8: pa.int64()}
            if width not in int_types:
                raise _reject("invalid", "invalid_row_value")
            data_buf = pa.py_buffer(take(row_count * width))
            arr = pa.Array.from_buffers(int_types[width], row_count, [val_buf, data_buf])
            if width < 8:
                arr = arr.cast(pa.int64())
            arrays.append(arr)
            continue
        if encoding == ENC_FLOAT64:
            if kind not in ("double", "decimal"):
                raise _reject("invalid", "invalid_row_value")
            val_buf, _ = read_validity()
            data_buf = pa.py_buffer(take(row_count * 8))
            arr = pa.Array.from_buffers(pa.float64(), row_count, [val_buf, data_buf])
            if pc.all(pc.is_finite(arr)).as_py() is False:
                raise _reject("invalid", "invalid_row_value")
            if pc.any(pc.equal(arr, 0.0)).as_py():
                arr = pc.if_else(pc.equal(arr, 0.0), 0.0, arr)
            arrays.append(arr)
            continue
        if encoding == ENC_BOOL:
            if kind != "boolean":
                raise _reject("invalid", "invalid_row_value")
            val_buf, valid_mask = read_validity()
            raw_bool = np.frombuffer(take(row_count), dtype=np.uint8)
            check = raw_bool[valid_mask] if valid_mask is not None else raw_bool
            if len(check) and int(check.max()) > 1:
                raise _reject("invalid", "invalid_row_value")
            packed = np.packbits(raw_bool, bitorder="little").tobytes()
            arr = pa.Array.from_buffers(pa.bool_(), row_count, [val_buf, pa.py_buffer(packed)])
            arrays.append(arr)
            continue
        if encoding == ENC_UTF8_FLAT:
            if kind not in ("string", "dateTime"):
                raise _reject("invalid", "invalid_row_value")
            val_buf, _ = read_validity()
            offsets_view = take((row_count + 1) * 4)
            offsets_np = np.frombuffer(offsets_view, dtype="<i4")
            if int(offsets_np[0]) != 0 or int(offsets_np[-1]) < 0:
                raise _reject("invalid", "invalid_row_value")
            data_view = take(int(offsets_np[-1]))
            try:
                arr = pa.Array.from_buffers(
                    pa.string(),
                    row_count,
                    [val_buf, pa.py_buffer(offsets_view), pa.py_buffer(data_view)],
                )
                arr.validate(full=True)
            except pa.ArrowInvalid:
                raise _reject("invalid", "invalid_row_value") from None
            if kind == "dateTime":
                _update_datetime_string_flags(arr, col_index, nonnull_whole)
            arrays.append(arr)
            continue
        if encoding == ENC_UTF8_DICT:
            if kind not in ("string", "dateTime"):
                raise _reject("invalid", "invalid_row_value")
            dict_len = struct.unpack("<I", take(4))[0]
            dict_offsets_view = take((dict_len + 1) * 4)
            dict_offsets_np = np.frombuffer(dict_offsets_view, dtype="<i4")
            if int(dict_offsets_np[0]) != 0 or int(dict_offsets_np[-1]) < 0:
                raise _reject("invalid", "invalid_row_value")
            dict_data_view = take(int(dict_offsets_np[-1]))
            try:
                dict_arr = pa.Array.from_buffers(
                    pa.string(),
                    dict_len,
                    [None, pa.py_buffer(dict_offsets_view), pa.py_buffer(dict_data_view)],
                )
                dict_arr.validate(full=True)
            except pa.ArrowInvalid:
                raise _reject("invalid", "invalid_row_value") from None
            codes_view = take(row_count * 4)
            codes_np = np.frombuffer(codes_view, dtype="<i4")
            min_code = int(codes_np.min())
            max_code = int(codes_np.max())
            if min_code < -1 or max_code >= dict_len:
                raise _reject("invalid", "invalid_row_value")
            if dict_len == 0:
                arr = pa.nulls(row_count, type=pa.string())
                if kind == "dateTime":
                    nonnull_whole[col_index] = False
                arrays.append(arr)
                continue
            if min_code < 0:
                valid_mask = codes_np >= 0
                val_buf = pa.py_buffer(np.packbits(valid_mask, bitorder="little").tobytes())
                safe_codes = np.where(valid_mask, codes_np, 0).astype("<i4", copy=False)
                idx_arr = pa.Array.from_buffers(
                    pa.int32(), row_count, [val_buf, pa.py_buffer(safe_codes)]
                )
            else:
                idx_arr = pa.Array.from_buffers(
                    pa.int32(), row_count, [None, pa.py_buffer(codes_view)]
                )
            arr = dict_arr.take(idx_arr)
            if kind == "dateTime":
                _update_datetime_string_flags(arr, col_index, nonnull_whole)
            arrays.append(arr)
            continue
        if encoding == ENC_DATETIME:
            if kind != "dateTime":
                raise _reject("invalid", "invalid_row_value")
            val_buf, valid_mask = read_validity()
            unit_flag = take_byte()
            if unit_flag not in (0, 1):
                raise _reject("invalid", "invalid_row_value")
            data_view = take(row_count * 8)
            vals_np = np.frombuffer(data_view, dtype="<i8")
            valid_vals = vals_np[valid_mask] if valid_mask is not None else vals_np
            if valid_mask is not None and len(valid_vals) < row_count:
                nonnull_whole[col_index] = False
            if len(valid_vals):
                lo_bound, hi_bound, day_unit = (
                    (_MIN_TS_SECONDS, _MAX_TS_SECONDS, 86_400)
                    if unit_flag == 0
                    else (_MIN_TS_MICROS, _MAX_TS_MICROS, 86_400_000_000)
                )
                if int(valid_vals.min()) < lo_bound or int(valid_vals.max()) > hi_bound:
                    raise _reject("invalid", "invalid_row_value")
                if not bool((valid_vals % day_unit == 0).all()):
                    nonnull_whole[col_index] = False
            if unit_flag == 0:
                ts_arr = pa.Array.from_buffers(
                    pa.timestamp("s"), row_count, [val_buf, pa.py_buffer(data_view)]
                )
                arr = pc.replace_substring(ts_arr.cast(pa.string()), " ", "T")
            else:
                ts_arr = pa.Array.from_buffers(
                    pa.timestamp("us"), row_count, [val_buf, pa.py_buffer(data_view)]
                )
                if len(valid_vals) and bool((valid_vals % 1_000_000 != 0).any()):
                    has_us = pa.array((vals_np % 1_000_000 != 0), type=pa.bool_())
                    s_str = pc.replace_substring(
                        pc.cast(ts_arr, pa.timestamp("s"), safe=False).cast(pa.string()),
                        " ",
                        "T",
                    )
                    us_str = pc.replace_substring(ts_arr.cast(pa.string()), " ", "T")
                    arr = pc.if_else(has_us, us_str, s_str)
                else:
                    arr = pc.replace_substring(
                        pc.cast(ts_arr, pa.timestamp("s"), safe=False).cast(pa.string()),
                        " ",
                        "T",
                    )
            arrays.append(arr)
            continue
        raise _reject("invalid", "invalid_row_value")

    if cursor != payload_bytes:
        raise _reject("invalid", "invalid_row_value")
    return pa.RecordBatch.from_arrays(arrays, schema=arrow_schema)


def _hash_parquet(path: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
            size += len(chunk)
    return digest.hexdigest(), size


def _hydrate_stream(
    session: _WorkerSession,
    limits: HydrationLimits,
    deadline: float,
    expected: dict[str, str],
    staging_dir: Path | None = None,
) -> tuple[dict[str, Any], PbixModelHydration]:
    import pyarrow as pa
    import pyarrow.parquet as pq

    _start(session, expected)
    metadata = _read_json_list(session)
    if len(metadata) != 3:
        raise _reject("failed", "protocol")
    model, counts, report = metadata
    if not isinstance(model, dict) or not isinstance(counts, list) or not isinstance(report, dict):
        raise _reject("failed", "protocol")
    scan = CredentialScanReport(
        tuple(CredentialFinding(**item) for item in report["findings"]),
        scanned_files=1,
        redactions=report["redaction_count"],
    )
    if scan.to_dict() != report:
        raise _reject("invalid", "invalid_scan_report")
    tables = model["tables"]
    if not tables:
        raise _reject("invalid", "empty_tables")
    if model.get("roles"):
        raise _reject("invalid", "model_roles")
    if len(tables) > limits.max_decoder_calls:
        raise _reject("budget", "max_tables")
    if len(tables) != len(counts):
        raise _reject("failed", "protocol")

    lease = (
        None
        if staging_dir is not None
        else _TempDirLease(
            tempfile.TemporaryDirectory(prefix="dataviz-pbix-", ignore_cleanup_errors=True)
        )
    )
    target_dir = staging_dir if staging_dir is not None else lease.path
    assert target_dir is not None
    target_dir.mkdir(parents=True, exist_ok=True)

    datasets: dict[str, Dataset] = {}
    sources: dict[str, SourceStatus] = {}
    seen_names: set[str] = set()
    total = cells = total_parquet_bytes = 0
    try:
        date_part_endpoints = _date_part_endpoints(model)
        for table_index, (table, count) in enumerate(zip(tables, counts, strict=True)):
            name = table["name"]
            columns = tuple(c["name"] for c in table["columns"])
            kinds = tuple(c["dataType"] for c in table["columns"])
            if name in seen_names or type(count) is not int or count < 0:
                raise _reject("invalid", "invalid_table_schema")
            seen_names.add(name)
            if not columns:
                if count != 0 or not table.get("measures"):
                    raise _reject("invalid", "invalid_table_schema")
                continue
            total += count
            cells += count * len(columns)
            if total > limits.max_rows:
                raise _reject("budget", "max_rows")
            if cells > limits.max_cells:
                raise _reject("budget", "max_cells")

            arrow_schema = _arrow_table_schema(columns, kinds)
            parquet_path = target_dir / f"table-{table_index}.parquet"
            nonnull_whole = [kind == "dateTime" for kind in kinds]
            date_part_columns = tuple(
                index for index, col in enumerate(columns) if (name, col) in date_part_endpoints
            )
            seen = 0
            pending_batches: list[Any] = []
            pending_rows = pending_bytes = 0

            with pq.ParquetWriter(parquet_path, arrow_schema, compression="zstd") as writer:
                while seen < count:
                    if time.monotonic() >= deadline:
                        raise _reject("budget", "timeout")
                    tag = session.stream.read_byte()
                    if not tag:
                        session.finish()
                        raise _reject("failed", "protocol")
                    if tag == BATCH_MAGIC:
                        record_batch = _decode_binary_batch(
                            session,
                            kinds,
                            arrow_schema,
                            seen,
                            count,
                            nonnull_whole,
                        )
                    elif tag in (b"[", b"{"):
                        session.stream.unread(tag)
                        batch = _read_json_list(session)
                        if seen + len(batch) > count:
                            raise _reject("invalid", "row_count_overflow")
                        record_batch = _decode_json_batch(batch, kinds, arrow_schema, nonnull_whole)
                    else:
                        session.finish()
                        raise _reject("failed", "protocol")
                    for col_index in date_part_columns:
                        _require_naive_temporal(record_batch.column(col_index))
                    seen += record_batch.num_rows
                    pending_batches.append(record_batch)
                    pending_rows += record_batch.num_rows
                    pending_bytes += record_batch.nbytes
                    if pending_rows >= _ROW_GROUP_ROWS or pending_bytes >= _ROW_GROUP_BYTES:
                        writer.write_table(
                            pa.Table.from_batches(pending_batches, schema=arrow_schema),
                            row_group_size=_ROW_GROUP_ROWS,
                        )
                        pending_batches.clear()
                        pending_rows = pending_bytes = 0
                        if total_parquet_bytes + parquet_path.stat().st_size > limits.max_output_bytes:
                            raise _reject("budget", "output_limit")
                if pending_batches:
                    writer.write_table(
                        pa.Table.from_batches(pending_batches, schema=arrow_schema),
                        row_group_size=_ROW_GROUP_ROWS,
                    )
                    pending_batches.clear()
                elif count == 0:
                    writer.write_table(pa.Table.from_batches([], schema=arrow_schema))

            file_sha256, file_bytes = _hash_parquet(parquet_path)
            total_parquet_bytes += file_bytes
            if total_parquet_bytes > limits.max_output_bytes:
                raise _reject("budget", "output_limit")

            whole_day_cols = frozenset(
                col_name
                for col_name, kind, is_whole in zip(columns, kinds, nonnull_whole, strict=True)
                if kind == "dateTime" and count > 0 and is_whole
            )
            physical_types = tuple(_PBIX_TO_PHYSICAL[kind] for kind in kinds)
            datasets[name] = ParquetDataset(
                name=name,
                columns=columns,
                rows=_ParquetRows(parquet_path, columns, count, lease),
                parquet_path=parquet_path,
                row_count=count,
                file_sha256=file_sha256,
                file_bytes=file_bytes,
                column_types=physical_types,
                whole_day_columns=whole_day_cols,
                lease=lease,
            )
            sources[name] = SourceStatus(
                "materialized", rows=count, partitions=len(table["partitions"])
            )

        if not datasets:
            raise _reject("invalid", "empty_tables")
        _verify_measures(model)
        if session.stream.read_byte():
            raise _reject("failed", "protocol")
        session.finish()
        if time.monotonic() >= deadline:
            raise _reject("budget", "timeout")
        return model, PbixModelHydration(
            datasets, sources, hashlib.sha256(_WORKER.read_bytes()).hexdigest(), expected, scan
        )
    except BaseException:
        if lease is not None:
            lease.close()
        raise


def _hydrate(
    data: bytes, limits: HydrationLimits, deadline: float, expected: dict[str, str]
) -> tuple[dict[str, Any], PbixModelHydration]:
    bounded = _BoundedStream(
        io.BytesIO(data),
        max_output_bytes=limits.max_output_bytes,
        deadline=deadline,
    )
    return _hydrate_stream(_WorkerSession(bounded, lambda: None), limits, deadline, expected)


def decode_pbix_model(
    path: Path,
    limits: HydrationLimits = HydrationLimits(),
    *,
    staging_dir: Path | None = None,
) -> tuple[dict[str, Any], PbixModelHydration]:
    expected = _versions()
    try:
        if not path.is_file() or path.suffix.lower() != ".pbix":
            raise _reject("invalid", "invalid_path")
        if not math.isfinite(limits.max_seconds):
            raise _reject("budget", "invalid_max_seconds")
        deadline = time.monotonic() + limits.max_seconds
        with tempfile.TemporaryDirectory(
            prefix="dataviz-pbix-spill-", ignore_cleanup_errors=True
        ) as spill_dir:
            payload = {**asdict(limits), "spill_dir": spill_dir}
            with _stream_worker(
                [sys.executable, "-I", str(_WORKER), str(path.resolve(strict=True))],
                input_bytes=json.dumps(payload, allow_nan=False).encode(),
                timeout_seconds=limits.max_seconds,
                max_output_bytes=limits.max_output_bytes,
            ) as session:
                return _hydrate_stream(session, limits, deadline, expected, staging_dir=staging_dir)
    except PbixModelError:
        raise
    except RustImportFailed as error:
        raise _terminated(error, expected) from None
    except Exception as error:
        raise _reject("failed", type(error).__name__) from None
