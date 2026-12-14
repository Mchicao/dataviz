
from __future__ import annotations

import hashlib
import logging
import re
from collections.abc import Callable
from datetime import UTC, datetime

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    SanitizedServiceError,
)
from apps.dataviz_service.rust_ops_engine import text
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.backend import ObjectBackend

logger = logging.getLogger("dataviz_service.storage.artifacts")

_SAFE_SEGMENT_RE = re.compile(r"^[A-Za-z0-9._-]{1,255}$")


def _safe_segment(value: str, field: str) -> str:
    return text("artifact_segment", lambda: _python_safe_segment(value, field),
                value=value if isinstance(value, str) else None, label=field)


def _python_safe_segment(value: str, field: str) -> str:
    v = value.strip() if isinstance(value, str) else ""
    if (
        not v
        or "/" in v
        or "\\" in v
        or "\n" in v
        or v in (".", "..")
        or not _SAFE_SEGMENT_RE.match(v)
    ):
        raise ValueError(
            f"Invalid artifact key segment '{field}': must be 1-255 characters of [A-Za-z0-9._-]."
        )
    return v


def _artifact_key(resource: ResourceRef, *, name: str | None = None) -> str:
    parts = [("tenant_id", resource.tenant_id), ("organization_id", resource.organization_id)]
    if resource.project_id:
        parts.append(("project_id", resource.project_id))
    if name is not None or resource.version_id:
        parts.append(("version_id", resource.version_id))
    if name is not None:
        parts.append(("name", name))
    prefix = name is None
    return text(
        "artifact_key",
        lambda: "/".join(_python_safe_segment(value, field) for field, value in parts)
        + ("/" if prefix else ""),
        parts=parts, prefix=prefix,
    )


class ArtifactImmutableError(SanitizedServiceError):

    def __init__(self, message: str = "Artifact version is immutable.") -> None:
        super().__init__(message, status_code=409, error_code="ARTIFACT_IMMUTABLE")


class ArtifactRef(BaseModel):

    model_config = ConfigDict(frozen=True)

    resource: ResourceRef
    name: str = Field(..., description="Blob name within the version")

    @field_validator("name")
    @classmethod
    def _validate_name(cls, v: str) -> str:
        return _safe_segment(v, "name")

    @model_validator(mode="after")
    def _require_version(self) -> ArtifactRef:
        if not self.resource.version_id:
            raise ValueError("ArtifactRef.resource.version_id is required")
        return self

    @property
    def tenant_id(self) -> str:
        return self.resource.tenant_id

    @property
    def object_key(self) -> str:
        return _artifact_key(self.resource, name=self.name)


class ArtifactVersion(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str
    organization_id: str
    project_id: str | None
    version_id: str
    name: str
    object_key: str
    size_bytes: int = Field(..., ge=0)
    checksum: str
    created_at: datetime


class ArtifactService:

    def __init__(
        self,
        backend: ObjectBackend,
        *,
        clock: Callable[[], datetime] = lambda: datetime.now(UTC),
    ) -> None:
        self._backend = backend
        self._clock = clock

    def put(self, principal: Principal, ref: ArtifactRef, data: bytes) -> ArtifactVersion:
        self._require_same_tenant(principal, ref.resource)
        if not isinstance(data, (bytes, bytearray)):
            raise TypeError("data must be bytes")
        payload = bytes(data)
        key = ref.object_key
        if not self._backend.put_if_absent(key, payload):
            logger.warning(
                "Immutable artifact overwrite blocked: key=%s tenant=%s",
                key,
                principal.tenant_id,
            )
            raise ArtifactImmutableError()
        version = ArtifactVersion(
            tenant_id=ref.resource.tenant_id,
            organization_id=ref.resource.organization_id,
            project_id=ref.resource.project_id,
            version_id=ref.resource.version_id,
            name=ref.name,
            object_key=key,
            size_bytes=len(payload),
            checksum=hashlib.sha256(payload).hexdigest(),
            created_at=self._clock(),
        )
        logger.info(
            "Artifact written: key=%s size=%d tenant=%s",
            key,
            len(payload),
            principal.tenant_id,
        )
        return version

    def get(self, principal: Principal, ref: ArtifactRef) -> bytes:
        self._require_same_tenant(principal, ref.resource)
        return self._backend.get(ref.object_key)

    def latest(self, principal: Principal, prefix: ArtifactRef) -> ArtifactRef | None:
        self._require_same_tenant(principal, prefix.resource)
        key = max(self._backend.list(prefix.object_key), default=None)
        if key is None:
            return None
        return ArtifactRef(resource=prefix.resource, name=key.rsplit("/", 1)[-1])

    def delete(self, principal: Principal, ref: ArtifactRef) -> None:
        self._require_same_tenant(principal, ref.resource)
        key = ref.object_key
        if self._backend.exists(key):
            logger.warning(
                "Immutable artifact delete blocked: key=%s tenant=%s",
                key,
                principal.tenant_id,
            )
            raise ArtifactImmutableError()
        raise ResourceNotFoundError("artifact", key)

    def list(self, principal: Principal, resource: ResourceRef) -> list[str]:
        self._require_same_tenant(principal, resource)
        return self._backend.list(self._prefix_for(resource))

    def _prefix_for(self, resource: ResourceRef) -> str:
        return _artifact_key(resource)

    @staticmethod
    def _require_same_tenant(principal: Principal, resource: ResourceRef) -> None:
        if principal.tenant_id != resource.tenant_id:
            logger.warning(
                "Cross-tenant artifact access denied: principal_tenant=%s resource_tenant=%s",
                principal.tenant_id,
                resource.tenant_id,
            )
            raise AccessDeniedError("Access denied: artifact belongs to a different tenant.")
