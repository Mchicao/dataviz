from __future__ import annotations

import base64
import json
import math
import os
import subprocess
import threading
from dataclasses import asdict, dataclass
from datetime import date
from decimal import Decimal, InvalidOperation
from pathlib import Path
from typing import Any

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from core.contracts.dataset import Dataset

MAX_IMPORT_BYTES = 8 * 1024 * 1024
MAX_IMPORT_ROWS = 100_000
MAX_IMPORT_SECONDS = 10
MAX_IMPORT_COLUMNS = 128
MAX_CELL_BYTES = 1_048_576
MAX_OUTPUT_BYTES = 64 * 1024 * 1024
MAX_REQUEST_BYTES = 16 * 1024 * 1024


class RustTabularError(RuntimeError):
    pass


class RustTabularUnsupported(RustTabularError):
    pass


class RustTabularResourceError(RustTabularError):
    pass


class RustTabularValidationError(ValueError):
    pass


@dataclass(frozen=True)
class RustTabularConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = float(MAX_IMPORT_SECONDS)
    max_bytes: int = MAX_IMPORT_BYTES
    max_rows: int = MAX_IMPORT_ROWS
    max_columns: int = MAX_IMPORT_COLUMNS
    max_cell_bytes: int = MAX_CELL_BYTES
    max_output_bytes: int = MAX_OUTPUT_BYTES
    deadline_ms: int = MAX_IMPORT_SECONDS * 1000

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Tabular ingest mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 30:
            raise ValueError("Tabular ingest timeout must be within (0, 30] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Tabular ingest binary must be an absolute server-owned path.")
        if type(self.max_bytes) is not int or not 1 <= self.max_bytes <= MAX_IMPORT_BYTES:
            raise ValueError("Tabular ingest max_bytes is out of bounds.")
        if type(self.max_rows) is not int or not 0 <= self.max_rows <= MAX_IMPORT_ROWS:
            raise ValueError("Tabular ingest max_rows is out of bounds.")
        if type(self.max_columns) is not int or not 1 <= self.max_columns <= MAX_IMPORT_COLUMNS:
            raise ValueError("Tabular ingest max_columns is out of bounds.")
        if type(self.max_cell_bytes) is not int or not 1 <= self.max_cell_bytes <= MAX_IMPORT_BYTES:
            raise ValueError("Tabular ingest max_cell_bytes is out of bounds.")
        if type(self.max_output_bytes) is not int or not 128 <= self.max_output_bytes <= MAX_OUTPUT_BYTES:
            raise ValueError("Tabular ingest max_output_bytes is out of bounds.")
        if type(self.deadline_ms) is not int or not 1 <= self.deadline_ms <= 30_000:
            raise ValueError("Tabular ingest deadline_ms is out of bounds.")

    @classmethod
    def from_environment(cls) -> RustTabularConfig:
        binary = os.environ.get("DATAVIZ_TABULAR_INGEST_BINARY")
        return cls(
            mode=os.environ.get("DATAVIZ_TABULAR_INGEST_MODE", "python"),
            binary=Path(binary) if binary else None,
        )


def _limits_payload(config: RustTabularConfig, *, max_rows: int | None = None) -> dict[str, int]:
    if max_rows is not None:
        if type(max_rows) is not int or max_rows < 0:
            raise RustTabularValidationError("Invalid row limit.")
        if max_rows > MAX_IMPORT_ROWS:
            raise RustTabularResourceError("CSV exceeds the import row budget.")
        rows_limit = min(config.max_rows, max_rows)
    else:
        rows_limit = config.max_rows
    return {
        "max_bytes": config.max_bytes,
        "max_rows": rows_limit,
        "max_columns": config.max_columns,
        "max_cell_bytes": config.max_cell_bytes,
        "max_output_bytes": config.max_output_bytes,
        "deadline_ms": config.deadline_ms,
    }


def _invoke(payload: bytes, config: RustTabularConfig) -> bytes:
    binary = config.binary
    if binary is None or not binary.is_file() or (os.name == "nt" and binary.suffix.lower() != ".exe"):
        raise RustTabularError("Tabular ingest server binary is unavailable.")
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustTabularResourceError("Tabular ingest request byte budget exceeded.")
    environment = {
        key: os.environ[key]
        for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
        if key in os.environ
    }
    output: list[bytes] = []
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            shell=False,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise RustTabularError("Tabular ingest could not start.") from exc
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout

    def write_input() -> None:
        try:
            remaining = memoryview(payload)
            while remaining:
                written = stdin.write(remaining)
                if written is None or written <= 0:
                    break
                remaining = remaining[written:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, config.max_output_bytes + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > config.max_output_bytes:
                    process.kill()
                    break
        except (OSError, ValueError):
            pass
        finally:
            output.append(bytes(buffer))

    writer = threading.Thread(target=write_input, daemon=True)
    reader = threading.Thread(target=read_output, daemon=True)
    writer.start()
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=config.timeout_seconds)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustTabularResourceError("Tabular ingest deadline exceeded.")
    if not output or len(output[0]) > config.max_output_bytes:
        raise RustTabularResourceError("Tabular ingest output byte budget exceeded.")
    if process.returncode != 0:
        raise RustTabularError("Tabular ingest failed.")
    return output[0]


def _reject_constant(token: str) -> Any:
    raise ValueError(f"Unexpected JSON constant: {token}")


def _parse_response(raw: bytes) -> dict[str, Any]:
    try:
        result = json.loads(raw, parse_constant=_reject_constant)
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustTabularError("Tabular ingest returned an invalid response.") from exc
    if not isinstance(result, dict) or type(result.get("protocol")) is not int or result["protocol"] != 1:
        raise RustTabularError("Tabular ingest returned an invalid response.")
    status = result.get("status")
    message = result.get("message")
    text = message if isinstance(message, str) and message else "Tabular ingest failed."
    if status == "budget":
        raise RustTabularResourceError(text)
    if status == "unsupported":
        raise RustTabularUnsupported(text)
    if status == "invalid":
        if result.get("code") == "protocol_invalid":
            raise RustTabularError(text)
        raise RustTabularValidationError(text)
    if status != "ok":
        raise RustTabularError("Tabular ingest returned an invalid status.")
    return result


def _serialize_request(request: dict[str, Any]) -> bytes:
    try:
        encoded = json.dumps(
            request,
            ensure_ascii=False,
            allow_nan=False,
            separators=(",", ":"),
        ).encode("utf-8")
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustTabularValidationError("Invalid tabular ingest request.") from exc
    if len(encoded) > MAX_REQUEST_BYTES:
        raise RustTabularResourceError("Tabular ingest request byte budget exceeded.")
    return encoded


def _decode_schema_list(raw_fields: Any, *, max_columns: int) -> tuple[DatasetPhysicalField, ...]:
    if not isinstance(raw_fields, list) or not 1 <= len(raw_fields) <= max_columns:
        raise RustTabularError("Tabular ingest returned an invalid schema.")
    fields: list[DatasetPhysicalField] = []
    seen: set[str] = set()
    for item in raw_fields:
        if not isinstance(item, dict) or set(item) - {"name", "physical_type", "nullable", "precision", "scale"}:
            raise RustTabularError("Tabular ingest returned an invalid schema field.")
        try:
            field = DatasetPhysicalField(**item)
        except (TypeError, ValueError) as exc:
            raise RustTabularError("Tabular ingest returned an invalid schema field.") from exc
        if field.physical_type not in {"string", "int64", "decimal", "boolean", "date"}:
            raise RustTabularError("Tabular ingest returned an unsupported schema field.")
        folded = field.name.casefold()
        if folded in seen:
            raise RustTabularError("Tabular ingest returned duplicate schema fields.")
        seen.add(folded)
        fields.append(field)
    return tuple(fields)


def decode_cell(field: DatasetPhysicalField, cell: Any) -> Any:
    if cell is None:
        if not field.nullable:
            raise RustTabularError("Tabular ingest returned null for non-nullable field.")
        return None
    if not isinstance(cell, dict) or set(cell) != {"type", "value"} or cell["type"] != field.physical_type:
        raise RustTabularError("Tabular ingest returned an invalid tagged scalar.")
    raw = cell["value"]
    kind = field.physical_type
    if kind == "string":
        if type(raw) is not str:
            raise RustTabularError("Tabular ingest returned an invalid string scalar.")
        return raw
    if kind == "boolean":
        if type(raw) is not bool:
            raise RustTabularError("Tabular ingest returned an invalid boolean scalar.")
        return raw
    if kind == "int64":
        if type(raw) is not str:
            raise RustTabularError("Tabular ingest returned an invalid int64 scalar.")
        try:
            value = int(raw)
        except ValueError as exc:
            raise RustTabularError("Tabular ingest returned an invalid int64 scalar.") from exc
        if not -(2**63) <= value < 2**63 or str(value) != raw:
            raise RustTabularError("Tabular ingest returned an out-of-range int64 scalar.")
        return value
    if kind == "decimal":
        if type(raw) is not str or field.scale is None or field.precision is None:
            raise RustTabularError("Tabular ingest returned an invalid decimal scalar.")
        try:
            value = Decimal(raw)
        except InvalidOperation as exc:
            raise RustTabularError("Tabular ingest returned an invalid decimal scalar.") from exc
        if (
            not value.is_finite()
            or value.as_tuple().exponent != -field.scale
            or len(value.as_tuple().digits) > field.precision
            or format(value, f".{field.scale}f") != raw
        ):
            raise RustTabularError("Tabular ingest returned a mismatched decimal scalar.")
        return value
    if kind == "date":
        if type(raw) is not str or len(raw) != 10:
            raise RustTabularError("Tabular ingest returned an invalid date scalar.")
        try:
            parsed = date.fromisoformat(raw)
        except ValueError as exc:
            raise RustTabularError("Tabular ingest returned an invalid date scalar.") from exc
        if parsed.isoformat() != raw:
            raise RustTabularError("Tabular ingest returned an invalid date scalar.")
        return parsed
    raise RustTabularUnsupported("Unsupported CSV column type for native ingest.")


def rust_validate_schema(raw: object, config: RustTabularConfig) -> tuple[DatasetPhysicalField, ...]:
    if not isinstance(raw, list) or not 1 <= len(raw) <= MAX_IMPORT_COLUMNS:
        raise RustTabularValidationError("Between 1 and 128 columns are required.")
    if len(raw) > config.max_columns:
        raise RustTabularResourceError("CSV exceeds the import column budget.")
    payload = _serialize_request(
        {
            "protocol": 1,
            "op": "validate_schema",
            "schema": raw,
            "limits": _limits_payload(config),
        }
    )
    result = _parse_response(_invoke(payload, config))
    if set(result) != {"protocol", "status", "schema"}:
        raise RustTabularError("Tabular ingest returned an invalid schema response.")
    return _decode_schema_list(result["schema"], max_columns=config.max_columns)


def rust_preview_csv(body: bytes, config: RustTabularConfig) -> dict[str, Any]:
    if not isinstance(body, (bytes, bytearray)):
        raise TypeError("CSV body must be bytes.")
    raw_body = bytes(body)
    if not raw_body or len(raw_body) > config.max_bytes:
        raise RustTabularResourceError("CSV exceeds the import byte budget or is empty.")
    payload = _serialize_request(
        {
            "protocol": 1,
            "op": "preview_csv",
            "body_base64": base64.b64encode(raw_body).decode("ascii"),
            "limits": _limits_payload(config),
        }
    )
    result = _parse_response(_invoke(payload, config))
    if set(result) != {"protocol", "status", "schema", "row_count", "source_row_count"}:
        raise RustTabularError("Tabular ingest returned an invalid preview response.")
    fields = _decode_schema_list(result["schema"], max_columns=config.max_columns)
    if any(field.physical_type != "string" or field.nullable is not True for field in fields):
        raise RustTabularError("Tabular ingest returned an invalid preview schema.")
    row_count = result["row_count"]
    source_row_count = result["source_row_count"]
    if (
        type(row_count) is not int
        or type(source_row_count) is not int
        or not 0 <= row_count <= config.max_rows
        or row_count != source_row_count
    ):
        raise RustTabularError("Tabular ingest returned invalid preview counts.")
    return {
        "schema": [
            {key: value for key, value in asdict(field).items() if value is not None}
            for field in fields
        ],
        "row_count": row_count,
    }


def rust_read_csv(
    body: bytes,
    name: str,
    schema: tuple[DatasetPhysicalField, ...],
    *,
    max_rows: int = MAX_IMPORT_ROWS,
    config: RustTabularConfig,
) -> Dataset:
    if not isinstance(body, (bytes, bytearray)):
        raise TypeError("CSV body must be bytes.")
    raw_body = bytes(body)
    if not raw_body:
        raise RustTabularValidationError("CSV is empty.")
    if len(raw_body) > config.max_bytes:
        raise RustTabularResourceError("CSV exceeds the import byte budget.")
    if not isinstance(schema, tuple) or not 1 <= len(schema) <= MAX_IMPORT_COLUMNS:
        raise RustTabularValidationError("Between 1 and 128 columns are required.")
    if len(schema) > config.max_columns:
        raise RustTabularResourceError("CSV exceeds the import column budget.")
    for field in schema:
        if not isinstance(field, DatasetPhysicalField):
            raise RustTabularValidationError("Invalid column schema.")
        if field.physical_type not in {"string", "int64", "decimal", "boolean", "date"}:
            raise RustTabularUnsupported("Unsupported CSV column type for native ingest.")
    schema_payload = [
        {key: value for key, value in asdict(field).items() if value is not None}
        for field in schema
    ]
    payload = _serialize_request(
        {
            "protocol": 1,
            "op": "read_csv",
            "body_base64": base64.b64encode(raw_body).decode("ascii"),
            "schema": schema_payload,
            "limits": _limits_payload(config, max_rows=max_rows),
        }
    )
    result = _parse_response(_invoke(payload, config))
    if set(result) != {"protocol", "status", "columns", "row_count", "source_row_count", "rows"}:
        raise RustTabularError("Tabular ingest returned an invalid dataset response.")
    expected_columns = tuple(field.name for field in schema)
    raw_columns = result["columns"]
    if not isinstance(raw_columns, list) or tuple(raw_columns) != expected_columns:
        raise RustTabularError("Tabular ingest returned mismatched columns.")
    row_count = result["row_count"]
    source_row_count = result["source_row_count"]
    raw_rows = result["rows"]
    if (
        type(row_count) is not int
        or type(source_row_count) is not int
        or not 0 <= row_count <= max_rows
        or row_count != source_row_count
        or not isinstance(raw_rows, list)
        or len(raw_rows) != row_count
    ):
        raise RustTabularError("Tabular ingest returned mismatched row counts.")
    decoded_rows: list[dict[str, Any]] = []
    width = len(schema)
    for raw_row in raw_rows:
        if not isinstance(raw_row, list) or len(raw_row) != width:
            raise RustTabularError("Tabular ingest returned a ragged row.")
        decoded_rows.append(
            {
                field.name: decode_cell(field, cell)
                for field, cell in zip(schema, raw_row, strict=True)
            }
        )
    dataset = Dataset(name, expected_columns, tuple(decoded_rows))
    if len(dataset.rows) != source_row_count:
        raise RustTabularError("CSV source and target row counts differ.")
    return dataset
