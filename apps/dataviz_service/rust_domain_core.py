from __future__ import annotations

import json
import logging
import os as os
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_domain_core.v1"
MODE_ENV = "DATAVIZ_SERVICE_DOMAIN_CORE_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_DOMAIN_CORE_BIN"
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 4 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 200_000
MAX_REQUEST_NODES = 8_000_000
TIMEOUT_SECONDS = 30.0

_OK_KEYS = frozenset({"protocol", "status", "result"})
_ERROR_KEYS = frozenset({"protocol", "status", "class", "message"})
_ENCODER = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
_logger = logging.getLogger(__name__)

T = TypeVar("T")


class RustServiceDomainCoreError(RuntimeError):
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
    "rust_service_domain_core",
    "Service domain core",
    RustServiceDomainCoreError,
    _limits,
    logger=_logger,
    messages={Failure.NO_PIPES: "{label} process has no pipes."},
)


@dataclass(frozen=True, slots=True)
class CanonicalPayload:
    value: Any


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-domain-core", BINARY_ENV, RustServiceDomainCoreError, "Service domain core",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _require_string_keys(root: Any) -> None:
    pending: list[Any] = [root]
    nodes = 0
    while pending:
        node = pending.pop()
        nodes += 1
        if nodes > MAX_REQUEST_NODES:
            raise RustServiceDomainCoreError(
                "Service domain core request node budget exceeded."
            )
        if isinstance(node, Mapping):
            for key, value in node.items():
                if not isinstance(key, str):
                    raise RustServiceDomainCoreError(
                        "Service domain core request has a non-string object key."
                    )
                pending.append(value)
        elif isinstance(node, (list, tuple)):
            pending.extend(node)


def _encode_payload(value: Any) -> bytes | None:
    try:
        encoded = _ENCODER.encode(value).encode("utf-8")
    except (TypeError, ValueError):
        return None
    _require_string_keys(value)
    return encoded


def encode_request(op: str, fields: Mapping[str, Any]) -> bytes:
    plain: dict[str, Any] = {"protocol": PROTOCOL, "op": op}
    embedded: list[tuple[str, bytes]] = []
    for key, value in fields.items():
        if isinstance(value, CanonicalPayload):
            encoded = _encode_payload(value.value)
            if encoded is None:
                plain["payload_error"] = True
            else:
                embedded.append((key, encoded))
        else:
            plain[key] = value
    try:
        head = _ENCODER.encode(plain).encode("utf-8")
    except (TypeError, ValueError):
        raise RustServiceDomainCoreError(
            "Service domain core request is not encodable."
        ) from None
    _require_string_keys(plain)
    body = bytearray(head[:-1])
    for key, encoded in embedded:
        body += b"," + _ENCODER.encode(key).encode("utf-8") + b":" + encoded
        if len(body) > MAX_REQUEST_BYTES:
            raise RustServiceDomainCoreError("Service domain core request budget exceeded.")
    body += b"}"
    if len(body) > MAX_REQUEST_BYTES:
        raise RustServiceDomainCoreError("Service domain core request budget exceeded.")
    return bytes(body)


def _raise_domain(name: Any, message: Any) -> None:
    from apps.dataviz_service.agent_tools.approval import ApprovalError
    from apps.dataviz_service.agent_tools.toolkit import ToolError
    from apps.dataviz_service.storage.access import SignedAccessError
    from apps.dataviz_service.workspaces.models import InvitationInvalidError, LastOwnerError

    if type(message) is not str:
        return
    if name == "ValueError":
        raise ValueError(message)
    if name == "TypeError":
        raise TypeError(message)
    if name == "KeyError":
        raise KeyError(message)
    if name == "LastOwnerError":
        raise LastOwnerError()
    if name == "InvitationInvalidError":
        raise InvitationInvalidError()
    if name == "SignedAccessError":
        raise SignedAccessError(message)
    if name == "ApprovalError":
        raise ApprovalError(message)
    if name == "ToolBadNameError":
        raise ToolError(message, "TOOL_BAD_NAME")
    if name == "ToolBadTargetError":
        raise ToolError(message, "TOOL_BAD_TARGET")


def execute(op: str, fields: Mapping[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(encode_request(op, fields), deadline))
    status = response.get("status")
    keys = set(response)
    if status == "ok" and keys == _OK_KEYS:
        return response["result"]
    if status == "error" and keys == _ERROR_KEYS:
        _raise_domain(response["class"], response["message"])
    _BRIDGE.rejected(response)


def text_result(value: Any) -> str:
    if type(value) is not str:
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")
    return value


def optional_text_result(value: Any) -> str | None:
    if value is not None and type(value) is not str:
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")
    return value


def int_result(value: Any) -> int:
    if type(value) is not int:
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")
    return value


def none_result(value: Any) -> None:
    if value is not None:
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")


def mapping_result(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")
    return value


def str_list_result(value: Any) -> list[str]:
    if not isinstance(value, list) or any(type(item) is not str for item in value):
        raise RustServiceDomainCoreError("Service domain core response shape is invalid.")
    return value


def any_result(value: Any) -> Any:
    return value


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, dict):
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


def _domain_errors() -> tuple[type[Exception], ...]:
    from apps.dataviz_service.agent_tools.approval import ApprovalError
    from apps.dataviz_service.agent_tools.toolkit import ToolError
    from apps.dataviz_service.storage.access import SignedAccessError
    from apps.dataviz_service.workspaces.models import InvitationInvalidError, LastOwnerError

    return (
        ValueError,
        TypeError,
        KeyError,
        LastOwnerError,
        InvitationInvalidError,
        SignedAccessError,
        ApprovalError,
        ToolError,
    )


def dispatch(
    op: str,
    build: Callable[[], Mapping[str, Any]],
    oracle: Callable[[], T],
    decode: Callable[[Any], T],
) -> T:
    mode = configured_mode()
    if mode == "python":
        return oracle()

    def native() -> T:
        return decode(execute(op, build()))

    if mode == "rust":
        return native()
    return _BRIDGE.shadow(
        oracle,
        native,
        op=op,
        policy=ShadowPolicy(
            compared_errors=_domain_errors(), error_attrs=("__class__", "args", "error_code")
        ),
        equivalent=_same,
    )


__all__ = [
    "BINARY_ENV",
    "CanonicalPayload",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustServiceDomainCoreError",
    "TIMEOUT_SECONDS",
    "any_result",
    "configured_binary",
    "configured_mode",
    "dispatch",
    "encode_request",
    "execute",
    "int_result",
    "mapping_result",
    "none_result",
    "optional_text_result",
    "parse_response",
    "str_list_result",
    "text_result",
]
