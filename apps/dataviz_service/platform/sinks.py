
from __future__ import annotations

import logging
from typing import Protocol

from apps.dataviz_service.platform.contracts import AlertEvent, Subscription

logger = logging.getLogger("dataviz_service.platform.sinks")


class MessageSink(Protocol):

    def send(self, event: AlertEvent, subscription: Subscription) -> None:
        ...


class InMemorySink:

    def __init__(self) -> None:
        self.events: list[tuple[AlertEvent, Subscription]] = []

    def send(self, event: AlertEvent, subscription: Subscription) -> None:
        self.events.append((event, subscription))

    @property
    def count(self) -> int:
        return len(self.events)

    def reset(self) -> None:
        self.events.clear()


class LoggingSink:

    def send(self, event: AlertEvent, subscription: Subscription) -> None:
        logger.info(
            "alert dispatched tenant=%s subscription=%s channel=%s destination=%s severity=%s "
            "target=%s/%s message=%s",
            event.tenant_id,
            event.subscription_id,
            subscription.channel.value,
            subscription.destination,
            event.severity.value,
            event.target_type.value,
            event.target_id,
            event.message,
        )
