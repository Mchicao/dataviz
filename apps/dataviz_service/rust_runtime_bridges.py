from __future__ import annotations

import logging
import os as os
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_runtime_bridges.v1"
MODE_ENV = "DATAVIZ_SERVICE_RUNTIME_BRIDGES_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_RUNTIME_BRIDGES_BIN"
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 1_000_000
TIMEOUT_SECONDS = 30.0

_REASONS = {
    "invalid_argument",
    "invalid_request",
    "output_limit",
    "protocol",
    "request_limit",
    "unknown_operation",
}
_OK_KEYS = frozenset({"protocol", "status", "result"})
_ERROR_KEYS = frozenset({"protocol", "status", "class", "message"})
_REJECTED_KEYS = frozenset({"protocol", "status", "reason"})
_logger = logging.getLogger(__name__)

T = TypeVar("T")


class RustServiceRuntimeError(RuntimeError):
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
    "rust_service_runtime",
    "Service runtime",
    RustServiceRuntimeError,
    _limits,
    logger=_logger,
    messages={Failure.NO_PIPES: "{label} process has no pipes."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-runtime-bridges", BINARY_ENV, RustServiceRuntimeError, "Service runtime",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustServiceRuntimeError("Service runtime request budget exceeded.")
    binary = configured_binary()
    if time.monotonic() >= deadline:
        raise RustServiceRuntimeError("Service runtime worker exceeded its budget.")
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def encode_request(op: str, fields: Mapping[str, Any]) -> bytes:
    return _BRIDGE.encode({"protocol": PROTOCOL, "op": op, "args": fields})


def execute(op: str, fields: Mapping[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(encode_request(op, fields), deadline))
    status = response.get("status")
    if status == "ok" and response.keys() == _OK_KEYS:
        return response["result"]
    if status == "error" and response.keys() == _ERROR_KEYS:
        message = response["message"]
        exceptions = {"ValueError": ValueError, "KeyError": KeyError, "OverflowError": OverflowError}
        kind = response["class"]
        if isinstance(kind, str) and kind in exceptions and isinstance(message, str):
            raise exceptions[kind](message)
    if status == "rejected" and response.keys() == _REJECTED_KEYS:
        reason = response["reason"]
        if isinstance(reason, str) and reason in _REASONS:
            raise RustServiceRuntimeError(f"Service runtime worker rejected the request: {reason}.")
    raise RustServiceRuntimeError("Service runtime worker returned an unsupported response.")


def result_as(value: Any, kind: type[T]) -> T:
    if type(value) is not kind:
        raise RustServiceRuntimeError("Service runtime response shape is invalid.")
    return value


def str_list_result(value: Any, *, exact_len: int | None = None) -> list[str]:
    items = result_as(value, list)
    if exact_len is not None and len(items) != exact_len:
        raise RustServiceRuntimeError("Service runtime response shape is invalid.")
    if any(type(item) is not str for item in items):
        raise RustServiceRuntimeError("Service runtime response shape is invalid.")
    return items


def index_list_result(value: Any, *, upper_bound: int, unique: bool = False) -> list[int]:
    items = result_as(value, list)
    seen: set[int] = set()
    for item in items:
        if type(item) is not int or item < 0 or item >= upper_bound:
            raise RustServiceRuntimeError("Service runtime response shape is invalid.")
        if unique:
            if item in seen:
                raise RustServiceRuntimeError("Service runtime response shape is invalid.")
            seen.add(item)
    return items


def str_pair_list_result(value: Any, *, exact_len: int) -> list[list[str]]:
    items = result_as(value, list)
    if len(items) != exact_len:
        raise RustServiceRuntimeError("Service runtime response shape is invalid.")
    for pair in items:
        if type(pair) is not list or len(pair) != 2 or type(pair[0]) is not str or type(pair[1]) is not str:
            raise RustServiceRuntimeError("Service runtime response shape is invalid.")
    return items


def _same(left: Any, right: Any) -> bool:
    if type(left) is not type(right):
        return False
    if isinstance(left, float):
        return left.hex() == right.hex()
    if isinstance(left, dict):
        return left.keys() == right.keys() and all(_same(left[k], right[k]) for k in left)
    if isinstance(left, (list, tuple)):
        return len(left) == len(right) and all(_same(a, b) for a, b in zip(left, right, strict=True))
    return left == right


def dispatch(
    op: str,
    build: Callable[[], Mapping[str, Any]],
    oracle: Callable[[], T],
    decode: Callable[[Any], T],
) -> T:
    return _BRIDGE.dispatch(
        configured_mode(),
        oracle,
        lambda: decode(execute(op, build())),
        op=op,
        policy=ShadowPolicy(compared_errors=(ValueError, KeyError, OverflowError)),
        equivalent=_same,
    )


def boolean(op: str, oracle: Callable[[], bool], **fields: Any) -> bool:
    return dispatch(op, lambda: fields, oracle, lambda value: result_as(value, bool))


def text(op: str, oracle: Callable[[], str], **fields: Any) -> str:
    return dispatch(op, lambda: fields, oracle, lambda value: result_as(value, str))
