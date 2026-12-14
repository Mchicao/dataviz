from __future__ import annotations

import json
import logging
import subprocess
from collections.abc import Sequence
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import cors_host
from apps.dataviz_service.security import rust_cors_host as bridge
from apps.dataviz_service.security.cors_host import CorsHostBoundary, CorsHostError
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = (
    workspace_binary("dataviz-service-cors-host")
)
BRIDGE_LOGGER = "apps.dataviz_service.security.rust_cors_host"
CORS_LOGGER = "dataviz_service.security.cors_host"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-cors-host worker first"
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_origin_allowed_parity(
    monkeypatch: pytest.MonkeyPatch,
    origin: Any,
    allowed_origins: Sequence[str],
) -> str:
    expected = cors_host._validate_origin_python(origin, allowed_origins)
    for mode in ("rust", "shadow", "python"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        assert CorsHostBoundary.validate_origin(origin, allowed_origins) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    assert CorsHostBoundary.validate_origin(origin, allowed_origins) == expected
    return expected


def _assert_origin_blocked_parity(
    monkeypatch: pytest.MonkeyPatch,
    origin: Any,
    allowed_origins: Sequence[str],
) -> CorsHostError:
    with pytest.raises(CorsHostError) as py_exc_info:
        cors_host._validate_origin_python(origin, allowed_origins)
    py_exc = py_exc_info.value

    for mode in ("rust", "shadow", "python"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with pytest.raises(CorsHostError) as mode_exc_info:
            CorsHostBoundary.validate_origin(origin, allowed_origins)
        mode_exc = mode_exc_info.value
        assert mode_exc.status_code == py_exc.status_code == 403
        assert mode_exc.error_code == py_exc.error_code == "INVALID_CORS_OR_HOST"
        assert mode_exc.message == py_exc.message

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return py_exc


def _assert_host_allowed_parity(
    monkeypatch: pytest.MonkeyPatch,
    host: Any,
    allowed_hosts: Sequence[str],
) -> str:
    expected = cors_host._validate_host_python(host, allowed_hosts)
    for mode in ("rust", "shadow", "python"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        assert CorsHostBoundary.validate_host(host, allowed_hosts) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    assert CorsHostBoundary.validate_host(host, allowed_hosts) == expected
    return expected


def _assert_host_blocked_parity(
    monkeypatch: pytest.MonkeyPatch,
    host: Any,
    allowed_hosts: Sequence[str],
) -> CorsHostError:
    with pytest.raises(CorsHostError) as py_exc_info:
        cors_host._validate_host_python(host, allowed_hosts)
    py_exc = py_exc_info.value

    for mode in ("rust", "shadow", "python"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with pytest.raises(CorsHostError) as mode_exc_info:
            CorsHostBoundary.validate_host(host, allowed_hosts)
        mode_exc = mode_exc_info.value
        assert mode_exc.status_code == py_exc.status_code == 403
        assert mode_exc.error_code == py_exc.error_code == "INVALID_CORS_OR_HOST"
        assert mode_exc.message == py_exc.message

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return py_exc


@pytest.mark.parametrize(
    ("origin", "allowed"),
    [
        ("https://app.dataviz.io", ["https://app.dataviz.io"]),
        ("  \thttps://app.dataviz.io\x1c\x1f  ", ("https://app.dataviz.io",)),
        ("\r\nhttps://app.dataviz.io\r\n", ["https://app.dataviz.io"]),
        ("http://localhost:3000", ["https://app.dataviz.io", "http://localhost:3000"]),
    ],
)
def test_origin_allowed_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    origin: str,
    allowed: Sequence[str],
) -> None:
    result = _assert_origin_allowed_parity(monkeypatch, origin, allowed)
    assert result == origin.strip()


@pytest.mark.parametrize(
    ("origin", "allowed", "expected_msg"),
    [
        ("", ["https://app.dataviz.io"], "Origin header must not be empty."),
        ("   \t\n\x1c  ", ["https://app.dataviz.io"], "Origin header must not be empty."),
        (None, ["https://app.dataviz.io"], "Origin header must not be empty."),
        (123, ["https://app.dataviz.io"], "Origin header must not be empty."),
        (b"https://app.dataviz.io", ["https://app.dataviz.io"], "Origin header must not be empty."),
        (
            "https://app.dataviz.io\r\nX-Injected: 1",
            ["https://app.dataviz.io"],
            "CRLF characters in header are forbidden.",
        ),
        (
            "https://app.dataviz.io\nEvil: true",
            ["https://app.dataviz.io"],
            "CRLF characters in header are forbidden.",
        ),
        (
            "HTTPS://app.dataviz.io",
            ["https://app.dataviz.io"],
            "Origin is not allowed by CORS policy.",
        ),
        (
            "https://evil.example.com",
            ["https://app.dataviz.io"],
            "Origin is not allowed by CORS policy.",
        ),
        (
            "https://app.dataviz.io",
            [],
            "Origin is not allowed by CORS policy.",
        ),
    ],
)
def test_origin_rejected_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    origin: Any,
    allowed: Sequence[str],
    expected_msg: str,
) -> None:
    exc = _assert_origin_blocked_parity(monkeypatch, origin, allowed)
    assert exc.message == expected_msg


@pytest.mark.parametrize(
    ("host", "allowed"),
    [
        ("api.dataviz.io", ["api.dataviz.io"]),
        ("API.DATAVIZ.IO", ["api.dataviz.io"]),
        ("Api.Dataviz.Io:8443", ("API.DATAVIZ.IO",)),
        ("App.Example.COM:8443", ["app.example.com:8443"]),
        ("\n\x1capi.dataviz.io:443\r\x1f", ["api.dataviz.io"]),
        ("[::1]:8443", ["[::1]:8443"]),
    ],
)
def test_host_allowed_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    host: str,
    allowed: Sequence[str],
) -> None:
    result = _assert_host_allowed_parity(monkeypatch, host, allowed)
    assert result == host.strip()


@pytest.mark.parametrize(
    ("host", "allowed", "expected_msg"),
    [
        ("", ["api.dataviz.io"], "Host header must not be empty."),
        ("   \t\n\x1c  ", ["api.dataviz.io"], "Host header must not be empty."),
        ("   ", ["api.dataviz.io"], "Host header must not be empty."),
        (None, ["api.dataviz.io"], "Host header must not be empty."),
        (42, ["api.dataviz.io"], "Host header must not be empty."),
        (b"api.dataviz.io", ["api.dataviz.io"], "Host header must not be empty."),
        (
            "api.dataviz.io\r\nX-Injected: 1",
            ["api.dataviz.io"],
            "CRLF characters in Host header are forbidden.",
        ),
        (
            "api.dataviz.io\rEvil: 1",
            ["api.dataviz.io"],
            "CRLF characters in Host header are forbidden.",
        ),
        (
            " api.dataviz.io ",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "\tapi.dataviz.io",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "attacker@api.dataviz.io",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "api.dataviz.io/admin",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "api.dataviz.io\\admin",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "api.dataviz.io evil.com",
            ["api.dataviz.io"],
            "Host header contains forbidden characters (@, /, \\, or space).",
        ),
        (
            "app.example.com:9000",
            ["app.example.com:8443"],
            "Host header is not in the trusted host list.",
        ),
        (
            "evil.example.com:8443",
            ["api.dataviz.io"],
            "Host header is not in the trusted host list.",
        ),
        (
            "api.dataviz.io",
            [],
            "Host header is not in the trusted host list.",
        ),
    ],
)
def test_host_rejected_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    host: Any,
    allowed: Sequence[str],
    expected_msg: str,
) -> None:
    exc = _assert_host_blocked_parity(monkeypatch, host, allowed)
    assert exc.message == expected_msg


def test_warning_log_parity_and_shadow_dedup(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    warning_cases = [
        ("origin", "https://app.dataviz.io\r\nX: 1", ["https://app.dataviz.io"]),
        ("origin", "https://blocked.example", ["https://app.dataviz.io"]),
        ("host", "api.dataviz.io\r\nX: 1", ["api.dataviz.io"]),
        ("host", "user@api.dataviz.io", ["api.dataviz.io"]),
        ("host", "blocked.example:8443", ["api.dataviz.io"]),
    ]

    for kind, header, allowed in warning_cases:
        caplog.clear()
        monkeypatch.setenv(bridge.MODE_ENV, "python")
        with caplog.at_level(logging.WARNING, logger=CORS_LOGGER):
            with pytest.raises(CorsHostError):
                if kind == "origin":
                    CorsHostBoundary.validate_origin(header, allowed)
                else:
                    CorsHostBoundary.validate_host(header, allowed)
        py_warnings = [r.getMessage() for r in caplog.records if r.name == CORS_LOGGER]
        assert len(py_warnings) == 1

        caplog.clear()
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with caplog.at_level(logging.WARNING, logger=CORS_LOGGER):
            with pytest.raises(CorsHostError):
                if kind == "origin":
                    CorsHostBoundary.validate_origin(header, allowed)
                else:
                    CorsHostBoundary.validate_host(header, allowed)
        rust_warnings = [r.getMessage() for r in caplog.records if r.name == CORS_LOGGER]
        assert rust_warnings == py_warnings

        caplog.clear()
        monkeypatch.setenv(bridge.MODE_ENV, "shadow")
        with caplog.at_level(logging.WARNING, logger=CORS_LOGGER):
            with pytest.raises(CorsHostError):
                if kind == "origin":
                    CorsHostBoundary.validate_origin(header, allowed)
                else:
                    CorsHostBoundary.validate_host(header, allowed)
        shadow_warnings = [r.getMessage() for r in caplog.records if r.name == CORS_LOGGER]
        assert shadow_warnings == py_warnings

    caplog.clear()
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with caplog.at_level(logging.WARNING, logger=CORS_LOGGER):
            with pytest.raises(CorsHostError):
                CorsHostBoundary.validate_origin("", ["https://app.dataviz.io"])
            with pytest.raises(CorsHostError):
                CorsHostBoundary.validate_host("   ", ["api.dataviz.io"])
        assert [r for r in caplog.records if r.name == CORS_LOGGER] == []


def test_bridge_rejects_bad_json_shapes_and_budgets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","result":"a","result":"b"}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","result":"a"}{}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","n":NaN}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","n":Infinity}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","n":1e9999}',
        b'{"protocol":"wrong","status":"ok","result":"https://app.dataviz.io"}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","extra":1}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"ok","result":123}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"oracle_error","class":"CorsHostError","status_code":500,"error_code":"INVALID_CORS_OR_HOST","message":"x"}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"oracle_error","class":"CorsHostError","status_code":403,"error_code":"OTHER","message":"x"}',
        b'{"protocol":"dataviz.service_cors_host.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustServiceCorsHostError):
            CorsHostBoundary.validate_origin("https://app.dataviz.io", ["https://app.dataviz.io"])

    deep = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (bridge.MAX_RESPONSE_DEPTH + 1)
    with pytest.raises(bridge.RustServiceCorsHostError):
        bridge.parse_response(deep)

    with pytest.raises(bridge.RustServiceCorsHostError):
        bridge.parse_response(b" " * (bridge.MAX_RESPONSE_BYTES + 1))

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(bridge.RustServiceCorsHostError, match="request budget"):
        CorsHostBoundary.validate_origin("https://app.dataviz.io", ["https://app.dataviz.io"])

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 1024 * 1024)
    bad_hosts: Any = ["api.dataviz.io", 123]
    with pytest.raises(bridge.RustServiceCorsHostError):
        bridge.validate_host_native("api.dataviz.io", bad_hosts)


def test_rust_worker_direct_protocol_and_budget_rejections() -> None:
    for bad_input, expected_reason in (
        (
            b'{"protocol":"dataviz.service_cors_host.v1","protocol":"dataviz.service_cors_host.v1","op":"validate_origin","origin":"https://a.test","allowed_origins":[]}',
            "json_duplicate_key",
        ),
        (
            b'{"protocol":"dataviz.service_cors_host.v1","op":"validate_origin","origin":"https://a.test","allowed_origins":[]}{}',
            "json_trailing_data",
        ),
        (
            b'{"protocol":"dataviz.service_cors_host.v1","op":"validate_origin","origin":NaN,"allowed_origins":[]}',
            "json_unexpected_token",
        ),
        (
            b'{"protocol":"dataviz.service_cors_host.v1","op":"unknown_op"}',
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
    assert (
        CorsHostBoundary.validate_origin("  https://app.dataviz.io  ", ["https://app.dataviz.io"])
        == "https://app.dataviz.io"
    )
    assert CorsHostBoundary.validate_host("API.DATAVIZ.IO:8443", ["api.dataviz.io"]) == (
        "API.DATAVIZ.IO:8443"
    )
    with pytest.raises(CorsHostError) as exc_info:
        CorsHostBoundary.validate_host("evil.dataviz.io", ["api.dataviz.io"])
    assert exc_info.value.status_code == 403
    assert exc_info.value.error_code == "INVALID_CORS_OR_HOST"
