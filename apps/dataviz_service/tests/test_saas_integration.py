
from datetime import UTC, datetime, timedelta

from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Project, ResourceNotFoundError, Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.workspaces import InMemoryWorkspaceRepository, WorkspaceService


class Store(InMemoryWorkspaceRepository):
    def __init__(self):
        super().__init__()
        self.reads = 0

    def authorization_grants(self, *args, **kwargs):
        self.reads += 1
        return super().authorization_grants(*args, **kwargs)

    def consume_api_request(self, tenant_id):
        pass

    def get_project(self, tenant_id, project_id):
        row = self.projects.get((tenant_id, project_id))
        if row is None:
            raise ResourceNotFoundError("Project", project_id)
        return Project(id=project_id, tenant_id=tenant_id, name=row["name"])


class Verifier:
    def verify(self, token):
        if token not in {"owner", "read-only", "foreign"}:
            raise OIDCTokenError()
        return Principal(
            id="owner", tenant_id="other" if token == "foreign" else "tenant",
            issuer="https://id.example.test", audiences=frozenset({"dataviz"}),
            scopes=frozenset({Scope.READ} if token == "read-only" else {Scope.READ, Scope.WRITE}),
            expires_at=datetime.now(UTC) + timedelta(hours=1),
        )


def configured():
    store = Store()
    store.add_tenant("tenant", "Synthetic workspace")
    store.add_project("tenant", "project", "Retail", datetime.now(UTC))
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id="owner", tenant_id="tenant", role=Role.OWNER,
                              scope=ResourceScope.ORGANIZATION, resource_id="tenant"))
    app = create_app(store=store, verifier=Verifier(), allowed_origins=["https://app.example.test"],
                     allowed_hosts=["testserver"],
                     workspaces=WorkspaceService(repository=store, authorization=auth))
    return TestClient(app), store, auth


def test_project_access_resolves_authority_once_and_never_caches():
    client, store, _ = configured()
    response = client.get("/api/projects/project/access", headers={"Authorization": "Bearer owner"})
    assert response.status_code == 200
    assert response.json()["principal"] == {"id": "owner", "tenant_id": "tenant", "organization_id": "tenant"}
    assert {"publish", "revert", "request_publish"} <= set(response.json()["permissions"])
    assert store.reads == 1
    assert response.headers["cache-control"] == "private, no-store"
    assert "authorization" in {part.strip().lower() for part in response.headers["vary"].split(",")}


def test_project_access_never_upgrades_read_scope_or_revoked_grants():
    client, _, auth = configured()
    response = client.get("/api/projects/project/access", headers={"Authorization": "Bearer read-only"})
    assert response.json()["permissions"] == ["consume", "read"]
    for path, token in (("/api/projects/project/access", "foreign"),
                        ("/api/projects/missing/access", "owner"),
                        ("/api/projects/project/access", "forged")):
        denied = client.get(path, headers={"Authorization": f"Bearer {token}"})
        assert denied.status_code in {401, 403}
        assert "principal" not in denied.json()
        assert denied.headers["cache-control"] == "private, no-store"
    auth.revoke(principal_id="owner", tenant_id="tenant", scope=ResourceScope.ORGANIZATION, resource_id="tenant")
    assert client.get("/api/projects/project/access", headers={"Authorization": "Bearer owner"}).status_code == 403


def test_workspace_routes_are_mounted_in_real_application_and_keep_cors_headers():
    client, _, _ = configured()
    response = client.get("/api/workspaces", headers={"Authorization": "Bearer owner", "Origin": "https://app.example.test"})
    assert response.status_code == 200
    assert response.json()["items"][0]["id"] == "tenant"
    assert response.headers["cache-control"] == "private, no-store"
    assert {part.strip().lower() for part in response.headers["vary"].split(",")} == {"origin", "authorization"}
    assert response.headers["access-control-allow-origin"] == "https://app.example.test"
    preflight = client.options("/api/workspaces/tenant/projects", headers={
        "Origin": "https://app.example.test", "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "Authorization,Content-Type,Idempotency-Key",
    })
    assert preflight.status_code == 200
    assert client.get("/api/unknown").headers["cache-control"] == "private, no-store"


def test_dataset_refresh_routes_use_application_authority_and_private_cors_headers():
    from apps.dataviz_service.tabular.refresh import TabularRefreshScheduler, TabularRefreshService
    from tests.test_tabular_refresh_routes import Harness

    harness = Harness()
    store = Store()
    store.add_tenant("tenant-a", "Synthetic workspace")
    store.add_project("tenant-a", "project-a", "Retail", datetime.now(UTC))
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id="owner", tenant_id="tenant-a", role=Role.OWNER,
                              scope=ResourceScope.ORGANIZATION, resource_id="tenant-a"))
    service = TabularRefreshService(repository=harness.repository,
        scheduler=TabularRefreshScheduler(harness.repository, directory=harness.directory,
                                         authorization=auth), runner=harness.service.runner)
    client = TestClient(create_app(store=store, verifier=harness.vault,
        allowed_origins=["https://app.example.test"], allowed_hosts=["testserver"],
        tabular_refresh=service))
    path = "/api/projects/project-a/dataset-refresh-schedules"
    headers = {"Authorization": "Bearer write-token", "Origin": "https://app.example.test"}
    response = client.post(path, headers=headers, json={"profile_id": "sales", "interval_seconds": 300})
    assert response.status_code == 200
    assert response.headers["cache-control"] == "private, no-store"
    assert response.headers["access-control-allow-origin"] == "https://app.example.test"
    assert client.get(path, headers=headers).json()["items"][0]["id"] == response.json()["id"]
    auth.revoke(principal_id="owner", tenant_id="tenant-a", scope=ResourceScope.ORGANIZATION,
                resource_id="tenant-a")
    assert client.get(path, headers=headers).status_code == 403
    assert client.post(path, headers=headers, json={"profile_id": "sales", "interval_seconds": 300}).status_code == 403
