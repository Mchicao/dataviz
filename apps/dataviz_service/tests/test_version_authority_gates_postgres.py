
from __future__ import annotations

import uuid
from datetime import UTC, datetime, timedelta

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    PermissionAssignment,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_enterprise_refresh_postgres import (
    ADMIN_DSN,
    database,
)
from core.contracts.permissions import Permission

pytestmark = pytest.mark.skipif(not ADMIN_DSN, reason="isolated priority134 PostgreSQL not enabled")


@pytest.fixture
def pg_database(request):
    return request.getfixturevalue("database")


def principal_of(tenant_id: str, user_id: str) -> Principal:
    return Principal(
        id=user_id, tenant_id=tenant_id, issuer="https://authority.test",
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ, Scope.WRITE, Scope.RUN}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


class Verifier:
    def __init__(self, principal: Principal) -> None:
        self._principal = principal

    def verify(self, token: str) -> Principal:
        if token != "synthetic":
            raise OIDCTokenError()
        return self._principal


def grant(store, tenant_id: str, user_id: str, *, role: Role | None = None,
          permission: Permission | None = None,
          scope: ResourceScope = ResourceScope.ORGANIZATION,
          resource_id: str | None = None) -> None:
    auth = AuthorizationService(store)
    if role is not None:
        auth.grant(RoleAssignment(principal_id=user_id, tenant_id=tenant_id, role=role,
                                  scope=scope,
                                  resource_id=resource_id or tenant_id))
    if permission is not None:
        auth.grant_permission(PermissionAssignment(
            principal_id=user_id, tenant_id=tenant_id, permission=permission,
            scope=scope, resource_id=resource_id or tenant_id))


def http_client(store, principal: Principal) -> TestClient:
    return TestClient(create_app(store=store, verifier=Verifier(principal),
                                 allowed_hosts=["testserver"],
                                 allowed_origins=["http://localhost"]))


def seed_job(store, tenant_id: str) -> str:
    job, created = store.enqueue_job(
        tenant_id=tenant_id, job_id=str(uuid.uuid4()), project_id="project",
        version_id="version", job_type="TABLEAU_IMPORT",
        input_payload={"source_key": "k/x.twbx", "source_name": "x.twbx"},
        idempotency_key=f"idem-{uuid.uuid4()}",
    )
    assert created
    return job.id


def test_organization_scope_and_atomic_permissions_reach_version_gates(pg_database):
    store, _, _, project_owner, other_tenant, _ = pg_database
    tenant = project_owner.tenant_id
    grant(store, tenant, "org-owner", role=Role.OWNER)
    assert store.can_read_version(tenant, "org-owner", "version")
    assert store.can_run_version_jobs(tenant, "org-owner", "project", "version")

    grant(store, tenant, "atomic-reader", permission=Permission.READ)
    assert store.can_read_version(tenant, "atomic-reader", "version")
    assert not store.can_run_version_jobs(tenant, "atomic-reader", "project", "version")

    grant(store, tenant, "atomic-writer", permission=Permission.WRITE)
    assert store.can_run_version_jobs(tenant, "atomic-writer", "project", "version")

    grant(store, tenant, "org-viewer", role=Role.VIEWER)
    assert store.can_read_version(tenant, "org-viewer", "version")
    assert not store.can_run_version_jobs(tenant, "org-viewer", "project", "version")

    assert store.can_read_version(tenant, project_owner.id, "version")
    assert store.can_run_version_jobs(tenant, project_owner.id, "project", "version")


def test_version_gates_stay_cross_project_and_cross_tenant_closed(pg_database):
    store, _, _, project_owner, other_tenant, _ = pg_database
    tenant = project_owner.tenant_id
    assert not store.can_read_version(tenant, "stranger", "version")
    assert not store.can_run_version_jobs(tenant, "stranger", "project", "version")
    assert not store.can_read_version(other_tenant, "org-owner", "version")


def test_http_runtime_and_job_status_reflect_the_canonical_gates(pg_database):
    store, _, _, project_owner, _, _ = pg_database
    tenant = project_owner.tenant_id
    job_id = seed_job(store, tenant)

    grant(store, tenant, "org-owner", role=Role.OWNER)
    owner_client = http_client(store, principal_of(tenant, "org-owner"))
    runtime = owner_client.get("/api/versions/version/runtime",
                               headers={"Authorization": "Bearer synthetic"})
    assert runtime.status_code == 409
    assert runtime.json()["error"] == "RUNTIME_NOT_MATERIALIZED"
    job_status = owner_client.get(f"/api/jobs/{job_id}",
                                  headers={"Authorization": "Bearer synthetic"})
    assert job_status.status_code == 200 and job_status.json()["id"] == job_id

    grant(store, tenant, "atomic-reader", permission=Permission.READ)
    reader_client = http_client(store, principal_of(tenant, "atomic-reader"))
    assert reader_client.get("/api/versions/version/runtime",
                             headers={"Authorization": "Bearer synthetic"}).status_code == 409
    assert reader_client.get(f"/api/jobs/{job_id}",
                             headers={"Authorization": "Bearer synthetic"}).status_code == 200

    stranger_client = http_client(store, principal_of(tenant, "stranger"))
    denied = stranger_client.get("/api/versions/version/runtime",
                                 headers={"Authorization": "Bearer synthetic"})
    assert denied.status_code == 403 and denied.json()["error"] == "ACCESS_DENIED"
    assert stranger_client.get(f"/api/jobs/{job_id}",
                               headers={"Authorization": "Bearer synthetic"}).status_code == 403
