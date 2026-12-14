from __future__ import annotations

import ipaddress
import logging
import socket
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_ssrf.v1"
MODE_ENV = "DATAVIZ_SERVICE_SSRF_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_SSRF_BINARY"
MAX_REQUEST_BYTES = 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 16_384
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 100_000
TIMEOUT_SECONDS = 10.0

_VALIDATE_KEYS = frozenset({"protocol", "status", "allowed", "cleaned_url", "error_message"})
_BLOCKED_HOSTNAMES = frozenset(
    {
        "localhost",
        "loopback",
        "0",
        "0.0.0.0",
        "metadata.google.internal",
        "169.254.169.254",
        "metadata",
        "instance-data",
    }
)
_logger = logging.getLogger(__name__)


class RustServiceSsrfError(ValueError):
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
    "rust_service_ssrf",
    "Service SSRF",
    RustServiceSsrfError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-ssrf", BINARY_ENV, RustServiceSsrfError, "Service SSRF"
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
    if status == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str_collection(values: set[str] | tuple[str, ...] | list[str], name: str) -> list[str]:
    if not isinstance(values, (set, frozenset, tuple, list)) or len(values) > MAX_ITEMS:
        raise RustServiceSsrfError(f"Service SSRF {name} must be a collection of str.")
    out: list[str] = []
    for item in values:
        if type(item) is not str:
            raise RustServiceSsrfError(f"Service SSRF {name} items must be str.")
        out.append(item.lower())
    return sorted(out)


def _prepare_request(
    url: Any,
    *,
    allowed_schemes: set[str] | tuple[str, ...] | list[str],
    allowed_domains: set[str] | tuple[str, ...] | list[str] | None,
    allow_dns: bool,
) -> dict[str, Any]:
    from apps.dataviz_service.security.ssrf import SSRFError

    if type(allow_dns) is not bool:
        raise RustServiceSsrfError("Service SSRF allow_dns must be a bool.")
    schemes_list = _require_str_collection(allowed_schemes, "allowed_schemes")
    schemes_set = set(schemes_list)
    domains_list: list[str] | None = None
    domains_set: set[str] | None = None
    if allowed_domains is not None:
        domains_list = _require_str_collection(allowed_domains, "allowed_domains")
        domains_set = set(domains_list)

    if not isinstance(url, str) or not url.strip():
        return {
            "protocol": PROTOCOL,
            "op": "validate_url",
            "url": None if not isinstance(url, str) else url,
            "parsed_scheme": None,
            "parsed_hostname": None,
            "resolved_ips": None,
            "allowed_schemes": schemes_list,
            "allowed_domains": domains_list,
        }

    cleaned_url = url.strip()
    parsed = urlparse(cleaned_url)
    parsed_scheme = parsed.scheme
    parsed_hostname = parsed.hostname
    resolved_ips: list[str] | None = None

    if allow_dns and parsed_scheme.lower() in schemes_set and parsed_hostname:
        hostname_lower = parsed_hostname.strip().rstrip(".").lower()
        is_blocked_host = (
            hostname_lower in _BLOCKED_HOSTNAMES
            or hostname_lower.endswith(".local")
            or hostname_lower.endswith(".internal")
        )
        is_allowed_domain = domains_set is None or any(
            hostname_lower == domain or hostname_lower.endswith(f".{domain}")
            for domain in domains_set
        )
        if not is_blocked_host and is_allowed_domain:
            try:
                ipaddress.ip_address(hostname_lower)
            except ValueError:
                try:
                    addr_info = socket.getaddrinfo(hostname_lower, None)
                except socket.gaierror as exc:
                    raise SSRFError("DNS resolution failed for target host.") from exc
                resolved_ips = [str(item[4][0]) for item in addr_info]

    return {
        "protocol": PROTOCOL,
        "op": "validate_url",
        "url": url,
        "parsed_scheme": parsed_scheme,
        "parsed_hostname": parsed_hostname,
        "resolved_ips": resolved_ips,
        "allowed_schemes": schemes_list,
        "allowed_domains": domains_list,
    }


def validate_url_native(
    url: Any,
    *,
    allowed_schemes: set[str] | tuple[str, ...] | list[str] = ("http", "https"),
    allowed_domains: set[str] | tuple[str, ...] | list[str] | None = None,
    allow_dns: bool = False,
) -> str:
    from apps.dataviz_service.security.ssrf import SSRFError

    request = _prepare_request(
        url,
        allowed_schemes=allowed_schemes,
        allowed_domains=allowed_domains,
        allow_dns=allow_dns,
    )
    response = _execute(request)
    if set(response) != _VALIDATE_KEYS:
        raise RustServiceSsrfError("Service SSRF response shape is invalid.")
    allowed = response["allowed"]
    cleaned_url = response["cleaned_url"]
    error_message = response["error_message"]
    if type(allowed) is not bool:
        raise RustServiceSsrfError("Service SSRF allowed flag must be a bool.")
    if allowed:
        if type(cleaned_url) is not str or error_message is not None:
            raise RustServiceSsrfError("Service SSRF allowed response shape is invalid.")
        return cleaned_url
    if type(error_message) is not str or cleaned_url is not None:
        raise RustServiceSsrfError("Service SSRF error response shape is invalid.")
    raise SSRFError(error_message)


def dispatch_validate_url(
    url: str,
    *,
    allowed_schemes: set[str],
    allowed_domains: set[str] | None,
    allow_dns: bool,
    oracle: Callable[[str], str],
) -> str:
    from apps.dataviz_service.security.ssrf import SSRFError

    return _BRIDGE.dispatch(
        configured_mode(),
        lambda: oracle(url),
        lambda: validate_url_native(
            url,
            allowed_schemes=allowed_schemes,
            allowed_domains=allowed_domains,
            allow_dns=allow_dns,
        ),
        policy=ShadowPolicy(compared_errors=(SSRFError,), error_attrs=("message", "status_code", "error_code")),
        equivalent=lambda native, original: type(native) is str and native == original,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceSsrfError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_validate_url",
    "parse_response",
    "validate_url_native",
]
