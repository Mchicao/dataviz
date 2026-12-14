
import json
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any

import anyio

from apps.dataviz_service.contracts import Scope, Version
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app


@dataclass
class FakeStore:
    is_ready: bool = True
    allowed: bool = True
    quota_exceeded: bool = False
    authoring_calls: list[dict[str, Any]] = field(default_factory=list)

    def ready(self) -> bool:
        return self.is_ready

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        return self.allowed and (tenant_id, principal_id, version_id) == (
            "tenant-a",
            "user-a",
            "v1",
        )

    def get_runtime_payload(
        self, tenant_id: str, version_id: str, *, principal: Principal | None = None,
    ) -> dict[str, Any]:
        assert tenant_id == "tenant-a"
        assert version_id == "v1"
        return {"plan": {"visuals": []}, "results": {}}

    def consume_api_request(self, tenant_id: str) -> None:
        if self.quota_exceeded:
            from apps.dataviz_service.platform.contracts import QuotaExceededError

            raise QuotaExceededError("quota")

    def authorization_grants(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> tuple[set[str], set[str]]:
        if self.allowed and tenant_id == "tenant-a" and principal_id == "user-a":
            return {"editor"}, set()
        return set(), set()

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        assert (tenant_id, project_id) == ("tenant-a", "project-a")
        return {
            "project_id": project_id,
            "published_version": None,
            "head": {
                "id": "v1",
                "version_number": 1,
                "checksum": "a" * 64,
                "semantic": {"schema_version": "2.0.0", "name": "Test"},
                "presentation": {"schema_version": "1.0.0", "doc_id": "project-a", "pages": []},
                "interaction": {"schema_version": "1.0.0", "doc_id": "project-a", "pages": []},
                "created_at": datetime.now(UTC),
            },
            "history": [],
        }

    def apply_authoring_operations_to_draft(self, tenant_id: str, project_id: str, **kwargs: Any) -> Version:
        self.authoring_calls.append({"tenant_id": tenant_id, "project_id": project_id, **kwargs})
        return Version(
            id="v2",
            project_id=project_id,
            version_number=2,
            checksum="b" * 64,
        )


class FakeVerifier:
    def verify(self, token: str) -> Principal:
        if token not in {"valid-token", "write-token"}:
            raise ValueError("invalid")
        return Principal(
            id="user-a",
            tenant_id="tenant-a",
            issuer="issuer",
            audiences=frozenset({"api"}),
            scopes=(
                frozenset({Scope.READ, Scope.WRITE})
                if token == "write-token"
                else frozenset({Scope.READ})
            ),
            expires_at=datetime.now(UTC) + timedelta(hours=1),
        )


def _app(store: FakeStore | None = None):
    return create_app(
        store=store or FakeStore(),
        verifier=FakeVerifier(),
        allowed_origins=["https://studio.example.test"],
        allowed_hosts=["testserver"],
    )


def _request(
    app,
    path: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    json_body: dict[str, Any] | None = None,
):
    async def invoke():
        sent: list[dict[str, Any]] = []
        pending = True
        request_body = b"" if json_body is None else json.dumps(json_body).encode("utf-8")

        async def receive() -> dict[str, Any]:
            nonlocal pending
            if pending:
                pending = False
                return {"type": "http.request", "body": request_body, "more_body": False}
            return {"type": "http.disconnect"}

        async def send(message: dict[str, Any]) -> None:
            sent.append(message)

        encoded_headers = [(b"host", b"testserver")]
        if json_body is not None:
            encoded_headers.append((b"content-type", b"application/json"))
        encoded_headers.extend(
            (key.lower().encode("latin-1"), value.encode("latin-1"))
            for key, value in (headers or {}).items()
        )
        scope = {
            "type": "http",
            "asgi": {"version": "3.0"},
            "http_version": "1.1",
            "method": method,
            "scheme": "http",
            "path": path,
            "raw_path": path.encode(),
            "query_string": b"",
            "root_path": "",
            "headers": encoded_headers,
            "client": ("127.0.0.1", 12345),
            "server": ("testserver", 80),
        }
        await app(scope, receive, send)
        start = next(message for message in sent if message["type"] == "http.response.start")
        body = b"".join(
            message.get("body", b"") for message in sent if message["type"] == "http.response.body"
        )
        response_headers = {
            key.decode("latin-1"): value.decode("latin-1") for key, value in start["headers"]
        }
        content_type = response_headers.get("content-type", "")
        payload = json.loads(body) if body and "application/json" in content_type else body.decode()
        return start["status"], response_headers, payload

    return anyio.run(invoke)


def test_health_and_readiness_are_distinct() -> None:
    store = FakeStore(is_ready=False)
    app = _app(store)

    assert _request(app, "/healthz")[0] == 200
    assert _request(app, "/readyz")[0] == 503


def test_runtime_requires_bearer_authentication() -> None:
    status, _, payload = _request(_app(), "/api/versions/v1/runtime")

    assert status == 401
    assert payload["error"] == "OIDC_TOKEN_INVALID"


def test_runtime_returns_canonical_payload_for_authorized_principal() -> None:
    status, _, payload = _request(
        _app(), "/api/versions/v1/runtime", headers={"Authorization": "Bearer valid-token"}
    )

    assert status == 200
    assert payload == {"plan": {"visuals": []}, "results": {}}


def test_runtime_denies_without_persistent_role() -> None:
    status, _, _ = _request(
        _app(FakeStore(allowed=False)),
        "/api/versions/v1/runtime",
        headers={"Authorization": "Bearer valid-token"},
    )

    assert status == 403


def test_runtime_enforces_shared_quota_after_authentication() -> None:
    status, _, payload = _request(
        _app(FakeStore(quota_exceeded=True)),
        "/api/versions/v1/runtime",
        headers={"Authorization": "Bearer valid-token"},
    )

    assert status == 429
    assert payload["error"] == "QUOTA_EXCEEDED"


def test_cors_is_explicit_and_rejects_unlisted_origin() -> None:
    app = _app()
    _, allowed_headers, _ = _request(
        app,
        "/api/versions/v1/runtime",
        method="OPTIONS",
        headers={
            "Origin": "https://studio.example.test",
            "Access-Control-Request-Method": "GET",
        },
    )
    _, denied_headers, _ = _request(
        app,
        "/api/versions/v1/runtime",
        method="OPTIONS",
        headers={
            "Origin": "https://attacker.example",
            "Access-Control-Request-Method": "GET",
        },
    )

    assert allowed_headers["access-control-allow-origin"] == "https://studio.example.test"
    assert "access-control-allow-origin" not in denied_headers


def test_authoring_state_uses_shared_rbac_and_returns_durable_head() -> None:
    status, headers, payload = _request(
        _app(),
        "/api/projects/project-a/authoring",
        headers={"Authorization": "Bearer valid-token"},
    )
    assert status == 200
    assert payload["head"]["version_number"] == 1
    assert payload["head"]["checksum"] == "a" * 64
    assert headers["cache-control"] == "private, no-store"
    assert "authorization" in {part.strip().lower() for part in headers["vary"].split(",")}


def test_authoring_state_revocation_during_load_prevents_delivery() -> None:
    class RevokingStore(FakeStore):
        reads = 0

        def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
            self.reads += 1
            state = super().get_authoring_state(tenant_id, project_id)
            self.allowed = False
            return state

    store = RevokingStore()
    status, _, payload = _request(
        _app(store), "/api/projects/project-a/authoring",
        headers={"Authorization": "Bearer valid-token"},
    )
    assert store.reads == 1
    assert status == 403
    assert payload["error"] == "ACCESS_DENIED"
    assert set(payload) <= {"error", "correlation_id"}


def test_authoring_state_rejects_noncanonical_project_before_loading() -> None:
    class RecordingStore(FakeStore):
        reads = 0

        def get_authoring_state(self, tenant_id, project_id):
            self.reads += 1
            return super().get_authoring_state(tenant_id, "project-a")

    store = RecordingStore()
    status, _, _ = _request(_app(store), "/api/projects/ project-a /authoring",
                           headers={"Authorization": "Bearer valid-token"})
    assert status == 400
    assert store.reads == 0


def test_authoring_state_expiry_during_load_prevents_delivery(monkeypatch) -> None:
    from apps.dataviz_service import authoring_read

    clock = {"now": datetime.now(UTC)}

    class Clock:
        @classmethod
        def now(cls, tz):
            return clock["now"]

    class ExpiringStore(FakeStore):
        reads = 0

        def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
            self.reads += 1
            state = super().get_authoring_state(tenant_id, project_id)
            clock["now"] += timedelta(hours=2)
            return state

    monkeypatch.setattr(authoring_read, "datetime", Clock)
    store = ExpiringStore()
    status, _, payload = _request(
        _app(store), "/api/projects/project-a/authoring",
        headers={"Authorization": "Bearer valid-token"},
    )
    assert store.reads == 1
    assert status == 403
    assert payload["error"] == "ACCESS_DENIED"
    assert set(payload) <= {"error", "correlation_id"}


def test_authoring_state_expired_identity_never_loads_content(monkeypatch) -> None:
    from apps.dataviz_service import authoring_read

    class ExpiredClock:
        @classmethod
        def now(cls, tz):
            return datetime.now(UTC) + timedelta(hours=2)

    class UnreadableStore(FakeStore):
        def get_authoring_state(self, tenant_id, project_id):
            raise AssertionError("expired identity must fail before content loading")

    monkeypatch.setattr(authoring_read, "datetime", ExpiredClock)
    status, _, payload = _request(_app(UnreadableStore()), "/api/projects/project-a/authoring",
                                 headers={"Authorization": "Bearer valid-token"})
    assert status == 403
    assert payload["error"] == "ACCESS_DENIED"


def test_authoring_draft_requires_write_scope_and_decodes_typed_operation() -> None:
    body = {
        "base_version": 1,
        "base_checksum": "a" * 64,
        "semantic_ops": [{"kind": "remove", "target": "metric", "name": "Old", "payload": None}],
        "presentation_ops": [],
        "interaction_ops": [],
        "message": "Remove old metric",
    }
    denied, _, _ = _request(
        _app(),
        "/api/projects/project-a/authoring/drafts",
        method="POST",
        headers={"Authorization": "Bearer valid-token", "Idempotency-Key": "edit-1"},
        json_body=body,
    )
    assert denied == 403

    store = FakeStore()
    status, _, payload = _request(
        _app(store),
        "/api/projects/project-a/authoring/drafts",
        method="POST",
        headers={"Authorization": "Bearer write-token", "Idempotency-Key": "edit-1"},
        json_body=body,
    )
    assert status == 201
    assert payload["version_number"] == 2
    assert store.authoring_calls[0]["semantic_ops"][0].target == "metric"
    assert store.authoring_calls[0]["semantic_ops"][0].kind == "remove"


def test_connector_registry_is_authenticated_and_truthful() -> None:
    app = _app()
    assert _request(app, "/api/connectors")[0] == 401

    status, _, payload = _request(
        app,
        "/api/connectors",
        headers={"authorization": "Bearer valid-token"},
    )
    assert status == 200
    assert payload["schema_version"]
    sources = payload["sources"]
    for connector_id in ("postgresql", "excel", "json", "csv", "parquet"):
        assert sources[connector_id]["implementation"] == "supported"
    for connector_id in ("sqlserver", "mysql", "oracle", "redshift", "snowflake", "bigquery"):
        assert sources[connector_id]["implementation"] == "unsupported"
    serialized = json.dumps(payload).lower()
    assert "password=" not in serialized
    assert "access_token" not in serialized
    assert "secret_access_key" not in serialized
