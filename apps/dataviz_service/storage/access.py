from __future__ import annotations

import base64
import hashlib
import hmac
import logging
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, Field

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import SanitizedServiceError

logger = logging.getLogger("dataviz_service.storage.access")

_DEFAULT_MAX_TTL_SECONDS = 3600


def _aware_expiry(value: datetime) -> datetime:
    return value.replace(tzinfo=UTC) if value.utcoffset() is None else value


class AccessMethod(StrEnum):

    READ = "read"
    WRITE = "write"


class SignedAccessError(SanitizedServiceError):

    def __init__(self, message: str = "Signed access grant is invalid or expired.") -> None:
        super().__init__(message, status_code=403, error_code="SIGNED_ACCESS_INVALID")


class SignedAccess(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str = Field(..., description="Tenant the grant is bound to")
    object_key: str = Field(..., description="Object the grant addresses")
    method: AccessMethod = Field(..., description="Operation the grant permits")
    expires_at: datetime = Field(..., description="Absolute expiry of the grant")
    token: str = Field(..., description="Opaque HMAC-signed grant token (no secret embedded)")


class SignedAccessIssuer:

    def __init__(
        self,
        *,
        signing_key: bytes,
        clock: Callable[[], datetime] = lambda: datetime.now(UTC),
        max_ttl_seconds: int = _DEFAULT_MAX_TTL_SECONDS,
    ) -> None:
        if not isinstance(signing_key, (bytes, bytearray)) or len(signing_key) < 16:
            raise ValueError("signing_key must be bytes of at least 16 bytes")
        if max_ttl_seconds <= 0:
            raise ValueError("max_ttl_seconds must be positive")
        self._key = bytes(signing_key)
        self._clock = clock
        self._max_ttl = timedelta(seconds=max_ttl_seconds)

    def issue(
        self,
        *,
        tenant_id: str,
        object_key: str,
        method: AccessMethod,
        expires_at: datetime,
    ) -> SignedAccess:
        now = _aware_expiry(self._clock())
        expiry = _aware_expiry(expires_at)
        if expiry <= now:
            raise SignedAccessError("Signed access expiry must be in the future.")
        if expiry - now > self._max_ttl:
            raise SignedAccessError(
                f"Signed access ttl exceeds maximum of {int(self._max_ttl.total_seconds())}s."
            )
        token = self._sign(tenant_id, object_key, method, expires_at)
        logger.info(
            "Issued signed access: tenant=%s method=%s object=%s expires=%s",
            tenant_id,
            method.value,
            object_key,
            expires_at.isoformat(),
        )
        return SignedAccess(
            tenant_id=tenant_id,
            object_key=object_key,
            method=method,
            expires_at=expires_at,
            token=token,
        )

    def _py_verify_token(self, access: SignedAccess) -> None:
        expected = self._py_sign(
            access.tenant_id, access.object_key, access.method, access.expires_at
        )
        if not hmac.compare_digest(expected, access.token):
            raise SignedAccessError("Signed access token signature mismatch.")

    def verify(self, access: SignedAccess) -> None:
        now = _aware_expiry(self._clock())
        if _aware_expiry(access.expires_at) <= now:
            raise SignedAccessError("Signed access grant has expired.")
        rust_domain_core.dispatch(
            "storage_access_verify",
            lambda: {
                "key_hex": self._key.hex(),
                "tenant_id": access.tenant_id,
                "object_key": access.object_key,
                "method": access.method.value,
                "expires_at_iso": access.expires_at.isoformat(),
                "token": access.token,
            },
            lambda: self._py_verify_token(access),
            rust_domain_core.none_result,
        )
        logger.info(
            "Verified signed access: tenant=%s method=%s object=%s",
            access.tenant_id,
            access.method.value,
            access.object_key,
        )

    def _py_sign(
        self,
        tenant_id: str,
        object_key: str,
        method: AccessMethod,
        expires_at: datetime,
    ) -> str:
        payload = "\n".join([tenant_id, object_key, method.value, expires_at.isoformat()]).encode(
            "utf-8"
        )
        payload_b64 = base64.urlsafe_b64encode(payload).decode("ascii")
        tag = hmac.new(self._key, payload_b64.encode("ascii"), hashlib.sha256).hexdigest()
        return f"{payload_b64}.{tag}"

    def _sign(
        self,
        tenant_id: str,
        object_key: str,
        method: AccessMethod,
        expires_at: datetime,
    ) -> str:
        return rust_domain_core.dispatch(
            "storage_access_sign",
            lambda: {
                "key_hex": self._key.hex(),
                "tenant_id": tenant_id,
                "object_key": object_key,
                "method": method.value,
                "expires_at_iso": expires_at.isoformat(),
            },
            lambda: self._py_sign(tenant_id, object_key, method, expires_at),
            rust_domain_core.text_result,
        )
