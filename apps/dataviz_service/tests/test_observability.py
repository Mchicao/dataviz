
from __future__ import annotations

import re
from datetime import UTC, datetime, timedelta
from typing import Any

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.observability import (
    UNMATCHED_ROUTE,
    MetricsRegistry,
    status_class,
)
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.server import create_app


class HealthyStore:

    def __init__(self) -> None:
        self.ready_state = True

    def ready(self) -> bool:
        return self.ready_state

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        return True

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
    ) -> dict[str, Any]:
        return {"plan": {"visuals": []}, "results": {"visuals": {}}}

    def consume_api_request(self, tenant_id: str) -> None:
        return None


class BrokenStore(HealthyStore):

    def ready(self) -> bool:
        raise RuntimeError("connection refused")


class ReadTokenVerifier:

    def verify(self, token: str) -> Principal:
        if token != "valid-read-token":
            raise OIDCTokenError()
        return Principal(
            id="user-1",
            tenant_id="tenant-alpha",
            issuer="https://auth.dataviz.test",
            audiences=frozenset({"dataviz-api"}),
            scopes=frozenset({Scope.READ}),
            expires_at=datetime.now(UTC) + timedelta(hours=1),
        )


def _client(store: HealthyStore) -> TestClient:
    app = create_app(
        store=store,
        verifier=ReadTokenVerifier(),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver"],
    )
    return TestClient(app)


@pytest.fixture()
def client() -> TestClient:
    return _client(HealthyStore())


def test_status_class_collapses_codes() -> None:
    assert status_class(200) == "2xx"
    assert status_class(401) == "4xx"
    assert status_class(503) == "5xx"


def test_registry_renders_prometheus_text() -> None:
    registry = MetricsRegistry()
    registry.inc("dataviz_test_total", labels={"method": "GET"})
    registry.inc("dataviz_test_total", labels={"method": "GET"})
    registry.inc("dataviz_test_total", labels={"method": "POST"}, value=3)
    registry.set_gauge("dataviz_queue_depth", 7)

    text = registry.render()
    lines = text.splitlines()
    assert "# TYPE dataviz_test_total counter" in lines
    assert 'dataviz_test_total{method="GET"} 2' in lines
    assert 'dataviz_test_total{method="POST"} 3' in lines
    assert "# TYPE dataviz_queue_depth gauge" in lines
    assert "dataviz_queue_depth 7" in lines

    samples = [line for line in lines if not line.startswith("#")]
    assert samples, "no sample lines rendered"
    for line in samples:
        name, value = line.rsplit(" ", 1)
        assert name
        float(value)


def test_registry_rejects_negative_counter() -> None:
    registry = MetricsRegistry()
    with pytest.raises(ValueError):
        registry.inc("dataviz_test_total", value=-1)


def test_metrics_endpoint_is_unauthenticated_and_parseable(client: TestClient) -> None:
    response = client.get("/metrics")
    assert response.status_code == 200
    assert response.headers["content-type"].startswith("text/plain")
    for line in response.text.splitlines():
        if line.startswith("# TYPE"):
            assert re.fullmatch(r"# TYPE [a-zA-Z_][a-zA-Z0-9_]* (counter|gauge)", line)
        else:
            assert re.fullmatch(r"[a-zA-Z_][a-zA-Z0-9_]*(\{.*\})? [0-9.e+-]+", line)


def test_counters_increment_across_two_requests(client: TestClient) -> None:
    assert client.get("/healthz").status_code == 200
    assert client.get("/healthz").status_code == 200

    text = client.get("/metrics").text
    assert (
        'dataviz_http_requests_total{method="GET",route="/healthz",status_class="2xx"} 2'
        in text.splitlines()
    )


def test_route_templates_never_leak_raw_ids(client: TestClient) -> None:
    headers = {"Authorization": "Bearer valid-read-token"}
    for _ in range(2):
        response = client.get("/api/versions/secret-version-42/runtime", headers=headers)
        assert response.status_code == 200

    text = client.get("/metrics").text
    assert 'route="/api/versions/{version_id:str}/runtime"' in text
    assert "secret-version-42" not in text


def test_status_classes_are_counted(client: TestClient) -> None:
    assert client.get("/healthz").status_code == 200
    assert client.get("/api/versions/v-1/runtime").status_code == 401

    text = client.get("/metrics").text
    assert 'status_class="2xx"' in text
    assert 'status_class="4xx"' in text


def test_unmatched_route_uses_coarse_label_without_raw_path(client: TestClient) -> None:
    assert client.get("/definitely/not/a/route").status_code == 404

    text = client.get("/metrics").text
    assert f'route="{UNMATCHED_ROUTE}"' in text
    assert "/definitely" not in text


def test_latency_counters_present(client: TestClient) -> None:
    assert client.get("/healthz").status_code == 200

    text = client.get("/metrics").text
    assert re.search(r"dataviz_http_request_latency_seconds_count\{[^}]+\} \d+", text)
    assert re.search(r"dataviz_http_request_latency_seconds_sum\{[^}]+\} [0-9.e+-]+", text)


def test_metrics_excludes_itself_from_counts(client: TestClient) -> None:
    assert client.get("/metrics").status_code == 200
    assert client.get("/metrics").status_code == 200

    text = client.get("/metrics").text
    assert 'route="/metrics"' not in text


def test_health_ok_with_healthy_store(client: TestClient) -> None:
    response = client.get("/health")
    assert response.status_code == 200
    assert response.json() == {"status": "ok"}


def test_health_503_when_store_reports_not_ready() -> None:
    store = HealthyStore()
    store.ready_state = False
    response = _client(store).get("/health")
    assert response.status_code == 503
    assert response.json() == {"status": "db_unavailable"}


def test_health_503_when_store_ping_raises() -> None:
    response = _client(BrokenStore()).get("/health")
    assert response.status_code == 503
    assert response.json() == {"status": "db_unavailable"}
