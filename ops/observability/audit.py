
from __future__ import annotations

import logging
from collections.abc import Iterable
from datetime import datetime, timedelta

from apps.dataviz_service.governance.models import AuditEvent
from ops.observability.contracts import AuditRetentionConfig

logger = logging.getLogger("ops.observability.audit")


class AuditRetentionService:

    def __init__(self, config: AuditRetentionConfig | None = None) -> None:
        self._config = config or AuditRetentionConfig()

    @property
    def config(self) -> AuditRetentionConfig:
        return self._config

    def apply(
        self, events: Iterable[AuditEvent], *, now: datetime | None = None
    ) -> list[AuditEvent]:
        reference = now or datetime.utcnow()
        cutoff = reference - timedelta(days=self._config.retention_days)
        kept = sorted(
            (event for event in events if event.timestamp >= cutoff),
            key=lambda event: event.timestamp,
        )
        cap = self._config.max_events
        if cap is not None and len(kept) > cap:
            kept = kept[-cap:]
        return kept

    def summarize(
        self, events: Iterable[AuditEvent], *, now: datetime | None = None
    ) -> dict[str, int | str]:
        source = list(events)
        kept = self.apply(source, now=now)
        return {
            "input": len(source),
            "kept": len(kept),
            "pruned": len(source) - len(kept),
            "retention_days": self._config.retention_days,
        }
