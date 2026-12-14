
from __future__ import annotations

import json as _json
import os
import stat
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, ClassVar

from apps.dataviz_service.runtime.connectors.local import (
    Connector,
    PathSafetyError,
    resolve_within_sandbox,
)
from core.connectors.rust_json import (
    PreparedJsonData,
    RustJsonConfig,
    RustJsonError,
    RustJsonValidationError,
    prepare_json_with_mode,
    redact_error_text,
)
from core.contracts.connector import (
    SCHEMA_VERSION,
    AuthKind,
    AuthSupport,
    CapabilitySupport,
    ConnectorCapabilityContract,
    ExecutionMode,
    LimitsSupport,
    SchemaDiscoveryLevel,
)

if TYPE_CHECKING:
    import pyarrow as pa

_DEFAULT_MAX_FILE_BYTES = 16 * 1024 * 1024

_INT64_MIN = -(2**63)
_INT64_MAX = 2**63 - 1


class JsonConnectorError(Exception):
    pass


@dataclass(frozen=True)
class JsonPayloadInfo:

    columns: tuple[str, ...]
    row_count: int

    def to_dict(self) -> dict[str, Any]:
        return {"columns": list(self.columns), "row_count": self.row_count}


class LocalJsonConnector(Connector):

    kind = "json"
    CAPABILITIES: ClassVar[ConnectorCapabilityContract] = ConnectorCapabilityContract(
        schema_version=SCHEMA_VERSION,
        connector_id="json",
        implementation=CapabilitySupport.SUPPORTED,
        schema_discovery=SchemaDiscoveryLevel.FULL,
        supported_types=("string", "boolean", "integer", "float"),
        auth=AuthSupport(kinds=(AuthKind.NONE,)),
        streaming_row_chunkable=True,
        cancelable=True,
        limits=LimitsSupport(row_limit=True, time_limit=True, cost_limit=False),
        native_rls=False,
        execution_modes=(ExecutionMode.LIVE,),
        requires_network=False,
        description=(
            "Local JSON array-of-objects reader: deterministic key order and typing, "
            "size-capped, sandboxed paths, no network access."
        ),
    )

    def __init__(
        self,
        base_dir: Path | str,
        relative_path: str,
        *,
        max_file_bytes: int = _DEFAULT_MAX_FILE_BYTES,
        batch_size: int = 10_000,
    ) -> None:
        if isinstance(max_file_bytes, bool) or not isinstance(max_file_bytes, int) or max_file_bytes <= 0:
            raise ValueError(f"max_file_bytes must be a positive int, got {max_file_bytes!r}")
        if isinstance(batch_size, bool) or not isinstance(batch_size, int) or batch_size < 1:
            raise ValueError(f"batch_size must be a positive int, got {batch_size!r}")
        self._batch_size = batch_size
        self._max_file_bytes = max_file_bytes
        self._base_dir = base_dir
        self._relative_path = relative_path
        try:
            self._resolved = resolve_within_sandbox(base_dir, relative_path)
        except PathSafetyError as error:
            raise JsonConnectorError(str(error)) from error
        ext = self._resolved.suffix.lower()
        if ext != ".json":
            raise JsonConnectorError(f"unsupported JSON extension {ext!r}; expected .json")
        if not self._resolved.is_file():
            raise JsonConnectorError(f"JSON file does not exist: {self._resolved.name}")
        size = self._resolved.stat().st_size
        if size > self._max_file_bytes:
            raise JsonConnectorError(
                f"JSON file size {size} bytes exceeds the configured maximum {self._max_file_bytes}"
            )
        self._file_size = size

    def _prepare(self, *, include_values: bool) -> PreparedJsonData:
        try:
            config = RustJsonConfig.from_environment()
        except ValueError as error:
            raise JsonConnectorError(redact_error_text(str(error))) from error
        read_limit = min(self._max_file_bytes, config.max_bytes) if config.mode == "rust" else self._max_file_bytes
        raw_bytes = _read_bounded_file_bytes(
            self._base_dir,
            self._relative_path,
            self._resolved,
            read_limit,
        )
        try:
            return prepare_json_with_mode(
                raw_bytes,
                include_values=include_values,
                python_oracle=_python_prepare_json,
                config=config,
            )
        except (RustJsonError, RustJsonValidationError) as error:
            raise JsonConnectorError(redact_error_text(str(error))) from error

    @property
    def payload_info(self) -> JsonPayloadInfo:
        prepared = self._prepare(include_values=False)
        return JsonPayloadInfo(columns=prepared.columns, row_count=prepared.row_count)

    def _iter_source(self, columns: Sequence[str] | None) -> Iterator[pa.RecordBatch]:
        import pyarrow as pa

        prepared = self._prepare(include_values=True)
        all_columns = prepared.columns
        chosen = list(columns) if columns is not None else list(all_columns)
        missing = [name for name in chosen if name not in all_columns]
        if missing:
            raise JsonConnectorError(f"requested columns not present in payload: {missing!r}")

        positions = {name: position for position, name in enumerate(all_columns)}
        chosen_positions = [positions[name] for name in chosen]
        chosen_types = [prepared.column_types[position] for position in chosen_positions]
        arrow_types = {
            "string": pa.string(),
            "boolean": pa.bool_(),
            "integer": pa.int64(),
            "float": pa.float64(),
        }

        for start in range(0, prepared.row_count, self._batch_size):
            end = min(start + self._batch_size, prepared.row_count)
            arrays: list[pa.Array] = []
            for position, neutral in zip(chosen_positions, chosen_types, strict=True):
                values = prepared.column_values[position][start:end]
                arrays.append(pa.array(values, type=arrow_types[neutral]))
            yield pa.RecordBatch.from_arrays(arrays, names=chosen)


def _read_bounded_file_bytes(
    base_dir: Path | str,
    relative_path: str,
    expected_resolved: Path,
    max_file_bytes: int,
) -> bytes:
    try:
        resolved = resolve_within_sandbox(base_dir, relative_path)
    except PathSafetyError as error:
        raise JsonConnectorError(str(error)) from error
    if resolved != expected_resolved:
        raise JsonConnectorError(f"JSON file path changed after initialization: {resolved.name}")
    raw_target = Path(base_dir).resolve() / Path(relative_path)
    if raw_target.is_symlink() or resolved.is_symlink():
        raise JsonConnectorError(f"JSON symlink path is forbidden: {resolved.name}")
    ext = resolved.suffix.lower()
    if ext != ".json":
        raise JsonConnectorError(f"unsupported JSON extension {ext!r}; expected .json")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
    try:
        fd = os.open(resolved, flags)
    except OSError as error:
        raise JsonConnectorError(f"JSON file cannot be opened: {resolved.name}") from error
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise JsonConnectorError(f"JSON file is not a regular file: {resolved.name}")
        if st.st_size > max_file_bytes:
            raise JsonConnectorError(
                f"JSON file size {st.st_size} bytes exceeds the configured maximum {max_file_bytes}"
            )
        chunks: list[bytes] = []
        total = 0
        with os.fdopen(fd, "rb") as handle:
            fd = -1
            while True:
                chunk = handle.read(min(65_536, max_file_bytes + 1 - total))
                if not chunk:
                    break
                total += len(chunk)
                if total > max_file_bytes:
                    raise JsonConnectorError(
                        f"JSON file size {total} bytes exceeds the configured maximum {max_file_bytes}"
                    )
                chunks.append(chunk)
        return b"".join(chunks)
    finally:
        if fd >= 0:
            os.close(fd)


def _load_records_bytes(raw_bytes: bytes) -> list[dict[str, Any]]:
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as error:
        raise JsonConnectorError(f"JSON file is not valid UTF-8: {error}") from error
    try:
        raw = _json.loads(text)
    except _json.JSONDecodeError as error:
        raise JsonConnectorError(f"invalid JSON: line {error.lineno} column {error.colno}: {error.msg}") from error
    if not isinstance(raw, list):
        raise JsonConnectorError("root JSON must be an array of objects")
    for index, item in enumerate(raw):
        if not isinstance(item, dict):
            raise JsonConnectorError(f"element {index} is not a JSON object ({type(item).__name__})")
    return raw


def _python_prepare_json(raw_bytes: bytes, include_values: bool) -> PreparedJsonData:
    records = _load_records_bytes(raw_bytes)
    columns, rows = _canonicalize(records)
    neutral_types = _columns_neutral_types(columns, rows)
    column_types = tuple(neutral_types[column] for column in columns)
    if not include_values:
        return PreparedJsonData(
            columns=columns,
            column_types=column_types,
            row_count=len(rows),
            column_values=(),
        )
    column_values = tuple(
        [_convert_scalar(row[position], neutral_types[column]) for row in rows]
        for position, column in enumerate(columns)
    )
    return PreparedJsonData(
        columns=columns,
        column_types=column_types,
        row_count=len(rows),
        column_values=column_values,
    )


def _load_records(path: Path) -> list[dict[str, Any]]:
    return _load_records_bytes(path.read_bytes())


def _canonicalize(records: list[dict[str, Any]]) -> tuple[tuple[str, ...], list[tuple[Any, ...]]]:
    columns: list[str] = []
    seen: set[str] = set()
    for record in records:
        for key in record.keys():
            if key not in seen:
                seen.add(key)
                columns.append(key)
    rows: list[tuple[Any, ...]] = []
    for record in records:
        rows.append(tuple(_canonical_scalar(record.get(column)) for column in columns))
    return tuple(columns), rows


def _canonical_scalar(value: Any) -> Any:
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, str):
        return value
    if isinstance(value, int):
        if _INT64_MIN <= value <= _INT64_MAX:
            return value
        return str(value)
    if isinstance(value, float):
        return value
    if isinstance(value, (dict, list)):
        return _json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return str(value)


def _columns_neutral_types(
    columns: tuple[str, ...], rows: list[tuple[Any, ...]]
) -> dict[str, str]:
    result: dict[str, str] = {}
    for position, column in enumerate(columns):
        result[column] = _column_neutral_type([row[position] for row in rows])
    return result


def _column_neutral_type(values: Sequence[Any]) -> str:
    non_null = [value for value in values if value is not None]
    if not non_null:
        return "string"
    if all(isinstance(value, bool) for value in non_null):
        return "boolean"
    if all(isinstance(value, int) for value in non_null):
        return "integer"
    if all(isinstance(value, (int, float)) for value in non_null):
        return "float"
    return "string"


def _convert_scalar(value: Any, neutral: str) -> Any:
    if value is None:
        return None
    if neutral == "string":
        if isinstance(value, str):
            return value
        if isinstance(value, bool):
            return "true" if value else "false"
        return str(value)
    if neutral == "boolean":
        return bool(value)
    if neutral == "integer":
        return int(value)
    if neutral == "float":
        return float(value)
    return value


JSON_CAPABILITY_CONTRACT = LocalJsonConnector.CAPABILITIES

__all__ = [
    "JSON_CAPABILITY_CONTRACT",
    "JsonConnectorError",
    "JsonPayloadInfo",
    "LocalJsonConnector",
]
