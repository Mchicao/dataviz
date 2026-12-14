from __future__ import annotations

import sqlite3
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest

from apps.dataviz_service.connectors.enterprise import HttpResponse, JiraConnector
from apps.dataviz_service.contracts import JobStatus, Scope
from apps.dataviz_service.job_worker import LeaseLostError, ProductionWorker
from apps.dataviz_service.knowledge.documents import EnterpriseDocument, SQLiteDocumentRepository
from apps.dataviz_service.knowledge.refresh import EnterpriseRefreshHandler, RefreshSchedule
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceScope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.tests.test_enterprise_sources import issue
from core.contracts.connector import CredentialRef
from core.contracts.enterprise_source import EnterpriseBinding
from core.contracts.permissions import Permission
from tests.platform.test_production_worker import FakeStore, _job


@pytest.fixture
def refresh_fixture(tmp_path):
    now = datetime.now(UTC)
    connection = sqlite3.connect(tmp_path / "documents.sqlite")
    index = SQLiteDocumentRepository(connection)
    index.replace_source("tenant-a", "project-a", "jira-a", [EnterpriseDocument(
        id="old", source_id="jira-a", title="CPU old", text="Previous complete snapshot",
        source_url="https://source.example/old", observed_at=now, readers=("alice",),
    )])
    auth = AuthorizationService(InMemoryAuthorizationRepository())
    auth.grant_permission(PermissionAssignment(
        tenant_id="tenant-a", principal_id="alice", permission=Permission.MANAGE_CONNECTIONS,
        scope=ResourceScope.PROJECT, resource_id="project-a",
    ))
    principal = Principal(id="alice", tenant_id="tenant-a", issuer="https://issuer.example",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=now + timedelta(hours=1))
    schedule = RefreshSchedule(tenant_id="tenant-a", id="schedule", project_id="project-a",
        version_id="version-a", source_id="jira-a", principal_id="alice", generation="generation",
        interval_seconds=60, next_due_at=now)

    class Store(FakeStore):
        def get_job_input(self, tenant_id, job_id):
            return {"schedule_id": "schedule", "generation": "generation"}

        def get_job(self, tenant_id, job_id):
            return _job().model_copy(update={"status": JobStatus.CANCELLED if self.cancelled else JobStatus.RUNNING})

    store = Store()
    calls = []

    def commit(job, token, *, source_id, documents, result, **kwargs):
        if store.cancelled or not store.complete_ok:
            return False
        assert token == "lease"
        index.replace_source(job.tenant_id, job.project_id, source_id, documents)
        calls.append(result)
        return True

    source = JiraConnector(EnterpriseBinding("tenant-a", "jira-a", CredentialRef("refs/source"),
        ("alice",), "OPS"), "https://source.example", ("source.example",),
        lambda _: {"token": "synthetic-token"},
        transport=lambda request, timeout: HttpResponse(200, {"issues": [issue()], "isLast": True}),
        now=lambda: now)

    def handler():
        return EnterpriseRefreshHandler(store=store,
            scheduler=SimpleNamespace(get=lambda tenant, identifier: schedule),
            repository=SimpleNamespace(complete_refresh_job=commit), authorization=auth,
            principal_resolver=lambda tenant, identifier: principal,
            connector_resolver=lambda tenant, project, identifier: source)

    yield SimpleNamespace(store=store, index=index, calls=calls, source=source, auth=auth,
                          handler=handler, schedule=schedule, connection=connection, now=now)
    connection.close()


def titles(fixture):
    return [document.title for document in fixture.index.search(
        "tenant-a", "project-a", "alice", (), 20, fixture.now,
    )[0]]


def test_refresh_worker_stages_then_commits_and_restarts_complete_extract(refresh_fixture):
    fixture = refresh_fixture
    fixture.store.persisted_checkpoint = {"stage": "reading", "source_id": "jira-a"}
    assert titles(fixture) == ["CPU old"]
    ProductionWorker(fixture.store, fixture.handler(), lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    assert titles(fixture) == ["CPU regression"]
    assert fixture.calls == [{"source_id": "jira-a", "documents": 1, "pages": 1}]
    assert "complete" not in fixture.store.events


def test_server_cancel_during_fetch_preserves_previous_snapshot(refresh_fixture):
    fixture = refresh_fixture

    def cancel(request, timeout):
        fixture.store.cancel_job("tenant-a", "job-1")
        return HttpResponse(200, {"issues": [issue()], "isLast": True})

    fixture.source.transport = cancel
    with pytest.raises(LeaseLostError):
        ProductionWorker(fixture.store, fixture.handler(), lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    assert titles(fixture) == ["CPU old"]
    assert not fixture.calls


def test_revoked_permissions_before_commit_preserve_previous_snapshot(refresh_fixture):
    fixture = refresh_fixture

    def revoke(request, timeout):
        fixture.auth.revoke_permission(tenant_id="tenant-a", principal_id="alice",
            permission=Permission.MANAGE_CONNECTIONS, scope=ResourceScope.PROJECT, resource_id="project-a")
        return HttpResponse(200, {"issues": [issue()], "isLast": True})

    fixture.source.transport = revoke
    ProductionWorker(fixture.store, fixture.handler(), lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    assert titles(fixture) == ["CPU old"]
    assert not fixture.calls


def test_partial_read_never_replaces_index(refresh_fixture):
    fixture = refresh_fixture
    pages = iter(range(10))

    def incomplete(request, timeout):
        page = next(pages)
        return HttpResponse(200, {
            "issues": [issue(f"OPS-{page}")], "isLast": False, "nextPageToken": str(page + 1),
        })

    fixture.source.transport = incomplete
    ProductionWorker(fixture.store, fixture.handler(), lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    assert titles(fixture) == ["CPU old"]
    assert not fixture.calls
    assert "fail:REFRESH_INCOMPLETE:False" in fixture.store.events


def test_lost_lease_at_final_commit_preserves_index(refresh_fixture):
    fixture = refresh_fixture
    fixture.store.complete_ok = False
    with pytest.raises(LeaseLostError):
        ProductionWorker(fixture.store, fixture.handler(), lease_seconds=10, heartbeat_seconds=1).run_once("tenant-a")
    assert titles(fixture) == ["CPU old"]
    assert not fixture.calls
