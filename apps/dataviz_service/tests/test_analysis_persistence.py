from __future__ import annotations

import asyncio
import json
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest
from mcp.server.mcpserver.exceptions import ToolError
from starlette.testclient import TestClient

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisDecision, NativeAnalysisAgent
from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.intelligence import RefreshScheduleDirectory
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.mcp.stdio import build_server
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.artifacts import ArtifactImmutableError, ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_connector_credentials import _ApiStore, _Verifier
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission


@pytest.fixture
def persisted():
    store, auth, principal, _ = analysis_fixture()
    backend = InMemoryObjectBackend()
    repository = ArtifactAnalysisRepository(ArtifactService(backend))
    service = AnalysisService(authorization=auth, store=store, repository=repository)
    return store, auth, principal, backend, repository, service


def test_new_service_recovers_the_exact_snapshot_without_querying_again(persisted):
    store, auth, principal, backend, repository, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    restarted = AnalysisService(authorization=auth, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(backend)))
    assert restarted.get_snapshot(principal, "project", snapshot.snapshot_id) == snapshot
    assert store.executions == 1
    record = repository.get(principal, "project", snapshot.snapshot_id)
    assert record.query["limit"] == 1000
    assert record.snapshot == snapshot
    with pytest.raises(ArtifactImmutableError):
        repository.save(principal, record)


def test_replay_preserves_original_artifact_and_reexecutes_current_rls(persisted):
    store, _, principal, backend, repository, service = persisted
    original = service.run(principal, "project", sum_query())
    original_objects = backend._snapshot()
    store.dataset = Dataset.from_records("orders", [
        {"owner": "reader", "amount": 40}, {"owner": "other", "amount": 900},
    ])
    replay = service.replay(principal, "project", original.snapshot_id)
    assert replay.rows == ({"total": 40},)
    assert replay.snapshot_id != original.snapshot_id
    assert replay.query_hash == original.query_hash
    assert replay.version_ref == original.version_ref
    assert replay.evidence[0].content_hash != original.evidence[0].content_hash
    assert service.get_snapshot(principal, "project", original.snapshot_id).rows == ({"total": 20},)
    assert repository.get(principal, "project", replay.snapshot_id).replay_of == original.snapshot_id
    assert all(backend.get(key) == value for key, value in original_objects.items())
    assert store.executions == 2


def test_expired_evidence_is_not_returned_but_query_can_be_replayed(persisted):
    _, _, principal, _, repository, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    past = datetime.now(UTC) - timedelta(hours=2)
    expired = snapshot.model_copy(update={
        "snapshot_id": "expired", "created_at": past,
        "expires_at": datetime.now(UTC) - timedelta(hours=1),
        "evidence": tuple(item.model_copy(update={"observed_at": past})
                          for item in snapshot.evidence),
    })
    record = repository.get(principal, "project", snapshot.snapshot_id)
    repository.save(principal, record.model_copy(update={"snapshot": expired}))
    with pytest.raises(AccessDeniedError):
        service.get_snapshot(principal, "project", "expired")
    replay = service.replay(principal, "project", "expired")
    assert replay.rows == ({"total": 20},)
    assert replay.expires_at > datetime.now(UTC)
    assert replay.freshness == "unknown"


def test_other_readers_cannot_reuse_an_owners_rls_snapshot(persisted):
    store, auth, principal, _, _, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    other = principal.model_copy(update={"id": "other"})
    auth.grant(RoleAssignment(principal_id=other.id, tenant_id=other.tenant_id, role=Role.VIEWER,
                             scope=ResourceScope.PROJECT, resource_id="project"))
    for operation in (service.get_snapshot, service.replay):
        with pytest.raises(ResourceNotFoundError):
            operation(other, "project", snapshot.snapshot_id)
        with pytest.raises(AccessDeniedError):
            operation(principal, "other-project", snapshot.snapshot_id)
        with pytest.raises(AccessDeniedError):
            operation(principal.model_copy(update={"tenant_id": "other-tenant"}), "project", snapshot.snapshot_id)
    assert store.executions == 1


def test_revocation_and_policy_changes_block_retrieval_and_replay_uses_new_policy(persisted):
    store, auth, principal, _, _, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id=principal.tenant_id, role=Role.EDITOR,
                             scope=ResourceScope.PROJECT, resource_id="project"))
    with pytest.raises(AccessDeniedError):
        service.get_snapshot(principal, "project", snapshot.snapshot_id)
    assert service.replay(principal, "project", snapshot.snapshot_id).policy_ref != snapshot.policy_ref
    store.roles.clear()
    for operation in (service.get_snapshot, service.replay):
        with pytest.raises(AccessDeniedError):
            operation(principal, "project", snapshot.snapshot_id)
    assert store.executions == 2


@pytest.mark.parametrize("field", ["query", "rows"])
def test_corrupted_query_or_rows_are_rejected_before_reuse(persisted, field):
    store, _, principal, backend, _, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    key, data = next(iter(backend._snapshot().items()))
    record = json.loads(data)
    if field == "query":
        record["query"]["limit"] = 1
    else:
        record["snapshot"]["rows"][0]["total"] = 999
    original_get = backend.get
    backend.get = lambda requested: json.dumps(record).encode() if requested == key else original_get(requested)
    for operation in (service.get_snapshot, service.replay):
        with pytest.raises(ValueError):
            operation(principal, "project", snapshot.snapshot_id)
    assert store.executions == 1


class _ScheduleCursor:

    def __init__(self, table):
        self._table = table
        self._rows: list[dict] = []

    def execute(self, query, params=()):
        statement = " ".join(query.split())
        if statement.startswith("INSERT INTO enterprise_refresh_schedules"):
            (tenant, schedule_id, project, version, source, principal_id,
             generation, interval, due, enabled) = params
            self._table[(tenant, schedule_id)] = {
                "tenant_id": tenant, "id": schedule_id, "project_id": project,
                "version_id": version, "source_id": source, "principal_id": principal_id,
                "generation": generation, "interval_seconds": interval,
                "next_due_at": due, "enabled": enabled,
            }
        elif statement.startswith(
                "SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND id=%s"):
            row = self._table.get((params[0], params[1]))
            self._rows = [row] if row is not None else []
        elif statement.startswith(
                "SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND project_id=%s"):
            self._rows = sorted(
                (row for (_, _), row in self._table.items()
                 if row["tenant_id"] == params[0] and row["project_id"] == params[1]),
                key=lambda row: (row["next_due_at"], row["id"]))
        else:
            raise AssertionError(f"sentencia inesperada: {statement}")

    def fetchone(self):
        return self._rows[0] if self._rows else None

    def fetchall(self):
        return list(self._rows)


class _ScheduleStore:

    def __init__(self):
        self.rows: dict[tuple[str, str], dict] = {}
        self.versions = {("tenant-a", "version-a"): SimpleNamespace(project_id="project-a")}

    def get_version(self, tenant_id, version_id):
        return self.versions[(tenant_id, version_id)]

    @contextmanager
    def transaction(self, tenant_id):
        yield _ScheduleCursor(self.rows)


@pytest.fixture
def schedule_api():
    now = datetime.now(UTC)
    repository = InMemoryAuthorizationRepository()
    authorization = AuthorizationService(repository)
    for permission in (Permission.READ, Permission.MANAGE_CONNECTIONS):
        authorization.grant_permission(PermissionAssignment(
            tenant_id="tenant-a", principal_id="alice", permission=permission,
            scope=ResourceScope.PROJECT, resource_id="project-a"))
    principal = Principal(id="alice", tenant_id="tenant-a", issuer="https://issuer.example",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=now + timedelta(hours=1))
    store = _ScheduleStore()
    client = TestClient(create_app(store=_ApiStore(repository), verifier=_Verifier(principal),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        refresh=RefreshScheduleDirectory(store, authorization)))
    return client, store, principal, authorization


def test_refresh_schedule_endpoint_upserts_lists_and_scopes_per_tenant(schedule_api):
    client, store, _, _ = schedule_api
    headers = {"Authorization": "Bearer synthetic"}
    body = {"version_id": "version-a", "source_id": "jira-a", "interval_seconds": 120}
    created = client.post("/api/projects/project-a/refresh-schedules", json=body, headers=headers)
    assert created.status_code == 201
    schedule = created.json()
    assert schedule["source_id"] == "jira-a" and schedule["enabled"] is True
    edited = client.post("/api/projects/project-a/refresh-schedules",
                         json={**body, "interval_seconds": 3600, "enabled": False}, headers=headers)
    assert edited.status_code == 201 and edited.json()["id"] == schedule["id"]
    assert edited.json()["enabled"] is False and edited.json()["interval_seconds"] == 3600
    listed = client.get("/api/projects/project-a/refresh-schedules", headers=headers)
    assert listed.status_code == 200
    assert [item["id"] for item in listed.json()["schedules"]] == [schedule["id"]]
    single = client.get(f"/api/projects/project-a/refresh-schedules/{schedule['id']}", headers=headers)
    assert single.status_code == 200 and single.json()["project_id"] == "project-a"
    assert client.get("/api/projects/project-a/refresh-schedules/missing", headers=headers).status_code == 404
    assert len(store.rows) == 1


def test_refresh_schedule_endpoint_requires_manage_connections_and_valid_input(schedule_api):
    client, _, principal, authorization = schedule_api
    headers = {"Authorization": "Bearer synthetic"}
    body = {"version_id": "version-a", "source_id": "jira-a", "interval_seconds": 120}
    authorization.revoke_permission(tenant_id="tenant-a", principal_id="alice",
        permission=Permission.MANAGE_CONNECTIONS, scope=ResourceScope.PROJECT,
        resource_id="project-a")
    denied = client.post("/api/projects/project-a/refresh-schedules", json=body, headers=headers)
    assert denied.status_code == 403 and denied.json()["error"] == "ACCESS_DENIED"
    naive = client.post("/api/projects/project-a/refresh-schedules",
                        json={**body, "next_due_at": "2026-10-09T12:00:00"}, headers=headers)
    assert naive.status_code == 400 and naive.json()["error"] == "INVALID_REFRESH_SCHEDULE"
    invalid = client.post("/api/projects/project-a/refresh-schedules",
                          json={**body, "interval_seconds": 30}, headers=headers)
    assert invalid.status_code == 400 and invalid.json()["error"] == "INVALID_REFRESH_SCHEDULE"


def test_refresh_schedule_endpoint_denies_read_only_identity(schedule_api):
    client, _, principal, _ = schedule_api
    reader = TestClient(create_app(store=_ApiStore(InMemoryAuthorizationRepository()),
        verifier=_Verifier(principal.model_copy(update={"scopes": frozenset({Scope.READ})})),
        allowed_hosts=["testserver"], allowed_origins=["http://localhost"],
        refresh=RefreshScheduleDirectory(_ScheduleStore(),
                                         AuthorizationService(InMemoryAuthorizationRepository()))))
    response = reader.post("/api/projects/project-a/refresh-schedules", json={
        "version_id": "version-a", "source_id": "jira-a", "interval_seconds": 120},
        headers={"Authorization": "Bearer synthetic"})
    assert response.status_code == 403 and response.json()["error"] == "ACCESS_DENIED"


def test_missing_repository_fails_explicitly_without_executing_queries():
    store, _, principal, service = analysis_fixture()
    for operation in (service.get_snapshot, service.replay):
        with pytest.raises(SanitizedServiceError) as failure:
            operation(principal, "project", "missing")
        assert failure.value.status_code == 503
    assert store.executions == 0


@pytest.mark.parametrize("operation", ["get_snapshot", "replay"])
def test_revocation_during_artifact_read_blocks_returned_evidence(persisted, operation):
    store, _, principal, backend, _, service = persisted
    snapshot = service.run(principal, "project", sum_query())
    original_get = backend.get

    def revoke_on_read(key):
        data = original_get(key)
        store.roles.clear()
        return data

    backend.get = revoke_on_read
    with pytest.raises(AccessDeniedError):
        getattr(service, operation)(principal, "project", snapshot.snapshot_id)
    assert store.executions == 1


def test_revocation_during_persistence_blocks_the_query_response(persisted):
    store, _, principal, backend, _, service = persisted
    original_put = backend.put_if_absent

    def revoke_on_write(key, data):
        created = original_put(key, data)
        store.roles.clear()
        return created

    backend.put_if_absent = revoke_on_write
    with pytest.raises(AccessDeniedError):
        service.run(principal, "project", sum_query())
    assert store.executions == 1


def test_native_agent_evidence_is_recoverable_from_the_shared_repository(persisted):
    _, _, principal, _, _, service = persisted

    class Provider:
        name = "fixture:no-network"

        def decide(self, context):
            if not context["observations"]:
                return AnalysisDecision(action="query", query=sum_query().to_dict())
            evidence = context["observations"][0]["payload"]["evidence"][0]["evidence_id"]
            return AnalysisDecision(action="answer", answer="Total visible: 20", citations=[evidence])

    result = NativeAnalysisAgent(analysis=service, provider=Provider()).answer(principal, "project", "Total")
    snapshot = result["snapshots"][0]
    recovered = service.get_snapshot(principal, "project", snapshot["snapshot_id"])
    assert recovered.model_dump(mode="json") == snapshot
    assert result["citations"] == [recovered.evidence[0].evidence_id]


@pytest.mark.parametrize("snapshot_id", ["..", "../secret", "a/b", "a\\b"])
def test_snapshot_identifiers_cannot_escape_the_artifact_namespace(persisted, snapshot_id):
    store, _, principal, _, _, service = persisted
    with pytest.raises(ValueError):
        service.get_snapshot(principal, "project", snapshot_id)
    assert store.executions == 0


def test_http_and_official_mcp_retrieve_and_replay_the_same_persisted_analysis(persisted):
    store, auth, principal, _, _, service = persisted

    class Verifier:
        def verify(self, token):
            assert token == "synthetic"
            return principal

    adapter = DataVizMCPAdapter(principal=principal, store=store, authorization=auth,
        knowledge=None, knowledge_repository=None, connector_registry=lambda: {}, analysis=service)
    sdk = build_server(adapter)
    app = create_app(store=store, verifier=Verifier(), analysis=service,
                     allowed_hosts=["testserver"], allowed_origins=["https://ui.example"])
    headers = {"Authorization": "Bearer synthetic"}
    with TestClient(app) as client:
        created = client.post("/api/projects/project/analysis", headers=headers, json={"query": sum_query().to_dict()})
        assert created.status_code == 200
        snapshot = created.json()
        endpoint = f'/api/projects/project/analysis/{snapshot["snapshot_id"]}'
        assert client.get(endpoint).status_code == 401
        assert client.get("/api/projects/project/analysis/missing", headers=headers).status_code == 403
        recovered = client.get(endpoint, headers=headers)
        assert recovered.status_code == 200
        assert recovered.json() == snapshot
        assert recovered.headers["cache-control"] == "private, no-store"
        external = asyncio.run(sdk.call_tool("analysis_get_snapshot", {
            "project_id": "project", "snapshot_id": snapshot["snapshot_id"],
        }))
        assert not external.is_error
        assert external.structured_content == recovered.json()
        assert client.post(endpoint + "/replay", headers=headers, json={"tenant_id": "forged"}).status_code == 400
        replayed = client.post(endpoint + "/replay", headers=headers)
        assert replayed.status_code == 200
        assert replayed.json()["rows"] == snapshot["rows"]
        assert replayed.json()["snapshot_id"] != snapshot["snapshot_id"]
        external_replay = asyncio.run(sdk.call_tool("analysis_replay", {
            "project_id": "project", "snapshot_id": snapshot["snapshot_id"],
        }))
        assert not external_replay.is_error
        assert external_replay.structured_content["rows"] == snapshot["rows"]
        store.roles.clear()
        assert client.get(endpoint, headers=headers).status_code == 403
        assert client.post(endpoint + "/replay", headers=headers).status_code == 403
        with pytest.raises(ToolError, match="MCP_ACCESS_DENIED"):
            asyncio.run(sdk.call_tool("analysis_get_snapshot", {
                "project_id": "project", "snapshot_id": snapshot["snapshot_id"],
            }))
