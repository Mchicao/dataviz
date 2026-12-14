
from __future__ import annotations

import logging
from collections.abc import Callable
from datetime import datetime, timedelta
from typing import Protocol, runtime_checkable

from pydantic import BaseModel, ConfigDict, Field

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security.authorization import ResourceScope

logger = logging.getLogger("dataviz_service.storage.credentials")

_DEFAULT_MAX_TTL_SECONDS = 3600
_MICROSECOND = timedelta(microseconds=1)
_REDACTED_FORMAT = "EphemeralCredentials(access_key_id={access_key_id}, expires_at={expires_at}, **redacted**)"


class CredentialResolverError(SanitizedServiceError):

    def __init__(self, message: str = "Credential resolution failed.") -> None:
        super().__init__(message, status_code=503, error_code="CREDENTIAL_RESOLVE_FAILED")


class EphemeralCredentials(BaseModel):

    model_config = ConfigDict(frozen=True)

    access_key_id: str = Field(..., description="Short-lived public access key id")
    secret_access_key: str = Field(
        ..., repr=False, description="Short-lived secret; redacted from repr"
    )
    session_token: str | None = Field(
        default=None, repr=False, description="Short-lived session token; redacted from repr"
    )
    expires_at: datetime = Field(..., description="Absolute expiry of the credentials")

    def __repr__(self) -> str:
        try:
            template = runtime_bridge.text("credential_repr", lambda: _REDACTED_FORMAT)
        except runtime_bridge.RustServiceRuntimeError:
            template = _REDACTED_FORMAT
        if template != _REDACTED_FORMAT:
            template = _REDACTED_FORMAT
        return template.format(
            access_key_id=repr(self.access_key_id), expires_at=repr(self.expires_at),
        )

    def __str__(self) -> str:
        return self.__repr__()


@runtime_checkable
class CredentialResolver(Protocol):

    def resolve(
        self,
        *,
        tenant_id: str,
        scope: ResourceScope,
        ttl_seconds: int,
    ) -> EphemeralCredentials:
        ...


class StaticCredentialResolver:

    def __init__(
        self,
        credentials: EphemeralCredentials,
        *,
        max_ttl_seconds: int = _DEFAULT_MAX_TTL_SECONDS,
        clock: Callable[[], datetime] = datetime.utcnow,
    ) -> None:
        if max_ttl_seconds <= 0:
            raise ValueError("max_ttl_seconds must be positive")
        self._creds = credentials
        self._max_ttl = timedelta(seconds=max_ttl_seconds)
        self._clock = clock

    def resolve(
        self,
        *,
        tenant_id: str,
        scope: ResourceScope,
        ttl_seconds: int,
    ) -> EphemeralCredentials:
        if not isinstance(tenant_id, str) or not runtime_bridge.text(
            "read_tenant", tenant_id.strip, tenant=tenant_id,
        ):
            raise CredentialResolverError("tenant_id must not be empty")
        if ttl_seconds <= 0:
            raise CredentialResolverError("ttl_seconds must be positive")
        now = self._clock()
        requested = timedelta(seconds=ttl_seconds)
        clamped = runtime_bridge.dispatch(
            "credential_ttl", lambda: {
                "requested_us": min(requested // _MICROSECOND, (1 << 63) - 1),
                "maximum_us": min(self._max_ttl // _MICROSECOND, (1 << 63) - 1),
            }, lambda: min(requested, self._max_ttl),
            lambda value: timedelta(microseconds=runtime_bridge.result_as(value, int)),
        )
        source_expiry = self._creds.expires_at
        deadline = now + clamped

        def python() -> str:
            if min(source_expiry, deadline) <= now:
                return "expired"
            return "deadline" if deadline < source_expiry else "source"

        expiry = runtime_bridge.dispatch(
            "credential_expiry", lambda: {
                "source_to_now_us": (source_expiry - now) // _MICROSECOND,
                "deadline_to_now_us": (deadline - now) // _MICROSECOND,
                "source_to_deadline_us": (source_expiry - deadline) // _MICROSECOND,
            }, python, lambda value: runtime_bridge.result_as(value, str),
        )
        if expiry not in {"source", "deadline"}:
            raise CredentialResolverError("Source ephemeral credentials have expired.")
        expires_at = source_expiry if expiry == "source" else deadline
        resolved = self._creds.model_copy(update={"expires_at": expires_at})
        logger.info(
            "Resolved ephemeral credentials: tenant=%s scope=%s expires=%s",
            tenant_id,
            scope.value,
            expires_at.isoformat(),
        )
        return resolved
