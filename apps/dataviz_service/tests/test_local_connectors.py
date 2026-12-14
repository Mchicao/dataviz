
from __future__ import annotations

import ast
import inspect
import time
from pathlib import Path
from typing import Any

import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from apps.dataviz_service.runtime.connectors import local as L
from apps.dataviz_service.runtime.connectors.local import (
    CancelToken,
    ConnectorCapabilities,
    ConnectorError,
    ConnectorLimits,
    LocalCsvConnector,
    LocalParquetConnector,
    MaterializedTable,
    PathSafetyError,
    batches_to_dataset,
    resolve_within_sandbox,
)
from core.contracts.dataset import Dataset

_FORBIDDEN_IMPORT_PREFIXES = (
    "psycopg2",
    "psycopg",
    "pyodbc",
    "sqlalchemy",
    "asyncpg",
    "pg8000",
    "pandas",
    "core.pbir_",
    "core.pbip_",
    "core.report_json_generator",
)

RECORDS: list[dict[str, Any]] = [
    {"Category": "Furniture", "Region": "North", "Sales": 100},
    {"Category": "Furniture", "Region": "South", "Sales": 250},
    {"Category": "Office", "Region": "North", "Sales": 80},
    {"Category": "Office", "Region": "East", "Sales": 120},
    {"Category": "Furniture", "Region": "North", "Sales": 200},
]


@pytest.fixture
def sandbox(tmp_path: Path) -> Path:
    (tmp_path / "sub").mkdir()
    return tmp_path


@pytest.fixture
def csv_path(sandbox: Path) -> Path:
    path = sandbox / "sub" / "orders.csv"
    path.write_text(
        "Category,Region,Sales\n"
        "Furniture,North,100\n"
        "Furniture,South,250\n"
        "Office,North,80\n"
        "Office,East,120\n"
        "Furniture,North,200\n",
        encoding="utf-8",
    )
    return path


@pytest.fixture
def parquet_path(sandbox: Path) -> Path:
    table = pa.Table.from_pylist(RECORDS)
    path = sandbox / "sub" / "orders.parquet"
    pq.write_table(table, path)
    return path


def _rel(sandbox: Path, target: Path) -> str:
    return target.relative_to(sandbox).as_posix()


@pytest.mark.parametrize("bad", [-1, True, 1.5, "3"])
def test_limits_reject_bad_max_rows(bad: Any) -> None:
    with pytest.raises(ValueError, match="max_rows"):
        ConnectorLimits(max_rows=bad)


@pytest.mark.parametrize("bad", [-0.1, True])
def test_limits_reject_bad_max_seconds(bad: Any) -> None:
    with pytest.raises(ValueError, match="max_seconds"):
        ConnectorLimits(max_seconds=bad)


@pytest.mark.parametrize("bad", [0, -1, True])
def test_limits_reject_bad_batch_size(bad: Any) -> None:
    with pytest.raises(ValueError, match="batch_size"):
        ConnectorLimits(batch_size=bad)


def test_limits_max_rows_zero_is_allowed() -> None:
    assert ConnectorLimits(max_rows=0).max_rows == 0


def test_capabilities_rejects_empty_kind() -> None:
    with pytest.raises(ValueError, match="kind"):
        ConnectorCapabilities(
            kind="", requires_network=False, supports_pushdown=True, row_chunkable=True
        )


def test_resolve_accepts_nested_relative(sandbox: Path, csv_path: Path) -> None:
    rel = _rel(sandbox, csv_path)
    resolved = resolve_within_sandbox(sandbox, rel)
    assert resolved.resolve() == csv_path.resolve()


@pytest.mark.parametrize(
    "bad_path",
    [
        "sub/../../etc/passwd",
        "../escape.csv",
    ],
)
def test_resolve_rejects_dotdot_escape(sandbox: Path, bad_path: str) -> None:
    with pytest.raises(PathSafetyError, match="escape"):
        resolve_within_sandbox(sandbox, bad_path)


@pytest.mark.parametrize(
    "bad_path",
    [
        "/etc/passwd",
        "C:/Windows/win.ini",
        "//host/share/file.csv",
    ],
)
def test_resolve_rejects_absolute_drive_unc(bad_path: str, sandbox: Path) -> None:
    with pytest.raises(PathSafetyError):
        resolve_within_sandbox(sandbox, bad_path)


def test_resolve_rejects_empty(sandbox: Path) -> None:
    with pytest.raises(PathSafetyError, match="empty"):
        resolve_within_sandbox(sandbox, "   ")


def test_csv_connector_rejects_unsafe_path_at_construction(sandbox: Path) -> None:
    with pytest.raises(PathSafetyError):
        LocalCsvConnector(sandbox, "../escape.csv")


def test_csv_stream_yields_arrow_recordbatches(sandbox: Path, csv_path: Path) -> None:
    conn = LocalCsvConnector(sandbox, _rel(sandbox, csv_path))
    batches = list(conn.stream())
    assert batches, "CSV produced no batches"
    assert all(isinstance(b, pa.RecordBatch) for b in batches)
    assert sum(b.num_rows for b in batches) == 5
    assert set(batches[0].column_names) == {"Category", "Region", "Sales"}


def test_csv_materialize_returns_dataset(sandbox: Path, csv_path: Path) -> None:
    conn = LocalCsvConnector(sandbox, _rel(sandbox, csv_path))
    result = conn.materialize("Orders")
    assert isinstance(result, MaterializedTable)
    assert result.stopped_reason == "complete"
    assert result.capabilities.kind == "csv"
    assert result.capabilities.requires_network is False
    assert result.rows_emitted == 5
    ds = result.dataset
    assert isinstance(ds, Dataset)
    assert ds.name == "Orders"
    assert tuple(ds.columns) == ("Category", "Region", "Sales")
    assert [r["Sales"] for r in ds.rows] == [100, 250, 80, 120, 200]


def test_csv_column_pushdown(sandbox: Path, csv_path: Path) -> None:
    conn = LocalCsvConnector(sandbox, _rel(sandbox, csv_path))
    result = conn.materialize("Orders", columns=["Sales", "Category"])
    assert tuple(result.dataset.columns) == ("Sales", "Category")
    assert len(result.dataset.rows) == 5


def test_parquet_stream_roundtrip(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path), batch_size=2)
    batches = list(conn.stream())
    assert [b.num_rows for b in batches] == [2, 2, 1]
    assert sum(b.num_rows for b in batches) == 5


def test_parquet_materialize_dataset(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders")
    assert result.rows_emitted == 5
    assert result.stopped_reason == "complete"
    assert tuple(result.dataset.columns) == ("Category", "Region", "Sales")
    assert [r["Region"] for r in result.dataset.rows] == [
        "North",
        "South",
        "North",
        "East",
        "North",
    ]


def test_parquet_column_pushdown(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders", columns=["Region"])
    assert tuple(result.dataset.columns) == ("Region",)


def test_parquet_rejects_bad_batch_size(sandbox: Path, parquet_path: Path) -> None:
    with pytest.raises(ValueError, match="batch_size"):
        LocalParquetConnector(sandbox, _rel(sandbox, parquet_path), batch_size=0)


def test_row_limit_slices_exactly(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path), batch_size=2)
    result = conn.materialize("Orders", limits=ConnectorLimits(max_rows=3))
    assert result.stopped_reason == "row_limit"
    assert result.rows_emitted == 3
    assert [b.num_rows for b in result.batches] == [2, 1]


def test_row_limit_zero_emits_no_rows(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders", limits=ConnectorLimits(max_rows=0))
    assert result.stopped_reason == "row_limit"
    assert result.rows_emitted == 0
    assert tuple(result.dataset.columns) == ("Category", "Region", "Sales")
    assert result.dataset.rows == ()


def test_row_limit_equal_to_total_is_complete(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders", limits=ConnectorLimits(max_rows=5))
    assert result.stopped_reason == "row_limit"
    assert result.rows_emitted == 5


def test_row_limit_above_total_is_complete(sandbox: Path, parquet_path: Path) -> None:
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders", limits=ConnectorLimits(max_rows=999))
    assert result.stopped_reason == "complete"
    assert result.rows_emitted == 5


def _make_batches(n_rows: int = 3, n_cols: int = 1) -> list[pa.RecordBatch]:
    schema = pa.schema([(f"c{i}", pa.int64()) for i in range(n_cols)])
    return [
        pa.RecordBatch.from_arrays([pa.array([r] * 1) for _ in range(n_cols)], schema=schema)
        for r in range(n_rows)
    ]


def test_time_limit_stops_before_yielding(monkeypatch: pytest.MonkeyPatch) -> None:
    ticks = iter([0.0, 100.0, 100.0, 100.0])

    def fake_monotonic() -> float:
        return next(ticks)

    monkeypatch.setattr(L, "_monotonic", fake_monotonic)

    stop = L._Stop()
    out = list(
        L._iter_bounded(iter(_make_batches(3)), ConnectorLimits(max_seconds=1.0), None, stop)
    )
    assert out == []
    assert stop.reason == "time_limit"
    assert stop.schema is not None


def test_time_limit_allows_when_under_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    ticks = iter([0.0, 0.4, 0.4, 0.4, 0.4, 0.4, 0.4, 0.4])

    def fake_monotonic() -> float:
        return next(ticks)

    monkeypatch.setattr(L, "_monotonic", fake_monotonic)

    stop = L._Stop()
    out = list(
        L._iter_bounded(iter(_make_batches(3)), ConnectorLimits(max_seconds=1.0), None, stop)
    )
    assert len(out) == 3
    assert stop.reason == "complete"


def test_elapsed_seconds_is_recorded(monkeypatch: pytest.MonkeyPatch) -> None:
    ticks = iter([10.0, 90.0])

    def fake_monotonic() -> float:
        return next(ticks)

    monkeypatch.setattr(L, "_monotonic", fake_monotonic)

    stop = L._Stop()
    list(L._iter_bounded(iter(_make_batches(1)), ConnectorLimits(), None, stop))
    assert stop.elapsed_seconds == 80.0


def test_cancel_before_stream_starts(sandbox: Path, parquet_path: Path) -> None:
    token = CancelToken()
    token.cancel()
    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders", cancel=token)
    assert result.stopped_reason == "cancelled"
    assert result.rows_emitted == 0


def test_cancel_mid_stream_via_callable() -> None:
    batches_seen = {"n": 0}

    def is_cancelled() -> bool:
        return batches_seen["n"] >= 2

    source = _counting_source(batches_seen, total=5)
    stop = L._Stop()
    out = list(L._iter_bounded(source, ConnectorLimits(), is_cancelled, stop))
    assert len(out) == 2
    assert stop.reason == "cancelled"


def _counting_source(state: dict[str, int], total: int) -> Any:
    for _ in range(total):
        yield _make_batches(1)[0]
        state["n"] += 1


def test_cancel_checker_rejects_unknown_type() -> None:
    with pytest.raises(TypeError, match="cancel"):
        L._cancel_checker(123)


def test_batches_to_dataset_with_batches() -> None:
    schema = pa.schema([("a", pa.int64())])
    batches = [pa.RecordBatch.from_arrays([pa.array([1, 2])], schema=schema)]
    ds = batches_to_dataset("T", batches)
    assert tuple(ds.columns) == ("a",)
    assert [r["a"] for r in ds.rows] == [1, 2]


def test_batches_to_dataset_empty_requires_columns() -> None:
    with pytest.raises(ConnectorError, match="columns"):
        batches_to_dataset("T", [])


def test_batches_to_dataset_empty_with_columns() -> None:
    ds = batches_to_dataset("T", [], columns=["a", "b"])
    assert tuple(ds.columns) == ("a", "b")
    assert ds.rows == ()


def test_materialized_dataset_is_executor_compatible(sandbox: Path, parquet_path: Path) -> None:
    from apps.dataviz_service.runtime.executor import QueryExecutor
    from core.contracts.query_ast import QuerySpec, SelectItem
    from core.contracts.semantic_ir import Expression

    category = Expression(kind="field_ref", name="Category")
    sales = Expression(kind="field_ref", name="Sales")

    conn = LocalParquetConnector(sandbox, _rel(sandbox, parquet_path))
    result = conn.materialize("Orders")
    out = QueryExecutor().execute(
        QuerySpec(
            from_datasource="Orders",
            select=[
                SelectItem(expression=category),
                SelectItem(
                    expression=Expression(kind="agg", name="sum", children=(sales,)),
                    alias="T",
                ),
            ],
            group_by=[category],
        ),
        result.dataset,
    )
    totals = dict(zip([r["Category"] for r in out.rows], [r["T"] for r in out.rows]))
    assert totals == {"Furniture": 550, "Office": 200}


def test_local_connectors_module_imports_no_db_driver() -> None:
    source = inspect.getsource(L)
    tree = ast.parse(source)
    imported: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imported.extend(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module:
            imported.append(node.module)
    for name in imported:
        assert not name.startswith(_FORBIDDEN_IMPORT_PREFIXES), (
            f"connectors.local imports forbidden module: {name!r}"
        )


def test_real_time_budget_does_not_trip_on_small_source(sandbox: Path, csv_path: Path) -> None:
    conn = LocalCsvConnector(sandbox, _rel(sandbox, csv_path))
    start = time.monotonic()
    result = conn.materialize("Orders", limits=ConnectorLimits(max_seconds=10.0))
    elapsed = time.monotonic() - start
    assert result.stopped_reason == "complete"
    assert elapsed < 10.0
