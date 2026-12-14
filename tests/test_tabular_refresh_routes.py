
from __future__ import annotations

import json
import uuid
from datetime import UTC, datetime, timedelta
from typing import Any

import anyio
from starlette.applications import Starlette

from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.tabular.refresh import (
    InsertRunOutcome,
    TabularRefreshRun,
    TabularRefreshRunner,
    TabularRefreshRunStatus,
    TabularRefreshScheduler,
    TabularRefreshService,
)
from apps.dataviz_service.tabular.refresh_routes import build_tabular_refresh_routes
from tests.test_tabular_refresh import (
    T0,
    FakeAuthorizer,
    FakeDirectory,
    FakeImporter,
    FakePrincipalResolver,
    FakeProfile,
    FakeRefreshRepository,
)

BASE = "/api/projects/project-a/dataset-refresh-schedules"
OTHER_PROJECT = "/api/projects/project-b/dataset-refresh-schedules"


class TokenVault:

    def __init__(self) -> None:
        self.principals: dict[str, Principal] = {}

    def issue(self, token: str, *, scopes: frozenset[Scope], tenant: str = "tenant-a",
              expires_at: datetime | None = None) -> Principal:
        principal = Principal(
            id="owner", tenant_id=tenant, issuer="https://test.example",
            audiences=frozenset({"dataviz"}), scopes=scopes,
            expires_at=expires_at or datetime.now(UTC) + timedelta(hours=1))
        self.principals[token] = principal
        return principal

    def verify(self, token: str) -> Principal:
        principal = self.principals.get(token)
        if principal is None:
            raise OIDCTokenError("invalid")
        return principal


class RateLimiter:
    def __init__(self) -> None:
        self.calls: list[str] = []

    def __call__(self, tenant_id: str) -> None:
        self.calls.append(tenant_id)


class RouteAuthorizer:

    def __init__(self) -> None:
        self.calls: list[tuple[str, str, str]] = []
        self.deny = False

    def authorize(self, principal: Principal, permission: Any, resource: Any) -> None:
        self.calls.append((principal.id, str(permission), str(resource.project_id)))
        if (self.deny or principal.tenant_id != "tenant-a"
                or resource.project_id != "project-a"):
            raise AccessDeniedError("No role covers this project.")


def make_service(repository: FakeRefreshRepository, directory: FakeDirectory,
                 importer: FakeImporter) -> TabularRefreshService:
    authorizer = FakeAuthorizer()
    scheduler = TabularRefreshScheduler(repository, directory=directory,
                                        authorization=authorizer, now=lambda: T0)
    runner = TabularRefreshRunner(repository, directory=directory, authorization=authorizer,
                                  principal_resolver=FakePrincipalResolver(
                                      Principal(id="owner", tenant_id="tenant-a",
                                                issuer="https://test.example",
                                                audiences=frozenset({"dataviz"}),
                                                scopes=frozenset({Scope.READ, Scope.WRITE}),
                                                 expires_at=datetime.now(UTC) + timedelta(hours=1))),
                                  importer=importer, lease_seconds=600, now=lambda: T0)
    return TabularRefreshService(repository=repository, scheduler=scheduler, runner=runner)


class Harness:
    def __init__(self) -> None:
        self.repository = FakeRefreshRepository()
        self.repository.heads[("tenant-a", "project-a")] = (3, "d" * 64)
        self.repository.heads[("tenant-b", "project-b")] = (1, "e" * 64)
        self.directory = FakeDirectory()
        self.directory.add(FakeProfile("tenant-a", "project-a", "sales", "pgsrc_" + "a" * 64))
        self.directory.add(FakeProfile("tenant-b", "project-b", "sales", "pgsrc_" + "c" * 64))
        self.importer = FakeImporter()
        self.service = make_service(self.repository, self.directory, self.importer)
        self.vault = TokenVault()
        self.vault.issue("read-token", scopes=frozenset({Scope.READ}))
        self.vault.issue("write-token", scopes=frozenset({Scope.READ, Scope.WRITE}))
        self.vault.issue("admin-token", scopes=frozenset({Scope.READ, Scope.WRITE, Scope.ADMIN}))
        self.vault.issue("expired-token", scopes=frozenset({Scope.READ, Scope.WRITE}),
                         expires_at=datetime.now(UTC) - timedelta(minutes=1))
        self.vault.issue("foreign-token", scopes=frozenset({Scope.READ, Scope.WRITE}),
                         tenant="tenant-b")
        self.limiter = RateLimiter()
        self.authorization = RouteAuthorizer()
        self.app = Starlette(routes=build_tabular_refresh_routes(
            self.service, self.vault, authorization=self.authorization,
            consume_api_request=self.limiter))

    def seed_schedule(self, *, tenant: str = "tenant-a", project: str = "project-a"
                      ) -> Any:
        return self.service.scheduler.save(
            self.vault.principals["write-token"] if tenant == "tenant-a" else
            self.vault.principals["foreign-token"],
            project_id=project, profile_id="sales", interval_seconds=120, next_due_at=T0)

    def seed_runs(self, schedule_id: str, count: int, *, tenant: str = "tenant-a") -> None:
        for index in range(count):
            run = TabularRefreshRun(
                tenant_id=tenant, id=str(uuid.uuid4()), schedule_id=schedule_id,
                project_id="project-a", profile_id="sales", generation="g",
                scheduled_for=T0 + timedelta(minutes=index),
                status=TabularRefreshRunStatus.SUCCEEDED, finished_at=T0,
                draft_version_id=f"version-{index}")
            assert self.repository.insert_run(run) is InsertRunOutcome.INSERTED


def request(app: Any, path: str, *, method: str = "GET", token: str | None = None,
            json_body: Any = None, raw_body: bytes | None = None):
    async def invoke():
        sent: list[dict[str, Any]] = []
        request_body = (b"" if json_body is None
                        else json_body if isinstance(json_body, bytes)
                        else json.dumps(json_body).encode("utf-8"))
        if raw_body is not None:
            request_body = raw_body
        delivered = False

        async def receive() -> dict[str, Any]:
            nonlocal delivered
            if delivered:
                return {"type": "http.disconnect"}
            delivered = True
            return {"type": "http.request", "body": request_body, "more_body": False}

        async def send(message: dict[str, Any]) -> None:
            sent.append(message)

        encoded_headers = [(b"host", b"testserver")]
        if json_body is not None or raw_body is not None:
            encoded_headers.append((b"content-type", b"application/json"))
        if token is not None:
            encoded_headers.append((b"authorization", f"Bearer {token}".encode()))
        scope = {
            "type": "http", "asgi": {"version": "3.0"}, "http_version": "1.1",
            "method": method, "scheme": "http", "path": path.partition("?")[0],
            "raw_path": path.partition("?")[0].encode(),
            "query_string": (path.partition("?")[2].encode() if "?" in path else b""),
            "root_path": "", "headers": encoded_headers,
            "client": ("127.0.0.1", 12345), "server": ("testserver", 80),
        }
        await app(scope, receive, send)
        start = next(message for message in sent if message["type"] == "http.response.start")
        body = b"".join(message.get("body", b"") for message in sent
                        if message["type"] == "http.response.body")
        headers = {key.decode(): value.decode() for key, value in start["headers"]}
        payload = json.loads(body) if body and "application/json" in headers.get(
            "content-type", "") else body.decode()
        return start["status"], headers, payload

    return anyio.run(invoke)


def test_save_and_list_roundtrip_with_private_no_store_responses():
    harness = Harness()
    status, headers, payload = request(
        harness.app, BASE, method="POST", token="write-token",
        json_body={"profile_id": "sales", "interval_seconds": 300,
                   "next_due_at": "2026-11-11T12:30:00+00:00",
                   "missed_run_policy": "skip", "max_attempts": 2})
    assert status == 200
    assert headers["cache-control"] == "private, no-store"
    assert payload["profile_id"] == "sales" and payload["interval_seconds"] == 300
    assert payload["project_id"] == "project-a" and payload["tenant_id"] == "tenant-a"
    assert payload["principal_id"] == "owner"
    assert payload["expected_source_id"].startswith("pgsrc_")
    assert payload["next_due_at"].endswith(("Z", "+00:00"))

    status, _, listed = request(harness.app, BASE, token="read-token")
    assert status == 200 and [item["id"] for item in listed["items"]] == [payload["id"]]


def test_save_body_is_closed_and_never_accepts_identity_fields():
    harness = Harness()
    for extra in ({"tenant_id": "tenant-b"}, {"principal_id": "attacker"},
                  {"expected_source_id": "pgsrc_" + "0" * 64}, {"generation": "g"}):
        status, _, payload = request(harness.app, BASE, method="POST", token="write-token",
                                     json_body={"profile_id": "sales",
                                                "interval_seconds": 120, **extra})
        assert status == 400 and payload == {"error": "INVALID_REFRESH_SCHEDULE_REQUEST"}


def test_authentication_and_coarse_scope_gates():
    harness = Harness()
    status, _, payload = request(harness.app, BASE, token=None)
    assert status == 401 and payload == {"error": "OIDC_TOKEN_INVALID"}
    status, _, _ = request(harness.app, BASE, token="ghost-token")
    assert status == 401
    status, _, payload = request(harness.app, BASE, method="POST", token="read-token",
                                 json_body={"profile_id": "sales", "interval_seconds": 120})
    assert status == 403 and payload == {"error": "ACCESS_DENIED"}
    assert harness.limiter.calls


def test_expired_identity_cannot_save():
    harness = Harness()
    status, _, payload = request(harness.app, BASE, method="POST", token="expired-token",
                                 json_body={"profile_id": "sales", "interval_seconds": 120})
    assert status == 403 and payload == {"error": "ACCESS_DENIED"}


def test_invalid_body_and_date_fields_are_rejected():
    harness = Harness()
    cases: list[Any] = [
        {"profile_id": "sales", "interval_seconds": 59},
        {"profile_id": "sales", "interval_seconds": 604801},
        {"profile_id": "sales", "interval_seconds": True},
        {"profile_id": "", "interval_seconds": 120},
        {"profile_id": "sales"},
        {"profile_id": "sales", "interval_seconds": 120,
         "next_due_at": "2026-11-11T12:00:00"},
        {"profile_id": "sales", "interval_seconds": 120,
         "next_due_at": "not-a-date"},
        {"profile_id": "sales", "interval_seconds": 120, "max_attempts": 6},
        {"profile_id": "sales", "interval_seconds": 120, "max_attempts": 0},
        {"profile_id": "sales", "interval_seconds": 120, "missed_run_policy": "backfill"},
    ]
    for body in cases:
        status, _, payload = request(harness.app, BASE, method="POST", token="write-token",
                                     json_body=body)
        assert status == 400 and payload == {"error": "INVALID_REFRESH_SCHEDULE_REQUEST"}, body
    status, _, _ = request(harness.app, BASE, method="POST", token="write-token",
                           raw_body=b"{not json")
    assert status == 400
    status, _, _ = request(harness.app, BASE, method="POST", token="write-token",
                           raw_body=b"x" * 16_385)
    assert status == 400
    assert harness.repository.list_schedules("tenant-a") == []


def test_list_rejects_query_parameters_and_foreign_project():
    harness = Harness()
    harness.seed_schedule()
    status, _, _ = request(harness.app, BASE + "?limit=5", token="read-token")
    assert status == 400
    status, _, payload = request(harness.app, OTHER_PROJECT, token="read-token")
    assert status == 403 and payload == {"error": "ACCESS_DENIED"}


def test_schedule_mutations_reject_unexpected_query_and_cancel_payload():
    harness = Harness()
    schedule = harness.seed_schedule()
    for path, payload in ((BASE + "?tenant_id=other", {"profile_id": "sales", "interval_seconds": 120}),
                          (BASE + f"/{schedule.id}/cancel?principal_id=other", None),
                          (BASE + f"/{schedule.id}/cancel", {"tenant_id": "other"})):
        status, _, body = request(harness.app, path, token="write-token", method="POST", json_body=payload)
        assert status == 400 and body == {"error": "INVALID_REFRESH_SCHEDULE_REQUEST"}
    assert harness.repository.get_schedule("tenant-a", schedule.id).enabled


def test_cancel_reauthorizes_at_the_boundary_and_requires_project_match():
    harness = Harness()
    schedule = harness.seed_schedule()
    status, _, payload = request(harness.app, OTHER_PROJECT + f"/{schedule.id}/cancel",
                                 method="POST", token="write-token")
    assert status == 403 and payload == {"error": "ACCESS_DENIED"}
    assert harness.service.scheduler.get("tenant-a", schedule.id).enabled
    status, _, _ = request(harness.app, BASE + f"/{schedule.id}/cancel",
                           method="POST", token="read-token")
    assert status == 403
    harness.authorization.deny = True
    status, _, _ = request(harness.app, BASE + f"/{schedule.id}/cancel",
                           method="POST", token="write-token")
    assert status == 403
    harness.authorization.deny = False
    status, _, payload = request(harness.app, BASE + f"/{schedule.id}/cancel",
                                 method="POST", token="write-token")
    assert status == 200 and payload["enabled"] is False
    assert payload["generation"] != schedule.generation
    status, _, payload = request(harness.app, BASE + f"/{schedule.id}/cancel",
                                 method="POST", token="write-token")
    assert status == 200 and payload["enabled"] is False


def test_cancel_and_runs_do_not_reveal_foreign_schedules():
    harness = Harness()
    harness.seed_schedule()
    foreign = harness.seed_schedule(tenant="tenant-b", project="project-b")
    for suffix in ("/cancel", "/runs"):
        status, _, payload = request(harness.app, BASE + f"/{foreign.id}{suffix}",
                                     method="POST" if suffix == "/cancel" else "GET",
                                     token="write-token")
        assert status == 403 and payload == {"error": "ACCESS_DENIED"}
    status, _, _ = request(harness.app, BASE + "/unknown-schedule/runs", token="write-token")
    assert status == 403
    assert harness.service.scheduler.get("tenant-b", foreign.id).enabled


def test_runs_history_is_bounded_and_validated():
    harness = Harness()
    schedule = harness.seed_schedule()
    harness.seed_runs(schedule.id, 5)
    status, headers, payload = request(harness.app, BASE + f"/{schedule.id}/runs?limit=2",
                                       token="read-token")
    assert status == 200 and len(payload["items"]) == 2
    assert headers["cache-control"] == "private, no-store"
    assert payload["items"][0]["draft_version_id"].startswith("version-")
    for query in ("limit=0", "limit=101", "limit=abc", "limit=1e2", "limit=2&limit=3",
                  "limit=2&cursor=x"):
        status, _, _ = request(harness.app, BASE + f"/{schedule.id}/runs?{query}",
                               token="read-token")
        assert status == 400, query
    status, _, _ = request(harness.app, OTHER_PROJECT + f"/{schedule.id}/runs?limit=2",
                           token="write-token")
    assert status == 403


def test_runs_of_other_tenant_schedule_are_invisible():
    harness = Harness()
    own = harness.seed_schedule()
    status, _, payload = request(harness.app, BASE + f"/{own.id}/runs", token="write-token")
    assert status == 200 and payload == {"items": []}
