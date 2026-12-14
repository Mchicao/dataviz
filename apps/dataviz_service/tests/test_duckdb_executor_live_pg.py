
from __future__ import annotations

import json
import os
import platform
import uuid
from contextlib import contextmanager
from dataclasses import asdict
from datetime import UTC, datetime, timedelta
from pathlib import Path
from time import perf_counter

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.runtime.duckdb_executor import DuckDBLimits, DuckDBQueryExecutor
from apps.dataviz_service.runtime.errors import QueryInputTooLargeError
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import _publication_ir_payload, _serialize_datasets
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tests import test_maintenance_purge_postgres as maintenance_pg
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    RLSIntent,
    SemanticModel,
)

pytestmark = pytest.mark.skipif(
    not os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL"),
    reason="isolated priority134 PostgreSQL not enabled",
)
live_database = maintenance_pg.database
OUTPUT = Path(__file__).resolve().parents[3] / ".cache/test_runs/fase2_livepg"


def field(name):
    return Expression(kind="field_ref", name=name)


def aggregate():
    return QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="agg", name="sum", children=(field("amount"),)), alias="total")])


def restricted_model():
    return SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="restricted",
        entities=[Entity(name="orders", fields=[Field("id"), Field("clinic"), Field("amount")])],
        rls_intents=[RLSIntent(name="clinic", entity="orders", expression=Expression(
            kind="binary", op="eq", children=(field("clinic"),
                Expression(kind="literal", value="clinic-1"))))])


class ObservedCursor:

    def __init__(self, cursor, observed):
        self.cursor = cursor
        self.observed = observed

    def execute(self, statement, parameters=None):
        self.observed["sql"].append(str(statement))
        return self.cursor.execute(statement, parameters)

    def fetchone(self):
        row = self.cursor.fetchone()
        if row and isinstance(row.get("dataset"), dict):
            data = row["dataset"]
            self.observed["pg_dataset_rows"] += len(data.get("rows", []))
            self.observed["pg_dataset_json_bytes"] += len(
                json.dumps(data, ensure_ascii=False).encode("utf-8"))
        return row

    def __getattr__(self, name):
        return getattr(self.cursor, name)


@pytest.fixture
def live(live_database, monkeypatch, request):
    store, tenant, _, _ = live_database
    directory = OUTPUT / uuid.uuid4().hex
    directory.mkdir(parents=True)
    data = Dataset.from_records("orders", [
        {"id": n, "clinic": None if n % 7 == 0 else f"clinic-{n % 5}",
         "amount": (n * 37) % 10_000 - 1_000}
        for n in range(100_000)
    ])
    payload = version(1, 0)
    if getattr(request.node, "callspec", None) and request.node.callspec.params.get("case") == "rls":
        payload["semantic_model"] = restricted_model().to_dict()
        _, payload["checksum"] = _publication_ir_payload(
            payload["semantic_model"], payload["presentation_ir"], payload["interaction_ir"])
    with store.transaction(tenant) as cursor:
        cursor.execute("""UPDATE versions SET datasets=%s,semantic_model=%s,
            presentation_ir=%s,interaction_ir=%s,checksum=%s
            WHERE tenant_id=%s AND id='version'""", (
            Json(_serialize_datasets({"orders": data})), Json(payload["semantic_model"]),
            Json(payload["presentation_ir"]), Json(payload["interaction_ir"]),
            payload["checksum"], tenant))
        cursor.execute("SELECT jsonb_array_length(datasets->'orders'->'rows') AS n "
                       "FROM versions WHERE tenant_id=%s AND id='version'", (tenant,))
        assert cursor.fetchone()["n"] == len(data.rows)
    store._max_query_rows = 100_000
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=directory / "staging")
    duck = DuckDBQueryExecutor(
        limits=DuckDBLimits(deadline_seconds=60, max_result_rows=1000),
        work_dir=directory / "worker")
    observed = {}
    transaction = store.transaction

    @contextmanager
    def observe(tenant_id):
        with transaction(tenant_id) as cursor:
            yield ObservedCursor(cursor, observed)

    monkeypatch.setattr(store, "transaction", observe)
    download = backend.download_to

    def download_to(*args, **kwargs):
        moved = download(*args, **kwargs)
        observed["object_download_bytes"] += moved
        return moved

    monkeypatch.setattr(backend, "download_to", download_to)

    def run(query, principal=None):
        observed.clear()
        observed.update(sql=[], pg_dataset_rows=0, pg_dataset_json_bytes=0,
                        object_download_bytes=0)
        start = perf_counter()
        result = store.execute_query(tenant, "version", query, principal=principal)
        stats = {**observed, "sql": list(observed["sql"]), "wall_seconds": perf_counter() - start,
                 "result_json_bytes": len(json.dumps(asdict(result)).encode("utf-8"))}
        return result, stats

    observed.update(sql=[], pg_dataset_rows=0, pg_dataset_json_bytes=0,
                    object_download_bytes=0)
    return store, tenant, data, storage, duck, run, directory


def enable_snapshot(live):
    store, tenant, _, storage, duck, _, _ = live
    store._snapshot_storage = storage
    assert len(store.backfill_dataset_snapshots(tenant, "version")) == 64
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT manifest FROM dataset_snapshots WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchone()["manifest"]["total_rows"] == 100_000
    store._duckdb_executor = duck


def assert_no_pg_rows(stats, *, downloaded=True):
    assert stats["pg_dataset_rows"] == stats["pg_dataset_json_bytes"] == 0
    assert all("CROSS JOIN LATERAL" not in sql and "v.datasets" not in sql
               for sql in stats["sql"])
    assert (stats["object_download_bytes"] > 0) is downloaded


def unsupported_by_duckdb():
    concat = Expression(kind="binary", op="concat", children=(
        field("clinic"), Expression(kind="literal", value="-")))
    return QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="agg", name="count", children=(concat,)), alias="total")])


def test_pg_100k_aggregate_parity_and_measurement(live):
    store, _, data, _, _, run, directory = live
    query = aggregate()
    expected = QueryExecutor().execute(query, data)
    before, legacy = run(query)
    assert before == expected
    assert legacy["pg_dataset_rows"] == 100_000
    assert legacy["pg_dataset_json_bytes"] > 0
    enable_snapshot(live)
    after, cold = run(query)
    warm_result, warm = run(query)
    assert after == warm_result == expected
    assert_no_pg_rows(cold)
    assert_no_pg_rows(warm, downloaded=False)
    assert warm["result_json_bytes"] < 10_000
    store._duckdb_executor = None
    fallback, hydrated = run(query)
    assert fallback == expected
    assert_no_pg_rows(hydrated, downloaded=False)
    report = {"observed_at": datetime.now(UTC).isoformat(), "rows": len(data.rows),
              "platform": platform.platform(), "processor": platform.processor(),
              "conditions": "localhost PostgreSQL; in-memory object backend; sequential requests; "
              "wall time covers execute_query only; JSON bytes are re-encoded payload, not wire bytes; "
              "warm means second request on the cached DuckDB session; "
              "snapshot_python reuses the verified snapshot bytes cache",
              "legacy_pg": legacy, "duckdb_first": cold, "duckdb_repeat": warm,
              "snapshot_python": hydrated}
    path = directory / "measurements.json"
    path.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(f"LIVE-PG measurements: {path}")


@pytest.mark.parametrize("case", ["null_groups", "rls", "sorted", "python_fallback"])
def test_pg_query_parity_and_disabled_zero_drift(live, monkeypatch, case):
    store, tenant, data, storage, duck, run, _ = live
    model = None
    principal = None
    query = aggregate()
    if case == "null_groups":
        query = QuerySpec(from_datasource="orders", select=[
            SelectItem(field("clinic"), alias="clinic"), *query.select],
            group_by=[field("clinic")])
    elif case == "sorted":
        query = QuerySpec(from_datasource="orders", select=query.select,
                          sort_by=[SortKey(field("total"), direction="asc")])
    elif case == "python_fallback":
        query = unsupported_by_duckdb()
    else:
        model = restricted_model()
        principal = Principal(id="reader", tenant_id=tenant, issuer="local-test",
            audiences=frozenset({"dataviz"}), expires_at=datetime.now(UTC) + timedelta(hours=1))
    expected = QueryExecutor(model, principal=principal).execute(query, data)
    legacy, legacy_stats = run(query, principal)
    assert legacy == expected
    assert legacy_stats["pg_dataset_rows"] == 100_000
    enable_snapshot(live)
    calls = []
    load = storage.load

    def observe_load(*args, **kwargs):
        calls.append(True)
        return load(*args, **kwargs)

    monkeypatch.setattr(storage, "load", observe_load)
    result, stats = run(query, principal)
    assert result == expected
    if case == "python_fallback":
        assert calls == [True]
    else:
        assert calls == []
        assert_no_pg_rows(stats)
    if case == "null_groups":
        assert any(row["clinic"] is None for row in result.rows)
    if case == "rls":
        assert result.rows[0]["total"] == sum(
            row["amount"] for row in data.rows if row["clinic"] == "clinic-1")
        assert result != QueryExecutor().execute(query, data)
    store._duckdb_executor = None
    disabled, _ = run(query, principal)
    assert disabled == result
    assert len(calls) == (2 if case == "python_fallback" else 1)
    store._duckdb_executor = duck


def test_pg_snapshot_admission_precedes_legacy_row_cap(live):
    store, _, data, _, duck, run, _ = live
    store._max_query_rows = 100
    store._duckdb_executor = duck
    with pytest.raises(QueryInputTooLargeError, match="max_query_rows"):
        run(aggregate())
    enable_snapshot(live)
    result, stats = run(aggregate())
    assert result == QueryExecutor().execute(aggregate(), data)
    assert_no_pg_rows(stats)
    with pytest.raises(QueryInputTooLargeError, match="max_query_rows"):
        run(unsupported_by_duckdb())
    store._duckdb_executor = None
    with pytest.raises(QueryInputTooLargeError, match="max_query_rows"):
        run(aggregate())
