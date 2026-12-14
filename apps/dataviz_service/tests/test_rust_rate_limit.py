from __future__ import annotations

import json
import logging
import subprocess
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import rate_limit
from apps.dataviz_service.security import rust_rate_limit as bridge
from apps.dataviz_service.security.rate_limit import RateLimiter, RateLimitExceededError
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = (
    workspace_binary("dataviz-service-rate-limit")
)
BRIDGE_LOGGER = "apps.dataviz_service.security.rust_rate_limit"
RATE_LIMIT_LOGGER = "dataviz_service.security.rate_limit"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-rate-limit worker first"
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def test_init_param_validation_parity_across_modes(monkeypatch: pytest.MonkeyPatch) -> None:
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        limiter = RateLimiter(default_requests_per_minute=120.0, default_burst_capacity=5.0)
        assert limiter._rate == 2.0
        assert limiter._capacity == 5.0

        for rpm, burst in ((0.0, 10.0), (-1.0, 10.0), (60.0, 0.0), (60.0, -3.5)):
            with pytest.raises(ValueError, match="Rate limit parameters must be positive numbers."):
                RateLimiter(default_requests_per_minute=rpm, default_burst_capacity=burst)


@pytest.mark.parametrize("bad_key", ["", "   ", "\t\n\x1c ", None])
def test_empty_and_whitespace_scope_key_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    bad_key: Any,
) -> None:
    for mode in ("python", "shadow", "rust"):
        caplog.clear()
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        limiter = RateLimiter(default_requests_per_minute=60.0, default_burst_capacity=3.0)
        with caplog.at_level(logging.WARNING, logger=RATE_LIMIT_LOGGER):
            with pytest.raises(RateLimitExceededError) as exc_info:
                limiter.check_rate_limit(bad_key)
        assert exc_info.value.status_code == 429
        assert exc_info.value.error_code == "RATE_LIMIT_EXCEEDED"
        assert exc_info.value.message == "Scope key must not be empty."
        assert limiter._buckets == {}
        assert [r for r in caplog.records if r.name == RATE_LIMIT_LOGGER] == []


def test_burst_exhaustion_refill_skew_multi_token_and_reset_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def run_scenario(mode: str) -> tuple[float, float, float]:
        now_value = 100.0
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        monkeypatch.setattr(rate_limit.time, "monotonic", lambda: now_value)

        limiter = RateLimiter(default_requests_per_minute=120.0, default_burst_capacity=5.0)
        limiter.check_rate_limit("  tenant-a  ", tokens=2.5)
        limiter.check_rate_limit("tenant-a", tokens=2.5)
        with pytest.raises(RateLimitExceededError) as exc_info:
            limiter.check_rate_limit("tenant-a", tokens=1.0)
        assert exc_info.value.status_code == 429
        assert exc_info.value.error_code == "RATE_LIMIT_EXCEEDED"
        assert exc_info.value.message == "Rate limit exceeded for key 'tenant-a'."
        after_exhaust = limiter._buckets["tenant-a"].tokens

        now_value = 95.0
        with pytest.raises(RateLimitExceededError):
            limiter.check_rate_limit("tenant-a", tokens=0.5)
        after_skew_tokens = limiter._buckets["tenant-a"].tokens
        assert limiter._buckets["tenant-a"].last_update == 95.0

        now_value = 97.0
        limiter.check_rate_limit("tenant-a", tokens=3.0)
        after_refill_tokens = limiter._buckets["tenant-a"].tokens

        now_value = 120.0
        limiter.check_rate_limit("tenant-a", tokens=5.0)

        limiter.reset()
        assert limiter._buckets == {}
        limiter.check_rate_limit("tenant-a", tokens=5.0)
        return (after_exhaust, after_skew_tokens, after_refill_tokens)

    py_res = run_scenario("python")
    shadow_res = run_scenario("shadow")
    rust_res = run_scenario("rust")
    assert py_res == (0.0, 0.0, 1.0)
    assert shadow_res == py_res
    assert rust_res == py_res


def test_warning_log_parity_and_shadow_dedup(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    observed: dict[str, list[str]] = {}
    for mode in ("python", "rust", "shadow"):
        caplog.clear()
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        monkeypatch.setattr(rate_limit.time, "monotonic", lambda: 50.0)
        limiter = RateLimiter(default_requests_per_minute=60.0, default_burst_capacity=1.0)
        limiter.check_rate_limit("  org-42  ")
        with caplog.at_level(logging.WARNING, logger=RATE_LIMIT_LOGGER):
            with pytest.raises(RateLimitExceededError) as exc_info:
                limiter.check_rate_limit("org-42")
        assert exc_info.value.status_code == 429
        assert exc_info.value.error_code == "RATE_LIMIT_EXCEEDED"
        assert exc_info.value.message == "Rate limit exceeded for key 'org-42'."
        observed[mode] = [r.getMessage() for r in caplog.records if r.name == RATE_LIMIT_LOGGER]

    assert observed["python"] == ["Rate limit boundary: limit exceeded for key 'org-42'"]
    assert observed["rust"] == observed["python"]
    assert observed["shadow"] == observed["python"]


def test_bridge_and_worker_reject_bad_json_non_finite_floats_and_budgets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","rate":1.0,"rate":2.0,"capacity":10.0}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","rate":1.0,"capacity":10.0}{}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","rate":NaN,"capacity":10.0}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","rate":Infinity,"capacity":10.0}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","rate":1e9999,"capacity":10.0}',
        b'{"protocol":"wrong","status":"ok","rate":1.0,"capacity":10.0}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","extra":1}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustServiceRateLimitError):
            bridge.validate_init_params_native(60.0, 10.0)

    for bad_step_raw in (
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","allowed":true,"new_tokens":"bad","new_last_update":1.0}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"ok","allowed":false,"new_tokens":0.0,"new_last_update":1.0,"class":"RateLimitExceededError","status_code":500,"error_code":"RATE_LIMIT_EXCEEDED","message":"x","warning":"w"}',
        b'{"protocol":"dataviz.service_rate_limit.v1","status":"oracle_error","class":"RateLimitExceededError","status_code":429,"error_code":"OTHER","message":"x"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_step_raw: r)
        with pytest.raises(bridge.RustServiceRateLimitError):
            bridge.consume_step_native(
                scope_key="k",
                tokens_before=1.0,
                last_update=1.0,
                capacity=1.0,
                refill_rate=1.0,
                requested_tokens=1.0,
                now=1.0,
            )

    deep = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1)
    with pytest.raises(bridge.RustServiceRateLimitError):
        bridge.parse_response(deep)

    with pytest.raises(bridge.RustServiceRateLimitError):
        bridge.parse_response(b" " * (bridge.MAX_RESPONSE_BYTES + 1))

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    with pytest.raises(bridge.RustServiceRateLimitError):
        bridge.validate_init_params_native(float("nan"), 10.0)
    with pytest.raises(bridge.RustServiceRateLimitError):
        bridge.consume_step_native(
            scope_key="k",
            tokens_before=1.0,
            last_update=1.0,
            capacity=1.0,
            refill_rate=1.0,
            requested_tokens=float("inf"),
            now=1.0,
        )

    original_max_request = bridge.MAX_REQUEST_BYTES
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustServiceRateLimitError, match="request budget"):
        RateLimiter()
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", original_max_request)

    for bad_input, expected_reason in (
        (
            b'{"protocol":"dataviz.service_rate_limit.v1","protocol":"dataviz.service_rate_limit.v1","op":"validate_init_params","default_requests_per_minute":60,"default_burst_capacity":10}',
            "json_duplicate_key",
        ),
        (
            b'{"protocol":"dataviz.service_rate_limit.v1","op":"validate_init_params","default_requests_per_minute":60,"default_burst_capacity":10}{}',
            "json_trailing_data",
        ),
        (
            b'{"protocol":"dataviz.service_rate_limit.v1","op":"validate_init_params","default_requests_per_minute":NaN,"default_burst_capacity":10}',
            "json_unexpected_token",
        ),
        (
            b'{"protocol":"dataviz.service_rate_limit.v1","op":"validate_init_params","default_requests_per_minute":1e9999,"default_burst_capacity":10}',
            "json_bad_number",
        ),
        (
            b'{"protocol":"dataviz.service_rate_limit.v1","op":"unknown_op"}',
            "unsupported_op",
        ),
        (
            b"{" + b" " * (bridge.MAX_REQUEST_BYTES + 8) + b"}",
            "input_budget",
        ),
    ):
        proc = subprocess.run(
            [str(BINARY)],
            input=bad_input,
            capture_output=True,
            check=True,
            timeout=10,
        )
        assert json.loads(proc.stdout.decode("utf-8")) == {
            "protocol": bridge.PROTOCOL,
            "status": "rejected",
            "reason": expected_reason,
        }


def test_configured_env_smoke() -> None:
    limiter = RateLimiter(default_requests_per_minute=60.0, default_burst_capacity=2.0)
    limiter.check_rate_limit("smoke-tenant")
    limiter.check_rate_limit("smoke-tenant")
    with pytest.raises(RateLimitExceededError) as exc_info:
        limiter.check_rate_limit("smoke-tenant")
    assert exc_info.value.status_code == 429
    assert exc_info.value.error_code == "RATE_LIMIT_EXCEEDED"
    limiter.reset()
    limiter.check_rate_limit("smoke-tenant")
