from __future__ import annotations

import hashlib
import json
import logging
import tempfile
import time
import weakref
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, overload

from core.contracts.dataset import Dataset
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode, walk_source_node
from core.importers.powerbi.rust_engine import RustImportFailed, run_bounded
from core.security.credential_safety import REDACTED

PROTOCOL = "dataviz.embedded-m.v1"
MAX_EXACT_INTEGER = 2**53
DEFAULT_MAX_EXPRESSION_BYTES = 4 * 1024 * 1024
DEFAULT_MAX_OUTPUT_BYTES = 64 * 1024 * 1024
_TMDL_TO_DECODER_TYPE = {"int64": "int64", "string": "text", "boolean": "logical"}
_DECODER_TYPES = frozenset({"any", "int64", "text", "logical"})
_DECODER_REJECTIONS = frozenset({"unsupported", "invalid", "budget"})

logger = logging.getLogger("core.materialize_powerbi")


class SourceUnavailable(Exception):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


class DecoderUnavailable(RuntimeError):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


@dataclass(frozen=True)
class DecodedTable:
    columns: tuple[str, ...]
    types: tuple[str, ...]
    rows: tuple[tuple[Any, ...], ...]


@dataclass(frozen=True)
class EmbeddedMDecoder:
    binary: Path
    sha256: str
    timeout_seconds: float = 30.0
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES
    max_expression_bytes: int = DEFAULT_MAX_EXPRESSION_BYTES

    @classmethod
    def from_path(
        cls,
        path: str | Path,
        *,
        timeout_seconds: float = 30.0,
        max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
        max_expression_bytes: int = DEFAULT_MAX_EXPRESSION_BYTES,
    ) -> EmbeddedMDecoder:
        binary = Path(path)
        if not binary.is_absolute() or not binary.is_file():
            raise ValueError("The embedded M decoder must be an existing absolute file path.")
        if timeout_seconds <= 0 or max_output_bytes <= 0 or max_expression_bytes <= 0:
            raise ValueError("Embedded M decoder limits must be positive.")
        return cls(
            binary=binary,
            sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
            timeout_seconds=timeout_seconds,
            max_output_bytes=max_output_bytes,
            max_expression_bytes=max_expression_bytes,
        )

    def decode(
        self, expression: str, *, timeout_seconds: float, max_output_bytes: int
    ) -> tuple[DecodedTable, int]:
        payload = expression.encode("utf-8")
        if len(payload) > self.max_expression_bytes:
            raise SourceUnavailable("m_budget")
        try:
            output = run_bounded(
                [str(self.binary)],
                timeout_seconds=min(self.timeout_seconds, timeout_seconds),
                max_output_bytes=min(self.max_output_bytes, max_output_bytes),
                input_bytes=payload,
            )
        except RustImportFailed as exc:
            if exc.code == "output_limit":
                raise SourceUnavailable("decoder_output_limit") from exc
            logger.error("powerbi_embedded_m_decoder_failed", extra={"code": exc.code})
            raise DecoderUnavailable(f"decoder_{exc.code}") from exc
        return parse_decoder_output(output), len(output)


@dataclass(frozen=True)
class HydrationLimits:
    max_rows: int = 50_000_000
    max_cells: int = 2_000_000_000
    max_decoder_calls: int = 256
    max_output_bytes: int = 4 * 1024 * 1024 * 1024
    max_seconds: float = 300.0

    def __post_init__(self) -> None:
        if min(self.max_rows, self.max_cells, self.max_decoder_calls, self.max_output_bytes) <= 0:
            raise ValueError("Hydration limits must be positive.")
        if self.max_seconds <= 0:
            raise ValueError("Hydration limits must be positive.")


class _TempDirLease:
    def __init__(self, directory: tempfile.TemporaryDirectory[str]) -> None:
        self._directory = directory
        self.path = Path(directory.name)
        self._finalizer = weakref.finalize(self, directory.cleanup)

    def close(self) -> None:
        self._finalizer()


class _ParquetRows(Sequence[dict[str, Any]]):
    def __init__(
        self,
        path: Path,
        columns: tuple[str, ...],
        row_count: int,
        lease: _TempDirLease | None = None,
    ) -> None:
        self._path = path
        self._columns = columns
        self._row_count = row_count
        self._lease = lease

    def __len__(self) -> int:
        return self._row_count

    def __bool__(self) -> bool:
        return self._row_count > 0

    def __iter__(self) -> Iterator[dict[str, Any]]:
        if self._row_count == 0:
            return
        import pyarrow.parquet as pq

        columns = self._columns
        with pq.ParquetFile(self._path) as parquet:
            for batch in parquet.iter_batches(batch_size=8192):
                col_lists = [col.to_pylist() for col in batch.columns]
                for values in zip(*col_lists, strict=True):
                    yield dict(zip(columns, values, strict=True))

    @overload
    def __getitem__(self, index: int) -> dict[str, Any]: ...

    @overload
    def __getitem__(self, index: slice) -> tuple[dict[str, Any], ...]: ...

    def __getitem__(self, index: int | slice) -> dict[str, Any] | tuple[dict[str, Any], ...]:
        if isinstance(index, slice):
            start, stop, step = index.indices(self._row_count)
            target = range(start, stop, step)
            if not target:
                return ()
            return self._slice_rows(target)
        if index < 0:
            index += self._row_count
        if index < 0 or index >= self._row_count:
            raise IndexError("Parquet row index out of range")
        return self._read_one(index)

    def _read_one(self, target: int) -> dict[str, Any]:
        import pyarrow.parquet as pq

        with pq.ParquetFile(self._path) as parquet:
            offset = 0
            for group_index in range(parquet.metadata.num_row_groups):
                group_rows = parquet.metadata.row_group(group_index).num_rows
                if target < offset + group_rows:
                    table = parquet.read_row_group(group_index)
                    local = target - offset
                    return {
                        name: table.column(col_index)[local].as_py()
                        for col_index, name in enumerate(self._columns)
                    }
                offset += group_rows
        raise IndexError("Parquet row index out of range")

    def _slice_rows(self, target: range) -> tuple[dict[str, Any], ...]:
        import pyarrow.parquet as pq

        low = min(target.start, target[-1])
        high = max(target.start, target[-1]) + 1
        needed: dict[int, dict[str, Any]] = {}
        with pq.ParquetFile(self._path) as parquet:
            offset = 0
            for group_index in range(parquet.metadata.num_row_groups):
                group_rows = parquet.metadata.row_group(group_index).num_rows
                end = offset + group_rows
                if end > low and offset < high:
                    table = parquet.read_row_group(group_index)
                    col_lists = [table.column(i).to_pylist() for i in range(len(self._columns))]
                    local_lo = max(0, low - offset)
                    local_hi = min(group_rows, high - offset)
                    for local in range(local_lo, local_hi):
                        global_index = offset + local
                        if global_index in target:
                            needed[global_index] = {
                                name: col_lists[i][local]
                                for i, name in enumerate(self._columns)
                            }
                offset = end
                if offset >= high:
                    break
        return tuple(needed[idx] for idx in target)

    def __eq__(self, other: object) -> bool:
        if other is self:
            return True
        if isinstance(other, _ParquetRows):
            if self._row_count != other._row_count or self._columns != other._columns:
                return False
            if self._path == other._path:
                return True
            return all(left == right for left, right in zip(self, other, strict=True))
        if isinstance(other, tuple):
            if self._row_count != len(other):
                return False
            return all(left == right for left, right in zip(self, other, strict=True))
        return NotImplemented

    def __repr__(self) -> str:
        return f"_ParquetRows(rows={self._row_count}, columns={len(self._columns)})"


@dataclass(frozen=True, eq=False)
class ParquetDataset(Dataset):
    parquet_path: Path = Path()
    row_count: int = 0
    file_sha256: str = ""
    file_bytes: int = 0
    column_types: tuple[str, ...] = ()
    whole_day_columns: frozenset[str] = frozenset()
    lease: _TempDirLease | None = None

    def __post_init__(self) -> None:
        if not self.name:
            raise ValueError("Dataset.name es obligatorio")
        if len(set(self.columns)) != len(self.columns):
            raise ValueError(f"columnas duplicadas en dataset {self.name!r}")
        if self.column_types and len(self.column_types) != len(self.columns):
            raise ValueError("ParquetDataset column_types length mismatch")
        if self.row_count < 0 or self.file_bytes < 0:
            raise ValueError("ParquetDataset counts must be non-negative")

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, Dataset):
            return NotImplemented
        return (self.name, self.columns, self.rows) == (other.name, other.columns, other.rows)

    def close(self) -> None:
        if self.lease is not None:
            self.lease.close()


@dataclass(frozen=True)
class SourceStatus:
    status: str
    reason: str | None = None
    rows: int | None = None
    partitions: int = 0

    def to_dict(self) -> dict[str, Any]:
        return {
            "status": self.status,
            "reason": self.reason,
            "rows": self.rows,
            "partitions": self.partitions,
        }


@dataclass(frozen=True)
class PowerBIHydration:
    datasets: dict[str, Dataset]
    sources: dict[str, SourceStatus]
    decoder_sha256: str | None


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate key")
    return result


def _reject_number(_value: str) -> Any:
    raise ValueError("non-integer number")


def _valid_cell(kind: str, value: Any) -> bool:
    if value is None:
        return True
    if type(value) is int:
        return kind in {"any", "int64"} and abs(value) <= MAX_EXACT_INTEGER
    if type(value) is str:
        return kind in {"any", "text"}
    if type(value) is bool:
        return kind in {"any", "logical"}
    return False


def parse_decoder_output(output: bytes) -> DecodedTable:
    try:
        envelope = json.loads(
            output,
            object_pairs_hook=_unique_object,
            parse_float=_reject_number,
            parse_constant=_reject_number,
        )
    except (ValueError, RecursionError) as exc:
        raise DecoderUnavailable("decoder_malformed_output") from exc
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise DecoderUnavailable("decoder_protocol")
    status = envelope.get("status")
    if isinstance(status, str) and status in _DECODER_REJECTIONS and set(envelope) == {
        "protocol",
        "status",
    }:
        raise SourceUnavailable(f"m_{status}")
    table = envelope.get("table")
    if (
        status != "ok"
        or set(envelope) != {"protocol", "status", "table"}
        or not isinstance(table, dict)
        or set(table) != {"columns", "types", "rows"}
    ):
        raise DecoderUnavailable("decoder_protocol")
    columns, types, rows = table["columns"], table["types"], table["rows"]
    if (
        not isinstance(columns, list)
        or not isinstance(types, list)
        or not isinstance(rows, list)
        or len(columns) != len(types)
        or not all(isinstance(name, str) and name for name in columns)
        or len(set(columns)) != len(columns)
        or not all(isinstance(kind, str) and kind in _DECODER_TYPES for kind in types)
    ):
        raise DecoderUnavailable("decoder_protocol")
    for row in rows:
        if (
            not isinstance(row, list)
            or len(row) != len(columns)
            or not all(_valid_cell(kind, value) for kind, value in zip(types, row, strict=True))
        ):
            raise DecoderUnavailable("decoder_protocol")
    return DecodedTable(tuple(columns), tuple(types), tuple(tuple(row) for row in rows))


def _tables(source_ast: SourceAST) -> Iterator[SourceNode]:
    for node in walk_source_node(source_ast.root):
        if node.origin_tag == "table" and node.kind is NodeKind.DATASOURCE:
            yield node


def _partition_expression(table: SourceNode, partition: SourceNode) -> str:
    attributes = partition.attributes
    if attributes.get("mode") != "import":
        raise SourceUnavailable("partition_mode_unsupported")
    if attributes.get("source_kind") != "m":
        raise SourceUnavailable("partition_source_unsupported")
    if attributes.get("table") != table.name:
        raise SourceUnavailable("partition_table_mismatch")
    expression = attributes.get("source_expression")
    if not isinstance(expression, str) or not expression.strip():
        raise SourceUnavailable("partition_expression_missing")
    if REDACTED in expression:
        raise SourceUnavailable("partition_expression_redacted")
    return expression


def _bind_dataset(table: SourceNode, decoded: DecodedTable) -> Dataset:
    position = {name: index for index, name in enumerate(decoded.columns)}
    calculated = {node.name.casefold() for node in table.children
                  if node.origin_tag == "calculated_column"}
    physical = {name.casefold() for name in decoded.columns}
    physical.update(node.name.casefold() for node in table.children if node.origin_tag == "column")
    if calculated & physical:
        raise SourceUnavailable("field_identity_conflict")
    bindings: list[tuple[str, str]] = []
    keys: list[str] = []
    for node in table.children:
        if node.origin_tag != "column" or node.kind is not NodeKind.FIELD:
            continue
        source_column = node.attributes.get("source_column")
        if not isinstance(source_column, str) or source_column not in position:
            raise SourceUnavailable("source_column_missing")
        expected = _TMDL_TO_DECODER_TYPE.get(str(node.attributes.get("tmdl_data_type", "")).lower())
        if expected is None:
            raise SourceUnavailable("column_type_unsupported")
        if decoded.types[position[source_column]] != expected:
            raise SourceUnavailable("column_type_mismatch")
        bindings.append((node.name, source_column))
        if node.attributes.get("is_key") is True:
            keys.append(source_column)
    if not bindings:
        raise SourceUnavailable("source_columns_undeclared")
    names = [name for name, _ in bindings]
    physical = [source for _, source in bindings]
    if len(set(physical)) != len(physical) or len(set(names)) != len(names):
        raise SourceUnavailable("field_identity_conflict")
    aliases = [(name, source) for name, source in bindings if name != source]
    if any(name in physical for name, _ in aliases):
        raise SourceUnavailable("field_identity_conflict")
    for key in keys:
        values = [row[position[key]] for row in decoded.rows]
        if None in values or len(set(values)) != len(values):
            raise SourceUnavailable("key_violation")
    columns = (*physical, *(name for name, _ in aliases))
    sources = (*physical, *(source for _, source in aliases))
    rows = tuple(
        {column: row[position[source]] for column, source in zip(columns, sources, strict=True)}
        for row in decoded.rows
    )
    return Dataset(name=table.name, columns=columns, rows=rows)


def _concatenate(parts: Sequence[DecodedTable]) -> DecodedTable:
    first = parts[0]
    if any(part.columns != first.columns or part.types != first.types for part in parts[1:]):
        raise SourceUnavailable("partition_schema_mismatch")
    return DecodedTable(
        first.columns, first.types, tuple(row for part in parts for row in part.rows)
    )


class _Accounting:
    def __init__(self, limits: HydrationLimits) -> None:
        self.limits = limits
        self.deadline = time.monotonic() + limits.max_seconds
        self.calls = 0
        self.output_bytes = 0
        self.rows = 0
        self.cells = 0

    def decode(self, decoder: EmbeddedMDecoder, expression: str) -> DecodedTable:
        remaining_seconds = self.deadline - time.monotonic()
        remaining_bytes = self.limits.max_output_bytes - self.output_bytes
        if remaining_seconds <= 0:
            raise DecoderUnavailable("hydration_deadline")
        if self.calls >= self.limits.max_decoder_calls or remaining_bytes <= 0:
            raise SourceUnavailable("hydration_budget")
        self.calls += 1
        try:
            decoded, size = decoder.decode(
                expression, timeout_seconds=remaining_seconds, max_output_bytes=remaining_bytes
            )
        except SourceUnavailable as exc:
            if exc.reason == "decoder_output_limit" and remaining_bytes < decoder.max_output_bytes:
                raise SourceUnavailable("hydration_budget") from exc
            raise
        self.output_bytes += size
        return decoded

    def admit(self, dataset: Dataset) -> None:
        rows = self.rows + len(dataset.rows)
        cells = self.cells + len(dataset.rows) * len(dataset.columns)
        if rows > self.limits.max_rows or cells > self.limits.max_cells:
            raise SourceUnavailable("hydration_budget")
        self.rows, self.cells = rows, cells


def hydrate_powerbi_datasets(
    source_ast: SourceAST,
    decoder: EmbeddedMDecoder | None,
    limits: HydrationLimits | None = None,
) -> PowerBIHydration:
    accounting = _Accounting(limits or HydrationLimits())
    datasets: dict[str, Dataset] = {}
    sources: dict[str, SourceStatus] = {}
    for table in _tables(source_ast):
        partitions = [child for child in table.children if child.origin_tag == "partition"]
        if not partitions or table.name in sources:
            if partitions:
                sources[table.name] = SourceStatus("data_unavailable", "table_identity_conflict")
                datasets.pop(table.name, None)
            continue
        if decoder is None:
            sources[table.name] = SourceStatus(
                "data_unavailable", "decoder_not_configured", partitions=len(partitions)
            )
            continue
        try:
            expressions = [_partition_expression(table, partition) for partition in partitions]
            decoded = _concatenate([accounting.decode(decoder, item) for item in expressions])
            dataset = _bind_dataset(table, decoded)
            accounting.admit(dataset)
        except SourceUnavailable as exc:
            sources[table.name] = SourceStatus(
                "data_unavailable", exc.reason, partitions=len(partitions)
            )
            continue
        datasets[table.name] = dataset
        sources[table.name] = SourceStatus(
            "materialized", rows=len(dataset.rows), partitions=len(partitions)
        )
    return PowerBIHydration(
        datasets=datasets,
        sources=sources,
        decoder_sha256=decoder.sha256 if decoder is not None else None,
    )


__all__ = [
    "PROTOCOL",
    "DecodedTable",
    "DecoderUnavailable",
    "EmbeddedMDecoder",
    "HydrationLimits",
    "ParquetDataset",
    "PowerBIHydration",
    "SourceStatus",
    "SourceUnavailable",
    "_ParquetRows",
    "_TempDirLease",
    "hydrate_powerbi_datasets",
    "parse_decoder_output",
]
