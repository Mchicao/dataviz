from __future__ import annotations

import json
import logging
import os
import subprocess
import sys
from dataclasses import replace
from datetime import date
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace

import pytest

from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    QueryResultTooLargeError,
    UnsupportedQueryError,
)
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.rust_compiler import (
    MAX_INPUT_BYTES,
    MAX_OUTPUT_BYTES,
    RustCompilerConfig,
    RustCompilerError,
    RustCompilerUnsupported,
    _invoke,
    compile_query,
    compiler_request,
    decode_scalar,
    encode_scalar,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tests.test_relationship_rls import who
from apps.dataviz_service.tests.test_rls_field_identity import (
    MANAGER_FIELDS,
    TOTAL,
    model_with,
    orders,
    policy,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    RLSIntent,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]


def field(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)


def literal(value) -> Expression:
    return Expression(kind="literal", value=value)


def aggregate(name: str, expression: Expression) -> Expression:
    return Expression(kind="agg", name=name, children=(expression,))


def binary(op: str, left: Expression, right: Expression) -> Expression:
    return Expression(kind="binary", op=op, children=(left, right))


@pytest.fixture(scope="module")
def compiler_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_QUERY_COMPILER_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-query-compiler")
    if not path.is_file():
        pytest.skip("Build the locked query-compiler CLI and set DATAVIZ_TEST_QUERY_COMPILER_BINARY.")
    return path.resolve()


@pytest.fixture()
def ledger(tmp_path, compiler_binary):
    dataset = Dataset.from_records("ledger", [
        {"id": 1, "category": "B", "amount": Decimal("0.10"), "day": date(2026, 1, 1), "owner": "alice", "paid": False},
        {"id": 2, "category": "A", "amount": Decimal("0.20"), "day": date(2026, 2, 1), "owner": "alice", "paid": True},
        {"id": 3, "category": "B", "amount": Decimal("1000000000000000.1234"), "day": date(2026, 3, 1), "owner": "alice", "paid": True},
        {"id": 4, "category": "A", "amount": None, "day": None, "owner": "bob", "paid": None},
        {"id": 5, "category": None, "amount": Decimal("4.00"), "day": date(2026, 4, 1), "owner": "alice", "paid": False},
    ])
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "stage")
    manifest = storage.prepare("tenant", "ledger", dataset).manifest
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker",
                                  compiler=RustCompilerConfig("rust", compiler_binary))
    return SimpleNamespace(dataset=dataset, storage=storage, manifest=manifest, executor=executor)


def execute(env, query, *, model=None, principal=None, roles=frozenset()):
    return env.executor.execute_snapshot(tenant_id="tenant", version_id="v1", query=query,
        model=model, principal=principal, rls_roles=roles, storage=env.storage,
        manifest=env.manifest, dataset_name=env.dataset.name)


def test_actual_cli_caller_preserves_rls_parameter_order_and_decimal(ledger, monkeypatch):
    metric = binary("add", aggregate("sum", field("amount")), literal(2))
    model = SemanticModel(MODEL_SCHEMA_VERSION, "synthetic", entities=[
        Entity("ledger", [Field(name) for name in ledger.dataset.columns])], metrics=[Metric("net", metric)],
        rls_intents=[RLSIntent("owners", "ledger", binary("eq", field("owner"), Expression(kind="principal")))])
    query = QuerySpec("ledger", select=[SelectItem(Expression(kind="measure_ref", name="net"), 'total"')],
        filters=[Predicate("gte", field("amount"), [0.2]),
                 Predicate("between", field("day"), ["2026-02-01", "2026-03-01"])])
    fields = {item.name: item for item in ledger.manifest.schema}
    python = DuckDBQueryExecutor(compiler=RustCompilerConfig())._compile_query(query, model, fields, "ledger", who("alice"), frozenset())
    rust = ledger.executor._compile_query(query, model, fields, "ledger", who("alice"), frozenset())
    assert python[0].parity_key() == rust[0].parity_key()
    assert python[1:] == rust[1:]
    assert rust[2] == [2, "alice", Decimal("0.2"), date(2026, 2, 1), date(2026, 3, 1)]
    monkeypatch.setattr(ledger.executor, "_validate_projection", lambda *a, **k: pytest.fail("Python projection compiler"))
    monkeypatch.setattr(ledger.executor, "_compile_filter", lambda *a, **k: pytest.fail("Python filter compiler"))
    produced = execute(ledger, query, model=model, principal=who("alice"))
    expected = ({'total"': Decimal("1000000000000002.3234")},)
    assert produced.rows == expected == QueryExecutor(model, principal=who("alice")).execute(query, ledger.dataset).rows
    assert type(produced.rows[0]['total"']) is Decimal


def test_typed_filters_nulls_and_projection_arithmetic(ledger):
    query = QuerySpec("ledger", select=[SelectItem(field("id")),
        SelectItem(binary("div", field("id"), literal(2)), "half"),
        SelectItem(binary("eq", field("amount"), literal(None)), "empty")],
        filters=[Predicate("not_in", field("amount"), [0.1, None]),
                 Predicate("is_not_null", field("day")), Predicate("eq", field("paid"), [True])])
    expected = ({"id": 2, "half": 1.0, "empty": False}, {"id": 3, "half": 1.5, "empty": False})
    assert execute(ledger, query).rows == expected == QueryExecutor().execute(query, ledger.dataset).rows
    mismatch = replace(query, filters=[Predicate("eq", field("id"), [True])])
    with pytest.raises(UnsupportedQueryError):
        execute(ledger, mismatch)
    many = replace(query, filters=[Predicate("in", field("id"), list(range(600)))])
    assert execute(ledger, many).rows == QueryExecutor().execute(many, ledger.dataset).rows
    iso_week = replace(query, filters=[Predicate("eq", field("day"), ["2026-W01-4"])])
    assert execute(ledger, iso_week).rows == QueryExecutor().execute(iso_week, ledger.dataset).rows
    assert [row["id"] for row in execute(ledger, iso_week).rows] == [1]


def test_grouped_multikey_sort_aliases_nulls_and_stable_ties(ledger):
    query = QuerySpec("ledger", select=[SelectItem(field("category"), "label"),
        SelectItem(aggregate("count", field("id")), "n")], group_by=[field("category")],
        sort_by=[SortKey(field("n"), "desc"), SortKey(field("label"), "asc")])
    expected = ({"label": "A", "n": 2}, {"label": "B", "n": 2}, {"label": None, "n": 1})
    assert execute(ledger, query).rows == expected == QueryExecutor().execute(query, ledger.dataset).rows
    tied = QuerySpec("ledger", select=[SelectItem(field("id")), SelectItem(field("category"), "label")],
                     sort_by=[SortKey(field("label"), "desc")])
    assert execute(ledger, tied).rows == QueryExecutor().execute(tied, ledger.dataset).rows
    assert [row["id"] for row in execute(ledger, tied).rows] == [5, 1, 3, 2, 4]
    tied = replace(tied, sort_by=[SortKey(field("category"), "asc")])
    assert [row["id"] for row in execute(ledger, tied).rows] == [2, 4, 1, 3, 5]
    for key in (field("owner"), Expression(kind="field_ref", name="label", entity="foreign")):
        with pytest.raises(UnsupportedQueryError):
            execute(ledger, replace(tied, sort_by=[SortKey(key)]))
    ambiguous = replace(tied, select=[SelectItem(field("category"), "a"), SelectItem(field("category"), "b")])
    with pytest.raises(UnsupportedQueryError):
        execute(ledger, ambiguous)
    with pytest.raises(UnsupportedQueryError):
        execute(ledger, replace(query, sort_by=[SortKey(Expression(kind="measure_ref", name="n"))]))
    extra = replace(ledger.dataset, rows=({**ledger.dataset.rows[0], "id": 6, "category": "A"},
                                         {**ledger.dataset.rows[0], "id": 7, "category": "B"}))
    second = ledger.storage.prepare("tenant", "ledger", extra).manifest
    ledger.manifest = replace(ledger.manifest, files=ledger.manifest.files + second.files, total_rows=7)
    ledger.dataset = replace(ledger.dataset, rows=ledger.dataset.rows + extra.rows)
    stable = replace(query, sort_by=[SortKey(field("n"), "desc")])
    assert execute(ledger, stable).rows == ({"label": "B", "n": 3}, {"label": "A", "n": 3}, {"label": None, "n": 1})
    assert execute(ledger, stable).rows == QueryExecutor().execute(stable, ledger.dataset).rows


def test_filtered_aggregates_and_nested_metrics_use_real_duckdb(ledger):
    filtered = Expression(kind="agg", name="sum", children=(field("amount"), binary("gt", field("id"), literal(1))))
    model = SemanticModel(MODEL_SCHEMA_VERSION, "synthetic", metrics=[
        Metric("filtered", filtered), Metric("nested", binary("add", Expression(kind="measure_ref", name="filtered"), literal(1))),
        Metric("unused", Expression(kind="unary", op="not", children=(literal(None),)))])
    query = QuerySpec("ledger", select=[SelectItem(Expression(kind="measure_ref", name="nested"), "net"),
        SelectItem(aggregate("count_distinct", field("category")), "categories"),
        SelectItem(aggregate("min", field("day")), "first")])
    expected = ({"net": Decimal("1000000000000005.3234"), "categories": 2, "first": date(2026, 1, 1)},)
    assert execute(ledger, query, model=model).rows == expected == QueryExecutor(model).execute(query, ledger.dataset).rows


def test_python_default_and_shadow_are_authoritative(ledger, compiler_binary, monkeypatch, caplog):
    monkeypatch.delenv("DATAVIZ_QUERY_COMPILER_MODE", raising=False)
    assert DuckDBQueryExecutor().compiler.mode == "python"
    monkeypatch.setenv("DATAVIZ_QUERY_COMPILER_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_QUERY_COMPILER_BINARY", str(compiler_binary))
    assert DuckDBQueryExecutor().compiler == RustCompilerConfig("rust", compiler_binary)
    query = QuerySpec("ledger", select=[SelectItem(aggregate("sum", field("id")), "total")])
    ledger.executor.compiler = RustCompilerConfig("shadow", compiler_binary)
    caplog.set_level(logging.INFO)
    assert execute(ledger, query).rows == ({"total": 15},)
    assert any(getattr(record, "compiler_outcome", None) == "matched" for record in caplog.records)
    import apps.dataviz_service.runtime.duckdb_executor as module
    real = module.compile_query
    monkeypatch.setattr(module, "compile_query", lambda *args: replace(real(*args), projections=('(999) AS "total"',)))
    assert execute(ledger, query).rows == ({"total": 15},)
    assert any(getattr(record, "compiler_outcome", None) == "mismatch" for record in caplog.records)
    ledger.executor.compiler = RustCompilerConfig("shadow", compiler_binary.with_name("missing.exe"))
    assert execute(ledger, query).rows == ({"total": 15},)
    assert any(getattr(record, "compiler_outcome", None) == "failed" for record in caplog.records)
    ledger.executor.compiler = RustCompilerConfig("rust", compiler_binary.with_name("missing.exe"))
    with pytest.raises(RustCompilerError, match="unavailable"):
        execute(ledger, query)


def test_rls_preflight_cannot_be_bypassed_or_drop_inactive_policy(tmp_path, compiler_binary, monkeypatch):
    data = orders()
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "stage")
    env = SimpleNamespace(dataset=data, storage=storage, manifest=storage.prepare("tenant", "orders", data).manifest,
        executor=DuckDBQueryExecutor(work_dir=tmp_path / "worker", compiler=RustCompilerConfig("rust", compiler_binary)))
    model = model_with(Field("manager"), policy(roles=["managers"]))
    assert execute(env, TOTAL, model=model, principal=who("alice"), roles=frozenset({"managers"})).rows == (
        {"total": Decimal("30.3750")},)
    assert execute(env, TOTAL, model=model, principal=who("alice")).rows == ({"total": None},)
    import apps.dataviz_service.runtime.duckdb_executor as module
    monkeypatch.setattr(module, "compile_query", lambda *a: pytest.fail("RLS must run before the CLI"))
    for field_ in MANAGER_FIELDS.values():
        with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
            execute(env, TOTAL, model=model_with(field_, policy(roles=["managers"])), principal=who("alice"))
    inactive_invalid = replace(model, rls_intents=[*model.rls_intents,
        RLSIntent("bad", "orders", Expression(kind="unary", op="not", children=(literal(None),)), roles=["inactive"])])
    with pytest.raises(UnsupportedQueryError):
        execute(env, TOTAL, model=inactive_invalid, principal=who("alice"))


def test_complete_aggregate_inputs_result_cap_and_integrity(ledger):
    ledger.executor.limits = DuckDBLimits(max_result_rows=1)
    total = QuerySpec("ledger", select=[SelectItem(aggregate("sum", field("id")), "total")], limit=1)
    assert execute(ledger, total).rows == ({"total": 15},)
    window = execute(ledger, QuerySpec("ledger", select=[SelectItem(field("id"))], limit=1))
    assert len(window.rows) == 1 and window.has_more
    projection = QuerySpec("ledger", select=[SelectItem(field("id"))], limit=2)
    with pytest.raises(QueryResultTooLargeError, match="max_result_rows"):
        execute(ledger, projection)
    ledger.executor.limits = DuckDBLimits(memory_limit="1KB")
    with pytest.raises(RuntimeError, match="memory limit exceeded"):
        execute(ledger, total)
    ledger.executor.limits = DuckDBLimits(max_result_rows=1)
    reference = ledger.manifest.files[0].reference
    original = ledger.storage.backend._objects[reference]
    ledger.storage.backend._objects[reference] = bytes([original[0] ^ 1]) + original[1:]
    with pytest.raises(RuntimeMaterializationError, match="integrity"):
        execute(ledger, total)


def test_unsupported_shapes_and_bounded_input_fail_before_download(ledger, monkeypatch):
    monkeypatch.setattr(ledger.storage.backend, "download_to", lambda *a, **k: pytest.fail("download"))
    query = QuerySpec("ledger", select=[SelectItem(Expression(kind="unary", op="not", children=(literal(None),)), "n")])
    with pytest.raises(UnsupportedQueryError, match="unsupported"):
        execute(ledger, query)
    for shape in (replace(query, parameters={"p": 1}),
                  QuerySpec("ledger", select=[SelectItem(literal("x" * 16_385), "x")])):
        with pytest.raises(UnsupportedQueryError):
            execute(ledger, shape)
    expression = literal(0)
    for _ in range(34):
        expression = binary("add", expression, literal(1))
    with pytest.raises(UnsupportedQueryError):
        execute(ledger, QuerySpec("ledger", select=[SelectItem(expression, "n")]))
    fields = {item.name: item for item in ledger.manifest.schema}
    oversized = QuerySpec("ledger", select=[SelectItem(literal("x" * 16_384), f"x{index}") for index in range(70)])
    with pytest.raises(RustCompilerUnsupported, match="byte budget"):
        compiler_request(oversized, None, fields, "ledger")
    expression = literal(1)
    for _ in range(12):
        expression = binary("add", expression, expression)
    with pytest.raises(RustCompilerUnsupported, match="expression budget"):
        compiler_request(QuerySpec("ledger", select=[SelectItem(expression, "x")]), None, fields, "ledger")


def test_explicit_rust_unsupported_uses_existing_bounded_store_fallback(tmp_path, compiler_binary, monkeypatch, caplog):
    from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store

    store, _, _ = snapshot_store(tmp_path)
    store.backfill_dataset_snapshots("tenant", "v1")
    store._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker",
        compiler=RustCompilerConfig("rust", compiler_binary))
    loads = []
    storage = store._snapshot_storage
    assert storage is not None
    original = storage.load

    def load(*args, **kwargs):
        loads.append(True)
        return original(*args, **kwargs)

    monkeypatch.setattr(storage, "load", load)
    caplog.set_level(logging.INFO)
    query = QuerySpec("orders", select=[SelectItem(Expression(kind="unary", op="not", children=(literal(None),)), "yes")])
    result = store.execute_query("tenant", "v1", query)
    assert result.rows and all(row == {"yes": True} for row in result.rows)
    assert loads == [True]
    assert any(getattr(record, "compiler_outcome", None) == "unsupported" for record in caplog.records)


def test_codec_preserves_exact_native_values_and_rejects_nonfinite():
    values = (None, False, True, 2**100 + 1, -0.0, "ñ😀", Decimal("12345678901234567890.1200"), date(2026, 1, 2))
    for value in values:
        result = decode_scalar(encode_scalar(value))
        assert type(result) is type(value) and result == value
        if isinstance(value, Decimal):
            assert isinstance(result, Decimal)
            assert result.as_tuple() == value.as_tuple()
    for value in (float("inf"), float("nan"), Decimal("NaN"), 2**128, {"nested": 1}):
        with pytest.raises(RustCompilerUnsupported):
            encode_scalar(value)
    with pytest.raises(RustCompilerError):
        decode_scalar({"type": "date", "value": "2026-02-30"})


def test_cli_protocol_rejects_malformed_and_oversized_input(compiler_binary, ledger):
    config = RustCompilerConfig("rust", compiler_binary)
    for payload in (b"{", b"null"):
        assert json.loads(_invoke(payload, config))["status"] == "invalid"
        with pytest.raises(RustCompilerError, match="invalid input"):
            compile_query(payload, config)
    process = subprocess.run([str(compiler_binary)], input=b" " * (MAX_INPUT_BYTES + 1),
                             capture_output=True, timeout=5, check=True)
    assert json.loads(process.stdout)["status"] == "bounds"
    fields = {item.name: item for item in ledger.manifest.schema}
    query = QuerySpec("ledger", select=[SelectItem(field("id"))])
    payload = json.loads(compiler_request(query, None, fields, "ledger"))
    payload["query"]["select"][0]["expression"]["kind"] = "opaque"
    with pytest.raises(RustCompilerUnsupported):
        compile_query(json.dumps(payload).encode(), config)


def test_subprocess_failures_are_bounded_sanitized_and_reaped(monkeypatch):
    import apps.dataviz_service.runtime.rust_compiler as module
    real_popen = subprocess.Popen
    children = []
    programs = [
        ("import time; time.sleep(10)", "deadline"),
        (f"import sys; sys.stdout.buffer.write(b'x' * {MAX_OUTPUT_BYTES + 1}); sys.stdout.flush()", "byte budget"),
        ("print('not-json')", "invalid response"),
        ("import sys; print('private failure', file=sys.stderr); sys.exit(1)", "failed"),
        ("print('{\"protocol\":1,\"status\":\"ok\",\"output_names\":null}')", "invalid response"),
    ]
    for program, expected in programs:
        def popen(command, **kwargs):
            child = real_popen([sys.executable, "-c", program], **kwargs)
            children.append(child)
            return child
        monkeypatch.setattr(module.subprocess, "Popen", popen)
        with pytest.raises(RustCompilerError, match=expected) as failure:
            compile_query(b" " * MAX_INPUT_BYTES if expected == "deadline" else b"{}",
                          RustCompilerConfig("rust", Path(sys.executable), timeout_seconds=0.5))
        assert "private failure" not in str(failure.value)
        assert children[-1].poll() is not None
        assert children[-1].stdin.closed and children[-1].stdout.closed
    with pytest.raises(ValueError, match="absolute"):
        RustCompilerConfig("rust", Path("tenant-supplied.exe"))
