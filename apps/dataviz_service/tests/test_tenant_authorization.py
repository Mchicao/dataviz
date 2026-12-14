
from __future__ import annotations

from datetime import datetime, timedelta
from typing import Any

import pytest

from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    AuthorizationService,
    InMemoryAuthorizationRepository,
    Permission,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import (
    OIDCBoundary,
    OIDCTokenError,
    Principal,
)

TRUSTED_ISSUER = "https://auth.dataviz.example"
TRUSTED_AUDIENCE = "dataviz-api"
TENANT_A = "tenant-A"
TENANT_B = "tenant-B"
ORG_A = "org-A"
ORG_B = "org-B"


@pytest.fixture()
def now() -> datetime:
    return datetime(2026, 1, 1, 12, 0, 0)


@pytest.fixture()
def boundary(now: datetime) -> OIDCBoundary:
    return OIDCBoundary(
        trusted_issuers={TRUSTED_ISSUER},
        trusted_audiences={TRUSTED_AUDIENCE},
        clock=lambda: now,
    )


def valid_claims(**overrides: Any) -> dict[str, Any]:
    base: dict[str, Any] = {
        "sub": "user-1",
        "iss": TRUSTED_ISSUER,
        "aud": [TRUSTED_AUDIENCE],
        "exp": datetime(2026, 1, 1, 13, 0, 0),
        "iat": datetime(2026, 1, 1, 11, 59, 0),
        "tenant_id": TENANT_A,
        "scope": "dataviz:read dataviz:write",
        "roles": ["viewer"],
        "email": "user1@example.com",
    }
    base.update(overrides)
    return base


def org_ref(tenant: str = TENANT_A, org: str = ORG_A) -> ResourceRef:
    return ResourceRef(tenant_id=tenant, organization_id=org)


def project_ref(tenant: str = TENANT_A, org: str = ORG_A, project: str = "proj-1") -> ResourceRef:
    return ResourceRef(tenant_id=tenant, organization_id=org, project_id=project)


def version_ref(
    tenant: str = TENANT_A, org: str = ORG_A, project: str = "proj-1", version: str = "v-1"
) -> ResourceRef:
    return ResourceRef(
        tenant_id=tenant, organization_id=org, project_id=project, version_id=version
    )


class TestOIDCBoundaryAcceptance:
    def test_valid_claims_yield_authenticated_principal(self, boundary: OIDCBoundary) -> None:
        principal = boundary.validate(valid_claims())

        assert isinstance(principal, Principal)
        assert principal.id == "user-1"
        assert principal.tenant_id == TENANT_A
        assert principal.issuer == TRUSTED_ISSUER
        assert TRUSTED_AUDIENCE in principal.audiences
        assert Scope.READ in principal.scopes
        assert Scope.WRITE in principal.scopes
        assert principal.roles == frozenset({"viewer"})
        assert principal.email == "user1@example.com"

    def test_audience_as_single_string_is_accepted(self, boundary: OIDCBoundary) -> None:
        principal = boundary.validate(valid_claims(aud=TRUSTED_AUDIENCE))
        assert TRUSTED_AUDIENCE in principal.audiences

    def test_unknown_scope_strings_are_ignored(self, boundary: OIDCBoundary) -> None:
        principal = boundary.validate(valid_claims(scope="dataviz:read unknown:foo"))
        assert Scope.READ in principal.scopes


@pytest.mark.parametrize(
    "name, mutate",
    [
        ("missing_sub", lambda c: c.pop("sub")),
        ("missing_iss", lambda c: c.pop("iss")),
        ("missing_aud", lambda c: c.pop("aud")),
        ("missing_exp", lambda c: c.pop("exp")),
        ("missing_tenant_id", lambda c: c.pop("tenant_id")),
        ("empty_tenant_id", lambda c: c.update(tenant_id="   ")),
        ("empty_sub", lambda c: c.update(sub="")),
        ("untrusted_issuer", lambda c: c.update(iss="https://evil.example")),
        ("untrusted_audience", lambda c: c.update(aud=["some-other-api"])),
        ("expired_token", lambda c: c.update(exp=datetime(2025, 12, 31, 0, 0, 0))),
        ("not_yet_valid_nbf", lambda c: c.update(nbf=datetime(2026, 6, 1, 0, 0, 0))),
        ("future_iat_beyond_skew", lambda c: c.update(iat=datetime(2026, 6, 1, 0, 0, 0))),
    ],
    ids=lambda x: x[0] if isinstance(x, tuple) else x,
)
class TestOIDCBoundaryRejection:

    def test_rejected(
        self,
        boundary: OIDCBoundary,
        name: str,
        mutate: Any,
    ) -> None:
        claims = valid_claims()
        mutate(claims)
        with pytest.raises(OIDCTokenError):
            boundary.validate(claims)


def test_clock_skew_tolerates_small_exp_drift(now: datetime) -> None:
    boundary = OIDCBoundary(
        trusted_issuers={TRUSTED_ISSUER},
        trusted_audiences={TRUSTED_AUDIENCE},
        clock_skew_seconds=60,
        clock=lambda: now,
    )
    claims = valid_claims(exp=now - timedelta(seconds=30))
    principal = boundary.validate(claims)
    assert principal.id == "user-1"

ROLE_PERMISSION_EXPECTED: dict[Role, set[Permission]] = {
    Role.VIEWER: {Permission.READ},
    Role.EDITOR: {Permission.READ, Permission.WRITE},
    Role.OWNER: {Permission.READ, Permission.WRITE, Permission.DELETE, Permission.MANAGE},
}

ALL_PERMISSIONS = {Permission.READ, Permission.WRITE, Permission.DELETE, Permission.MANAGE}


@pytest.fixture()
def principal_a(boundary: OIDCBoundary) -> Principal:
    return boundary.validate(valid_claims())


@pytest.fixture()
def authz() -> AuthorizationService:
    return AuthorizationService(InMemoryAuthorizationRepository())


def _grant(
    authz: AuthorizationService,
    principal: Principal,
    role: Role,
    scope: ResourceScope,
    resource_id: str,
) -> None:
    authz.grant(
        RoleAssignment(
            principal_id=principal.id,
            tenant_id=principal.tenant_id,
            role=role,
            scope=scope,
            resource_id=resource_id,
        )
    )


@pytest.mark.parametrize("role", list(ROLE_PERMISSION_EXPECTED.keys()))
class TestPermissionMatrix:

    def test_allowed_permissions_pass(
        self, authz: AuthorizationService, principal_a: Principal, role: Role
    ) -> None:
        _grant(authz, principal_a, role, ResourceScope.ORGANIZATION, ORG_A)
        for permission in ROLE_PERMISSION_EXPECTED[role]:
            authz.authorize(principal_a, permission, org_ref())

    def test_denied_permissions_rejected(
        self, authz: AuthorizationService, principal_a: Principal, role: Role
    ) -> None:
        _grant(authz, principal_a, role, ResourceScope.ORGANIZATION, ORG_A)
        for permission in ALL_PERMISSIONS - ROLE_PERMISSION_EXPECTED[role]:
            with pytest.raises(AccessDeniedError):
                authz.authorize(principal_a, permission, org_ref())


def test_deny_by_default_when_no_assignment(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    for permission in ALL_PERMISSIONS:
        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, permission, org_ref())


class TestHierarchyInheritance:
    def test_org_owner_inherits_to_project_and_version(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.OWNER, ResourceScope.ORGANIZATION, ORG_A)

        authz.authorize(principal_a, Permission.DELETE, project_ref())
        authz.authorize(principal_a, Permission.MANAGE, version_ref())

    def test_project_editor_inherits_to_version(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.EDITOR, ResourceScope.PROJECT, "proj-1")

        authz.authorize(principal_a, Permission.WRITE, version_ref())

    def test_project_editor_denied_on_sibling_project(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.EDITOR, ResourceScope.PROJECT, "proj-1")

        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, project_ref(project="proj-2"))

    def test_version_viewer_denied_on_sibling_version(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.VIEWER, ResourceScope.VERSION, "v-1")

        authz.authorize(principal_a, Permission.READ, version_ref(version="v-1"))
        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, version_ref(version="v-2"))

    def test_org_role_does_not_cross_organization(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.OWNER, ResourceScope.ORGANIZATION, ORG_A)

        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, org_ref(org=ORG_B))


class TestResourceRefScopeDerivation:

    @pytest.mark.parametrize(
        "ref,expected",
        [
            (org_ref(), ResourceScope.ORGANIZATION),
            (project_ref(), ResourceScope.PROJECT),
            (version_ref(), ResourceScope.VERSION),
        ],
    )
    def test_scope_derivation(self, ref: ResourceRef, expected: ResourceScope) -> None:
        assert ref.scope == expected


class TestCrossTenantIsolation:
    def test_principal_denied_on_foreign_tenant_resource(
        self, authz: AuthorizationService, principal_a: Principal
    ) -> None:
        _grant(authz, principal_a, Role.OWNER, ResourceScope.ORGANIZATION, ORG_A)

        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, org_ref(tenant=TENANT_B, org=ORG_A))

    def test_foreign_tenant_assignment_does_not_grant(
        self,
        authz: AuthorizationService,
        boundary: OIDCBoundary,
    ) -> None:
        principal_a = boundary.validate(valid_claims())

        authz.grant(
            RoleAssignment(
                principal_id=principal_a.id,
                tenant_id=TENANT_B,
                role=Role.OWNER,
                scope=ResourceScope.ORGANIZATION,
                resource_id=ORG_A,
            )
        )

        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, org_ref(tenant=TENANT_A, org=ORG_A))

    def test_two_principals_same_id_different_tenants_are_isolated(
        self,
        authz: AuthorizationService,
        boundary: OIDCBoundary,
    ) -> None:
        principal_a = boundary.validate(valid_claims(tenant_id=TENANT_A))
        principal_b = boundary.validate(valid_claims(tenant_id=TENANT_B, sub="user-1"))

        _grant(authz, principal_b, Role.OWNER, ResourceScope.ORGANIZATION, ORG_B)

        authz.authorize(principal_b, Permission.MANAGE, org_ref(tenant=TENANT_B, org=ORG_B))
        with pytest.raises(AccessDeniedError):
            authz.authorize(principal_a, Permission.READ, org_ref(tenant=TENANT_B, org=ORG_B))


def test_revoke_removes_access(authz: AuthorizationService, principal_a: Principal) -> None:
    _grant(authz, principal_a, Role.EDITOR, ResourceScope.PROJECT, "proj-1")
    authz.authorize(principal_a, Permission.WRITE, project_ref())

    authz.revoke(
        principal_id=principal_a.id,
        tenant_id=principal_a.tenant_id,
        scope=ResourceScope.PROJECT,
        resource_id="proj-1",
    )

    with pytest.raises(AccessDeniedError):
        authz.authorize(principal_a, Permission.WRITE, project_ref())


def test_is_authorized_reflects_state(authz: AuthorizationService, principal_a: Principal) -> None:
    assert authz.is_authorized(principal_a, Permission.READ, org_ref()) is False
    _grant(authz, principal_a, Role.VIEWER, ResourceScope.ORGANIZATION, ORG_A)
    assert authz.is_authorized(principal_a, Permission.READ, org_ref()) is True


def test_role_assignment_rejects_empty_ids() -> None:
    with pytest.raises(ValueError):
        RoleAssignment(
            principal_id="",
            tenant_id=TENANT_A,
            role=Role.VIEWER,
            scope=ResourceScope.ORGANIZATION,
            resource_id=ORG_A,
        )
    with pytest.raises(ValueError):
        RoleAssignment(
            principal_id="user-1",
            tenant_id="  ",
            role=Role.VIEWER,
            scope=ResourceScope.ORGANIZATION,
            resource_id=ORG_A,
        )
    with pytest.raises(ValueError):
        RoleAssignment(
            principal_id="user-1",
            tenant_id=TENANT_A,
            role=Role.VIEWER,
            scope=ResourceScope.ORGANIZATION,
            resource_id="",
        )


def _grant_apply_authoring(
    authz: AuthorizationService,
    principal: Principal,
    scope: ResourceScope,
    resource_id: str,
    *,
    tenant_id: str | None = None,
) -> None:
    authz._repository.upsert_permission_assignment(
        tenant_id or principal.tenant_id,
        principal.id,
        scope.value,
        resource_id,
        APPLY_AUTHORING_PERMISSION,
    )


def test_no_role_implies_apply_authoring(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    for role in (Role.VIEWER, Role.EDITOR, Role.OWNER):
        service = AuthorizationService(InMemoryAuthorizationRepository())
        _grant(service, principal_a, role, ResourceScope.ORGANIZATION, ORG_A)
        assert service.is_apply_authoring_authorized(principal_a, org_ref()) is False
        with pytest.raises(AccessDeniedError):
            service.authorize_apply_authoring(principal_a, org_ref())


def test_explicit_apply_authoring_grant_authorizes_and_cascades(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    _grant_apply_authoring(authz, principal_a, ResourceScope.ORGANIZATION, ORG_A)

    assert authz.is_apply_authoring_authorized(principal_a, org_ref()) is True
    assert authz.is_apply_authoring_authorized(principal_a, project_ref()) is True
    assert authz.is_apply_authoring_authorized(principal_a, version_ref()) is True
    authz.authorize_apply_authoring(principal_a, project_ref())


def test_project_scoped_apply_authoring_stays_within_the_project(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    _grant_apply_authoring(authz, principal_a, ResourceScope.PROJECT, "proj-1")

    assert authz.is_apply_authoring_authorized(principal_a, project_ref()) is True
    assert authz.is_apply_authoring_authorized(principal_a, project_ref(project="proj-2")) is False
    with pytest.raises(AccessDeniedError):
        authz.authorize_apply_authoring(principal_a, project_ref(project="proj-2"))


def test_apply_authoring_is_cross_tenant_isolated(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    _grant_apply_authoring(authz, principal_a, ResourceScope.ORGANIZATION, ORG_A)

    with pytest.raises(AccessDeniedError):
        authz.authorize_apply_authoring(
            principal_a, org_ref(tenant=TENANT_B, org=ORG_A)
        )

    foreign = AuthorizationService(InMemoryAuthorizationRepository())
    _grant_apply_authoring(
        foreign, principal_a, ResourceScope.ORGANIZATION, ORG_A, tenant_id=TENANT_B
    )
    assert foreign.is_apply_authoring_authorized(principal_a, org_ref()) is False


def test_revoked_apply_authoring_assignment_denies_access(
    authz: AuthorizationService, principal_a: Principal
) -> None:
    _grant_apply_authoring(authz, principal_a, ResourceScope.PROJECT, "proj-1")
    assert authz.is_apply_authoring_authorized(principal_a, project_ref()) is True

    authz._repository.delete_permission_assignment(
        principal_a.tenant_id,
        principal_a.id,
        ResourceScope.PROJECT.value,
        "proj-1",
        APPLY_AUTHORING_PERMISSION,
    )

    assert authz.is_apply_authoring_authorized(principal_a, project_ref()) is False
    with pytest.raises(AccessDeniedError):
        authz.authorize_apply_authoring(principal_a, project_ref())
