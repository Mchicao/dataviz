from __future__ import annotations

import hashlib
import json
import math
import os
import subprocess
import threading
import time
from collections.abc import Iterator
from dataclasses import asdict, dataclass, replace
from datetime import date, datetime
from decimal import Decimal
from pathlib import Path
from types import ModuleType
from typing import Any

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from core.contracts.dataset import Dataset

MAX_INPUT_BYTES = 64 * 1024 * 1024
MAX_ROWS = 250_000
MAX_COLUMNS = 512
MAX_CELL_BYTES = 1_048_576
MAX_NODES = 20_000_000
MAX_DEPTH = 16
MAX_MEMORY_BYTES = 256 * 1024 * 1024
MAX_OUTPUT_BYTES = 1_048_576
MAX_TIMEOUT_SECONDS = 30.0
_JSON_ENCODER = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))


class RustSnapshotError(RuntimeError):
    pass


class RustSnapshotUnsupported(RustSnapshotError):
    pass


class RustSnapshotResourceError(RustSnapshotError):
    pass


class RustSnapshotValidationError(ValueError):
    pass


@dataclass(frozen=True)
class RustSnapshotConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = MAX_TIMEOUT_SECONDS
    max_input_bytes: int = MAX_INPUT_BYTES
    max_rows: int = MAX_ROWS
    max_columns: int = MAX_COLUMNS
    max_cell_bytes: int = MAX_CELL_BYTES
    max_nodes: int = MAX_NODES
    max_depth: int = MAX_DEPTH
    max_memory_bytes: int = MAX_MEMORY_BYTES
    max_output_bytes: int = MAX_OUTPUT_BYTES
    read_mode: str = "python"

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("Snapshot preparation mode must be python, shadow or rust.")
        if self.read_mode not in {"python", "shadow", "rust"}:
            raise ValueError("Snapshot read mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 60.0:
            raise ValueError("Snapshot preparation timeout must be within (0, 60] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("Snapshot preparation binary must be an absolute server-owned path.")
        if type(self.max_input_bytes) is not int or not 1 <= self.max_input_bytes <= 128 * 1024 * 1024:
            raise ValueError("Snapshot preparation max_input_bytes is out of bounds.")
        if type(self.max_rows) is not int or not 0 <= self.max_rows <= 1_000_000:
            raise ValueError("Snapshot preparation max_rows is out of bounds.")
        if type(self.max_columns) is not int or not 1 <= self.max_columns <= 2048:
            raise ValueError("Snapshot preparation max_columns is out of bounds.")
        if type(self.max_cell_bytes) is not int or not 1 <= self.max_cell_bytes <= 128 * 1024 * 1024:
            raise ValueError("Snapshot preparation max_cell_bytes is out of bounds.")
        if type(self.max_nodes) is not int or not 16 <= self.max_nodes <= 100_000_000:
            raise ValueError("Snapshot preparation max_nodes is out of bounds.")
        if type(self.max_depth) is not int or not 5 <= self.max_depth <= 64:
            raise ValueError("Snapshot preparation max_depth is out of bounds.")
        if type(self.max_memory_bytes) is not int or not 1024 <= self.max_memory_bytes <= 1024 * 1024 * 1024:
            raise ValueError("Snapshot preparation max_memory_bytes is out of bounds.")
        if type(self.max_output_bytes) is not int or not 128 <= self.max_output_bytes <= 16 * 1024 * 1024:
            raise ValueError("Snapshot preparation max_output_bytes is out of bounds.")

    @classmethod
    def from_environment(cls) -> RustSnapshotConfig:
        binary = os.environ.get("DATAVIZ_SNAPSHOT_PREP_BINARY")
        return cls(
            mode=os.environ.get("DATAVIZ_SNAPSHOT_PREP_MODE", "python"),
            binary=Path(binary) if binary else None,
            read_mode=os.environ.get("DATAVIZ_SNAPSHOT_READ_MODE", "python"),
        )


@dataclass(frozen=True)
class StagedNativeSnapshot:
    schema: tuple[DatasetPhysicalField, ...]
    logical_content_sha256: str
    row_count: int
    source_row_count: int
    parquet_path: Path
    file_sha256: str
    file_bytes: int


def _is_sha256_hex(value: Any) -> bool:
    return (
        type(value) is str
        and len(value) == 64
        and all(ch in "0123456789abcdef" for ch in value)
    )


def _remaining_timeout(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise RustSnapshotResourceError("Snapshot preparation deadline exceeded.")
    return remaining


def _count_json_nodes_exact(data: bytes) -> int:
    nodes = 0
    in_str = False
    escaped = False
    for byte in data:
        if in_str:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                in_str = False
            continue
        if byte == 34:
            in_str = True
            nodes += 1
        elif byte in (123, 91, 44, 58):
            nodes += 1
    return nodes


def _encode_cell(value: Any, *, max_cell_bytes: int) -> Any:
    import pandas as pd

    if value is None or value is pd.NA or value is pd.NaT:
        return None
    kind = type(value)
    if kind is bool:
        return ["boolean", value]
    if kind is int:
        if not -(2**63) <= value < 2**63:
            raise RustSnapshotValidationError("Value incompatible with physical field: int64")
        return ["int64", str(value)]
    if kind is float:
        if not math.isfinite(value):
            raise RustSnapshotValidationError("Non-finite float")
        return ["float64", repr(value)]
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise RustSnapshotValidationError("Non-finite decimal")
        raw = str(value)
        if len(raw.encode("utf-8")) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        return ["decimal", raw]
    if kind is str:
        if len(value.encode("utf-8")) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        return ["string", value]
    if kind is date:
        return ["date", value.isoformat()]
    if isinstance(value, (datetime, pd.Timestamp)):
        unit = "ns" if isinstance(value, pd.Timestamp) else "us"
        return ["timestamp", unit, value.isoformat()]
    raise TypeError(f"Unsupported dataset scalar type: {kind.__name__}")


def _encode_cell_json(value: Any, pd: ModuleType, *, max_cell_bytes: int) -> tuple[bytes, int, int]:
    if value is None or value is pd.NA or value is pd.NaT:
        return b"null", 0, 8
    kind = type(value)
    if kind is bool:
        return (b'["boolean",true]' if value else b'["boolean",false]'), 3, 16
    if kind is int:
        if not -(2**63) <= value < 2**63:
            raise RustSnapshotValidationError("Value incompatible with physical field: int64")
        return f'["int64","{value}"]'.encode("ascii"), 4, 16
    if kind is float:
        if not math.isfinite(value):
            raise RustSnapshotValidationError("Non-finite float")
        return f'["float64","{value!r}"]'.encode("ascii"), 4, 16
    if isinstance(value, Decimal):
        if not value.is_finite():
            raise RustSnapshotValidationError("Non-finite decimal")
        raw = str(value)
        raw_bytes = raw.encode("utf-8")
        if len(raw_bytes) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        digit_len = len(value.as_tuple().digits)
        return b'["decimal","' + raw_bytes + b'"]', 4, 32 + digit_len
    if kind is str:
        raw_bytes = value.encode("utf-8")
        if len(raw_bytes) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        encoded = b'["string",' + _JSON_ENCODER.encode(value).encode("utf-8") + b"]"
        return encoded, 4, 32 + len(raw_bytes)
    if kind is date:
        raw_bytes = value.isoformat().encode("ascii")
        if len(raw_bytes) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        return b'["date","' + raw_bytes + b'"]', 4, 16
    if isinstance(value, (datetime, pd.Timestamp)):
        unit = b"ns" if isinstance(value, pd.Timestamp) else b"us"
        raw_bytes = value.isoformat().encode("ascii")
        if len(raw_bytes) > max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        return b'["timestamp","' + unit + b'","' + raw_bytes + b'"]', 6, 24
    raise TypeError(f"Unsupported dataset scalar type: {kind.__name__}")


def _serialize_request(request: dict[str, Any], *, max_input_bytes: int) -> bytes:
    payload = bytearray()
    try:
        for chunk in _JSON_ENCODER.iterencode(request):
            encoded = chunk.encode("utf-8")
            if len(payload) + len(encoded) > max_input_bytes:
                raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
            payload.extend(encoded)
    except RustSnapshotResourceError:
        raise
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustSnapshotValidationError("Invalid snapshot preparation request.") from exc
    return bytes(payload)


def _stream_prepare_payload(
    dataset: Dataset,
    pd: ModuleType,
    *,
    schema: tuple[DatasetPhysicalField, ...] | None,
    staging_dir: Path,
    max_snapshot_bytes: int,
    batch_rows: int,
    config: RustSnapshotConfig,
    deadline: float,
) -> bytes:
    header_obj = {
        "protocol": 1,
        "op": "prepare",
        "staging_dir": str(staging_dir.resolve()),
        "columns": list(dataset.columns),
        "schema": [asdict(field) for field in schema] if schema is not None else None,
        "limits": {
            "max_input_bytes": config.max_input_bytes,
            "max_rows": config.max_rows,
            "max_columns": config.max_columns,
            "max_cell_bytes": config.max_cell_bytes,
            "max_nodes": config.max_nodes,
            "max_depth": config.max_depth,
            "max_memory_bytes": config.max_memory_bytes,
            "max_snapshot_bytes": max_snapshot_bytes,
            "max_output_bytes": config.max_output_bytes,
            "batch_rows": batch_rows,
            "deadline_ms": max(1, min(60_000, int(_remaining_timeout(deadline) * 1000))),
        },
    }
    header_json = _serialize_request(header_obj, max_input_bytes=config.max_input_bytes)
    prefix = header_json[:-1] + b',"rows":['
    suffix = b"]}"
    if len(prefix) + len(suffix) > config.max_input_bytes:
        raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")

    total_nodes = _count_json_nodes_exact(prefix)
    if total_nodes > config.max_nodes:
        raise RustSnapshotResourceError("Snapshot request exceeds JSON node budget.")

    payload = bytearray(prefix)
    expected_set = set(dataset.columns)
    num_rows = len(dataset.rows)
    num_cols = len(dataset.columns)
    estimated_mem = num_rows * (24 + num_cols * 24)
    if estimated_mem > config.max_memory_bytes:
        raise RustSnapshotResourceError("Dataset exceeds memory budget.")

    for row_idx, row in enumerate(dataset.rows):
        if row_idx % 256 == 0:
            _remaining_timeout(deadline)
        if set(row) != expected_set:
            raise RustSnapshotValidationError("Dataset row/schema mismatch")
        row_prefix = b",[" if row_idx > 0 else b"["
        row_prefix_nodes = 2 if row_idx > 0 else 1
        total_nodes += row_prefix_nodes
        if total_nodes > config.max_nodes:
            raise RustSnapshotResourceError("Snapshot request exceeds JSON node budget.")
        if len(payload) + len(row_prefix) + 3 > config.max_input_bytes:
            raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
        payload.extend(row_prefix)
        for col_idx, col in enumerate(dataset.columns):
            if col_idx > 0:
                total_nodes += 1
                if total_nodes > config.max_nodes:
                    raise RustSnapshotResourceError("Snapshot request exceeds JSON node budget.")
                if len(payload) + 1 + 3 > config.max_input_bytes:
                    raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
                payload.append(44)
            cell_bytes, cell_nodes, cell_mem = _encode_cell_json(
                row[col], pd, max_cell_bytes=config.max_cell_bytes
            )
            estimated_mem += cell_mem
            if estimated_mem > config.max_memory_bytes:
                raise RustSnapshotResourceError("Dataset exceeds memory budget.")
            total_nodes += cell_nodes
            if total_nodes > config.max_nodes:
                raise RustSnapshotResourceError("Snapshot request exceeds JSON node budget.")
            if len(payload) + len(cell_bytes) + 3 > config.max_input_bytes:
                raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
            payload.extend(cell_bytes)
        payload.append(93)

    if len(payload) + len(suffix) > config.max_input_bytes:
        raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
    payload.extend(suffix)
    return bytes(payload)


def _invoke(payload: bytes, config: RustSnapshotConfig) -> bytes:
    binary = config.binary
    if (
        binary is None
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustSnapshotError("Snapshot preparation server binary is unavailable.")
    if len(payload) > config.max_input_bytes:
        raise RustSnapshotResourceError("Snapshot preparation input byte budget exceeded.")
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
        raise RustSnapshotError("Snapshot preparation could not start.") from exc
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
        raise RustSnapshotResourceError("Snapshot preparation deadline exceeded.")
    if not output or len(output[0]) > config.max_output_bytes:
        raise RustSnapshotResourceError("Snapshot preparation output byte budget exceeded.")
    if process.returncode != 0:
        raise RustSnapshotError("Snapshot preparation failed.")
    return output[0]


def _reject_constant(token: str) -> Any:
    raise ValueError(f"Unexpected JSON constant: {token}")


def _parse_response(raw: bytes) -> dict[str, Any]:
    try:
        result = json.loads(raw, parse_constant=_reject_constant)
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustSnapshotError("Snapshot preparation returned an invalid response.") from exc
    if not isinstance(result, dict) or type(result.get("protocol")) is not int or result["protocol"] != 1:
        raise RustSnapshotError("Snapshot preparation returned an invalid response.")
    status = result.get("status")
    message = result.get("message")
    text = message if isinstance(message, str) and message else "Snapshot preparation failed."
    if status == "budget":
        raise RustSnapshotResourceError(text)
    if status == "unsupported":
        raise RustSnapshotUnsupported(text)
    if status == "invalid":
        if result.get("code") == "protocol_invalid":
            raise RustSnapshotError(text)
        raise RustSnapshotValidationError(text)
    if status != "ok":
        raise RustSnapshotError("Snapshot preparation returned an invalid status.")
    return result


def _decode_schema(
    raw_fields: Any,
    *,
    expected_columns: tuple[str, ...],
    explicit_schema: tuple[DatasetPhysicalField, ...] | None,
) -> tuple[DatasetPhysicalField, ...]:
    if not isinstance(raw_fields, list) or len(raw_fields) != len(expected_columns):
        raise RustSnapshotError("Snapshot preparation returned an invalid schema.")
    allowed_keys = {
        "name",
        "physical_type",
        "nullable",
        "precision",
        "scale",
        "time_unit",
        "timezone",
    }
    fields: list[DatasetPhysicalField] = []
    for item in raw_fields:
        if not isinstance(item, dict) or set(item) - allowed_keys:
            raise RustSnapshotError("Snapshot preparation returned an invalid schema field.")
        try:
            field = DatasetPhysicalField(**item)
        except (TypeError, ValueError) as exc:
            raise RustSnapshotError("Snapshot preparation returned an invalid schema field.") from exc
        fields.append(field)
    resolved = tuple(fields)
    if tuple(field.name for field in resolved) != expected_columns:
        raise RustSnapshotError("Snapshot preparation returned mismatched schema columns.")
    if explicit_schema is not None and resolved != explicit_schema:
        raise RustSnapshotError("Snapshot preparation altered the explicit physical schema.")
    return resolved


def _arrow_type_matches(field: DatasetPhysicalField, dtype: Any, pa: Any) -> bool:
    kind = field.physical_type
    if kind == "boolean":
        return dtype == pa.bool_()
    if kind == "int64":
        return dtype == pa.int64()
    if kind == "float64":
        return dtype == pa.float64()
    if kind == "string":
        return dtype == pa.string()
    if kind == "date":
        return dtype == pa.date32()
    if kind == "decimal":
        return dtype == pa.decimal128(field.precision, field.scale)
    if kind == "timestamp":
        return dtype == pa.timestamp(field.time_unit, tz=field.timezone)
    return False


def _verify_arrow_schema(
    arrow_schema: Any,
    resolved_schema: tuple[DatasetPhysicalField, ...],
    pa: Any,
    *,
    message: str,
) -> None:
    if len(arrow_schema) != len(resolved_schema):
        raise RustSnapshotError(message)
    for expected_field, arrow_field in zip(resolved_schema, arrow_schema, strict=True):
        if (
            arrow_field.name != expected_field.name
            or arrow_field.nullable != expected_field.nullable
            or not _arrow_type_matches(expected_field, arrow_field.type, pa)
        ):
            raise RustSnapshotError(message)


def _hash_bounded_path(
    path: Path,
    *,
    max_bytes: int,
    deadline: float | None = None,
) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            if deadline is not None:
                _remaining_timeout(deadline)
            size += len(chunk)
            if size > max_bytes:
                raise RustSnapshotResourceError("Snapshot exceeds byte budget")
            digest.update(chunk)
    return digest.hexdigest(), size


def _validate_single_file_dir(directory: Path, file_name: Any, *, expected_name: str) -> Path:
    if type(file_name) is not str or file_name != expected_name:
        raise RustSnapshotError("Snapshot preparation returned an invalid staged file name.")
    if directory.is_symlink() or not directory.is_dir():
        raise RustSnapshotError("Snapshot preparation staging directory is invalid.")
    entries = list(directory.iterdir())
    if len(entries) != 1:
        raise RustSnapshotError("Snapshot preparation produced unexpected staging files.")
    entry = entries[0]
    if entry.name != expected_name or entry.is_symlink() or not entry.is_file():
        raise RustSnapshotError("Snapshot preparation produced an invalid staged artifact.")
    return entry


def _verify_parquet_metadata_budgets(
    metadata: Any,
    *,
    file_bytes: int,
    expected_rows: int,
    expected_cols: int,
    config: RustSnapshotConfig,
) -> int:
    if metadata.num_rows != expected_rows or metadata.num_columns != expected_cols:
        raise RustSnapshotError("Snapshot physical row count mismatch.")
    total_uncompressed = 0
    for rg_idx in range(metadata.num_row_groups):
        rg = metadata.row_group(rg_idx)
        if rg.num_rows < 0 or rg.num_rows > config.max_rows:
            raise RustSnapshotResourceError("Parquet row group exceeds row budget.")
        if rg.total_byte_size < 0 or rg.total_byte_size > config.max_memory_bytes:
            raise RustSnapshotResourceError("Parquet uncompressed row group exceeds memory budget.")
        if rg.num_columns != expected_cols:
            raise RustSnapshotError("Snapshot physical schema mismatch.")
        rg_uncompressed = 0
        for col_idx in range(rg.num_columns):
            col = rg.column(col_idx)
            if col.total_compressed_size < 0 or col.total_compressed_size > file_bytes:
                raise RustSnapshotError("Invalid Parquet column compressed size.")
            if col.total_uncompressed_size < 0 or col.total_uncompressed_size > config.max_memory_bytes:
                raise RustSnapshotResourceError("Parquet uncompressed column exceeds memory budget.")
            if col.num_values < 0 or col.num_values > config.max_rows:
                raise RustSnapshotResourceError("Parquet column values exceed row budget.")
            rg_uncompressed += col.total_uncompressed_size
            if rg_uncompressed > config.max_memory_bytes:
                raise RustSnapshotResourceError("Parquet uncompressed size exceeds memory budget.")
        total_uncompressed += rg_uncompressed
        if total_uncompressed > config.max_memory_bytes:
            raise RustSnapshotResourceError("Parquet total uncompressed size exceeds memory budget.")
    return total_uncompressed


def _validate_batch_scalars_and_cells(
    batch: Any,
    schema: tuple[DatasetPhysicalField, ...],
    rows_out: list[dict[str, Any]],
    *,
    max_cell_bytes: int,
) -> None:
    float_cols = [f.name for f in schema if f.physical_type == "float64"]
    str_cols = [f.name for f in schema if f.physical_type == "string"]
    decimal_cols = [f.name for f in schema if f.physical_type == "decimal"]
    batch_rows = batch.to_pylist()
    for row in batch_rows:
        for col in float_cols:
            val = row[col]
            if val is not None:
                if not math.isfinite(val):
                    raise RustSnapshotError("Non-finite float")
                if val == 0.0 and math.copysign(1.0, val) < 0.0:
                    raise RustSnapshotError("Snapshot preparation failed to normalize negative zero.")
        for col in str_cols:
            val = row[col]
            if val is not None and len(val.encode("utf-8")) > max_cell_bytes:
                raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        for col in decimal_cols:
            val = row[col]
            if val is not None and len(str(val).encode("utf-8")) > max_cell_bytes:
                raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
        rows_out.append(row)


def _verify_staged_preparation(
    dataset: Dataset,
    *,
    explicit_schema: tuple[DatasetPhysicalField, ...] | None,
    resolved_schema: tuple[DatasetPhysicalField, ...],
    reported_logical_sha: str,
    parquet_path: Path,
    file_bytes: int,
    batch_rows: int,
    config: RustSnapshotConfig,
    deadline: float,
) -> None:
    import pyarrow as pa
    import pyarrow.parquet as pq

    from apps.dataviz_service.storage.snapshots import canonical_frames, infer_schema

    _remaining_timeout(deadline)
    if explicit_schema is None:
        expected_inferred = infer_schema(dataset)
        if resolved_schema != expected_inferred:
            raise RustSnapshotError("Snapshot preparation altered the inferred physical schema.")

    source_digest = hashlib.sha256()
    for idx, frame in enumerate(canonical_frames(resolved_schema, iter(dataset.rows))):
        if idx % 256 == 0:
            _remaining_timeout(deadline)
        source_digest.update(frame)
    source_logical_sha = source_digest.hexdigest()
    if reported_logical_sha != source_logical_sha:
        raise RustSnapshotError("Snapshot logical content mismatch")

    try:
        with pq.ParquetFile(parquet_path) as parquet:
            _verify_arrow_schema(
                parquet.schema_arrow,
                resolved_schema,
                pa,
                message="Snapshot physical schema mismatch.",
            )
            _verify_parquet_metadata_budgets(
                parquet.metadata,
                file_bytes=file_bytes,
                expected_rows=len(dataset.rows),
                expected_cols=len(resolved_schema),
                config=config,
            )

            def _iter_parquet_rows() -> Iterator[dict[str, Any]]:
                staged_rows_seen = 0
                decoded_mem = 0
                for batch in parquet.iter_batches(batch_size=batch_rows):
                    _remaining_timeout(deadline)
                    _verify_arrow_schema(
                        batch.schema,
                        resolved_schema,
                        pa,
                        message="Snapshot physical schema mismatch.",
                    )
                    decoded_mem += batch.nbytes
                    if decoded_mem > config.max_memory_bytes:
                        raise RustSnapshotResourceError("Decoded snapshot exceeds memory budget.")
                    staged_rows_seen += batch.num_rows
                    if staged_rows_seen > len(dataset.rows):
                        raise RustSnapshotError("Snapshot physical row count mismatch.")
                    batch_rows_list: list[dict[str, Any]] = []
                    _validate_batch_scalars_and_cells(
                        batch,
                        resolved_schema,
                        batch_rows_list,
                        max_cell_bytes=config.max_cell_bytes,
                    )
                    yield from batch_rows_list
                if staged_rows_seen != len(dataset.rows):
                    raise RustSnapshotError("Snapshot physical row count mismatch.")

            staged_digest = hashlib.sha256()
            for idx, frame in enumerate(canonical_frames(resolved_schema, _iter_parquet_rows())):
                if idx % 256 == 0:
                    _remaining_timeout(deadline)
                staged_digest.update(frame)
            if staged_digest.hexdigest() != source_logical_sha:
                raise RustSnapshotError("Snapshot logical content mismatch")
    except (RustSnapshotError, RustSnapshotResourceError, RustSnapshotValidationError):
        raise
    except Exception as exc:
        raise RustSnapshotError("Snapshot staged Parquet validation failed.") from exc


def rust_prepare_snapshot(
    dataset: Dataset,
    *,
    schema: tuple[DatasetPhysicalField, ...] | None,
    staging_dir: Path,
    max_snapshot_bytes: int,
    batch_rows: int,
    config: RustSnapshotConfig,
) -> StagedNativeSnapshot:
    import pandas as pd

    deadline = time.monotonic() + config.timeout_seconds
    if not isinstance(dataset, Dataset):
        raise TypeError("Expected Dataset instance.")
    if not dataset.columns:
        raise RustSnapshotValidationError("Dataset manifest identity/schema/files required")
    if len(dataset.columns) > config.max_columns:
        raise RustSnapshotResourceError("Snapshot exceeds column budget.")
    if len(set(dataset.columns)) != len(dataset.columns) or any(not c for c in dataset.columns):
        raise RustSnapshotValidationError("Columns must be unique and non-empty.")
    for col in dataset.columns:
        if len(col.encode("utf-8")) > config.max_cell_bytes:
            raise RustSnapshotResourceError("Snapshot cell exceeds byte budget.")
    if len(dataset.rows) > config.max_rows:
        raise RustSnapshotResourceError("Snapshot exceeds row budget.")
    if type(max_snapshot_bytes) is not int or max_snapshot_bytes < 1:
        raise ValueError("Snapshot byte budget must be positive.")
    if type(batch_rows) is not int or batch_rows < 1:
        raise ValueError("Snapshot batch_rows must be positive.")
    if schema is not None:
        if not isinstance(schema, tuple) or any(not isinstance(f, DatasetPhysicalField) for f in schema):
            raise RustSnapshotValidationError("Invalid physical schema.")
        if tuple(field.name for field in schema) != dataset.columns:
            raise RustSnapshotValidationError("Physical schema must match ordered dataset columns")
    if staging_dir.is_symlink() or not staging_dir.is_dir() or any(staging_dir.iterdir()):
        raise RustSnapshotError("Snapshot preparation requires a fresh empty staging directory.")

    payload = _stream_prepare_payload(
        dataset,
        pd,
        schema=schema,
        staging_dir=staging_dir,
        max_snapshot_bytes=max_snapshot_bytes,
        batch_rows=batch_rows,
        config=config,
        deadline=deadline,
    )
    effective_cfg = replace(
        config, timeout_seconds=min(config.timeout_seconds, _remaining_timeout(deadline))
    )
    result = _parse_response(_invoke(payload, effective_cfg))
    expected_keys = {
        "protocol",
        "status",
        "schema",
        "logical_content_sha256",
        "row_count",
        "source_row_count",
        "file_name",
        "file_sha256",
        "file_bytes",
    }
    if set(result) != expected_keys:
        raise RustSnapshotError("Snapshot preparation returned an invalid preparation response.")

    resolved_schema = _decode_schema(
        result["schema"],
        expected_columns=dataset.columns,
        explicit_schema=schema,
    )
    logical_sha = result["logical_content_sha256"]
    file_sha = result["file_sha256"]
    row_count = result["row_count"]
    source_row_count = result["source_row_count"]
    file_bytes = result["file_bytes"]
    if (
        not _is_sha256_hex(logical_sha)
        or not _is_sha256_hex(file_sha)
        or type(row_count) is not int
        or type(source_row_count) is not int
        or type(file_bytes) is not int
        or row_count != len(dataset.rows)
        or source_row_count != len(dataset.rows)
        or file_bytes <= 0
    ):
        raise RustSnapshotError("Snapshot preparation returned invalid metadata.")
    if file_bytes > max_snapshot_bytes:
        raise RustSnapshotResourceError("Snapshot exceeds byte budget")

    parquet_path = _validate_single_file_dir(
        staging_dir, result["file_name"], expected_name="data.parquet"
    )
    actual_sha, actual_bytes = _hash_bounded_path(
        parquet_path, max_bytes=max_snapshot_bytes, deadline=deadline
    )
    if (actual_sha, actual_bytes) != (file_sha, file_bytes):
        raise RustSnapshotError("Snapshot preparation staged file integrity mismatch.")

    _verify_staged_preparation(
        dataset,
        explicit_schema=schema,
        resolved_schema=resolved_schema,
        reported_logical_sha=logical_sha,
        parquet_path=parquet_path,
        file_bytes=actual_bytes,
        batch_rows=batch_rows,
        config=config,
        deadline=deadline,
    )

    return StagedNativeSnapshot(
        schema=resolved_schema,
        logical_content_sha256=logical_sha,
        row_count=row_count,
        source_row_count=source_row_count,
        parquet_path=parquet_path,
        file_sha256=actual_sha,
        file_bytes=actual_bytes,
    )


def rust_load_snapshot(
    *,
    schema: tuple[DatasetPhysicalField, ...],
    logical_content_sha256: str,
    total_rows: int,
    files: tuple[tuple[Path, str, int, int], ...],
    max_snapshot_bytes: int,
    batch_rows: int,
    output_dir: Path,
    config: RustSnapshotConfig,
) -> tuple[dict[str, Any], ...]:
    import pyarrow as pa

    from apps.dataviz_service.storage.snapshots import canonical_frames

    deadline = time.monotonic() + config.timeout_seconds
    if not isinstance(schema, tuple) or not schema or any(not isinstance(f, DatasetPhysicalField) for f in schema):
        raise RustSnapshotValidationError("Dataset manifest identity/schema/files required")
    if len(schema) > config.max_columns:
        raise RustSnapshotResourceError("Snapshot exceeds column budget.")
    if not _is_sha256_hex(logical_content_sha256):
        raise RustSnapshotValidationError("Invalid logical content digest.")
    if type(total_rows) is not int or total_rows < 0:
        raise RustSnapshotValidationError("Invalid total_rows.")
    if total_rows > config.max_rows:
        raise RustSnapshotResourceError("Snapshot exceeds row budget.")
    if not files:
        raise RustSnapshotValidationError("Dataset manifest identity/schema/files required")
    if type(max_snapshot_bytes) is not int or max_snapshot_bytes < 1:
        raise ValueError("Snapshot byte budget must be positive.")
    if type(batch_rows) is not int or batch_rows < 1:
        raise ValueError("Snapshot batch_rows must be positive.")
    if output_dir.is_symlink() or not output_dir.is_dir() or any(output_dir.iterdir()):
        raise RustSnapshotError("Snapshot load requires a fresh empty staging directory.")

    total_bytes = 0
    sum_rows = 0
    request_files: list[dict[str, Any]] = []
    for path, file_sha, file_bytes, file_rows in files:
        if path.is_symlink() or not path.is_file():
            raise RustSnapshotError("Snapshot load input file is invalid.")
        if (
            not _is_sha256_hex(file_sha)
            or type(file_bytes) is not int
            or file_bytes <= 0
            or type(file_rows) is not int
            or file_rows < 0
        ):
            raise RustSnapshotValidationError("Invalid dataset file reference")
        total_bytes += file_bytes
        if total_bytes > max_snapshot_bytes:
            raise RustSnapshotResourceError("Snapshot exceeds byte budget")
        sum_rows += file_rows
        request_files.append(
            {
                "path": str(path.resolve()),
                "sha256": file_sha,
                "bytes": file_bytes,
                "rows": file_rows,
            }
        )
    if sum_rows != total_rows:
        raise RustSnapshotValidationError("Dataset manifest row count mismatch")

    request = {
        "protocol": 1,
        "op": "load",
        "output_dir": str(output_dir.resolve()),
        "schema": [asdict(field) for field in schema],
        "logical_content_sha256": logical_content_sha256,
        "total_rows": total_rows,
        "files": request_files,
        "limits": {
            "max_input_bytes": config.max_input_bytes,
            "max_rows": config.max_rows,
            "max_columns": config.max_columns,
            "max_cell_bytes": config.max_cell_bytes,
            "max_nodes": config.max_nodes,
            "max_depth": config.max_depth,
            "max_memory_bytes": config.max_memory_bytes,
            "max_snapshot_bytes": max_snapshot_bytes,
            "max_output_bytes": config.max_output_bytes,
            "batch_rows": batch_rows,
            "deadline_ms": max(1, min(60_000, int(_remaining_timeout(deadline) * 1000))),
        },
    }
    payload = _serialize_request(request, max_input_bytes=config.max_input_bytes)
    effective_cfg = replace(
        config, timeout_seconds=min(config.timeout_seconds, _remaining_timeout(deadline))
    )
    result = _parse_response(_invoke(payload, effective_cfg))
    expected_keys = {
        "protocol",
        "status",
        "schema",
        "logical_content_sha256",
        "row_count",
        "ipc_name",
        "ipc_sha256",
        "ipc_bytes",
    }
    if set(result) != expected_keys:
        raise RustSnapshotError("Snapshot load returned an invalid response.")

    _decode_schema(
        result["schema"],
        expected_columns=tuple(field.name for field in schema),
        explicit_schema=schema,
    )
    row_count = result["row_count"]
    ipc_sha = result["ipc_sha256"]
    ipc_bytes = result["ipc_bytes"]
    if (
        result["logical_content_sha256"] != logical_content_sha256
        or type(row_count) is not int
        or row_count != total_rows
        or not _is_sha256_hex(ipc_sha)
        or type(ipc_bytes) is not int
        or ipc_bytes <= 0
        or ipc_bytes > config.max_memory_bytes
    ):
        raise RustSnapshotError("Snapshot load returned invalid metadata.")

    ipc_path = _validate_single_file_dir(
        output_dir, result["ipc_name"], expected_name="verified.ipc"
    )
    actual_sha, actual_bytes = _hash_bounded_path(
        ipc_path, max_bytes=config.max_memory_bytes, deadline=deadline
    )
    if (actual_sha, actual_bytes) != (ipc_sha, ipc_bytes):
        raise RustSnapshotError("Snapshot load staged IPC integrity mismatch.")

    rows: list[dict[str, Any]] = []
    decoded_mem = 0
    try:
        with pa.OSFile(str(ipc_path), "rb") as source, pa.ipc.open_stream(source) as reader:
            _verify_arrow_schema(
                reader.schema,
                schema,
                pa,
                message="Snapshot physical schema/count mismatch",
            )
            for batch in reader:
                _remaining_timeout(deadline)
                _verify_arrow_schema(
                    batch.schema,
                    schema,
                    pa,
                    message="Snapshot physical schema/count mismatch",
                )
                decoded_mem += batch.nbytes
                if decoded_mem > config.max_memory_bytes:
                    raise RustSnapshotResourceError("Decoded snapshot exceeds memory budget.")
                if len(rows) + batch.num_rows > total_rows:
                    raise RustSnapshotError("Snapshot logical content mismatch")
                _validate_batch_scalars_and_cells(
                    batch,
                    schema,
                    rows,
                    max_cell_bytes=config.max_cell_bytes,
                )
    except (RustSnapshotError, RustSnapshotResourceError, RustSnapshotValidationError):
        raise
    except Exception as exc:
        raise RustSnapshotError("Snapshot load IPC read failed.") from exc

    if len(rows) != total_rows:
        raise RustSnapshotError("Snapshot logical content mismatch")
    digest = hashlib.sha256()
    try:
        for idx, frame in enumerate(canonical_frames(schema, iter(rows))):
            if idx % 256 == 0:
                _remaining_timeout(deadline)
            digest.update(frame)
    except (TypeError, ValueError) as exc:
        raise RustSnapshotError("Snapshot logical content mismatch") from exc
    if digest.hexdigest() != logical_content_sha256:
        raise RustSnapshotError("Snapshot logical content mismatch")
    return tuple(rows)

