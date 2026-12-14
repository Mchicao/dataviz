from __future__ import annotations

import json
import logging
import subprocess
from datetime import datetime
from pathlib import Path

import pytest

from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security import authorization as authz_module
from apps.dataviz_service.security import rust_authorization
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    ROLE_PERMISSIONS,
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.security.rust_authorization import (
    BINARY_ENV,
    MODE_ENV,
    PROTOCOL,
    RustServiceAuthorizationError,
    evaluate_grants,
)
from core.contracts.permissions import ACTION_PERMISSION, AuthoringAction, Permission
from core.rust_binary import workspace_binary

REPO_ROOT = Path(__file__).resolve().parents[3]
RELEASE_BINARY = (
    workspace_binary("dataviz-service-authorization")
)

TENANT_A = "tenant-alpha"
TENANT_B = "tenant-beta"
ORG_A = "org-alpha"
ORG_B = "org-beta"


def _principal(principal_id: str = "user-1", tenant_id: str = TENANT_A) -> Principal:
    return Principal(
        id=principal_id,
        tenant_id=tenant_id,
        issuer="https://auth.dataviz.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime(2030, 1, 1),
    )


def _resource(
    tenant_id: str = TENANT_A,
    organization_id: str = ORG_A,
    project_id: str | None = None,
    version_id: str | None = None,
) -> ResourceRef:
    return ResourceRef(
        tenant_id=tenant_id,
        organization_id=organization_id,
        project_id=project_id,
        version_id=version_id,
    )


@pytest.fixture
def release_binary(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert RELEASE_BINARY.is_file(), f"Missing release binary at {RELEASE_BINARY}"
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    return RELEASE_BINARY


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_role_and_permission_matrix_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    actor = _principal()
    all_permissions = frozenset(Permission)

    assert ROLE_PERMISSIONS[Role.VIEWER] == frozenset({Permission.READ, Permission.CONSUME})
    assert ROLE_PERMISSIONS[Role.EDITOR] == frozenset(
        {
            Permission.READ,
            Permission.WRITE,
            Permission.CONSUME,
            Permission.AUTHOR,
            Permission.REQUEST_PUBLISH,
        }
    )
    assert ROLE_PERMISSIONS[Role.OWNER] == all_permissions

    for role in Role:
        service = AuthorizationService(InMemoryAuthorizationRepository())
        service.grant(
            RoleAssignment(
                principal_id=actor.id,
                tenant_id=actor.tenant_id,
                role=role,
                scope=ResourceScope.ORGANIZATION,
                resource_id=ORG_A,
            )
        )
        res = _resource()
        assert service.effective_permissions(actor, res) == ROLE_PERMISSIONS[role]
        assert service.is_apply_authoring_authorized(actor, res) is False

        for perm in ROLE_PERMISSIONS[role]:
            assert service.is_authorized(actor, perm, res) is True
            service.authorize(actor, perm, res)

        for perm in all_permissions - ROLE_PERMISSIONS[role]:
            with caplog.at_level(logging.WARNING, logger=authz_module.logger.name):
                caplog.clear()
                assert service.is_authorized(actor, perm, res) is False
                assert not caplog.records
                with pytest.raises(AccessDeniedError) as exc_info:
                    service.authorize(actor, perm, res)
            assert exc_info.value.message == "Access denied: insufficient role for this resource."
            assert exc_info.value.status_code == 403
            assert exc_info.value.error_code == "ACCESS_DENIED"
            assert len(caplog.records) == 1

    action_service = AuthorizationService(InMemoryAuthorizationRepository())
    for action in AuthoringAction:
        perm = ACTION_PERMISSION[action]
        target = _resource(project_id="proj-1")
        action_service.grant_permission(
            PermissionAssignment(
                principal_id=actor.id,
                tenant_id=actor.tenant_id,
                permission=perm,
                scope=ResourceScope.PROJECT,
                resource_id="proj-1",
            )
        )
        action_service.authorize_action(actor, action, target)
        action_service.revoke_permission(
            principal_id=actor.id,
            tenant_id=actor.tenant_id,
            permission=perm,
            scope=ResourceScope.PROJECT,
            resource_id="proj-1",
        )
        with pytest.raises(AccessDeniedError) as exc_info:
            action_service.authorize_action(actor, action, target)
        assert exc_info.value.status_code == 403
        assert exc_info.value.error_code == "ACCESS_DENIED"


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_workspace_project_artifact_boundaries_and_apply_authoring(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    actor = _principal()
    repo = InMemoryAuthorizationRepository()
    service = AuthorizationService(repo)

    service.grant(
        RoleAssignment(
            principal_id=actor.id,
            tenant_id=TENANT_A,
            role=Role.VIEWER,
            scope=ResourceScope.ORGANIZATION,
            resource_id=ORG_A,
        )
    )
    service.grant(
        RoleAssignment(
            principal_id=actor.id,
            tenant_id=TENANT_A,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="proj-1",
        )
    )
    service.grant_permission(
        PermissionAssignment(
            principal_id=actor.id,
            tenant_id=TENANT_A,
            permission=Permission.PUBLISH,
            scope=ResourceScope.VERSION,
            resource_id="ver-1",
        )
    )
    repo.upsert_permission_assignment(
        TENANT_A, actor.id, ResourceScope.VERSION.value, "ver-1", APPLY_AUTHORING_PERMISSION
    )
    repo.upsert_permission_assignment(
        TENANT_A, actor.id, ResourceScope.PROJECT.value, "proj-1", "unknown_extra_perm"
    )

    org_res = _resource()
    proj1_res = _resource(project_id="proj-1")
    proj2_res = _resource(project_id="proj-2")
    ver1_res = _resource(project_id="proj-1", version_id="ver-1")
    ver2_res = _resource(project_id="proj-1", version_id="ver-2")
    other_org = _resource(organization_id=ORG_B)

    assert service.is_authorized(actor, Permission.READ, org_res) is True
    assert service.is_authorized(actor, Permission.WRITE, org_res) is False
    assert service.is_authorized(actor, Permission.WRITE, proj1_res) is True
    assert service.is_authorized(actor, Permission.WRITE, proj2_res) is False
    assert service.is_authorized(actor, Permission.PUBLISH, proj1_res) is False
    assert service.is_authorized(actor, Permission.PUBLISH, ver1_res) is True
    assert service.is_authorized(actor, Permission.PUBLISH, ver2_res) is False
    assert service.is_authorized(actor, Permission.READ, other_org) is False

    assert service.is_apply_authoring_authorized(actor, ver1_res) is True
    assert service.is_apply_authoring_authorized(actor, ver2_res) is False
    assert service.is_apply_authoring_authorized(actor, proj1_res) is False
    service.authorize_apply_authoring(actor, ver1_res)
    with caplog.at_level(logging.WARNING, logger=authz_module.logger.name):
        caplog.clear()
        with pytest.raises(AccessDeniedError) as exc_info:
            service.authorize_apply_authoring(actor, ver2_res)
    assert (
        exc_info.value.message
        == "Access denied: direct application requires the apply_authoring permission."
    )
    assert exc_info.value.status_code == 403
    assert exc_info.value.error_code == "ACCESS_DENIED"
    assert len(caplog.records) == 1

    roles, perms = evaluate_grants(
        repo,
        TENANT_A,
        actor.id,
        organization_id=ORG_A,
        project_id="proj-1",
        version_id="ver-1",
    )
    assert roles == {"viewer", "editor"}
    assert perms == {"publish", APPLY_AUTHORING_PERMISSION, "unknown_extra_perm"}


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_cross_tenant_denial_and_invalid_role_parity(
    monkeypatch: pytest.MonkeyPatch,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    actor_a = _principal("shared-sub", TENANT_A)
    actor_b = _principal("shared-sub", TENANT_B)
    repo = InMemoryAuthorizationRepository()
    service = AuthorizationService(repo)

    service.grant(
        RoleAssignment(
            principal_id=actor_a.id,
            tenant_id=TENANT_A,
            role=Role.OWNER,
            scope=ResourceScope.ORGANIZATION,
            resource_id=ORG_A,
        )
    )
    repo.upsert_permission_assignment(
        TENANT_A, actor_a.id, ResourceScope.ORGANIZATION.value, ORG_A, APPLY_AUTHORING_PERMISSION
    )
    service.grant(
        RoleAssignment(
            principal_id=actor_b.id,
            tenant_id=TENANT_B,
            role=Role.OWNER,
            scope=ResourceScope.ORGANIZATION,
            resource_id=ORG_B,
        )
    )

    foreign_res = _resource(tenant_id=TENANT_B, organization_id=ORG_B)
    assert service.effective_permissions(actor_a, foreign_res) == frozenset()
    assert service.is_authorized(actor_a, Permission.READ, foreign_res) is False
    assert service.is_apply_authoring_authorized(actor_a, foreign_res) is False
    with pytest.raises(AccessDeniedError):
        service.authorize(actor_a, Permission.READ, foreign_res)
    with pytest.raises(AccessDeniedError):
        service.authorize_action(actor_a, AuthoringAction.PUBLISH, foreign_res)
    with pytest.raises(AccessDeniedError):
        service.authorize_apply_authoring(actor_a, foreign_res)

    service.authorize(actor_b, Permission.MANAGE, foreign_res)

    repo.upsert_role_assignment(
        TENANT_A, actor_a.id, ResourceScope.ORGANIZATION.value, ORG_A, "invalid_role"
    )
    with pytest.raises(ValueError, match="not a valid Role"):
        service.effective_permissions(actor_a, _resource())


def test_bridge_and_binary_enforce_json_and_byte_budgets(
    monkeypatch: pytest.MonkeyPatch, release_binary: Path
) -> None:
    actor = _principal("u1", TENANT_A)
    service = AuthorizationService(InMemoryAuthorizationRepository())

    monkeypatch.setattr(rust_authorization, "MAX_REQUEST_BYTES", 64)
    monkeypatch.setenv(MODE_ENV, "rust")
    with pytest.raises(RustServiceAuthorizationError, match="request budget"):
        service.is_authorized(actor, Permission.READ, _resource(organization_id="o" * 128))

    monkeypatch.setattr(rust_authorization, "MAX_REQUEST_BYTES", 16 * 1024 * 1024)
    monkeypatch.setattr(rust_authorization, "MAX_RESPONSE_BYTES", 32)
    with pytest.raises(RustServiceAuthorizationError, match="budget"):
        service.is_authorized(actor, Permission.READ, _resource())

    for bad_input in [
        b'{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":[],"op":"authorize_apply_authoring"}',
        b'{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":[]}trailing',
        b'{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":NaN,"version_id":null,"permission_values":[]}',
        b'{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":1e500,"version_id":null,"permission_values":[]}',
        b'{"protocol":"dataviz.service_authorization.v1","op":"authorize_apply_authoring","principal_id":"u1","principal_tenant_id":"t1","resource_tenant_id":"t1","organization_id":"o1","project_id":null,"version_id":null,"permission_values":'
        + (b"[" * 70)
        + b"1"
        + (b"]" * 70)
        + b"}",
        b'{"protocol":"dataviz.service_authorization.v1","op":"unknown_op"}',
    ]:
        proc = subprocess.run(
            [str(release_binary)],
            input=bad_input,
            capture_output=True,
            check=False,
            timeout=5,
        )
        assert proc.returncode == 0
        payload = json.loads(proc.stdout.decode("utf-8"))
        assert payload["protocol"] == PROTOCOL
        assert payload["status"] == "rejected"


def test_default_env_smoke_runs_cleanly() -> None:
    actor = _principal()
    service = AuthorizationService(InMemoryAuthorizationRepository())
    service.grant(
        RoleAssignment(
            principal_id=actor.id,
            tenant_id=TENANT_A,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="proj-1",
        )
    )
    service.authorize_action(actor, AuthoringAction.AUTHOR, _resource(project_id="proj-1"))
    assert service.is_authorized(actor, Permission.PUBLISH, _resource(project_id="proj-1")) is False
