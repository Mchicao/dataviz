
from __future__ import annotations

import json
import logging
import uuid
from typing import Any

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from ops.observability.contracts import (
    DENIED_LABEL_NAMES,
    MetricKind,
    ObservabilityError,
    SanitizedMetric,
)
from ops.observability.sanitizer import redact_string

logger = logging.getLogger("ops.observability.metrics")


class MetricsRecorder:

    def __init__(self) -> None:
        self._counters: dict[str, dict[str, SanitizedMetric]] = {}
        self._gauges: dict[str, dict[str, SanitizedMetric]] = {}
        self._histograms: dict[str, dict[str, SanitizedMetric]] = {}

    def record_counter(
        self,
        ctx: RequestContext,
        name: str,
        labels: dict[str, Any] | None = None,
        increment: float = 1.0,
    ) -> SanitizedMetric:
        check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
        clean_labels = self._clean_labels(labels)
        key = self._key(name, clean_labels)
        store = self._counters.setdefault(ctx.tenant_id, {})
        previous = store.get(key)
        value = (previous.value if previous else 0.0) + float(increment)
        metric = SanitizedMetric(
            name=name,
            kind=MetricKind.COUNTER,
            value=value,
            labels=clean_labels,
            tenant_id=ctx.tenant_id,
        )
        store[key] = metric
        logger.debug("Counter '%s' for tenant '%s' now %s", name, ctx.tenant_id, value)
        return metric

    def record_gauge(
        self,
        ctx: RequestContext,
        name: str,
        value: float,
        labels: dict[str, Any] | None = None,
    ) -> SanitizedMetric:
        check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
        clean_labels = self._clean_labels(labels)
        key = self._key(name, clean_labels)
        metric = SanitizedMetric(
            name=name,
            kind=MetricKind.GAUGE,
            value=float(value),
            labels=clean_labels,
            tenant_id=ctx.tenant_id,
        )
        self._gauges.setdefault(ctx.tenant_id, {})[key] = metric
        return metric

    def record_histogram(
        self,
        ctx: RequestContext,
        name: str,
        value: float,
        labels: dict[str, Any] | None = None,
    ) -> SanitizedMetric:
        check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
        clean_labels = self._clean_labels(labels)
        key = self._key(name, clean_labels)
        store = self._histograms.setdefault(ctx.tenant_id, {})
        prior = store.get(key)
        count = int(float(prior.labels.get("_count", "0"))) + 1 if prior else 1
        total = (float(prior.labels.get("_sum", prior.value)) if prior else 0.0) + float(value)
        lo = min(float(prior.labels.get("_min", value)), float(value)) if prior else float(value)
        hi = max(float(prior.labels.get("_max", value)), float(value)) if prior else float(value)
        agg = {
            **clean_labels,
            "_count": str(count),
            "_sum": str(total),
            "_min": str(lo),
            "_max": str(hi),
        }
        metric = SanitizedMetric(
            name=name,
            kind=MetricKind.HISTOGRAM,
            value=total,
            labels=agg,
            tenant_id=ctx.tenant_id,
        )
        store[key] = metric
        return metric

    def get_counter(
        self,
        ctx: RequestContext,
        name: str,
        labels: dict[str, Any] | None = None,
    ) -> SanitizedMetric | None:
        check_authorization(ctx, {Scope.READ, Scope.ADMIN}, ctx.tenant_id)
        clean_labels = self._clean_labels(labels)
        key = self._key(name, clean_labels)
        return self._counters.get(ctx.tenant_id, {}).get(key)

    def list_metrics(self, ctx: RequestContext) -> list[SanitizedMetric]:
        check_authorization(ctx, {Scope.READ, Scope.ADMIN}, ctx.tenant_id)
        out: list[SanitizedMetric] = []
        for store in (self._counters, self._gauges, self._histograms):
            out.extend(store.get(ctx.tenant_id, {}).values())
        return out

    def _clean_labels(self, labels: dict[str, Any] | None) -> dict[str, str]:
        if labels is None:
            return {}
        if not isinstance(labels, dict):
            raise ObservabilityError(
                "labels must be a mapping", status_code=400, error_code="INVALID_LABELS"
            )
        cleaned: dict[str, str] = {}
        for raw_key, raw_value in labels.items():
            key = str(raw_key)
            if key.lower() in DENIED_LABEL_NAMES:
                raise ObservabilityError(
                    f"Forbidden label name '{key}' (PII/secret-like)",
                    status_code=400,
                    error_code="FORBIDDEN_LABEL",
                )
            cleaned[key] = redact_string(str(raw_value))
        return cleaned

    @staticmethod
    def _key(name: str, labels: dict[str, str]) -> str:
        if not labels:
            return name
        return f"{name}|{json.dumps(labels, sort_keys=True, separators=(',', ':'))}"


def new_metric_id() -> str:
    return str(uuid.uuid4())
