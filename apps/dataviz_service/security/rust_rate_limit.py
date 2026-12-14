from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_rate_limit.v1"
MODE_ENV = "DATAVIZ_SERVICE_RATE_LIMIT_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_RATE_LIMIT_BINARY"
MAX_REQUEST_BYTES = 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 100_000
TIMEOUT_SECONDS = 10.0

_OK_INIT_KEYS = frozenset({"protocol", "status", "rate", "capacity"})
_OK_ALLOW_KEYS = frozenset({"protocol", "status", "allowed", "new_tokens", "new_last_update"})
_OK_DENY_KEYS = frozenset(
    {
        "protocol",
        "status",
        "allowed",
        "new_tokens",
        "new_last_update",
        "class",
        "status_code",
        "error_code",
        "message",
        "warning",
    }
)
_INIT_ERROR_KEYS = frozenset({"protocol", "status", "class", "message"})
_STEP_ERROR_KEYS = frozenset(
    {"protocol", "status", "class", "status_code", "error_code", "message"}
)
_logger = logging.getLogger(__name__)


class RustServiceRateLimitError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_service_rate_limit",
    "Service rate limit",
    RustServiceRateLimitError,
    _limits,
    logger=_logger,
)


@dataclass(frozen=True, slots=True)
class ConsumeStepResult:
    allowed: bool
    new_tokens: float
    new_last_update: float
    error_message: str | None = None
    warning_message: str | None = None
    status_code: int | None = None
    error_code: str | None = None


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-rate-limit", BINARY_ENV, RustServiceRateLimitError, "Service rate limit",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status in {"ok", "oracle_error"}:
        return response
    _BRIDGE.rejected(response)


def _serialize_finite_float(value: Any, name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise RustServiceRateLimitError(f"Service rate limit {name} must be a number.")
    fval = float(value)
    if not math.isfinite(fval):
        raise RustServiceRateLimitError(f"Service rate limit {name} must be finite.")
    return fval


def _serialize_scope_key(value: Any) -> str | None:
    if value is None:
        return None
    if type(value) is str:
        return value
    if isinstance(value, str):
        return str(value)
    raise RustServiceRateLimitError("Service rate limit scope_key must be str or None.")


def _require_finite_number(value: Any) -> float:
    if type(value) not in (int, float):
        raise RustServiceRateLimitError("Service rate limit response shape is invalid.")
    fval = float(value)
    if not math.isfinite(fval):
        raise RustServiceRateLimitError("Service rate limit response contains non-finite number.")
    return 0.0 if fval == 0.0 else fval


def validate_init_params_native(
    default_requests_per_minute: float,
    default_burst_capacity: float,
) -> tuple[float, float]:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_init_params",
            "default_requests_per_minute": _serialize_finite_float(
                default_requests_per_minute, "default_requests_per_minute"
            ),
            "default_burst_capacity": _serialize_finite_float(
                default_burst_capacity, "default_burst_capacity"
            ),
        }
    )
    status = response.get("status")
    if status == "ok":
        if set(response) != _OK_INIT_KEYS:
            raise RustServiceRateLimitError("Service rate limit response shape is invalid.")
        return (
            _require_finite_number(response["rate"]),
            _require_finite_number(response["capacity"]),
        )
    if (
        status == "oracle_error"
        and set(response) == _INIT_ERROR_KEYS
        and response["class"] == "ValueError"
        and type(response["message"]) is str
    ):
        raise ValueError(response["message"])
    raise RustServiceRateLimitError(
        "Service rate limit worker returned an unsupported response."
    )


def consume_step_native(
    *,
    scope_key: Any,
    tokens_before: float,
    last_update: float,
    capacity: float,
    refill_rate: float,
    requested_tokens: float,
    now: float,
) -> ConsumeStepResult:
    from apps.dataviz_service.security.rate_limit import RateLimitExceededError

    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "consume_step",
            "scope_key": _serialize_scope_key(scope_key),
            "tokens_before": _serialize_finite_float(tokens_before, "tokens_before"),
            "last_update": _serialize_finite_float(last_update, "last_update"),
            "capacity": _serialize_finite_float(capacity, "capacity"),
            "refill_rate": _serialize_finite_float(refill_rate, "refill_rate"),
            "requested_tokens": _serialize_finite_float(requested_tokens, "requested_tokens"),
            "now": _serialize_finite_float(now, "now"),
        }
    )
    status = response.get("status")
    if status == "oracle_error" and set(response) == _STEP_ERROR_KEYS:
        if (
            response["class"] == "RateLimitExceededError"
            and type(response["status_code"]) is int
            and response["status_code"] == 429
            and response["error_code"] == "RATE_LIMIT_EXCEEDED"
            and type(response["message"]) is str
        ):
            raise RateLimitExceededError(response["message"])
        raise RustServiceRateLimitError(
            "Service rate limit worker returned an unsupported error payload."
        )
    if status == "ok":
        allowed = response.get("allowed")
        if allowed is True and set(response) == _OK_ALLOW_KEYS:
            return ConsumeStepResult(
                allowed=True,
                new_tokens=_require_finite_number(response["new_tokens"]),
                new_last_update=_require_finite_number(response["new_last_update"]),
            )
        if allowed is False and set(response) == _OK_DENY_KEYS:
            if (
                response["class"] != "RateLimitExceededError"
                or type(response["status_code"]) is not int
                or response["status_code"] != 429
                or response["error_code"] != "RATE_LIMIT_EXCEEDED"
                or type(response["message"]) is not str
                or type(response["warning"]) is not str
            ):
                raise RustServiceRateLimitError(
                    "Service rate limit response shape is invalid."
                )
            return ConsumeStepResult(
                allowed=False,
                new_tokens=_require_finite_number(response["new_tokens"]),
                new_last_update=_require_finite_number(response["new_last_update"]),
                error_message=response["message"],
                warning_message=response["warning"],
                status_code=429,
                error_code="RATE_LIMIT_EXCEEDED",
            )
    raise RustServiceRateLimitError("Service rate limit response shape is invalid.")


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if isinstance(a, ConsumeStepResult):
            pending.append((a.allowed, b.allowed))
            pending.append((a.new_tokens, b.new_tokens))
            pending.append((a.new_last_update, b.new_last_update))
            pending.append((a.error_message, b.error_message))
            pending.append((a.warning_message, b.warning_message))
            pending.append((a.status_code, b.status_code))
            pending.append((a.error_code, b.error_code))
        elif type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if a.keys() != b.keys():
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def dispatch_validate_init_params(
    default_requests_per_minute: float,
    default_burst_capacity: float,
    oracle: Callable[[float, float], tuple[float, float]],
) -> tuple[float, float]:
    mode = configured_mode()
    if mode == "python":
        return oracle(default_requests_per_minute, default_burst_capacity)
    if mode == "rust":
        return validate_init_params_native(default_requests_per_minute, default_burst_capacity)
    try:
        original = oracle(default_requests_per_minute, default_burst_capacity)
    except ValueError as original_exc:
        try:
            validate_init_params_native(default_requests_per_minute, default_burst_capacity)
            status = "mismatch"
        except RustServiceRateLimitError:
            status = "rejected"
        except ValueError as native_exc:
            status = "match" if str(native_exc) == str(original_exc) else "mismatch"
        except Exception:
            status = "rejected"
        _logger.info("rust_service_rate_limit status=%s", status)
        raise
    except Exception:
        _logger.info("rust_service_rate_limit status=python_error")
        raise
    try:
        native = validate_init_params_native(
            default_requests_per_minute, default_burst_capacity
        )
        status = "match" if _same(native, original) else "mismatch"
    except RustServiceRateLimitError:
        status = "rejected"
    except ValueError:
        status = "mismatch"
    except Exception:
        status = "rejected"
    _logger.info("rust_service_rate_limit status=%s", status)
    return original


def dispatch_consume_step(
    *,
    scope_key: Any,
    tokens_before: float,
    last_update: float,
    capacity: float,
    refill_rate: float,
    requested_tokens: float,
    now: float,
    oracle: Callable[..., ConsumeStepResult],
) -> ConsumeStepResult:
    from apps.dataviz_service.security.rate_limit import RateLimitExceededError

    return _BRIDGE.dispatch(
        configured_mode(),
        lambda: oracle(
            scope_key=scope_key,
            tokens_before=tokens_before,
            last_update=last_update,
            capacity=capacity,
            refill_rate=refill_rate,
            requested_tokens=requested_tokens,
            now=now,
        ),
        lambda: consume_step_native(
            scope_key=scope_key,
            tokens_before=tokens_before,
            last_update=last_update,
            capacity=capacity,
            refill_rate=refill_rate,
            requested_tokens=requested_tokens,
            now=now,
        ),
        policy=ShadowPolicy(
            compared_errors=(RateLimitExceededError,),
            error_attrs=("message", "status_code", "error_code"),
        ),
        equivalent=_same,
    )


__all__ = [
    "BINARY_ENV",
    "ConsumeStepResult",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceRateLimitError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "consume_step_native",
    "dispatch_consume_step",
    "dispatch_validate_init_params",
    "parse_response",
    "validate_init_params_native",
]
