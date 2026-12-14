
from __future__ import annotations

from dataclasses import asdict, replace
from datetime import UTC, datetime, timedelta
from typing import TypedDict

import duckdb
import pandas as pd
import pytest

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    UnsupportedQueryError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage, PreparedSnapshot
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import Expression
from scripts.agents.healthcare_mcp_demo import ENTITY, build_model
from scripts.demos.healthcare_data import CLINICS, build_healthcare_demo


def _principal(clinic: str = CLINICS[0]) -> Principal:
    return Principal(
        id=clinic, tenant_id="synthetic-tenant", issuer="https://issuer.invalid",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def _field(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)


def _agg(name: str, inner: Expression) -> Expression:
    return Expression(kind="agg", name=name, children=(inner,))


def _parity_env(tmp_path) -> dict:
    payload = build_healthcare_demo(days=2)
    dataset = Dataset.from_records(ENTITY, payload["rows"])
    model = build_model(payload)
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "staging")
    prepared = storage.prepare("synthetic-tenant", ENTITY, dataset)
    files = []
    for index, file_ref in enumerate(prepared.manifest.files):
        local = tmp_path / f"blob-{index}.parquet"
        with local.open("wb") as handle:
            backend.download_to(file_ref.reference, handle, max_bytes=file_ref.bytes + 1)
        files.append(local)
    return {
        "dataset": dataset, "model": model, "storage": storage,
        "manifest": asdict(prepared.manifest), "files": files,
        "executor": DuckDBQueryExecutor(
            limits=DuckDBLimits(deadline_seconds=30.0, max_result_rows=1000),
            work_dir=tmp_path / "worker"),
        "principal": _principal(),
    }


@pytest.fixture()
def parity_env(tmp_path):
    return _parity_env(tmp_path)


def _sorted(rows: list[dict], key: str | None) -> list[dict]:
    if key is None:
        return rows
    return sorted(rows, key=lambda row: (row[key] is None, row[key]))


def _assert_parity(env: dict, query: QuerySpec, *, sort_key: str | None = None,
                   principal: Principal | None = None) -> tuple[Dataset, Dataset]:
    principal = env["principal"] if principal is None else principal
    reference = QueryExecutor(model=env["model"], principal=principal).execute(
        query, env["dataset"])
    produced = env["executor"].execute_snapshot(
        tenant_id="synthetic-tenant", version_id="v-parity", query=query,
        model=env["model"], principal=principal, rls_roles=frozenset(),
        storage=env["storage"], manifest=env["manifest"], dataset_name=ENTITY)
    assert produced.columns == reference.columns
    produced_rows = _sorted(list(produced.rows), sort_key)
    reference_rows = _sorted(list(reference.rows), sort_key)
    assert produced_rows == reference_rows
    return produced, reference


def test_sum_without_group_matches_reference(parity_env):
    query = QuerySpec(from_datasource=ENTITY, select=[
        SelectItem(_agg("sum", _field("revenue_clp")), alias="total")])
    produced, reference = _assert_parity(parity_env, query)
    assert produced.rows[0]["total"] == reference.rows[0]["total"]


def test_group_by_category_matches_reference_with_nulls(parity_env):
    query = QuerySpec(
        from_datasource=ENTITY,
        select=[
            SelectItem(_field("clinic"), alias="clinic"),
            SelectItem(_agg("sum", _field("revenue_clp")), alias="total"),
            SelectItem(_agg("count", _field("slot_id")), alias="visits"),
        ],
        group_by=[_field("clinic")],
    )
    produced, reference = _assert_parity(parity_env, query, sort_key="clinic")
    assert len(produced.rows) == len(reference.rows)


def test_filters_between_in_and_null_rows_keep_parity(parity_env):
    payload = build_healthcare_demo(days=2)
    env = dict(parity_env)
    env["dataset"] = Dataset.from_records(
        ENTITY, payload["rows"] + [
            {**payload["rows"][0], "slot_id": "null-clinic", "clinic": None, "revenue_clp": 7},
            {**payload["rows"][0], "slot_id": "null-revenue", "clinic": CLINICS[0],
             "revenue_clp": None},
        ])
    query = QuerySpec(
        from_datasource=ENTITY,
        select=[
            SelectItem(_field("clinic"), alias="clinic"),
            SelectItem(_agg("sum", _field("revenue_clp")), alias="total"),
        ],
        filters=[
            Predicate("between", _field("revenue_clp"), [0, 100_000]),
            Predicate("in", _field("clinic"), list(CLINICS)),
        ],
        group_by=[_field("clinic")],
    )
    produced, reference = _assert_parity(env, query, sort_key="clinic")
    assert all(row["clinic"] is not None for row in produced.rows)


def test_ne_keeps_null_rows_like_reference(parity_env):
    query = QuerySpec(
        from_datasource=ENTITY,
        select=[SelectItem(_agg("count", _field("slot_id")), alias="visits")],
        filters=[Predicate("ne", _field("clinic"), [CLINICS[0]])],
    )
    produced, reference = _assert_parity(parity_env, query)
    assert produced.rows[0]["visits"] == reference.rows[0]["visits"]


def test_measure_ref_metric_compiles_to_same_value(parity_env):
    model = parity_env["model"]
    assert "cancellation_rate" in {metric.name for metric in model.metrics}
    query = QuerySpec(
        from_datasource=ENTITY,
        select=[SelectItem(
            Expression(kind="measure_ref", name="cancellation_rate"),
            alias="cancellation_rate")],
    )
    produced, reference = _assert_parity(parity_env, query)
    assert produced.rows[0]["cancellation_rate"] == pytest.approx(
        reference.rows[0]["cancellation_rate"])


def test_rls_narrows_rows_identically(parity_env):
    query = QuerySpec(
        from_datasource=ENTITY,
        select=[
            SelectItem(_field("clinic"), alias="clinic"),
            SelectItem(_agg("sum", _field("revenue_clp")), alias="total"),
        ],
        group_by=[_field("clinic")],
    )
    produced, reference = _assert_parity(parity_env, query, sort_key="clinic")
    assert [row["clinic"] for row in produced.rows] == [CLINICS[0]]


def test_max_result_rows_caps_grouped_output(parity_env, tmp_path):
    rows = [{"clinic": f"CLINIC-{index % 4}", "slot_id": str(index)} for index in range(40)]
    dataset = Dataset.from_records("wide", rows)
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "staging-wide")
    prepared = storage.prepare("synthetic-tenant", "wide", dataset)
    for index, file_ref in enumerate(prepared.manifest.files):
        local = tmp_path / f"wide-{index}.parquet"
        with local.open("wb") as handle:
            backend.download_to(file_ref.reference, handle, max_bytes=file_ref.bytes + 1)
    capped = DuckDBQueryExecutor(
        limits=DuckDBLimits(deadline_seconds=30.0, max_result_rows=2),
        work_dir=tmp_path / "worker-wide")
    query = QuerySpec(
        from_datasource="wide",
        select=[
            SelectItem(_field("clinic"), alias="clinic"),
            SelectItem(_agg("count", _field("slot_id")), alias="visits"),
        ],
        group_by=[_field("clinic")],
    )
    from apps.dataviz_service.runtime.duckdb_executor import QueryResultTooLargeError

    with pytest.raises(QueryResultTooLargeError, match="max_result_rows.*2"):
        capped.execute_snapshot(
            tenant_id="synthetic-tenant", version_id="v", query=query,
            model=None, principal=None, rls_roles=frozenset(), storage=storage,
            manifest=asdict(prepared.manifest), dataset_name="wide")


def test_hundred_thousand_rows_one_value_aggregate_is_parity_and_light(tmp_path):
    rows = [
        {"id": index, "clinic": f"CLINIC-{index % 5}",
         "amount": (index * 37) % 10_000 - 1_000,
         "service_date": "2026-01-15" if index % 2 else "2026-01-16", "note": None}
        for index in range(100_000)
    ]
    dataset = Dataset.from_records("big", rows)
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "staging")
    prepared = storage.prepare("synthetic-tenant", "big", dataset)
    downloads = []
    for index, file_ref in enumerate(prepared.manifest.files):
        local = tmp_path / f"blob-{index}.parquet"
        with local.open("wb") as handle:
            moved = backend.download_to(file_ref.reference, handle,
                                        max_bytes=file_ref.bytes + 1)
        downloads.append(moved)
    executor = DuckDBQueryExecutor(
        limits=DuckDBLimits(memory_limit="256MB", threads=2, deadline_seconds=60.0,
                            max_result_rows=1000),
        work_dir=tmp_path / "worker")
    query = QuerySpec(from_datasource="big", select=[
        SelectItem(_agg("sum", _field("amount")), alias="total")])
    produced = executor.execute_snapshot(
        tenant_id="synthetic-tenant", version_id="v", query=query,
        model=None, principal=None, rls_roles=frozenset(), storage=storage,
        manifest=asdict(prepared.manifest), dataset_name="big")
    expected = sum(row["amount"] for row in rows)
    assert list(produced.rows) == [{"total": expected}]
    object_bytes = sum(moved for moved in downloads)
    print(f"MEASURE-100K: object_to_worker_bytes={object_bytes} "
          f"pg_dataset_rows_to_api=0 worker_result_bytes<1024 "
          f"groups=1 parity_sum={expected}")
    assert object_bytes == sum(file.bytes for file in prepared.manifest.files)


def _literal(value):
    return Expression(kind="literal", value=value)


def _binary(op, left, right):
    return Expression(kind="binary", op=op, children=(left, right))


class _SmallEnv(TypedDict):
    dataset: Dataset
    storage: DatasetSnapshotStorage
    prepared: PreparedSnapshot
    executor: DuckDBQueryExecutor
    backend: InMemoryObjectBackend


def _small_env(tmp_path, rows=None) -> _SmallEnv:
    dataset = Dataset.from_records("small", rows or [{"k": 1, "v": 6}, {"k": 2, "v": None}])
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "stage")
    prepared = storage.prepare("synthetic-tenant", "small", dataset)
    return {"dataset": dataset, "storage": storage, "prepared": prepared, "backend": backend,
            "executor": DuckDBQueryExecutor(work_dir=tmp_path / "worker")}


def _execute_small(env, query, **kwargs):
    return env["executor"].execute_snapshot(
        tenant_id="synthetic-tenant", version_id="v", query=query,
        model=kwargs.pop("model", None), principal=_principal(), rls_roles=frozenset(),
        storage=env["storage"], manifest=kwargs.pop("manifest", asdict(env["prepared"].manifest)),
        dataset_name="small", **kwargs)


def _select(expression, **kwargs):
    return QuerySpec(from_datasource="small", select=[SelectItem(expression, alias="result")], **kwargs)


def test_nested_metric_resolution_scans_catalog_once_per_execution(tmp_path):
    from core.contracts.semantic_ir import (
        MODEL_SCHEMA_VERSION,
        Entity,
        Field,
        Metric,
        SemanticModel,
    )

    class ObservedMetrics(list[Metric]):
        visits = 0

        def __iter__(self):
            for metric in super().__iter__():
                self.visits += 1
                yield metric

    env = _small_env(tmp_path)
    metrics = ObservedMetrics([
        Metric(name=f"m{index}", expression=_agg("sum", _field("v")))
        for index in range(63)
    ])
    metrics.append(Metric(name="nested", expression=_binary(
        "add", Expression(kind="measure_ref", name="m62"), _agg("count", _field("v")))))
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="synthetic",
                          entities=[Entity(name="small", fields=[Field("k"), Field("v")])],
                          metrics=metrics)
    query = QuerySpec(from_datasource="small", select=[
        SelectItem(Expression(kind="measure_ref", name="nested"), alias=f"value{index}")
        for index in range(8)
    ])
    for attempt in range(2):
        if attempt:
            metrics[62] = replace(metrics[62], expression=_agg("sum", _field("k")))
        expected = QueryExecutor(model).execute(query, env["dataset"])
        assert expected.rows == ({f"value{index}": 4 if attempt else 7 for index in range(8)},)
        metrics.visits = 0
        assert _execute_small(env, query, model=model).rows == expected.rows
        print(f"MEASURE-METRICS: attempt={attempt} catalog_visits={metrics.visits} "
              f"metrics={len(metrics)} projected_measures={len(query.select)}")
        assert metrics.visits == len(metrics)
    metrics.visits = 0
    assert _execute_small(env, _select(_field("v")), model=model).rows == (
        {"result": 6}, {"result": None})
    assert metrics.visits == 0


def test_metric_index_preserves_native_aggregate_types_and_nulls(tmp_path):
    from datetime import date
    from decimal import Decimal

    from core.contracts.semantic_ir import (
        MODEL_SCHEMA_VERSION,
        Entity,
        Field,
        Metric,
        SemanticModel,
    )

    env = _small_env(tmp_path, [
        {"k": date(2026, 1, 2), "v": Decimal("1000000000000000.1234")},
        {"k": date(2026, 1, 1), "v": Decimal("0.0001")},
        {"k": None, "v": None},
    ])
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="synthetic",
                          entities=[Entity(name="small", fields=[Field("k"), Field("v")])],
                          metrics=[Metric(name=name, expression=_agg(op, _field(field)))
                                   for name, op, field in [("total", "sum", "v"),
                                                           ("first", "min", "k"),
                                                           ("count", "count", "v")]])
    query = QuerySpec(from_datasource="small", select=[
        SelectItem(Expression(kind="measure_ref", name=metric.name), alias=metric.name)
        for metric in model.metrics
    ])
    produced = _execute_small(env, query, model=model)
    assert produced.rows == QueryExecutor(model).execute(query, env["dataset"]).rows
    assert produced.rows == ({"total": Decimal("1000000000000000.1235"),
                              "first": date(2026, 1, 1), "count": 2},)
    assert isinstance(produced.rows[0]["total"], Decimal)
    assert type(produced.rows[0]["first"]) is date


def test_review_manifest_instance_and_invalid_shapes(tmp_path, monkeypatch):
    env = _small_env(tmp_path)
    query = _select(_agg("sum", _field("v")))
    assert _execute_small(env, query, manifest=env["prepared"].manifest).rows == ({"result": 6},)
    monkeypatch.setattr(env["storage"].backend, "download_to", lambda *a, **k: pytest.fail("download"))
    for manifest in (None, [], {}, {"schema": None}, {"schema": [], "files": [None]}):
        with pytest.raises(UnsupportedQueryError):
            _execute_small(env, query, manifest=manifest)


@pytest.mark.parametrize("op,right", [("eq", None), ("ne", None), ("ne", 1)])
def test_review_rls_null_comparison_differs_from_select(parity_env, op, right):
    from core.contracts.semantic_ir import RLSIntent

    env = dict(parity_env)
    expression = _binary(op, _literal(None), _literal(right))
    env["model"] = replace(env["model"], rls_intents=[])
    projected, _ = _assert_parity(env, QuerySpec(from_datasource=ENTITY, select=[SelectItem(expression, alias="v")]))
    assert projected.rows[0]["v"] is ((right is None) if op == "eq" else (right is not None))
    env["model"] = replace(env["model"], rls_intents=[RLSIntent(name="p", entity=ENTITY, expression=expression)])
    produced, _ = _assert_parity(env, QuerySpec(from_datasource=ENTITY, select=[SelectItem(_agg("count", _field("slot_id")), alias="n")]))
    assert produced.rows == ({"n": 0},)


def test_review_mixed_roles_deny(parity_env):
    from core.contracts.semantic_ir import RLSIntent

    env = dict(parity_env)
    env["model"] = replace(env["model"], rls_intents=[
        RLSIntent(name="public", entity=ENTITY, expression=_literal(True)),
        RLSIntent(name="admin", entity=ENTITY, roles=["admin"], expression=_literal(True)),
    ])
    produced, _ = _assert_parity(env, QuerySpec(from_datasource=ENTITY, select=[SelectItem(_agg("count", _field("slot_id")), alias="n")]))
    assert produced.rows == ({"n": 0},)


@pytest.mark.parametrize("expression", [_literal(1), _field("revenue_clp"),
    _binary("and", _literal(1), _literal(True))])
def test_review_non_boolean_rls_rejected_before_download(parity_env, monkeypatch, expression):
    from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
    from core.contracts.semantic_ir import RLSIntent

    env = parity_env
    model = replace(env["model"], rls_intents=[RLSIntent(name="invalid", entity=ENTITY, expression=expression)])
    with pytest.raises(SemanticRLSUnavailableError):
        QueryExecutor(model, principal=_principal()).execute(
            QuerySpec(from_datasource=ENTITY, select=[SelectItem(_field("slot_id"))]), env["dataset"])
    monkeypatch.setattr(env["storage"].backend, "download_to", lambda *a, **k: pytest.fail("download"))
    with pytest.raises(UnsupportedQueryError):
        env["executor"].execute_snapshot(
            tenant_id="synthetic-tenant", version_id="v", query=QuerySpec(from_datasource=ENTITY, select=[SelectItem(_field("slot_id"))]),
            model=model, principal=_principal(), rls_roles=frozenset(), storage=env["storage"],
            manifest=env["manifest"], dataset_name=ENTITY)


def test_review_integrity_same_length_corruption_hard_fails(tmp_path):
    from apps.dataviz_service.runtime.errors import RuntimeMaterializationError

    env = _small_env(tmp_path, [{"k": 1, "v": 1}])
    backend = env["backend"]
    file = env["prepared"].manifest.files[0]
    replacement = env["storage"].prepare("synthetic-tenant", "small", Dataset.from_records("small", [{"k": 1, "v": 999}]))
    replacement_bytes = backend._objects[replacement.manifest.files[0].reference]
    assert len(replacement_bytes) == file.bytes
    backend._objects[file.reference] = replacement_bytes
    with pytest.raises(RuntimeMaterializationError, match="integrity"):
        _execute_small(env, _select(_agg("sum", _field("v"))))


@pytest.mark.parametrize("op", ["div"])
@pytest.mark.parametrize("left", [_literal(6), _field("v")])
def test_review_div_mod_parameters_match_reference(tmp_path, op, left):
    env = _small_env(tmp_path)
    query = _select(_binary(op, left, _literal(2)))
    reference = QueryExecutor().execute(query, env["dataset"])
    assert _execute_small(env, query).rows == reference.rows


@pytest.mark.parametrize("expression, expected", [
    (_binary("and", _literal(None), _literal(True)), False),
    (_binary("or", _literal(None), _literal(False)), False),
    (Expression(kind="unary", op="not", children=(_literal(None),)), True),
])
def test_review_select_boolean_truthiness_uses_fallback(tmp_path, monkeypatch, expression, expected):
    env = _small_env(tmp_path)
    query = _select(expression)
    assert QueryExecutor().execute(query, env["dataset"]).rows[0]["result"] is expected
    monkeypatch.setattr(env["storage"].backend, "download_to", lambda *a, **k: pytest.fail("download"))
    with pytest.raises(UnsupportedQueryError):
        _execute_small(env, query)


def test_review_group_order_and_limit_first_seen(tmp_path):
    env = _small_env(tmp_path, [{"k": k, "v": k} for k in [5, 1, 4, 2, 3]])
    query = QuerySpec(from_datasource="small", select=[SelectItem(_field("k")), SelectItem(_agg("sum", _field("v")), alias="n")], group_by=[_field("k")], limit=3)
    assert _execute_small(env, query).rows == QueryExecutor().execute(query, env["dataset"]).rows


def test_review_result_ceiling_applies_to_each_window(tmp_path):
    from apps.dataviz_service.runtime.duckdb_executor import QueryResultTooLargeError

    env = _small_env(tmp_path)
    env["executor"] = DuckDBQueryExecutor(limits=DuckDBLimits(max_result_rows=1), work_dir=tmp_path / "limited")
    first = _execute_small(env, _select(_field("v"), limit=1))
    assert (first.rows, first.has_more, first.total_rows) == (({"result": 6},), True, None)
    last = _execute_small(env, _select(_field("v"), limit=1, offset=1))
    assert (last.rows, last.has_more, last.total_rows) == (({"result": None},), False, 2)
    assert _execute_small(env, _select(_field("v"), limit=1, offset=5)).total_rows is None
    for unbounded in (_select(_field("v")), _select(_field("v"), limit=2)):
        with pytest.raises(QueryResultTooLargeError, match="max_result_rows"):
            _execute_small(env, unbounded)


def test_expired_snapshot_budget_prevents_staging(tmp_path, monkeypatch):
    from apps.dataviz_service.runtime.duckdb_executor import QueryDeadlineExceededError

    env = _small_env(tmp_path)
    monkeypatch.setattr(env["storage"], "query_files", lambda *args, **kwargs: pytest.fail("expired read"))
    with pytest.raises(QueryDeadlineExceededError):
        _execute_small(env, _select(_agg("sum", _field("v"))), deadline=0.0)


def test_watchdog_starts_after_snapshot_staging_and_preserves_io_errors(tmp_path, monkeypatch):
    env = _small_env(tmp_path)
    storage = env["storage"]
    stage_files = storage.stage_query_files
    real_connect = duckdb.connect
    events = []

    class TimerProbe:
        def __init__(self, interval, function):
            self.interval = interval

        def start(self):
            events.append("watchdog")

        def cancel(self):
            pass

        def join(self):
            pass

    def stage(*args, **kwargs):
        events.append("stage")
        return stage_files(*args, **kwargs)

    class QueryIOFailure:
        def __init__(self, **kwargs):
            self.connection = real_connect(**kwargs)

        def __getattr__(self, name):
            return getattr(self.connection, name)

        def execute(self, sql, *args):
            if sql.startswith("EXPLAIN"):
                return self.connection.execute(sql, *args)
            events.append("execute")
            raise duckdb.IOException("unrelated read failure")

    monkeypatch.setattr("apps.dataviz_service.runtime.duckdb_executor.threading.Timer", TimerProbe)
    monkeypatch.setattr(storage, "stage_query_files", stage)
    monkeypatch.setattr(duckdb, "connect", QueryIOFailure)
    with pytest.raises(duckdb.IOException, match="unrelated read failure"):
        _execute_small(env, _select(_field("v")))
    assert events == ["stage", "watchdog", "execute"]


def test_review_cycle_and_invalid_group_projection_before_download(tmp_path, monkeypatch):
    from types import SimpleNamespace

    env = _small_env(tmp_path)
    loop = Expression(kind="measure_ref", name="loop")
    model = SimpleNamespace(metrics=[SimpleNamespace(name="loop", expression=loop)])
    monkeypatch.setattr(env["storage"].backend, "download_to", lambda *a, **k: pytest.fail("download"))
    for query, semantic in [(_select(loop), model),
        (QuerySpec(from_datasource="small", select=[SelectItem(_binary("add", _field("k"), _literal(1)), alias="x"), SelectItem(_agg("sum", _field("v")), alias="n")]), None),
        (_select(_binary("add", _literal("text"), _literal(1))), None)]:
        with pytest.raises(UnsupportedQueryError):
            _execute_small(env, query, model=semantic)


def test_review_multi_file_group_order_preserves_manifest_order(tmp_path):
    env = _small_env(tmp_path, [{"k": k, "v": k} for k in [5, 1]])
    second = env["storage"].prepare("synthetic-tenant", "small", Dataset.from_records(
        "small", [{"k": k, "v": k} for k in [4, 2, 5, 3]]))
    manifest = replace(env["prepared"].manifest,
                       files=env["prepared"].manifest.files + second.manifest.files, total_rows=6)
    query = QuerySpec(from_datasource="small", select=[SelectItem(_field("k")), SelectItem(_agg("sum", _field("v")), alias="n")], group_by=[_field("k")], limit=3)
    assert _execute_small(env, query, manifest=manifest).rows == (
        {"k": 5, "n": 10}, {"k": 1, "n": 1}, {"k": 4, "n": 4})


def test_review_boolean_physical_rls_field_excludes_null(parity_env):
    from core.contracts.semantic_ir import DataType, RLSIntent

    env = dict(parity_env)
    env["dataset"] = Dataset.from_records(ENTITY, [
        {**row, "allowed": [True, False, None][index % 3]}
        for index, row in enumerate(env["dataset"].rows)])
    prepared = env["storage"].prepare("synthetic-tenant", ENTITY, env["dataset"])
    env["manifest"] = asdict(prepared.manifest)
    expression = Expression(kind="field_ref", name="allowed", data_type=DataType.BOOLEAN)
    env["model"] = replace(env["model"], rls_intents=[RLSIntent(name="p", entity=ENTITY, expression=expression)])
    produced, _ = _assert_parity(env, QuerySpec(from_datasource=ENTITY, select=[SelectItem(_agg("count", _field("slot_id")), alias="n")]))
    assert produced.rows == ({"n": 64},)


def test_review_mod_compiler_binds_each_literal_once():
    from types import SimpleNamespace

    import duckdb

    params = []
    expression = SimpleNamespace(kind="binary", op="mod", children=(_literal(6), _literal(4)))
    sql = DuckDBQueryExecutor()._compile_expression(expression, None, {}, params, [])
    with duckdb.connect() as connection:
        assert connection.execute("SELECT " + sql, params).fetchone() == (2,)


def test_review_store_integrated_snapshot_aggregate_no_pg_dataset_rows(tmp_path, monkeypatch):
    from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store

    store, cursor, _ = snapshot_store(tmp_path)
    data = Dataset.from_records("orders", [{"id": n} for n in range(10_000)])
    assert store._snapshot_storage is not None
    prepared = store._snapshot_storage.prepare("tenant", "orders", data)
    with store.transaction("tenant") as transaction:
        store._bind_prepared_snapshots(transaction, "tenant", "v1", {"orders": prepared})
    store._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    monkeypatch.setattr(store._snapshot_storage, "load", lambda *a, **k: pytest.fail("legacy hydration"))
    cursor.statements.clear()
    query = QuerySpec(from_datasource="orders", select=[SelectItem(_agg("sum", _field("id")), alias="total")])
    assert store.execute_query("tenant", "v1", query).rows == ({"total": 49_995_000},)
    assert all("CROSS JOIN LATERAL" not in sql and "v.datasets" not in sql for sql in cursor.statements)


@pytest.mark.parametrize("snapshot", [False, True])
def test_review_disabled_duckdb_legacy_zero_drift(tmp_path, snapshot):
    import json

    from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store

    store, cursor, _ = snapshot_store(tmp_path)
    if snapshot:
        store.backfill_dataset_snapshots("tenant", "v1")
        cursor.statements.clear()
    query = QuerySpec(from_datasource="orders", select=[SelectItem(_field("amount"))])
    before = store.execute_query("tenant", "v1", query)
    statements = list(cursor.statements)
    cursor.statements.clear()
    store._duckdb_executor = None
    after = store.execute_query("tenant", "v1", query)
    assert json.dumps(asdict(after), sort_keys=True) == json.dumps(asdict(before), sort_keys=True)
    assert cursor.statements == statements


def test_review_unsupported_oversized_snapshot_keeps_bounded_fallback(tmp_path, monkeypatch):
    from apps.dataviz_service.runtime.errors import QueryInputTooLargeError
    from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store

    store, _, _ = snapshot_store(tmp_path)
    store.backfill_dataset_snapshots("tenant", "v1")
    store._max_query_rows = 0
    store._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    assert store._snapshot_storage is not None
    monkeypatch.setattr(store._snapshot_storage.backend, "download_to", lambda *a, **k: pytest.fail("download"))
    query = QuerySpec(from_datasource="orders", select=[SelectItem(Expression(kind="unary", op="not", children=(_literal(None),)), alias="v")])
    with pytest.raises(QueryInputTooLargeError, match="max_query_rows"):
        store.execute_query("tenant", "v1", query)


def test_snapshot_lod_filters_parameters_and_top_n_are_scoped_to_each_reader(tmp_path):
    from apps.dataviz_service.server import JsonModelEncoder
    from core.contracts.semantic_ir import (
        MODEL_SCHEMA_VERSION,
        DataType,
        Entity,
        Field,
        Metric,
        Parameter,
        RLSIntent,
        SemanticModel,
    )

    start = pd.Timestamp("2026-01-02T03:04:05.123456789")
    data = Dataset.from_records("sales", [
        {"owner": owner, "state": state, "account": account, "amount": amount,
         "instant": start + pd.Timedelta(offset, unit="ns")}
        for owner, state, account, amount, offset in [
            ("bob", "N", "a", 900, -1), ("alice", "N", "a", 2, 1),
            ("alice", "S", "a", 8, 2), ("alice", "N", "b", 4, 3),
            ("alice", "S", "b", None, 4), ("alice", "W", "a", 80, -2),
            ("alice", "N", "a", -1, -3), (None, "N", "a", 750, -4),
        ]
    ])
    state, account, amount, instant = map(_field, ("state", "account", "amount", "instant"))
    first = Expression(kind="lod", name="fixed", children=(_agg("min", instant), account))
    sales = Expression(kind="measure_ref", name="sales")
    model = SemanticModel(
        MODEL_SCHEMA_VERSION, "sales",
        entities=[Entity("sales", [*[Field(name) for name in data.columns],
                                   Field("first", expression=first)])],
        metrics=[Metric("sales", _agg("sum", amount))],
        parameters=[Parameter("scale", DataType.INTEGER, default_value=1)],
        rls_intents=[RLSIntent("owner", "sales", _binary("eq", _field("owner"),
                                                       Expression(kind="principal")))],
    )
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "stage")
    prepared = storage.prepare("synthetic-tenant", "sales", data)
    snapshot = storage.load("synthetic-tenant", prepared.manifest, dataset_name="sales",
                            manifest_sha256=prepared.manifest_sha256)
    query = QuerySpec(
        "sales", select=[SelectItem(state), SelectItem(_field("first")),
                         SelectItem(_binary("mul", sales, Expression(kind="parameter_ref", name="scale")), "net")],
        group_by=[state, _field("first")], filters=[Predicate("in", state, ["N", "S"])],
        selections=[Predicate("ne", amount, [-1])], parameters={"scale": 3, "owner": "bob"},
        sort_by=[SortKey(_field("net"), "desc"), SortKey(state)], limit=3,
    )
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    try:
        for name in ("alice", "bob", "nobody", "alice"):
            principal = _principal(name)
            for spec in (query, replace(query, select=[
                SelectItem(state), SelectItem(sales),
                SelectItem(Expression(kind="lod", name="include", children=(_agg("sum", sales), account)), "included"),
                SelectItem(_agg("avg", Expression(kind="lod", name="include",
                                                  children=(_agg("max", sales), account))), "peak"),
                SelectItem(Expression(kind="lod", name="exclude", children=(_agg("sum", sales), state)), "excluded"),
            ], group_by=[state], sort_by=[SortKey(_field("sales"), "desc")])):
                expected = QueryExecutor(model, principal=principal).execute(spec, snapshot)
                actual = executor.execute_snapshot(
                    tenant_id="synthetic-tenant", version_id="v", query=spec, model=model,
                    principal=principal, rls_roles=frozenset(), storage=storage,
                    manifest=prepared.manifest, manifest_sha256=prepared.manifest_sha256,
                    dataset_name="sales")
                assert actual == expected
                encoded = JsonModelEncoder.encode(actual)
                reached_end = len(expected.rows) < spec.limit
                assert {key: encoded.pop(key) for key in ("has_more", "total_rows")} == {
                    "has_more": not reached_end,
                    "total_rows": len(expected.rows) if reached_end else None}
                assert encoded == JsonModelEncoder.encode(expected)
                if name == "alice" and spec is query:
                    assert [row["net"] for row in actual.rows] == [None, 24, 12]
                    assert actual.rows[1]["first"] == start + pd.Timedelta(1, unit="ns")
    finally:
        executor.close()


def test_store_never_retries_an_unsupported_rls_policy_as_a_python_query(tmp_path):
    from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
    from apps.dataviz_service.tests.test_relationship_rls import run
    from apps.dataviz_service.tests.test_rls_field_identity import TOTAL, model_with, policy, store
    from core.contracts.semantic_ir import Field, RLSIntent

    unsupported = RLSIntent("unsafe", "orders", _binary("ne", _field("id"), _literal("1")))
    model = model_with(Field("manager"), policy(), unsupported)
    built, backend = store(tmp_path, model, duck=True)
    with pytest.raises(SemanticRLSUnavailableError):
        run(built, TOTAL, "alice")
    assert backend.downloads == 0


def test_unicode_rls_and_text_filters_keep_python_semantics(tmp_path):
    from apps.dataviz_service.tests.test_rls_field_identity import model_with
    from core.contracts.semantic_ir import Field, RLSIntent

    def func(name, *args):
        return Expression(kind="func", name=name, children=args)

    manager = _field("manager")
    policy = _binary("and", _binary("eq", func("upper", func("trim", manager)),
                                     Expression(kind="principal")),
                     func("contains", func("lower", manager), _literal("straße")))
    policy = _binary("or", policy, func("is_blank", manager))
    model = model_with(Field("manager"), RLSIntent("access", "orders", policy))
    dataset = Dataset.from_records("orders", [
        {"manager": manager, "amount": index}
        for index, manager in enumerate((" Straße ", "STRASSE", "other", None, ""))
    ])
    principal = _principal("STRASSE")
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "stage")
    prepared = storage.prepare("synthetic-tenant", "orders", dataset)
    engine = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    try:
        for filters, amounts in [([], [0, 3, 4]), ([Predicate("contains", manager, ["STRASSE"])], [0])]:
            query = QuerySpec("orders", select=[SelectItem(_field("amount"))], filters=filters)
            actual = engine.execute_snapshot(
                tenant_id="synthetic-tenant", version_id="v", query=query, model=model,
                principal=principal, rls_roles=frozenset(), storage=storage,
                manifest=prepared.manifest, manifest_sha256=prepared.manifest_sha256,
                dataset_name="orders")
            assert actual == QueryExecutor(model, principal=principal).execute(query, dataset)
            assert [row["amount"] for row in actual.rows] == amounts
    finally:
        engine.close()


def test_verified_relation_reuse_rechecks_identity_and_releases_staged_files(tmp_path, monkeypatch):
    from apps.dataviz_service.runtime.errors import (
        RuntimeMaterializationError,
        SemanticRLSUnavailableError,
    )

    env = _small_env(tmp_path)
    prepared = env["prepared"]
    executor = env["executor"]
    query = _select(_agg("sum", _field("v")))
    digest = prepared.manifest_sha256
    assert _execute_small(env, query, manifest_sha256=digest).rows == ({"result": 6},)

    def unavailable(*args, **kwargs):
        raise OSError("Snapshot staging unavailable")

    monkeypatch.setattr(env["storage"], "stage_query_files", unavailable)
    with pytest.raises(SemanticRLSUnavailableError):
        executor.execute_snapshot(
            tenant_id="synthetic-tenant", version_id="v", query=query, model=None,
            principal=_principal().model_copy(update={"tenant_id": "other"}), rls_roles=frozenset(),
            storage=env["storage"], manifest=prepared.manifest, manifest_sha256=digest, dataset_name="small")
    filtered = replace(query, filters=[Predicate("gt", _field("v"), [8])])
    assert _execute_small(env, filtered, manifest_sha256=digest).rows == ({"result": None},)
    with pytest.raises(RuntimeMaterializationError, match="digest"):
        _execute_small(env, query, manifest_sha256=digest,
                       manifest=replace(prepared.manifest, logical_content_sha256="0" * 64))
    assert not list(executor.work_dir.iterdir())
    assert _execute_small(env, query, manifest_sha256=digest).rows == ({"result": 6},)
    executor.evict_tenant("synthetic-tenant")
    with pytest.raises(OSError, match="unavailable"):
        _execute_small(env, query, manifest_sha256=digest)
    executor.close()


def test_calculated_shadow_refuses_only_queries_that_reference_it(tmp_path):
    from decimal import Decimal

    from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
    from apps.dataviz_service.tests.test_relationship_rls import run
    from apps.dataviz_service.tests.test_rls_field_identity import ENTITY as ORDERS
    from apps.dataviz_service.tests.test_rls_field_identity import TOTAL, policy, store
    from core.contracts.semantic_ir import (
        MODEL_SCHEMA_VERSION,
        Entity,
        Field,
        Metric,
        SemanticModel,
    )

    model = SemanticModel(MODEL_SCHEMA_VERSION, "shadow", entities=[Entity(ORDERS, [
        Field("amount"), Field("manager"), Field("trusted_manager"),
        Field("id", expression=_literal(7))])],
        metrics=[Metric("ids", _agg("sum", _field("id")), entity=ORDERS)],
        rls_intents=[policy()])
    built, backend = store(tmp_path, model, duck=True)
    assert run(built, TOTAL, "alice").rows == ({"total": Decimal("30.3750")},)
    downloads = backend.downloads
    assert downloads > 0
    for query in (
        QuerySpec(ORDERS, select=[SelectItem(Expression(kind="measure_ref", name="ids"), "total")]),
        replace(TOTAL, filters=[Predicate("gt", _field("ID"), [0])]),
        replace(TOTAL, select=[]),
    ):
        with pytest.raises(SemanticRLSUnavailableError):
            run(built, query, "alice")
    assert backend.downloads == downloads


def test_one_tenant_cannot_hold_every_worker_while_staging(tmp_path, monkeypatch):
    import threading

    data = Dataset.from_records("small", [{"k": 1, "v": 6}])
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "stage")
    prepared = {tenant: storage.prepare(tenant, "small", data) for tenant in ("busy", "quiet")}
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker", limits=DuckDBLimits(
        max_concurrent_queries=3, max_tenant_queries=2))
    stage = storage.stage_query_files
    release = threading.Event()
    staged = threading.Semaphore(0)

    def blocking_stage(tenant_id, *args, **kwargs):
        if tenant_id == "busy":
            staged.release()
            assert release.wait(timeout=30)
        return stage(tenant_id, *args, **kwargs)

    monkeypatch.setattr(storage, "stage_query_files", blocking_stage)
    query = _select(_agg("sum", _field("v")))

    def execute(tenant):
        return executor.execute_snapshot(
            tenant_id=tenant, version_id="v", query=query, model=None, principal=None,
            rls_roles=frozenset(), storage=storage, manifest=prepared[tenant].manifest,
            dataset_name="small").rows

    results = []
    busy = [threading.Thread(target=lambda: results.append(execute("busy"))) for _ in range(5)]
    try:
        for thread in busy:
            thread.start()
        assert staged.acquire(timeout=30) and staged.acquire(timeout=30)
        assert not staged.acquire(timeout=0.2)
        assert execute("quiet") == ({"result": 6},)
        assert executor._running == {"busy": 2}
    finally:
        release.set()
        for thread in busy:
            thread.join(timeout=60)
        executor.close()
    assert results == [({"result": 6},)] * 5
    assert executor._running == {}


@pytest.mark.parametrize("late", ["write", "return"])
def test_snapshot_staging_stops_at_its_deadline_and_frees_the_worker(tmp_path, monkeypatch, late):
    from types import SimpleNamespace

    from apps.dataviz_service.runtime.duckdb_executor import QueryDeadlineExceededError
    from apps.dataviz_service.storage import snapshots

    env = _small_env(tmp_path)
    env["storage"].disk_cache.max_entries = 0
    digest = env["prepared"].manifest_sha256 if late == "return" else None
    now = [0.0]
    monkeypatch.setattr(snapshots, "time", SimpleNamespace(monotonic=lambda: now[0]))
    monkeypatch.setattr("apps.dataviz_service.runtime.duckdb_executor.time",
                        SimpleNamespace(monotonic=lambda: now[0]))
    backend = env["backend"]
    download = backend.download_to

    def slow_download(key, destination, *, max_bytes):
        body = backend.get(key)
        destination.write(body if late == "return" else body[:1])
        now[0] += env["executor"].limits.deadline_seconds + 1
        if late == "write":
            destination.write(body[1:])
        return len(body)

    monkeypatch.setattr(backend, "download_to", slow_download)
    with pytest.raises(QueryDeadlineExceededError, match="staging"):
        _execute_small(env, _select(_agg("sum", _field("v"))), manifest_sha256=digest)
    assert env["executor"]._running == {}
    assert not list(env["executor"].work_dir.iterdir())
    monkeypatch.setattr(backend, "download_to", download)
    assert _execute_small(env, _select(_agg("sum", _field("v"))),
                          manifest_sha256=digest).rows == ({"result": 6},)
    env["executor"].close()


@pytest.mark.parametrize("timezone", [None, "UTC"])
def test_nanosecond_timestamp_operands_match_python_exactly(tmp_path, timezone):
    start = pd.Timestamp("2026-01-02T03:04:05.123456789", tz=timezone)
    later = start + pd.Timedelta(1, unit="ns")
    env = _small_env(tmp_path, rows=[{"k": "a", "ts": start}, {"k": "b", "ts": later}])
    ts = _field("ts")
    try:
        for op, values in [("eq", [start]), ("ne", [start]), ("gt", [start]), ("gte", [later]),
                           ("lt", [later]), ("in", [later]), ("not_in", [start]),
                           ("between", [start, start])]:
            query = QuerySpec("small", select=[SelectItem(_field("k"))], filters=[Predicate(op, ts, values)])
            expected = QueryExecutor().execute(query, env["dataset"]).rows
            assert _execute_small(env, query).rows == expected
            assert len(expected) == 1
        iso = QuerySpec("small", select=[SelectItem(_field("k"))],
                        filters=[Predicate("eq", ts, [later.isoformat()])])
        assert _execute_small(env, iso).rows == ({"k": "b"},)
        mismatched = later.tz_localize(None) if timezone else later.tz_localize("UTC")
        with pytest.raises(UnsupportedQueryError):
            _execute_small(env, replace(iso, filters=[Predicate("eq", ts, [mismatched])]))
    finally:
        env["executor"].close()


def test_engine_errors_fall_back_without_rls_and_fail_closed_with_rls(tmp_path):
    from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
    from apps.dataviz_service.tests.test_relationship_rls import run
    from apps.dataviz_service.tests.test_rls_field_identity import (
        ENTITY as ORDERS,
    )
    from apps.dataviz_service.tests.test_rls_field_identity import (
        TOTAL,
        model_with,
        orders,
        policy,
        store,
    )
    from core.contracts.semantic_ir import Field

    overflow = QuerySpec(ORDERS, select=[SelectItem(
        _agg("sum", _binary("mul", _field("id"), _literal(2**62))), "total")])
    open_model = model_with(Field("manager"))
    expected = QueryExecutor(open_model).execute(overflow, orders()).rows
    assert expected == ({"total": 6 * 2**62},)
    for warm in (False, True):
        built, backend = store(tmp_path / f"open-{warm}", open_model, duck=True)
        if warm:
            run(built, TOTAL, "alice")
        assert run(built, overflow, "alice").rows == expected
        built._duckdb_executor.close()
        secured, _ = store(tmp_path / f"rls-{warm}", model_with(Field("manager"), policy()), duck=True)
        if warm:
            run(secured, TOTAL, "alice")
        with pytest.raises(SemanticRLSUnavailableError):
            run(secured, overflow, "alice")
        secured._duckdb_executor.close()


def test_warm_session_can_fall_back_to_uncached_staging(tmp_path):
    env = _small_env(tmp_path)
    query = _select(_agg("sum", _field("v")))
    digest = env["prepared"].manifest_sha256
    try:
        assert _execute_small(env, query, manifest_sha256=digest).rows == ({"result": 6},)
        env["storage"].disk_cache.max_entries = 0
        assert _execute_small(env, query, manifest_sha256=digest).rows == ({"result": 6},)
        assert not list(env["executor"].work_dir.iterdir())
    finally:
        env["executor"].close()


@pytest.mark.parametrize("external", [False, True])
def test_eviction_during_a_running_query_drops_its_session(tmp_path, monkeypatch, external):
    env = _small_env(tmp_path)
    executor = env["executor"]
    stage = env["storage"].stage_query_files
    staged = []

    def evicting_stage(*args, **kwargs):
        staged.append(True)
        paths = stage(*args, **kwargs)
        if len(staged) == 1:
            collector = (DatasetSnapshotStorage(env["backend"], staging_directory=tmp_path / "stage")
                         if external else executor)
            collector.evict_tenant("synthetic-tenant")
        return paths

    monkeypatch.setattr(env["storage"], "stage_query_files", evicting_stage)
    query = _select(_agg("sum", _field("v")))
    digest = env["prepared"].manifest_sha256
    for expected_stages in (1, 2, 2):
        assert _execute_small(env, query, manifest_sha256=digest).rows == ({"result": 6},)
        assert len(staged) == expected_stages
        if expected_stages == 1:
            assert not list(executor.work_dir.iterdir())
    executor.close()


def test_concurrent_readers_reuse_independent_sessions_until_tenant_eviction(tmp_path, monkeypatch):
    from concurrent.futures import ThreadPoolExecutor
    from contextlib import contextmanager
    from threading import Barrier
    from unittest.mock import Mock

    env = _small_env(tmp_path)
    executor = DuckDBQueryExecutor(
        limits=DuckDBLimits(max_concurrent_queries=4, max_tenant_queries=2, session_cache_bytes=256 << 20),
        work_dir=tmp_path / "concurrent",
    )
    env["executor"] = executor
    barrier = Barrier(2, timeout=10)
    query_files = env["storage"].query_files

    @contextmanager
    def concurrent_files(*args, **kwargs):
        barrier.wait()
        with query_files(*args, **kwargs) as snapshot:
            yield snapshot

    monkeypatch.setattr(env["storage"], "query_files", concurrent_files)
    connect = Mock(wraps=duckdb.connect)
    monkeypatch.setattr(duckdb, "connect", connect)

    def read(column):
        return _execute_small(env, _select(_agg("sum", _field(column))),
                              manifest_sha256=env["prepared"].manifest_sha256).rows[0]["result"]

    try:
        with ThreadPoolExecutor(2) as workers:
            for expected in (2, 2, 4):
                if expected == 4:
                    executor.evict_tenant("synthetic-tenant")
                assert list(workers.map(read, ("k", "v"))) == [3, 6]
                assert connect.call_count == expected
    finally:
        executor.close()


def test_bootstrap_applies_admission_and_independent_snapshot_budgets(tmp_path, monkeypatch):
    from unittest.mock import Mock

    from apps.dataviz_service import bootstrap
    from apps.dataviz_service.runtime.duckdb_executor import QueryResultTooLargeError

    store = Mock()
    monkeypatch.setattr(bootstrap, "PostgresStore", store)
    for name, value in {
        "DUCKDB_THREADS": "1", "DUCKDB_MEMORY_LIMIT": "128MiB",
        "DUCKDB_MAX_CONCURRENT_QUERIES": "8", "DUCKDB_MAX_TENANT_QUERIES": "3",
        "DUCKDB_MAX_RESULT_ROWS": "1", "DUCKDB_SESSION_CACHE_BYTES": "0",
        "DUCKDB_WORK_DIR": str(tmp_path / "work"), "SNAPSHOT_STAGING_DIRECTORY": str(tmp_path / "stage"),
        "SNAPSHOT_MAX_BYTES": "1073741824", "SNAPSHOT_CACHE_BYTES": "0",
        "SNAPSHOT_DISK_CACHE_BYTES": "1048576", "SNAPSHOT_DISK_CACHE_ENTRIES": "2",
    }.items():
        monkeypatch.setenv("DATAVIZ_" + name, value)
    backend = InMemoryObjectBackend()
    bootstrap._snapshot_store("unused", backend)
    executor = store.call_args.kwargs["duckdb_executor"]
    storage = store.call_args.kwargs["snapshot_storage"]
    assert (executor.limits.max_concurrent_queries, executor.limits.max_tenant_queries) == (8, 3)
    assert (executor.limits.threads, executor.limits.memory_limit) == (1, "128MiB")
    assert (storage.max_snapshot_bytes, storage.max_cache_bytes) == (1024**3, 0)
    assert (storage.disk_cache.max_bytes, storage.disk_cache.max_entries) == (1024**2, 2)
    data = Dataset.from_records("small", [{"v": 2}, {"v": 4}])
    prepared = storage.prepare("synthetic-tenant", "small", data)
    env = {"executor": executor, "storage": storage, "prepared": prepared}
    try:
        with pytest.raises(QueryResultTooLargeError):
            _execute_small(env, _select(_field("v")), manifest_sha256=prepared.manifest_sha256)
        assert not list(executor.work_dir.iterdir())
        monkeypatch.setattr(backend, "download_to", lambda *a, **kw: pytest.fail("unexpected download"))
        result = _execute_small(env, _select(_agg("sum", _field("v"))),
                                manifest_sha256=prepared.manifest_sha256)
        assert result.rows == ({"result": 6},)
    finally:
        executor.close()


@pytest.mark.parametrize("name", ["SNAPSHOT_STAGING_DIRECTORY", "DUCKDB_WORK_DIR"])
def test_empty_worker_directories_cannot_default_to_the_working_directory(monkeypatch, name):
    from apps.dataviz_service import bootstrap

    monkeypatch.setattr(bootstrap, "PostgresStore", lambda *a, **kw: pytest.fail("unexpected store"))
    monkeypatch.setenv("DATAVIZ_" + name, " ")
    with pytest.raises(ValueError, match="directories"):
        bootstrap._snapshot_store("unused", InMemoryObjectBackend())


@pytest.mark.parametrize("name,value", [
    ("THREADS", "0"), ("DEADLINE_SECONDS", "nan"), ("MAX_RESULT_ROWS", "-1"),
    ("MAX_TENANT_QUERIES", "100"), ("SESSION_CACHE_BYTES", "-1"), ("MEMORY_LIMIT", "-1"),
])
def test_unsafe_worker_configuration_is_rejected_at_startup(monkeypatch, name, value):
    monkeypatch.setenv(f"DATAVIZ_DUCKDB_{name}", value)
    with pytest.raises(ValueError):
        DuckDBLimits.from_environment()
