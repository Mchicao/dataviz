
from __future__ import annotations

import asyncio
import contextlib
import json
import time
import uuid
from datetime import UTC, datetime, timedelta
from typing import Any

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Job, JobStatus, Scope
from apps.dataviz_service.runtime.errors import (
    OpaqueDAXExecutionUnavailableError,
    QueryInputTooLargeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.server import JsonModelEncoder, create_app
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec


class DummyStore:

    def __init__(self) -> None:
        self.ready_state = True
        self.read_allowed = True
        self.consumed_tenants: list[str] = []
        self.dataset_to_return = Dataset(
            name="sales_result",
            columns=("region", "amount"),
            rows=({"region": "North", "amount": 100},),
        )
        self.execute_query = self._execute_query
        self.run_allowed = True
        self.enqueued_jobs: list[tuple[str, dict[str, Any]]] = []

    def ready(self) -> bool:
        return self.ready_state

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        return self.read_allowed

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
    ) -> dict[str, Any]:
        return {
            "plan": {"visuals": []},
            "results": {"visuals": {}},
        }

    def consume_api_request(self, tenant_id: str) -> None:
        self.consumed_tenants.append(tenant_id)

    def can_run_version_jobs(
        self, tenant_id: str, principal_id: str, project_id: str, version_id: str
    ) -> bool:
        return self.run_allowed

    def enqueue_job(
        self,
        *,
        tenant_id: str,
        job_id: str,
        project_id: str,
        version_id: str,
        job_type: str,
        input_payload: dict[str, Any],
        idempotency_key: str,
    ) -> tuple[Job, bool]:
        self.enqueued_jobs.append((job_type, dict(input_payload)))
        return (
            Job(
                id=job_id,
                tenant_id=tenant_id,
                project_id=project_id,
                version_id=version_id,
                job_type=job_type,
                status=JobStatus.PENDING,
                idempotency_key=idempotency_key,
                created_at=datetime.utcnow(),
            ),
            True,
        )

    def _execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
    ) -> Dataset:
        return self.dataset_to_return


class DummyVerifier:

    def verify(self, token: str) -> Principal:
        if token == "valid-read-token":
            return Principal(
                id="user-1",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=datetime.now(UTC) + timedelta(hours=1),
            )
        if token == "valid-admin-token":
            return Principal(
                id="admin-1",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.ADMIN}),
                expires_at=datetime.now(UTC) + timedelta(hours=1),
            )
        if token == "no-scope-token":
            return Principal(
                id="user-2",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset(),
                expires_at=datetime.now(UTC) + timedelta(hours=1),
            )
        raise OIDCTokenError("Token no válido")


@pytest.fixture()
def dummy_store() -> DummyStore:
    return DummyStore()


@pytest.fixture()
def client(dummy_store: DummyStore) -> TestClient:
    app = create_app(
        store=dummy_store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    return TestClient(app)


def test_healthz_and_readyz(client: TestClient, dummy_store: DummyStore) -> None:
    res_h = client.get("/healthz")
    assert res_h.status_code == 200
    assert res_h.json() == {"status": "ok"}

    res_r = client.get("/readyz")
    assert res_r.status_code == 200
    assert res_r.json() == {"status": "ready"}

    dummy_store.ready_state = False
    res_not_ready = client.get("/readyz")
    assert res_not_ready.status_code == 503
    assert res_not_ready.json() == {"status": "not_ready"}


def test_query_route_unauthenticated(client: TestClient) -> None:
    response = client.post(
        "/api/versions/v-1/query",
        json={"from_datasource": "sales"},
    )
    assert response.status_code == 401
    assert response.json()["error"] == "OIDC_TOKEN_INVALID"


def test_query_route_insufficient_scope(client: TestClient) -> None:
    response = client.post(
        "/api/versions/v-1/query",
        headers={"Authorization": "Bearer no-scope-token"},
        json={"from_datasource": "sales"},
    )
    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}


def test_query_route_tenant_isolation_bola(client: TestClient, dummy_store: DummyStore) -> None:
    dummy_store.read_allowed = False
    response = client.post(
        "/api/versions/v-1/query",
        headers={"Authorization": "Bearer valid-read-token"},
        json={"from_datasource": "sales"},
    )
    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}


def test_query_route_invalid_json_body(client: TestClient) -> None:
    response = client.post(
        "/api/versions/v-1/query",
        headers={
            "Authorization": "Bearer valid-read-token",
            "Content-Type": "application/json",
        },
        content="not valid json",
    )
    assert response.status_code == 400
    assert response.json() == {"error": "INVALID_QUERY"}


def test_query_route_invalid_query_ast(client: TestClient) -> None:
    bad_payload = {
        "from_datasource": "sales",
        "filters": [
            {
                "op": "raw_sql",
                "expression": {"kind": "field_ref", "name": "id"},
                "values": ["1 OR 1=1"],
            }
        ],
    }
    response = client.post(
        "/api/versions/v-1/query",
        headers={"Authorization": "Bearer valid-read-token"},
        json=bad_payload,
    )
    assert response.status_code == 400
    assert response.json() == {"error": "INVALID_QUERY"}


def test_query_route_policy_violation(client: TestClient) -> None:
    leaked_payload = {
        "from_datasource": "sales",
        "raw_sql": "DROP TABLE users;",
    }
    response = client.post(
        "/api/versions/v-1/query",
        headers={"Authorization": "Bearer valid-read-token"},
        json=leaked_payload,
    )
    assert response.status_code == 400
    assert response.json()["error"] in ("INVALID_QUERY", "POLICY_VIOLATION")


def test_query_route_success(client: TestClient, dummy_store: DummyStore) -> None:
    valid_query = {
        "from_datasource": "sales",
        "select": [
            {
                "expression": {"kind": "field_ref", "name": "region"},
                "alias": "region",
            },
            {
                "expression": {"kind": "field_ref", "name": "amount"},
                "alias": "amount",
            },
        ],
    }
    response = client.post(
        "/api/versions/v-100/query",
        headers={"Authorization": "Bearer valid-read-token"},
        json=valid_query,
    )
    assert response.status_code == 200
    data = response.json()
    assert data["name"] == "sales_result"
    assert data["columns"] == ["region", "amount"]
    assert data["rows"] == [{"region": "North", "amount": 100}]
    assert "tenant-alpha" in dummy_store.consumed_tenants


def test_job_submission_selects_powerbi_handler_server_side(
    client: TestClient, dummy_store: DummyStore
) -> None:
    response = client.post(
        "/api/projects/project-a/versions/version-a/jobs",
        headers={
            "Authorization": "Bearer valid-admin-token",
            "Idempotency-Key": str(uuid.uuid4()),
        },
        json={
            "source_key": "tenant-alpha/uploads/project-a/report.zip",
            "source_name": "report.pbip.zip",
            "source_kind": "power_bi",
        },
    )

    assert response.status_code == 201
    assert dummy_store.enqueued_jobs == [
        (
            "POWER_BI_IMPORT",
            {
                "source_key": "tenant-alpha/uploads/project-a/report.zip",
                "source_name": "report.pbip.zip",
                "display_name": None,
            },
        )
    ]


def test_query_route_unmaterialized_fallback(client: TestClient, dummy_store: DummyStore) -> None:
    del dummy_store.execute_query
    valid_query = {"from_datasource": "sales"}
    response = client.post(
        "/api/versions/v-1/query",
        headers={"Authorization": "Bearer valid-read-token"},
        json=valid_query,
    )
    assert response.status_code == 409
    assert response.json() == {"error": "RUNTIME_NOT_MATERIALIZED"}


class FailingQueryStore(DummyStore):

    def __init__(self, error: Exception) -> None:
        super().__init__()
        self._error = error

    def _execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
    ) -> Dataset:
        raise self._error


class RLSBlockedStore(DummyStore):

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
    ) -> dict[str, Any]:
        raise SemanticRLSUnavailableError("sensitive internal policy detail")

    def _execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
    ) -> Dataset:
        raise SemanticRLSUnavailableError("sensitive internal policy detail")


class BlockingStore(DummyStore):

    block_seconds = 0.15

    def __init__(self) -> None:
        super().__init__()
        self.window: tuple[float, float] | None = None
        self._window_start: float | None = None

    def _enter_blocking_window(self) -> None:
        if self._window_start is None:
            self._window_start = time.monotonic()

    def consume_api_request(self, tenant_id: str) -> None:
        self._enter_blocking_window()
        time.sleep(self.block_seconds)
        self.consumed_tenants.append(tenant_id)

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        self._enter_blocking_window()
        time.sleep(self.block_seconds)
        return self.read_allowed

    def _execute_query(
        self, tenant_id: str, version_id: str, query: QuerySpec,
        *, principal: Principal | None = None,
    ) -> Dataset:
        assert self._window_start is not None
        time.sleep(self.block_seconds)
        self.window = (self._window_start, time.monotonic())
        return self.dataset_to_return

async def _post_query_asgi(
    app: Any, version_id: str, token: str, payload: dict[str, Any]
) -> tuple[int, dict[str, Any]]:
    body = json.dumps(payload).encode("utf-8")
    path = f"/api/versions/{version_id}/query"
    scope = {
        "type": "http",
        "asgi": {"version": "3.0", "spec_version": "2.3"},
        "http_version": "1.1",
        "method": "POST",
        "scheme": "http",
        "path": path,
        "raw_path": path.encode("utf-8"),
        "query_string": b"",
        "root_path": "",
        "headers": [
            (b"host", b"testserver"),
            (b"authorization", f"Bearer {token}".encode()),
            (b"content-type", b"application/json"),
            (b"content-length", str(len(body)).encode("utf-8")),
        ],
        "client": ("testclient", 50000),
        "server": ("testserver", 80),
    }

    async def receive() -> dict[str, Any]:
        return {"type": "http.request", "body": body, "more_body": False}

    status: dict[str, int] = {}
    chunks: list[bytes] = []

    async def send(message: dict[str, Any]) -> None:
        if message["type"] == "http.response.start":
            status["code"] = message["status"]
        elif message["type"] == "http.response.body":
            chunks.append(message.get("body", b""))

    await app(scope, receive, send)
    raw = b"".join(chunks)
    return status.get("code", -1), json.loads(raw) if raw else {}


def test_query_route_keeps_event_loop_responsive_during_blocking_store_calls() -> None:
    asyncio.run(_scenario_event_loop_responsive())

async def _scenario_event_loop_responsive() -> None:
    store = BlockingStore()
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver"],
    )
    ticks: list[float] = []

    async def observer() -> None:
        while True:
            ticks.append(time.monotonic())
            await asyncio.sleep(0.01)

    observer_task = asyncio.create_task(observer())
    try:
        status, body = await _post_query_asgi(app, "v-1", "valid-read-token", {"from_datasource": "sales"})
    finally:
        observer_task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await observer_task

    assert status == 200, body
    assert store.window is not None, "blocking window was never recorded"
    start, end = store.window
    ticks_during_blocking_calls = [tick for tick in ticks if start <= tick <= end]
    assert len(ticks_during_blocking_calls) >= 5, (
        f"event loop starved: {len(ticks_during_blocking_calls)} ticks in "
        f"{end - start:.2f}s of blocking storage calls"
    )


def test_query_route_rejects_unenforceable_semantic_rls_without_returning_rows() -> None:
    store = RLSBlockedStore()
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    with TestClient(app) as client:
        response = client.post(
            "/api/versions/v-rls/query",
            headers={"Authorization": "Bearer valid-read-token"},
            json={"from_datasource": "sales"},
        )

    assert response.status_code == 403
    assert response.json() == {"error": "SEMANTIC_RLS_UNAVAILABLE"}
    assert "sensitive internal policy detail" not in response.text


def test_runtime_route_rejects_unenforceable_semantic_rls_without_returning_results() -> None:
    store = RLSBlockedStore()
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    with TestClient(app) as client:
        response = client.get(
            "/api/versions/v-rls/runtime",
            headers={"Authorization": "Bearer valid-read-token"},
        )

    assert response.status_code == 403
    assert response.json() == {"error": "SEMANTIC_RLS_UNAVAILABLE"}
    assert "sensitive internal policy detail" not in response.text


def test_query_route_maps_oversized_input_to_sanitized_413() -> None:
    store = FailingQueryStore(QueryInputTooLargeError("row count exceeds the cap"))
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    with TestClient(app) as client:
        response = client.post(
            "/api/versions/v-1/query",
            headers={"Authorization": "Bearer valid-read-token"},
            json={"from_datasource": "sales"},
        )
    assert response.status_code == 413
    assert response.json() == {"error": "QUERY_INPUT_TOO_LARGE"}


def test_query_route_maps_opaque_dax_to_explicit_sanitized_capability_error() -> None:
    store = FailingQueryStore(
        OpaqueDAXExecutionUnavailableError("CALCULATE(secret-bearing source text)")
    )
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    with TestClient(app) as client:
        response = client.post(
            "/api/versions/v-1/query",
            headers={"Authorization": "Bearer valid-read-token"},
            json={"from_datasource": "sales"},
        )
    assert response.status_code == 409
    assert response.json() == {"error": "OPAQUE_DAX_EXECUTION_UNAVAILABLE"}
    assert "CALCULATE" not in response.text


def test_query_route_maps_malformed_materialization_to_sanitized_500() -> None:
    store = FailingQueryStore(RuntimeMaterializationError("rows is not an array"))
    app = create_app(
        store=store,
        verifier=DummyVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
    )
    with TestClient(app) as client:
        response = client.post(
            "/api/versions/v-1/query",
            headers={"Authorization": "Bearer valid-read-token"},
            json={"from_datasource": "sales"},
        )
    assert response.status_code == 500
    assert response.json() == {"error": "RUNTIME_MATERIALIZATION_ERROR"}


def test_json_encoder_replaces_non_finite_numbers_recursively() -> None:
    encoded = JsonModelEncoder.encode(
        {"rows": [{"nan": float("nan"), "pos": float("inf"), "neg": float("-inf"), "ok": 1.5}]}
    )
    assert encoded == {"rows": [{"nan": None, "pos": None, "neg": None, "ok": 1.5}]}
