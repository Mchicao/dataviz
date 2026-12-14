from __future__ import annotations

import copy
import threading
from collections.abc import Mapping, Sequence
from datetime import UTC, datetime
from typing import Any, Protocol, runtime_checkable

from apps.dataviz_service.bookmarks.models import (
    MAX_BOOKMARKS_PER_USER_VERSION,
    UNSET,
    BookmarkLimitError,
    BookmarkRecord,
    BookmarkValidationError,
    BookmarkVisibility,
    _UnsetType,
    validate_bookmark_limit,
    validate_visibility_and_recipients,
)
from apps.dataviz_service.contracts import AccessDeniedError


def _as_utc(value: datetime) -> datetime:
    return value if value.tzinfo else value.replace(tzinfo=UTC)


@runtime_checkable
class BookmarkRepository(Protocol):

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool: ...

    def bookmark_version_project_id(self, tenant_id: str, version_id: str) -> str | None: ...

    def bookmark_list(
        self,
        tenant_id: str,
        version_id: str,
        principal_id: str,
        *,
        include_shared: bool,
        limit: int,
    ) -> list[BookmarkRecord]: ...

    def bookmark_get(
        self,
        tenant_id: str,
        version_id: str,
        bookmark_id: str,
        principal_id: str,
    ) -> BookmarkRecord | None: ...

    def bookmark_create(
        self,
        tenant_id: str,
        *,
        bookmark_id: str,
        version_id: str,
        owner_principal_id: str,
        name: str,
        description: str | None,
        visibility: BookmarkVisibility,
        shared_with: Sequence[str],
        state: Mapping[str, Any],
        now: datetime,
        project_id: str | None = None,
        max_per_owner: int = MAX_BOOKMARKS_PER_USER_VERSION,
    ) -> BookmarkRecord: ...

    def bookmark_update(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
        name: str | _UnsetType = UNSET,
        description: str | None | _UnsetType = UNSET,
        visibility: BookmarkVisibility | _UnsetType = UNSET,
        shared_with: Sequence[str] | _UnsetType = UNSET,
        state: Mapping[str, Any] | _UnsetType = UNSET,
        now: datetime,
    ) -> BookmarkRecord | None: ...

    def bookmark_delete(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
    ) -> bool: ...


class InMemoryBookmarkRepository:

    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._records: dict[tuple[str, str], BookmarkRecord] = {}
        self._versions: dict[tuple[str, str], str] = {}
        self._readable: set[tuple[str, str, str]] = set()
        self._suspended_tenants: set[str] = set()

    def register_version(self, tenant_id: str, project_id: str, version_id: str) -> None:
        with self._lock:
            self._versions[(tenant_id, version_id)] = project_id

    def grant_version_read(self, tenant_id: str, principal_id: str, version_id: str) -> None:
        with self._lock:
            self._readable.add((tenant_id, principal_id, version_id))

    def revoke_version_read(self, tenant_id: str, principal_id: str, version_id: str) -> None:
        with self._lock:
            self._readable.discard((tenant_id, principal_id, version_id))

    def suspend_tenant(self, tenant_id: str) -> None:
        with self._lock:
            self._suspended_tenants.add(tenant_id)

    def activate_tenant(self, tenant_id: str) -> None:
        with self._lock:
            self._suspended_tenants.discard(tenant_id)

    def _readable_project_id_locked(
        self, tenant_id: str, principal_id: str, version_id: str
    ) -> str | None:
        if tenant_id in self._suspended_tenants:
            return None
        if (tenant_id, principal_id, version_id) not in self._readable:
            return None
        return self._versions.get((tenant_id, version_id))

    def _require_readable_recipients_locked(
        self, tenant_id: str, version_id: str, recipients: Sequence[str]
    ) -> None:
        for recipient in recipients:
            if self._readable_project_id_locked(tenant_id, recipient, version_id) is None:
                raise BookmarkValidationError("Invalid shared_with recipient.")

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        with self._lock:
            return self._readable_project_id_locked(tenant_id, principal_id, version_id) is not None

    def bookmark_version_project_id(self, tenant_id: str, version_id: str) -> str | None:
        with self._lock:
            if tenant_id in self._suspended_tenants:
                return None
            return self._versions.get((tenant_id, version_id))

    def bookmark_list(
        self,
        tenant_id: str,
        version_id: str,
        principal_id: str,
        *,
        include_shared: bool,
        limit: int,
    ) -> list[BookmarkRecord]:
        clean_limit = validate_bookmark_limit(limit)
        with self._lock:
            project_id = self._readable_project_id_locked(tenant_id, principal_id, version_id)
            if project_id is None:
                raise AccessDeniedError()
            matches = [
                copy.deepcopy(record)
                for record in self._records.values()
                if record.tenant_id == tenant_id
                and record.project_id == project_id
                and record.version_id == version_id
                and (
                    record.owner_principal_id == principal_id
                    or (
                        include_shared
                        and (
                            record.visibility == "version"
                            or (record.visibility == "shared" and principal_id in record.shared_with)
                        )
                    )
                )
            ]
        matches.sort(key=lambda item: (item.updated_at, item.id), reverse=True)
        return matches[:clean_limit]

    def bookmark_get(
        self,
        tenant_id: str,
        version_id: str,
        bookmark_id: str,
        principal_id: str,
    ) -> BookmarkRecord | None:
        with self._lock:
            project_id = self._readable_project_id_locked(tenant_id, principal_id, version_id)
            if project_id is None:
                raise AccessDeniedError()
            record = self._records.get((tenant_id, bookmark_id))
            if (
                record is None
                or record.project_id != project_id
                or record.version_id != version_id
            ):
                return None
            if not (
                record.owner_principal_id == principal_id
                or record.visibility == "version"
                or (record.visibility == "shared" and principal_id in record.shared_with)
            ):
                return None
            return copy.deepcopy(record)

    def bookmark_create(
        self,
        tenant_id: str,
        *,
        bookmark_id: str,
        version_id: str,
        owner_principal_id: str,
        name: str,
        description: str | None,
        visibility: BookmarkVisibility,
        shared_with: Sequence[str],
        state: Mapping[str, Any],
        now: datetime,
        project_id: str | None = None,
        max_per_owner: int = MAX_BOOKMARKS_PER_USER_VERSION,
    ) -> BookmarkRecord:
        if isinstance(max_per_owner, bool) or not isinstance(max_per_owner, int) or max_per_owner < 1:
            raise BookmarkLimitError()
        clean_visibility, clean_recipients = validate_visibility_and_recipients(
            visibility, shared_with, owner_principal_id
        )
        timestamp = _as_utc(now)
        with self._lock:
            resolved_project_id = self._readable_project_id_locked(
                tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None or (
                project_id is not None and project_id != resolved_project_id
            ):
                raise AccessDeniedError()
            if clean_visibility == "shared":
                self._require_readable_recipients_locked(tenant_id, version_id, clean_recipients)
            if (tenant_id, bookmark_id) in self._records:
                raise BookmarkValidationError("Duplicate bookmark identifier.")
            existing_count = sum(
                1
                for record in self._records.values()
                if record.tenant_id == tenant_id
                and record.project_id == resolved_project_id
                and record.version_id == version_id
                and record.owner_principal_id == owner_principal_id
            )
            if existing_count >= max_per_owner:
                raise BookmarkLimitError()
            record = BookmarkRecord(
                id=bookmark_id,
                tenant_id=tenant_id,
                project_id=resolved_project_id,
                version_id=version_id,
                owner_principal_id=owner_principal_id,
                name=name,
                description=description,
                visibility=clean_visibility,
                shared_with=clean_recipients,
                state=copy.deepcopy(dict(state)),
                created_at=timestamp,
                updated_at=timestamp,
            )
            self._records[(tenant_id, bookmark_id)] = record
            return copy.deepcopy(record)

    def bookmark_update(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
        name: str | _UnsetType = UNSET,
        description: str | None | _UnsetType = UNSET,
        visibility: BookmarkVisibility | _UnsetType = UNSET,
        shared_with: Sequence[str] | _UnsetType = UNSET,
        state: Mapping[str, Any] | _UnsetType = UNSET,
        now: datetime,
    ) -> BookmarkRecord | None:
        timestamp = _as_utc(now)
        with self._lock:
            resolved_project_id = self._readable_project_id_locked(
                tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None:
                raise AccessDeniedError()
            existing = self._records.get((tenant_id, bookmark_id))
            if (
                existing is None
                or existing.project_id != resolved_project_id
                or existing.version_id != version_id
                or existing.owner_principal_id != owner_principal_id
            ):
                return None
            next_name = existing.name if isinstance(name, _UnsetType) else name
            next_description = (
                existing.description if isinstance(description, _UnsetType) else description
            )
            next_state = (
                existing.state if isinstance(state, _UnsetType) else copy.deepcopy(dict(state))
            )
            visibility_changed = not isinstance(visibility, _UnsetType)
            shared_changed = not isinstance(shared_with, _UnsetType)
            next_visibility_raw = visibility if visibility_changed else existing.visibility
            if shared_changed:
                next_shared_raw: Sequence[str] = shared_with
            elif visibility_changed and visibility != "shared":
                next_shared_raw = ()
            else:
                next_shared_raw = existing.shared_with
            next_visibility, next_recipients = validate_visibility_and_recipients(
                next_visibility_raw, next_shared_raw, owner_principal_id
            )
            if (visibility_changed or shared_changed) and next_visibility == "shared":
                self._require_readable_recipients_locked(tenant_id, version_id, next_recipients)
            effective_now = max(timestamp, _as_utc(existing.created_at), _as_utc(existing.updated_at))
            updated = BookmarkRecord(
                id=existing.id,
                tenant_id=existing.tenant_id,
                project_id=existing.project_id,
                version_id=existing.version_id,
                owner_principal_id=existing.owner_principal_id,
                name=next_name,
                description=next_description,
                visibility=next_visibility,
                shared_with=next_recipients,
                state=next_state,
                created_at=existing.created_at,
                updated_at=effective_now,
            )
            self._records[(tenant_id, bookmark_id)] = updated
            return copy.deepcopy(updated)

    def bookmark_delete(
        self,
        tenant_id: str,
        *,
        version_id: str,
        bookmark_id: str,
        owner_principal_id: str,
    ) -> bool:
        with self._lock:
            resolved_project_id = self._readable_project_id_locked(
                tenant_id, owner_principal_id, version_id
            )
            if resolved_project_id is None:
                raise AccessDeniedError()
            existing = self._records.get((tenant_id, bookmark_id))
            if (
                existing is None
                or existing.project_id != resolved_project_id
                or existing.version_id != version_id
                or existing.owner_principal_id != owner_principal_id
            ):
                return False
            del self._records[(tenant_id, bookmark_id)]
            return True
