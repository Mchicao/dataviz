
from __future__ import annotations

import hashlib
import io
from dataclasses import replace
from datetime import UTC, date, datetime, time
from decimal import Decimal

import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    QueryResultTooLargeError,
    _convert,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression


@pytest.mark.parametrize("value", [
    None, False, True, 2**63 - 1, 2**53 + 1, "ñ😀", 1.25,
    Decimal("12345678901234567890.1200"), date(2026, 1, 2),
    datetime(2026, 1, 2, 3, 4, 5, 123456), datetime(2026, 1, 2, tzinfo=UTC),
    time(3, 4, 5, 123456),
    pd.Timestamp("2026-01-02T03:04:05.123456789"),
])
def test_result_scalar_preserves_value_type_and_identity(value):
    assert _convert(value) is value


@pytest.mark.parametrize("value", [
    b"binary", bytearray(b"binary"), memoryview(b"binary"), [1], {"nested": 1},
    (1,), object(), float("nan"), float("inf"), float("-inf"),
    Decimal("NaN"), Decimal("sNaN"), Decimal("Infinity"),
])
def test_result_rejects_unsupported_and_nonfinite_values(value):
    with pytest.raises(ValueError, match="scalar|finite"):
        _convert(value)


def _execute(tmp_path, records, expression, *, limit=None, result_cap=1000, payload=None):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "staging")
    prepared = storage.prepare("synthetic-tenant", "source", Dataset.from_records("source", records))
    manifest = prepared.manifest
    if payload is not None:
        digest = hashlib.sha256(payload).hexdigest()
        file = replace(manifest.files[0],
                       reference=f"tenants/synthetic-tenant/datasets/blobs/sha256/{digest[:2]}/{digest}.parquet",
                       sha256=digest, bytes=len(payload))
        assert backend.put_if_absent(file.reference, payload)
        manifest = replace(manifest, files=(file,))
    executor = DuckDBQueryExecutor(limits=DuckDBLimits(max_result_rows=result_cap),
                                  work_dir=tmp_path / "worker")
    return executor.execute_snapshot(
        tenant_id="synthetic-tenant", version_id="synthetic-version",
        query=QuerySpec(from_datasource="source", select=[SelectItem(expression, alias="result")],
                        limit=limit), model=None, principal=None, rls_roles=frozenset(),
        storage=storage, manifest=manifest, dataset_name="source")


def test_computed_float_overflow_rejects_complete_dataset(tmp_path):
    expression = Expression(kind="binary", op="mul", children=(
        Expression(kind="field_ref", name="value"),
        Expression(kind="literal", value=1e308),
    ))
    with pytest.raises(ValueError, match="finite"):
        _execute(tmp_path, [{"value": 1.0}, {"value": 1e308}], expression)


@pytest.mark.parametrize("value", [[1], {"nested": 1}, b"binary"])
def test_invalid_physical_result_rejects_complete_dataset(tmp_path, value):
    buffer = io.BytesIO()
    pq.write_table(pa.table({"value": [None, value]}), buffer)
    with pytest.raises(ValueError, match="scalar|finite"):
        _execute(tmp_path, [{"value": "valid"}, {"value": None}],
                 Expression(kind="field_ref", name="value"), payload=buffer.getvalue())


def test_nan_cannot_enter_a_snapshot_or_escape_from_a_tampered_float_column(tmp_path):
    from apps.dataviz_service.runtime.executor import QueryExecutor
    from apps.dataviz_service.server import JsonModelEncoder

    records = [{"value": None}, {"value": float("nan")}]
    field = Expression(kind="field_ref", name="value")
    query = QuerySpec("source", select=[SelectItem(field, "result")])
    reference = QueryExecutor().execute(query, Dataset.from_records("source", records))
    assert JsonModelEncoder.encode(reference.rows) == [{"result": None}, {"result": None}]
    with pytest.raises(ValueError, match="finite"):
        _execute(tmp_path, records, field)
    buffer = io.BytesIO()
    pq.write_table(pa.Table.from_pylist(records), buffer)
    with pytest.raises(ValueError, match="finite"):
        _execute(tmp_path, [{"value": None}, {"value": 1.0}], field, payload=buffer.getvalue())


def test_result_ceiling_rejects_before_limit_and_cell_conversion(tmp_path, monkeypatch):
    def unexpected_conversion(value):
        pytest.fail("overflowing result must fail before converting any cell")

    monkeypatch.setattr("apps.dataviz_service.runtime.duckdb_executor._convert", unexpected_conversion)
    with pytest.raises(QueryResultTooLargeError, match="max_result_rows"):
        _execute(tmp_path, [{"value": 1}, {"value": 2}],
                 Expression(kind="field_ref", name="value"), limit=2, result_cap=1)


def test_result_limit_does_not_truncate_aggregate_input(tmp_path):
    result = _execute(tmp_path, [{"value": value} for value in range(100)],
                      Expression(kind="agg", name="sum", children=(
                          Expression(kind="field_ref", name="value"),)), limit=1, result_cap=1)
    assert result.name == "source__result"
    assert result.columns == ("result",)
    assert result.rows == ({"result": 4950},)


@pytest.mark.parametrize("timestamp", [
    pd.Timestamp("2026-01-02T03:04:05.123456789"),
    pd.Timestamp("2026-01-02T03:04:05.123456789+00:00"),
])
def test_nanosecond_snapshot_keeps_adjacent_instants_through_grouping(tmp_path, timestamp):
    from apps.dataviz_service.runtime.executor import QueryExecutor
    from apps.dataviz_service.server import JsonModelEncoder

    storage = DatasetSnapshotStorage(InMemoryObjectBackend(),
                                     staging_directory=tmp_path / "staging")
    instants = [timestamp, timestamp + pd.Timedelta(1, unit="ns"), timestamp, None]
    prepared = storage.prepare("synthetic-tenant", "source", Dataset.from_records(
        "source", [{"value": value} for value in instants]))
    field = Expression(kind="field_ref", name="value")
    query = QuerySpec(from_datasource="source", select=[
        SelectItem(field, alias="result"),
        SelectItem(Expression(kind="agg", name="count", children=(field,)), "n"),
    ], group_by=[field])
    fallback = QueryExecutor().execute(query, storage.load(
        "synthetic-tenant", prepared.manifest, dataset_name="source",
        manifest_sha256=prepared.manifest_sha256))
    result = DuckDBQueryExecutor(work_dir=tmp_path / "worker").execute_snapshot(
        tenant_id="synthetic-tenant", version_id="synthetic-version", query=query,
        model=None, principal=None, rls_roles=frozenset(), storage=storage,
        manifest=prepared.manifest, dataset_name="source")
    assert result.rows == fallback.rows == (
        {"result": timestamp, "n": 2}, {"result": instants[1], "n": 1}, {"result": None, "n": 0})
    assert JsonModelEncoder.encode(result) == JsonModelEncoder.encode(fallback)
