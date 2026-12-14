
from __future__ import annotations

import datetime as _dt
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from functools import cached_property
from itertools import chain, islice
from pathlib import Path
from typing import TYPE_CHECKING, Any, ClassVar

from apps.dataviz_service.runtime.connectors.local import (
    Connector,
    PathSafetyError,
    resolve_within_sandbox,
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

_DEFAULT_MAX_FILE_BYTES = 64 * 1024 * 1024
_NULL_TYPE_LOOKAHEAD_ROWS = 2048

_ALLOWED_EXTENSIONS = {".xlsx", ".xltx"}
_REFUSED_EXTENSIONS = {
    ".xls": "legacy .xls (BIFF) is not supported; save the workbook as .xlsx",
    ".xlsm": "macro-enabled .xlsm workbooks are not ingested (no executable macros)",
    ".xltm": "macro-enabled .xltm templates are not ingested (no executable macros)",
}


class ExcelConnectorError(Exception):
    pass


@dataclass(frozen=True)
class ExcelSheetInfo:

    sheet_name: str
    columns: tuple[str, ...]

    def to_dict(self) -> dict[str, Any]:
        return {"sheet_name": self.sheet_name, "columns": list(self.columns)}


class LocalExcelConnector(Connector):

    kind = "excel"
    CAPABILITIES: ClassVar[ConnectorCapabilityContract] = ConnectorCapabilityContract(
        schema_version=SCHEMA_VERSION,
        connector_id="excel",
        implementation=CapabilitySupport.SUPPORTED,
        schema_discovery=SchemaDiscoveryLevel.FULL,
        supported_types=("string", "boolean", "integer", "float", "decimal", "date", "datetime"),
        auth=AuthSupport(kinds=(AuthKind.NONE,)),
        streaming_row_chunkable=True,
        cancelable=True,
        limits=LimitsSupport(row_limit=True, time_limit=True, cost_limit=False),
        native_rls=False,
        execution_modes=(ExecutionMode.LIVE,),
        requires_network=False,
        description=(
            "Local Excel reader (openpyxl read_only/data_only): no formula or macro "
            "execution, deterministic header schema, sandboxed paths."
        ),
    )

    def __init__(
        self,
        base_dir: Path | str,
        relative_path: str,
        *,
        sheet_name: str | None = None,
        max_file_bytes: int = _DEFAULT_MAX_FILE_BYTES,
        batch_size: int = 10_000,
    ) -> None:
        if isinstance(max_file_bytes, bool) or not isinstance(max_file_bytes, int) or max_file_bytes <= 0:
            raise ValueError(f"max_file_bytes must be a positive int, got {max_file_bytes!r}")
        if isinstance(batch_size, bool) or not isinstance(batch_size, int) or batch_size < 1:
            raise ValueError(f"batch_size must be a positive int, got {batch_size!r}")
        self._batch_size = batch_size
        self._max_file_bytes = max_file_bytes
        self._sheet_name = sheet_name
        try:
            self._resolved = resolve_within_sandbox(base_dir, relative_path)
        except PathSafetyError as error:
            raise ExcelConnectorError(str(error)) from error
        ext = self._resolved.suffix.lower()
        if ext in _REFUSED_EXTENSIONS:
            raise ExcelConnectorError(_REFUSED_EXTENSIONS[ext])
        if ext not in _ALLOWED_EXTENSIONS:
            raise ExcelConnectorError(f"unsupported workbook extension {ext!r}; expected .xlsx or .xltx")
        if not self._resolved.is_file():
            raise ExcelConnectorError(f"workbook does not exist: {self._resolved.name}")
        size = self._resolved.stat().st_size
        if size > self._max_file_bytes:
            raise ExcelConnectorError(
                f"workbook size {size} bytes exceeds the configured maximum {self._max_file_bytes}"
            )
        self._file_size = size

    @cached_property
    def sheet_info(self) -> ExcelSheetInfo:
        import openpyxl

        workbook = openpyxl.load_workbook(self._resolved, read_only=True, data_only=True)
        try:
            if self._sheet_name is not None:
                if self._sheet_name not in workbook.sheetnames:
                    raise ExcelConnectorError(
                        f"sheet {self._sheet_name!r} not found; available: {workbook.sheetnames!r}"
                    )
                worksheet = workbook[self._sheet_name]
            else:
                worksheet = workbook[workbook.sheetnames[0]]
            return ExcelSheetInfo(sheet_name=worksheet.title, columns=self._read_headers(worksheet))
        finally:
            workbook.close()

    @staticmethod
    def _normalize_headers(header_row: Any) -> tuple[str, ...]:
        if header_row is None:
            raise ExcelConnectorError("workbook sheet has no header row")
        columns: list[str] = []
        seen: set[str] = set()
        for index, cell in enumerate(header_row):
            if cell is None or (isinstance(cell, str) and not cell.strip()):
                raise ExcelConnectorError(f"empty header at column {index + 1}; headers are required")
            name = str(cell).strip()
            if name in seen:
                raise ExcelConnectorError(f"duplicated header {name!r}; column names must be unique")
            seen.add(name)
            columns.append(name)
        return tuple(columns)

    @classmethod
    def _read_headers(cls, worksheet: Any) -> tuple[str, ...]:
        return cls._normalize_headers(next(worksheet.iter_rows(values_only=True), None))

    def _iter_source(self, columns: Sequence[str] | None) -> Iterator[pa.RecordBatch]:
        headers = self.sheet_info.columns
        if columns is not None:
            requested = list(columns)
            missing = [name for name in requested if name not in headers]
            if missing:
                raise ExcelConnectorError(f"requested columns not present in sheet: {missing!r}")
            chosen = requested
        else:
            chosen = list(headers)

        import openpyxl
        import pyarrow as pa

        workbook = openpyxl.load_workbook(self._resolved, read_only=True, data_only=True)
        try:
            worksheet = workbook[self.sheet_info.sheet_name]
            rows_iter = worksheet.iter_rows(values_only=True)
            header = self._normalize_headers(next(rows_iter, None))
            index_of = {name: position for position, name in enumerate(header)}
            missing_live = [name for name in chosen if name not in index_of]
            if missing_live:
                raise ExcelConnectorError(f"requested columns not present in sheet: {missing_live!r}")
            positions = [index_of[name] for name in chosen]

            rows = (
                {
                    name: _normalize_cell(raw_row[position]) if position < len(raw_row) else None
                    for name, position in zip(chosen, positions, strict=True)
                }
                for raw_row in rows_iter
            )
            first = list(islice(rows, self._batch_size))
            if not first:
                return
            first_batch, schema = _batch_for(first, None)
            unresolved = {field.name for field in schema if pa.types.is_null(field.type)}
            text_fallback = set()
            if unresolved:
                lookahead = list(islice(rows, _NULL_TYPE_LOOKAHEAD_ROWS))
                inferred: dict[str, pa.DataType] = {}
                for name in unresolved:
                    try:
                        inferred_type = pa.array([row[name] for row in lookahead]).type
                    except (pa.ArrowInvalid, pa.ArrowTypeError, TypeError, ValueError, OverflowError):
                        inferred_type = pa.null()
                    if pa.types.is_null(inferred_type):
                        inferred_type = pa.string()
                        text_fallback.add(name)
                    inferred[name] = inferred_type
                schema = pa.schema(
                    pa.field(field.name, inferred.get(field.name, field.type)) for field in schema
                )
                rows = chain(first, lookahead, rows)
            else:
                yield first_batch

            while chunk := list(islice(rows, self._batch_size)):
                for name in text_fallback:
                    for row in chunk:
                        if row[name] is not None:
                            row[name] = str(row[name])
                yield _batch_for(chunk, schema)[0]
        finally:
            workbook.close()


def _normalize_cell(value: Any) -> Any:
    if isinstance(value, _dt.datetime):
        return value
    if isinstance(value, _dt.date):
        return _dt.datetime(value.year, value.month, value.day)
    return value


def _batch_for(rows: list[dict[str, Any]], schema: pa.Schema | None) -> tuple[pa.RecordBatch, pa.Schema]:
    import pyarrow as pa

    try:
        if schema is None:
            table = pa.Table.from_pylist(rows)
            schema = table.schema
        else:
            table = pa.Table.from_pylist(rows, schema=schema)
    except (pa.ArrowInvalid, pa.ArrowTypeError, TypeError, ValueError) as error:
        raise ExcelConnectorError(f"cannot cast sheet values to a stable schema: {error}") from error
    return table.to_batches(max_chunksize=len(rows))[0], schema

EXCEL_CAPABILITY_CONTRACT = LocalExcelConnector.CAPABILITIES

__all__ = [
    "EXCEL_CAPABILITY_CONTRACT",
    "ExcelConnectorError",
    "ExcelSheetInfo",
    "LocalExcelConnector",
]
