from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

PROTOCOL = "dataviz.dax_formatter.v1"
MODE_ENV = "DATAVIZ_DAX_FORMATTER_MODE"
BINARY_ENV = "DATAVIZ_DAX_FORMATTER_BINARY"
MAX_REQUEST_BYTES = 8 * 1024 * 1024
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustDaxFormatterError(ValueError):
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
    "rust_dax_formatter",
    "DAX formatter",
    RustDaxFormatterError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-dax-formatter", BINARY_ENV, RustDaxFormatterError, "DAX formatter"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustDaxFormatterError(f"DAX formatter {name} must be a str.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxFormatterError(f"DAX formatter {name} is not valid UTF-8.") from None
    if len(encoded) > MAX_STRING:
        raise RustDaxFormatterError(f"DAX formatter {name} exceeds string budget.")
    return value


def _require_timeout(value: Any) -> int | float:
    if type(value) is bool or type(value) not in (int, float):
        raise RustDaxFormatterError("DAX formatter timeout must be numeric.")
    fval = float(value)
    if not math.isfinite(fval) or fval <= 0:
        raise RustDaxFormatterError("DAX formatter timeout must be positive and finite.")
    return value


def _probe_remote_formatter(
    dax_code: str, timeout: int | float
) -> tuple[bool, dict[str, Any] | None]:
    from core import dax_formatter

    requests_available = bool(getattr(dax_formatter, "REQUESTS_AVAILABLE", False))
    if not requests_available:
        return False, None
    if not dax_code or not dax_code.strip():
        return True, None
    try:
        requests_mod = getattr(dax_formatter, "requests", None)
        if requests_mod is None:
            return True, {"outcome": "exception"}
        response = requests_mod.post(
            dax_formatter.DAX_FORMATTER_URL,
            data={"fx": dax_code},
            timeout=timeout,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        if response.status_code == 200:
            result = response.json()
            formatted = result.get("formatted", dax_code)
            has_errors = bool(result.get("errors"))
            if not has_errors:
                formatted_str = _require_str(formatted, "remote formatted")
            else:
                formatted_str = formatted if type(formatted) is str else None
            return (
                True,
                {
                    "outcome": "ok_200",
                    "formatted": formatted_str,
                    "has_errors": has_errors,
                },
            )
        return (
            True,
            {"outcome": "http_status", "status_code": int(response.status_code)},
        )
    except RustDaxFormatterError:
        raise
    except Exception:
        return True, {"outcome": "exception"}


def format_dax_local_native(dax_code: str) -> str:
    code_payload = _require_str(dax_code, "dax_code")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_dax_local",
            "dax_code": code_payload,
        }
    )
    if (
        set(response) != {"protocol", "status", "formatted"}
        or type(response["formatted"]) is not str
    ):
        raise RustDaxFormatterError(
            "DAX formatter format_dax_local response shape is invalid."
        )
    return response["formatted"]


def format_dax_native(dax_code: str, timeout: int = 10) -> str:
    code_payload = _require_str(dax_code, "dax_code")
    timeout_payload = _require_timeout(timeout)
    requests_available, remote_response = _probe_remote_formatter(
        code_payload, timeout_payload
    )
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_dax",
            "dax_code": code_payload,
            "timeout": timeout_payload,
            "requests_available": requests_available,
            "remote_response": remote_response,
        }
    )
    if (
        set(response) != {"protocol", "status", "formatted"}
        or type(response["formatted"]) is not str
    ):
        raise RustDaxFormatterError(
            "DAX formatter format_dax response shape is invalid."
        )
    return response["formatted"]


def format_measure_native(measure_name: str, expression: str) -> str:
    name_payload = _require_str(measure_name, "measure_name")
    expr_payload = _require_str(expression, "expression")
    requests_available, remote_response = _probe_remote_formatter(expr_payload, 10)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "format_measure",
            "measure_name": name_payload,
            "expression": expr_payload,
            "requests_available": requests_available,
            "remote_response": remote_response,
        }
    )
    if (
        set(response) != {"protocol", "status", "formatted"}
        or type(response["formatted"]) is not str
    ):
        raise RustDaxFormatterError(
            "DAX formatter format_measure response shape is invalid."
        )
    return response["formatted"]


def validate_dax_syntax_native(dax_code: str) -> tuple[bool, str]:
    code_payload = _require_str(dax_code, "dax_code")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_dax_syntax",
            "dax_code": code_payload,
        }
    )
    if (
        set(response) != {"protocol", "status", "is_valid", "error_message"}
        or type(response["is_valid"]) is not bool
        or type(response["error_message"]) is not str
    ):
        raise RustDaxFormatterError(
            "DAX formatter validate_dax_syntax response shape is invalid."
        )
    return response["is_valid"], response["error_message"]


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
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


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_format_dax_local(
    dax_code: str,
    oracle: Callable[[str], str],
) -> str:
    return _dispatch(
        lambda: oracle(dax_code),
        lambda: format_dax_local_native(dax_code),
    )


def dispatch_format_dax(
    dax_code: str,
    timeout: int,
    oracle: Callable[[str, int], str],
) -> str:
    return _dispatch(
        lambda: oracle(dax_code, timeout),
        lambda: format_dax_native(dax_code, timeout),
    )


def dispatch_format_measure(
    measure_name: str,
    expression: str,
    oracle: Callable[[str, str], str],
) -> str:
    return _dispatch(
        lambda: oracle(measure_name, expression),
        lambda: format_measure_native(measure_name, expression),
    )


def dispatch_validate_dax_syntax(
    dax_code: str,
    oracle: Callable[[str], tuple[bool, str]],
) -> tuple[bool, str]:
    return _dispatch(
        lambda: oracle(dax_code),
        lambda: validate_dax_syntax_native(dax_code),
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
    "RustDaxFormatterError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_format_dax",
    "dispatch_format_dax_local",
    "dispatch_format_measure",
    "dispatch_validate_dax_syntax",
    "format_dax_local_native",
    "format_dax_native",
    "format_measure_native",
    "parse_response",
    "validate_dax_syntax_native",
]
