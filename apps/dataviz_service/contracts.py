
import logging
import re
import uuid
from collections.abc import Callable
from datetime import UTC, datetime
from enum import StrEnum
from typing import Any, TypeVar

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge

logger = logging.getLogger("dataviz_service.contracts")

_INTERNAL_ERROR = {
    "message": "An unexpected error occurred while processing your request. Please contact support.",
    "status_code": 500,
    "error_code": "INTERNAL_SERVER_ERROR",
}


class Scope(StrEnum):

    READ = "dataviz:read"
    WRITE = "dataviz:write"
    RUN = "jobs:run"
    ADMIN = "admin:all"


class RequestContext(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str = Field(..., description="ID of the authenticated tenant")
    scopes: set[Scope] = Field(
        default_factory=set, description="Set of authorization scopes associated with the request"
    )

    @field_validator("tenant_id")
    @classmethod
    def validate_tenant_id(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Tenant ID must not be empty")
        return v.strip()


class SanitizedServiceError(Exception):

    def __init__(
        self, message: str, status_code: int = 400, error_code: str = "BAD_REQUEST"
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.error_code = error_code
        self.correlation_id: str = str(uuid.uuid4())


class AccessDeniedError(SanitizedServiceError):

    def __init__(self, message: str = "Access denied. Insufficient permissions.") -> None:
        super().__init__(message, status_code=403, error_code="ACCESS_DENIED")


class ResourceNotFoundError(SanitizedServiceError):

    def __init__(self, resource_type: str, resource_id: str) -> None:
        super().__init__(
            f"The resource '{resource_type}' with ID '{resource_id}' was not found.",
            status_code=404,
            error_code="RESOURCE_NOT_FOUND",
        )


class IdempotencyConflictError(SanitizedServiceError):

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=409, error_code="IDEMPOTENCY_CONFLICT")


class SafeErrorResponse(BaseModel):

    model_config = ConfigDict(frozen=True)

    status_code: int = Field(..., description="HTTP status code")
    error_code: str = Field(..., description="Internal error code suffix/identifier")
    message: str = Field(..., description="Sanitized, safe error message description")
    correlation_id: str = Field(..., description="Correlation ID for matching server-side logs")

F = TypeVar("F", bound=Callable[..., Any])


def sanitized_error_boundary() -> Callable[[F], F]:

    def decorator(func: F) -> F:
        import functools

        @functools.wraps(func)
        def wrapper(*args: Any, **kwargs: Any) -> Any:
            try:
                return func(*args, **kwargs)
            except SanitizedServiceError as sse:
                raise sse
            except Exception as ex:
                correlation_id = str(uuid.uuid4())
                logger.error(
                    "Unexpected internal error [Correlation ID: %s]: %s",
                    correlation_id,
                    type(ex).__name__,
                )
                try:
                    public_error = runtime_bridge.dispatch(
                        "internal_error", dict, lambda: _INTERNAL_ERROR,
                        lambda value: runtime_bridge.result_as(value, dict),
                    )
                except runtime_bridge.RustServiceRuntimeError:
                    public_error = _INTERNAL_ERROR
                if public_error != _INTERNAL_ERROR:
                    public_error = _INTERNAL_ERROR
                safe_error = SanitizedServiceError(**public_error)
                safe_error.correlation_id = correlation_id
                raise safe_error from ex

        return wrapper

    return decorator


def check_authorization(
    context: RequestContext, required_scopes: set[Scope], resource_tenant_id: str
) -> None:
    def python() -> str:
        if context.tenant_id != resource_tenant_id:
            return "tenant"
        if Scope.ADMIN not in context.scopes and required_scopes and not context.scopes & required_scopes:
            return "scope"
        return "allowed"

    outcome = runtime_bridge.dispatch(
        "authorize", lambda: {
            "tenant": context.tenant_id, "resource_tenant": resource_tenant_id,
            "scopes": sorted(context.scopes), "required": sorted(required_scopes),
        }, python, lambda value: runtime_bridge.result_as(value, str),
    )
    if outcome == "tenant":
        logger.warning(
            "Access denied: Context tenant '%s' does not match resource tenant '%s'",
            context.tenant_id,
            resource_tenant_id,
        )
        raise AccessDeniedError()

    if outcome != "allowed":
        logger.warning(
            "Access denied: Request context scopes %s do not contain any of required scopes %s",
            [s.value for s in context.scopes],
            [s.value for s in required_scopes],
        )
        raise AccessDeniedError()


class Tenant(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique identifier of the tenant")
    name: str = Field(..., description="Commercial name of the tenant")
    status: str = Field(default="active", description="Status of the tenant (active, suspended)")
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))
    quotas: dict[str, int | float] = Field(
        default_factory=dict,
        description="Quota definitions for storage limits, projects, or job concurrency",
    )

    @field_validator("id")
    @classmethod
    def validate_id(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Tenant ID must not be empty")
        return v.strip()

    @field_validator("name")
    @classmethod
    def validate_name(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Tenant name must not be empty")
        if len(v) > 100:
            raise ValueError("Tenant name must not exceed 100 characters")
        return v.strip()

    @field_validator("status")
    @classmethod
    def validate_status(cls, v: str) -> str:
        valid_statuses = {"active", "suspended"}
        if v not in valid_statuses:
            raise ValueError(f"Tenant status must be one of: {valid_statuses}")
        return v


class Project(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique identifier of the project")
    tenant_id: str = Field(..., description="ID of the owner tenant")
    name: str = Field(..., description="Name of the project")
    description: str | None = Field(default=None, description="Optional description of the project")
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("id", "tenant_id")
    @classmethod
    def validate_non_empty_ids(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Project and Tenant IDs must not be empty")
        return v.strip()

    @field_validator("name")
    @classmethod
    def validate_name(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Project name must not be empty")
        if len(v) > 100:
            raise ValueError("Project name must not exceed 100 characters")
        return v.strip()

    @field_validator("description")
    @classmethod
    def validate_description(cls, v: str | None) -> str | None:
        if v is not None:
            if len(v) > 500:
                raise ValueError("Project description must not exceed 500 characters")
            return v.strip()
        return v


class Version(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique identifier of the version")
    project_id: str = Field(..., description="ID of the associated project")
    version_number: int = Field(..., description="Incremental version number")
    checksum: str = Field(..., description="SHA-256 checksum of the layout/migration report")
    is_active: bool = Field(
        default=True, description="Flag indicating if this is the active version"
    )
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("id", "project_id")
    @classmethod
    def validate_non_empty_ids(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Version and Project IDs must not be empty")
        return v.strip()

    @field_validator("version_number")
    @classmethod
    def validate_version_number(cls, v: int) -> int:
        if v <= 0:
            raise ValueError("Version number must be greater than 0")
        return v

    @field_validator("checksum")
    @classmethod
    def validate_checksum(cls, v: str) -> str:
        v = v.strip().lower()
        if not re.match(r"^[0-9a-f]{64}$", v):
            raise ValueError("Checksum must be a valid 64-character SHA-256 hex string")
        return v


class JobStatus(StrEnum):

    PENDING = "PENDING"
    RUNNING = "RUNNING"
    COMPLETED = "COMPLETED"
    FAILED = "FAILED"
    CANCELLED = "CANCELLED"


class Job(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique identifier of the job")
    tenant_id: str = Field(..., description="ID of the owner tenant")
    project_id: str = Field(..., description="ID of the associated project")
    version_id: str = Field(..., description="ID of the associated version")
    job_type: str = Field(..., description="Type of job (e.g. TABLEAU_IMPORT)")
    status: JobStatus = Field(default=JobStatus.PENDING, description="Current execution state")
    idempotency_key: str = Field(..., description="Unique key for idempotent execution tracking")
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))
    started_at: datetime | None = Field(default=None, description="Timestamp of execution start")
    completed_at: datetime | None = Field(
        default=None, description="Timestamp of execution completion"
    )
    error_code: str | None = Field(default=None, description="Sanitized internal error code suffix")
    error_message: str | None = Field(default=None, description="Sanitized public error message")

    @field_validator("id", "tenant_id", "project_id", "version_id", "job_type", "idempotency_key")
    @classmethod
    def validate_non_empty_strings(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("String field must not be empty")
        return v.strip()


class IdempotencyState(BaseModel):

    model_config = ConfigDict(frozen=True)

    idempotency_key: str = Field(..., description="Unique idempotency identifier")
    tenant_id: str = Field(..., description="Tenant owner ID")
    job_id: str = Field(..., description="Associated job ID")
    status: JobStatus = Field(..., description="Current status of the associated job")
    lease_expires_at: datetime = Field(..., description="Time limit for the active lock lease")
    cached_result: dict[str, Any] | None = Field(
        default=None, description="Sanitized result cache if job is completed"
    )

    @field_validator("idempotency_key", "tenant_id", "job_id")
    @classmethod
    def validate_non_empty_strings(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("String field must not be empty")
        return v.strip()
