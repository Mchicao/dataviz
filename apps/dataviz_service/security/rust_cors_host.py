from __future__ import annotations

import logging
import time
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any, NoReturn

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_cors_host.v1"
MODE_ENV = "DATAVIZ_SERVICE_CORS_HOST_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_CORS_HOST_BINARY"
MAX_REQUEST_BYTES = 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 16_384
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 100_000
TIMEOUT_SECONDS = 10.0

_ORACLE_ERROR_KEYS = frozenset(
    {"protocol", "status", "class", "status_code", "error_code", "message"}
)
_OK_KEYS = frozenset({"protocol", "status", "result"})
_logger = logging.getLogger(__name__)


class RustServiceCorsHostError(ValueError):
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
    "rust_service_cors_host",
    "Service CORS/Host",
    RustServiceCorsHostError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-cors-host", BINARY_ENV, RustServiceCorsHostError, "Service CORS/Host",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _emit_cors_host_warning(
    message: str,
    *,
    raw_header: str | None,
    allowed_values: list[str],
) -> None:
    cors_logger = logging.getLogger("dataviz_service.security.cors_host")
    if message == "CRLF characters in header are forbidden.":
        cors_logger.warning("CorsHost boundary: CRLF detected in Origin header")
    elif message == "Origin is not allowed by CORS policy." and raw_header is not None:
        cors_logger.warning(
            "CorsHost boundary: Origin '%s' not in allowed set %s",
            raw_header.strip(),
            set(allowed_values),
        )
    elif message == "CRLF characters in Host header are forbidden.":
        cors_logger.warning("CorsHost boundary: CRLF detected in Host header")
    elif (
        message == "Host header contains forbidden characters (@, /, \\, or space)."
        and raw_header is not None
    ):
        cors_logger.warning(
            "CorsHost boundary: malformed or injection payload in Host header '%s'",
            raw_header,
        )
    elif message == "Host header is not in the trusted host list." and raw_header is not None:
        cors_logger.warning(
            "CorsHost boundary: Host '%s' not in trusted host set",
            raw_header.strip(),
        )


def _raise_oracle_error(
    message: str,
    *,
    raw_header: str | None,
    allowed_values: list[str],
    emit_warnings: bool,
) -> NoReturn:
    from apps.dataviz_service.security.cors_host import CorsHostError

    if emit_warnings:
        _emit_cors_host_warning(
            message,
            raw_header=raw_header,
            allowed_values=allowed_values,
        )
    raise CorsHostError(message)


def _execute(
    request: dict[str, Any],
    *,
    raw_header: str | None,
    allowed_values: list[str],
    emit_warnings: bool,
) -> str:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        if set(response) != _OK_KEYS or type(response["result"]) is not str:
            raise RustServiceCorsHostError("Service CORS/Host response shape is invalid.")
        return response["result"]
    if status == "oracle_error" and set(response) == _ORACLE_ERROR_KEYS:
        if (
            response["class"] == "CorsHostError"
            and type(response["status_code"]) is int
            and response["status_code"] == 403
            and response["error_code"] == "INVALID_CORS_OR_HOST"
            and type(response["message"]) is str
        ):
            _raise_oracle_error(
                response["message"],
                raw_header=raw_header,
                allowed_values=allowed_values,
                emit_warnings=emit_warnings,
            )
    _BRIDGE.rejected(response)


def _serialize_opt_str(value: Any) -> str | None:
    if type(value) is str:
        return value
    if isinstance(value, str):
        return str(value)
    return None


def _require_str_sequence(values: Any, name: str) -> list[str]:
    if not isinstance(values, (Sequence, set, frozenset)) or isinstance(
        values, (str, bytes, bytearray)
    ):
        raise RustServiceCorsHostError(f"Service CORS/Host {name} must be a sequence of str.")
    items = list(values)
    if len(items) > MAX_ITEMS:
        raise RustServiceCorsHostError(f"Service CORS/Host {name} exceeds item budget.")
    out: list[str] = []
    for item in items:
        if not isinstance(item, str):
            raise RustServiceCorsHostError(
                f"Service CORS/Host {name} entries must be str."
            )
        out.append(item if type(item) is str else str(item))
    return out


def validate_origin_native(
    origin: Any,
    allowed_origins: Sequence[str],
    *,
    emit_warnings: bool = True,
) -> str:
    raw_origin = _serialize_opt_str(origin)
    allowed_list = _require_str_sequence(allowed_origins, "allowed_origins")
    return _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_origin",
            "origin": raw_origin,
            "allowed_origins": allowed_list,
        },
        raw_header=raw_origin,
        allowed_values=allowed_list,
        emit_warnings=emit_warnings,
    )


def validate_host_native(
    host: Any,
    allowed_hosts: Sequence[str],
    *,
    emit_warnings: bool = True,
) -> str:
    raw_host = _serialize_opt_str(host)
    allowed_list = _require_str_sequence(allowed_hosts, "allowed_hosts")
    return _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_host",
            "host": raw_host,
            "allowed_hosts": allowed_list,
        },
        raw_header=raw_host,
        allowed_values=allowed_list,
        emit_warnings=emit_warnings,
    )


def _dispatch(
    oracle_call: Callable[[], str],
    native_call: Callable[[bool], str],
) -> str:
    from apps.dataviz_service.security.cors_host import CorsHostError

    return _BRIDGE.dispatch(
        configured_mode(),
        oracle_call,
        lambda: native_call(True),
        shadow_native=lambda: native_call(False),
        policy=ShadowPolicy(compared_errors=(CorsHostError,), error_attrs=("message", "status_code", "error_code")),
        equivalent=lambda native, original: type(native) is str and native == original,
    )


def dispatch_validate_origin(
    origin: str,
    allowed_origins: Sequence[str],
    oracle: Callable[[str, Sequence[str]], str],
) -> str:
    return _dispatch(
        lambda: oracle(origin, allowed_origins),
        lambda emit_warnings: validate_origin_native(
            origin, allowed_origins, emit_warnings=emit_warnings
        ),
    )


def dispatch_validate_host(
    host: str,
    allowed_hosts: Sequence[str],
    oracle: Callable[[str, Sequence[str]], str],
) -> str:
    return _dispatch(
        lambda: oracle(host, allowed_hosts),
        lambda emit_warnings: validate_host_native(
            host, allowed_hosts, emit_warnings=emit_warnings
        ),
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
    "RustServiceCorsHostError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_validate_host",
    "dispatch_validate_origin",
    "parse_response",
    "validate_host_native",
    "validate_origin_native",
]
