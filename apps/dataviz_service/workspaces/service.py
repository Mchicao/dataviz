
from __future__ import annotations

import base64
import binascii
import hashlib
import json
import logging
import re
import secrets
import uuid
from collections.abc import Callable, Iterable
from datetime import UTC, datetime, timedelta
from typing import Any, Protocol
from urllib.parse import urlsplit

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.governance.publication import (
    publication_version_checksum,
    publication_version_payload,
)
from apps.dataviz_service.security.authorization import (
    ROLE_PERMISSIONS,
    AuthorizationService,
    ResourceRef,
    Role,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.workspaces.models import (
    DEFAULT_PAGE_SIZE,
    INVITABLE_ROLES,
    MAX_INVITATION_TTL_HOURS,
    MAX_PAGE_SIZE,
    MAX_PENDING_INVITATIONS,
    ROLE_RANK,
    AcceptedInvitation,
    Capabilities,
    CreatedProject,
    DeliveryOutcome,
    DraftState,
    InvitationInvalidError,
    InvitationView,
    IssuedInvitation,
    Member,
    MemberChange,
    MemberPage,
    MembershipScope,
    ProjectConflictError,
    ProjectEntry,
    ProjectPage,
    PublishedState,
    WorkspaceNotFoundError,
    WorkspaceView,
)
from apps.dataviz_service.workspaces.repository import WorkspaceRepository
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.permissions import Permission
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel

logger = logging.getLogger("dataviz_service.workspaces")

if not all(Permission.READ in permissions for permissions in ROLE_PERMISSIONS.values()):
    raise RuntimeError("Workspace catalog requires every role to include READ")

_TOKEN_PATTERN = re.compile(r"^[A-Za-z0-9_-]{32,128}$")
_MAX_CURSOR_LENGTH = 600


class InvitationDelivery(Protocol):

    def deliver(self, invitation: InvitationView, accept_url: str | None) -> DeliveryOutcome: ...


class ManualInvitationDelivery:

    def deliver(self, invitation: InvitationView, accept_url: str | None) -> DeliveryOutcome:
        return DeliveryOutcome(status="not_configured")


def _py_identifier(value: object, *, max_length: int = 200) -> str:
    if (not isinstance(value, str) or not value or value != value.strip()
            or len(value) > max_length or any(ord(ch) < 32 or ord(ch) == 127 for ch in value)):
        raise ValueError("Invalid identifier")
    return value


def _identifier(value: object, *, max_length: int = 200) -> str:
    return rust_domain_core.dispatch(
        "workspace_identifier",
        lambda: {"value": value if isinstance(value, str) else None, "max_length": max_length},
        lambda: _py_identifier(value, max_length=max_length),
        rust_domain_core.text_result,
    )


def _py_encode_cursor(value: object) -> str:
    raw = json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()
    return base64.urlsafe_b64encode(raw).decode().rstrip("=")


def _encode_cursor(value: object) -> str:
    return rust_domain_core.dispatch(
        "workspace_encode_cursor",
        lambda: {"value": value},
        lambda: _py_encode_cursor(value),
        rust_domain_core.text_result,
    )


def _py_decode_cursor(cursor: str | None) -> Any:
    if cursor is None:
        return None
    if not cursor or len(cursor) > _MAX_CURSOR_LENGTH:
        raise ValueError("Invalid cursor")
    try:
        return json.loads(base64.urlsafe_b64decode(cursor + "=" * (-len(cursor) % 4)))
    except (binascii.Error, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError("Invalid cursor") from exc


def _decode_cursor(cursor: str | None) -> Any:
    return rust_domain_core.dispatch(
        "workspace_decode_cursor",
        lambda: {"cursor": cursor if cursor is None or isinstance(cursor, str) else False},
        lambda: _py_decode_cursor(cursor),
        rust_domain_core.any_result,
    )


def _py_page_size(limit: int) -> int:
    if not isinstance(limit, int) or isinstance(limit, bool) or not 1 <= limit <= MAX_PAGE_SIZE:
        raise ValueError("Invalid limit")
    return limit


def _page_size(limit: int) -> int:
    return rust_domain_core.dispatch(
        "workspace_page_size",
        lambda: {"limit": int(limit) if isinstance(limit, int) and not isinstance(limit, bool) else None},
        lambda: _py_page_size(limit),
        rust_domain_core.int_result,
    )


def _py_validate_project_create(
    tenant_id: str,
    principal_id: str,
    name: str,
    description: str | None,
    idempotency_key: str,
) -> dict[str, Any]:
    _py_identifier(idempotency_key, max_length=255)
    clean_name = name.strip()
    if not 1 <= len(clean_name) <= 100:
        raise ValueError("Project name must be 1-100 characters")
    clean_description = (description or "").strip() or None
    if clean_description is not None and len(clean_description) > 500:
        raise ValueError("Project description must be at most 500 characters")
    digest = hashlib.sha256(f"{tenant_id}\x00{principal_id}\x00{idempotency_key}".encode()).hexdigest()
    return {
        "name": clean_name,
        "description": clean_description,
        "project_id": f"prj_{digest[:32]}",
    }


def _validate_project_create(
    tenant_id: str,
    principal_id: str,
    name: str,
    description: str | None,
    idempotency_key: str,
) -> dict[str, Any]:
    return rust_domain_core.dispatch(
        "workspace_validate_project_create",
        lambda: {
            "tenant_id": tenant_id,
            "principal_id": principal_id,
            "name": name,
            "description": description,
            "idempotency_key": idempotency_key if isinstance(idempotency_key, str) else None,
        },
        lambda: _py_validate_project_create(tenant_id, principal_id, name, description, idempotency_key),
        rust_domain_core.mapping_result,
    )


def _py_validate_membership_change(
    member_id: str,
    *,
    require_role: bool,
    role: str | None,
    expected_role: str | None,
) -> None:
    _py_identifier(member_id)
    if require_role:
        Role(role)
    if expected_role is not None:
        Role(expected_role)


def _validate_membership_change(
    member_id: str,
    *,
    require_role: bool,
    role: str | None,
    expected_role: str | None,
) -> None:
    rust_domain_core.dispatch(
        "workspace_validate_membership_change",
        lambda: {
            "member_id": member_id if isinstance(member_id, str) else None,
            "require_role": require_role,
            "role": role if isinstance(role, str) else None,
            "role_repr": repr(role),
            "expected_role": expected_role if isinstance(expected_role, str) or expected_role is None else False,
            "expected_role_repr": repr(expected_role),
        },
        lambda: _py_validate_membership_change(
            member_id, require_role=require_role, role=role, expected_role=expected_role
        ),
        rust_domain_core.none_result,
    )


def _py_validate_invitation_create(
    role: str,
    ttl_hours: int,
    invitee_principal_id: str | None,
    label: str | None,
) -> dict[str, Any]:
    if role not in INVITABLE_ROLES:
        raise ValueError("Invitations grant viewer or editor only")
    if isinstance(ttl_hours, bool) or not isinstance(ttl_hours, int) or not 1 <= ttl_hours <= MAX_INVITATION_TTL_HOURS:
        raise ValueError("Invalid invitation lifetime")
    if invitee_principal_id is not None:
        _py_identifier(invitee_principal_id)
    clean_label = (label or "").strip() or None
    if clean_label is not None and (len(clean_label) > 120 or any(ord(ch) < 32 for ch in clean_label)):
        raise ValueError("Invalid label")
    return {"label": clean_label}


def _validate_invitation_create(
    role: str,
    ttl_hours: int,
    invitee_principal_id: str | None,
    label: str | None,
) -> str | None:
    result = rust_domain_core.dispatch(
        "workspace_validate_invitation_create",
        lambda: {
            "role": role if isinstance(role, str) else None,
            "ttl_hours": int(ttl_hours) if isinstance(ttl_hours, int) and not isinstance(ttl_hours, bool) else None,
            "invitee_principal_id": (
                invitee_principal_id
                if invitee_principal_id is None or isinstance(invitee_principal_id, str)
                else False
            ),
            "label": label,
        },
        lambda: _py_validate_invitation_create(role, ttl_hours, invitee_principal_id, label),
        rust_domain_core.mapping_result,
    )
    return result["label"]


def _py_validate_invitation_id(invitation_id: str) -> None:
    if not isinstance(invitation_id, str) or not re.fullmatch(r"inv_[0-9a-f]{32}", invitation_id):
        raise InvitationInvalidError()


def _validate_invitation_id(invitation_id: str) -> None:
    rust_domain_core.dispatch(
        "workspace_validate_invitation_id",
        lambda: {"invitation_id": invitation_id if isinstance(invitation_id, str) else None},
        lambda: _py_validate_invitation_id(invitation_id),
        rust_domain_core.none_result,
    )


def _py_validate_invitation_token(token: str) -> str:
    if not isinstance(token, str) or not _TOKEN_PATTERN.fullmatch(token):
        raise InvitationInvalidError()
    return hashlib.sha256(token.encode()).hexdigest()


def _validate_invitation_token(token: str) -> str:
    return rust_domain_core.dispatch(
        "workspace_validate_invitation_token",
        lambda: {"token": token if isinstance(token, str) else None},
        lambda: _py_validate_invitation_token(token),
        rust_domain_core.text_result,
    )


def effective_permissions(roles: Iterable[str], permissions: Iterable[str]) -> set[Permission]:
    granted = {Permission(p) for p in permissions if p in Permission._value2member_map_}
    for role in roles:
        granted |= ROLE_PERMISSIONS[Role(role)]
    return granted


def _capabilities(granted: set[Permission]) -> Capabilities:
    return Capabilities(
        view=Permission.READ in granted,
        edit=Permission.AUTHOR in granted,
        request_publish=Permission.REQUEST_PUBLISH in granted,
        publish=Permission.PUBLISH in granted,
        manage=Permission.MANAGE in granted,
    )


def _top_role(roles: Iterable[str]) -> str | None:
    ranked = sorted((r for r in roles if r in ROLE_RANK), key=ROLE_RANK.__getitem__)
    return ranked[-1] if ranked else None


def blank_project_triple(project_id: str, name: str) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any], str]:
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name=name, entities=[])
    presentation = PresentationIR(doc_id=project_id, pages=(PagePresentation(page_id="page-1", name="Page 1"),))
    interaction = InteractionIR(doc_id=project_id, pages=(PageInteractionSpec(page_id="page-1"),))
    payload = publication_version_payload(semantic.to_dict(), presentation.to_dict(), interaction.to_dict())
    checksum = publication_version_checksum(payload["semantic"], payload["presentation"], payload["interaction"])
    return payload["semantic"], payload["presentation"], payload["interaction"], checksum


class WorkspaceService:

    def __init__(
        self,
        *,
        repository: WorkspaceRepository,
        authorization: AuthorizationService,
        delivery: InvitationDelivery | None = None,
        accept_url_base: str | None = None,
        clock: Callable[[], datetime] = lambda: datetime.now(UTC),
        max_pending_invitations: int = MAX_PENDING_INVITATIONS,
    ) -> None:
        if accept_url_base is not None:
            parts = urlsplit(accept_url_base)
            local = parts.hostname in {"localhost", "127.0.0.1"}
            if parts.fragment or "#" in accept_url_base or not parts.netloc or (
                parts.scheme != "https" and not (local and parts.scheme == "http")
            ):
                raise ValueError("accept_url_base must be an https URL without a fragment")
        self._repository = repository
        self._authorization = authorization
        self._delivery = delivery or ManualInvitationDelivery()
        self._accept_url_base = accept_url_base
        self._clock = clock
        self._max_pending = max_pending_invitations

    @staticmethod
    def _workspace(principal: Principal, workspace_id: str) -> str:
        if workspace_id != principal.tenant_id:
            raise WorkspaceNotFoundError()
        return workspace_id

    @staticmethod
    def _resource(principal: Principal, project_id: str | None) -> ResourceRef:
        return ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                           project_id=project_id)

    def _manage_target(self, principal: Principal, workspace_id: str, project_id: str | None
                       ) -> tuple[MembershipScope, str]:
        tenant_id = self._workspace(principal, workspace_id)
        if project_id is not None:
            _identifier(project_id)
        self._authorization.authorize(principal, Permission.MANAGE, self._resource(principal, project_id))
        if project_id is None:
            return MembershipScope.ORGANIZATION, tenant_id
        return MembershipScope.PROJECT, project_id

    def _now(self) -> datetime:
        now = self._clock()
        return now if now.tzinfo else now.replace(tzinfo=UTC)

    def list_workspaces(self, principal: Principal) -> tuple[WorkspaceView, ...]:
        overview = self._repository.workspace_overview(principal.tenant_id, principal.id)
        if overview is None or not overview["has_grant"]:
            return ()
        granted = effective_permissions(overview["roles"], overview["permissions"])
        return (WorkspaceView(
            id=overview["id"], name=overview["name"], role=_top_role(overview["roles"]),
            capabilities=_capabilities(granted), can_create_project=Permission.WRITE in granted,
        ),)

    def list_projects(self, principal: Principal, workspace_id: str, *, limit: int = DEFAULT_PAGE_SIZE,
                      cursor: str | None = None) -> ProjectPage:
        tenant_id = self._workspace(principal, workspace_id)
        limit = _page_size(limit)
        after = _decode_cursor(cursor)
        if after is not None:
            if (not isinstance(after, list) or len(after) != 2
                    or not all(isinstance(item, str) for item in after)):
                raise ValueError("Invalid cursor")
            after = (after[0], after[1])
        overview = self._repository.workspace_overview(tenant_id, principal.id)
        if overview is None or not overview["has_grant"]:
            return ProjectPage(workspace_id=tenant_id, items=(), next_cursor=None)
        rows = self._repository.workspace_list_projects(tenant_id, principal.id, limit=limit, after=after)
        items = tuple(
            entry for row in rows
            if (entry := self._entry(row, overview["roles"], overview["permissions"])) is not None
        )
        next_cursor = _encode_cursor([rows[-1]["name"], rows[-1]["id"]]) if len(rows) == limit else None
        return ProjectPage(workspace_id=tenant_id, items=items, next_cursor=next_cursor)

    @staticmethod
    def _entry(row: dict[str, Any], org_roles: Iterable[str], org_permissions: Iterable[str]
               ) -> ProjectEntry | None:
        roles = [*org_roles, *row["project_roles"]]
        granted = effective_permissions(roles, [*org_permissions, *row["project_permissions"]])
        caps = _capabilities(granted)
        published = None
        if row["published_version"] is not None and row["published_version_id"] is not None:
            published = PublishedState(version_number=row["published_version"],
                                       version_id=row["published_version_id"],
                                       published_at=row["published_at"])
        if not caps.view or (published is None and not caps.edit):
            return None
        draft = None
        if caps.edit and row["head_version_id"] is not None:
            draft = DraftState(version_number=row["head_version_number"], version_id=row["head_version_id"],
                               updated_at=row["head_created_at"],
                               has_unpublished_changes=row["head_version_number"] != row["published_version"])
        return ProjectEntry(id=row["id"], name=row["name"], description=row["description"],
                            created_at=row["created_at"], role=_top_role(roles), capabilities=caps,
                            published=published, draft=draft)

    def create_project(self, principal: Principal, workspace_id: str, *, name: str,
                       description: str | None, idempotency_key: str) -> CreatedProject:
        tenant_id = self._workspace(principal, workspace_id)
        validated = _validate_project_create(
            tenant_id, principal.id, name, description, idempotency_key
        )
        name = validated["name"]
        description = validated["description"]
        self._authorization.authorize(principal, Permission.WRITE, self._resource(principal, None))
        project_id = validated["project_id"]
        semantic, presentation, interaction, checksum = blank_project_triple(project_id, name)
        row = self._repository.workspace_create_project(
            tenant_id, principal.id, project_id=project_id, name=name, description=description,
            version_id=f"ver_{uuid.uuid4().hex}", semantic=semantic, presentation=presentation,
            interaction=interaction, checksum=checksum, now=self._now(),
        )
        if not row["created"] and (row["name"], row["description"]) != (name, description):
            raise ProjectConflictError()
        logger.info("workspace_project_created tenant=%s project=%s actor=%s replayed=%s",
                    tenant_id, project_id, principal.id, not row["created"])
        page = self._repository.workspace_list_projects(
            tenant_id, principal.id, limit=1, after=None, project_id=project_id)
        overview = self._repository.workspace_overview(tenant_id, principal.id)
        entry = self._entry(page[0], overview["roles"], overview["permissions"]) if page and overview else None
        if entry is None:
            raise AccessDeniedError()
        return CreatedProject(project=entry, replayed=not row["created"])

    def list_members(self, principal: Principal, workspace_id: str, project_id: str | None = None, *,
                     limit: int = DEFAULT_PAGE_SIZE, cursor: str | None = None) -> MemberPage:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        limit = _page_size(limit)
        after = _decode_cursor(cursor)
        if after is not None and not isinstance(after, str):
            raise ValueError("Invalid cursor")
        rows = self._repository.workspace_list_members(
            principal.tenant_id, scope=scope.value, resource_id=resource_id, limit=limit, after=after)
        items = tuple(Member(principal_id=r["principal_id"], role=r["role"],
                             permissions=tuple(r["permissions"]), granted_at=r["granted_at"],
                             is_self=r["principal_id"] == principal.id) for r in rows)
        next_cursor = _encode_cursor(rows[-1]["principal_id"]) if len(rows) == limit else None
        return MemberPage(workspace_id=principal.tenant_id, project_id=project_id, items=items,
                          next_cursor=next_cursor)

    def set_member_role(self, principal: Principal, workspace_id: str, project_id: str | None, *,
                        member_id: str, role: str, expected_role: str | None) -> MemberChange:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        _validate_membership_change(
            member_id, require_role=True, role=role, expected_role=expected_role
        )
        result = self._repository.workspace_set_member_role(
            principal.tenant_id, scope=scope.value, resource_id=resource_id, principal_id=member_id,
            role=role, expected_role=expected_role, actor_id=principal.id)
        logger.info("workspace_member_role_set tenant=%s scope=%s resource=%s member=%s role=%s "
                    "previous=%s actor=%s", principal.tenant_id, scope.value, resource_id, member_id,
                    role, result["previous_role"], principal.id)
        return MemberChange(principal_id=member_id, scope=scope, resource_id=resource_id,
                            previous_role=result["previous_role"], role=role,
                            retains_workspace_access=True)

    def remove_member(self, principal: Principal, workspace_id: str, project_id: str | None, *,
                      member_id: str, expected_role: str | None) -> MemberChange:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        _validate_membership_change(
            member_id, require_role=False, role=None, expected_role=expected_role
        )
        result = self._repository.workspace_remove_member(
            principal.tenant_id, scope=scope.value, resource_id=resource_id, principal_id=member_id,
            expected_role=expected_role, actor_id=principal.id, now=self._now())
        logger.info("workspace_member_removed tenant=%s scope=%s resource=%s member=%s previous=%s "
                    "actor=%s", principal.tenant_id, scope.value, resource_id, member_id,
                    result["previous_role"], principal.id)
        return MemberChange(principal_id=member_id, scope=scope, resource_id=resource_id,
                            previous_role=result["previous_role"], role=None,
                            retains_workspace_access=bool(result["retains_workspace_access"]))

    def create_invitation(self, principal: Principal, workspace_id: str, project_id: str | None, *,
                          role: str, ttl_hours: int = 72, invitee_principal_id: str | None = None,
                          label: str | None = None) -> IssuedInvitation:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        label = _validate_invitation_create(role, ttl_hours, invitee_principal_id, label)
        now = self._now()
        token = secrets.token_urlsafe(32)
        view = InvitationView(id=f"inv_{uuid.uuid4().hex}", scope=scope, resource_id=resource_id,
                              role=role, label=label, invitee_principal_id=invitee_principal_id,
                              created_by=principal.id, created_at=now,
                              expires_at=now + timedelta(hours=ttl_hours))
        self._repository.workspace_create_invitation(
            principal.tenant_id,
            invitation={"id": view.id, "scope": scope.value, "resource_id": resource_id, "role": role,
                        "token_sha256": hashlib.sha256(token.encode()).hexdigest(),
                        "invitee_principal_id": invitee_principal_id, "label": label,
                        "created_by": principal.id, "created_at": now, "expires_at": view.expires_at},
            max_pending=self._max_pending, now=now)
        accept_url = f"{self._accept_url_base}#invite={token}" if self._accept_url_base else None
        try:
            delivery = self._delivery.deliver(view, accept_url)
        except Exception as exc:
            logger.warning("workspace_invitation_delivery_failed tenant=%s invitation=%s error=%s",
                           principal.tenant_id, view.id, type(exc).__name__)
            delivery = DeliveryOutcome(status="failed")
        logger.info("workspace_invitation_created tenant=%s invitation=%s scope=%s resource=%s role=%s "
                    "actor=%s delivery=%s", principal.tenant_id, view.id, scope.value, resource_id,
                    role, principal.id, delivery.status)
        return IssuedInvitation(invitation=view, token=token, accept_url=accept_url, delivery=delivery)

    def list_invitations(self, principal: Principal, workspace_id: str, project_id: str | None = None,
                         *, limit: int = DEFAULT_PAGE_SIZE) -> tuple[InvitationView, ...]:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        rows = self._repository.workspace_list_invitations(
            principal.tenant_id, scope=scope.value, resource_id=resource_id, now=self._now(),
            limit=_page_size(limit))
        return tuple(InvitationView(id=r["id"], scope=MembershipScope(r["scope"]),
                                    resource_id=r["resource_id"], role=r["role"], label=r["label"],
                                    invitee_principal_id=r["invitee_principal_id"],
                                    created_by=r["created_by"], created_at=r["created_at"],
                                    expires_at=r["expires_at"]) for r in rows)

    def revoke_invitation(self, principal: Principal, workspace_id: str, project_id: str | None, *,
                          invitation_id: str) -> None:
        scope, resource_id = self._manage_target(principal, workspace_id, project_id)
        _validate_invitation_id(invitation_id)
        self._repository.workspace_revoke_invitation(
            principal.tenant_id, scope=scope.value, resource_id=resource_id,
            invitation_id=invitation_id, actor_id=principal.id, now=self._now())
        logger.info("workspace_invitation_revoked tenant=%s invitation=%s actor=%s",
                    principal.tenant_id, invitation_id, principal.id)

    def accept_invitation(self, principal: Principal, token: str) -> AcceptedInvitation:
        token_sha256 = _validate_invitation_token(token)
        result = self._repository.workspace_accept_invitation(
            principal.tenant_id, token_sha256=token_sha256,
            principal_id=principal.id, now=self._now())
        scope = MembershipScope(result["scope"])
        logger.info("workspace_invitation_accepted tenant=%s scope=%s resource=%s principal=%s role=%s",
                    principal.tenant_id, scope.value, result["resource_id"], principal.id, result["role"])
        return AcceptedInvitation(
            workspace_id=principal.tenant_id, scope=scope,
            project_id=result["resource_id"] if scope is MembershipScope.PROJECT else None,
            role=result["role"])
