from __future__ import annotations

import logging
import time
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.importers.powerbi.tmdl_reader import TmdlBlock

PROTOCOL = "dataviz.tmdl_reader.v1"
MODE_ENV = "DATAVIZ_TMDL_READER_MODE"
BINARY_ENV = "DATAVIZ_TMDL_READER_BINARY"
MAX_TEXT_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 32 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_RESPONSE_DEPTH = 512
MAX_RESPONSE_NODES = 4_000_000
MAX_ITEMS = 500_000
TIMEOUT_SECONDS = 10.0

_BLOCK_KEYS = frozenset(
    {
        "keyword",
        "signature",
        "name",
        "inline_expr",
        "multiline_expr",
        "properties",
        "children",
        "raw_text",
    }
)
_logger = logging.getLogger(__name__)


class RustTmdlReaderError(ValueError):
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
    "rust_tmdl_reader",
    "TMDL reader",
    RustTmdlReaderError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-tmdl-reader", BINARY_ENV, RustTmdlReaderError, "TMDL reader"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustTmdlReaderError(f"TMDL reader {name} must be a str.")
    return value


def _reconstruct_blocks(raw_blocks: Any) -> list[TmdlBlock]:
    from core.importers.powerbi.tmdl_reader import TmdlBlock

    if not isinstance(raw_blocks, list) or len(raw_blocks) > MAX_ITEMS:
        raise RustTmdlReaderError("TMDL reader blocks payload must be a list.")
    nodes: list[tuple[dict[str, Any], list[int]]] = []
    root_indices: list[int] = []
    pending: list[tuple[Any, int | None]] = [(item, None) for item in reversed(raw_blocks)]
    while pending:
        raw_item, parent_idx = pending.pop()
        if len(nodes) >= MAX_ITEMS:
            raise RustTmdlReaderError("TMDL reader block budget exceeded.")
        if not isinstance(raw_item, dict) or set(raw_item) != _BLOCK_KEYS:
            raise RustTmdlReaderError("TMDL reader block payload shape is invalid.")
        children_raw = raw_item["children"]
        if not isinstance(children_raw, list) or len(children_raw) > MAX_ITEMS:
            raise RustTmdlReaderError("TMDL reader children payload must be a list.")
        idx = len(nodes)
        nodes.append((raw_item, []))
        if parent_idx is None:
            root_indices.append(idx)
        else:
            nodes[parent_idx][1].append(idx)
        for child in reversed(children_raw):
            pending.append((child, idx))

    built: list[TmdlBlock | None] = [None] * len(nodes)
    for idx in range(len(nodes) - 1, -1, -1):
        raw_item, child_indices = nodes[idx]
        raw_props = raw_item["properties"]
        if type(raw_props) is not dict or len(raw_props) > MAX_ITEMS:
            raise RustTmdlReaderError("TMDL reader properties payload must be a dict.")
        properties: dict[str, str] = {}
        for k, v in raw_props.items():
            properties[_require_str(k, "property key")] = _require_str(v, "property value")
        children: list[TmdlBlock] = []
        for child_idx in child_indices:
            child_block = built[child_idx]
            assert child_block is not None
            children.append(child_block)
        built[idx] = TmdlBlock(
            keyword=_require_str(raw_item["keyword"], "keyword"),
            signature=_require_str(raw_item["signature"], "signature"),
            name=_require_str(raw_item["name"], "name"),
            inline_expr=_require_str(raw_item["inline_expr"], "inline_expr"),
            multiline_expr=_require_str(raw_item["multiline_expr"], "multiline_expr"),
            properties=properties,
            children=children,
            raw_text=_require_str(raw_item["raw_text"], "raw_text"),
        )
    result: list[TmdlBlock] = []
    for root_idx in root_indices:
        root_block = built[root_idx]
        assert root_block is not None
        result.append(root_block)
    return result


def parse_tmdl_native(text: str) -> list[TmdlBlock]:
    if type(text) is not str:
        raise RustTmdlReaderError("TMDL reader text must be a str.")
    try:
        text_bytes = text.encode("utf-8")
    except UnicodeEncodeError:
        raise RustTmdlReaderError("TMDL reader text encoding is unsupported.") from None
    if len(text_bytes) > MAX_TEXT_BYTES:
        raise RustTmdlReaderError("TMDL reader text budget exceeded.")
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode({"protocol": PROTOCOL, "op": "parse_tmdl", "text": text}), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        if set(response) != {"protocol", "status", "blocks"}:
            raise RustTmdlReaderError("TMDL reader response shape is invalid.")
        return _reconstruct_blocks(response["blocks"])
    if (
        status == "rejected"
        and set(response) == {"protocol", "status", "reason"}
        and response["reason"] == "unterminated_fence"
    ):
        raise ValueError("Unterminated fenced TMDL expression")
    _BRIDGE.rejected(response)


def dispatch_parse_tmdl(
    text: str, oracle: Callable[[str], list[TmdlBlock]]
) -> list[TmdlBlock]:
    return _BRIDGE.dispatch(configured_mode(), lambda: oracle(text), lambda: parse_tmdl_native(text))


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_TEXT_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustTmdlReaderError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_parse_tmdl",
    "parse_response",
    "parse_tmdl_native",
]
