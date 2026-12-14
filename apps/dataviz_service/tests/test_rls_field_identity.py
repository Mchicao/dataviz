
from dataclasses import replace
from decimal import Decimal

import pytest

from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from apps.dataviz_service.tests.test_relationship_rls import run, store_for, who
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    RLSIntent,
    SemanticModel,
)

ENTITY = "orders"
PRINCIPAL = Expression(kind="principal")
TOTAL = QuerySpec(ENTITY, select=[SelectItem(Expression(kind="agg", name="sum", children=[
    Expression(kind="field_ref", name="amount")]), "total")])

ROWS = [
    {"id": 1, "manager": "alice", "trusted_manager": "bob", "amount": Decimal("10.1250")},
    {"id": 2, "manager": "alice", "trusted_manager": "alice", "amount": Decimal("20.2500")},
    {"id": 3, "manager": "bob", "trusted_manager": "alice", "amount": Decimal("4.0001")},
]
ALICE_BY_MANAGER = Decimal("30.3750")

MANAGER_FIELDS = {
    "mapped": Field("manager", source_column="trusted_manager"),
    "calculated": Field("manager", expression=Expression(kind="field_ref", name="trusted_manager")),
}


def policy(qualifier="", roles=()):
    expression = Expression(kind="binary", op="eq", children=[
        Expression(kind="field_ref", entity=qualifier, name="manager"), PRINCIPAL])
    return RLSIntent("managers", ENTITY, expression, roles=list(roles))


def model_with(manager, *policies, fields=(), extra=()):
    return SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="field-identity", entities=[
        Entity(ENTITY, [Field("id"), Field("amount"), Field("trusted_manager"), manager, *fields]),
        *extra,
    ], rls_intents=list(policies))


def orders(*, shadow=True):
    rows = ROWS if shadow else [{k: v for k, v in row.items() if k != "manager"} for row in ROWS]
    return Dataset.from_records(ENTITY, rows)


def duck_raw(tmp_path, model, dataset, user, roles=frozenset()):
    backend = InMemoryObjectBackend()
    storage = DatasetSnapshotStorage(backend, staging_directory=tmp_path / "staging")
    prepared = storage.prepare("tenant", ENTITY, dataset)
    downloads = []
    original = backend.download_to
    backend.download_to = lambda *a, **k: downloads.append(1) or original(*a, **k)
    executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    try:
        outcome = executor.execute_snapshot(
            tenant_id="tenant", version_id="v1", query=TOTAL, model=model, principal=who(user),
            rls_roles=roles, storage=storage, manifest=prepared.manifest, dataset_name=ENTITY)
    except Exception as exc:
        outcome = exc
    return outcome, len(downloads)


def store(tmp_path, model, *, duck, shadow=True, roles=None):
    built, backend, _ = store_for(tmp_path, model, roles=roles, datasets={ENTITY: orders(shadow=shadow)})
    built._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker") if duck else None
    return built, backend

DENIED = [
    pytest.param(kind, qualifier, roles, held, shadow, id=f"{kind}-{qualifier or 'bare'}-{label}-{tag}")
    for kind in MANAGER_FIELDS
    for qualifier in ("", ENTITY)
    for roles, held, label in (((), frozenset(), "global"), (("managers",), frozenset({"managers"}), "holder"),
                               (("managers",), frozenset(), "non_holder"))
    for shadow, tag in ((True, "shadow"), (False, "no_shadow"))
]


@pytest.mark.parametrize(("kind", "qualifier", "roles", "held", "shadow"), DENIED)
def test_reference_executor_denies_non_physical_policy_identity(kind, qualifier, roles, held, shadow):
    model = model_with(MANAGER_FIELDS[kind], policy(qualifier, roles))
    executor = QueryExecutor(model, principal=who("alice"), rls_roles=held)
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        executor.execute(TOTAL, orders(shadow=shadow))


@pytest.mark.parametrize(("kind", "qualifier", "roles", "held", "shadow"), DENIED)
def test_duckdb_denies_non_physical_policy_identity_before_download(tmp_path, kind, qualifier, roles, held, shadow):
    model = model_with(MANAGER_FIELDS[kind], policy(qualifier, roles))
    outcome, downloads = duck_raw(tmp_path, model, orders(shadow=shadow), "alice", held)
    assert isinstance(outcome, SemanticRLSUnavailableError), outcome
    assert "physical mapping" in str(outcome)
    assert downloads == 0


@pytest.mark.parametrize("duck", [True, False], ids=["duckdb", "legacy_snapshot"])
@pytest.mark.parametrize(("kind", "qualifier", "roles", "held", "shadow"), DENIED)
def test_store_denies_non_physical_policy_identity_before_object_reads(
        tmp_path, duck, kind, qualifier, roles, held, shadow):
    model = model_with(MANAGER_FIELDS[kind], policy(qualifier, roles))
    built, backend = store(tmp_path, model, duck=duck, shadow=shadow,
                           roles={"alice": set(held)})
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        run(built, TOTAL, "alice")
    assert backend.downloads == 0

IDENTITY = {"implicit": Field("manager"), "explicit": Field("manager", source_column="manager")}


@pytest.mark.parametrize("identity", sorted(IDENTITY))
@pytest.mark.parametrize("qualifier", ["", ENTITY], ids=["bare", "qualified"])
def test_physical_identity_policy_keeps_exact_decimal_on_every_engine(tmp_path, monkeypatch, identity, qualifier):
    model = model_with(IDENTITY[identity], policy(qualifier),
                       fields=[Field("label", source_column="label_code")])
    expected = ({"total": ALICE_BY_MANAGER},)
    assert QueryExecutor(model, principal=who("alice")).execute(TOTAL, orders()).rows == expected
    outcome, downloads = duck_raw(tmp_path / "raw", model, orders(), "alice")
    assert outcome.rows == expected and downloads == 1
    with_duck, _ = store(tmp_path / "duck", model, duck=True)
    monkeypatch.setattr(with_duck._snapshot_storage, "load", lambda *a, **k: pytest.fail("legacy hydration"))
    assert run(with_duck, TOTAL, "alice").rows == expected
    legacy, backend = store(tmp_path / "legacy", model, duck=False)
    assert run(legacy, TOTAL, "alice").rows == expected
    assert backend.downloads == 1
    assert run(legacy, TOTAL, "bob").rows == ({"total": Decimal("4.0001")},)


@pytest.mark.parametrize("duck", [True, False], ids=["duckdb", "legacy_snapshot"])
def test_role_scoped_identity_policy_keeps_current_role_semantics(tmp_path, duck):
    model = model_with(Field("manager"), policy(roles=["managers"]))
    built, _ = store(tmp_path, model, duck=duck, roles={"alice": {"managers"}})
    assert run(built, TOTAL, "alice").rows == ({"total": ALICE_BY_MANAGER},)
    assert run(built, TOTAL, "bob").rows == ({"total": None},)


def test_mapped_policy_of_another_entity_does_not_affect_this_entity(tmp_path):
    other = Entity("other", [Field("owner", source_column="trusted_owner")])
    foreign = RLSIntent("others", "other", Expression(kind="binary", op="eq", children=[
        Expression(kind="field_ref", entity="other", name="owner"), PRINCIPAL]))
    model = model_with(Field("manager"), policy(), foreign, extra=[other])
    assert QueryExecutor(model, principal=who("alice")).execute(TOTAL, orders()).rows == (
        {"total": ALICE_BY_MANAGER},)
    outcome, _ = duck_raw(tmp_path, model, orders(), "alice")
    assert outcome.rows == ({"total": ALICE_BY_MANAGER},)
    legacy, _ = store(tmp_path / "legacy", model, duck=False)
    assert run(legacy, TOTAL, "alice").rows == ({"total": ALICE_BY_MANAGER},)


def test_mapping_guard_ignores_unrelated_query_shapes():
    model = model_with(Field("manager"), policy(), fields=[Field("label", source_column="label_code")])
    shaped = replace(TOTAL, select=[*TOTAL.select, SelectItem(Expression(kind="field_ref", name="id"), "id")],
                     group_by=[Expression(kind="field_ref", name="id")])
    rows = QueryExecutor(model, principal=who("alice")).execute(shaped, orders()).rows
    assert {row["id"]: row["total"] for row in rows} == {1: Decimal("10.1250"), 2: Decimal("20.2500")}


@pytest.mark.parametrize(("owner", "column"), [("dim", "manager"), ("fact", "owner")])
@pytest.mark.parametrize("qualified", [False, True], ids=["bare", "qualified"])
@pytest.mark.parametrize("query_name", ["FACT_TOTAL", "BY_REGION"])
def test_relationship_calculated_policy_shadow_is_denied_before_object_reads(
        tmp_path, owner, column, qualified, query_name):
    from apps.dataviz_service.tests import test_relationship_rls as lookups

    reference = Expression(kind="field_ref", entity=owner if qualified else "", name=column)
    policy = RLSIntent("calculated", owner, Expression(kind="binary", op="eq", children=[reference, PRINCIPAL]))
    model = lookups.secured(policy)
    model = replace(model, entities=[
        replace(entity, fields=[
            replace(field, expression=Expression(kind="field_ref", entity=owner, name="name"))
            if field.name == column else field for field in entity.fields
        ]) if entity.name == owner else entity for entity in model.entities
    ])
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        lookups.plan_lookups(model, getattr(lookups, query_name))
    built, backend, _ = lookups.store_for(tmp_path, model)
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        run(built, getattr(lookups, query_name), "alice")
    assert backend.downloads == 0
