from __future__ import annotations

from datetime import UTC, datetime, timedelta
from unittest.mock import MagicMock

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from starlette.testclient import TestClient

from apps.dataviz_service.security.identity import JWTVerifier
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_rls_runtime import owner_policy, persisted_store
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)
from core.rust_binary import workspace_binary

__all__ = ["persisted_store"]
pytestmark = pytest.mark.skipif(
    not workspace_binary("dataviz-advanced-analytics").exists(),
    reason="advanced analytics release worker is not built",
)
URL = "/api/versions/v1/analysis"
FIELD = {"kind": "field_ref", "name": ""}


def _model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="orders",
        entities=[Entity(name="orders", fields=[
            Field(name="owner", data_type=DataType.STRING), Field(name="amount", data_type=DataType.INTEGER),
            Field(name="region", data_type=DataType.STRING), Field(name="segment", data_type=DataType.STRING),
            Field(name="churn", data_type=DataType.STRING),
        ])],
        metrics=[Metric(name="Revenue", expression=Expression(kind="agg", name="sum", children=(
            Expression(kind="field_ref", name="amount"),)))],
        rls_intents=[owner_policy()],
    )


def _rows() -> list[dict]:
    rows = []
    for owner, scale in (("alice", 3), ("bob", 1)):
        for region, segment, yes, no in (("West", "Consumer", 16, 4), ("West", "Corporate", 12, 8),
                                         ("East", "Consumer", 8, 12), ("East", "Corporate", 4, 16)):
            for churn, count in (("Yes", yes), ("No", no)):
                rows.extend({"owner": owner, "amount": 10 if region == "West" else 3, "region": region,
                             "segment": segment, "churn": churn} for _ in range(count * scale))
    return rows


@pytest.fixture
def client(persisted_store):
    store, persisted = persisted_store
    data = Dataset.from_records("orders", _rows())
    persisted["dataset"] = {"name": data.name, "columns": list(data.columns), "rows": list(data.rows)}
    persisted["semantic_model"] = _model().to_dict()
    store._max_query_rows = 100_000
    store.execute_query_batch = MagicMock(wraps=store.execute_query_batch)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public = jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key(), as_dict=True)
    public["kid"] = "test-key"
    verifier = JWTVerifier(jwks_by_issuer={"https://auth.dataviz.test": {"keys": [public]}},
                           trusted_audiences={"dataviz-api"})
    app = create_app(store=store, verifier=verifier, allowed_hosts=["testserver"],
                     allowed_origins=["https://app.dataviz.test"])

    def headers(user: str) -> dict[str, str]:
        token = jwt.encode({"sub": user, "tenant_id": "tenant-a", "aud": "dataviz-api",
                            "iss": "https://auth.dataviz.test", "scope": "dataviz:read",
                            "exp": datetime.now(UTC) + timedelta(minutes=5)},
                           key, algorithm="RS256", headers={"kid": "test-key"})
        return {"Authorization": f"Bearer {token}"}

    with TestClient(app) as test_client:
        yield test_client, headers, store


def _influencers_body() -> dict:
    return {"operation": "key_influencers", "outcome": "churn", "factors": ["region", "segment"],
            "count": "__observations", "target": "Yes", "min_group": 5, "query": {
                "from_datasource": "orders", "filters": [], "sort_by": [],
                "select": [{"alias": "churn", "expression": {**FIELD, "name": "churn"}},
                           {"alias": "region", "expression": {**FIELD, "name": "region"}},
                           {"alias": "segment", "expression": {**FIELD, "name": "segment"}},
                           {"alias": "__observations", "expression": {"kind": "agg", "name": "count",
                                                                       "children": [{**FIELD, "name": "churn"}]}}],
                "group_by": [{**FIELD, "name": "churn"}, {**FIELD, "name": "region"},
                             {**FIELD, "name": "segment"}]}}


def test_key_influencers_over_http_is_scoped_by_rls(client):
    test_client, headers, _ = client
    totals = {}
    for user in ("alice", "bob"):
        response = test_client.post(URL, json=_influencers_body(), headers=headers(user))
        assert response.status_code == 200, response.text
        assert response.headers["cache-control"] == "private, no-store"
        result = response.json()["result"]
        totals[user] = result["total"]
        top = result["influencers"][0]
        assert (top["factor"], top["member"]) == ("region", "West")
        assert result["model"]["converged"] is True
    assert totals == {"alice": 240, "bob": 80}


def test_denied_principal_never_executes_queries(client):
    test_client, headers, store = client
    response = test_client.post(URL, json=_influencers_body(), headers=headers("mallory"))
    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}
    store.execute_query_batch.assert_not_called()
    response = test_client.post(URL, json=_influencers_body())
    assert response.status_code == 401


def test_raw_sql_and_unknown_operations_are_rejected(client):
    test_client, headers, store = client
    for body in ({"operation": "sql", "sql": "select 1"},
                 {**_influencers_body(), "raw_sql": "select * from orders"}):
        response = test_client.post(URL, json=body, headers=headers("alice"))
        assert response.status_code == 400
    store.execute_query_batch.assert_not_called()


def test_decomposition_over_http_recommends_highest_branch(client):
    test_client, headers, _ = client
    body = {"operation": "decomposition", "mode": "high", "value": "Revenue", "path": [
        {"field": {"name": "region"}, "value": "West"}], "candidates": [
        {"alias": "segment", "field": {"name": "segment"}}, {"alias": "churn", "field": {"name": "churn"}}],
        "query": {"from_datasource": "orders", "filters": [], "group_by": [], "sort_by": [],
                  "select": [{"alias": "Revenue", "expression": {"kind": "measure_ref", "name": "Revenue"}}]}}
    response = test_client.post(URL, json=body, headers=headers("alice"))
    assert response.status_code == 200, response.text
    result = response.json()["result"]
    assert result["recommendation"] == {"alias": "churn", "value": "Yes", "metric": 840, "share": 0.7,
                                        "members": 2}


def test_question_over_http_resolves_governed_query_and_follow_up(client):
    test_client, headers, _ = client
    response = test_client.post(URL, json={"operation": "ask", "question": "Revenue by region",
                                           "datasource": "orders"}, headers=headers("alice"))
    assert response.status_code == 200, response.text
    first = response.json()
    assert first["result"]["intent"] == "bar"
    assert dict(zip(first["data"]["region"], first["data"]["Revenue"], strict=True)) == {"West": 1200, "East": 360}
    follow = test_client.post(URL, json={"operation": "ask", "question": "and only Consumer",
                                         "datasource": "orders", "context": first["result"]["interpretation"]},
                              headers=headers("alice"))
    assert follow.status_code == 200, follow.text
    data = follow.json()["data"]
    assert dict(zip(data["region"], data["Revenue"], strict=True)) == {"West": 600, "East": 180}
    bob = test_client.post(URL, json={"operation": "ask", "question": "Revenue", "datasource": "orders"},
                           headers=headers("bob"))
    assert bob.json()["data"]["Revenue"] == [520]


def test_store_row_cap_fails_closed_instead_of_feeding_partial_counts(client):
    test_client, headers, store = client
    store._max_query_rows = 100
    response = test_client.post(URL, json=_influencers_body(), headers=headers("alice"))
    assert response.status_code == 413
    assert response.json()["error"] == "QUERY_INPUT_TOO_LARGE"
    assert "result" not in response.json()
