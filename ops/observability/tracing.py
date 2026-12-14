
from __future__ import annotations

import logging
import uuid
from datetime import datetime
from typing import Any

from apps.dataviz_service.contracts import (
    RequestContext,
    ResourceNotFoundError,
    Scope,
    check_authorization,
)
from ops.observability.contracts import Span, SpanStatus, Trace
from ops.observability.sanitizer import sanitize_value

logger = logging.getLogger("ops.observability.tracing")


class TracingRecorder:

    def __init__(self) -> None:
        self._spans: dict[str, dict[str, Span]] = {}

    def start_span(
        self,
        ctx: RequestContext,
        operation: str,
        *,
        trace_id: str | None = None,
        parent_span_id: str | None = None,
        attributes: dict[str, Any] | None = None,
        start_time: datetime | None = None,
    ) -> Span:
        check_authorization(ctx, {Scope.WRITE, Scope.RUN, Scope.ADMIN}, ctx.tenant_id)
        span = Span(
            span_id=str(uuid.uuid4()),
            trace_id=trace_id or str(uuid.uuid4()),
            parent_span_id=parent_span_id,
            operation=operation,
            tenant_id=ctx.tenant_id,
            start_time=start_time or datetime.utcnow(),
            attributes=sanitize_value(attributes or {}),
        )
        self._spans.setdefault(ctx.tenant_id, {})[span.span_id] = span
        return span

    def end_span(
        self,
        ctx: RequestContext,
        span: Span,
        *,
        status: SpanStatus = SpanStatus.OK,
        end_time: datetime | None = None,
        attributes: dict[str, Any] | None = None,
    ) -> Span:
        check_authorization(ctx, {Scope.WRITE, Scope.RUN, Scope.ADMIN}, ctx.tenant_id)
        store = self._spans.get(ctx.tenant_id, {})
        existing = store.get(span.span_id)
        if existing is None:
            raise ResourceNotFoundError("Span", span.span_id)
        merged_attrs = {**existing.attributes, **sanitize_value(attributes or {})}
        finished = existing.model_copy(
            update={
                "end_time": end_time or datetime.utcnow(),
                "status": status,
                "attributes": merged_attrs,
            }
        )
        store[span.span_id] = finished
        return finished

    def get_span(self, ctx: RequestContext, span_id: str) -> Span | None:
        check_authorization(ctx, {Scope.READ, Scope.ADMIN}, ctx.tenant_id)
        return self._spans.get(ctx.tenant_id, {}).get(span_id)

    def get_trace(self, ctx: RequestContext, trace_id: str) -> Trace | None:
        check_authorization(ctx, {Scope.READ, Scope.ADMIN}, ctx.tenant_id)
        spans = [
            span
            for span in self._spans.get(ctx.tenant_id, {}).values()
            if span.trace_id == trace_id
        ]
        if not spans:
            return None
        spans.sort(key=lambda s: s.start_time)
        return Trace(trace_id=trace_id, tenant_id=ctx.tenant_id, spans=spans)
