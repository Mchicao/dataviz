
from __future__ import annotations

from collections.abc import Callable
from datetime import UTC, datetime, timedelta


class SystemClock:

    def __call__(self) -> datetime:
        return datetime.now(UTC)


class TestClock:

    __test__ = False

    def __init__(self, start: datetime | None = None) -> None:
        self.now: datetime = start if start is not None else datetime(2026, 1, 1, 0, 0, 0)

    def __call__(self) -> datetime:
        return self.now

    def advance(self, **kwargs: float) -> datetime:
        self.now = self.now + timedelta(**kwargs)
        return self.now

    def set(self, value: datetime) -> datetime:
        self.now = value
        return self.now

Clock = Callable[[], datetime]
