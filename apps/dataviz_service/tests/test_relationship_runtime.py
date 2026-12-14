
import copy
import math
import time
from dataclasses import replace
from datetime import UTC, datetime
from decimal import Decimal
from unittest.mock import patch

import pandas as pd
import pytest

from apps.dataviz_service.runtime import relationships
from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    QueryDeadlineExceededError,
    QueryResultTooLargeError,
)
from apps.dataviz_service.runtime.errors import (
    QueryInputTooLargeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.query_planner import PolicyViolationError, QueryPlanner
from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.tests.test_dataset_snapshots import snapshot_store
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QueryPolicy, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    Relationship,
    RLSIntent,
    SemanticModel,
)


def ref(entity, name):
    return Expression(kind="field_ref", entity=entity, name=name)


def model_for(*, relationships=None, rls=False):
    return SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="lookup-test", entities=[
        Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"),
                        Field("amount", source_column="physical_amount")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name")]),
    ], relationships=relationships if relationships is not None else [
        Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"])],
        metrics=[Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), entity="fact")],
        rls_intents=[RLSIntent("policy", "fact", Expression(kind="literal", value=True))] if rls else [])


def inputs():
    return {
        "fact": Dataset.from_records("physical-facts", [
            {"fk": 1, "part": "a", "name": "fact-A", "physical_amount": Decimal("10.1250")},
            {"fk": 1, "part": "a", "name": "fact-B", "physical_amount": Decimal("20.2500")},
            {"fk": 1, "part": "b", "name": "fact-C", "physical_amount": Decimal("4.0001")},
            {"fk": 99, "part": "a", "name": "unmatched", "physical_amount": Decimal("5.0000")},
            {"fk": None, "part": "a", "name": "null", "physical_amount": Decimal("7.0000")},
        ]),
        "dim": Dataset.from_records("physical-dimensions", [
            {"pk": 1, "part": "a", "name": "North"},
            {"pk": 1, "part": "b", "name": "South"},
            {"pk": None, "part": "a", "name": "must-not-match"},
            {"pk": None, "part": "a", "name": "also-null"},
        ]),
    }


def grouped(**changes):
    query = QuerySpec("fact", select=[SelectItem(ref("dim", "name"), "region"),
        SelectItem(Expression(kind="measure_ref", name="total"), "total")],
        group_by=[ref("dim", "name")])
    return replace(query, **changes)


def evaluate(model, query, datasets):
    plan = plan_lookups(model, query)
    assert plan is not None
    return QueryExecutor().execute(plan.query, materialize_lookups(plan, datasets))


def bound_store(tmp_path, *, model=None, datasets=None):
    row = version(1, 0)
    row["semantic_model"] = (model or model_for()).to_dict()
    row["checksum"] = pg._publication_ir_payload(
        row["semantic_model"], row["presentation_ir"], row["interaction_ir"])[1]
    row["datasets"] = pg._serialize_datasets(datasets or inputs())
    store, cursor, backend = snapshot_store(tmp_path, [row])
    store.backfill_dataset_snapshots("tenant", "v1")
    backend.downloads = 0
    return store, cursor, backend


def test_grouped_fact_totals_composite_keys_null_unmatched_and_decimal():
    result = evaluate(model_for(), grouped(), inputs())
    assert result.rows == ({"region": "North", "total": Decimal("30.3750")},
                           {"region": "South", "total": Decimal("4.0001")},
                           {"region": None, "total": Decimal("12.0000")})
    assert sum(row["total"] for row in result.rows) == Decimal("46.3751")


def test_dimension_filter_selections_and_fact_filter_preserve_single_direction():
    query = grouped(selections=[Predicate("eq", ref("dim", "name"), ["North"])],
                    filters=[Predicate("ne", ref("fact", "name"), ["fact-A"])])
    assert evaluate(model_for(), query, inputs()).rows == ({"region": "North", "total": Decimal("20.2500")},)
    reverse = replace(query, from_datasource="dim")
    with pytest.raises(UnknownFieldError, match="single-direction"):
        plan_lookups(model_for(), reverse)


def test_qualified_same_named_columns_never_alias_and_sort_alias_works():
    query = QuerySpec("fact", select=[SelectItem(ref("fact", "name"), "fact_name"),
        SelectItem(ref("dim", "name"), "dim_name")],
        sort_by=[SortKey(ref("", "fact_name"))])
    rows = evaluate(model_for(), query, inputs()).rows
    assert rows[0] == {"fact_name": "fact-A", "dim_name": "North"}
    assert rows[-1] == {"fact_name": "unmatched", "dim_name": None}
    with pytest.raises(UnknownFieldError, match="resolved relationship"):
        QueryExecutor().execute(query, Dataset.from_records("fact", [{"name": "wrong"}]))


def test_duplicate_lookup_keys_reject_before_aggregate_fanout():
    data = inputs()
    data["dim"] = replace(data["dim"], rows=(*data["dim"].rows, data["dim"].rows[0]))
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        evaluate(model_for(), grouped(), data)


def test_one_to_one_checks_both_sides():
    model = model_for()
    model = replace(model, relationships=[replace(model.relationships[0], cardinality="one_to_one")])
    with pytest.raises(RuntimeMaterializationError, match="Duplicate fact"):
        evaluate(model, grouped(), inputs())
    data = inputs()
    data["fact"] = replace(data["fact"], rows=data["fact"].rows[1:])
    assert sum(r["total"] for r in evaluate(model, grouped(), data).rows) == Decimal("36.2501")


@pytest.mark.parametrize("change, message", [
    ({"active": False}, "one active"),
    ({"cardinality": "many_to_many"}, "Projecting, grouping, or sorting"),
    ({"cardinality": "one_to_many"}, "single-direction"),
])
def test_unsupported_relationship_semantics(change, message):
    model = model_for()
    model = replace(model, relationships=[replace(model.relationships[0], **change)])
    with pytest.raises(UnknownFieldError, match=message):
        plan_lookups(model, grouped())


def test_ambiguous_cycles_and_inactive_edges():
    model = model_for()
    duplicate = replace(model.relationships[0], name="alternate")
    with pytest.raises(UnknownFieldError, match="Ambiguous or cyclic"):
        plan_lookups(replace(model, relationships=[*model.relationships, duplicate]), grouped())
    assert evaluate(replace(model, relationships=[*model.relationships, replace(duplicate, active=False)]),
                    grouped(), inputs()).rows[0]["total"] == Decimal("30.3750")
    reverse = Relationship("reverse", "dim", ["key"], "fact", ["key"])
    with pytest.raises(UnknownFieldError, match="Ambiguous or cyclic"):
        plan_lookups(replace(model, relationships=[*model.relationships, reverse]), grouped())
    self_loop = Relationship("loop", "fact", ["key"], "fact", ["key"])
    with pytest.raises(UnknownFieldError, match="Ambiguous or cyclic"):
        plan_lookups(replace(model, relationships=[*model.relationships, self_loop]), grouped())


def test_lookup_aggregates_fail_closed_and_rls_policies_are_never_dropped():
    query = grouped(select=[SelectItem(Expression(kind="agg", name="count", children=[ref("dim", "name")]), "n")])
    with pytest.raises(UnknownFieldError, match="fact fields"):
        plan_lookups(model_for(), query)
    plan = plan_lookups(model_for(rls=True), grouped())
    assert set(plan.secured) == {"fact"}
    both = replace(model_for(rls=True), relationships=[replace(model_for().relationships[0], cross_filter="both")],
                   rls_intents=[RLSIntent("policy", "dim", Expression(kind="literal", value=True))])
    both_plan = plan_lookups(both, grouped())
    assert both_plan is not None and set(both_plan.secured) == {"dim"}
    cyclic = replace(both, relationships=[
        *both.relationships, Relationship("reverse", "dim", ["key"], "fact", ["key"])])
    with pytest.raises(SemanticRLSUnavailableError, match="propagation path"):
        plan_lookups(cyclic, grouped())


def test_postgres_execute_query_real_bound_parquet_fake_transaction(tmp_path):
    store, cursor, backend = bound_store(tmp_path)
    store._duckdb_executor = DuckDBQueryExecutor(limits=DuckDBLimits(max_result_rows=1000))
    with patch.object(store, "lifecycle_lease", wraps=store.lifecycle_lease) as lease:
        result = store.execute_query("tenant", "v1", grouped())
    assert result.rows == evaluate(model_for(), grouped(), inputs()).rows
    assert backend.downloads == 2
    assert set(cursor.bindings) == {("v1", "fact"), ("v1", "dim")}
    lease.assert_called_once()
    assert store.execute_query("tenant", "v1", grouped(limit=1)).rows == result.rows[:1]


@pytest.mark.parametrize("entity", ["fact", "dim"])
def test_all_input_caps_checked_before_any_download_and_limit_does_not_hide_overflow(tmp_path, entity):
    store, _, backend = bound_store(tmp_path)
    store._max_query_rows = 4 if entity == "fact" else 3
    if entity == "dim":
        data = inputs()
        data["fact"] = replace(data["fact"], rows=data["fact"].rows[:2])
        store, _, backend = bound_store(tmp_path, datasets=data)
        store._max_query_rows = 3
    with pytest.raises(QueryInputTooLargeError, match=f"input '{entity}'"):
        store.execute_query("tenant", "v1", grouped(limit=1))
    assert backend.downloads == 0


def test_result_budget_applies_to_each_window(tmp_path):
    store, _, _ = bound_store(tmp_path)
    store._duckdb_executor = DuckDBQueryExecutor(limits=DuckDBLimits(max_result_rows=2))
    window = store.execute_query("tenant", "v1", grouped(limit=1))
    assert len(window.rows) == 1 and window.has_more
    for unbounded in (grouped(), grouped(limit=3)):
        with pytest.raises(QueryResultTooLargeError, match="max_result_rows"):
            store.execute_query("tenant", "v1", unbounded)


def test_binding_digest_and_qualified_shape_rejected_before_io(tmp_path):
    store, cursor, backend = bound_store(tmp_path)
    cursor.bindings["v1", "dim"] = (cursor.bindings["v1", "dim"][0], "tampered")
    with pytest.raises(RuntimeMaterializationError, match="binding digest"):
        store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0


def test_store_rls_denial_before_object_io(tmp_path):
    store, _, backend = bound_store(tmp_path, model=model_for(rls=True))
    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant", "v1", grouped())
    principal = Principal(id="reader", tenant_id="tenant", issuer="synthetic",
                          audiences=frozenset({"test"}), expires_at=datetime(2099, 1, 1, tzinfo=UTC))
    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant", "v1", grouped(), principal=principal.model_copy(update={"tenant_id": "other"}))
    assert backend.downloads == 0
    assert store.execute_query("tenant", "v1", grouped(), principal=principal).rows == evaluate(
        model_for(), grouped(), inputs()).rows


def test_single_table_query_does_not_activate_relationships():
    model = model_for()
    invalid = replace(model.relationships[0], cross_filter="both")
    query = QuerySpec("fact", select=[SelectItem(ref("fact", "name"))])
    assert plan_lookups(replace(model, relationships=[invalid]), query) is None
    assert QueryExecutor(model).execute(query, inputs()["fact"]).rows[0] == {"name": "fact-A"}


def test_store_dimension_filter_without_dimension_projection(tmp_path):
    store, _, _ = bound_store(tmp_path)
    query = grouped(select=[grouped().select[1]], group_by=[],
                    filters=[Predicate("eq", ref("dim", "name"), ["North"])])
    assert store.execute_query("tenant", "v1", query).rows == ({"total": Decimal("30.3750")},)


def test_store_decimal128_sum_does_not_round_to_default_context(tmp_path):
    data = inputs()
    data["fact"] = replace(data["fact"], rows=(
        {**data["fact"].rows[0], "physical_amount": Decimal("1234567890123456789012345678.12")},
        {**data["fact"].rows[1], "physical_amount": Decimal("0.01")},
    ))
    store, _, _ = bound_store(tmp_path, datasets=data)
    assert store.execute_query("tenant", "v1", grouped()).rows == (
        {"region": "North", "total": Decimal("1234567890123456789012345678.13")},)


@pytest.mark.parametrize("dimension_key", [pd.Timestamp(datetime(2026, 1, 2)), datetime(2026, 1, 2, tzinfo=UTC)])
def test_timestamp_key_metadata_mismatch_rejected_before_download(tmp_path, dimension_key):
    data = inputs()
    data["fact"] = replace(data["fact"], rows=({**data["fact"].rows[0], "fk": datetime(2026, 1, 2)},))
    data["dim"] = replace(data["dim"], rows=({**data["dim"].rows[0], "pk": dimension_key},))
    store, _, backend = bound_store(tmp_path, datasets=data)
    with pytest.raises(RuntimeMaterializationError, match="identical physical types"):
        store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0


@pytest.mark.parametrize("budget", ["rows", "bytes"])
def test_relationship_inputs_share_one_admission_budget(tmp_path, budget):
    store, _, backend = bound_store(tmp_path)
    if budget == "rows":
        store._max_query_rows = 5
    else:
        store._snapshot_storage.max_snapshot_bytes = max(
            sum(file.bytes for file in store._snapshot_query_metadata("tenant", "v1", entity)["snapshot_manifest"].files)
            for entity in ("fact", "dim"))
    with pytest.raises(QueryInputTooLargeError, match="combined"):
        store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0


def test_decimal_average_is_independent_of_unrelated_projections_and_matches_single_table(tmp_path):
    store, _, _ = bound_store(tmp_path)
    average = SelectItem(Expression(kind="agg", name="avg", children=[ref("fact", "amount")]), "average")
    query = QuerySpec("fact", select=[average], filters=[
        Predicate("in", ref("fact", "name"), ["fact-A", "fact-B", "fact-C"]),
        Predicate("ne", ref("dim", "name"), ["unused"])])
    small = store.execute_query("tenant", "v1", query).rows[0]["average"]
    literals = [SelectItem(Expression(kind="literal", value=1), f"unused_{index}") for index in range(200)]
    padded = store.execute_query("tenant", "v1", replace(query, select=[average, *literals])).rows[0]["average"]
    physical = Dataset.from_records("fact", [{"amount": row["physical_amount"]} for row in inputs()["fact"].rows[:3]])
    single = QueryExecutor().execute(QuerySpec("fact", select=[average]), physical).rows[0]["average"]
    assert small == padded == single


def test_single_table_decimal_sum_is_exact_and_enforces_its_precision_budget():
    query = QuerySpec("fact", select=[SelectItem(Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), "sum")])
    data = Dataset.from_records("fact", [{"amount": Decimal("9" * 38)}, {"amount": Decimal("1")}])
    assert QueryExecutor().execute(query, data).rows == ({"sum": Decimal("1" + "0" * 38)},)
    excessive = Dataset.from_records("fact", [{"amount": Decimal("1E+128")}, {"amount": Decimal("1")}])
    with pytest.raises(UnknownFieldError, match="precision budget"):
        QueryExecutor().execute(query, excessive)


def test_key_type_and_byte_budget_rejected_before_download(tmp_path):
    data = inputs()
    data["dim"] = replace(data["dim"], rows=tuple({**r, "pk": str(r["pk"])} for r in data["dim"].rows))
    store, _, backend = bound_store(tmp_path, datasets=data)
    with pytest.raises(RuntimeMaterializationError, match="identical physical types"):
        store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0
    store._snapshot_storage.max_snapshot_bytes = 1
    with pytest.raises(QueryInputTooLargeError, match="byte budget"):
        store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0


def test_cooperative_deadline_never_returns_expired_result(tmp_path):
    store, _, backend = bound_store(tmp_path)
    store._duckdb_executor = DuckDBQueryExecutor(limits=DuckDBLimits(deadline_seconds=1))
    with patch.object(pg.time, "monotonic", side_effect=[0, 2]):
        with pytest.raises(QueryDeadlineExceededError, match="deadline"):
            store.execute_query("tenant", "v1", grouped())
    assert backend.downloads == 0


HOP = Relationship("hop", "dim", ["region"], "region", ["id"])


def chain_model(*hops):
    model = model_for()
    dim, = (entity for entity in model.entities if entity.name == "dim")
    return replace(model, entities=[
        *(entity for entity in model.entities if entity.name != "dim"),
        Entity("dim", [*dim.fields, Field("region", source_column="region_fk")]),
        Entity("region", [Field("id", source_column="rid"), Field("label")]),
    ], relationships=[*model.relationships, *(hops or (HOP,))])


def chain_inputs(regions=None):
    data = inputs()
    links = [10, None, 10, 77]
    data["dim"] = Dataset.from_records("physical-dimensions", [
        {**row, "region_fk": link} for row, link in zip(data["dim"].rows, links, strict=True)])
    data["region"] = Dataset.from_records("physical-regions", regions or [
        {"rid": 10, "label": "East"}, {"rid": 20, "label": "Unused"}, {"rid": None, "label": "null-region"}])
    return data


BY_LABEL = QuerySpec("fact", select=[SelectItem(ref("region", "label"), "label"),
    SelectItem(Expression(kind="measure_ref", name="total"), "total")], group_by=[ref("region", "label")])
FACT_SUM = Decimal("46.3751")


def on_duckdb(tmp_path, monkeypatch, model, datasets, query):
    def unreachable(*_, **__):
        raise AssertionError("DuckDB relationship query fell back to Python.")

    store, _, backend = bound_store(tmp_path, model=model, datasets=datasets)
    store._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    monkeypatch.setattr(relationships, "materialize_lookups", unreachable)
    try:
        return store.execute_query("tenant", "v1", query)
    finally:
        store._duckdb_executor.close()


def test_two_hop_chain_matches_in_both_engines_without_inflating_totals(tmp_path, monkeypatch):
    plan = plan_lookups(chain_model(), BY_LABEL)
    assert [r.name for r in plan.relationships] == ["lookup", "hop"]
    expected = ({"label": "East", "total": Decimal("30.3750")}, {"label": None, "total": Decimal("16.0001")})
    python = evaluate(chain_model(), BY_LABEL, chain_inputs())
    duck = on_duckdb(tmp_path, monkeypatch, chain_model(), chain_inputs(), BY_LABEL)
    assert python.rows == duck.rows == expected
    assert sum(row["total"] for row in duck.rows) == FACT_SUM


def test_two_hop_filter_on_remote_dimension_and_mixed_projection(tmp_path, monkeypatch):
    query = QuerySpec("fact", select=[SelectItem(ref("fact", "name"), "fact"),
        SelectItem(ref("dim", "name"), "dim"), SelectItem(ref("region", "label"), "label")],
        filters=[Predicate("eq", ref("region", "label"), ["East"])], sort_by=[SortKey(ref("", "fact"))])
    expected = ({"fact": "fact-A", "dim": "North", "label": "East"},
                {"fact": "fact-B", "dim": "North", "label": "East"})
    assert evaluate(chain_model(), query, chain_inputs()).rows == expected
    assert on_duckdb(tmp_path, monkeypatch, chain_model(), chain_inputs(), query).rows == expected


def test_duplicate_key_at_second_hop_rejects_in_both_engines(tmp_path, monkeypatch):
    regions = [{"rid": 10, "label": "East"}, {"rid": 10, "label": "Echo"}]
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        evaluate(chain_model(), BY_LABEL, chain_inputs(regions))
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        on_duckdb(tmp_path, monkeypatch, chain_model(), chain_inputs(regions), BY_LABEL)


@pytest.mark.parametrize("hops, error, message", [
    ((Relationship("hop", "region", ["id"], "dim", ["region"]),), UnknownFieldError, "single-direction"),
    ((replace(HOP, cardinality="many_to_many"),), UnknownFieldError, "Projecting, grouping, or sorting"),
    ((replace(HOP, cardinality="one_to_many"),), UnknownFieldError, "single-direction"),
    ((replace(HOP, active=False),), UnknownFieldError, "one active"),
    ((HOP, Relationship("shortcut", "fact", ["part"], "region", ["label"])), UnknownFieldError, "Ambiguous"),
    ((HOP, replace(HOP, name="parallel")), UnknownFieldError, "Ambiguous"),
], ids=["reversed", "many_to_many", "one_to_many", "inactive", "cycle", "parallel"])
def test_unsupported_multi_hop_shapes_fail_closed(hops, error, message):
    with pytest.raises(error, match=message):
        plan_lookups(chain_model(*hops), BY_LABEL)


def test_lookup_depth_and_aggregate_budgets():
    names = [f"level{i}" for i in range(relationships.MAX_LOOKUP_DEPTH + 2)]
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="deep", entities=[
        Entity(name, [Field("key"), Field("next"), Field("amount")]) for name in names],
        relationships=[Relationship(f"r{i}", a, ["next"], b, ["key"]) for i, (a, b) in enumerate(zip(names, names[1:]))])
    total = SelectItem(Expression(kind="agg", name="sum", children=[ref(names[0], "amount")]), "total")

    def query(owner):
        return QuerySpec(names[0], select=[SelectItem(ref(owner, "key"), "k"), total], group_by=[ref(owner, "key")])

    assert len(plan_lookups(model, query(names[-2])).relationships) == relationships.MAX_LOOKUP_DEPTH
    with pytest.raises(UnknownFieldError, match="depth budget"):
        plan_lookups(model, query(names[-1]))
    lookup_sum = QuerySpec("fact", select=[SelectItem(Expression(kind="agg", name="count", children=[
        ref("region", "label")]), "n")])
    with pytest.raises(UnknownFieldError, match="fact fields"):
        plan_lookups(chain_model(), lookup_sum)
    star = [f"dim{i}" for i in range(relationships.MAX_LOOKUP_JOINS + 1)]
    wide = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="star", entities=[
        Entity("hub", [Field(name) for name in star]), *(Entity(name, [Field("key")]) for name in star)],
        relationships=[Relationship(name, "hub", [name], name, ["key"]) for name in star])

    def projected(count):
        return QuerySpec("hub", select=[SelectItem(ref(name, "key"), name) for name in star[:count]])

    assert len(plan_lookups(wide, projected(relationships.MAX_LOOKUP_JOINS)).relationships) == 32
    with pytest.raises(UnknownFieldError, match="join budget"):
        plan_lookups(wide, projected(len(star)))


def test_duckdb_relationship_stages_share_one_absolute_deadline(tmp_path, monkeypatch):
    store, _, backend = bound_store(tmp_path, model=chain_model(), datasets=chain_inputs())
    duck = DuckDBQueryExecutor(work_dir=tmp_path / "worker", limits=DuckDBLimits(deadline_seconds=20))
    store._duckdb_executor = duck
    original, staging, seen = duck.execute_relationships, store._snapshot_storage.query_files, []
    monkeypatch.setattr(relationships, "materialize_lookups", None)

    def stage(*args, **kwargs):
        seen.append(kwargs["deadline"])
        return staging(*args, **kwargs)

    monkeypatch.setattr(store._snapshot_storage, "query_files", stage)
    try:
        for requested in (time.monotonic() + 10, time.monotonic() + 3600):
            seen.clear()
            monkeypatch.setattr(duck, "execute_relationships", lambda **kw: original(**(kw | {"deadline": requested})))
            started = time.monotonic()
            assert sum(r["total"] for r in store.execute_query("tenant", "v1", BY_LABEL).rows) == FACT_SUM
            finished = time.monotonic()
            assert len(seen) == 3 and len(set(seen)) == 1
            assert seen[0] == requested or started + 20 <= seen[0] <= finished + 20 < requested
        downloads = backend.downloads
        monkeypatch.setattr(duck, "execute_relationships", lambda **kw: original(**(kw | {"deadline": time.monotonic() - 1})))
        with pytest.raises(QueryDeadlineExceededError):
            store.execute_query("tenant", "v1", BY_LABEL)
        assert backend.downloads == downloads
        for invalid in (math.nan, math.inf, True):
            with pytest.raises(ValueError, match="monotonic"):
                duck._resolve_deadline(invalid)
    finally:
        duck.close()


def test_existing_query_policy_precedes_binding_backed_execution(tmp_path):
    store, _, backend = bound_store(tmp_path)
    planner = QueryPlanner(QueryPolicy(allowed_datasources=frozenset({"fact"}),
        allowed_fields=frozenset({"name"}), max_limit=1000))
    planned = planner.plan(grouped(limit=2000))
    assert planned.query.limit == 1000
    assert store.execute_query("tenant", "v1", planned.query).rows[0]["total"] == Decimal("30.3750")
    before = backend.downloads
    with pytest.raises(PolicyViolationError, match="denied"):
        QueryPlanner(QueryPolicy(denied_fields=frozenset({"name"}))).plan(grouped())
    assert backend.downloads == before


def test_join_budget_checkpoint_can_cancel_before_evaluation():
    plan = plan_lookups(model_for(), grouped())

    def cancelled():
        raise QueryDeadlineExceededError("synthetic cancellation")

    with pytest.raises(QueryDeadlineExceededError, match="synthetic cancellation"):
        materialize_lookups(plan, inputs(), check_budget=cancelled)


def test_historical_relationship_query_keeps_its_immutable_bindings(tmp_path):
    store, cursor, _ = bound_store(tmp_path)
    second = copy.deepcopy(cursor.rows[0])
    second.update(id="v2", version_number=2, dataset_binding_sha256=None)
    data = inputs()
    data["fact"] = replace(data["fact"], rows=(
        {**data["fact"].rows[0], "physical_amount": Decimal("999.0000")},))
    second["datasets"] = pg._serialize_datasets(data)
    cursor.rows.append(second)
    store.backfill_dataset_snapshots("tenant", "v2")
    assert store.execute_query("tenant", "v2", grouped()).rows == ({"region": "North", "total": Decimal("999.0000")},)
    assert store.execute_query("tenant", "v1", grouped()).rows == evaluate(model_for(), grouped(), inputs()).rows


def test_bidirectional_many_to_one_forward_and_reverse_semijoin_without_fanout(tmp_path, monkeypatch):
    both_rel = Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"], cross_filter="both")
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="bidir-test", entities=[
        Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"),
                        Field("amount", source_column="physical_amount")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name"),
                       Field("budget", source_column="physical_budget")]),
    ], relationships=[both_rel], metrics=[
        Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), entity="fact"),
        Metric("budget_total", Expression(kind="agg", name="sum", children=[ref("dim", "budget")]), entity="dim"),
    ])
    data = inputs()
    budgets = [Decimal("100.00"), Decimal("250.00"), Decimal("50.00"), Decimal("25.00")]
    data["dim"] = Dataset.from_records("physical-dimensions", [
        {**row, "physical_budget": b} for row, b in zip(data["dim"].rows, budgets, strict=True)])

    forward_py = evaluate(model, grouped(), data)
    forward_duck = on_duckdb(tmp_path / "fwd", monkeypatch, model, data, grouped())
    assert forward_py.rows == forward_duck.rows == evaluate(model_for(), grouped(), inputs()).rows

    reverse_query = QuerySpec(
        "dim",
        select=[SelectItem(ref("dim", "name"), "region"),
                SelectItem(Expression(kind="measure_ref", name="budget_total"), "budget")],
        group_by=[ref("dim", "name")],
        filters=[Predicate("in", ref("fact", "name"), ["fact-A", "fact-B"])],
    )
    rev_py = evaluate(model, reverse_query, data)
    rev_duck = on_duckdb(tmp_path / "rev", monkeypatch, model, data, reverse_query)
    assert rev_py.rows == rev_duck.rows == ({"region": "North", "budget": Decimal("100.00")},)

    reverse_total = QuerySpec(
        "dim",
        select=[SelectItem(Expression(kind="measure_ref", name="budget_total"), "budget")],
        filters=[Predicate("ne", ref("fact", "name"), ["unmatched"])],
    )
    assert evaluate(model, reverse_total, data).rows == ({"budget": Decimal("350.00")},)
    assert on_duckdb(tmp_path / "rev_tot", monkeypatch, model, data, reverse_total).rows == (
        {"budget": Decimal("350.00")},)

    bad_projection = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "region"),
                                              SelectItem(ref("fact", "name"), "fact")])
    with pytest.raises(UnknownFieldError, match="Projecting, grouping, or sorting"):
        plan_lookups(model, bad_projection)

    dup_data = {**data, "dim": replace(data["dim"], rows=(*data["dim"].rows, data["dim"].rows[0]))}
    with pytest.raises(RuntimeMaterializationError, match="one-side relationship uniqueness"):
        evaluate(model, reverse_query, dup_data)
    with pytest.raises(RuntimeMaterializationError, match="one-side relationship uniqueness"):
        on_duckdb(tmp_path / "dup", monkeypatch, model, dup_data, reverse_query)


def test_one_to_many_declared_from_dimension_supports_single_and_bidirectional(tmp_path, monkeypatch):
    single_o2m = Relationship("dim_to_fact", "dim", ["key", "part"], "fact", ["key", "part"],
                              cardinality="one_to_many", cross_filter="single")
    model = model_for(relationships=[single_o2m])
    assert evaluate(model, grouped(), inputs()).rows == evaluate(model_for(), grouped(), inputs()).rows
    assert on_duckdb(tmp_path / "o2m_single", monkeypatch, model, inputs(), grouped()).rows == (
        evaluate(model_for(), grouped(), inputs()).rows)
    rev = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "region")],
                    filters=[Predicate("eq", ref("fact", "name"), ["fact-A"])])
    with pytest.raises(UnknownFieldError, match="single-direction"):
        plan_lookups(model, rev)

    both_model = model_for(relationships=[replace(single_o2m, cross_filter="both")])
    assert evaluate(both_model, rev, inputs()).rows == ({"region": "North"},)
    assert on_duckdb(tmp_path / "o2m_both", monkeypatch, both_model, inputs(), rev).rows == ({"region": "North"},)


def test_one_to_one_supports_functional_lookup_in_both_directions(tmp_path, monkeypatch):
    o2o = Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"], cardinality="one_to_one")
    model = model_for(relationships=[o2o])
    data = inputs()
    data["fact"] = replace(data["fact"], rows=data["fact"].rows[1:])
    rev = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "region"),
                                   SelectItem(ref("fact", "name"), "fact")],
                    sort_by=[SortKey(ref("", "region"))])
    expected = (
        {"region": "North", "fact": "fact-B"},
        {"region": "South", "fact": "fact-C"},
        {"region": "also-null", "fact": None},
        {"region": "must-not-match", "fact": None},
    )
    assert evaluate(model, rev, data).rows == expected
    assert on_duckdb(tmp_path / "o2o", monkeypatch, model, data, rev).rows == expected


def test_many_to_many_semijoin_avoids_inflated_totals_with_duplicates_on_both_sides(tmp_path, monkeypatch):
    m2m = Relationship("fact_tags", "fact", ["key", "part"], "tags", ["key", "part"], cardinality="many_to_many")
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="m2m-test", entities=[
        Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"),
                        Field("amount", source_column="physical_amount")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name")]),
        Entity("tags", [Field("key", source_column="tk"), Field("part"), Field("tag", source_column="raw_tag"),
                        Field("active")]),
    ], relationships=[
        Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"]),
        m2m,
    ], metrics=[Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), entity="fact")])
    data = {
        **inputs(),
        "tags": Dataset.from_records("physical-tags", [
            {"tk": 1, "part": "a", "raw_tag": "Promo", "active": True},
            {"tk": 1, "part": "a", "raw_tag": "Promo", "active": True},
            {"tk": 1, "part": "a", "raw_tag": "Featured", "active": False},
            {"tk": 1, "part": "b", "raw_tag": "Promo", "active": False},
            {"tk": None, "part": "a", "raw_tag": "Promo", "active": True},
        ]),
    }
    promo_total = QuerySpec(
        "fact",
        select=[SelectItem(Expression(kind="measure_ref", name="total"), "total")],
        filters=[Predicate("eq", ref("tags", "tag"), ["Promo"])],
    )
    assert evaluate(model, promo_total, data).rows == ({"total": Decimal("34.3751")},)
    assert on_duckdb(tmp_path / "promo", monkeypatch, model, data, promo_total).rows == (
        {"total": Decimal("34.3751")},)

    active_featured = QuerySpec(
        "fact",
        select=[SelectItem(Expression(kind="measure_ref", name="total"), "total")],
        filters=[
            Predicate("eq", ref("tags", "tag"), ["Featured"]),
            Predicate("eq", ref("tags", "active"), [True]),
        ],
    )
    assert evaluate(model, active_featured, data).rows == ({"total": None},)
    assert on_duckdb(tmp_path / "conj", monkeypatch, model, data, active_featured).rows == ({"total": None},)

    active_promo_by_dim = grouped(filters=[
        Predicate("eq", ref("tags", "tag"), ["Promo"]),
        Predicate("eq", ref("tags", "active"), [True]),
    ])
    assert evaluate(model, active_promo_by_dim, data).rows == ({"region": "North", "total": Decimal("30.3750")},)
    assert on_duckdb(tmp_path / "by_dim", monkeypatch, model, data, active_promo_by_dim).rows == (
        {"region": "North", "total": Decimal("30.3750")},)

    mixed_predicate = QuerySpec(
        "fact",
        select=[SelectItem(ref("fact", "name"), "name")],
        filters=[Predicate("eq", Expression(kind="binary", op="eq", children=[
            ref("fact", "name"), ref("tags", "tag")]), [True])],
    )
    with pytest.raises(UnknownFieldError, match="single related entity"):
        plan_lookups(model, mixed_predicate)

    bad_group = QuerySpec(
        "fact",
        select=[SelectItem(ref("tags", "tag"), "tag"),
                SelectItem(Expression(kind="measure_ref", name="total"), "total")],
        group_by=[ref("tags", "tag")],
    )
    with pytest.raises(UnknownFieldError, match="Projecting, grouping, or sorting"):
        plan_lookups(model, bad_group)


def test_multi_hop_bridge_and_m2m_chain_preserve_totals_and_budgets(tmp_path, monkeypatch):
    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="bridge-test", entities=[
        Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"),
                        Field("amount", source_column="physical_amount")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name")]),
        Entity("bridge", [Field("key", source_column="bk"), Field("part"), Field("group_id"), Field("active")]),
        Entity("grp", [Field("id", source_column="gid"), Field("tier")]),
    ], relationships=[
        Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"]),
        Relationship("dim_bridge", "dim", ["key", "part"], "bridge", ["key", "part"], cardinality="many_to_many"),
        Relationship("bridge_grp", "bridge", ["group_id"], "grp", ["id"], cardinality="many_to_one"),
    ], metrics=[Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), entity="fact")])
    data = {
        **inputs(),
        "bridge": Dataset.from_records("physical-bridge", [
            {"bk": 1, "part": "a", "group_id": 10, "active": True},
            {"bk": 1, "part": "a", "group_id": 10, "active": True},
            {"bk": 1, "part": "a", "group_id": 20, "active": False},
            {"bk": 1, "part": "b", "group_id": 20, "active": True},
        ]),
        "grp": Dataset.from_records("physical-group", [
            {"gid": 10, "tier": "Gold"},
            {"gid": 20, "tier": "Silver"},
        ]),
    }
    query = grouped(filters=[
        Predicate("eq", ref("grp", "tier"), ["Gold"]),
        Predicate("eq", ref("bridge", "active"), [True]),
    ])
    expected = ({"region": "North", "total": Decimal("30.3750")},)
    assert evaluate(model, query, data).rows == expected
    assert on_duckdb(tmp_path / "bridge", monkeypatch, model, data, query).rows == expected

    dup_group = {**data, "grp": Dataset.from_records("physical-group", [
        {"gid": 10, "tier": "Gold"}, {"gid": 10, "tier": "GoldDup"}])}
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        evaluate(model, query, dup_group)
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        on_duckdb(tmp_path / "bridge_dup", monkeypatch, model, dup_group, query)

    diamond = replace(model, relationships=[
        *model.relationships,
        Relationship("shortcut", "fact", ["part"], "grp", ["tier"], cardinality="many_to_many"),
    ])
    with pytest.raises(UnknownFieldError, match="Ambiguous or cyclic"):
        plan_lookups(diamond, query)

    store, _, backend = bound_store(tmp_path / "budget", model=model, datasets=data)
    store._max_query_rows = 8
    with pytest.raises(QueryInputTooLargeError, match="combined"):
        store.execute_query("tenant", "v1", query)
    assert backend.downloads == 0
