from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Final, Literal, cast

from apps.dataviz_service.contracts import SanitizedServiceError

BookmarkVisibility = Literal["private", "shared", "version"]

VALID_VISIBILITIES: frozenset[str] = frozenset({"private", "shared", "version"})
DEFAULT_BOOKMARK_LIMIT = 100
MAX_BOOKMARK_LIMIT = 100
MAX_BOOKMARKS_PER_USER_VERSION = 100
MAX_SHARED_RECIPIENTS = 50
MAX_BOOKMARK_BODY_BYTES = 32_768
MAX_BOOKMARK_STATE_BYTES = 24_576
MAX_BOOKMARK_STATE_ENTRIES = 64
MAX_ANALYSIS_TREE_NODES = 128


class _UnsetType:
    pass


UNSET: Final = _UnsetType()


class BookmarkValidationError(SanitizedServiceError):

    def __init__(self, message: str = "Invalid bookmark request.") -> None:
        super().__init__(message, status_code=400, error_code="INVALID_BOOKMARK_REQUEST")


class BookmarkLimitError(SanitizedServiceError):

    def __init__(self, message: str = "Bookmark limit exceeded for this version.") -> None:
        super().__init__(message, status_code=409, error_code="BOOKMARK_LIMIT_EXCEEDED")


def has_disallowed_control_chars(
    value: str, *, allow_whitespace_controls: bool = False
) -> bool:
    for ch in value:
        code = ord(ch)
        if code == 0 or code == 127 or 0x80 <= code <= 0x9F or 0xD800 <= code <= 0xDFFF:
            return True
        if code < 32 and (not allow_whitespace_controls or ch not in ("\t", "\n", "\r")):
            return True
    return False


def clean_identifier(value: object, *, field: str, max_len: int = 200) -> str:
    if (
        not isinstance(value, str)
        or not value
        or value != value.strip()
        or len(value) > max_len
        or has_disallowed_control_chars(value)
    ):
        raise BookmarkValidationError(f"Invalid {field}.")
    return value


def validate_bookmark_limit(limit: object) -> int:
    if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= MAX_BOOKMARK_LIMIT:
        raise BookmarkValidationError("Invalid limit.")
    return limit


def validate_visibility_and_recipients(
    visibility: object,
    shared_with: Sequence[str],
    owner_principal_id: str,
) -> tuple[BookmarkVisibility, tuple[str, ...]]:
    if not isinstance(visibility, str) or visibility not in VALID_VISIBILITIES:
        raise BookmarkValidationError("Invalid bookmark visibility.")
    if not isinstance(shared_with, Sequence) or isinstance(shared_with, (str, bytes)):
        raise BookmarkValidationError("shared_with must be a list of principal IDs.")
    if len(shared_with) > MAX_SHARED_RECIPIENTS:
        raise BookmarkValidationError("Shared bookmarks require between 1 and 50 recipients.")
    if visibility != "shared" and len(shared_with) > 0:
        raise BookmarkValidationError("Recipients are only allowed when visibility is 'shared'.")
    cleaned: list[str] = []
    seen: set[str] = set()
    for raw_recipient in shared_with:
        recipient = clean_identifier(raw_recipient, field="shared_with recipient")
        if recipient == owner_principal_id or recipient in seen:
            continue
        seen.add(recipient)
        cleaned.append(recipient)
    if visibility == "shared" and not 1 <= len(cleaned) <= MAX_SHARED_RECIPIENTS:
        raise BookmarkValidationError("Shared bookmarks require between 1 and 50 recipients.")
    return cast(BookmarkVisibility, visibility), tuple(cleaned)


@dataclass(frozen=True)
class BookmarkRecord:
    id: str
    tenant_id: str
    project_id: str
    version_id: str
    owner_principal_id: str
    name: str
    description: str | None
    visibility: BookmarkVisibility
    shared_with: tuple[str, ...]
    state: dict[str, Any]
    created_at: datetime
    updated_at: datetime


@dataclass(frozen=True)
class BookmarkView:
    id: str
    version_id: str
    project_id: str
    owner_principal_id: str
    is_owner: bool
    name: str
    description: str | None
    visibility: BookmarkVisibility
    shared_with: tuple[str, ...]
    state: dict[str, Any]
    created_at: datetime
    updated_at: datetime
