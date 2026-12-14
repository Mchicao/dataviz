
from __future__ import annotations

import logging
from enum import StrEnum
from typing import Protocol

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.security.identity import Principal, issuer_scoped_principal_id
from core.contracts.permissions import ACTION_PERMISSION, AuthoringAction, Permission

logger = logging.getLogger("dataviz_service.security.authorization")

APPLY_AUTHORING_PERMISSION = "apply_authoring"


class ResourceScope(StrEnum):

    ORGANIZATION = "organization"
    PROJECT = "project"
    VERSION = "version"


class Role(StrEnum):

    VIEWER = "viewer"
    EDITOR = "editor"
    OWNER = "owner"

ROLE_PERMISSIONS: dict[Role, frozenset[Permission]] = {
    Role.VIEWER: frozenset({Permission.READ, Permission.CONSUME}),
    Role.EDITOR: frozenset({
        Permission.READ,
        Permission.WRITE,
        Permission.CONSUME,
        Permission.AUTHOR,
        Permission.REQUEST_PUBLISH,
    }),
    Role.OWNER: frozenset(set(Permission)),
}


class ResourceRef(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str = Field(..., description="Tenant that owns the resource")
    organization_id: str = Field(..., description="Organization that owns the resource")
    project_id: str | None = Field(default=None, description="Project id, when applicable")
    version_id: str | None = Field(default=None, description="Version id, when applicable")

    @field_validator("tenant_id", "organization_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Resource tenant/organization id must not be empty")
        return v.strip()

    @field_validator("project_id", "version_id")
    @classmethod
    def _clean_optional_id(cls, v: str | None) -> str | None:
        if v is not None:
            stripped = v.strip()
            return stripped if stripped else None
        return None

    @property
    def scope(self) -> ResourceScope:
        if self.version_id:
            return ResourceScope.VERSION
        if self.project_id:
            return ResourceScope.PROJECT
        return ResourceScope.ORGANIZATION


class RoleAssignment(BaseModel):

    model_config = ConfigDict(frozen=True)

    principal_id: str = Field(..., description="Subject id of the grantee")
    tenant_id: str = Field(..., description="Tenant the assignment lives in")
    role: Role = Field(..., description="Granted role")
    scope: ResourceScope = Field(..., description="Hierarchy level of the granted resource")
    resource_id: str = Field(..., description="Identifier of the granted resource")
    issuer: str | None = Field(default=None, description="Optional issuer scoping the grantee")

    @field_validator("principal_id", "tenant_id", "resource_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Assignment identifier must not be empty")
        return v.strip()

    @field_validator("issuer")
    @classmethod
    def _clean_issuer(cls, v: str | None) -> str | None:
        if v is not None:
            stripped = v.strip()
            return stripped if stripped else None
        return None


class PermissionAssignment(BaseModel):

    model_config = ConfigDict(frozen=True)

    principal_id: str = Field(..., description="Subject id of the grantee")
    tenant_id: str = Field(..., description="Tenant the assignment lives in")
    permission: Permission = Field(..., description="Granted atomic permission")
    scope: ResourceScope = Field(..., description="Hierarchy level of the granted resource")
    resource_id: str = Field(..., description="Identifier of the granted resource")
    issuer: str | None = Field(default=None, description="Optional issuer scoping the grantee")

    @field_validator("principal_id", "tenant_id", "resource_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Permission assignment identifier must not be empty")
        return v.strip()

    @field_validator("issuer")
    @classmethod
    def _clean_issuer(cls, v: str | None) -> str | None:
        if v is not None:
            stripped = v.strip()
            return stripped if stripped else None
        return None


def _grant_principal_id(principal_id: str, issuer: str | None) -> str:
    if issuer is None:
        return principal_id
    cleaned = issuer.strip()
    if not cleaned:
        return principal_id
    prefix = issuer_scoped_principal_id(cleaned, "")
    if principal_id.startswith(prefix):
        return principal_id
    return issuer_scoped_principal_id(cleaned, principal_id)


class AuthorizationRepository(Protocol):

    def authorization_grants(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> tuple[set[str], set[str]]: ...

    def upsert_role_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, role: str
    ) -> None: ...

    def delete_role_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str
    ) -> None: ...

    def upsert_permission_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, permission: str
    ) -> None: ...

    def delete_permission_assignment(
        self, tenant_id: str, principal_id: str, scope: str, resource_id: str, permission: str
    ) -> None: ...


class InMemoryAuthorizationRepository:

    def __init__(self) -> None:
        self.roles: dict[tuple[str, str, str, str], str] = {}
        self.permissions: set[tuple[str, str, str, str, str]] = set()
        self._has_issuer_scoped_grants: bool = False

    @staticmethod
    def _covered(
        scope: str,
        resource_id: str,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> bool:
        return (
            (scope == ResourceScope.ORGANIZATION.value and resource_id == organization_id)
            or (scope == ResourceScope.PROJECT.value and project_id == resource_id)
            or (scope == ResourceScope.VERSION.value and version_id == resource_id)
        )

    def authorization_grants(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
        issuer: str | None = None,
    ) -> tuple[set[str], set[str]]:
        lookup_id = _grant_principal_id(principal_id, issuer)
        return self._authorization_grants_python(
            tenant_id,
            lookup_id,
            organization_id=organization_id,
            project_id=project_id,
            version_id=version_id,
        )

    def _authorization_grants_python(
        self,
        tenant_id: str,
        principal_id: str,
        *,
        organization_id: str,
        project_id: str | None,
        version_id: str | None,
    ) -> tuple[set[str], set[str]]:
        roles = {
            role
            for (tenant, principal, scope, resource_id), role in self.roles.items()
            if tenant == tenant_id
            and principal == principal_id
            and self._covered(scope, resource_id, organization_id, project_id, version_id)
        }
        permissions = {
            permission
            for tenant, principal, scope, resource_id, permission in self.permissions
            if tenant == tenant_id
            and principal == principal_id
            and self._covered(scope, resource_id, organization_id, project_id, version_id)
        }
        return roles, permissions

    def upsert_role_assignment(
        self,
        tenant_id: str,
        principal_id: str,
        scope: str,
        resource_id: str,
        role: str,
        *,
        issuer: str | None = None,
    ) -> None:
        if issuer is not None and issuer.strip():
            self._has_issuer_scoped_grants = True
        scoped_id = _grant_principal_id(principal_id, issuer)
        self.roles[(tenant_id, scoped_id, scope, resource_id)] = role

    def delete_role_assignment(
        self,
        tenant_id: str,
        principal_id: str,
        scope: str,
        resource_id: str,
        *,
        issuer: str | None = None,
    ) -> None:
        scoped_id = _grant_principal_id(principal_id, issuer)
        self.roles.pop((tenant_id, scoped_id, scope, resource_id), None)

    def upsert_permission_assignment(
        self,
        tenant_id: str,
        principal_id: str,
        scope: str,
        resource_id: str,
        permission: str,
        *,
        issuer: str | None = None,
    ) -> None:
        if issuer is not None and issuer.strip():
            self._has_issuer_scoped_grants = True
        scoped_id = _grant_principal_id(principal_id, issuer)
        self.permissions.add((tenant_id, scoped_id, scope, resource_id, permission))

    def delete_permission_assignment(
        self,
        tenant_id: str,
        principal_id: str,
        scope: str,
        resource_id: str,
        permission: str,
        *,
        issuer: str | None = None,
    ) -> None:
        scoped_id = _grant_principal_id(principal_id, issuer)
        self.permissions.discard((tenant_id, scoped_id, scope, resource_id, permission))


class AuthorizationService:

    def __init__(
        self, repository: AuthorizationRepository, *, issuer_scoped: bool = False
    ) -> None:
        self._repository = repository
        self._issuer_scoped = issuer_scoped

    def _scoped_principal(self, principal: Principal) -> Principal:
        if not (
            self._issuer_scoped or getattr(self._repository, "_has_issuer_scoped_grants", False)
        ):
            return principal
        scoped_id = _grant_principal_id(principal.id, principal.issuer)
        if scoped_id == principal.id:
            return principal
        return principal.model_copy(update={"id": scoped_id})

    def grant(self, assignment: RoleAssignment) -> None:
        if assignment.issuer is not None:
            self._issuer_scoped = True
            if hasattr(self._repository, "_has_issuer_scoped_grants"):
                setattr(self._repository, "_has_issuer_scoped_grants", True)
        self._repository.upsert_role_assignment(
            assignment.tenant_id,
            _grant_principal_id(assignment.principal_id, assignment.issuer),
            assignment.scope.value,
            assignment.resource_id,
            assignment.role.value,
        )

    def grant_permission(self, assignment: PermissionAssignment) -> None:
        if assignment.issuer is not None:
            self._issuer_scoped = True
            if hasattr(self._repository, "_has_issuer_scoped_grants"):
                setattr(self._repository, "_has_issuer_scoped_grants", True)
        self._repository.upsert_permission_assignment(
            assignment.tenant_id,
            _grant_principal_id(assignment.principal_id, assignment.issuer),
            assignment.scope.value,
            assignment.resource_id,
            assignment.permission.value,
        )

    def revoke_permission(
        self,
        *,
        principal_id: str,
        tenant_id: str,
        permission: Permission,
        scope: ResourceScope,
        resource_id: str,
        issuer: str | None = None,
    ) -> None:
        self._repository.delete_permission_assignment(
            tenant_id,
            _grant_principal_id(principal_id, issuer),
            scope.value,
            resource_id,
            permission.value,
        )

    def revoke(
        self,
        *,
        principal_id: str,
        tenant_id: str,
        scope: ResourceScope,
        resource_id: str,
        issuer: str | None = None,
    ) -> None:
        self._repository.delete_role_assignment(
            tenant_id,
            _grant_principal_id(principal_id, issuer),
            scope.value,
            resource_id,
        )

    def authorize_action(
        self, principal: Principal, action: AuthoringAction, resource: ResourceRef
    ) -> None:
        from apps.dataviz_service.security import rust_authorization

        rust_authorization.authorize_action(
            self, self._scoped_principal(principal), action, resource
        )

    def _authorize_action_python(
        self, principal: Principal, action: AuthoringAction, resource: ResourceRef
    ) -> None:
        self._authorize_python(principal, ACTION_PERMISSION[action], resource)

    def authorize(
        self, principal: Principal, permission: Permission, resource: ResourceRef
    ) -> None:
        from apps.dataviz_service.security import rust_authorization

        rust_authorization.authorize(
            self, self._scoped_principal(principal), permission, resource
        )

    def _authorize_python(
        self, principal: Principal, permission: Permission, resource: ResourceRef
    ) -> None:
        if not self._is_authorized_python(principal, permission, resource):
            logger.warning(
                "Authorization denied: principal=%s tenant=%s permission=%s resource=%s",
                principal.id,
                principal.tenant_id,
                permission.value,
                (resource.organization_id, resource.project_id, resource.version_id),
            )
            raise AccessDeniedError("Access denied: insufficient role for this resource.")

    def authorize_apply_authoring(self, principal: Principal, resource: ResourceRef) -> None:
        from apps.dataviz_service.security import rust_authorization

        rust_authorization.authorize_apply_authoring(
            self, self._scoped_principal(principal), resource
        )

    def _authorize_apply_authoring_python(
        self, principal: Principal, resource: ResourceRef
    ) -> None:
        if not self._is_apply_authoring_authorized_python(principal, resource):
            logger.warning(
                "Authorization denied: principal=%s tenant=%s permission=%s resource=%s",
                principal.id,
                principal.tenant_id,
                APPLY_AUTHORING_PERMISSION,
                (resource.organization_id, resource.project_id, resource.version_id),
            )
            raise AccessDeniedError(
                "Access denied: direct application requires the apply_authoring permission."
            )

    def is_apply_authoring_authorized(
        self, principal: Principal, resource: ResourceRef
    ) -> bool:
        from apps.dataviz_service.security import rust_authorization

        return rust_authorization.is_apply_authoring_authorized(
            self, self._scoped_principal(principal), resource
        )

    def _is_apply_authoring_authorized_python(
        self, principal: Principal, resource: ResourceRef
    ) -> bool:
        if principal.tenant_id != resource.tenant_id:
            return False
        _role_values, permission_values = self._repository.authorization_grants(
            principal.tenant_id,
            principal.id,
            organization_id=resource.organization_id,
            project_id=resource.project_id,
            version_id=resource.version_id,
        )
        return APPLY_AUTHORING_PERMISSION in permission_values

    def is_authorized(
        self, principal: Principal, permission: Permission, resource: ResourceRef
    ) -> bool:
        from apps.dataviz_service.security import rust_authorization

        return rust_authorization.is_authorized(
            self, self._scoped_principal(principal), permission, resource
        )

    def _is_authorized_python(
        self, principal: Principal, permission: Permission, resource: ResourceRef
    ) -> bool:
        return permission in self._effective_permissions_python(principal, resource)

    def effective_permissions(
        self, principal: Principal, resource: ResourceRef
    ) -> frozenset[Permission]:
        from apps.dataviz_service.security import rust_authorization

        return rust_authorization.effective_permissions(
            self, self._scoped_principal(principal), resource
        )

    def _effective_permissions_python(
        self, principal: Principal, resource: ResourceRef
    ) -> frozenset[Permission]:
        if principal.tenant_id != resource.tenant_id:
            return frozenset()

        role_values, permission_values = self._repository.authorization_grants(
            principal.tenant_id,
            principal.id,
            organization_id=resource.organization_id,
            project_id=resource.project_id,
            version_id=resource.version_id,
        )
        permissions = {permission for permission in Permission if permission.value in permission_values}
        for role_value in role_values:
            permissions.update(ROLE_PERMISSIONS[Role(role_value)])
        return frozenset(permissions)
