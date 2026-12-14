from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.contracts.presentation_ir import PagePresentation, PresentationIR, VisualPresentation

PROTOCOL = "dataviz.pbip_pbir.v1"
MODE_ENV = "DATAVIZ_PBIP_PBIR_MODE"
BINARY_ENV = "DATAVIZ_PBIP_PBIR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_ITEMS = 65_536
MAX_REQUEST_DEPTH = 48
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0

_VALID_BINDING_KINDS = frozenset({"column", "measure", "aggregation"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustPbipPbirError(ValueError):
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
    "rust_pbip_pbir",
    "PBIP PBIR",
    RustPbipPbirError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-pbip-pbir", BINARY_ENV, RustPbipPbirError, "PBIP PBIR"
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


@dataclass
class _Text:
    escapes: dict[str, str]
    size: int = 0

    def __call__(self, value: str, name: str = "text") -> str:
        if type(value) is not str:
            raise RustPbipPbirError(f"PBIP PBIR {name} must be a str.")
        if len(value) > MAX_STRING:
            raise RustPbipPbirError(f"PBIP PBIR {name} exceeds string budget.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustPbipPbirError(f"PBIP PBIR {name} encoding is unsupported.") from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustPbipPbirError("PBIP PBIR request budget exceeded.")
        if value.isascii() and value.isprintable():
            return value
        for character in set(value):
            if not character.isprintable():
                self.escapes[character] = repr(character)[1:-1]
        return value


def _require_str(value: Any, name: str, text: _Text | None = None) -> str:
    if type(value) is not str:
        raise RustPbipPbirError(f"PBIP PBIR {name} must be a str.")
    if text is not None:
        return text(value, name)
    if len(value) > MAX_STRING:
        raise RustPbipPbirError(f"PBIP PBIR {name} exceeds string budget.")
    return value


def _require_opt_str(value: Any, name: str, text: _Text | None = None) -> str | None:
    if value is None:
        return None
    return _require_str(value, name, text)


def _require_finite_number(value: Any, name: str) -> float:
    if type(value) not in (int, float):
        raise RustPbipPbirError(f"PBIP PBIR {name} must be numeric.")
    out = float(value)
    if not math.isfinite(out):
        raise RustPbipPbirError(f"PBIP PBIR {name} must be finite.")
    return out


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustPbipPbirError(f"PBIP PBIR {name} must be an int.")
    if value < -(1 << 63) or value > (1 << 63) - 1:
        raise RustPbipPbirError(f"PBIP PBIR {name} exceeds 64-bit integer range.")
    return value


def _validate_json_value(
    value: Any,
    text: _Text,
    counter: list[int],
    depth: int = 0,
    path: frozenset[int] = frozenset(),
) -> Any:
    if depth > MAX_REQUEST_DEPTH:
        raise RustPbipPbirError("PBIP PBIR value depth budget exceeded.")
    counter[0] += 1
    if counter[0] > MAX_RESPONSE_NODES:
        raise RustPbipPbirError("PBIP PBIR value node budget exceeded.")
    if value is None:
        return None
    if type(value) is bool:
        return value
    if type(value) is int:
        if value < -(1 << 63) or value > (1 << 64) - 1:
            raise RustPbipPbirError("PBIP PBIR integer exceeds 64-bit JSON range.")
        return value
    if type(value) is float:
        if not math.isfinite(value):
            raise RustPbipPbirError("PBIP PBIR float must be finite.")
        return value
    if type(value) is str:
        return text(value, "json_string")
    if isinstance(value, (list, tuple)):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipPbirError("PBIP PBIR value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipPbirError("PBIP PBIR collection budget exceeded.")
        inner_path = path | {obj_id}
        return [
            _validate_json_value(item, text, counter, depth + 1, inner_path) for item in value
        ]
    if isinstance(value, Mapping):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipPbirError("PBIP PBIR value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipPbirError("PBIP PBIR collection budget exceeded.")
        inner_path = path | {obj_id}
        out: dict[str, Any] = {}
        for key, item in value.items():
            if type(key) is not str:
                raise RustPbipPbirError("PBIP PBIR mapping keys must be str.")
            out[text(key, "json_key")] = _validate_json_value(
                item, text, counter, depth + 1, inner_path
            )
        return out
    raise RustPbipPbirError("PBIP PBIR value type is unsupported.")


def _serialize_filter_list(
    items: list[dict[str, Any]] | None,
    name: str,
    text: _Text,
    counter: list[int],
    *,
    allow_none: bool,
) -> list[dict[str, Any]] | None:
    if items is None:
        if allow_none:
            return None
        raise RustPbipPbirError(f"PBIP PBIR {name} must be a list.")
    if not isinstance(items, list) or len(items) > MAX_ITEMS:
        raise RustPbipPbirError(f"PBIP PBIR {name} must be a list.")
    serialized: list[dict[str, Any]] = []
    for item in items:
        if not isinstance(item, Mapping):
            raise RustPbipPbirError(f"PBIP PBIR {name} entries must be mappings.")
        serialized.append(_validate_json_value(item, text, counter))
    return serialized


def _serialize_visual_interactions(
    items: list[dict[str, str]] | None,
    text: _Text,
) -> list[dict[str, str]] | None:
    if items is None:
        return None
    if not isinstance(items, list) or len(items) > MAX_ITEMS:
        raise RustPbipPbirError("PBIP PBIR visual_interactions must be a list.")
    serialized: list[dict[str, str]] = []
    for item in items:
        if not isinstance(item, Mapping) or len(item) > MAX_ITEMS:
            raise RustPbipPbirError("PBIP PBIR visual_interaction entry must be a mapping.")
        entry: dict[str, str] = {}
        for k, v in item.items():
            entry[_require_str(k, "interaction.key", text)] = _require_str(
                v, "interaction.value", text
            )
        serialized.append(entry)
    return serialized


def _serialize_bindings(
    bindings: list[dict[str, Any]],
    text: _Text,
) -> list[dict[str, Any]]:
    if not isinstance(bindings, list) or len(bindings) > MAX_ITEMS:
        raise RustPbipPbirError("PBIP PBIR resolved_bindings must be a list.")
    serialized: list[dict[str, Any]] = []
    for binding in bindings:
        if not isinstance(binding, Mapping) or "kind" not in binding:
            raise RustPbipPbirError("PBIP PBIR binding must be a mapping with kind.")
        kind = _require_str(binding["kind"], "binding.kind", text)
        if kind in _VALID_BINDING_KINDS:
            if "table" not in binding or "name" not in binding:
                raise RustPbipPbirError("PBIP PBIR binding missing table or name.")
            serialized.append(
                {
                    "kind": kind,
                    "table": _require_str(binding["table"], "binding.table", text),
                    "name": _require_str(binding["name"], "binding.name", text),
                    "aggregation": _require_opt_str(
                        binding.get("aggregation"), "binding.aggregation", text
                    ),
                }
            )
        else:
            serialized.append({"kind": kind})
    return serialized


def page_id_native(page_name: str) -> str:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "page_id",
            "page_name": _require_str(page_name, "page_name", text),
        }
    )
    if set(response) != {"protocol", "status", "id"} or type(response["id"]) is not str:
        raise RustPbipPbirError("PBIP PBIR page_id response shape is invalid.")
    return response["id"]


def visual_id_native(page_name: str, visual_id_value: str) -> str:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "visual_id",
            "page_name": _require_str(page_name, "page_name", text),
            "visual_id": _require_str(visual_id_value, "visual_id", text),
        }
    )
    if set(response) != {"protocol", "status", "id"} or type(response["id"]) is not str:
        raise RustPbipPbirError("PBIP PBIR visual_id response shape is invalid.")
    return response["id"]


def render_version_json_native() -> dict[str, Any]:
    response = _execute({"protocol": PROTOCOL, "op": "render_version_json"})
    if set(response) != {"protocol", "status", "doc"} or type(response["doc"]) is not dict:
        raise RustPbipPbirError("PBIP PBIR render_version_json response shape is invalid.")
    return response["doc"]


def render_report_json_native(
    display_name: str,
    presentation: PresentationIR | None,
    *,
    filters_annotation: list[dict[str, Any]],
) -> dict[str, Any]:
    _ = display_name, presentation
    text = _Text(escapes={})
    counter = [0]
    filters_payload = _serialize_filter_list(
        filters_annotation, "filters_annotation", text, counter, allow_none=False
    )
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_report_json",
            "filters_annotation": filters_payload,
        }
    )
    if set(response) != {"protocol", "status", "doc"} or type(response["doc"]) is not dict:
        raise RustPbipPbirError("PBIP PBIR render_report_json response shape is invalid.")
    return response["doc"]


def render_pages_json_native(page_ids: list[str]) -> dict[str, Any]:
    if not isinstance(page_ids, list):
        raise RustPbipPbirError("PBIP PBIR page_ids must be a list.")
    if len(page_ids) > MAX_ITEMS:
        raise RustPbipPbirError("PBIP PBIR page_ids budget exceeded.")
    text = _Text(escapes={})
    ids_payload = [_require_str(pid, "page_id", text) for pid in page_ids]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_pages_json",
            "page_ids": ids_payload,
        }
    )
    if set(response) != {"protocol", "status", "doc"} or type(response["doc"]) is not dict:
        raise RustPbipPbirError("PBIP PBIR render_pages_json response shape is invalid.")
    return response["doc"]


def render_page_json_native(
    page: PagePresentation,
    pid: str,
    *,
    bridge_filters: list[dict[str, Any]] | None = None,
    visual_interactions: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    text = _Text(escapes={})
    counter = [0]
    page_payload = {
        "name": _require_str(getattr(page, "name", None), "page.name", text),
        "display_name": _require_str(
            getattr(page, "display_name", None), "page.display_name", text
        ),
        "width": _require_finite_number(getattr(page, "width", None), "page.width"),
        "height": _require_finite_number(getattr(page, "height", None), "page.height"),
    }
    pid_payload = _require_str(pid, "pid", text)
    filters_payload = _serialize_filter_list(
        bridge_filters, "bridge_filters", text, counter, allow_none=True
    )
    interactions_payload = _serialize_visual_interactions(visual_interactions, text)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_page_json",
            "page": page_payload,
            "pid": pid_payload,
            "bridge_filters": filters_payload,
            "visual_interactions": interactions_payload,
        }
    )
    if set(response) != {"protocol", "status", "doc"} or type(response["doc"]) is not dict:
        raise RustPbipPbirError("PBIP PBIR render_page_json response shape is invalid.")
    return response["doc"]


def render_visual_json_native(
    page: PagePresentation,
    visual: VisualPresentation,
    resolved_bindings: list[dict[str, Any]],
    *,
    filters: list[dict[str, Any]] | None = None,
) -> tuple[dict[str, Any], list[str]]:
    text = _Text(escapes={})
    counter = [0]
    page_name = _require_str(getattr(page, "name", None), "page.name", text)
    geom = getattr(visual, "geometry", None)
    if geom is None:
        raise RustPbipPbirError("PBIP PBIR visual.geometry is required.")
    raw_intent = getattr(visual, "intent", None)
    intent_val = getattr(raw_intent, "value", raw_intent)
    visual_payload = {
        "visual_id": _require_str(getattr(visual, "visual_id", None), "visual.visual_id", text),
        "intent": _require_str(intent_val, "visual.intent", text),
        "title": _require_str(getattr(visual, "title", None), "visual.title", text),
        "geometry": {
            "x": _require_finite_number(getattr(geom, "x", None), "geometry.x"),
            "y": _require_finite_number(getattr(geom, "y", None), "geometry.y"),
            "width": _require_finite_number(getattr(geom, "width", None), "geometry.width"),
            "height": _require_finite_number(getattr(geom, "height", None), "geometry.height"),
            "z_index": _require_int(getattr(geom, "z_index", None), "geometry.z_index"),
        },
    }
    bindings_payload = _serialize_bindings(resolved_bindings, text)
    filters_payload = _serialize_filter_list(
        filters, "filters", text, counter, allow_none=True
    )
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_visual_json",
            "page_name": page_name,
            "visual": visual_payload,
            "resolved_bindings": bindings_payload,
            "filters": filters_payload,
            "escapes": text.escapes,
        }
    )
    if set(response) != {"protocol", "status", "doc", "notes"}:
        raise RustPbipPbirError("PBIP PBIR render_visual_json response shape is invalid.")
    doc = response["doc"]
    notes = response["notes"]
    if type(doc) is not dict:
        raise RustPbipPbirError("PBIP PBIR render_visual_json doc must be a dict.")
    if not isinstance(notes, list) or not all(type(note) is str for note in notes):
        raise RustPbipPbirError("PBIP PBIR render_visual_json notes shape is invalid.")
    return doc, list(notes)


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call)


def dispatch_page_id(page_name: str, oracle: Callable[[str], str]) -> str:
    return _dispatch(lambda: oracle(page_name), lambda: page_id_native(page_name))


def dispatch_visual_id(
    page_name: str,
    visual_id_value: str,
    oracle: Callable[[str, str], str],
) -> str:
    return _dispatch(
        lambda: oracle(page_name, visual_id_value),
        lambda: visual_id_native(page_name, visual_id_value),
    )


def dispatch_render_version_json(oracle: Callable[[], dict[str, Any]]) -> dict[str, Any]:
    return _dispatch(oracle, render_version_json_native)


def dispatch_render_report_json(
    display_name: str,
    presentation: PresentationIR | None,
    filters_annotation: list[dict[str, Any]],
    oracle: Callable[..., dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(display_name, presentation, filters_annotation=filters_annotation),
        lambda: render_report_json_native(
            display_name, presentation, filters_annotation=filters_annotation
        ),
    )


def dispatch_render_pages_json(
    page_ids: list[str],
    oracle: Callable[[list[str]], dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(lambda: oracle(page_ids), lambda: render_pages_json_native(page_ids))


def dispatch_render_page_json(
    page: PagePresentation,
    pid: str,
    bridge_filters: list[dict[str, Any]] | None,
    visual_interactions: list[dict[str, str]] | None,
    oracle: Callable[..., dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(
            page,
            pid,
            bridge_filters=bridge_filters,
            visual_interactions=visual_interactions,
        ),
        lambda: render_page_json_native(
            page,
            pid,
            bridge_filters=bridge_filters,
            visual_interactions=visual_interactions,
        ),
    )


def dispatch_render_visual_json(
    page: PagePresentation,
    visual: VisualPresentation,
    resolved_bindings: list[dict[str, Any]],
    filters: list[dict[str, Any]] | None,
    oracle: Callable[..., tuple[dict[str, Any], list[str]]],
) -> tuple[dict[str, Any], list[str]]:
    return _dispatch(
        lambda: oracle(page, visual, resolved_bindings, filters=filters),
        lambda: render_visual_json_native(page, visual, resolved_bindings, filters=filters),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_REQUEST_DEPTH",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustPbipPbirError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_page_id",
    "dispatch_render_page_json",
    "dispatch_render_pages_json",
    "dispatch_render_report_json",
    "dispatch_render_version_json",
    "dispatch_render_visual_json",
    "dispatch_visual_id",
    "page_id_native",
    "parse_response",
    "render_page_json_native",
    "render_pages_json_native",
    "render_report_json_native",
    "render_version_json_native",
    "render_visual_json_native",
    "visual_id_native",
]
