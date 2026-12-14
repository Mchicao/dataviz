
from __future__ import annotations

import threading
from collections.abc import Callable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from time import monotonic as _monotonic
from typing import TYPE_CHECKING, Any, ClassVar

from core.contracts.connector import (
    SCHEMA_VERSION,
    AuthKind,
    AuthSupport,
    ConnectorCapabilityContract,
    ExecutionMode,
    LimitsSupport,
    PushdownSupport,
    SchemaDiscoveryLevel,
)
from core.contracts.dataset import Dataset

if TYPE_CHECKING:
    import pyarrow as pa

STOP_REASONS: frozenset[str] = frozenset({"complete", "row_limit", "time_limit", "cancelled"})


class ConnectorError(Exception):
    pass


class PathSafetyError(ConnectorError):
    pass


class ConnectorCancelled(ConnectorError):
    pass


def _is_real_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


@dataclass(frozen=True)
class ConnectorLimits:

    max_rows: int | None = None
    max_seconds: float | None = None
    batch_size: int = 10_000

    def __post_init__(self) -> None:
        if self.max_rows is not None and (not _is_real_int(self.max_rows) or self.max_rows < 0):
            raise ValueError(f"max_rows must be a non-negative int, got {self.max_rows!r}")
        if self.max_seconds is not None:
            if isinstance(self.max_seconds, bool) or not isinstance(self.max_seconds, (int, float)):
                raise ValueError(f"max_seconds must be a number, got {self.max_seconds!r}")
            if self.max_seconds < 0:
                raise ValueError(f"max_seconds must be >= 0, got {self.max_seconds!r}")
        if not _is_real_int(self.batch_size) or self.batch_size < 1:
            raise ValueError(f"batch_size must be a positive int, got {self.batch_size!r}")


@dataclass(frozen=True)
class ConnectorCapabilities:

    kind: str
    requires_network: bool
    supports_pushdown: bool
    row_chunkable: bool
    description: str = ""

    def __post_init__(self) -> None:
        if not self.kind or not self.kind.strip():
            raise ValueError("ConnectorCapabilities.kind is required")
        if not self.description:
            object.__setattr__(self, "description", f"{self.kind} connector")

    @classmethod
    def from_contract(cls, contract: ConnectorCapabilityContract) -> ConnectorCapabilities:
        return cls(
            kind=contract.connector_id,
            requires_network=contract.requires_network,
            supports_pushdown=contract.pushdown.projection,
            row_chunkable=contract.streaming_row_chunkable,
            description=contract.description,
        )


@dataclass(frozen=True)
class MaterializedTable:

    dataset: Dataset
    batches: tuple[pa.RecordBatch, ...]
    rows_emitted: int
    stopped_reason: str
    elapsed_seconds: float
    capability_contract: ConnectorCapabilityContract

    @property
    def capabilities(self) -> ConnectorCapabilities:
        return ConnectorCapabilities.from_contract(self.capability_contract)


class CancelToken:

    __slots__ = ("_event",)

    def __init__(self) -> None:
        self._event = threading.Event()

    def cancel(self) -> None:
        self._event.set()

    def is_cancelled(self) -> bool:
        return self._event.is_set()


def _cancel_checker(cancel: CancelToken | Callable[[], bool] | None) -> Callable[[], bool]:
    if cancel is None:
        return lambda: False
    if isinstance(cancel, CancelToken):
        return cancel.is_cancelled
    if callable(cancel):
        return cancel
    raise TypeError(
        f"cancel must be a CancelToken, a callable, or None; got {type(cancel).__name__}"
    )


def resolve_within_sandbox(base_dir: Path | str, relative_path: str) -> Path:
    raw = "" if relative_path is None else str(relative_path)
    if not raw.strip():
        raise PathSafetyError("relative_path is empty")
    candidate_in = Path(relative_path)
    if candidate_in.is_absolute():
        raise PathSafetyError(f"absolute paths are forbidden: {relative_path!r}")
    if candidate_in.drive:
        raise PathSafetyError(f"drive letters are forbidden: {relative_path!r}")
    if candidate_in.as_posix().startswith("//"):
        raise PathSafetyError(f"UNC paths are forbidden: {relative_path!r}")

    base = Path(base_dir).resolve()
    candidate = (base / candidate_in).resolve()
    if candidate != base and base not in candidate.parents:
        raise PathSafetyError(f"path escapes the connector sandbox: {relative_path!r}")
    return candidate


@dataclass
class _Stop:

    reason: str = "complete"
    elapsed_seconds: float = 0.0
    schema: pa.Schema | None = None


def _finish(stop: _Stop, start: float) -> None:
    stop.elapsed_seconds = _monotonic() - start


def _iter_bounded(
    source: Iterator[pa.RecordBatch],
    limits: ConnectorLimits,
    cancel: CancelToken | Callable[[], bool] | None,
    stop: _Stop,
) -> Iterator[pa.RecordBatch]:
    start = _monotonic()
    cancelled = _cancel_checker(cancel)
    rows = 0
    for batch in source:
        if stop.schema is None:
            stop.schema = batch.schema
        if cancelled():
            stop.reason = "cancelled"
            _finish(stop, start)
            return
        if limits.max_seconds is not None and (_monotonic() - start) >= limits.max_seconds:
            stop.reason = "time_limit"
            _finish(stop, start)
            return
        if limits.max_rows is not None and rows >= limits.max_rows:
            stop.reason = "row_limit"
            _finish(stop, start)
            return
        out = batch
        if limits.max_rows is not None and rows + batch.num_rows > limits.max_rows:
            out = batch.slice(0, limits.max_rows - rows)
        yield out
        rows += out.num_rows
        if limits.max_rows is not None and rows >= limits.max_rows:
            stop.reason = "row_limit"
            _finish(stop, start)
            return
    stop.reason = "complete"
    _finish(stop, start)


def batches_to_dataset(
    name: str,
    batches: Sequence[pa.RecordBatch],
    *,
    schema: pa.Schema | None = None,
    columns: Sequence[str] | None = None,
) -> Dataset:
    if batches:
        import pyarrow as pa

        table = pa.Table.from_batches(list(batches), schema=schema)
        return Dataset.from_records(name, table.to_pylist(), columns=table.column_names)
    cols = tuple(columns) if columns is not None else ()
    if not cols:
        raise ConnectorError("cannot infer columns: source produced no batches and none were given")
    return Dataset.from_records(name, [], columns=cols)


class Connector:

    kind: ClassVar[str] = ""
    CAPABILITIES: ClassVar[ConnectorCapabilityContract]

    @property
    def capability_contract(self) -> ConnectorCapabilityContract:
        return self.CAPABILITIES

    @property
    def capabilities(self) -> ConnectorCapabilities:
        return ConnectorCapabilities.from_contract(self.CAPABILITIES)

    def _iter_source(self, columns: Sequence[str] | None) -> Iterator[pa.RecordBatch]:
        raise NotImplementedError

    def stream(
        self,
        *,
        limits: ConnectorLimits | None = None,
        cancel: CancelToken | Callable[[], bool] | None = None,
        columns: Sequence[str] | None = None,
    ) -> Iterator[pa.RecordBatch]:
        stop = _Stop()
        yield from _iter_bounded(
            self._iter_source(columns), limits or ConnectorLimits(), cancel, stop
        )

    def materialize(
        self,
        name: str,
        *,
        limits: ConnectorLimits | None = None,
        cancel: CancelToken | Callable[[], bool] | None = None,
        columns: Sequence[str] | None = None,
    ) -> MaterializedTable:
        stop = _Stop()
        bounded_limits = limits or ConnectorLimits()
        collected: list[pa.RecordBatch] = []
        for batch in _iter_bounded(self._iter_source(columns), bounded_limits, cancel, stop):
            collected.append(batch)

        if stop.schema is not None:
            schema = stop.schema
            cols: list[str] | None = list(schema.names)
        elif columns is not None:
            schema = None
            cols = list(columns)
        else:
            schema = None
            cols = None

        if cols is None and not collected:
            raise ConnectorError(
                "schema unknown: source produced no batches and no columns were provided"
            )

        dataset = batches_to_dataset(name, collected, schema=schema, columns=cols)
        rows_emitted = sum(b.num_rows for b in collected)
        return MaterializedTable(
            dataset=dataset,
            batches=tuple(collected),
            rows_emitted=rows_emitted,
            stopped_reason=stop.reason,
            elapsed_seconds=stop.elapsed_seconds,
            capability_contract=self.CAPABILITIES,
        )


class LocalCsvConnector(Connector):

    kind = "csv"
    CAPABILITIES: ClassVar[ConnectorCapabilityContract] = ConnectorCapabilityContract(
        schema_version=SCHEMA_VERSION,
        connector_id="csv",
        schema_discovery=SchemaDiscoveryLevel.FULL,
        supported_types=("string", "boolean", "integer", "float", "date", "datetime"),
        auth=AuthSupport(kinds=(AuthKind.NONE,)),
        pushdown=PushdownSupport(projection=True, dialect="arrow"),
        streaming_row_chunkable=True,
        cancelable=True,
        limits=LimitsSupport(row_limit=True, time_limit=True, cost_limit=False),
        native_rls=False,
        execution_modes=(ExecutionMode.LIVE,),
        requires_network=False,
        description="Local CSV reader (pyarrow.csv); no network, no SQL engine.",
    )

    def __init__(self, base_dir: Path | str, relative_path: str) -> None:
        self._resolved = resolve_within_sandbox(base_dir, relative_path)
        self._source = str(self._resolved)

    def _iter_source(self, columns: Sequence[str] | None) -> Iterator[pa.RecordBatch]:
        import pyarrow.csv as pacsv

        convert_opts: pacsv.ConvertOptions | None = None
        if columns is not None:
            convert_opts = pacsv.ConvertOptions(include_columns=list(columns))
        kwargs: dict[str, Any] = {}
        if convert_opts is not None:
            kwargs["convert_options"] = convert_opts
        with pacsv.open_csv(self._source, **kwargs) as reader:
            yield from reader


class LocalParquetConnector(Connector):

    kind = "parquet"
    CAPABILITIES: ClassVar[ConnectorCapabilityContract] = ConnectorCapabilityContract(
        schema_version=SCHEMA_VERSION,
        connector_id="parquet",
        schema_discovery=SchemaDiscoveryLevel.FULL,
        supported_types=(
            "string",
            "boolean",
            "integer",
            "float",
            "decimal",
            "date",
            "datetime",
            "binary",
        ),
        auth=AuthSupport(kinds=(AuthKind.NONE,)),
        pushdown=PushdownSupport(projection=True, dialect="arrow"),
        streaming_row_chunkable=True,
        cancelable=True,
        limits=LimitsSupport(row_limit=True, time_limit=True, cost_limit=False),
        native_rls=False,
        execution_modes=(ExecutionMode.LIVE,),
        requires_network=False,
        description="Local Parquet reader (pyarrow.parquet); no network, no SQL engine.",
    )

    def __init__(
        self, base_dir: Path | str, relative_path: str, *, batch_size: int = 10_000
    ) -> None:
        self._resolved = resolve_within_sandbox(base_dir, relative_path)
        if not _is_real_int(batch_size) or batch_size < 1:
            raise ValueError(f"batch_size must be a positive int, got {batch_size!r}")
        self._batch_size = batch_size

    def _iter_source(self, columns: Sequence[str] | None) -> Iterator[pa.RecordBatch]:
        import pyarrow.parquet as pq

        parquet_file = pq.ParquetFile(self._resolved)
        cols = list(columns) if columns is not None else None
        yield from parquet_file.iter_batches(batch_size=self._batch_size, columns=cols)


CSV_CAPABILITY_CONTRACT = LocalCsvConnector.CAPABILITIES
PARQUET_CAPABILITY_CONTRACT = LocalParquetConnector.CAPABILITIES

__all__ = [
    "CSV_CAPABILITY_CONTRACT",
    "CancelToken",
    "Connector",
    "ConnectorCapabilities",
    "ConnectorCapabilityContract",
    "ConnectorError",
    "ConnectorLimits",
    "LocalCsvConnector",
    "LocalParquetConnector",
    "PARQUET_CAPABILITY_CONTRACT",
    "MaterializedTable",
    "PathSafetyError",
    "STOP_REASONS",
    "batches_to_dataset",
    "resolve_within_sandbox",
]
