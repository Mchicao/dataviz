
from dataclasses import replace
from datetime import UTC, datetime
from decimal import Decimal
from types import SimpleNamespace

import pytest

from apps.dataviz_service.runtime import relationships
from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBQueryExecutor,
    QueryDeadlineExceededError,
)
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.tests.test_relationship_runtime import bound_store
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_VERSION
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    Relationship,
    RLSIntent,
    SemanticModel,
)


def ref(entity, name):
    return Expression(kind="field_ref", entity=entity, name=name)


def who(user, tenant="tenant"):
    return Principal(id=user, tenant_id=tenant, issuer="synthetic", audiences=frozenset({"test"}),
                     expires_at=datetime(2099, 1, 1, tzinfo=UTC))


def eq(left, right):
    return Expression(kind="binary", op="eq", children=[left, right])


def literal(value):
    return Expression(kind="literal", value=value)

PRINCIPAL = Expression(kind="principal")
TOTAL = SelectItem(Expression(kind="measure_ref", name="total"), "total")
LOOKUP = Relationship("lookup", "fact", ["key", "part"], "dim", ["key", "part"])
SEGMENT = Relationship("segmenting", "fact", ["part"], "segment", ["part"])
MANAGERS = RLSIntent("managers", "dim", eq(ref("dim", "manager"), PRINCIPAL))
OWNERS = RLSIntent("owners", "fact", eq(ref("fact", "owner"), PRINCIPAL))


def secured(*policies, relationships=(LOOKUP, SEGMENT), extra=()):
    return SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="secured-lookups", entities=[
        Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"), Field("owner"),
                        Field("amount", source_column="physical_amount")]),
        Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name"), Field("manager"),
                       Field("price"), Field("tier"), Field("score"),
                       Field("open", data_type=DataType.BOOLEAN)]),
        Entity("segment", [Field("part"), Field("label")]),
        *extra,
    ], relationships=list(relationships),
        metrics=[Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]),
                        entity="fact")],
        parameters=[Parameter(name="chosen", data_type=DataType.STRING)],
        rls_intents=list(policies))


def data():
    return {
        "fact": Dataset.from_records("physical-facts", [
            {"fk": 1, "part": "a", "name": "f1", "owner": "alice", "physical_amount": Decimal("10.1250")},
            {"fk": 1, "part": "a", "name": "f2", "owner": "bob", "physical_amount": Decimal("20.2500")},
            {"fk": 1, "part": "b", "name": "f3", "owner": "alice", "physical_amount": Decimal("4.0001")},
            {"fk": 2, "part": "a", "name": "f4", "owner": "alice", "physical_amount": Decimal("100.0000")},
            {"fk": 99, "part": "a", "name": "f5", "owner": "alice", "physical_amount": Decimal("5.0000")},
            {"fk": None, "part": "a", "name": "f6", "owner": "alice", "physical_amount": Decimal("7.0000")},
        ]),
        "dim": Dataset.from_records("physical-dimensions", [
            {"pk": 1, "part": "a", "name": "North", "manager": "alice", "price": Decimal("1.50"), "tier": 1, "score": 1.5, "open": True},
            {"pk": 1, "part": "b", "name": "South", "manager": "carol", "price": Decimal("2.50"), "tier": 2, "score": 2.5, "open": False},
            {"pk": 2, "part": "a", "name": "West", "manager": "alice", "price": Decimal("3.50"), "tier": 1, "score": 1.5, "open": True},
            {"pk": None, "part": "a", "name": "ghost", "manager": "alice", "price": Decimal("4.50"), "tier": 1, "score": 1.5, "open": True},
        ]),
        "segment": Dataset.from_records("physical-segments", [{"part": "a", "label": "Alpha"}]),
    }

BY_REGION = QuerySpec("fact", select=[SelectItem(ref("dim", "name"), "region"), TOTAL],
                      group_by=[ref("dim", "name")])
BY_SEGMENT = QuerySpec("fact", select=[SelectItem(ref("segment", "label"), "segment"), TOTAL],
                       group_by=[ref("segment", "label")])
FACT_TOTAL = QuerySpec("fact", select=[TOTAL])


def groups(rows, key):
    return {row[key]: row["total"] for row in rows}


def evaluate(model, query, principal=None, roles=frozenset(), datasets=None):
    plan = plan_lookups(model, query)
    assert plan is not None
    joined = materialize_lookups(plan, datasets or data(), principal=principal, rls_roles=roles)
    return QueryExecutor().execute(plan.query, joined)


@pytest.fixture(autouse=True, params=["python", "duckdb"])
def engine(request, monkeypatch, tmp_path):
    if request.param == "duckdb":
        def unreachable(*_, **__):
            raise AssertionError("DuckDB relationship query fell back to Python.")

        monkeypatch.setattr(relationships, "materialize_lookups", unreachable)
        executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
        yield executor
        executor.close()
    else:
        yield None


@pytest.fixture(autouse=True)
def _bind_engine(engine, monkeypatch):
    monkeypatch.setitem(ENGINE, "executor", engine)

ENGINE = {"executor": None}


def store_for(tmp_path, model, *, roles=None, datasets=None):
    store, cursor, backend = bound_store(tmp_path, model=model, datasets=datasets or data())
    store._duckdb_executor = ENGINE["executor"]
    roles = roles if roles is not None else {}
    calls = []

    def grants(tenant_id, principal_id, **scope):
        calls.append((tenant_id, principal_id, scope["version_id"]))
        return set(roles.get(principal_id, ())), set()

    store.authorization_grants = grants
    store.get_version = lambda tenant_id, version_id: SimpleNamespace(project_id="project")
    return store, backend, calls


def run(store, query, user):
    return store.execute_query("tenant", "v1", query, principal=who(user))

UNRESTRICTED = {"North": Decimal("30.3750"), "South": Decimal("4.0001"), "West": Decimal("100.0000"),
                None: Decimal("12.0000")}


def test_unrestricted_relationship_path_is_unchanged(tmp_path):
    model = secured()
    assert groups(evaluate(model, BY_REGION).rows, "region") == UNRESTRICTED
    store, _, calls = store_for(tmp_path, model)
    assert groups(store.execute_query("tenant", "v1", BY_REGION).rows, "region") == UNRESTRICTED
    assert plan_lookups(model, FACT_TOTAL) is None
    assert calls == []


def test_lookup_policy_filters_fact_and_hides_unmatched_and_null_keys(tmp_path):
    store, _, _ = store_for(tmp_path, secured(MANAGERS))
    alice = {"North": Decimal("30.3750"), "West": Decimal("100.0000")}
    assert groups(run(store, BY_REGION, "alice").rows, "region") == alice
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("130.3750")},)
    assert run(store, BY_SEGMENT, "alice").rows == ({"segment": "Alpha", "total": Decimal("130.3750")},)
    blank = replace(FACT_TOTAL, filters=[Predicate("is_null", ref("dim", "name"), [])])
    assert run(store, blank, "alice").rows == ({"total": None},)
    assert groups(run(store, BY_REGION, "carol").rows, "region") == {"South": Decimal("4.0001")}
    assert run(store, BY_SEGMENT, "carol").rows == ({"segment": None, "total": Decimal("4.0001")},)
    assert run(store, BY_REGION, "bob").rows == ()
    assert run(store, FACT_TOTAL, "bob").rows == ({"total": None},)


def test_fact_and_lookup_policies_intersect(tmp_path):
    store, _, _ = store_for(tmp_path, secured(MANAGERS, OWNERS))
    assert groups(run(store, BY_REGION, "alice").rows, "region") == {
        "North": Decimal("10.1250"), "West": Decimal("100.0000")}
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("110.1250")},)
    for user in ("bob", "carol"):
        assert run(store, BY_REGION, user).rows == ()
        assert run(store, FACT_TOTAL, user).rows == ({"total": None},)


def test_fact_only_policy_keeps_lookup_null_groups_and_does_not_flow_to_the_lookup(tmp_path):
    store, _, _ = store_for(tmp_path, secured(OWNERS))
    assert groups(run(store, BY_REGION, "alice").rows, "region") == {
        "North": Decimal("10.1250"), "South": Decimal("4.0001"), "West": Decimal("100.0000"),
        None: Decimal("12.0000")}
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("126.1251")},)
    names = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "name")])
    for user in ("alice", "bob", "nobody"):
        assert [row["name"] for row in run(store, names, user).rows] == ["North", "South", "West", "ghost"]


def test_current_role_assignments_are_resolved_per_query_with_intersection_semantics(tmp_path):
    regional = RLSIntent("regional", "dim", eq(ref("dim", "manager"), PRINCIPAL), roles=["regional"])
    roles = {"alice": {"regional"}}
    store, backend, calls = store_for(tmp_path, secured(regional, OWNERS), roles=roles)
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("110.1250")},)
    roles["alice"] = set()
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": None},)
    assert run(store, BY_REGION, "alice").rows == ()
    assert calls == [("tenant", "alice", "v1")] * 6
    assert backend.downloads > 0

    north = RLSIntent("north", "dim", eq(ref("dim", "name"), literal("North")), roles=["north"])
    west = RLSIntent("west", "dim", eq(ref("dim", "name"), literal("West")), roles=["west"])
    roles = {"n": {"north"}, "w": {"west"}, "both": {"north", "west"}}
    store, _, _ = store_for(tmp_path / "roles", secured(north, west), roles=roles)
    assert groups(run(store, BY_REGION, "n").rows, "region") == {"North": Decimal("30.3750")}
    assert groups(run(store, BY_REGION, "w").rows, "region") == {"West": Decimal("100.0000")}
    assert run(store, BY_REGION, "both").rows == ()


@pytest.mark.parametrize("policy", [
    eq(ref("dim", "tier"), literal(1)),
    Expression(kind="binary", op="lt", children=[ref("dim", "score"), literal(2.0)]),
    Expression(kind="field_ref", entity="dim", name="open", data_type=DataType.BOOLEAN),
], ids=["int64", "float64", "boolean"])
def test_typed_lookup_policy_columns_round_trip_through_parquet(tmp_path, policy):
    store, _, _ = store_for(tmp_path, secured(RLSIntent("typed", "dim", policy)))
    assert groups(run(store, BY_REGION, "anyone").rows, "region") == {
        "North": Decimal("30.3750"), "West": Decimal("100.0000")}
    assert run(store, FACT_TOTAL, "anyone").rows == ({"total": Decimal("130.3750")},)


def test_any_lookup_policy_drops_unmatched_and_null_keys_even_literal_true(tmp_path):
    store, _, _ = store_for(tmp_path, secured(RLSIntent("all", "dim", literal(True))))
    assert groups(run(store, BY_REGION, "anyone").rows, "region") == {
        "North": Decimal("30.3750"), "South": Decimal("4.0001"), "West": Decimal("100.0000")}
    assert run(store, FACT_TOTAL, "anyone").rows == ({"total": Decimal("134.3751")},)


def test_policy_behind_inactive_relationship_does_not_restrict_the_base(tmp_path):
    model = secured(MANAGERS, relationships=(replace(LOOKUP, active=False), SEGMENT))
    store, _, _ = store_for(tmp_path, model)
    assert run(store, FACT_TOTAL, "bob").rows == ({"total": Decimal("146.3751")},)
    names = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "name")])
    assert [row["name"] for row in run(store, names, "carol").rows] == ["South"]


def test_one_to_one_is_treated_as_bidirectional_for_policy_flow(tmp_path):
    model = secured(OWNERS, relationships=(replace(LOOKUP, cardinality="one_to_one"), SEGMENT))
    names = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "name")])
    dup_store, _, _ = store_for(tmp_path / "dup", model)
    with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
        run(dup_store, names, "alice")
    unique = data()
    unique["fact"] = Dataset.from_records("physical-facts", [
        row for row in unique["fact"].rows if row["name"] != "f1"])
    store, _, _ = store_for(tmp_path / "uniq", model, datasets=unique)
    assert [row["name"] for row in run(store, names, "alice").rows] == ["South", "West"]
    assert [row["name"] for row in run(store, names, "bob").rows] == ["North"]
    assert run(store, names, "carol").rows == ()


def test_runtime_payload_recomputes_per_principal_and_ignores_global_results(tmp_path):
    store, _, _ = store_for(tmp_path, secured(MANAGERS))
    with store.transaction("tenant") as cursor:
        version = cursor.by_id("v1")
    version["render_plan"] = RenderPlan(schema_version=RENDER_VERSION, visuals=[VisualSpec(
        name="sales", kind="card", data_roles={"value": "measure:total"}, query=FACT_TOTAL)]).to_dict()
    version["runtime_results"] = {"schema_version": "2.0.0", "forecast_models": {},
                                  "visuals": {"sales": {"measure:total": "146.3751-global"}}}
    expected = {"alice": Decimal("130.3750"), "carol": Decimal("4.0001"), "bob": None}
    for user in ("alice", "carol", "bob", "alice"):
        payload = store.get_runtime_payload("tenant", "v1", principal=who(user))
        assert payload["results"]["visuals"] == {"sales": {"measure:total": expected[user]}}


def test_combined_workload_alternating_principals_never_reuses_results(tmp_path):
    store, _, calls = store_for(tmp_path, secured(MANAGERS, OWNERS))
    expected = {"alice": {"North": Decimal("10.1250"), "West": Decimal("100.0000")}, "bob": {}, "carol": {}}
    for user in ("alice", "bob", "alice", "carol", "alice", "bob"):
        assert groups(run(store, BY_REGION, user).rows, "region") == expected[user]
        assert groups(run(store, BY_REGION, user).rows, "region") == expected[user]
    assert calls == []


def test_duplicate_key_in_hidden_lookup_row_rejects_for_every_principal():
    datasets = data()
    datasets["dim"] = replace(datasets["dim"], rows=(*datasets["dim"].rows, datasets["dim"].rows[1]))
    for user in ("alice", "bob", "carol"):
        with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
            evaluate(secured(MANAGERS), BY_REGION, who(user), datasets=datasets)


def test_secured_materialization_requires_identity_and_honours_cancellation():
    plan = plan_lookups(secured(MANAGERS), FACT_TOTAL)
    with pytest.raises(SemanticRLSUnavailableError):
        materialize_lookups(plan, data())

    def cancelled():
        raise QueryDeadlineExceededError("synthetic cancellation")

    with pytest.raises(QueryDeadlineExceededError, match="synthetic cancellation"):
        materialize_lookups(plan, data(), check_budget=cancelled, principal=who("alice"))

REMOTE = Entity("remote", [Field("part"), Field("name"), Field("manager")])
HOP = Relationship("hop", "dim", ["part"], "remote", ["part"])
FAR = RLSIntent("far", "remote", eq(ref("remote", "manager"), PRINCIPAL))
REMOTE_ROWS = [{"part": "a", "name": "Alpha", "manager": "alice"},
               {"part": "b", "name": "Beta", "manager": "carol"}]


def remote_store(tmp_path, *policies, rows=REMOTE_ROWS, hop=HOP):
    model = secured(*policies, relationships=(LOOKUP, SEGMENT, hop), extra=(REMOTE,))
    return store_for(tmp_path, model, datasets={**data(), "remote": Dataset.from_records("physical-remote", rows)})


def test_remote_policy_propagates_across_two_hops_per_principal(tmp_path):
    store, _, _ = remote_store(tmp_path, FAR)
    expected = {"alice": {"North": Decimal("30.3750"), "West": Decimal("100.0000")},
                "carol": {"South": Decimal("4.0001")}, "bob": {}}
    for user in ("alice", "carol", "bob", "alice"):
        assert groups(run(store, BY_REGION, user).rows, "region") == expected[user]
        total = run(store, FACT_TOTAL, user).rows[0]["total"]
        assert total == (sum(expected[user].values()) if expected[user] else None)
    by_remote = QuerySpec("fact", select=[SelectItem(ref("remote", "name"), "remote"), TOTAL],
                          group_by=[ref("remote", "name")])
    assert groups(run(store, by_remote, "alice").rows, "remote") == {"Alpha": Decimal("130.3750")}


def test_remote_policy_intersects_with_fact_and_intermediate_policies(tmp_path):
    store, _, _ = remote_store(tmp_path, FAR, OWNERS, MANAGERS)
    assert groups(run(store, BY_REGION, "alice").rows, "region") == {
        "North": Decimal("10.1250"), "West": Decimal("100.0000")}
    assert run(store, FACT_TOTAL, "carol").rows == ({"total": None},)


def test_unmatched_or_null_second_hop_key_hides_fact_rows_under_any_remote_policy(tmp_path):
    rows = [{"part": "a", "name": "Alpha", "manager": "alice"}, {"part": None, "name": "Null", "manager": "alice"}]
    store, _, _ = remote_store(tmp_path, RLSIntent("all", "remote", literal(True)), rows=rows)
    assert groups(run(store, BY_REGION, "anyone").rows, "region") == {
        "North": Decimal("30.3750"), "West": Decimal("100.0000")}
    assert run(store, FACT_TOTAL, "anyone").rows == ({"total": Decimal("130.3750")},)


def test_remote_policy_does_not_flow_against_a_many_to_one_hop(tmp_path):
    reverse = Relationship("hop", "remote", ["part"], "dim", ["part"])
    store, _, _ = remote_store(tmp_path, FAR, rows=[{"part": "a", "name": "Alpha", "manager": "carol"}], hop=reverse)
    assert run(store, FACT_TOTAL, "bob").rows == ({"total": Decimal("146.3751")},)

def test_bidirectional_and_one_to_many_rls_propagates_without_fanout(tmp_path):
    o2m = Relationship("lookup", "dim", ["key", "part"], "fact", ["key", "part"], cardinality="one_to_many")
    o2m_store, _, _ = store_for(tmp_path / "o2m", secured(MANAGERS, relationships=(o2m, SEGMENT)))
    assert groups(run(o2m_store, BY_REGION, "alice").rows, "region") == {
        "North": Decimal("30.3750"), "West": Decimal("100.0000")}
    assert run(o2m_store, FACT_TOTAL, "carol").rows == ({"total": Decimal("4.0001")},)

    both = replace(LOOKUP, cross_filter="both")
    fwd_store, _, _ = store_for(tmp_path / "fwd", secured(MANAGERS, relationships=(both, SEGMENT)))
    assert groups(run(fwd_store, BY_REGION, "alice").rows, "region") == {
        "North": Decimal("30.3750"), "West": Decimal("100.0000")}
    assert run(fwd_store, FACT_TOTAL, "bob").rows == ({"total": None},)

    rev_store, _, _ = store_for(tmp_path / "rev", secured(OWNERS, relationships=(both, SEGMENT)))
    dim_names = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "name")])
    dim_total = QuerySpec("dim", select=[SelectItem(
        Expression(kind="agg", name="sum", children=[ref("dim", "tier")]), "tiers")])
    assert [row["name"] for row in run(rev_store, dim_names, "alice").rows] == ["North", "South", "West"]
    assert run(rev_store, dim_total, "alice").rows == ({"tiers": 4},)
    assert [row["name"] for row in run(rev_store, dim_names, "bob").rows] == ["North"]
    assert run(rev_store, dim_total, "bob").rows == ({"tiers": 1},)
    assert run(rev_store, dim_names, "carol").rows == ()


def test_many_to_many_rls_propagates_in_both_directions_without_fanout(tmp_path):
    m2m = replace(LOOKUP, cardinality="many_to_many")
    datasets = data()
    datasets["dim"] = Dataset.from_records("physical-dimensions", [
        *datasets["dim"].rows,
        {"pk": 1, "part": "a", "name": "North-Dup", "manager": "alice",
         "price": Decimal("9.50"), "tier": 1, "score": 1.5, "open": True},
    ])
    store, backend, _ = store_for(tmp_path / "m2m_dim", secured(MANAGERS, relationships=(m2m, SEGMENT)),
                                  datasets=datasets)
    assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("130.3750")},)
    assert run(store, FACT_TOTAL, "carol").rows == ({"total": Decimal("4.0001")},)
    assert run(store, FACT_TOTAL, "bob").rows == ({"total": None},)
    downloads_before = backend.downloads
    with pytest.raises(UnknownFieldError, match="Projecting, grouping, or sorting"):
        run(store, BY_REGION, "alice")
    assert backend.downloads == downloads_before

    both_rls, _, _ = store_for(tmp_path / "m2m_both", secured(MANAGERS, OWNERS, relationships=(m2m, SEGMENT)),
                               datasets=datasets)
    assert run(both_rls, FACT_TOTAL, "alice").rows == ({"total": Decimal("110.1250")},)
    assert run(both_rls, FACT_TOTAL, "bob").rows == ({"total": None},)
    dim_names = QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "name")])
    assert [row["name"] for row in run(both_rls, dim_names, "alice").rows] == ["North", "West", "North-Dup"]
    assert run(both_rls, dim_names, "bob").rows == ()


def test_multi_hop_bidirectional_and_many_to_many_rls_propagate_per_principal(tmp_path):
    for label, first, second, remote_rows in [
        ("bidir_first", replace(LOOKUP, cross_filter="both"), HOP, REMOTE_ROWS),
        ("bidir_second", LOOKUP, replace(HOP, cross_filter="both"), REMOTE_ROWS),
        ("m2m_second", LOOKUP, replace(HOP, cardinality="many_to_many"),
         [*REMOTE_ROWS, {"part": "a", "name": "Alpha-Dup", "manager": "alice"}]),
    ]:
        model = secured(FAR, relationships=(first, SEGMENT, second), extra=(REMOTE,))
        store, _, _ = store_for(
            tmp_path / label, model,
            datasets={**data(), "remote": Dataset.from_records("physical-remote", remote_rows)})
        assert groups(run(store, BY_REGION, "alice").rows, "region") == {
            "North": Decimal("30.3750"), "West": Decimal("100.0000")}
        assert run(store, FACT_TOTAL, "alice").rows == ({"total": Decimal("130.3750")},)
        assert groups(run(store, BY_REGION, "carol").rows, "region") == {"South": Decimal("4.0001")}
        assert run(store, FACT_TOTAL, "bob").rows == ({"total": None},)


def _deep_rls_model():
    names = [f"n{i}" for i in range(relationships.MAX_LOOKUP_DEPTH + 2)]
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="deep-rls",
        entities=[
            Entity("fact", [Field("key", source_column="fk"), Field("part"), Field("name"),
                            Field("amount", source_column="physical_amount")]),
            Entity("dim", [Field("key", source_column="pk"), Field("part"), Field("name")]),
            *(Entity(name, [Field("part"), Field("manager")]) for name in names),
        ],
        relationships=[
            LOOKUP,
            Relationship("d0", "dim", ["part"], names[0], ["part"]),
            *(Relationship(f"r{i}", a, ["part"], b, ["part"], cardinality="many_to_many")
              for i, (a, b) in enumerate(zip(names, names[1:]))),
        ],
        metrics=[Metric("total", Expression(kind="agg", name="sum", children=[ref("fact", "amount")]), entity="fact")],
        rls_intents=[RLSIntent("deep", names[-1], eq(ref(names[-1], "manager"), PRINCIPAL))],
    )


UNSUPPORTED = {
    "multi_hop_cycle": secured(FAR, relationships=(LOOKUP, SEGMENT, HOP,
                                                   Relationship("loop", "fact", ["part"], "remote", ["part"])),
                               extra=(REMOTE,)),
    "bidirectional_cycle": secured(FAR, relationships=(
        replace(LOOKUP, cross_filter="both"), SEGMENT, replace(HOP, cross_filter="both"),
        Relationship("loop", "fact", ["part"], "remote", ["part"], cross_filter="both")),
        extra=(REMOTE,)),
    "depth_exceeded_rls": _deep_rls_model(),
    "decimal_column": secured(RLSIntent("cheap", "dim", Expression(
        kind="binary", op="gt", children=[ref("dim", "price"), literal(2)]))),
    "parameter_reference": secured(RLSIntent("chosen", "dim", eq(
        ref("dim", "name"), Expression(kind="parameter_ref", name="chosen")))),
    "untrusted_principal_attribute": secured(RLSIntent("attr", "dim", eq(
        ref("dim", "manager"), Expression(kind="principal", name="roles")))),
    "logical_name_without_physical_column": secured(RLSIntent("logical", "dim", eq(ref("dim", "key"), literal(1)))),
    "non_boolean_policy": secured(RLSIntent("text", "dim", literal("North"))),
    "invalid_fact_policy_role": secured(MANAGERS, replace(OWNERS, roles=[" "])),
}


@pytest.mark.parametrize("case", sorted(UNSUPPORTED))
@pytest.mark.parametrize("query", [FACT_TOTAL, BY_REGION], ids=["fact_only", "grouped"])
def test_unsupported_or_unrepresentable_policies_fail_before_object_reads(tmp_path, case, query):
    datasets = {**data(), "remote": Dataset.from_records("physical-remote", REMOTE_ROWS)}
    store, backend, _ = store_for(tmp_path, UNSUPPORTED[case], datasets=datasets)
    with pytest.raises(SemanticRLSUnavailableError):
        run(store, query, "alice")
    assert backend.downloads == 0


def test_identity_and_tenant_are_required_before_object_reads(tmp_path):
    store, backend, _ = store_for(tmp_path, secured(MANAGERS))
    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant", "v1", FACT_TOTAL)
    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant", "v1", FACT_TOTAL, principal=who("alice", tenant="other-tenant"))
    assert backend.downloads == 0


def test_non_entity_datasource_cannot_bypass_lookup_policies(tmp_path):
    raw = QuerySpec("raw", select=[SelectItem(Expression(kind="agg", name="count", children=[literal(1)]), "n")])
    with pytest.raises(SemanticRLSUnavailableError):
        plan_lookups(secured(MANAGERS), raw)
    datasets = {**data(), "raw": data()["fact"]}
    store, backend, _ = store_for(tmp_path, secured(MANAGERS), datasets=datasets)
    with pytest.raises(SemanticRLSUnavailableError):
        run(store, raw, "alice")
    assert backend.downloads == 0


@pytest.mark.parametrize(("owner", "column", "policy"), [
    ("dim", "manager", MANAGERS), ("fact", "owner", OWNERS),
])
@pytest.mark.parametrize("query", [FACT_TOTAL, BY_REGION], ids=["fact_only", "grouped"])
def test_mapped_policy_shadow_column_is_denied_before_object_reads(tmp_path, owner, column, policy, query):
    model = secured(policy)
    model = replace(model, entities=[
        replace(entity, fields=[
            replace(field, source_column=f"trusted_{column}") if field.name == column else field
            for field in entity.fields
        ]) if entity.name == owner else entity for entity in model.entities
    ])
    inputs = data()
    inputs[owner] = Dataset.from_records(inputs[owner].name, [
        {**row, f"trusted_{column}": "bob", column: "alice"} for row in inputs[owner].rows
    ])
    store, backend, _ = store_for(tmp_path, model, datasets=inputs)
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        run(store, query, "alice")
    assert backend.downloads == 0
