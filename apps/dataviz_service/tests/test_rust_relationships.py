from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from datetime import UTC, date, datetime, time, timedelta, timezone
from decimal import Decimal
from pathlib import Path
from unittest.mock import Mock

import pytest

from apps.dataviz_service.runtime import relationships as relationships_module
from apps.dataviz_service.runtime import rust_relationships as native
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups
from apps.dataviz_service.tests.test_relationship_rls import (
    BY_REGION,
    MANAGERS,
    OWNERS,
    data,
    secured,
    who,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Relationship,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = workspace_binary("dataviz-relationship-runtime")


@pytest.fixture(autouse=True)
def native_mode(monkeypatch):
    assert BINARY.is_file(), "Build the locked relationship runtime before these tests."
    monkeypatch.setenv("DATAVIZ_RELATIONSHIP_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_RELATIONSHIP_BINARY", str(BINARY))
    monkeypatch.setenv("DATAVIZ_QUERY_RUNTIME_MODE", "python")
    monkeypatch.setattr(relationships_module, "_materialize_lookups_python",
                        Mock(side_effect=AssertionError("Python join oracle must not run.")))


def make_plan(*, one_to_one=False, extra=False):
    entities = [
        Entity("fact", [Field("key", source_column="fk"), Field("part"),
                        Field("value", source_column="physical_value")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"),
                       Field("label", source_column="physical_label")]),
    ]
    relationships = [Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"],
                                  cardinality="one_to_one" if one_to_one else "many_to_one")]
    select = [SelectItem(Expression(kind="field_ref", entity="fact", name="value"), "value"),
              SelectItem(Expression(kind="field_ref", entity="dim", name="label"), "label")]
    if extra:
        entities.append(Entity("other", [Field("part"), Field("label")]))
        relationships.append(Relationship("second", "fact", ["part"], "other", ["part"]))
        select.append(SelectItem(Expression(kind="field_ref", entity="other", name="label"), "other"))
    model = SemanticModel(MODEL_SCHEMA_VERSION, "synthetic", entities=entities,
                          relationships=relationships)
    plan = plan_lookups(model, QuerySpec("fact", select=select))
    assert plan is not None
    return plan


def tables(facts, dimensions):
    return {
        "fact": Dataset.from_records("physical-facts", facts,
                                     columns=["fk", "part", "physical_value"]),
        "dim": Dataset.from_records("physical-dim", dimensions,
                                    columns=["pk", "part", "physical_label"]),
    }


def fact(key, value, part: str | None = "a"):
    return {"fk": key, "part": part, "physical_value": value}


def dim(key, label, part: str | None = "a"):
    return {"pk": key, "part": part, "physical_label": label}


def values(result):
    return [tuple(row[c] for c in result.columns) for row in result.rows]


def test_native_chain_preserves_unmatched_rows_and_enforces_remote_policy(tmp_path):
    from apps.dataviz_service.tests.test_relationship_rls import FAR, groups, remote_store, run
    from apps.dataviz_service.tests.test_relationship_runtime import (
        BY_LABEL,
        chain_inputs,
        chain_model,
        evaluate,
    )

    assert evaluate(chain_model(), BY_LABEL, chain_inputs()).rows == (
        {"label": "East", "total": Decimal("30.3750")},
        {"label": None, "total": Decimal("16.0001")},
    )
    store, _, _ = remote_store(tmp_path, FAR)
    assert groups(run(store, BY_REGION, "carol").rows, "region") == {"South": Decimal("4.0001")}
    assert not run(store, BY_REGION, "bob").rows


def test_actual_caller_composite_null_unmatched_and_source_shadows():
    inputs = tables([fact(1, Decimal("10.1250")), fact(1, -0.0, "b"),
                     fact(None, "null"), fact(99, "missing"), fact(1, "null-part", None)],
                    [dim(1, "North"), dim(1, "South", "b"), dim(None, "hidden-null"),
                     dim(None, "duplicate-null"), dim(1, "null-part", None)])
    inputs["fact"] = Dataset.from_records("facts", [{**row, "value": "shadow", "key": 99}
                                                   for row in inputs["fact"].rows])
    inputs["dim"] = Dataset.from_records("dims", [{**row, "label": "shadow", "key": 99}
                                                  for row in inputs["dim"].rows])
    result = materialize_lookups(make_plan(), inputs)
    assert result.columns == ("__lookup_0", "__lookup_1")
    assert values(result) == [(Decimal("10.1250"), "North"), (-0.0, "South"),
                              ("null", None), ("missing", None), ("null-part", None)]
    assert str(result.rows[0]["__lookup_0"]) == "10.1250"
    assert json.dumps(result.rows[1]["__lookup_0"]) == "-0.0"


def test_exact_type_keys_and_large_scalar_outputs():
    offset = timezone(timedelta(hours=3))
    instant = datetime(2024, 1, 2, 3, 4, 5, 123456, tzinfo=UTC)
    keys = [1, True, 1.0, Decimal("1.00"), "1", 2**180 + 3,
            date(2024, 1, 2), instant, time(3, 4, 5, 123456), "é漢🙂"]
    match_keys = [1, True, 1.0, Decimal("1"), "1", 2**180 + 3,
                  date(2024, 1, 2), instant.astimezone(offset), time(3, 4, 5, 123456), "é漢🙂"]
    projected = [2**200 + 7, Decimal("-0.0000"), -0.0, instant,
                 instant.astimezone(offset), date(2024, 2, 29), time(0, 0, 0, 1), "é漢🙂", True, None]
    result = materialize_lookups(make_plan(), tables(
        [fact(key, value) for key, value in zip(match_keys, projected, strict=True)],
        [dim(key, str(i)) for i, key in enumerate(keys)]))
    assert [r[1] for r in values(result)] == [str(i) for i in range(10)]
    for row, expected in zip(result.rows, projected, strict=True):
        assert type(row["__lookup_0"]) is type(expected)
        assert native._cell(row["__lookup_0"]) == native._cell(expected)


@pytest.mark.parametrize("left,right", [(Decimal("1"), Decimal("1.00")), (0.0, -0.0),
                                         (1, 1), (True, True),
                                         (datetime(2024, 1, 1, tzinfo=UTC),
                                          datetime(2024, 1, 1, 3, tzinfo=timezone(timedelta(hours=3))))])
def test_equal_within_type_lookup_keys_rejected_before_worker(monkeypatch, left, right):
    invoke = Mock(side_effect=AssertionError("Worker must not run."))
    monkeypatch.setattr(native, "_invoke", invoke)
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup key"):
        materialize_lookups(make_plan(), tables([fact(left, 10)], [dim(left, "a"), dim(right, "b")]))
    invoke.assert_not_called()


def test_global_one_to_one_fact_uniqueness_and_null_exception():
    plan = make_plan(one_to_one=True)
    with pytest.raises(RuntimeMaterializationError, match="Duplicate fact key"):
        materialize_lookups(plan, tables([fact(1, 10), fact(1, 20)], [dim(1, "a")]))
    assert values(materialize_lookups(plan, tables([fact(None, 10), fact(None, 20)], []))) == [
        (10, None), (20, None)]


def test_missing_rls_identity_fails_before_data_dependent_duplicates(monkeypatch):
    plan = plan_lookups(secured(MANAGERS), BY_REGION)
    assert plan is not None
    inputs = data()
    inputs["dim"] = Dataset.from_records("dimensions", [*inputs["dim"].rows,
                                                       inputs["dim"].rows[0]])
    invoke = Mock(side_effect=AssertionError("Worker must not run."))
    monkeypatch.setattr(native, "_invoke", invoke)
    with pytest.raises(SemanticRLSUnavailableError):
        materialize_lookups(plan, inputs)
    invoke.assert_not_called()


@pytest.mark.parametrize("side", ["fact", "dim"])
def test_hidden_duplicate_rejected_before_native(monkeypatch, side):
    plan = plan_lookups(secured(MANAGERS, OWNERS), BY_REGION)
    assert plan is not None
    inputs = data()
    if side == "dim":
        rows = list(inputs["dim"].rows)
        rows.append({**rows[0], "manager": "hidden"})
        inputs["dim"] = Dataset.from_records("dimensions", rows)
        message = "Duplicate lookup key"
    else:
        plan = replace(plan, relationships=tuple(replace(r, cardinality="one_to_one")
                                                  for r in plan.relationships))
        message = "Duplicate fact key"
    monkeypatch.setattr(native, "_invoke", Mock(side_effect=AssertionError("Worker must not run.")))
    with pytest.raises(RuntimeMaterializationError, match=message):
        materialize_lookups(plan, inputs, principal=who("alice"))


def test_multiple_lookups_and_empty_datasets():
    inputs = tables([fact(1, 10), fact(2, 20, "b")], [dim(1, "North")])
    inputs["other"] = Dataset.from_records("other", [{"part": "a", "label": "Alpha"}])
    assert values(materialize_lookups(make_plan(extra=True), inputs)) == [
        (10, "North", "Alpha"), (20, None, None)]
    assert values(materialize_lookups(make_plan(), tables([], []))) == []
    assert values(materialize_lookups(make_plan(), tables([fact(1, 10)], []))) == [(10, None)]


def test_concurrent_principals_and_tenants_send_only_secured_columns(monkeypatch):
    original = native._invoke
    captured = []
    lock = threading.Lock()

    def inspect(payload, config, check_budget):
        request = json.loads(payload)
        with lock:
            captured.append(request)
        return original(payload, config, check_budget)

    monkeypatch.setattr(native, "_invoke", inspect)
    plan = plan_lookups(secured(MANAGERS, OWNERS), BY_REGION)
    assert plan is not None

    def run(user, tenant):
        inputs = data()
        if tenant == "tenant-b":
            inputs["fact"] = Dataset.from_records("physical-facts", [
                {**row, "physical_amount": row["physical_amount"] * 2}
                for row in inputs["fact"].rows])
        return values(materialize_lookups(plan, inputs, principal=who(user, tenant)))

    with ThreadPoolExecutor(max_workers=4) as pool:
        futures = [pool.submit(run, user, tenant)
                   for user, tenant in [("alice", "tenant-a"), ("bob", "tenant-a"),
                                        ("carol", "tenant-b"), ("alice", "tenant-b")]]
        results = [f.result() for f in futures]
    assert results == [[("North", Decimal("10.1250")), ("West", Decimal("100.0000"))],
                       [], [], [("North", Decimal("20.2500")), ("West", Decimal("200.0000"))]]
    assert len(captured) == 4
    for request in captured:
        text = json.dumps(request)
        assert all(name not in text for name in ("alice", "bob", "carol", "tenant-a", "tenant-b"))
        assert all(table["width"] == 3 for table in request["tables"])
        fact_rows = request["tables"][0]["rows"]
        lookup_rows = request["tables"][1]["rows"]
        amounts = {cell["value"] for row in fact_rows for cell in row if cell["type"] == "decimal"}
        labels = {cell["value"] for row in lookup_rows for cell in row if cell["type"] == "string"
                  and cell["value"] in {"North", "South", "West"}}
        assert (amounts, labels) in [
            ({"10.1250", "4.0001", "100.0000", "5.0000", "7.0000"}, {"North", "West"}),
            ({"20.2500", "8.0002", "200.0000", "10.0000", "14.0000"}, {"North", "West"}),
            ({"20.2500"}, set()), (set(), {"South"})]


@pytest.mark.parametrize("value", [float("nan"), float("inf"), Decimal("NaN"), Decimal("Infinity"),
                                    [], {}, {1}, (1,), complex(1), Decimal("1e513"), 2**4000,
                                    time(1, tzinfo=UTC), "\ud800"])
def test_unsupported_scalars_fail_closed(monkeypatch, value):
    invoke = Mock(side_effect=AssertionError("Worker must not run."))
    monkeypatch.setattr(native, "_invoke", invoke)
    with pytest.raises(native.RustRelationshipError):
        materialize_lookups(make_plan(), tables([fact(value, 10)], [dim(1, "North")]))
    invoke.assert_not_called()


@pytest.mark.parametrize("limit,value", [("MAX_ROWS", 1), ("MAX_CELLS", 1), ("MAX_WIDTH", 1),
                                          ("MAX_WORK", 1), ("MAX_MEMORY", 1),
                                          ("MAX_CELL_BYTES", 1), ("MAX_BYTES", 256)])
def test_admission_budgets_precede_worker(monkeypatch, limit, value):
    monkeypatch.setattr(native, limit, value)
    invoke = Mock(side_effect=AssertionError("Worker must not run."))
    monkeypatch.setattr(native, "_invoke", invoke)
    with pytest.raises(native.RustRelationshipError):
        materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North")]))
    invoke.assert_not_called()


def test_missing_binary_never_uses_python(monkeypatch):
    monkeypatch.delenv("DATAVIZ_RELATIONSHIP_BINARY")
    with pytest.raises(native.RustRelationshipError, match="unavailable"):
        materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North")]))


@pytest.mark.parametrize("mutation", ["wrong_value", "wrong_alias", "missing", "extra", "wrong_key",
                                       "bool_ordinal", "wrong_source", "invalid", "duplicate", "error"])
def test_untrusted_replies_rejected(monkeypatch, mutation):
    original = native._invoke

    def corrupt(payload, config, check_budget):
        response = json.loads(original(payload, config, check_budget))
        if mutation == "wrong_value":
            response["rows"][0]["values"][1]["value"] = "forged"
        elif mutation == "wrong_alias":
            response["columns"].reverse()
        elif mutation == "missing":
            response["rows"].clear()
        elif mutation == "extra":
            response["rows"].append(response["rows"][0])
        elif mutation == "wrong_key":
            response["rows"][0]["fact"] = 99
        elif mutation == "bool_ordinal":
            response["rows"][0]["sources"][1] = False
        elif mutation == "wrong_source":
            response["rows"][0]["sources"][1] = 1
        elif mutation == "invalid":
            return b"{"
        elif mutation == "duplicate":
            return b'{"protocol":1,"protocol":1}'
        elif mutation == "error":
            return b'{"protocol":1,"status":"error"}'
        return json.dumps(response).encode()

    monkeypatch.setattr(native, "_invoke", corrupt)
    with pytest.raises(native.RustRelationshipError):
        materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North"), dim(2, "South")]))


def test_shadow_success_runs_actual_binary(monkeypatch, caplog):
    expected = Dataset("fact", ("__lookup_0", "__lookup_1"),
                       ({"__lookup_0": 10, "__lookup_1": "North"},))
    monkeypatch.setattr(relationships_module, "_materialize_lookups_python", Mock(return_value=expected))
    monkeypatch.setenv("DATAVIZ_RELATIONSHIP_MODE", "shadow")
    with caplog.at_level("INFO", logger=native.__name__):
        assert materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North")])) is expected
    assert [r.getMessage() for r in caplog.records] == ["relationship_shadow status=match"]


class Pipe:
    def __init__(self, *, flood=False):
        self.closed = False
        self.flood = flood

    def write(self, data):
        return len(data)

    def read(self, count):
        return b"x" * count if self.flood else b""

    def close(self):
        self.closed = True


class Process:
    def __init__(self, *, flood=False, code=None):
        self.stdin = Pipe()
        self.stdout = Pipe(flood=flood)
        self.returncode = code
        self.killed = False

    def poll(self):
        return self.returncode

    def wait(self, timeout=None):
        if self.returncode is None:
            if timeout is None:
                self.returncode = -1
            else:
                threading.Event().wait(timeout)
                raise subprocess.TimeoutExpired("synthetic", timeout)
        return self.returncode

    def kill(self):
        self.killed = True
        self.returncode = -1


@pytest.mark.parametrize("scenario", ["crash", "timeout", "flood", "cancel"])
def test_process_cleanup_and_cancellation(monkeypatch, scenario):
    process = Process(flood=scenario == "flood", code=7 if scenario == "crash" else None)
    monkeypatch.setattr(native.subprocess, "Popen", Mock(return_value=process))
    error = RuntimeError("cancelled")
    count = 0

    def check():
        nonlocal count
        count += 1
        if scenario == "cancel" and count > 1:
            raise error

    config = native.RustRelationshipConfig("rust", BINARY, timeout_seconds=0.03)
    with pytest.raises((native.RustRelationshipError, RuntimeError)) as caught:
        native._invoke(b"{}", config, check)
    if scenario == "cancel":
        assert caught.value is error
    assert process.killed == (scenario != "crash")
    assert process.stdin.closed and process.stdout.closed


def test_budget_cancellation_in_real_caller_prevents_worker(monkeypatch):
    error = RuntimeError("cancelled")
    invoke = Mock(side_effect=AssertionError("Worker must not run."))
    monkeypatch.setattr(native, "_invoke", invoke)
    with pytest.raises(RuntimeError) as caught:
        materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North")]),
                            check_budget=Mock(side_effect=error))
    assert caught.value is error
    invoke.assert_not_called()


@pytest.mark.parametrize("scenario", ["crash", "timeout", "flood", "wrong_values", "cancel"])
def test_real_adversarial_worker_cleanup(monkeypatch, scenario):
    example = BINARY.parent / "examples/adversarial_worker.exe"
    assert example.is_file(), "Build the locked adversarial_worker example before these tests."
    scratch = ROOT / ".cache/test_runs/rust-completion-wave6/relationship-runtime"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="worker-", dir=scratch) as directory:
        worker = Path(directory) / f"{scenario}.exe"
        shutil.copyfile(example, worker)
        config = native.RustRelationshipConfig("rust", worker, timeout_seconds=0.1)
        monkeypatch.setattr(native.RustRelationshipConfig, "from_environment", lambda: config)
        original = native.subprocess.Popen
        processes = []

        def launch(*args, **kwargs):
            process = original(*args, **kwargs)
            if process.args == [str(worker)]:
                processes.append(process)
            return process

        monkeypatch.setattr(native.subprocess, "Popen", launch)
        cancelled = RuntimeError("cancelled")

        def check():
            if scenario == "cancel" and processes:
                raise cancelled

        with pytest.raises((native.RustRelationshipError, RuntimeError)) as caught:
            materialize_lookups(make_plan(), tables([fact(1, 10)], [dim(1, "North")]),
                                check_budget=check)
        if scenario == "cancel":
            assert caught.value is cancelled
        assert len(processes) == 1
        assert processes[0].poll() is not None
        assert processes[0].stdin.closed and processes[0].stdout.closed


def test_python_and_shadow_ignore_unusable_native_configuration(monkeypatch, caplog):
    result = Dataset("oracle", (), ())
    monkeypatch.setattr(relationships_module, "_materialize_lookups_python", Mock(return_value=result))
    monkeypatch.setenv("DATAVIZ_RELATIONSHIP_BINARY", "relative.exe")
    for mode in ("python", "shadow"):
        monkeypatch.setenv("DATAVIZ_RELATIONSHIP_MODE", mode)
        with caplog.at_level("INFO", logger=native.__name__):
            assert materialize_lookups(make_plan(), tables([], [])) is result
    assert [r.getMessage() for r in caplog.records] == ["relationship_shadow status=native_error"]


def test_native_bidirectional_and_one_to_many_functional_lookups():
    entities = [
        Entity("fact", [Field("key", source_column="fk"), Field("part"),
                        Field("value", source_column="physical_value")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"),
                       Field("label", source_column="physical_label")]),
    ]
    select = [SelectItem(Expression(kind="field_ref", entity="fact", name="value"), "value"),
              SelectItem(Expression(kind="field_ref", entity="dim", name="label"), "label")]
    inputs = tables([fact(1, 10), fact(2, 20)], [dim(1, "North")])
    for rel in (
        Relationship("both", "fact", ["key", "part"], "dim", ["key", "part"], cross_filter="both"),
        Relationship("o2m", "dim", ["key", "part"], "fact", ["key", "part"], cardinality="one_to_many"),
    ):
        plan = plan_lookups(SemanticModel(MODEL_SCHEMA_VERSION, "synthetic", entities=entities,
                                          relationships=[rel]), QuerySpec("fact", select=select))
        assert plan is not None
        assert values(materialize_lookups(plan, inputs)) == [(10, "North"), (20, None)]


def test_rust_bridge_semijoin_wire_contract_column_minimization_and_verification(monkeypatch):
    entities = [
        Entity("fact", [Field("key", source_column="fk"), Field("value", source_column="physical_value")]),
        Entity("tags", [Field("key", source_column="tk"), Field("tag", source_column="raw_tag")]),
    ]
    model = SemanticModel(MODEL_SCHEMA_VERSION, "m2m-wire", entities=entities, relationships=[
        Relationship("m2m", "fact", ["key"], "tags", ["key"], cardinality="many_to_many"),
    ])
    query = QuerySpec(
        "fact",
        select=[SelectItem(Expression(kind="field_ref", entity="fact", name="value"), "value")],
        filters=[Predicate("eq", Expression(kind="field_ref", entity="tags", name="tag"), ["Promo"])],
    )
    plan = plan_lookups(model, query)
    assert plan is not None
    inputs = {
        "fact": Dataset.from_records("fact", [
            {"fk": 1, "physical_value": 10}, {"fk": 1, "physical_value": 20}, {"fk": 2, "physical_value": 30}]),
        "tags": Dataset.from_records("tags", [
            {"tk": 1, "raw_tag": "Promo"}, {"tk": 1, "raw_tag": "Promo"}, {"tk": 2, "raw_tag": "Other"}]),
    }
    captured = []

    def stub_invoke(payload, config, check_budget):
        request = json.loads(payload)
        captured.append(request)
        return json.dumps({
            "protocol": 1,
            "status": "ok",
            "columns": ["__lookup_0"],
            "rows": [
                {"fact": 0, "sources": [0, None], "values": [{"type": "int", "value": "10"}]},
                {"fact": 1, "sources": [1, None], "values": [{"type": "int", "value": "20"}]},
            ],
        }).encode()

    monkeypatch.setattr(native, "_invoke", stub_invoke)
    result = materialize_lookups(plan, inputs)
    assert values(result) == [(10,), (20,)]
    assert len(captured) == 1
    assert "Promo" not in json.dumps(captured[0])
    assert captured[0]["tables"][1] == {
        "width": 1,
        "rows": [[{"type": "int", "value": "1"}], [{"type": "int", "value": "1"}]],
    }
    assert captured[0]["joins"] == [{
        "table": 1, "from": [1], "to": [0],
        "one_to_one": False, "secured": True, "semijoin": True, "child_unique": False,
    }]

    def forged_source(payload, config, check_budget):
        return json.dumps({
            "protocol": 1,
            "status": "ok",
            "columns": ["__lookup_0"],
            "rows": [
                {"fact": 0, "sources": [0, 0], "values": [{"type": "int", "value": "10"}]},
                {"fact": 1, "sources": [1, None], "values": [{"type": "int", "value": "20"}]},
            ],
        }).encode()

    monkeypatch.setattr(native, "_invoke", forged_source)
    with pytest.raises(native.RustRelationshipError, match="provenance"):
        materialize_lookups(plan, inputs)


def test_native_semijoin_bidirectional_and_many_to_many():
    entities = [
        Entity("fact", [Field("key", source_column="fk"), Field("part"),
                        Field("value", source_column="physical_value")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"),
                       Field("label", source_column="physical_label")]),
        Entity("tags", [Field("key", source_column="tk"), Field("part"), Field("tag", source_column="raw_tag")]),
    ]
    model = SemanticModel(MODEL_SCHEMA_VERSION, "native-semijoin", entities=entities, relationships=[
        Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"], cross_filter="both"),
        Relationship("dim_tags", "dim", ["key", "part"], "tags", ["key", "part"], cardinality="many_to_many"),
    ])
    inputs = {
        **tables([fact(1, 10), fact(1, 20), fact(2, 30)], [dim(1, "North"), dim(2, "South")]),
        "tags": Dataset.from_records("tags", [
            {"tk": 1, "part": "a", "raw_tag": "Promo"},
            {"tk": 1, "part": "a", "raw_tag": "Promo"},
            {"tk": 2, "part": "a", "raw_tag": "Other"},
        ]),
    }
    m2m_query = QuerySpec(
        "fact",
        select=[SelectItem(Expression(kind="field_ref", entity="dim", name="label"), "label"),
                SelectItem(Expression(kind="field_ref", entity="fact", name="value"), "value")],
        filters=[Predicate("eq", Expression(kind="field_ref", entity="tags", name="tag"), ["Promo"])],
    )
    m2m_plan = plan_lookups(model, m2m_query)
    assert m2m_plan is not None
    assert values(materialize_lookups(m2m_plan, inputs)) == [("North", 10), ("North", 20)]

    rev_query = QuerySpec(
        "dim",
        select=[SelectItem(Expression(kind="field_ref", entity="dim", name="label"), "label")],
        filters=[Predicate("eq", Expression(kind="field_ref", entity="fact", name="value"), [10])],
    )
    rev_plan = plan_lookups(model, rev_query)
    assert rev_plan is not None
    assert values(materialize_lookups(rev_plan, inputs)) == [("North",)]
