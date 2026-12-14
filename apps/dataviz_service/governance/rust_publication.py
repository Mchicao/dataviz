from __future__ import annotations

import json
import logging
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_governance_publication.v1"
MODE_ENV = "DATAVIZ_GOVERNANCE_PUBLICATION_MODE"
BINARY_ENV = "DATAVIZ_GOVERNANCE_PUBLICATION_BIN"
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 100_000
MAX_REQUEST_NODES = 8_000_000
TIMEOUT_SECONDS = 30.0

_OK_KEYS = frozenset({"protocol", "status", "result"})
_ERROR_KEYS = frozenset({"protocol", "status", "class", "message"})
_ENCODER = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
_logger = logging.getLogger(__name__)

T = TypeVar("T")


class RustGovernancePublicationError(RuntimeError):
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
    "rust_governance_publication",
    "Governance publication",
    RustGovernancePublicationError,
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
        "dataviz-service-governance-publication", BINARY_ENV, RustGovernancePublicationError, "Governance publication",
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
            raise RustGovernancePublicationError(
                "Governance publication request node budget exceeded."
            )
        if isinstance(node, Mapping):
            for key, value in node.items():
                if not isinstance(key, str):
                    raise RustGovernancePublicationError(
                        "Governance publication request has a non-string object key."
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
        raise RustGovernancePublicationError(
            "Governance publication request is not encodable."
        ) from None
    _require_string_keys(plain)
    body = bytearray(head[:-1])
    for key, encoded in embedded:
        body += b"," + _ENCODER.encode(key).encode("utf-8") + b":" + encoded
        if len(body) > MAX_REQUEST_BYTES:
            raise RustGovernancePublicationError("Governance publication request budget exceeded.")
    body += b"}"
    if len(body) > MAX_REQUEST_BYTES:
        raise RustGovernancePublicationError("Governance publication request budget exceeded.")
    return bytes(body)


def _raise_domain(name: Any, message: Any) -> None:
    from apps.dataviz_service.governance.publication import (
        PublicationApprovalError,
        PublicationConflictError,
    )

    if type(message) is not str:
        return
    if name == "ValueError":
        raise ValueError(message)
    if name == "KeyError":
        raise KeyError(message)
    if name == "PublicationConflictError":
        raise PublicationConflictError(message)
    if name == "PublicationApprovalError":
        raise PublicationApprovalError(message)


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
        raise RustGovernancePublicationError("Governance publication response shape is invalid.")
    return value


def none_result(value: Any) -> None:
    if value is not None:
        raise RustGovernancePublicationError("Governance publication response shape is invalid.")


def mapping_result(value: Any) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise RustGovernancePublicationError("Governance publication response shape is invalid.")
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
    from apps.dataviz_service.governance.publication import (
        PublicationApprovalError,
        PublicationConflictError,
    )

    return (ValueError, KeyError, PublicationConflictError, PublicationApprovalError)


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
        policy=ShadowPolicy(compared_errors=_domain_errors()),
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
    "RustGovernancePublicationError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch",
    "encode_request",
    "execute",
    "mapping_result",
    "none_result",
    "parse_response",
    "text_result",
]
