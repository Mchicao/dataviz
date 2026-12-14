from __future__ import annotations

import json
import logging
import socket
import subprocess
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import rust_ssrf as bridge
from apps.dataviz_service.security.ssrf import SSRFBoundary, SSRFError
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[3]
BINARY = (
    workspace_binary("dataviz-service-ssrf")
)
LOGGER = "apps.dataviz_service.security.rust_ssrf"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release service-ssrf worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_allowed_parity(
    monkeypatch: pytest.MonkeyPatch,
    boundary: SSRFBoundary,
    url: Any,
) -> str:
    expected = boundary._validate_url_python(url)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    native = boundary.validate_url(url)
    assert native == expected
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    shadowed = boundary.validate_url(url)
    assert shadowed == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    defaulted = boundary.validate_url(url)
    assert defaulted == expected
    return expected


def _assert_blocked_parity(
    monkeypatch: pytest.MonkeyPatch,
    boundary: SSRFBoundary,
    url: Any,
) -> SSRFError:
    with pytest.raises(SSRFError) as py_exc_info:
        boundary._validate_url_python(url)
    py_exc = py_exc_info.value

    for mode in ("rust", "shadow", "python"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with pytest.raises(SSRFError) as mode_exc_info:
            boundary.validate_url(url)
        mode_exc = mode_exc_info.value
        assert mode_exc.status_code == py_exc.status_code == 400
        assert mode_exc.error_code == py_exc.error_code == "SSRF_VIOLATION"
        assert mode_exc.message == py_exc.message

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return py_exc


@pytest.mark.parametrize(
    "url",
    [
        "https://api.example.com/v1/query",
        "  http://93.184.216.34:8080/health  ",
        "https://[2606:2800:220:1:248:1893:25c8:1946]/path",
        "https://172.15.255.254/ok",
        "https://172.32.0.1/ok",
        "https://[fbff::1]/ok",
        "https://[fe00::1]/ok",
        "https://[fec0::1]/ok",
    ],
)
def test_public_urls_allowed_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    url: str,
) -> None:
    boundary = SSRFBoundary()
    result = _assert_allowed_parity(monkeypatch, boundary, url)
    assert result == url.strip()


@pytest.mark.parametrize(
    "bad_input",
    [
        "",
        "   \t\n  ",
        None,
        123,
        ["https://example.com"],
    ],
)
def test_empty_and_non_str_urls_fail_with_ssrf_error_parity(
    monkeypatch: pytest.MonkeyPatch,
    bad_input: Any,
) -> None:
    boundary = SSRFBoundary()
    exc = _assert_blocked_parity(monkeypatch, boundary, bad_input)
    assert exc.message == "URL must not be empty."


@pytest.mark.parametrize(
    "url",
    [
        "ftp://example.com/file.csv",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "gopher://127.0.0.1:6379/_INFO",
        "example.com/no-scheme",
    ],
)
def test_forbidden_schemes_parity(
    monkeypatch: pytest.MonkeyPatch,
    url: str,
) -> None:
    boundary = SSRFBoundary()
    exc = _assert_blocked_parity(monkeypatch, boundary, url)
    assert "Forbidden URL scheme" in exc.message


def test_custom_scheme_allowlist_case_insensitive(monkeypatch: pytest.MonkeyPatch) -> None:
    boundary = SSRFBoundary(allowed_schemes=("HTTPS", "s3"))
    assert _assert_allowed_parity(monkeypatch, boundary, "s3://bucket.example.com/key") == (
        "s3://bucket.example.com/key"
    )
    _assert_blocked_parity(monkeypatch, boundary, "http://93.184.216.34/")


def test_unparseable_hostname_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    boundary = SSRFBoundary()
    exc = _assert_blocked_parity(monkeypatch, boundary, "https:///no-host")
    assert exc.message == "URL hostname could not be parsed."


@pytest.mark.parametrize(
    "host",
    [
        "localhost",
        "LOCALHOST.",
        "loopback",
        "0",
        "0.0.0.0",
        "metadata.google.internal",
        "169.254.169.254",
        "metadata",
        "instance-data",
        "printer.local",
        "service.internal",
        "API.INTERNAL.",
    ],
)
def test_blocked_hostnames_parity(
    monkeypatch: pytest.MonkeyPatch,
    host: str,
) -> None:
    boundary = SSRFBoundary()
    exc = _assert_blocked_parity(monkeypatch, boundary, f"http://{host}/secret")
    assert exc.message == "Forbidden destination host."


def test_domain_allowlist_exact_subdomain_and_suffix_confusion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    boundary = SSRFBoundary(allowed_domains={"Example.COM"})
    assert _assert_allowed_parity(monkeypatch, boundary, "https://example.com/a") == (
        "https://example.com/a"
    )
    assert _assert_allowed_parity(monkeypatch, boundary, "https://sub.api.example.com./b") == (
        "https://sub.api.example.com./b"
    )
    for denied in (
        "https://notexample.com/",
        "https://evil-example.com/",
        "https://example.com.attacker.org/",
    ):
        exc = _assert_blocked_parity(monkeypatch, boundary, denied)
        assert exc.message == "Host not permitted by destination allowlist."

    empty_allowlist = SSRFBoundary(allowed_domains=set())
    assert _assert_allowed_parity(monkeypatch, empty_allowlist, "https://any.example.org/") == (
        "https://any.example.org/"
    )


@pytest.mark.parametrize(
    ("ip_host", "expected_ip_in_msg"),
    [
        ("0.1.2.3", "0.1.2.3"),
        ("127.0.0.1", "127.0.0.1"),
        ("127.255.255.254", "127.255.255.254"),
        ("10.0.0.1", "10.0.0.1"),
        ("172.16.0.1", "172.16.0.1"),
        ("172.31.255.254", "172.31.255.254"),
        ("192.168.1.10", "192.168.1.10"),
        ("169.254.1.1", "169.254.1.1"),
        ("224.0.0.1", "224.0.0.1"),
        ("240.0.0.1", "240.0.0.1"),
        ("255.255.255.255", "255.255.255.255"),
        ("[::1]", "::1"),
        ("[::]", "::"),
        ("[fc00::1]", "fc00::1"),
        ("[fd12:3456::1]", "fd12:3456::1"),
        ("[fe80::1]", "fe80::1"),
        ("[febf::1]", "febf::1"),
        ("[fe80::1%eth0]", "fe80::1%eth0"),
        ("[::ffff:127.0.0.1]", "127.0.0.1"),
        ("[::ffff:10.20.30.40]", "10.20.30.40"),
        ("[::ffff:8.8.8.8]", "::ffff:8.8.8.8"),
        ("[64:ff9b::127.0.0.1]", "64:ff9b::7f00:1"),
        ("[64:ff9b::8.8.8.8]", "64:ff9b::808:808"),
    ],
)
def test_blocked_cidrs_and_ipv6_mappings_parity(
    monkeypatch: pytest.MonkeyPatch,
    ip_host: str,
    expected_ip_in_msg: str,
) -> None:
    boundary = SSRFBoundary()
    exc = _assert_blocked_parity(monkeypatch, boundary, f"http://{ip_host}/")
    assert exc.message == f"Destination IP '{expected_ip_in_msg}' is in a restricted range."


def test_dns_resolution_public_private_mapped_and_failures(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    boundary = SSRFBoundary(allow_dns_resolution=True)
    calls: list[str] = []

    def fake_getaddrinfo_public(host: str, _port: Any) -> list[tuple[Any, ...]]:
        calls.append(host)
        return [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("93.184.216.34", 0))]

    monkeypatch.setattr(socket, "getaddrinfo", fake_getaddrinfo_public)
    assert _assert_allowed_parity(monkeypatch, boundary, "https://public.example.com/data") == (
        "https://public.example.com/data"
    )
    assert len(calls) >= 3

    def fake_getaddrinfo_mixed(_host: str, _port: Any) -> list[tuple[Any, ...]]:
        return [
            (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("93.184.216.34", 0)),
            (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("10.0.0.5", 0)),
        ]

    monkeypatch.setattr(socket, "getaddrinfo", fake_getaddrinfo_mixed)
    exc_mixed = _assert_blocked_parity(monkeypatch, boundary, "https://rebind.example.com/")
    assert exc_mixed.message == "Destination IP '10.0.0.5' is in a restricted range."

    def fake_getaddrinfo_mapped_v6(_host: str, _port: Any) -> list[tuple[Any, ...]]:
        return [(socket.AF_INET6, socket.SOCK_STREAM, 6, "", ("::ffff:127.0.0.1", 0, 0, 0))]

    monkeypatch.setattr(socket, "getaddrinfo", fake_getaddrinfo_mapped_v6)
    exc_mapped = _assert_blocked_parity(monkeypatch, boundary, "https://v6.example.com/")
    assert exc_mapped.message == "Destination IP '127.0.0.1' is in a restricted range."

    def fake_getaddrinfo_nat64(_host: str, _port: Any) -> list[tuple[Any, ...]]:
        return [(socket.AF_INET6, socket.SOCK_STREAM, 6, "", ("64:ff9b::192.168.1.1", 0, 0, 0))]

    monkeypatch.setattr(socket, "getaddrinfo", fake_getaddrinfo_nat64)
    exc_nat64 = _assert_blocked_parity(monkeypatch, boundary, "https://nat64.example.com/")
    assert exc_nat64.message == "Destination IP '64:ff9b::c0a8:101' is in a restricted range."

    def fake_getaddrinfo_error(_host: str, _port: Any) -> list[tuple[Any, ...]]:
        raise socket.gaierror("NXDOMAIN")

    monkeypatch.setattr(socket, "getaddrinfo", fake_getaddrinfo_error)
    exc_dns = _assert_blocked_parity(monkeypatch, boundary, "https://missing.example.com/")
    assert exc_dns.message == "DNS resolution failed for target host."


def test_dns_not_called_when_rejected_earlier_or_ip_literal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def boom(_host: str, _port: Any) -> list[tuple[Any, ...]]:
        raise AssertionError("socket.getaddrinfo must not be called")

    monkeypatch.setattr(socket, "getaddrinfo", boom)
    boundary = SSRFBoundary(allowed_domains={"allowed.com"}, allow_dns_resolution=True)
    _assert_blocked_parity(monkeypatch, boundary, "ftp://allowed.com/")
    _assert_blocked_parity(monkeypatch, boundary, "https://metadata.google.internal/")
    _assert_blocked_parity(monkeypatch, boundary, "https://denied.com/")

    ip_boundary = SSRFBoundary(allow_dns_resolution=True)
    _assert_blocked_parity(monkeypatch, ip_boundary, "http://127.0.0.1/")
    assert _assert_allowed_parity(monkeypatch, ip_boundary, "https://93.184.216.34/") == (
        "https://93.184.216.34/"
    )


def test_shadow_mode_logging_and_no_url_leak(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    boundary = SSRFBoundary()
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")

    secret_url = "https://api.example.com/token-secret-path"
    assert boundary.validate_url(secret_url) == secret_url
    assert [r.getMessage() for r in caplog.records] == ["rust_service_ssrf status=match"]
    assert "api.example.com" not in caplog.text
    assert "token-secret-path" not in caplog.text

    caplog.clear()
    blocked_url = "http://127.0.0.1/admin-secret"
    with pytest.raises(SSRFError):
        boundary.validate_url(blocked_url)
    bridge_messages = [r.getMessage() for r in caplog.records if r.name == LOGGER]
    assert bridge_messages == ["rust_service_ssrf status=match"]
    assert "127.0.0.1" not in "\n".join(bridge_messages)
    assert "admin-secret" not in caplog.text

    caplog.clear()
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY.parent / "missing.exe"))
    assert boundary.validate_url(secret_url) == secret_url
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        "rust_service_ssrf status=rejected"
    ]

    caplog.clear()
    monkeypatch.setattr(
        bridge,
        "validate_url_native",
        lambda *_args, **_kwargs: "https://different.example.com/",
    )
    assert boundary.validate_url(secret_url) == secret_url
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        "rust_service_ssrf status=mismatch"
    ]


def test_shadow_mode_python_error_status(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")

    def boom(_url: str) -> str:
        raise RuntimeError("unexpected oracle failure")

    with pytest.raises(RuntimeError, match="unexpected oracle failure"):
        bridge.dispatch_validate_url(
            "https://example.com/",
            allowed_schemes={"http", "https"},
            allowed_domains=None,
            allow_dns=False,
            oracle=boom,
        )
    assert [r.getMessage() for r in caplog.records] == ["rust_service_ssrf status=python_error"]


def test_fail_closed_mode_and_binary_guards(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    boundary = SSRFBoundary()
    monkeypatch.setenv(bridge.MODE_ENV, "invalid-mode")
    with pytest.raises(bridge.RustServiceSsrfError):
        boundary.validate_url("https://example.com/")

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, "")
    with pytest.raises(bridge.RustServiceSsrfError):
        boundary.validate_url("https://example.com/")

    monkeypatch.setenv(bridge.BINARY_ENV, "relative/path/worker.exe")
    with pytest.raises(bridge.RustServiceSsrfError):
        boundary.validate_url("https://example.com/")

    not_exe = tmp_path / "worker.bin"
    not_exe.write_bytes(b"")
    monkeypatch.setenv(bridge.BINARY_ENV, str(not_exe))
    with pytest.raises(bridge.RustServiceSsrfError):
        boundary.validate_url("https://example.com/")

    missing_exe = tmp_path / "missing.exe"
    monkeypatch.setenv(bridge.BINARY_ENV, str(missing_exe))
    with pytest.raises(bridge.RustServiceSsrfError):
        boundary.validate_url("https://example.com/")


def test_rust_worker_direct_protocol_and_budget_rejections() -> None:
    bad_dup = (
        b'{"protocol":"dataviz.service_ssrf.v1","protocol":"dataviz.service_ssrf.v1",'
        b'"op":"validate_url"}'
    )
    proc = subprocess.run(
        [str(BINARY)],
        input=bad_dup,
        capture_output=True,
        check=True,
        timeout=10,
    )
    parsed = json.loads(proc.stdout.decode("utf-8"))
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    bad_op = json.dumps(
        {
            "protocol": bridge.PROTOCOL,
            "op": "unknown_op",
        }
    ).encode("utf-8")
    proc_op = subprocess.run(
        [str(BINARY)],
        input=bad_op,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_op.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "unsupported_op",
    }

    oversized = b"{" + b" " * (bridge.MAX_REQUEST_BYTES + 8) + b"}"
    proc_big = subprocess.run(
        [str(BINARY)],
        input=oversized,
        capture_output=True,
        check=True,
        timeout=10,
    )
    assert json.loads(proc_big.stdout.decode("utf-8")) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "input_budget",
    }
