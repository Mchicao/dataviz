import json
from contextlib import contextmanager
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from unittest.mock import MagicMock, patch

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.runtime.duckdb_executor import DuckDBLimits, QueryResultTooLargeError
from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.materializer import RuntimeMaterializationChangedError
from apps.dataviz_service.security.identity import JWTVerifier, Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.postgres import PostgresStore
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
    Parameter,
    Relationship,
    RLSIntent,
    SemanticModel,
)


def principal(user_id: str = "alice", **overrides: object) -> Principal:
    return Principal.model_validate({
        "id": user_id,
        "tenant_id": "tenant-a",
        "issuer": "https://auth.dataviz.test",
        "audiences": frozenset({"dataviz-api"}),
        "scopes": frozenset({Scope.READ}),
        "expires_at": datetime.now(UTC) + timedelta(hours=1),
        **overrides,
    })


def owner_policy(*, roles: list[str] | None = None) -> RLSIntent:
    return RLSIntent(
        name="owner_only", entity="orders", roles=roles or [],
        expression=Expression(kind="binary", op="eq", children=(
            Expression(kind="field_ref", name="owner", entity="orders"),
            Expression(kind="principal"),
        )),
    )


def model(*policies: RLSIntent) -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="orders",
        entities=[Entity(name="orders", fields=[
            Field(name="owner"), Field(name="amount"), Field(name="region"),
        ])], rls_intents=list(policies or [owner_policy()]),
        parameters=[Parameter(name="selected_owner", data_type=DataType.STRING)],
    )


def dataset() -> Dataset:
    return Dataset.from_records("orders", [
        {"owner": "alice", "amount": 10, "region": "North"},
        {"owner": "bob", "amount": 900, "region": "South"},
        {"owner": "alice", "amount": 20, "region": "South"},
        {"owner": None, "amount": 5000, "region": "North"},
    ])


def total_query(expression: Expression | None = None) -> QuerySpec:
    return QuerySpec(from_datasource="orders", select=[SelectItem(
        expression or Expression(kind="agg", name="sum", children=(
            Expression(kind="field_ref", name="amount"),
        )), alias="total",
    )])


def test_two_users_receive_only_their_rows_and_totals() -> None:
    for user_id, total, count in [("alice", 30, 2), ("bob", 900, 1)]:
        executor = QueryExecutor(model(), principal=principal(user_id))
        rows = executor.execute(QuerySpec(from_datasource="orders"), dataset()).rows
        assert len(rows) == count
        assert {row["owner"] for row in rows} == {user_id}
        assert executor.execute(total_query(), dataset()).rows == ({"total": total},)


def test_client_parameters_and_filters_cannot_expand_rls() -> None:
    query = replace(total_query(), parameters={"principal": "bob", "owner": "bob"})
    assert QueryExecutor(model(), principal=principal()).execute(query, dataset()).rows == (
        {"total": 30},
    )
    query = replace(query, filters=[Predicate(
        op="eq", expression=Expression(kind="field_ref", name="owner"), values=["bob"],
    )])
    assert QueryExecutor(model(), principal=principal()).execute(query, dataset()).rows == (
        {"total": None},
    )


def test_fixed_lod_cannot_recover_restricted_rows() -> None:
    query = total_query(Expression(kind="lod", name="fixed", children=(
        total_query().select[0].expression,
    )))
    output = QueryExecutor(model(), principal=principal()).execute(query, dataset())
    assert {row["total"] for row in output.rows} == {30}


def test_global_policies_intersect_instead_of_widening_access() -> None:
    north = RLSIntent(name="north", entity="orders", expression=Expression(
        kind="binary", op="eq", children=(
            Expression(kind="field_ref", name="region"),
            Expression(kind="literal", value="North"),
        ),
    ))
    output = QueryExecutor(model(owner_policy(), north), principal=principal()).execute(
        total_query(), dataset(),
    )
    assert output.rows == ({"total": 10},)


def test_roles_require_server_assignments_and_do_not_bypass_global_policies() -> None:
    secured = model(owner_policy(roles=["viewer"]))
    user = principal(roles=frozenset({"viewer", "owner"}))
    denied = QueryExecutor(secured, principal=user).execute(total_query(), dataset())
    assert denied.rows == ({"total": None},)
    allowed = QueryExecutor(secured, principal=user, rls_roles=frozenset({"viewer"}))
    assert allowed.execute(total_query(), dataset()).rows == ({"total": 30},)


def test_missing_identity_and_admin_scope_do_not_bypass_rls() -> None:
    with pytest.raises(SemanticRLSUnavailableError):
        QueryExecutor(model()).execute(total_query(), dataset())
    admin = principal("bob", scopes=frozenset({Scope.ADMIN}))
    assert QueryExecutor(model(), principal=admin).execute(total_query(), dataset()).rows == (
        {"total": 900},
    )


@pytest.mark.parametrize("expression", [
    Expression(kind="parameter_ref", name="selected_owner"),
    Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="amount"),)),
    Expression(kind="literal", value="truthy"),
    Expression(kind="binary", op="or", children=(
        Expression(kind="literal", value=True), Expression(kind="literal", value=1),
    )),
])
def test_unsupported_policy_never_returns_rows_even_for_empty_dataset(expression: Expression) -> None:
    secured = model(RLSIntent(name="invalid", entity="orders", expression=expression))
    for data in (dataset(), replace(dataset(), rows=())):
        with pytest.raises(SemanticRLSUnavailableError):
            QueryExecutor(secured, principal=principal()).execute(total_query(), data)


def test_missing_email_fails_closed_and_null_comparisons_do_not_grant_rows() -> None:
    policy = replace(owner_policy(), expression=Expression(kind="binary", op="eq", children=(
        Expression(kind="field_ref", name="owner"),
        Expression(kind="principal", name="email"),
    )))
    with pytest.raises(SemanticRLSUnavailableError):
        QueryExecutor(model(policy), principal=principal()).execute(total_query(), dataset())
    not_owner = replace(owner_policy(), expression=Expression(
        kind="unary", op="not", children=(owner_policy().expression,),
    ))
    assert QueryExecutor(model(not_owner), principal=principal()).execute(
        total_query(), dataset(),
    ).rows == ({"total": 900},)


def test_relationship_propagation_is_blocked_until_supported() -> None:
    secured = replace(model(), relationships=[Relationship(
        name="owners", from_entity="orders", from_fields=["owner"],
        to_entity="orders", to_fields=["owner"],
    )])
    with pytest.raises(SemanticRLSUnavailableError):
        QueryExecutor(secured, principal=principal()).execute(total_query(), dataset())


def test_wrong_datasource_identity_cannot_skip_a_policy() -> None:
    with pytest.raises(SemanticRLSUnavailableError):
        QueryExecutor(model(), principal=principal()).execute(
            QuerySpec(from_datasource="public"), replace(dataset(), name="public"),
        )


@pytest.fixture
def persisted_store():
    data = dataset()
    plan = RenderPlan(schema_version=RENDER_VERSION, visuals=[VisualSpec(
        name="sales", kind="card", data_roles={"value": "measure:total"}, query=total_query(),
    )])
    persisted = {
        "semantic_model": model().to_dict(), "presentation_ir": None,
        "interaction_ir": None, "checksum": None, "status": "ready",
        "dataset": {"name": data.name, "columns": list(data.columns), "rows": list(data.rows)},
        "render_plan": plan.to_dict(), "runtime_results": {"visuals": {"secret": 5930}},
        "credential_scan": None, "runtime_revision": "original",
    }
    store = object.__new__(PostgresStore)
    store._max_query_rows = 100
    cursor = MagicMock()
    cursor.fetchone.return_value = persisted

    @contextmanager
    def transaction(_tenant_id: str):
        yield cursor

    store.transaction = transaction
    store.consume_api_request = lambda _tenant, _units=1: None
    store.can_read_version = lambda tenant, user, version: (
        tenant == "tenant-a" and user in {"alice", "bob"} and version == "v1"
    )
    return store, persisted


@pytest.mark.parametrize("first_page", [True, False])
def test_revoking_rls_role_before_delivery_withholds_results(persisted_store, first_page):
    store, row = persisted_store
    row["semantic_model"] = model(owner_policy(roles=["viewer"])).to_dict()
    store.get_version = MagicMock()
    store.authorization_grants = MagicMock(side_effect=[({"viewer"}, set()), (set(), set())])
    with pytest.raises(SemanticRLSUnavailableError):
        store.get_runtime_payload("tenant-a", "v1", principal=principal(), first_page=first_page)
    assert store.can_read_version("tenant-a", "alice", "v1")


def test_runtime_projects_navigation_without_private_state(persisted_store):
    store, row = persisted_store
    back = {"kind": "back", "trigger_source_id": "return", "target_page_id": None}
    drill = {
        "target_visual_id": "details", "hierarchy_levels": ["Region"],
        "drill_through_page_id": "detail", "allow_drill_down": False, "allow_drill_up": False,
    }
    row["interaction_ir"] = {"pages": [{
        "page_id": "Overview", "filters": [{"value": "private"}],
        "navigations": [{**back, "parameters": {"private": True}}, {"kind": "url", "target_url": "private"}],
        "drills": [{**drill, "drill_id": "internal"}],
    }]}
    payload = store.get_runtime_payload("tenant-a", "v1", principal=principal(), first_page=True)
    assert payload["plan"]["metadata"]["interaction_ir"]["pages"] == [
        {"page_id": "Overview", "navigations": [back], "drills": [drill]},
    ]
    assert "interaction_ir" not in row["render_plan"].get("metadata", {})


def test_single_query_rejects_replacement_before_delivery(persisted_store):
    store, row = persisted_store
    with store.transaction("tenant-a") as cursor:
        cursor.fetchone.side_effect = [row, {"runtime_revision": "replacement"}]
    with pytest.raises(RuntimeMaterializationChangedError):
        store.execute_query("tenant-a", "v1", total_query(), principal=principal())


def test_batch_rejects_replacement_after_last_cached_read(persisted_store):
    store, row = persisted_store
    batch = store.execute_query_batch("tenant-a", "v1", [total_query(), total_query()], principal=principal())
    assert next(batch).rows == ({"total": 30},)
    assert next(batch).rows == ({"total": 30},)
    row["runtime_revision"] = "replaced"
    with pytest.raises(RuntimeMaterializationChangedError):
        next(batch)


def test_http_signed_identity_scopes_queries_and_runtime_without_shared_cache(persisted_store) -> None:
    store, persisted = persisted_store
    plan = RenderPlan.from_dict(persisted["render_plan"])
    plan.visuals.append(VisualSpec(
        name="owners", kind="table", page="Owner details & totals", data_roles={"value": "field:owner"},
        query=QuerySpec(from_datasource="orders"),
    ))
    persisted["render_plan"] = plan.to_dict()
    store.execute_query = MagicMock(wraps=store.execute_query)
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_key = jwt.algorithms.RSAAlgorithm.to_jwk(private_key.public_key(), as_dict=True)
    public_key["kid"] = "test-key"
    verifier = JWTVerifier(
        jwks_by_issuer={"https://auth.dataviz.test": {"keys": [public_key]}},
        trusted_audiences={"dataviz-api"},
    )
    app = create_app(
        store=store, verifier=verifier, allowed_hosts=["testserver"],
        allowed_origins=["https://app.dataviz.test"],
    )
    with TestClient(app) as client:
        for user, expected in [("alice", 30), ("bob", 900), ("alice", 30)]:
            claims = {
                "sub": user, "tenant_id": "tenant-a", "aud": "dataviz-api",
                "iss": "https://auth.dataviz.test", "scope": "dataviz:read",
                "exp": datetime.now(UTC) + timedelta(minutes=5),
            }
            token = jwt.encode(claims, private_key, algorithm="RS256", headers={"kid": "test-key"})
            headers = {"Authorization": f"Bearer {token}"}
            query = client.post("/api/versions/v1/query", json=total_query().to_dict(), headers=headers)
            assert query.status_code == 200
            assert query.json()["rows"] == [{"total": expected}]
            store.execute_query.reset_mock()
            runtime = client.get("/api/versions/v1/runtime", headers=headers)
            assert runtime.status_code == 200
            owners = [user] * (2 if user == "alice" else 1)
            whole = {
                "plan": plan.to_dict(),
                "results": {"schema_version": "2.0.0", "visuals": {
                    "sales": {"measure:total": expected}, "owners": {"field:owner": owners},
                }, "forecast_models": {}},
            }
            assert runtime.content == json.dumps(whole, separators=(",", ":"), ensure_ascii=False).encode()
            whole = runtime.json()
            assert store.execute_query.call_count == 2
            assert "secret" not in runtime.text
            store.execute_query.reset_mock()
            first = client.get("/api/versions/v1/runtime?first_page=true", headers=headers)
            assert first.status_code == 200
            token = first.json()["materialization_token"]
            assert len(token) == 64
            assert first.json() == {
                **whole, "page_id": "Overview", "materialization_token": token,
                "results": {**whole["results"], "visuals": {"sales": {"measure:total": expected}}},
            }
            assert store.execute_query.call_count == 1
            store.execute_query.reset_mock()
            next_page = client.get("/api/versions/v1/runtime", params={
                "page": "Owner details & totals", "materialization_token": token,
            }, headers=headers)
            assert next_page.status_code == 200
            assert next_page.json() == {
                **whole, "page_id": "Owner details & totals", "materialization_token": token,
                "results": {**whole["results"], "visuals": {"owners": {"field:owner": owners}}},
            }
            assert store.execute_query.call_count == 1
            for response in (query, runtime, first, next_page):
                assert "no-store" in response.headers["cache-control"]
                assert "Authorization" in response.headers["vary"]
        store.execute_query.reset_mock()
        assert client.get("/api/versions/v1/runtime?page=unknown", headers=headers).status_code == 404
        assert client.get("/api/versions/v1/runtime?page=Overview&first_page=true", headers=headers).status_code == 400
        assert client.get("/api/versions/v1/runtime?page=Overview").status_code == 401
        assert client.get("/api/versions/v1/runtime", params={
            "page": "unknown", "materialization_token": "0" * 64,
        }, headers=headers).status_code == 412
        store.execute_query.assert_not_called()
        stale_query = client.post("/api/versions/v1/query", params={"materialization_token": "0" * 64},
                                  json=total_query().to_dict(), headers=headers)
        assert stale_query.status_code == 412
        assert "rows" not in stale_query.json()
        store.execute_query.reset_mock()
        stale_batch = client.post("/api/versions/v1/queries", params={"materialization_token": "0" * 64},
                                  json={"queries": [total_query().to_dict()]}, headers=headers)
        assert stale_batch.status_code == 412
        assert stale_batch.json() == {"error": "RUNTIME_MATERIALIZATION_CHANGED"}
        store.execute_query.assert_not_called()
        claims["sub"] = "alice"
        claims["tenant_id"] = "tenant-b"
        foreign = jwt.encode(claims, private_key, algorithm="RS256", headers={"kid": "test-key"})
        denied = client.post("/api/versions/v1/query", json=total_query().to_dict(), headers={
            "Authorization": f"Bearer {foreign}",
        })
        assert denied.status_code == 403
        assert "rows" not in denied.json()
        for selector in ("first_page=true", "page=Overview", "page=unknown"):
            assert client.get(f"/api/versions/v1/runtime?{selector}", headers={
                "Authorization": f"Bearer {foreign}",
            }).status_code == 403
        store.execute_query.assert_not_called()


def test_storage_rejects_cross_tenant_identity_before_loading_rows(persisted_store) -> None:
    store, _ = persisted_store
    foreign = principal(tenant_id="tenant-b")
    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant-a", "v1", total_query(), principal=foreign)
    with pytest.raises(SemanticRLSUnavailableError):
        list(store.execute_query_batch("tenant-a", "v1", [total_query()], principal=foreign))
    with pytest.raises(SemanticRLSUnavailableError):
        list(store.execute_query_batch("tenant-a", "v1", [total_query()]))
    with pytest.raises(SemanticRLSUnavailableError):
        store.get_runtime_payload("tenant-a", "v1", principal=foreign)


def email_policy_model() -> SemanticModel:
    return model(replace(owner_policy(), expression=Expression(kind="binary", op="eq", children=(
        Expression(kind="field_ref", name="owner"), Expression(kind="principal", name="email"),
    ))))


def renamed_owner_model() -> SemanticModel:
    return replace(model(), entities=[Entity(name="orders", fields=[
        Field(name="owner", source_column="owner_code"), Field(name="amount"), Field(name="region"),
    ])])


def uncatalogued_datasource_model() -> SemanticModel:
    return replace(model(), entities=[Entity(name="customers", fields=[Field(name="owner")])], rls_intents=[
        RLSIntent(name="customer_owner", entity="customers", roles=[], expression=Expression(
            kind="binary", op="eq", children=(Expression(kind="field_ref", name="owner"), Expression(kind="principal")),
        )),
    ])


@pytest.mark.parametrize(("semantic_model", "message"), [
    (email_policy_model, "required RLS identity attribute is missing"),
    (renamed_owner_model, "RLS physical mapping is not safely supported"),
    (uncatalogued_datasource_model, "RLS datasource has no canonical entity"),
])
def test_query_free_runtime_page_requires_report_rls_identity(persisted_store, semantic_model, message) -> None:
    store, persisted = persisted_store
    persisted["semantic_model"] = semantic_model().to_dict()
    persisted["render_plan"]["visuals"].insert(0, VisualSpec(name="cover", kind="text_box", page="Cover").to_dict())
    with pytest.raises(SemanticRLSUnavailableError, match=message):
        store.get_runtime_payload("tenant-a", "v1", principal=principal())
    with patch.object(store, "execute_query", wraps=store.execute_query) as execute:
        for selection in ({"first_page": True}, {"page_id": "Cover"}):
            with pytest.raises(SemanticRLSUnavailableError, match=message):
                store.get_runtime_payload("tenant-a", "v1", principal=principal(), **selection)
        execute.assert_not_called()


def test_query_free_runtime_page_returns_once_report_rls_identity_is_complete(persisted_store) -> None:
    store, persisted = persisted_store
    persisted["semantic_model"] = email_policy_model().to_dict()
    persisted["render_plan"]["visuals"].insert(0, VisualSpec(name="cover", kind="text_box", page="Cover").to_dict())
    assert store.get_runtime_payload("tenant-a", "v1", principal=principal(email="viewer@example.test"), first_page=True)[
        "results"
    ]["visuals"] == {"cover": {}}


def test_storage_resolves_policy_roles_from_durable_grants(persisted_store) -> None:
    store, persisted = persisted_store
    persisted["semantic_model"] = model(owner_policy(roles=["viewer"])).to_dict()
    store.get_version = lambda *_args: MagicMock(project_id="project-a")
    store.authorization_grants = MagicMock(return_value=(set(), set()))
    user = principal(roles=frozenset({"viewer"}))
    assert store.execute_query("tenant-a", "v1", total_query(), principal=user).rows == (
        {"total": None},
    )
    store.authorization_grants.return_value = ({"viewer"}, set())
    assert store.execute_query("tenant-a", "v1", total_query(), principal=user).rows == (
        {"total": 30},
    )
    store.authorization_grants.return_value = (set(), set())
    assert store.get_runtime_payload("tenant-a", "v1", principal=user)["results"]["visuals"] == {
        "sales": {"measure:total": None},
    }


@pytest.mark.parametrize("endpoint", ["query", "queries"])
def test_role_revocation_withholds_results_even_with_read_permission(persisted_store, endpoint) -> None:
    store, persisted = persisted_store
    persisted["semantic_model"] = model(owner_policy(roles=["viewer"])).to_dict()
    store.get_version = MagicMock(return_value=MagicMock(project_id="project-a"))
    store.authorization_grants = MagicMock(side_effect=[({"viewer"}, set()), (set(), set())])
    verifier = MagicMock()
    verifier.verify.return_value = principal()
    app = create_app(store=store, verifier=verifier, allowed_hosts=["testserver"],
                     allowed_origins=["https://app.dataviz.test"])
    with TestClient(app) as client:
        query = total_query().to_dict()
        body = query if endpoint == "query" else {"queries": [query, {"from_datasource": "orders"}]}
        response = client.post(f"/api/versions/v1/{endpoint}", headers={"Authorization": "Bearer fixture"},
                               json=body)
    assert response.status_code == 403
    assert response.json() == {"error": "SEMANTIC_RLS_UNAVAILABLE"}


def test_fallback_checks_result_size_before_user_limit_without_truncating_rls_aggregate(persisted_store) -> None:
    store, _ = persisted_store
    store._duckdb_executor = MagicMock(limits=DuckDBLimits(max_result_rows=1))
    detail = QuerySpec(from_datasource="orders", limit=2)
    with pytest.raises(QueryResultTooLargeError):
        store.execute_query("tenant-a", "v1", detail, principal=principal())
    failed, total = store.execute_query_batch("tenant-a", "v1", [detail, total_query()], principal=principal())
    assert isinstance(failed, QueryResultTooLargeError)
    assert total.rows == ({"total": 30},)


@pytest.mark.parametrize("has_rls", [True, False])
def test_knowledge_does_not_return_global_insights_for_a_protected_model(has_rls: bool) -> None:
    secured = model() if has_rls else replace(model(), rls_intents=[])
    cursor = MagicMock()
    cursor.fetchone.return_value = {"asset_id": "metric-asset", "canonical_version_id": "v1"}
    cursor.fetchall.side_effect = (
        [[], []] if has_rls else [[], [{"statement": "Global total: 5930"}], []]
    )
    store = object.__new__(PostgresStore)
    store.transaction = MagicMock()
    store.transaction.return_value.__enter__.return_value = cursor
    registry = PostgresKnowledgeRegistry(store)
    registry._version_snapshot = MagicMock(return_value=({}, secured, None, None))
    result = registry.describe_metric("tenant-a", "total")
    assert result["insights"] == ([] if has_rls else [{"statement": "Global total: 5930"}])
