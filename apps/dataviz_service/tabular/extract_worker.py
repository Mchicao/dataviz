
from __future__ import annotations

import hashlib
import json
import os
import re
import struct
import sys
from datetime import UTC, date, datetime
from decimal import Decimal, InvalidOperation, localcontext
from time import monotonic
from typing import Any, BinaryIO

if __package__:
    from apps.dataviz_service import rust_ops_engine
else:
    rust_ops_engine = None

MAGIC = b"dataviz-dataset-v1\n"
MAX_FRAME = 8 * 1024 * 1024
MAX_HELLO = 128 * 1024
MAX_SECRET = 16 * 1024
MAX_COLUMNS = 128
FIELD_KEYS = {"name", "physical_type", "nullable", "precision", "scale", "time_unit", "timezone"}
HELLO_KEYS = {
    "protocol_version",
    "site_packages",
    "expected_limits",
    "deadline_ms",
    "max_rows",
    "max_bytes",
    "fetch_size",
    "connection",
    "relation",
    "column_limit",
    "sql",
    "params",
    "projection",
}
IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,127}\Z")
DISCOVERY_SQL = (
    "SELECT column_name, data_type, is_nullable, numeric_precision, numeric_scale "
    "FROM information_schema.columns WHERE table_schema=%s AND table_name=%s "
    "ORDER BY ordinal_position LIMIT %s"
)
ERROR_CODES = {"protocol", "attest", "budget", "schema", "source", "internal"}
FRAME_TYPES = {b"H", b"R", b"S", b"M", b"P", b"W", b"E", b"X"}
_ROW_DECODER = json.JSONDecoder()


class WorkerError(ValueError):
    def __init__(self, code: str = "protocol") -> None:
        if code not in ERROR_CODES:
            code = "internal"
        self.code = code
        super().__init__(code)


def canonical_json(value: Any) -> bytes:
    if rust_ops_engine is None:
        return _canonical_json(value)
    return rust_ops_engine.dispatch(
        "canonical_json", lambda: {"value": value}, lambda: _canonical_json(value),
        lambda response: rust_ops_engine.result_as(response, str).encode("utf-8"),
    )


def _canonical_json(value: Any) -> bytes:
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode("utf-8")


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise WorkerError()
        result[key] = value
    return result


def _json(payload: bytes) -> Any:
    try:
        return json.loads(
            payload.decode("utf-8"), object_pairs_hook=_pairs, parse_constant=lambda _: _invalid()
        )
    except (ValueError, UnicodeError, RecursionError):
        raise WorkerError() from None


def _invalid() -> Any:
    raise WorkerError()


def _integer(value: Any, minimum: int, maximum: int) -> bool:
    return type(value) is int and minimum <= value <= maximum


def validate_projection(raw: Any) -> list[dict[str, Any]]:
    if type(raw) is not list or not 1 <= len(raw) <= MAX_COLUMNS:
        raise WorkerError("schema")
    fields = []
    for item in raw:
        if type(item) is not dict or set(item) - FIELD_KEYS:
            raise WorkerError("schema")
        field = dict.fromkeys(FIELD_KEYS)
        field.update(item)
        kind = field["physical_type"]
        if (
            type(field["name"]) is not str
            or not IDENTIFIER.fullmatch(field["name"])
            or type(field["nullable"]) is not bool
            or type(kind) is not str
            or kind not in {"string", "int64", "decimal", "boolean", "date", "timestamp"}
        ):
            raise WorkerError("schema")
        if kind == "decimal":
            if not _integer(field["precision"], 1, 38) or not _integer(
                field["scale"], 0, field["precision"]
            ):
                raise WorkerError("schema")
        elif field["precision"] is not None or field["scale"] is not None:
            raise WorkerError("schema")
        if kind == "timestamp":
            if field["time_unit"] != "us" or field["timezone"] not in (None, "UTC"):
                raise WorkerError("schema")
        elif field["time_unit"] is not None or field["timezone"] is not None:
            raise WorkerError("schema")
        fields.append(field)
    if len({f["name"].casefold() for f in fields}) != len(fields):
        raise WorkerError("schema")
    return fields


def schema_frames(projection: list[dict[str, Any]]) -> bytes:
    body = canonical_json(validate_projection(projection))
    return MAGIC + len(body).to_bytes(8, "big") + body


def _scalar(field: dict[str, Any], value: Any) -> Any:
    if value is None:
        if not field["nullable"]:
            raise WorkerError("schema")
        return None
    kind = field["physical_type"]
    if kind == "boolean" and type(value) is bool:
        return value
    if kind == "string" and type(value) is str:
        return value
    if kind == "int64" and _integer(value, -(2**63), 2**63 - 1):
        return str(value)
    if kind == "decimal" and type(value) is Decimal and value.is_finite():
        precision, scale = field["precision"], field["scale"]
        if value and (
            value.adjusted() >= precision - scale or value.as_tuple().exponent < -MAX_FRAME
        ):
            raise WorkerError("schema")
        with localcontext() as context:
            context.prec = max(80, len(value.as_tuple().digits) + scale + 1)
            try:
                normalized = value.quantize(Decimal(1).scaleb(-scale))
            except InvalidOperation:
                raise WorkerError("schema") from None
        if normalized != value or len(normalized.as_tuple().digits) > precision:
            raise WorkerError("schema")
        if not normalized:
            normalized = normalized.copy_abs()
        return format(normalized, f".{scale}f")
    if kind == "date" and type(value) is date:
        return value.isoformat()
    if kind == "timestamp" and type(value) is datetime:
        aware = value.tzinfo is not None and value.utcoffset() is not None
        if aware != (field["timezone"] == "UTC"):
            raise WorkerError("schema")
        try:
            normalized = value.astimezone(UTC) if aware else value
            text = (
                f"{normalized.year:04d}-{normalized.month:02d}-{normalized.day:02d}T"
                f"{normalized.hour:02d}:{normalized.minute:02d}:{normalized.second:02d}"
            )
            return text + f".{normalized.microsecond:06d}" + ("Z" if aware else "")
        except (ValueError, OverflowError):
            raise WorkerError("schema") from None
    raise WorkerError("schema")


def _string_size(value: str, limit: int) -> int:
    size = 2
    if len(value) + size > limit:
        raise WorkerError("budget")
    for char in value:
        code = ord(char)
        if char in '"\\\b\f\n\r\t':
            size += 2
        elif code < 32:
            size += 6
        elif code < 128:
            size += 1
        elif code < 2048:
            size += 2
        elif 0xD800 <= code <= 0xDFFF:
            raise WorkerError("schema")
        else:
            size += 3 if code < 65536 else 4
        if size > limit:
            raise WorkerError("budget")
    return size


def encode_row(projection: list[dict[str, Any]], row: Any, *, max_bytes: int = MAX_FRAME) -> bytes:
    if type(row) not in (list, tuple) or len(row) != len(projection):
        raise WorkerError("schema")
    if not _integer(max_bytes, 8, MAX_FRAME):
        raise WorkerError("budget")
    values = []
    minimum_size = 2 + max(0, len(row) - 1)
    for field, value in zip(projection, row, strict=True):
        scalar = _scalar(field, value)
        if isinstance(scalar, str):
            size = _string_size(scalar, max_bytes - 8 - minimum_size)
        else:
            size = len(_canonical_json(scalar))
        minimum_size += size
        if minimum_size > max_bytes - 8:
            raise WorkerError("budget")
        values.append(scalar)
    payload = _canonical_json(values)
    return len(payload).to_bytes(8, "big") + payload


def decode_row(
    projection: list[dict[str, Any]], frame: bytes, *, max_bytes: int = MAX_FRAME
) -> tuple[Any, ...]:
    if rust_ops_engine is None:
        return _decode_row(projection, frame, max_bytes=max_bytes)

    def decode(response: Any) -> tuple[Any, ...]:
        data = rust_ops_engine.result_as(response, dict)
        if data.keys() == {"code"}:
            raise WorkerError(rust_ops_engine.result_as(data["code"], str))
        values = rust_ops_engine.result_as(data.get("values"), list)
        return _hydrate_row(projection, values)

    return rust_ops_engine.dispatch(
        "row", lambda: {
            "projection": projection,
            "frame": frame.hex() if len(frame) <= MAX_FRAME else "",
            "maximum": max_bytes if _integer(max_bytes, 8, MAX_FRAME) else 0,
        }, lambda: _decode_row(projection, frame, max_bytes=max_bytes), decode,
    )


def _decode_row(
    projection: list[dict[str, Any]], frame: bytes, *, max_bytes: int,
) -> tuple[Any, ...]:
    if (
        not _integer(max_bytes, 8, MAX_FRAME)
        or len(frame) < 8
        or len(frame) > max_bytes
        or int.from_bytes(frame[:8], "big") != len(frame) - 8
    ):
        raise WorkerError()
    raw = _row_values(frame[8:], len(projection))
    values = _hydrate_row(projection, raw)
    if encode_row(projection, values, max_bytes=max_bytes) != frame:
        raise WorkerError("schema")
    return values


def _hydrate_row(projection: list[dict[str, Any]], raw: list[Any]) -> tuple[Any, ...]:
    values = []
    for field, value in zip(projection, raw, strict=True):
        kind = field["physical_type"]
        try:
            if value is not None and kind not in {"boolean", "string"}:
                if type(value) is not str:
                    raise WorkerError("schema")
                if kind == "int64":
                    if len(value) > 20:
                        raise WorkerError("schema")
                    value = int(value)
                elif kind == "decimal":
                    if len(value) > 41:
                        raise WorkerError("schema")
                    value = Decimal(value)
                elif kind == "date":
                    if len(value) != 10:
                        raise WorkerError("schema")
                    value = date.fromisoformat(value)
                elif kind == "timestamp":
                    if len(value) != (27 if field["timezone"] else 26):
                        raise WorkerError("schema")
                    value = datetime.fromisoformat(value)
            values.append(value)
        except (ValueError, OverflowError, InvalidOperation):
            raise WorkerError("schema") from None
    return tuple(values)


def _row_values(payload: bytes, arity: int) -> list[Any]:
    try:
        text = payload.decode("utf-8")
        if not text.startswith("["):
            raise WorkerError("schema")
        position = 1
        values = []
        for index in range(arity):
            if index:
                if position >= len(text) or text[position] != ",":
                    raise WorkerError("schema")
                position += 1
            if position >= len(text) or text[position] not in '"tfn':
                raise WorkerError("schema")
            value, position = _ROW_DECODER.raw_decode(text, position)
            values.append(value)
        if position != len(text) - 1 or text[position] != "]":
            raise WorkerError("schema")
        return values
    except (ValueError, UnicodeError):
        raise WorkerError("schema") from None


def _read_exact(stream: BinaryIO, size: int) -> bytes:
    parts = bytearray()
    while len(parts) < size:
        chunk = stream.read(size - len(parts))
        if not chunk:
            raise WorkerError()
        parts.extend(chunk)
    return bytes(parts)


def read_frame(stream: BinaryIO, *, max_payload: int = MAX_FRAME) -> tuple[bytes, bytes]:
    if not _integer(max_payload, 0, MAX_FRAME):
        raise WorkerError("budget")
    header = _read_exact(stream, 5)
    if header[:1] not in FRAME_TYPES:
        raise WorkerError()
    size = struct.unpack(">I", header[1:])[0]
    if size > max_payload:
        raise WorkerError("budget")
    return header[:1], _read_exact(stream, size)


def write_frame(
    stream: BinaryIO, kind: bytes, payload: bytes, *, max_payload: int = MAX_FRAME
) -> None:
    if (
        kind not in FRAME_TYPES
        or not _integer(max_payload, 0, MAX_FRAME)
        or len(payload) > max_payload
    ):
        raise WorkerError()
    body = kind + struct.pack(">I", len(payload)) + payload
    offset = 0
    while offset < len(body):
        written = stream.write(body[offset:])
        if written is None or written <= 0:
            raise WorkerError()
        offset += written
    stream.flush()


class RowValidator:

    def __init__(self, projection: list[dict[str, Any]], *, max_rows: int, max_bytes: int) -> None:
        self.projection = validate_projection(projection)
        if not _integer(max_rows, 1, 100_000) or not _integer(max_bytes, 1, MAX_FRAME):
            raise WorkerError("budget")
        header = schema_frames(self.projection)
        self.rows, self.bytes = 0, len(header)
        self.max_rows, self.max_bytes = max_rows, max_bytes
        self.digest = hashlib.sha256(header)
        self.finished = False
        self.failed = False
        if self.bytes > max_bytes:
            raise WorkerError("budget")

    def admit(self, frame: bytes) -> tuple[Any, ...]:
        try:
            if self.finished or self.failed:
                raise WorkerError()
            if self.rows >= self.max_rows or len(frame) > self.max_bytes - self.bytes:
                raise WorkerError("budget")
            row = decode_row(self.projection, frame, max_bytes=self.max_bytes - self.bytes)
            self.digest.update(frame)
            self.rows += 1
            self.bytes += len(frame)
            return row
        except Exception:
            self.failed = True
            raise

    def finish(self, payload: bytes, stream: BinaryIO) -> None:
        try:
            if len(payload) > 256:
                raise WorkerError("budget")
            end = _json(payload)
            if (
                self.finished
                or self.failed
                or type(end) is not dict
                or set(end) != {"rows", "sha256"}
                or type(end["rows"]) is not int
                or end["rows"] != self.rows
                or end["sha256"] != self.digest.hexdigest()
                or stream.read(1) != b""
            ):
                raise WorkerError()
            self.finished = True
        except Exception:
            self.failed = True
            raise


def validate_hello(raw: Any) -> dict[str, Any]:
    if (
        type(raw) is not dict
        or set(raw) != HELLO_KEYS
        or type(raw["protocol_version"]) is not int
        or raw["protocol_version"] != 1
    ):
        raise WorkerError()
    for key, minimum, maximum in (
        ("deadline_ms", 1, 10_000),
        ("max_rows", 1, 100_000),
        ("max_bytes", 1, MAX_FRAME),
        ("fetch_size", 1, 256),
        ("column_limit", 1, MAX_COLUMNS),
    ):
        if not _integer(raw[key], minimum, maximum):
            raise WorkerError("budget")
    paths = raw["site_packages"]
    if (
        type(paths) is not list
        or not 1 <= len(paths) <= 4
        or any(
            type(p) is not str or len(p) > 4096 or not os.path.isabs(p) or not os.path.isdir(p)
            for p in paths
        )
    ):
        raise WorkerError()
    limits = raw["expected_limits"]
    if (
        type(limits) is not dict
        or set(limits)
        != {"os", "active_processes", "job_memory_bytes", "kill_on_close", "die_on_unhandled"}
        or limits["os"] != "windows"
        or type(limits["active_processes"]) is not int
        or limits["active_processes"] != 1
        or limits["kill_on_close"] is not True
        or limits["die_on_unhandled"] is not True
        or not _integer(limits["job_memory_bytes"], 1024 * 1024, 2**40)
    ):
        raise WorkerError("attest")
    relation = raw["relation"]
    if (
        type(relation) is not list
        or len(relation) != 2
        or any(type(v) is not str or not IDENTIFIER.fullmatch(v) for v in relation)
    ):
        raise WorkerError()
    connection = raw["connection"]
    if (
        type(connection) is not dict
        or set(connection)
        != {"host", "port", "dbname", "user", "sslmode", "connect_timeout", "passfile"}
        or any(
            type(connection[k]) is not str
            or not 1 <= len(connection[k]) <= 1024
            or "\x00" in connection[k]
            for k in ("host", "dbname", "user")
        )
        or not _integer(connection["port"], 1, 65535)
        or connection["sslmode"] not in ("disable", "require", "verify-ca", "verify-full")
        or not _integer(connection["connect_timeout"], 1, 10)
        or connection["connect_timeout"] * 1000 > raw["deadline_ms"]
        or connection["passfile"] != os.devnull
    ):
        raise WorkerError()
    sql, params = raw["sql"], raw["params"]
    if (
        type(sql) is not str
        or not 1 <= len(sql) <= 32_768
        or not sql.startswith("SELECT ")
        or any(token in sql for token in (";", "--", "/*", "\x00"))
        or type(params) is not list
        or len(params) > 256
        or any(
            type(p) not in (str, int, bool, type(None))
            or (type(p) is str and len(p) > 4096)
            or (type(p) is int and not -(2**63) <= p < 2**63)
            for p in params
        )
    ):
        raise WorkerError()
    projection = validate_projection(raw["projection"])
    if len(projection) > raw["column_limit"]:
        raise WorkerError("schema")
    if len(schema_frames(projection)) > raw["max_bytes"]:
        raise WorkerError("budget")
    return {**raw, "projection": projection}


def _attest_limits(expected: dict[str, Any]) -> dict[str, Any]:
    if sys.platform != "win32":
        raise WorkerError("attest")
    import ctypes
    from ctypes import wintypes

    class Basic(ctypes.Structure):
        _fields_ = [
            ("process_time", ctypes.c_int64),
            ("job_time", ctypes.c_int64),
            ("flags", wintypes.DWORD),
            ("min_ws", ctypes.c_size_t),
            ("max_ws", ctypes.c_size_t),
            ("active", wintypes.DWORD),
            ("affinity", ctypes.c_size_t),
            ("priority", wintypes.DWORD),
            ("scheduling", wintypes.DWORD),
        ]

    class IO(ctypes.Structure):
        _fields_ = [
            (name, ctypes.c_uint64)
            for name in (
                "read_ops",
                "write_ops",
                "other_ops",
                "read_bytes",
                "write_bytes",
                "other_bytes",
            )
        ]

    class Extended(ctypes.Structure):
        _fields_ = [
            ("basic", Basic),
            ("io", IO),
            ("process_memory", ctypes.c_size_t),
            ("job_memory", ctypes.c_size_t),
            ("peak_process", ctypes.c_size_t),
            ("peak_job", ctypes.c_size_t),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.IsProcessInJob.argtypes = [
        wintypes.HANDLE,
        wintypes.HANDLE,
        ctypes.POINTER(wintypes.BOOL),
    ]
    kernel.IsProcessInJob.restype = wintypes.BOOL
    kernel.QueryInformationJobObject.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    ]
    kernel.QueryInformationJobObject.restype = wintypes.BOOL
    assigned = wintypes.BOOL()
    info = Extended()
    if (
        not kernel.IsProcessInJob(kernel.GetCurrentProcess(), None, ctypes.byref(assigned))
        or not assigned.value
        or not kernel.QueryInformationJobObject(
            None, 9, ctypes.byref(info), ctypes.sizeof(info), None
        )
    ):
        raise WorkerError("attest")
    required = 0x8 | 0x200 | 0x2000 | 0x400
    observed = {
        "os": "windows",
        "active_processes": info.basic.active,
        "job_memory_bytes": info.job_memory,
        "kill_on_close": bool(info.basic.flags & 0x2000),
        "die_on_unhandled": bool(info.basic.flags & 0x400),
    }
    if info.basic.flags != required or observed != expected:
        raise WorkerError("attest")
    return observed


def _load_driver(paths: list[str]) -> Any:
    for path in paths:
        sys.path.append(path)
    import psycopg2

    return psycopg2


def _register_temporal(driver: Any, connection: Any) -> None:
    extensions = driver.extensions
    for oid, parser in (
        (1082, extensions.DATE),
        (1114, extensions.PYDATETIME),
        (1184, extensions.PYDATETIMETZ),
    ):

        def cast(value: str | None, cursor: Any, original: Any = parser) -> Any:
            if value in {"infinity", "-infinity"}:
                raise WorkerError("schema")
            return original(value, cursor)

        extensions.register_type(extensions.new_type((oid,), f"DV_FINITE_{oid}", cast), connection)


def _remaining(deadline: float) -> int:
    milliseconds = int((deadline - monotonic()) * 1000)
    if milliseconds <= 0:
        raise WorkerError("budget")
    return milliseconds


def _timeout(connection: Any, deadline: float) -> None:
    cursor = connection.cursor()
    try:
        cursor.execute(
            "SELECT set_config('statement_timeout', %s, true)", (str(_remaining(deadline)),)
        )
    finally:
        cursor.close()


def _extract(
    input_stream: BinaryIO,
    output: BinaryIO,
    hello: dict[str, Any],
    driver: Any,
    password: str,
    deadline: float,
) -> None:
    for key in tuple(os.environ):
        if key.startswith("PG"):
            os.environ.pop(key, None)
    _remaining(deadline)
    connection = driver.connect(
        **hello["connection"],
        password=password,
        options="-c default_transaction_read_only=on -c timezone=UTC",
    )
    password = ""
    try:
        connection.set_session(readonly=True, autocommit=False)
        _register_temporal(driver, connection)
        _timeout(connection, deadline)
        metadata = connection.cursor()
        try:
            metadata.execute(DISCOVERY_SQL, (*hello["relation"], hello["column_limit"] + 1))
            rows = metadata.fetchmany(hello["column_limit"] + 1)
            if len(rows) > hello["column_limit"] or any(
                type(r) not in (list, tuple) or len(r) != 5 for r in rows
            ):
                raise WorkerError("schema")
            body = canonical_json({"columns": rows})
            if len(body) > MAX_HELLO:
                raise WorkerError("budget")
            write_frame(output, b"M", body, max_payload=MAX_HELLO)
        finally:
            metadata.close()
        kind, payload = read_frame(input_stream, max_payload=0)
        if kind != b"P" or payload or input_stream.read(1) != b"":
            raise WorkerError()
        _remaining(deadline)
        header = schema_frames(hello["projection"])
        byte_count, row_count = len(header), 0
        digest = hashlib.sha256(header)
        if byte_count > hello["max_bytes"]:
            raise WorkerError("budget")
        cursor = connection.cursor(name="dv_extract_v1")
        try:
            _timeout(connection, deadline)
            cursor.execute(hello["sql"], tuple(hello["params"]))
            while True:
                _timeout(connection, deadline)
                batch = cursor.fetchmany(
                    min(256, hello["fetch_size"], hello["max_rows"] - row_count + 1)
                )
                _remaining(deadline)
                if tuple(item[0] for item in cursor.description) != tuple(
                    f["name"] for f in hello["projection"]
                ):
                    raise WorkerError("schema")
                if not batch:
                    break
                if len(batch) > hello["max_rows"] - row_count:
                    raise WorkerError("budget")
                for row in batch:
                    _remaining(deadline)
                    frame = encode_row(
                        hello["projection"], row, max_bytes=hello["max_bytes"] - byte_count
                    )
                    digest.update(frame)
                    row_count += 1
                    byte_count += len(frame)
                    write_frame(output, b"W", frame)
            _remaining(deadline)
            end = canonical_json({"rows": row_count, "sha256": digest.hexdigest()})
        finally:
            cursor.close()
    finally:
        try:
            connection.rollback()
        finally:
            connection.close()
    _remaining(deadline)
    write_frame(output, b"E", end)


def _serve(
    input_stream: BinaryIO,
    output: BinaryIO,
    *,
    _attest: Any = _attest_limits,
    _driver_loader: Any = _load_driver,
) -> int:
    started = monotonic()
    try:
        kind, payload = read_frame(input_stream, max_payload=MAX_HELLO)
        if kind != b"H":
            raise WorkerError()
        hello = validate_hello(_json(payload))
        deadline = started + hello["deadline_ms"] / 1000
        try:
            observed = _attest(hello["expected_limits"])
        except Exception:
            raise WorkerError("attest") from None
        if observed != hello["expected_limits"]:
            raise WorkerError("attest")
        _remaining(deadline)
        driver = _driver_loader(hello["site_packages"])
        write_frame(
            output, b"R", canonical_json({"protocol_version": 1, "observed_limits": observed})
        )
        kind, payload = read_frame(input_stream, max_payload=MAX_SECRET)
        if kind != b"S":
            raise WorkerError()
        secret = _json(payload)
        if (
            type(secret) is not dict
            or set(secret) != {"password"}
            or type(secret["password"]) is not str
            or not secret["password"]
            or "\x00" in secret["password"]
        ):
            raise WorkerError()
        password = secret.pop("password")
        payload = b""
        try:
            _extract(input_stream, output, hello, driver, password, deadline)
        finally:
            password = ""
        return 0
    except Exception as exc:
        code = exc.code if isinstance(exc, WorkerError) else "source"
        try:
            write_frame(output, b"X", code.encode("ascii"))
        except Exception:
            pass
        return 1

if __name__ == "__main__":
    raise SystemExit(_serve(sys.stdin.buffer.raw, sys.stdout.buffer))
