
from __future__ import annotations

from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest
from starlette.applications import Starlette
from starlette.testclient import TestClient

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.workspaces import (
    InMemoryWorkspaceRepository,
    WorkspaceService,
    build_workspace_routes,
)
from core.contracts.permissions import Permission

T1, T2 = "tenant_a", "tenant_b"
NOW = datetime(2026, 11, 11, 12, 0, tzinfo=UTC)


def principal(pid: str, tenant: str = T1, scopes=(Scope.READ, Scope.WRITE)) -> Principal:
    return Principal(id=pid, tenant_id=tenant, issuer="https://idp.test", audiences=frozenset({"dataviz"}),
                     scopes=frozenset(scopes), expires_at=NOW + timedelta(days=1))


class StaticVerifier:

    def __init__(self, *principals: Principal) -> None:
        self._by_token = {p.id: p for p in principals}

    def verify(self, token: str) -> Principal:
        if token not in self._by_token:
            raise OIDCTokenError()
        return self._by_token[token]


@pytest.fixture
def api():
    repo = InMemoryWorkspaceRepository()
    repo.add_tenant(T1, "Acme Analytics")
    repo.add_tenant(T2, "Other Co")
    repo.add_project(T1, "p1", "Revenue", NOW)
    repo.add_version(T1, "p1", "ver_p1_1", 1, NOW)
    auth = AuthorizationService(repo)
    for pid, tenant, role in (("owner", T1, Role.OWNER), ("vera", T1, Role.VIEWER),
                              ("reader", T1, Role.OWNER), ("owner_b", T2, Role.OWNER)):
        auth.grant(RoleAssignment(principal_id=pid, tenant_id=tenant, role=role,
                                  scope=ResourceScope.ORGANIZATION, resource_id=tenant))
    service = WorkspaceService(repository=repo, authorization=auth, clock=lambda: NOW,
                               accept_url_base="https://app.example/")
    calls: list[str] = []
    verifier = StaticVerifier(principal("owner"), principal("vera"), principal("carol"),
                              principal("reader", scopes=(Scope.READ,)), principal("owner_b", T2))
    app = Starlette(routes=build_workspace_routes(service, verifier, consume_api_request=calls.append))
    client = TestClient(app)
    return SimpleNamespace(get=client.get, post=client.post, repo=repo, auth=auth, calls=calls,
                           auth_as=lambda pid: {"Authorization": f"Bearer {pid}"})


def test_requires_verified_bearer_and_counts_requests(api):
    assert api.get("/api/workspaces").status_code == 401
    assert api.get("/api/workspaces", headers={"Authorization": "Bearer forged"}).status_code == 401
    response = api.get("/api/workspaces", headers=api.auth_as("owner"))
    assert response.status_code == 200
    assert response.headers["cache-control"] == "private, no-store"
    assert response.headers["vary"] == "Authorization"
    [workspace] = response.json()["items"]
    assert workspace["id"] == T1 and workspace["role"] == "owner" and workspace["capabilities"]["manage"]
    assert api.calls == [T1]


def test_foreign_workspace_and_missing_project_do_not_leak(api):
    response = api.get(f"/api/workspaces/{T2}/projects", headers=api.auth_as("owner"))
    assert response.status_code == 404 and response.json() == {"error": "WORKSPACE_NOT_FOUND"}
    response = api.get(f"/api/workspaces/{T1}/projects/nope/members", headers=api.auth_as("owner"))
    assert response.status_code == 403 and response.json() == {"error": "ACCESS_DENIED"}
    body = api.get(f"/api/workspaces/{T2}/projects", headers=api.auth_as("owner_b")).json()
    assert body["items"] == [] and "Revenue" not in str(body)


def test_bodies_cannot_name_tenant_or_unknown_fields(api):
    response = api.post(f"/api/workspaces/{T1}/members/role", headers=api.auth_as("owner"),
                        json={"principal_id": "vera", "role": "editor", "expected_role": "viewer",
                              "tenant_id": T2})
    assert response.status_code == 400 and response.json() == {"error": "INVALID_WORKSPACE_REQUEST"}
    response = api.post(f"/api/workspaces/{T1}/invitations", headers=api.auth_as("owner"),
                        json={"role": "owner"})
    assert response.status_code == 400
    response = api.get(f"/api/workspaces/{T1}/projects?limit=5&tenant={T2}", headers=api.auth_as("owner"))
    assert response.status_code == 400


def test_viewer_and_read_only_scope_cannot_manage(api):
    response = api.post(f"/api/workspaces/{T1}/invitations", headers=api.auth_as("vera"), json={"role": "viewer"})
    assert response.status_code == 403
    response = api.get(f"/api/workspaces/{T1}/members", headers=api.auth_as("vera"))
    assert response.status_code == 403
    response = api.post(f"/api/workspaces/{T1}/members/role", headers=api.auth_as("reader"),
                        json={"principal_id": "vera", "role": "editor", "expected_role": "viewer"})
    assert response.status_code == 403
    assert api.repo.roles[(T1, "vera", "organization", T1)] == "viewer"


def test_member_management_round_trip(api):
    listed = api.get(f"/api/workspaces/{T1}/members?limit=2", headers=api.auth_as("owner")).json()
    assert [m["principal_id"] for m in listed["items"]] == ["owner", "reader"] and listed["next_cursor"]
    rest = api.get(f"/api/workspaces/{T1}/members?limit=2&cursor={listed['next_cursor']}",
                   headers=api.auth_as("owner")).json()
    assert [m["principal_id"] for m in rest["items"]] == ["vera"]
    stale = api.post(f"/api/workspaces/{T1}/members/role", headers=api.auth_as("owner"),
                     json={"principal_id": "vera", "role": "editor", "expected_role": "owner"})
    assert stale.status_code == 409 and stale.json()["error"] == "MEMBERSHIP_CONFLICT"
    changed = api.post(f"/api/workspaces/{T1}/members/role", headers=api.auth_as("owner"),
                       json={"principal_id": "vera", "role": "editor", "expected_role": "viewer"})
    assert changed.status_code == 200 and changed.json()["previous_role"] == "viewer"
    removed = api.post(f"/api/workspaces/{T1}/members/remove", headers=api.auth_as("owner"),
                       json={"principal_id": "vera", "expected_role": "editor"})
    assert removed.status_code == 200 and removed.json()["retains_workspace_access"] is False
    assert not api.auth.is_authorized(principal("vera"), Permission.READ,
                                      ResourceRef(tenant_id=T1, organization_id=T1, project_id="p1"))
    assert api.get("/api/workspaces", headers=api.auth_as("vera")).json()["items"] == []
    last = api.post(f"/api/workspaces/{T1}/members/remove", headers=api.auth_as("reader"),
                    json={"principal_id": "reader", "expected_role": "owner"})
    assert last.status_code == 403


def test_invitation_http_flow(api):
    created = api.post(f"/api/workspaces/{T1}/projects/p1/invitations", headers=api.auth_as("owner"),
                       json={"role": "editor", "ttl_hours": 24, "label": "Contractor"})
    assert created.status_code == 201 and created.headers["cache-control"] == "private, no-store"
    issued = created.json()
    token = issued["token"]
    assert issued["delivery"] == {"status": "not_configured"}
    assert issued["accept_url"] == f"https://app.example/#invite={token}"
    listed = api.get(f"/api/workspaces/{T1}/projects/p1/invitations", headers=api.auth_as("owner"))
    assert token not in listed.text and listed.json()["items"][0]["label"] == "Contractor"
    accepted = api.post("/api/workspace-invitations/accept", headers=api.auth_as("carol"), json={"token": token})
    assert accepted.status_code == 200
    assert accepted.json() == {"workspace_id": T1, "scope": "project", "project_id": "p1", "role": "editor"}
    replay = api.post("/api/workspace-invitations/accept", headers=api.auth_as("carol"), json={"token": token})
    assert replay.status_code == 410 and replay.json()["error"] == "INVITATION_USED"
    foreign = api.post("/api/workspace-invitations/accept", headers=api.auth_as("owner_b"),
                       json={"token": "A" * 43})
    assert foreign.status_code == 404
    invitation_id = issued["invitation"]["id"]
    revoke = api.post(f"/api/workspaces/{T1}/projects/p1/invitations/{invitation_id}/revoke",
                      headers=api.auth_as("owner"))
    assert revoke.status_code == 404


def test_create_project_requires_idempotency_and_replays(api):
    url = f"/api/workspaces/{T1}/projects"
    assert api.post(url, headers=api.auth_as("owner"), json={"name": "Ops"}).status_code == 400
    headers = {**api.auth_as("owner"), "Idempotency-Key": "create-ops"}
    first = api.post(url, headers=headers, json={"name": "Ops"})
    assert first.status_code == 201
    project = first.json()["project"]
    assert project["draft"]["version_number"] == 1 and project["published"] is None
    second = api.post(url, headers=headers, json={"name": "Ops"})
    assert second.status_code == 200 and second.json()["project"]["id"] == project["id"]
    assert api.post(url, headers={**api.auth_as("vera"), "Idempotency-Key": "v"},
                    json={"name": "Nope"}).status_code == 403
    listed = api.get(url, headers=api.auth_as("vera")).json()
    assert project["id"] not in str(listed)
