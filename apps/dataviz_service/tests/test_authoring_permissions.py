from __future__ import annotations

from datetime import datetime

import pytest

from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    Permission,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from core.contracts.permissions import ACTION_PERMISSION, AuthoringAction

TENANT = "tenant-a"
ORG = "org-a"
PROJECT = "project-a"


def principal() -> Principal:
    return Principal(
        id="user-a",
        tenant_id=TENANT,
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime(2030, 1, 1),
    )


def resource() -> ResourceRef:
    return ResourceRef(tenant_id=TENANT, organization_id=ORG, project_id=PROJECT)

ATOMIC = {
    Permission.CONSUME,
    Permission.AUTHOR,
    Permission.REQUEST_PUBLISH,
    Permission.PUBLISH,
    Permission.REVERT,
    Permission.MANAGE_CONNECTIONS,
}


def test_atomic_permissions_are_separable_direct_grants() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    authz.grant_permission(PermissionAssignment(
        principal_id=actor.id,
        tenant_id=TENANT,
        permission=Permission.AUTHOR,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    ))

    assert authz.is_authorized(actor, Permission.AUTHOR, resource()) is True
    for permission in ATOMIC - {Permission.AUTHOR}:
        assert authz.is_authorized(actor, permission, resource()) is False


def test_direct_permission_revoke_is_immediate_and_deny_by_default() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    assignment = PermissionAssignment(
        principal_id=actor.id,
        tenant_id=TENANT,
        permission=Permission.REQUEST_PUBLISH,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    )
    authz.grant_permission(assignment)
    authz.authorize(actor, Permission.REQUEST_PUBLISH, resource())
    authz.revoke_permission(
        principal_id=actor.id,
        tenant_id=TENANT,
        permission=Permission.REQUEST_PUBLISH,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    )
    with pytest.raises(AccessDeniedError):
        authz.authorize(actor, Permission.REQUEST_PUBLISH, resource())


def test_role_bundles_do_not_collapse_publish_into_editor() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    authz.grant(RoleAssignment(
        principal_id=actor.id,
        tenant_id=TENANT,
        role=Role.EDITOR,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    ))

    for permission in (Permission.CONSUME, Permission.AUTHOR, Permission.REQUEST_PUBLISH):
        authz.authorize(actor, permission, resource())
    for permission in (Permission.PUBLISH, Permission.REVERT, Permission.MANAGE_CONNECTIONS):
        with pytest.raises(AccessDeniedError):
            authz.authorize(actor, permission, resource())


def test_owner_bundle_has_every_atomic_permission() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    authz.grant(RoleAssignment(
        principal_id=actor.id,
        tenant_id=TENANT,
        role=Role.OWNER,
        scope=ResourceScope.ORGANIZATION,
        resource_id=ORG,
    ))
    for permission in ATOMIC:
        authz.authorize(actor, permission, resource())


def test_direct_grant_never_crosses_tenant_boundary() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    authz.grant_permission(PermissionAssignment(
        principal_id=actor.id,
        tenant_id="tenant-b",
        permission=Permission.PUBLISH,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    ))
    assert authz.is_authorized(actor, Permission.PUBLISH, resource()) is False


@pytest.mark.parametrize("action", list(AuthoringAction))
def test_each_authoring_action_maps_to_one_separable_permission(action: AuthoringAction) -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    actor = principal()
    permission = ACTION_PERMISSION[action]
    authz.grant_permission(PermissionAssignment(
        principal_id=actor.id,
        tenant_id=TENANT,
        permission=permission,
        scope=ResourceScope.PROJECT,
        resource_id=PROJECT,
    ))
    authz.authorize_action(actor, action, resource())
    for other_action, other_permission in ACTION_PERMISSION.items():
        if other_action == action:
            continue
        assert authz.is_authorized(actor, other_permission, resource()) is False
