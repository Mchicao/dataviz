
from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import SanitizedServiceError


class ObservabilityError(SanitizedServiceError):
    pass


class MetricKind(StrEnum):

    COUNTER = "counter"
    GAUGE = "gauge"
    HISTOGRAM = "histogram"

DENIED_LABEL_NAMES = frozenset(
    {
        "email",
        "password",
        "token",
        "api_key",
        "secret",
        "customer_id",
        "customer",
        "ssn",
        "phone",
        "authorization",
        "credit_card",
        "pan",
    }
)


class SanitizedMetric(BaseModel):

    model_config = ConfigDict(frozen=True)

    name: str = Field(..., description="Metric name (snake_case)")
    kind: MetricKind = Field(..., description="Metric kind")
    value: float = Field(..., description="Observed value (counters: running total)")
    labels: dict[str, str] = Field(default_factory=dict, description="Sanitized label set")
    tenant_id: str = Field(..., description="Owning tenant")
    timestamp: datetime = Field(default_factory=datetime.utcnow, description="Observation time")

    @field_validator("name", "tenant_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Metric name and tenant_id must not be empty")
        return v.strip()


class SpanStatus(StrEnum):

    OK = "ok"
    ERROR = "error"


class Span(BaseModel):

    model_config = ConfigDict(frozen=True)

    span_id: str = Field(..., description="Opaque span identifier")
    trace_id: str = Field(..., description="Opaque trace identifier")
    parent_span_id: str | None = Field(default=None, description="Parent span, if any")
    operation: str = Field(..., description="Operation name")
    tenant_id: str = Field(..., description="Owning tenant")
    start_time: datetime = Field(..., description="Span start")
    end_time: datetime | None = Field(default=None, description="Span end, set when closed")
    attributes: dict[str, Any] = Field(default_factory=dict, description="Sanitized attributes")
    status: SpanStatus = Field(default=SpanStatus.OK, description="Span status")

    @field_validator("operation", "tenant_id", "span_id", "trace_id")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("Span identifier fields must not be empty")
        return v.strip()

    @property
    def duration_seconds(self) -> float | None:
        if self.end_time is None:
            return None
        return max(0.0, (self.end_time - self.start_time).total_seconds())


class Trace(BaseModel):

    model_config = ConfigDict(frozen=True)

    trace_id: str = Field(..., description="Opaque trace identifier")
    tenant_id: str = Field(..., description="Owning tenant")
    spans: list[Span] = Field(default_factory=list, description="Spans in the trace")


class SloStatus(StrEnum):

    OK = "ok"
    AT_RISK = "at_risk"
    BREACHED = "breached"


class SloDefinition(BaseModel):

    model_config = ConfigDict(frozen=True)

    name: str = Field(..., description="SLO name")
    tenant_id: str = Field(..., description="Owning tenant")
    target: float = Field(..., ge=0.0, le=1.0, description="Target success ratio, e.g. 0.999")
    window_seconds: int = Field(..., gt=0, description="Rolling evaluation window")
    sli_metric: str = Field(..., description="Metric name backing the SLI")

    @field_validator("name", "tenant_id", "sli_metric")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("SLO identifier fields must not be empty")
        return v.strip()


class SloReport(BaseModel):

    model_config = ConfigDict(frozen=True)

    name: str = Field(..., description="SLO name")
    tenant_id: str = Field(..., description="Owning tenant")
    target: float = Field(..., description="Target success ratio")
    good_events: int = Field(..., ge=0, description="Successful events observed")
    total_events: int = Field(..., ge=0, description="Total events observed")
    observed_success_ratio: float = Field(..., description="good_events / total_events")
    status: SloStatus = Field(..., description="Evaluated status")
    error_budget_remaining: float = Field(
        ..., ge=0.0, le=1.0, description="Fraction of error budget unused (1.0 = full budget)"
    )
    burn_rate: float = Field(
        ..., ge=0.0, description="Error rate relative to allowed budget (1.0 = consuming exactly)"
    )
    evaluated_at: datetime = Field(default_factory=datetime.utcnow, description="Evaluation time")


class AuditRetentionConfig(BaseModel):

    model_config = ConfigDict(frozen=True)

    retention_days: int = Field(default=90, ge=1, description="Minimum age to keep events")
    max_events: int | None = Field(
        default=None, ge=1, description="Optional cap on number of events kept"
    )
