
from __future__ import annotations

import base64
import binascii
import json
import re
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from typing import Any, Protocol, cast

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.governance.publication import PublicationConflictError
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    Permission,
    ResourceRef,
)
from apps.dataviz_service.security.identity import Principal

HISTORY_SCHEMA_VERSION = "1.0"
DEFAULT_HISTORY_LIMIT = 50
MAX_HISTORY_LIMIT = 100
MAX_HISTORY_CURSOR_LENGTH = 4096
MAX_VERSION_NUMBER = 2_147_483_647
VERSION_METADATA_FIELDS = (
    "id", "version_number", "checksum", "parent_version_id", "created_by", "message", "created_at",
)


class AuthoringReadError(SanitizedServiceError):
    pass


def _py_identifier(value: str) -> str:
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        raise ValueError("A nonempty identifier is required")
    return value.strip()


def _identifier(value: str) -> str:
    return rust_domain_core.dispatch(
        "authoring_identifier",
        lambda: {"value": value if isinstance(value, str) else None},
        lambda: _py_identifier(value),
        rust_domain_core.text_result,
    )


def _py_validate_history_limit(limit: int) -> int:
    if type(limit) is not int or not 1 <= limit <= MAX_HISTORY_LIMIT:
        raise ValueError("limit must be an integer between 1 and 100")
    return limit


def validate_history_limit(limit: int) -> int:
    return rust_domain_core.dispatch(
        "authoring_validate_history_limit",
        lambda: {
            "is_exact_int": type(limit) is int,
            "limit": limit if type(limit) is int else None,
        },
        lambda: _py_validate_history_limit(limit),
        rust_domain_core.int_result,
    )


@dataclass(frozen=True)
class HistoryCursor:

    tenant_id: str
    project_id: str
    anchor_id: str
    anchor_number: int
    before_number: int

    def __post_init__(self) -> None:
        for value in (self.tenant_id, self.project_id, self.anchor_id):
            if _identifier(value) != value:
                raise ValueError("Invalid cursor identity")
        for number in (self.anchor_number, self.before_number):
            if type(number) is not int or not 1 <= number <= MAX_VERSION_NUMBER:
                raise ValueError("Invalid cursor version number")
        if self.before_number > self.anchor_number:
            raise ValueError("Invalid cursor range")

    def _py_encode(self) -> str:
        raw = json.dumps(asdict(self), ensure_ascii=True, separators=(",", ":")).encode("ascii")
        result = "v1." + base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")
        if len(result) > MAX_HISTORY_CURSOR_LENGTH:
            raise ValueError("History cursor exceeds the supported identity size")
        return result

    def encode(self) -> str:
        return rust_domain_core.dispatch(
            "authoring_encode_cursor",
            lambda: {
                "tenant_id": self.tenant_id,
                "project_id": self.project_id,
                "anchor_id": self.anchor_id,
                "anchor_number": self.anchor_number,
                "before_number": self.before_number,
            },
            self._py_encode,
            rust_domain_core.text_result,
        )

    @classmethod
    def _py_decode(cls, value: str, tenant_id: str, project_id: str) -> HistoryCursor:
        if (not isinstance(value, str) or len(value) > MAX_HISTORY_CURSOR_LENGTH
                or re.fullmatch(r"v1\.[A-Za-z0-9_-]+", value) is None):
            raise ValueError("Invalid history cursor")
        encoded = value[3:]
        try:
            raw = base64.b64decode(encoded + "=" * (-len(encoded) % 4), altchars=b"-_", validate=True)
            def unique_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
                result = dict(pairs)
                if len(result) != len(pairs):
                    raise ValueError("Duplicate cursor fields")
                return result
            payload = json.loads(raw, object_pairs_hook=unique_pairs)
            if not isinstance(payload, dict) or set(payload) != set(cls.__dataclass_fields__):
                raise ValueError("Invalid cursor fields")
            cursor = cls(**payload)
            if base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=") != encoded:
                raise ValueError("Invalid cursor encoding")
        except (binascii.Error, UnicodeError, TypeError, ValueError, RecursionError) as exc:
            raise ValueError("Invalid history cursor") from exc
        if cursor.tenant_id != tenant_id or cursor.project_id != project_id:
            raise ValueError("History cursor scope does not match the request")
        return cursor

    @classmethod
    def decode(cls, value: str, tenant_id: str, project_id: str) -> HistoryCursor:
        return rust_domain_core.dispatch(
            "authoring_decode_cursor",
            lambda: {
                "value": value if isinstance(value, str) else None,
                "tenant_id": tenant_id,
                "project_id": project_id,
            },
            lambda: cls._py_decode(value, tenant_id, project_id),
            lambda result: cls(**rust_domain_core.mapping_result(result)),
        )


class AuthoringReadStore(Protocol):
    def consume_api_request(self, tenant_id: str) -> None: ...

    def get_authoring_history_context(
        self, tenant_id: str, project_id: str, *, anchor_id: str | None = None,
        anchor_number: int | None = None,
    ) -> dict[str, Any]: ...

    def list_authoring_version_metadata(
        self, tenant_id: str, project_id: str, *, anchor_number: int,
        before_number: int | None, limit: int,
    ) -> list[dict[str, Any]]: ...

    def get_authoring_version_detail(
        self, tenant_id: str, project_id: str, version_id: str,
    ) -> dict[str, Any]: ...


class AuthoringReadService:
    def __init__(self, *, store: object, authorization: AuthorizationService) -> None:
        self._store = cast(AuthoringReadStore, store)
        self._authorization = authorization

    def authorize_delivery(
        self, principal: Principal, project_id: str, version_id: str | None = None,
    ) -> None:
        expires = principal.expires_at
        if expires.tzinfo is None or expires.utcoffset() is None:
            expires = expires.replace(tzinfo=UTC)
        if expires <= datetime.now(UTC):
            raise AccessDeniedError("Authentication has expired.")
        if not principal.scopes.intersection({Scope.READ, Scope.ADMIN}):
            raise AccessDeniedError()
        self._authorization.authorize(principal, Permission.READ, ResourceRef(
            tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
            project_id=_identifier(project_id),
            version_id=None if version_id is None else _identifier(version_id),
        ))
        if expires <= datetime.now(UTC):
            raise AccessDeniedError("Authentication has expired.")

    def _start(self, principal: Principal, project_id: str, version_id: str | None = None) -> None:
        self.authorize_delivery(principal, project_id, version_id)
        self._store.consume_api_request(principal.tenant_id)

    def _require_capabilities(self, *names: str) -> None:
        if not all(callable(getattr(self._store, name, None)) for name in names):
            raise AuthoringReadError(
                "Bounded authoring reads are not supported by this store.",
                status_code=503, error_code="AUTHORING_READ_UNAVAILABLE",
            )

    @staticmethod
    def resize_page(page: dict[str, Any], tenant_id: str, count: int) -> dict[str, Any]:
        rows = page["versions"][:count]
        more = page["has_more"] or count < len(page["versions"])
        anchor = page["anchor"]
        cursor = None
        if more and rows:
            cursor = HistoryCursor(tenant_id, page["project_id"], anchor["id"],
                                   anchor["version_number"], rows[-1]["version_number"]).encode()
        return {**page, "versions": rows, "has_more": more, "next_cursor": cursor}

    def list_versions_page(
        self, principal: Principal, project_id: str, *, limit: int = DEFAULT_HISTORY_LIMIT,
        cursor: str | None = None,
    ) -> dict[str, Any]:
        project_id = _identifier(project_id)
        validate_history_limit(limit)
        selector = None if cursor is None else HistoryCursor.decode(cursor, principal.tenant_id, project_id)
        self._start(principal, project_id)
        self._require_capabilities("get_authoring_history_context", "list_authoring_version_metadata")
        context = self._store.get_authoring_history_context(
            principal.tenant_id, project_id,
            anchor_id=selector.anchor_id if selector else None,
            anchor_number=selector.anchor_number if selector else None,
        )
        anchor = context["anchor"]
        rows = [] if anchor is None else self._store.list_authoring_version_metadata(
            principal.tenant_id, project_id, anchor_number=anchor["version_number"],
            before_number=selector.before_number if selector else None, limit=limit,
        )
        page: dict[str, Any] = dict(
            schema_version=HISTORY_SCHEMA_VERSION, project_id=project_id,
            **context, versions=rows[:limit], has_more=len(rows) > limit, next_cursor=None,
        )
        page = self.resize_page(page, principal.tenant_id, len(page["versions"]))
        self.authorize_delivery(principal, project_id)
        return page

    def get_authoring_version(
        self, principal: Principal, project_id: str, version_id: str,
    ) -> dict[str, Any]:
        project_id, version_id = _identifier(project_id), _identifier(version_id)
        self._start(principal, project_id, version_id)
        self._require_capabilities("get_authoring_version_detail")
        try:
            version = self._store.get_authoring_version_detail(principal.tenant_id, project_id, version_id)
        except (PublicationConflictError, IdempotencyConflictError) as exc:
            raise AuthoringReadError(
                "The requested version has no valid canonical snapshot.",
                status_code=409, error_code="AUTHORING_VERSION_INVALID",
            ) from exc
        result = dict(schema_version=HISTORY_SCHEMA_VERSION, project_id=project_id, version=version)
        self.authorize_delivery(principal, project_id, version_id)
        return result
