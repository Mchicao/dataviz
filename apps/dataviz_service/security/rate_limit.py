from __future__ import annotations

import logging
import time
from collections import OrderedDict
from dataclasses import dataclass
from threading import RLock

from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security.rust_rate_limit import (
    ConsumeStepResult,
    dispatch_consume_step,
    dispatch_validate_init_params,
)

logger = logging.getLogger("dataviz_service.security.rate_limit")
_MAX_BUCKETS = 4096


class RateLimitExceededError(SanitizedServiceError):

    def __init__(self, message: str = "Rate limit exceeded. Please retry later.") -> None:
        super().__init__(message, status_code=429, error_code="RATE_LIMIT_EXCEEDED")


@dataclass(frozen=True)
class _TokenBucket:
    tokens: float
    last_update: float


def _validate_init_params_python(
    default_requests_per_minute: float,
    default_burst_capacity: float,
) -> tuple[float, float]:
    if default_requests_per_minute <= 0 or default_burst_capacity <= 0:
        raise ValueError("Rate limit parameters must be positive numbers.")
    rate = float(default_requests_per_minute / 60.0)
    capacity = float(default_burst_capacity)
    return (0.0 if rate == 0.0 else rate, 0.0 if capacity == 0.0 else capacity)


def _consume_step_python(
    *,
    scope_key: str,
    tokens_before: float,
    last_update: float,
    capacity: float,
    refill_rate: float,
    requested_tokens: float,
    now: float,
) -> ConsumeStepResult:
    if not scope_key or not scope_key.strip():
        raise RateLimitExceededError("Scope key must not be empty.")
    key = scope_key.strip()
    elapsed = max(0.0, float(now) - float(last_update))
    refilled = min(float(capacity), float(tokens_before) + elapsed * float(refill_rate))
    new_last_update = float(now)
    if new_last_update == 0.0:
        new_last_update = 0.0
    if refilled >= requested_tokens:
        new_tokens = float(refilled - requested_tokens)
        if new_tokens == 0.0:
            new_tokens = 0.0
        return ConsumeStepResult(
            allowed=True,
            new_tokens=new_tokens,
            new_last_update=new_last_update,
        )
    new_tokens = float(refilled)
    if new_tokens == 0.0:
        new_tokens = 0.0
    return ConsumeStepResult(
        allowed=False,
        new_tokens=new_tokens,
        new_last_update=new_last_update,
        error_message=f"Rate limit exceeded for key '{key}'.",
        warning_message=f"Rate limit boundary: limit exceeded for key '{key}'",
        status_code=429,
        error_code="RATE_LIMIT_EXCEEDED",
    )


class RateLimiter:

    def __init__(
        self,
        *,
        default_requests_per_minute: float = 60.0,
        default_burst_capacity: float = 10.0,
    ) -> None:
        self._rate, self._capacity = dispatch_validate_init_params(
            default_requests_per_minute,
            default_burst_capacity,
            _validate_init_params_python,
        )
        self._buckets: OrderedDict[str, _TokenBucket] = OrderedDict()
        self._lock = RLock()
        self._idle_seconds = max(60.0, self._capacity / self._rate) if self._rate else float("inf")

    def check_rate_limit(self, scope_key: str, tokens: float = 1.0) -> None:
        key = scope_key.strip() if isinstance(scope_key, str) else ""
        while True:
            with self._lock:
                now = time.monotonic()
                while self._buckets:
                    oldest = next(iter(self._buckets.values()))
                    if now - oldest.last_update < self._idle_seconds:
                        break
                    self._buckets.popitem(last=False)
                bucket = self._buckets.get(key)
            step = dispatch_consume_step(
                scope_key=scope_key,
                tokens_before=bucket.tokens if bucket is not None else float(self._capacity),
                last_update=bucket.last_update if bucket is not None else float(now),
                capacity=float(self._capacity),
                refill_rate=float(self._rate),
                requested_tokens=tokens,
                now=now,
                oracle=_consume_step_python,
            )
            with self._lock:
                if self._buckets.get(key) is not bucket:
                    continue
                if key:
                    self._buckets[key] = _TokenBucket(step.new_tokens, step.new_last_update)
                    self._buckets.move_to_end(key)
                    if len(self._buckets) > _MAX_BUCKETS:
                        self._buckets.popitem(last=False)
                break
        if not step.allowed:
            if step.warning_message:
                logger.warning("%s", step.warning_message)
            raise RateLimitExceededError(
                step.error_message or "Rate limit exceeded. Please retry later."
            )

    def reset(self) -> None:
        with self._lock:
            self._buckets.clear()
