from __future__ import annotations

import logging
import time
from collections.abc import Callable, Mapping
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_ops_engine.v1"
MODE_ENV = "DATAVIZ_SERVICE_OPS_ENGINE_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_OPS_ENGINE_BIN"
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 1_000_000
TIMEOUT_SECONDS = 30.0

_OK_KEYS = frozenset({"protocol", "status", "result"})
_logger = logging.getLogger(__name__)

T = TypeVar("T")


class RustServiceOpsError(RuntimeError):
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
    "rust_service_ops",
    "Service operations",
    RustServiceOpsError,
    _limits,
    logger=_logger,
    messages={Failure.NO_PIPES: "{label} process has no pipes."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-ops-engine", BINARY_ENV, RustServiceOpsError, "Service operations",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustServiceOpsError("Service operations request budget exceeded.")
    binary = configured_binary()
    if time.monotonic() >= deadline:
        raise RustServiceOpsError("Service operations worker exceeded its budget.")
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
    if status == "error" and response.keys() == {"protocol", "status", "class", "message"}:
        message = response["message"]
        exceptions = {"ValueError": ValueError, "KeyError": KeyError, "OverflowError": OverflowError}
        kind = response["class"]
        if isinstance(kind, str) and kind in exceptions and isinstance(message, str):
            raise exceptions[kind](message)
    _BRIDGE.rejected(response)


def result_as(value: Any, kind: type[T]) -> T:
    if type(value) is not kind:
        raise RustServiceOpsError("Service operations response shape is invalid.")
    return value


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


def microseconds_between(left: datetime, right: datetime) -> int:
    return (left - right) // timedelta(microseconds=1)


