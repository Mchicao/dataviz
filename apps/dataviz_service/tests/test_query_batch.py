from __future__ import annotations

import json
import os
from collections.abc import Iterator, Sequence
from datetime import UTC, datetime, timedelta
from typing import Any

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from starlette.testclient import TestClient

from apps.dataviz_service import server
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.platform.contracts import QuotaExceededError
from apps.dataviz_service.runtime.duckdb_executor import (
    QueryDeadlineExceededError,
    QueryResultTooLargeError,
)
from apps.dataviz_service.runtime.errors import QueryInputTooLargeError, SemanticRLSUnavailableError
from apps.dataviz_service.runtime.materializer import RuntimeMaterializationChangedError
from apps.dataviz_service.runtime.query_planner import PolicyViolationError, QueryPlanner
from apps.dataviz_service.security.identity import JWTVerifier, Principal
from apps.dataviz_service.server import QUERY_BATCH_LIMIT, JsonModelEncoder, create_app
from apps.dataviz_service.tests import test_maintenance_purge_postgres as maintenance_pg
from apps.dataviz_service.tests.test_rls_runtime import persisted_store, total_query
from apps.dataviz_service.tests.test_server import DummyVerifier
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression

HEADERS = {"Authorization": "Bearer valid-read-token"}
QUERY = {"from_datasource": "orders"}
URL = "/api/versions/v1/queries"
live_database = maintenance_pg.database
__all__ = ["persisted_store", "live_database"]


class BatchStore:

    def __init__(self, outcomes: Sequence[Dataset | Exception] | Exception | None = None) -> None:
        self.outcomes = outcomes
        self.consumed: list[tuple[str, int]] = []
        self.read_checks = 0
        self.read_allowed: list[bool] = []
        self.batches: list[tuple[list[QuerySpec], str | None]] = []
        self.single_queries = 0

    def ready(self) -> bool:
        return True

    def consume_api_request(self, tenant_id: str, units: int = 1) -> None:
        self.consumed.append((tenant_id, units))

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        self.read_checks += 1
        return self.read_allowed.pop(0) if self.read_allowed else True

    def execute_query(self, tenant_id: str, version_id: str, query: QuerySpec, **_: Any) -> Dataset:
        self.single_queries += 1
        return rows(0)

    def execute_query_batch(
        self, tenant_id: str, version_id: str, queries: Sequence[QuerySpec],
        *, principal: Principal | None = None, materialization_token: str | None = None,
    ) -> list[Dataset | Exception]:
        self.batches.append((list(queries), materialization_token))
        if isinstance(self.outcomes, Exception):
            raise self.outcomes
        if self.outcomes is None:
            return [rows(index) for index, _ in enumerate(queries)]
        return list(self.outcomes)


def rows(value: int) -> Dataset:
    return Dataset(name="orders__result", columns=("total",), rows=({"total": value},))


def client_for(store: Any) -> TestClient:
    return TestClient(create_app(
        store=store, verifier=DummyVerifier(), allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver"],
    ), raise_server_exceptions=False)


@pytest.mark.parametrize("size", [1, 5, QUERY_BATCH_LIMIT])
def test_batch_authorizes_and_charges_quota_once_per_request(size: int) -> None:
    store = BatchStore()
    queries = [{**QUERY, "limit": i + 1} for i in range(size)]
    response = client_for(store).post(URL, json={"queries": queries}, headers=HEADERS)

    assert response.status_code == 200
    assert response.json() == {"results": [
        {"status": 200, "dataset": {"name": "orders__result", "columns": ["total"], "rows": [{"total": index}]}}
        for index in range(size)
    ]}
    assert store.consumed == [("tenant-alpha", size)]
    assert store.read_checks == 3
    assert len(store.batches) == 1 and len(store.batches[0][0]) == size
    assert store.single_queries == 0
    assert "no-store" in response.headers["cache-control"]
    assert "Authorization" in response.headers["vary"]


def test_repeated_queries_share_work_and_preserve_positions_and_quota() -> None:
    store = BatchStore()
    response = client_for(store).post(URL, json={"queries": [
        {**QUERY, "limit": 1}, QUERY, {"limit": 1, **QUERY}, {"from_datasource": ["orders"]}, QUERY,
    ]}, headers=HEADERS)
    assert response.status_code == 200
    results = response.json()["results"]
    assert results[0] == results[2] and results[1] == results[4]
    assert results[3] == {"status": 400, "error": "INVALID_QUERY"}
    assert [q.limit for q in store.batches[0][0]] == [1, None]
    assert store.consumed == [("tenant-alpha", 5)]


def test_batch_is_only_available_on_the_version_query_route() -> None:
    store = BatchStore()
    client = client_for(store)
    for url in ("/api/projects/v1/queries", "/api/projects/p1/versions/v1/queries"):
        assert client.post(url, json={"queries": [QUERY]}, headers=HEADERS).status_code == 404
    assert not store.batches and not store.consumed


def test_query_limits_reject_expensive_shapes_before_execution() -> None:
    store = BatchStore()
    too_wide = {**QUERY, "select": [{"expression": {"kind": "literal", "value": 1}}] * (server.MAX_COLUMNS + 1)}
    response = client_for(store).post(URL, json={"queries": [too_wide, QUERY]}, headers=HEADERS)
    assert response.status_code == 200
    rejected, valid = response.json()["results"]
    assert rejected == {"status": 400, "error": "POLICY_VIOLATION"}
    assert valid["status"] == 200 and len(store.batches[0][0]) == 1


@pytest.mark.parametrize("outcomes", [[], [rows(1), rows(2)]])
def test_mismatched_store_outcomes_never_return_a_shifted_batch(outcomes: list[Dataset]) -> None:
    response = client_for(BatchStore(outcomes)).post(URL, json={"queries": [QUERY]}, headers=HEADERS)
    assert response.status_code == 500 and "dataset" not in response.text


def test_one_failing_visual_does_not_fail_or_leak_into_the_others(monkeypatch: pytest.MonkeyPatch) -> None:
    plan = QueryPlanner.plan

    def guarded(self: QueryPlanner, query: QuerySpec) -> Any:
        if query.from_datasource == "denied":
            raise PolicyViolationError("datasource denied")
        return plan(self, query)

    monkeypatch.setattr(QueryPlanner, "plan", guarded)
    store = BatchStore([rows(7), SemanticRLSUnavailableError("blocked"), QueryInputTooLargeError("big"),
                        RuntimeError("boom"), rows(8)])
    policy_violation = {"from_datasource": "denied"}
    response = client_for(store).post(URL, json={"queries": [
        QUERY, {"not": "a query"}, {**QUERY, "limit": 1}, policy_violation,
        {**QUERY, "limit": 2}, "text", {**QUERY, "limit": 3}, {**QUERY, "limit": 4},
    ]}, headers=HEADERS)

    assert response.status_code == 200
    statuses = [(item["status"], item.get("error")) for item in response.json()["results"]]
    assert statuses == [
        (200, None), (400, "INVALID_QUERY"), (403, "SEMANTIC_RLS_UNAVAILABLE"), (400, "POLICY_VIOLATION"),
        (413, "QUERY_INPUT_TOO_LARGE"), (400, "INVALID_QUERY"), (400, "QUERY_EXECUTION_ERROR"), (200, None),
    ]
    results = response.json()["results"]
    assert [item["dataset"]["rows"] for item in results if item["status"] == 200] == [[{"total": 7}], [{"total": 8}]]
    assert all("dataset" not in item for item in results if item["status"] != 200)
    assert "boom" not in response.text and "blocked" not in response.text
    assert len(store.batches[0][0]) == 5
    assert store.consumed == [("tenant-alpha", 8)]


def test_response_budget_counts_repeated_utf8_bytes_and_stops_execution(monkeypatch: pytest.MonkeyPatch) -> None:
    store = BatchStore()
    consumed = []
    closed = []

    def outcomes(*args: Any, **kwargs: Any) -> Iterator[Dataset]:
        try:
            consumed.append(1)
            yield Dataset.from_records("data", [{"value": "ñ" * 100}])
            consumed.append(2)
            yield rows(7)
        finally:
            closed.append(True)

    monkeypatch.setattr(store, "execute_query_batch", outcomes)
    monkeypatch.setattr(server, "QUERY_BATCH_MAX_BYTES", 500)
    response = client_for(store).post(URL, json={"queries": [QUERY, QUERY, {**QUERY, "limit": 3}]}, headers=HEADERS)
    assert response.status_code == 413
    assert response.json() == {"error": "QUERY_RESULT_TOO_LARGE"}
    assert consumed == [1] and closed == [True]


def test_query_budget_errors_keep_other_results_and_use_single_query_statuses() -> None:
    store = BatchStore([QueryResultTooLargeError("oversize"), QueryDeadlineExceededError("timeout"), rows(8)])
    response = client_for(store).post(URL, json={"queries": [{**QUERY, "limit": n} for n in range(3)]}, headers=HEADERS)
    assert response.status_code == 200
    first, second, third = response.json()["results"]
    assert first == {"status": 413, "error": "QUERY_RESULT_TOO_LARGE"}
    assert second == {"status": 504, "error": "QUERY_DEADLINE_EXCEEDED"}
    assert third["dataset"]["rows"] == [{"total": 8}]


@pytest.mark.parametrize(("error", "status"), [
    (AccessDeniedError(), 403), (ResourceNotFoundError("Version", "v1"), 403),
    (RuntimeMaterializationChangedError("changed"), 412),
])
def test_late_version_failures_discard_preceding_successes(error: Exception, status: int) -> None:
    store = BatchStore([rows(123), error])
    response = client_for(store).post(URL, json={"queries": [QUERY, {**QUERY, "limit": 1}]}, headers=HEADERS)
    assert response.status_code == status
    assert "dataset" not in response.text and "rows" not in response.text


@pytest.mark.parametrize("body", [
    {"queries": []},
    {"queries": [QUERY] * (QUERY_BATCH_LIMIT + 1)},
    {"queries": QUERY},
    {"queries": [QUERY], "extra": True},
    [QUERY],
    "not json",
])
def test_rejects_oversized_or_malformed_batches_before_charging_or_executing(body: Any) -> None:
    store = BatchStore()
    content = body if isinstance(body, str) else json.dumps(body)
    response = client_for(store).post(URL, content=content, headers=HEADERS)

    assert response.status_code == 400
    assert response.json() == {"error": "INVALID_QUERY_BATCH"}
    assert store.consumed == [] and store.batches == [] and store.read_checks == 0


def test_quota_exhaustion_rejects_the_whole_batch_without_execution() -> None:
    store = BatchStore()

    def exhausted(tenant_id: str, units: int = 1) -> None:
        raise QuotaExceededError("The minute request quota was exceeded.")

    store.consume_api_request = exhausted
    response = client_for(store).post(URL, json={"queries": [QUERY] * 3}, headers=HEADERS)

    assert response.status_code == 429
    assert store.batches == [] and store.read_checks == 0


def test_batch_rejects_large_bodies_before_planning_or_quota() -> None:
    store = BatchStore()
    response = client_for(store).post(URL, content=b" " * (server.MAX_JSON_BODY_BYTES + 1), headers=HEADERS)
    assert response.status_code == 413 and response.json()["error"] == "REQUEST_BODY_TOO_LARGE"
    assert store.consumed == [] and store.batches == []


@pytest.mark.parametrize(("error", "status", "code"), [
    (RuntimeMaterializationChangedError("changed"), 412, "RUNTIME_MATERIALIZATION_CHANGED"),
    (ResourceNotFoundError("Version", "v1"), 403, "ACCESS_DENIED"),
    (SemanticRLSUnavailableError("no identity"), 403, "SEMANTIC_RLS_UNAVAILABLE"),
])
def test_version_level_failures_fail_the_whole_batch_closed(error: Exception, status: int, code: str) -> None:
    store = BatchStore(error)
    token = "a" * 64
    response = client_for(store).post(URL, params={"materialization_token": token},
                                      json={"queries": [QUERY, QUERY]}, headers=HEADERS)

    assert response.status_code == status
    assert response.json() == {"error": code}
    assert store.batches[0][1] == token


@pytest.mark.parametrize("executed", [False, True])
def test_revocation_during_planning_or_execution_withholds_every_result(executed: bool) -> None:
    store = BatchStore()
    store.read_allowed = [True, True, False] if executed else [True, False]
    response = client_for(store).post(URL, json={"queries": [QUERY, QUERY]}, headers=HEADERS)

    assert response.status_code == 403
    assert "rows" not in response.text and "dataset" not in response.text
    assert bool(store.batches) is executed


def test_batch_rechecks_expiry_after_rendering(monkeypatch: pytest.MonkeyPatch) -> None:
    store = BatchStore()
    monkeypatch.setattr(server, "_principal_unexpired", lambda _principal: not store.batches)
    response = client_for(store).post(URL, json={"queries": [QUERY]}, headers=HEADERS)
    assert response.status_code == 403 and response.json() == {"error": "ACCESS_DENIED"}
    assert len(store.batches) == 1


def test_batch_time_budget_stops_before_another_query(persisted_store, monkeypatch: pytest.MonkeyPatch) -> None:
    from unittest.mock import Mock

    from apps.dataviz_service.storage import postgres as pg
    from apps.dataviz_service.tests.test_rls_runtime import principal

    store, _ = persisted_store
    clock = Mock()
    clock.monotonic.side_effect = [0.0, 1.0, 60.0]
    monkeypatch.setattr(pg, "time", clock)
    store.execute_query = Mock(return_value=rows(1))
    with pytest.raises(QueryDeadlineExceededError):
        list(store.execute_query_batch("tenant-a", "v1", [total_query(), total_query()], principal=principal()))
    assert store.execute_query.call_count == 1


def test_batch_deadline_includes_delivery_validation(persisted_store, monkeypatch: pytest.MonkeyPatch) -> None:
    from unittest.mock import Mock

    from apps.dataviz_service.storage import postgres as pg
    from apps.dataviz_service.tests.test_rls_runtime import principal

    store, _ = persisted_store
    clock = Mock()
    clock.monotonic.return_value = 0.0
    monkeypatch.setattr(pg, "time", clock)
    validate = store._validate_dashboard_delivery

    def slow_validation(dashboard):
        validate(dashboard)
        clock.monotonic.return_value = dashboard.deadline

    monkeypatch.setattr(store, "_validate_dashboard_delivery", slow_validation)
    with pytest.raises(QueryDeadlineExceededError):
        list(store.execute_query_batch("tenant-a", "v1", [total_query()], principal=principal()))


def test_denied_principals_and_bad_tokens_never_reach_execution() -> None:
    store = BatchStore()
    store.read_allowed = [False]
    client = client_for(store)

    assert client.post(URL, json={"queries": [QUERY]}, headers=HEADERS).status_code == 403
    assert client.post(URL, json={"queries": [QUERY]}).status_code == 401
    assert client.post(URL, json={"queries": [QUERY]},
                       headers={"Authorization": "Bearer no-scope-token"}).status_code == 403
    assert client.post(URL, params={"materialization_token": "bad"}, json={"queries": [QUERY]},
                       headers=HEADERS).status_code == 400
    assert client.post(URL, params={"page": "x"}, json={"queries": [QUERY]}, headers=HEADERS).status_code == 400
    assert client.post(URL, params={"materialization_token": ["a" * 64, "b" * 64]},
                       json={"queries": [QUERY]}, headers=HEADERS).status_code == 400
    assert store.batches == []


def test_batched_queries_apply_rls_per_principal_like_single_queries(persisted_store) -> None:
    store, _ = persisted_store
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_key = jwt.algorithms.RSAAlgorithm.to_jwk(private_key.public_key(), as_dict=True)
    public_key["kid"] = "test-key"
    verifier = JWTVerifier(jwks_by_issuer={"https://auth.dataviz.test": {"keys": [public_key]}},
                           trusted_audiences={"dataviz-api"})
    client = TestClient(create_app(store=store, verifier=verifier, allowed_hosts=["testserver"],
                                   allowed_origins=["https://app.dataviz.test"]))
    owners = QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="field_ref", name="owner"), alias="owner")])
    unknown = QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="field_ref", name="missing_column"), alias="missing")])
    batch = {"queries": [total_query().to_dict(), owners.to_dict(), unknown.to_dict()]}
    for user, total, visible in [("alice", 30, ["alice", "alice"]), ("bob", 900, ["bob"])]:
        token = jwt.encode({
            "sub": user, "tenant_id": "tenant-a", "aud": "dataviz-api", "iss": "https://auth.dataviz.test",
            "scope": "dataviz:read", "exp": datetime.now(UTC) + timedelta(minutes=5),
        }, private_key, algorithm="RS256", headers={"kid": "test-key"})
        headers = {"Authorization": f"Bearer {token}"}
        single = client.post("/api/versions/v1/query", json=total_query().to_dict(), headers=headers)
        response = client.post("/api/versions/v1/queries", json=batch, headers=headers)

        assert response.status_code == 200
        first, second, third = response.json()["results"]
        assert first["dataset"]["rows"] == single.json()["rows"] == [{"total": total}]
        assert sorted(row["owner"] for row in second["dataset"]["rows"]) == visible
        assert third["status"] != 200 and "dataset" not in third
        assert "5000" not in response.text


def test_fast_json_rendering_is_byte_identical_to_the_model_encoder() -> None:
    from decimal import Decimal

    value = {"rows": rows(3), "when": datetime(2026, 1, 2, tzinfo=UTC), "amount": Decimal("1.5"),
             "tags": ("a", "ñ"), "nested": [{"k": 1}]}
    expected = json.dumps(JsonModelEncoder.encode(value), ensure_ascii=False, allow_nan=False,
                          separators=(",", ":")).encode()
    assert JsonModelEncoder.render(value) == expected
    nonfinite = {"rows": [float("nan"), Decimal("Infinity"), float("inf")]}
    assert JsonModelEncoder.render(nonfinite) == b'{"rows":[null,null,null]}'


@pytest.mark.skipif(not os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL"),
                    reason="isolated priority134 PostgreSQL not enabled")
def test_quota_units_are_charged_atomically_against_real_buckets(live_database) -> None:
    store, tenant, _, admin_connection = live_database

    def set_quota(minute: int, day: int) -> None:
        with admin_connection, admin_connection.cursor() as cursor:
            cursor.execute("""INSERT INTO api_quotas(tenant_id,requests_per_minute,requests_per_day)
                VALUES (%s,%s,%s) ON CONFLICT (tenant_id) DO UPDATE
                SET requests_per_minute=EXCLUDED.requests_per_minute, requests_per_day=EXCLUDED.requests_per_day""",
                (tenant, minute, day))
            cursor.execute("DELETE FROM api_usage WHERE tenant_id=%s", (tenant,))

    def usage() -> dict[str, int]:
        with admin_connection, admin_connection.cursor() as cursor:
            cursor.execute("SELECT bucket_kind, request_count FROM api_usage WHERE tenant_id=%s", (tenant,))
            return dict(cursor.fetchall())

    set_quota(5, 1000)
    with pytest.raises(QuotaExceededError):
        store.consume_api_request(tenant, 6)
    assert usage() == {}
    store.consume_api_request(tenant, 3)
    with pytest.raises(QuotaExceededError):
        store.consume_api_request(tenant, 3)
    assert usage() == {"minute": 3, "day": 3}
    store.consume_api_request(tenant, 2)
    with pytest.raises(QuotaExceededError):
        store.consume_api_request(tenant)
    assert usage() == {"minute": 5, "day": 5}

    set_quota(100, 4)
    store.consume_api_request(tenant, 4)
    with pytest.raises(QuotaExceededError):
        store.consume_api_request(tenant, 1)
    assert usage() == {"minute": 4, "day": 4}

    set_quota(0, 0)
    store.consume_api_request(tenant, QUERY_BATCH_LIMIT)
    store.consume_api_request(tenant, QUERY_BATCH_LIMIT)
    assert usage() == {"minute": 2 * QUERY_BATCH_LIMIT, "day": 2 * QUERY_BATCH_LIMIT}
    for invalid in (0, -1, True, 1.5):
        with pytest.raises(ValueError):
            store.consume_api_request(tenant, invalid)


def test_single_query_endpoint_keeps_missing_versions_indistinguishable_from_denied() -> None:
    store = BatchStore()

    def missing(*_: Any, **__: Any) -> Dataset:
        raise ResourceNotFoundError("Version", "v1")

    store.execute_query = missing
    response = client_for(store).post("/api/versions/v1/query", json=QUERY, headers=HEADERS)

    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}
