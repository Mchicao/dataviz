
from __future__ import annotations

import logging
from datetime import datetime

from ops.observability.contracts import (
    ObservabilityError,
    SloDefinition,
    SloReport,
    SloStatus,
)

logger = logging.getLogger("ops.observability.slo")


class SloService:

    AT_RISK_BURN_RATE = 2.0

    def evaluate(
        self,
        definition: SloDefinition,
        good_events: int,
        total_events: int,
        *,
        now: datetime | None = None,
    ) -> SloReport:
        if good_events < 0 or total_events < 0:
            raise ObservabilityError(
                "event counts must be non-negative",
                status_code=400,
                error_code="INVALID_SLO_COUNTS",
            )
        if good_events > total_events:
            raise ObservabilityError(
                "good_events cannot exceed total_events",
                status_code=400,
                error_code="INVALID_SLO_COUNTS",
            )

        success_ratio = (good_events / total_events) if total_events > 0 else 1.0
        error_rate = 1.0 - success_ratio
        allowed_error = 1.0 - definition.target

        if allowed_error <= 0:
            burn_rate = 0.0 if error_rate == 0.0 else float("inf")
            remaining = 1.0 if error_rate == 0.0 else 0.0
        else:
            burn_rate = error_rate / allowed_error
            remaining = max(0.0, 1.0 - error_rate / allowed_error)

        if success_ratio < definition.target:
            status = SloStatus.BREACHED
        elif burn_rate >= self.AT_RISK_BURN_RATE:
            status = SloStatus.AT_RISK
        else:
            status = SloStatus.OK

        return SloReport(
            name=definition.name,
            tenant_id=definition.tenant_id,
            target=definition.target,
            good_events=good_events,
            total_events=total_events,
            observed_success_ratio=success_ratio,
            status=status,
            error_budget_remaining=remaining,
            burn_rate=burn_rate,
            evaluated_at=now or datetime.utcnow(),
        )
