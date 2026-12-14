from __future__ import annotations

import asyncio
from types import SimpleNamespace
from typing import Any, cast

import httpx2
import pytest

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_analysis_dashboard import dashboard_fixture
from apps.dataviz_service.tests.test_analysis_service import sum_query
from apps.dataviz_service.tests.test_mcp_adapter import (
    ApplyingStore,
    _parameter_op,
    _principal,
    _state,
)

AUTHORING_PATHS = (
    "authoring/operations/validate",
    "authoring/operations/preview",
    "agent/proposals",
    "agent/dashboard-proposals",
)


class _AuthoringStore(ApplyingStore, InMemoryAuthorizationRepository):

    def __init__(self, state: dict[str, Any]) -> None:
        InMemoryAuthorizationRepository.__init__(self)
        super().__init__(state)


def _body(path: str) -> dict[str, Any]:
    if path == "agent/dashboard-proposals":
        return {"query": sum_query().to_dict(), "title": "Visible total"}
    return {"semantic_ops": [_parameter_op()]}


def _app(store: Any, principal: Principal, *, project_id: str = "project-a", analysis: Any = None,
         role: Role = Role.EDITOR) -> Any:
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id=principal.tenant_id, role=role,
                              scope=ResourceScope.PROJECT, resource_id=project_id))
    return create_app(
        store=cast(Any, store),
        verifier=SimpleNamespace(verify=lambda _: principal),
        allowed_origins=("https://synthetic.test",),
        allowed_hosts=("testserver",),
        analysis=analysis,
    )


def _post(app: Any, path: str, body: Any, *, project_id: str = "project-a",
          authorized: bool = True) -> httpx2.Response:
    async def exercise() -> httpx2.Response:
        headers = {"Authorization": "Bearer synthetic"} if authorized else {}
        async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app), base_url="http://testserver",
                                      headers=headers) as client:
            return await client.post(f"/api/projects/{project_id}/{path}", json=body)

    return asyncio.run(exercise())


@pytest.mark.parametrize("path", AUTHORING_PATHS)
def test_authoring_tools_require_an_authenticated_caller(path: str) -> None:
    store = _AuthoringStore(_state())
    response = _post(_app(store, _principal()), path, _body(path), authorized=False)
    assert response.status_code == 401
    assert response.json()["error"] == "OIDC_TOKEN_INVALID"
    assert store.proposals == [] and store.applied == []


@pytest.mark.parametrize("path", AUTHORING_PATHS)
@pytest.mark.parametrize(("scopes", "role"), [
    (frozenset({Scope.READ}), Role.EDITOR),
    (frozenset({Scope.READ, Scope.WRITE}), Role.VIEWER),
    (frozenset({Scope.ADMIN}), Role.VIEWER),
])
def test_authoring_tools_denied_without_write_scope_or_author_grant(path: str, scopes: Any, role: Role) -> None:
    principal = _principal().model_copy(update={"scopes": scopes})
    store = _AuthoringStore(_state())
    response = _post(_app(store, principal, role=role), path, _body(path))
    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}
    assert store.proposals == [] and store.applied == []


def test_authoring_tools_validate_preview_and_leave_only_a_pending_proposal() -> None:
    store = _AuthoringStore(_state())
    app = _app(store, _principal())
    validate = _post(app, "authoring/operations/validate", {"semantic_ops": [_parameter_op()]})
    assert validate.status_code == 200
    assert validate.headers["cache-control"] == "private, no-store"
    checked = validate.json()
    assert checked["ok"] is True and checked["base_version"] == 1
    assert checked["cost_report"]["requires_user_confirmation"] is False

    preview = _post(app, "authoring/operations/preview", {"semantic_ops": [_parameter_op()]})
    assert preview.status_code == 200
    assert preview.json()["candidate_checksum"] == checked["candidate_checksum"]

    proposal = _post(app, "agent/proposals", {
        "message": "Add Region parameter", "semantic_ops": [_parameter_op()],
        "expected_base_checksum": checked["base_checksum"],
    })
    assert proposal.status_code == 201
    created = proposal.json()
    assert created["status"] == "pending"
    assert created["author"] == "agent-a" and created["tenant_id"] == "tenant-a"
    assert created["cost_report"]["requires_user_confirmation"] is False
    assert len(store.proposals) == 1 and store.proposals[0].status == "pending"
    assert store.applied == []
    assert store.state["head"]["version_number"] == 1

    stale = _post(app, "agent/proposals", {
        "semantic_ops": [_parameter_op()], "expected_base_checksum": "0" * 64,
    })
    assert stale.status_code == 409
    assert stale.json() == {"error": "AUTHORING_CONFLICT"}
    assert len(store.proposals) == 1


@pytest.mark.parametrize("extra", [
    "approver", "confirm_high_cost", "acknowledge_high_cost", "analysis_snapshot",
    "expected_base_version", "render_unit_budget",
])
def test_authoring_proposal_rejects_identity_budget_and_untyped_fields(extra: str) -> None:
    store = _AuthoringStore(_state())
    response = _post(_app(store, _principal()), "agent/proposals", {**_body("agent/proposals"), extra: "x"})
    assert response.status_code == 400
    assert response.json() == {"error": "INVALID_AUTHORING_REQUEST"}
    assert store.proposals == [] and store.applied == []


@pytest.mark.parametrize(("body", "status", "code"), [
    ({"semantic_ops": "SELECT 1"}, 400, "INVALID_AUTHORING_REQUEST"),
    ({"semantic_ops": [{**_parameter_op(), "raw_sql": "SELECT 1"}]}, 400, "INVALID_AUTHORING_REQUEST"),
    ({"semantic_ops": [{"kind": "remove", "target": "rls_intent", "name": "policy", "payload": None}]},
     403, "ACCESS_DENIED"),
    ({"semantic_ops": [], "presentation_ops": []}, 400, "INVALID_AUTHORING_REQUEST"),
])
def test_authoring_validation_surfaces_adapter_rejections(body: dict[str, Any], status: int, code: str) -> None:
    response = _post(_app(_AuthoringStore(_state()), _principal()), "authoring/operations/validate", body)
    assert response.status_code == status
    assert response.json() == {"error": code}


@pytest.mark.parametrize("path", AUTHORING_PATHS[:2])
def test_authoring_preview_delivery_is_denied_when_the_grant_is_revoked_mid_request(path: str) -> None:
    store = _AuthoringStore(_state())
    load = store.get_authoring_state

    def revoke_after_load(tenant_id: str, project_id: str) -> dict[str, Any]:
        state = load(tenant_id, project_id)
        store.roles.clear()
        return state

    store.get_authoring_state = revoke_after_load
    response = _post(_app(store, _principal()), path, _body(path))
    assert response.status_code == 403
    assert response.json() == {"error": "ACCESS_DENIED"}
    assert "candidate_checksum" not in response.text


def test_dashboard_proposal_stays_pending_with_rls_rows_and_current_head() -> None:
    store, principal, service, state, _ = dashboard_fixture()
    head = state["head"]["checksum"]
    response = _post(_app(store, principal, project_id="project", analysis=service), "agent/dashboard-proposals",
                     {"query": sum_query().to_dict(), "title": "Visible total"}, project_id="project")
    assert response.status_code == 201
    created = response.json()
    assert created["snapshot"]["rows"] == [{"total": 20}]
    assert created["proposal"]["status"] == "pending"
    assert created["proposal"]["author"] == principal.id
    assert created["preview"]["base_checksum"] == head
    assert len(store.proposals) == 1
    assert state["head"]["checksum"] == head and state["head"]["presentation"]["pages"] == []

    unavailable = _post(_app(store, principal, project_id="project"), "agent/dashboard-proposals",
                        {"query": sum_query().to_dict(), "title": "Visible total"}, project_id="project")
    assert unavailable.status_code == 503
    assert unavailable.json() == {"error": "ANALYSIS_UNAVAILABLE"}
    assert store.executions == 1
