from __future__ import annotations

import logging
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_injection.v1"
MODE_ENV = "DATAVIZ_SERVICE_INJECTION_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_INJECTION_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_WARNING_BY_MESSAGE: dict[str, str] = {
    "Null bytes in SQL query are forbidden.": "Injection boundary: null byte in SQL query",
    "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.": (
        "Injection boundary: destructive SQL keyword detected in query"
    ),
    "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.": (
        "Injection boundary: write SQL statement blocked in read-only mode"
    ),
    "Multi-statement stacked SQL queries are forbidden.": (
        "Injection boundary: stacked SQL statements detected"
    ),
    "Null bytes in DAX query are forbidden.": "Injection boundary: null byte detected in DAX query",
    "Null bytes in HTML payload are forbidden.": "Injection boundary: null byte in HTML string",
}
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceInjectionError(ValueError):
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
    "rust_service_injection",
    "Service injection",
    RustServiceInjectionError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-injection", BINARY_ENV, RustServiceInjectionError, "Service injection"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _raise_oracle_error(message: str) -> None:
    from apps.dataviz_service.security.injection import InjectionError

    warning = _WARNING_BY_MESSAGE.get(message)
    if warning is not None:
        logging.getLogger("dataviz_service.security.injection").warning(warning)
    raise InjectionError(message)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        if response["class"] == "InjectionError" and type(response["message"]) is str:
            _raise_oracle_error(response["message"])
    _BRIDGE.rejected(response)


def _require_result_str(response: dict[str, Any]) -> str:
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustServiceInjectionError("Service injection response shape is invalid.")
    return response["result"]


def _serialize_opt_str(value: Any) -> str | None:
    return str(value) if isinstance(value, str) else None


def validate_sql_query_native(sql: Any, *, allow_write: bool = False) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_sql_query",
            "sql": _serialize_opt_str(sql),
            "allow_write": bool(allow_write),
        }
    )
    return _require_result_str(response)


def validate_dax_query_native(dax: Any) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_dax_query",
            "dax": _serialize_opt_str(dax),
        }
    )
    return _require_result_str(response)


def sanitize_html_native(html: Any) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "sanitize_html",
            "html": _serialize_opt_str(html),
        }
    )
    return _require_result_str(response)


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False))


def dispatch_validate_sql_query(
    sql: Any,
    allow_write: bool,
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(sql, allow_write=allow_write),
        lambda: validate_sql_query_native(sql, allow_write=allow_write),
    )


def dispatch_validate_dax_query(
    dax: Any,
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(dax),
        lambda: validate_dax_query_native(dax),
    )


def dispatch_sanitize_html(
    html: Any,
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(html),
        lambda: sanitize_html_native(html),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceInjectionError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_sanitize_html",
    "dispatch_validate_dax_query",
    "dispatch_validate_sql_query",
    "parse_response",
    "sanitize_html_native",
    "validate_dax_query_native",
    "validate_sql_query_native",
]
