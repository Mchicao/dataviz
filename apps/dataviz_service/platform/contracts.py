
from __future__ import annotations

from datetime import UTC, datetime
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import SanitizedServiceError


class PlatformServiceError(SanitizedServiceError):
    pass


class QuotaExceededError(PlatformServiceError):

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=429, error_code="QUOTA_EXCEEDED")


class TokenRevokedError(PlatformServiceError):

    def __init__(self, message: str = "Embedding token is expired or revoked.") -> None:
        super().__init__(message, status_code=401, error_code="EMBED_TOKEN_INVALID")


class RefreshFrequency(StrEnum):

    HOURLY = "hourly"
    DAILY = "daily"
    WEEKLY = "weekly"
    MANUAL = "manual"


class RefreshRunStatus(StrEnum):

    RUNNING = "RUNNING"
    COMPLETED = "COMPLETED"
    FAILED = "FAILED"


class RefreshSchedule(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique schedule identifier")
    tenant_id: str = Field(..., description="Owning tenant")
    project_id: str = Field(..., description="Project that owns the dataset")
    dataset_id: str = Field(..., description="Target dataset to refresh")
    frequency: RefreshFrequency = Field(..., description="Refresh cadence")
    hour_of_day: int = Field(
        default=0, ge=0, le=23, description="Hour (0-23 UTC) for daily/weekly runs"
    )
    day_of_week: int = Field(
        default=0, ge=0, le=6, description="Weekday (0=Mon..6=Sun) for weekly runs"
    )
    enabled: bool = Field(default=True, description="Whether the schedule is active")
    last_run_at: datetime | None = Field(default=None, description="Last successful run time")
    next_run_at: datetime | None = Field(
        default=None, description="Next due time; None for MANUAL frequency"
    )
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))
    updated_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("tenant_id", "project_id", "dataset_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Schedule identifier fields must not be empty")
        return v.strip()


class RefreshRun(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique run identifier")
    schedule_id: str = Field(..., description="Parent schedule identifier")
    tenant_id: str = Field(..., description="Owning tenant")
    status: RefreshRunStatus = Field(..., description="Current run status")
    started_at: datetime = Field(..., description="Run start timestamp")
    completed_at: datetime | None = Field(default=None, description="Run completion timestamp")
    error_message: str | None = Field(
        default=None, description="Sanitized failure message for FAILED runs"
    )

    @field_validator("schedule_id", "tenant_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Run identifier fields must not be empty")
        return v.strip()


class AlertTrigger(StrEnum):

    DATA_REFRESHED = "data_refreshed"
    REFRESH_FAILED = "refresh_failed"
    THRESHOLD_BREACHED = "threshold_breached"


class AlertSeverity(StrEnum):

    INFO = "info"
    WARNING = "warning"
    CRITICAL = "critical"


class AlertChannel(StrEnum):

    EMAIL = "email"
    WEBHOOK = "webhook"


class AlertTargetType(StrEnum):

    DATASET = "dataset"
    REPORT = "report"
    DASHBOARD = "dashboard"


class Subscription(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique subscription identifier")
    tenant_id: str = Field(..., description="Owning tenant")
    principal_id: str = Field(..., description="Subscriber principal id (sub)")
    target_type: AlertTargetType = Field(..., description="Kind of target")
    target_id: str = Field(..., description="Subscribed resource id")
    trigger: AlertTrigger = Field(..., description="Event that fires the alert")
    severity: AlertSeverity = Field(
        default=AlertSeverity.INFO, description="Severity assigned to emitted events"
    )
    channel: AlertChannel = Field(..., description="Delivery channel")
    destination: str = Field(..., description="Email address or webhook URL")
    threshold_expression: str | None = Field(
        default=None,
        description="Optional serialized threshold expression evaluated by the emitter",
    )
    enabled: bool = Field(default=True, description="Whether the subscription is active")
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("tenant_id", "principal_id", "target_id", "destination")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Subscription fields must not be empty")
        return v.strip()


class AlertEvent(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(..., description="Unique event identifier")
    tenant_id: str = Field(..., description="Owning tenant")
    subscription_id: str = Field(..., description="Subscription that produced the event")
    target_type: AlertTargetType = Field(..., description="Kind of target")
    target_id: str = Field(..., description="Target resource id")
    trigger: AlertTrigger = Field(..., description="Trigger that fired")
    severity: AlertSeverity = Field(..., description="Event severity")
    message: str = Field(..., description="Human-readable alert message")
    payload: dict[str, object] = Field(default_factory=dict, description="Structured alert payload")
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("tenant_id", "subscription_id", "target_id", "message")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Alert event fields must not be empty")
        return v.strip()


class EmbedTargetType(StrEnum):

    REPORT = "report"
    DASHBOARD = "dashboard"


class EmbedToken(BaseModel):

    model_config = ConfigDict(frozen=True)

    token: str = Field(..., description="Opaque bearer string")
    tenant_id: str = Field(..., description="Owning tenant")
    target_type: EmbedTargetType = Field(..., description="Kind of target")
    target_id: str = Field(..., description="Target resource id")
    issued_at: datetime = Field(..., description="Issuance timestamp")
    expires_at: datetime = Field(..., description="Absolute expiry timestamp")
    issued_by: str = Field(..., description="Principal id that requested the token")
    revoked: bool = Field(default=False, description="Whether the token has been revoked")

    @field_validator("token", "tenant_id", "target_id", "issued_by")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Embed token fields must not be empty")
        return v.strip()


class ApiQuota(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str = Field(..., description="Owning tenant")
    requests_per_minute: int = Field(
        default=120, ge=0, description="Max public API requests per minute"
    )
    requests_per_day: int = Field(
        default=10000, ge=0, description="Max public API requests per calendar day"
    )
    concurrent_jobs: int = Field(
        default=3, ge=0, description="Max simultaneously running tenant jobs"
    )

    @field_validator("tenant_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Quota tenant_id must not be empty")
        return v.strip()

    @field_validator("requests_per_minute", "requests_per_day", "concurrent_jobs")
    @classmethod
    def _non_negative(cls, v: int) -> int:
        if v < 0:
            raise ValueError("Quota limits must be non-negative")
        return v
