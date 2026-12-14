
from __future__ import annotations

import threading
from collections.abc import Mapping
from datetime import datetime
from typing import Any, Protocol

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.security.authorization import (
    ROLE_PERMISSIONS,
    InMemoryAuthorizationRepository,
    Role,
)
from apps.dataviz_service.workspaces.models import (
    ROLE_RANK,
    InvitationExpiredError,
    InvitationInvalidError,
    InvitationLimitError,
    InvitationUsedError,
    LastOwnerError,
    MemberNotFoundError,
    MembershipConflictError,
)
from core.contracts.permissions import Permission

ORG = "organization"
PROJECT = "project"
VERSION = "version"

if {r for r, p in ROLE_PERMISSIONS.items() if Permission.AUTHOR in p} != {Role.EDITOR, Role.OWNER}:
    raise RuntimeError("Workspace catalog assumes editor/owner author")


class WorkspaceRepository(Protocol):

    def workspace_overview(self, tenant_id: str, principal_id: str) -> dict[str, Any] | None: ...

    def workspace_list_projects(
        self, tenant_id: str, principal_id: str, *, limit: int, after: tuple[str, str] | None,
        project_id: str | None = None,
    ) -> list[dict[str, Any]]: ...

    def workspace_create_project(
        self, tenant_id: str, principal_id: str, *, project_id: str, name: str,
        description: str | None, version_id: str, semantic: Mapping[str, Any],
        presentation: Mapping[str, Any], interaction: Mapping[str, Any], checksum: str,
        now: datetime,
    ) -> dict[str, Any]: ...

    def workspace_list_members(
        self, tenant_id: str, *, scope: str, resource_id: str, limit: int, after: str | None
    ) -> list[dict[str, Any]]: ...

    def workspace_set_member_role(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str, role: str,
        expected_role: str | None, actor_id: str,
    ) -> dict[str, Any]: ...

    def workspace_remove_member(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str,
        expected_role: str | None, actor_id: str, now: datetime,
    ) -> dict[str, Any]: ...

    def workspace_create_invitation(
        self, tenant_id: str, *, invitation: Mapping[str, Any], max_pending: int, now: datetime
    ) -> None: ...

    def workspace_list_invitations(
        self, tenant_id: str, *, scope: str, resource_id: str, now: datetime, limit: int
    ) -> list[dict[str, Any]]: ...

    def workspace_revoke_invitation(
        self, tenant_id: str, *, scope: str, resource_id: str, invitation_id: str,
        actor_id: str, now: datetime,
    ) -> None: ...

    def workspace_accept_invitation(
        self, tenant_id: str, *, token_sha256: str, principal_id: str, now: datetime
    ) -> dict[str, Any]: ...


def _py_check_owner_transition(owner_count: int, current: str | None, new: str | None) -> None:
    if current == "owner" and new != "owner" and owner_count <= 1:
        raise LastOwnerError()


def check_owner_transition(owner_count: int, current: str | None, new: str | None) -> None:
    rust_domain_core.dispatch(
        "workspace_check_owner_transition",
        lambda: {"owner_count": owner_count, "current": current, "new": new},
        lambda: _py_check_owner_transition(owner_count, current, new),
        rust_domain_core.none_result,
    )


class InMemoryWorkspaceRepository(InMemoryAuthorizationRepository):

    def __init__(self) -> None:
        super().__init__()
        self._lock = threading.RLock()
        self.tenants: dict[str, str] = {}
        self.projects: dict[tuple[str, str], dict[str, Any]] = {}
        self.versions: dict[tuple[str, str], dict[str, Any]] = {}
        self.invitations: dict[tuple[str, str], dict[str, Any]] = {}

    def add_tenant(self, tenant_id: str, name: str) -> None:
        self.tenants[tenant_id] = name

    def add_project(self, tenant_id: str, project_id: str, name: str, created_at: datetime) -> None:
        self.projects[(tenant_id, project_id)] = {
            "id": project_id, "name": name, "description": None, "created_at": created_at,
            "published_version": None, "published_at": None,
        }

    def add_version(
        self, tenant_id: str, project_id: str, version_id: str, number: int, created_at: datetime
    ) -> None:
        self.versions[(tenant_id, version_id)] = {
            "id": version_id, "project_id": project_id, "version_number": number,
            "created_at": created_at,
        }

    def publish(self, tenant_id: str, project_id: str, number: int, at: datetime) -> None:
        self.projects[(tenant_id, project_id)].update(published_version=number, published_at=at)

    def _grants_at(self, tenant_id: str, principal_id: str, scope: str, resource_id: str
                   ) -> tuple[list[str], list[str]]:
        role = self.roles.get((tenant_id, principal_id, scope, resource_id))
        permissions = sorted(
            p for (t, pr, s, r, p) in self.permissions
            if (t, pr, s, r) == (tenant_id, principal_id, scope, resource_id)
        )
        return ([role] if role else []), permissions

    def _has_any_grant(self, tenant_id: str, principal_id: str) -> bool:
        return any(t == tenant_id and p == principal_id for (t, p, _s, _r) in self.roles) or any(
            t == tenant_id and p == principal_id for (t, p, _s, _r, _x) in self.permissions
        )

    def _project_versions(self, tenant_id: str, project_id: str) -> list[dict[str, Any]]:
        return sorted(
            (v for (t, _), v in self.versions.items() if t == tenant_id and v["project_id"] == project_id),
            key=lambda v: v["version_number"],
        )

    def _require_resource(self, tenant_id: str, scope: str, resource_id: str) -> None:
        if scope == ORG and resource_id != tenant_id:
            raise ResourceNotFoundError("Workspace", resource_id)
        if scope == PROJECT and (tenant_id, resource_id) not in self.projects:
            raise ResourceNotFoundError("Project", resource_id)

    def _require_permission(self, tenant_id: str, actor_id: str, scope: str, resource_id: str,
                            permission: Permission) -> None:
        covering = [(ORG, tenant_id)] + ([(PROJECT, resource_id)] if scope == PROJECT else [])
        roles = {role.value for role, grants in ROLE_PERMISSIONS.items() if permission in grants}
        if not any(
            self.roles.get((tenant_id, actor_id, s, r)) in roles
            or (tenant_id, actor_id, s, r, permission.value) in self.permissions
            for s, r in covering
        ):
            raise AccessDeniedError()

    def _require_manager(self, tenant_id: str, actor_id: str, scope: str, resource_id: str) -> None:
        self._require_permission(tenant_id, actor_id, scope, resource_id, Permission.MANAGE)

    def _org_owner_count(self, tenant_id: str) -> int:
        return sum(
            1 for (t, _p, s, r), role in self.roles.items()
            if t == tenant_id and s == ORG and r == tenant_id and role == "owner"
        )

    def workspace_overview(self, tenant_id: str, principal_id: str) -> dict[str, Any] | None:
        if tenant_id not in self.tenants:
            return None
        roles, permissions = self._grants_at(tenant_id, principal_id, ORG, tenant_id)
        return {"id": tenant_id, "name": self.tenants[tenant_id], "roles": roles,
                "permissions": permissions, "has_grant": self._has_any_grant(tenant_id, principal_id)}

    def workspace_list_projects(
        self, tenant_id: str, principal_id: str, *, limit: int, after: tuple[str, str] | None,
        project_id: str | None = None,
    ) -> list[dict[str, Any]]:
        only = project_id
        org_roles, org_permissions = self._grants_at(tenant_id, principal_id, ORG, tenant_id)
        org_read = bool(org_roles) or "read" in org_permissions
        rows = []
        for (t, project_id), project in sorted(
            self.projects.items(), key=lambda item: (item[1]["name"], item[1]["id"])
        ):
            if t != tenant_id or (only is not None and project_id != only) or (
                after is not None and (project["name"], project_id) <= after
            ):
                continue
            roles, permissions = self._grants_at(tenant_id, principal_id, PROJECT, project_id)
            if not (org_read or roles or "read" in permissions):
                continue
            authors = any(r in ("editor", "owner") for r in [*org_roles, *roles]) or (
                "author" in [*org_permissions, *permissions])
            if project["published_version"] is None and not authors:
                continue
            versions = self._project_versions(tenant_id, project_id)
            head = versions[-1] if versions else None
            published = next(
                (v for v in versions if v["version_number"] == project["published_version"]), None
            )
            rows.append({
                **{k: project[k] for k in ("id", "name", "description", "created_at")},
                "published_version": project["published_version"],
                "published_version_id": published["id"] if published else None,
                "published_at": project["published_at"],
                "project_roles": roles, "project_permissions": permissions,
                "head_version_id": head["id"] if head else None,
                "head_version_number": head["version_number"] if head else None,
                "head_created_at": head["created_at"] if head else None,
            })
            if len(rows) == limit:
                break
        return rows

    def workspace_create_project(
        self, tenant_id: str, principal_id: str, *, project_id: str, name: str,
        description: str | None, version_id: str, semantic: Mapping[str, Any],
        presentation: Mapping[str, Any], interaction: Mapping[str, Any], checksum: str,
        now: datetime,
    ) -> dict[str, Any]:
        with self._lock:
            self._require_permission(tenant_id, principal_id, ORG, tenant_id, Permission.WRITE)
            existing = self.projects.get((tenant_id, project_id))
            if existing is not None:
                return {"id": project_id, "name": existing["name"],
                        "description": existing["description"],
                        "created_at": existing["created_at"], "created": False}
            self.add_project(tenant_id, project_id, name, now)
            self.projects[(tenant_id, project_id)]["description"] = description
            self.add_version(tenant_id, project_id, version_id, 1, now)
            self.roles[(tenant_id, principal_id, PROJECT, project_id)] = "owner"
            return {"id": project_id, "name": name, "description": description,
                    "created_at": now, "created": True}

    def workspace_list_members(
        self, tenant_id: str, *, scope: str, resource_id: str, limit: int, after: str | None
    ) -> list[dict[str, Any]]:
        self._require_resource(tenant_id, scope, resource_id)
        principals = {p for (t, p, s, r) in self.roles if (t, s, r) == (tenant_id, scope, resource_id)}
        principals |= {
            p for (t, p, s, r, _x) in self.permissions if (t, s, r) == (tenant_id, scope, resource_id)
        }
        rows = []
        for principal_id in sorted(principals):
            if after is not None and principal_id <= after:
                continue
            roles, permissions = self._grants_at(tenant_id, principal_id, scope, resource_id)
            rows.append({"principal_id": principal_id, "role": roles[0] if roles else None,
                         "permissions": permissions, "granted_at": None})
            if len(rows) == limit:
                break
        return rows

    def workspace_set_member_role(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str, role: str,
        expected_role: str | None, actor_id: str,
    ) -> dict[str, Any]:
        with self._lock:
            self._require_resource(tenant_id, scope, resource_id)
            self._require_manager(tenant_id, actor_id, scope, resource_id)
            if not self._has_any_grant(tenant_id, principal_id):
                raise MemberNotFoundError()
            key = (tenant_id, principal_id, scope, resource_id)
            current = self.roles.get(key)
            if current != expected_role:
                raise MembershipConflictError()
            if scope == ORG:
                check_owner_transition(self._org_owner_count(tenant_id), current, role)
            self.roles[key] = role
            return {"previous_role": current, "role": role}

    def workspace_remove_member(
        self, tenant_id: str, *, scope: str, resource_id: str, principal_id: str,
        expected_role: str | None, actor_id: str, now: datetime,
    ) -> dict[str, Any]:
        with self._lock:
            self._require_resource(tenant_id, scope, resource_id)
            self._require_manager(tenant_id, actor_id, scope, resource_id)
            roles, permissions = self._grants_at(tenant_id, principal_id, scope, resource_id)
            current = roles[0] if roles else None
            if current is None and not permissions:
                raise MemberNotFoundError()
            if current != expected_role:
                raise MembershipConflictError()
            version_ids: set[str] = set()
            if scope == ORG:
                check_owner_transition(self._org_owner_count(tenant_id), current, None)
            else:
                version_ids = {v["id"] for v in self._project_versions(tenant_id, resource_id)}

            def covered(s: str, r: str) -> bool:
                return scope == ORG or (s == PROJECT and r == resource_id) or (
                    s == VERSION and r in version_ids
                )

            for key in [k for k in self.roles if k[0] == tenant_id and k[1] == principal_id
                        and covered(k[2], k[3])]:
                del self.roles[key]
            self.permissions = {
                k for k in self.permissions
                if not (k[0] == tenant_id and k[1] == principal_id and covered(k[2], k[3]))
            }
            for invitation in self.invitations.values():
                if (invitation["tenant_id"] == tenant_id and invitation["created_by"] == principal_id
                        and invitation["accepted_at"] is None and invitation["revoked_at"] is None
                        and (scope == ORG or invitation["resource_id"] == resource_id)):
                    invitation.update(revoked_by=actor_id, revoked_at=now)
            org_roles, org_permissions = self._grants_at(tenant_id, principal_id, ORG, tenant_id)
            return {"previous_role": current,
                    "retains_workspace_access": bool(org_roles) or "read" in org_permissions}

    def _pending(self, invitation: Mapping[str, Any], now: datetime) -> bool:
        return (invitation["accepted_at"] is None and invitation["revoked_at"] is None
                and invitation["expires_at"] > now)

    def workspace_create_invitation(
        self, tenant_id: str, *, invitation: Mapping[str, Any], max_pending: int, now: datetime
    ) -> None:
        with self._lock:
            self._require_resource(tenant_id, invitation["scope"], invitation["resource_id"])
            self._require_manager(tenant_id, invitation["created_by"], invitation["scope"],
                                  invitation["resource_id"])
            pending = sum(
                1 for (t, _), item in self.invitations.items()
                if t == tenant_id and self._pending(item, now)
            )
            if pending >= max_pending:
                raise InvitationLimitError()
            self.invitations[(tenant_id, invitation["id"])] = {
                **invitation, "tenant_id": tenant_id, "accepted_by": None, "accepted_at": None,
                "revoked_by": None, "revoked_at": None,
            }

    def workspace_list_invitations(
        self, tenant_id: str, *, scope: str, resource_id: str, now: datetime, limit: int
    ) -> list[dict[str, Any]]:
        self._require_resource(tenant_id, scope, resource_id)
        rows = [
            {k: v for k, v in item.items() if k != "token_sha256"}
            for (t, _), item in self.invitations.items()
            if t == tenant_id and item["scope"] == scope and item["resource_id"] == resource_id
            and self._pending(item, now)
        ]
        return sorted(rows, key=lambda r: (r["created_at"], r["id"]), reverse=True)[:limit]

    def workspace_revoke_invitation(
        self, tenant_id: str, *, scope: str, resource_id: str, invitation_id: str,
        actor_id: str, now: datetime,
    ) -> None:
        with self._lock:
            self._require_manager(tenant_id, actor_id, scope, resource_id)
            item = self.invitations.get((tenant_id, invitation_id))
            if (item is None or item["scope"] != scope or item["resource_id"] != resource_id
                    or item["accepted_at"] is not None or item["revoked_at"] is not None):
                raise InvitationInvalidError()
            item.update(revoked_by=actor_id, revoked_at=now)

    def workspace_accept_invitation(
        self, tenant_id: str, *, token_sha256: str, principal_id: str, now: datetime
    ) -> dict[str, Any]:
        with self._lock:
            item = next(
                (v for (t, _), v in self.invitations.items()
                 if t == tenant_id and v["token_sha256"] == token_sha256),
                None,
            )
            if item is None or item["invitee_principal_id"] not in (None, principal_id):
                raise InvitationInvalidError()
            if item["accepted_at"] is not None or item["revoked_at"] is not None:
                raise InvitationUsedError()
            if item["expires_at"] <= now:
                raise InvitationExpiredError()
            self._require_resource(tenant_id, item["scope"], item["resource_id"])
            key = (tenant_id, principal_id, item["scope"], item["resource_id"])
            current = self.roles.get(key)
            role = item["role"]
            if current is not None and ROLE_RANK[current] >= ROLE_RANK[role]:
                role = current
            self.roles[key] = role
            item.update(accepted_by=principal_id, accepted_at=now)
            return {"scope": item["scope"], "resource_id": item["resource_id"], "role": role}
