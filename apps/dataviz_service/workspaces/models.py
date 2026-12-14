
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from enum import StrEnum

from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security.authorization import Role

ROLE_RANK: dict[str, int] = {Role.VIEWER.value: 1, Role.EDITOR.value: 2, Role.OWNER.value: 3}

INVITABLE_ROLES: frozenset[str] = frozenset({Role.VIEWER.value, Role.EDITOR.value})

MAX_PAGE_SIZE = 100
DEFAULT_PAGE_SIZE = 50
MAX_PENDING_INVITATIONS = 50
MAX_INVITATION_TTL_HOURS = 168


class MembershipScope(StrEnum):

    ORGANIZATION = "organization"
    PROJECT = "project"


class WorkspaceNotFoundError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__("Workspace not found.", status_code=404, error_code="WORKSPACE_NOT_FOUND")


class MemberNotFoundError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__("Member not found.", status_code=404, error_code="MEMBER_NOT_FOUND")


class MembershipConflictError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "Membership changed since it was read; reload and retry.",
            status_code=409,
            error_code="MEMBERSHIP_CONFLICT",
        )


class LastOwnerError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "The workspace must keep at least one owner.",
            status_code=409,
            error_code="LAST_OWNER",
        )


class InvitationInvalidError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__("Invitation is not valid.", status_code=404, error_code="INVITATION_INVALID")


class InvitationExpiredError(SanitizedServiceError):
    def __init__(self) -> None:
        super().__init__("Invitation has expired.", status_code=410, error_code="INVITATION_EXPIRED")


class InvitationUsedError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "Invitation is no longer valid.", status_code=410, error_code="INVITATION_USED"
        )


class InvitationLimitError(SanitizedServiceError):
    def __init__(self) -> None:
        super().__init__(
            "Too many pending invitations; revoke unused ones first.",
            status_code=409,
            error_code="INVITATION_LIMIT",
        )


class ProjectConflictError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "Idempotency key already used for a different project.",
            status_code=409,
            error_code="PROJECT_IDEMPOTENCY_CONFLICT",
        )


@dataclass(frozen=True)
class Capabilities:
    view: bool
    edit: bool
    request_publish: bool
    publish: bool
    manage: bool


@dataclass(frozen=True)
class WorkspaceView:
    id: str
    name: str
    role: str | None
    capabilities: Capabilities
    can_create_project: bool


@dataclass(frozen=True)
class PublishedState:
    version_number: int
    version_id: str
    published_at: datetime | None


@dataclass(frozen=True)
class DraftState:

    version_number: int
    version_id: str
    updated_at: datetime
    has_unpublished_changes: bool


@dataclass(frozen=True)
class ProjectEntry:
    id: str
    name: str
    description: str | None
    created_at: datetime
    role: str | None
    capabilities: Capabilities
    published: PublishedState | None
    draft: DraftState | None


@dataclass(frozen=True)
class ProjectPage:
    workspace_id: str
    items: tuple[ProjectEntry, ...]
    next_cursor: str | None


@dataclass(frozen=True)
class CreatedProject:
    project: ProjectEntry
    replayed: bool


@dataclass(frozen=True)
class Member:
    principal_id: str
    role: str | None
    permissions: tuple[str, ...]
    granted_at: datetime | None
    is_self: bool


@dataclass(frozen=True)
class MemberPage:
    workspace_id: str
    project_id: str | None
    items: tuple[Member, ...]
    next_cursor: str | None


@dataclass(frozen=True)
class MemberChange:
    principal_id: str
    scope: MembershipScope
    resource_id: str
    previous_role: str | None
    role: str | None
    retains_workspace_access: bool


@dataclass(frozen=True)
class InvitationView:

    id: str
    scope: MembershipScope
    resource_id: str
    role: str
    label: str | None
    invitee_principal_id: str | None
    created_by: str
    created_at: datetime
    expires_at: datetime


@dataclass(frozen=True)
class DeliveryOutcome:

    status: str


@dataclass(frozen=True)
class IssuedInvitation:

    invitation: InvitationView
    token: str
    accept_url: str | None
    delivery: DeliveryOutcome


@dataclass(frozen=True)
class AcceptedInvitation:
    workspace_id: str
    scope: MembershipScope
    project_id: str | None
    role: str
