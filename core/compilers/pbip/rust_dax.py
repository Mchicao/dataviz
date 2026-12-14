from __future__ import annotations

import json
import logging
import math
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

from core.contracts.semantic_ir import Expression
from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

PROTOCOL = "dataviz.pbip_dax.v1"
MODE_ENV = "DATAVIZ_PBIP_DAX_MODE"
BINARY_ENV = "DATAVIZ_PBIP_DAX_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_EXPR_DEPTH = 64
MAX_EXPR_NODES = 100_000
MAX_VALUE_DEPTH = 16
MAX_SCALAR_NODES = 262_144
MAX_ITEMS = 65_536
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0
_ORACLE_ERRORS: dict[str, type[Exception]] = {
    "ValueError": ValueError,
    "AssertionError": AssertionError,
}
_logger = logging.getLogger(__name__)


class RustPbipDaxError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        None,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_pbip_dax",
    "PBIP DAX",
    RustPbipDaxError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def dispatch(
    expr: Expression,
    oracle: Callable[..., tuple[str, list[str]]],
    *,
    default_entity: str = "",
) -> tuple[str, list[str]]:
    return _BRIDGE.dispatch(
        _BRIDGE.mode(MODE_ENV),
        lambda: oracle(expr, default_entity=default_entity),
        lambda: translate_native(expr, default_entity=default_entity),
        equivalent=_equivalent,
    )


def _equivalent(
    native: tuple[str, list[str]],
    original: tuple[str, list[str]],
) -> bool:
    return (
        type(native) is tuple
        and type(original) is tuple
        and len(native) == 2
        and len(original) == 2
        and type(native[0]) is str
        and type(original[0]) is str
        and native[0] == original[0]
        and type(native[1]) is list
        and type(original[1]) is list
        and len(native[1]) == len(original[1])
        and all(
            type(a) is str and type(b) is str and a == b
            for a, b in zip(native[1], original[1], strict=True)
        )
    )


@dataclass
class _Text:
    escapes: dict[str, str]
    size: int = 0

    def __call__(self, value: str) -> str:
        if not isinstance(value, str):
            raise RustPbipDaxError("PBIP DAX text must be a str.")
        if len(value) > MAX_STRING:
            raise RustPbipDaxError("PBIP DAX text budget exceeded.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustPbipDaxError("PBIP DAX text encoding is unsupported.") from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustPbipDaxError("PBIP DAX request budget exceeded.")
        if value.isascii() and value.isprintable():
            return value
        for character in set(value):
            if not character.isprintable():
                self.escapes[character] = repr(character)[1:-1]
        return value


def _encode_scalar(
    value: Any,
    text: _Text,
    counter: list[int],
    depth: int = 0,
    path: frozenset[int] = frozenset(),
) -> list[Any]:
    if depth > MAX_VALUE_DEPTH:
        raise RustPbipDaxError("PBIP DAX scalar depth budget exceeded.")
    counter[0] += 1
    if counter[0] > MAX_SCALAR_NODES:
        raise RustPbipDaxError("PBIP DAX scalar node budget exceeded.")
    if value is None:
        return ["null", None]
    if isinstance(value, bool):
        return ["bool", bool(value)]
    if isinstance(value, int):
        if value.bit_length() > 14_285:
            raise RustPbipDaxError("PBIP DAX integer budget exceeded.")
        raw = str(int(value))
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustPbipDaxError("PBIP DAX integer budget exceeded.")
        return ["int", raw]
    if isinstance(value, float):
        fval = float(value)
        if math.isfinite(fval):
            return ["float", fval]
        if math.isnan(fval):
            return ["nonfinite", "nan"]
        return ["nonfinite", "inf" if fval > 0 else "-inf"]
    if isinstance(value, str):
        return ["str", text(str(value))]
    if isinstance(value, (list, tuple)):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipDaxError("PBIP DAX value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipDaxError("PBIP DAX collection budget exceeded.")
        tag = "list" if isinstance(value, list) else "tuple"
        inner_path = path | {obj_id}
        return [
            tag,
            [_encode_scalar(item, text, counter, depth + 1, inner_path) for item in value],
        ]
    if isinstance(value, Mapping):
        obj_id = id(value)
        if obj_id in path:
            raise RustPbipDaxError("PBIP DAX value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustPbipDaxError("PBIP DAX collection budget exceeded.")
        tag = "dict" if isinstance(value, dict) else "mapping"
        inner_path = path | {obj_id}
        return [
            tag,
            [
                [
                    _encode_scalar(k, text, counter, depth + 1, inner_path),
                    _encode_scalar(v, text, counter, depth + 1, inner_path),
                ]
                for k, v in value.items()
            ],
        ]
    raise RustPbipDaxError("PBIP DAX value type is unsupported.")


def _encode_window_value(value: Any, name: str, text: _Text, counter: list[int]) -> list[Any]:
    if name == "size" and isinstance(value, dict):
        order_fields = value.get("order_fields")
        if isinstance(order_fields, (list, tuple)) and order_fields:
            if len(order_fields) > MAX_ITEMS:
                raise RustPbipDaxError("PBIP DAX collection budget exceeded.")
            counter[0] += 3 + len(order_fields)
            if counter[0] > MAX_SCALAR_NODES:
                raise RustPbipDaxError("PBIP DAX scalar node budget exceeded.")
            encoded_fields = [["str", text(str(field))] for field in order_fields]
            return ["dict", [[["str", "order_fields"], ["list", encoded_fields]]]]
        counter[0] += 1
        if counter[0] > MAX_SCALAR_NODES:
            raise RustPbipDaxError("PBIP DAX scalar node budget exceeded.")
        return ["dict", []]
    counter[0] += 1
    if counter[0] > MAX_SCALAR_NODES:
        raise RustPbipDaxError("PBIP DAX scalar node budget exceeded.")
    return ["null", None]


def _serialize_expr(expression: Expression, text: _Text) -> dict[str, Any]:
    if not isinstance(expression, Expression):
        raise RustPbipDaxError("PBIP DAX expression must be an Expression.")
    root_out: dict[str, Any] = {}
    scalar_counter = [0]
    pending: list[tuple[Expression, dict[str, Any], int, frozenset[int]]] = [
        (expression, root_out, 1, frozenset({id(expression)}))
    ]
    count = 0
    while pending:
        expr, target, depth, path = pending.pop()
        count += 1
        if depth > MAX_EXPR_DEPTH or count > MAX_EXPR_NODES:
            raise RustPbipDaxError("PBIP DAX expression budget exceeded.")
        if not isinstance(expr, Expression) or not isinstance(expr.children, tuple):
            raise RustPbipDaxError("PBIP DAX expression shape is invalid.")
        if len(expr.children) > MAX_ITEMS:
            raise RustPbipDaxError("PBIP DAX collection budget exceeded.")
        if expr.kind == "window":
            encoded_value = _encode_window_value(expr.value, expr.name, text, scalar_counter)
        else:
            encoded_value = _encode_scalar(expr.value, text, scalar_counter)
        data_type = (
            expr.data_type.value if hasattr(expr.data_type, "value") else str(expr.data_type)
        )
        children_out: list[dict[str, Any]] = []
        target["kind"] = text(expr.kind)
        target["value"] = encoded_value
        target["data_type"] = text(data_type)
        target["name"] = text(expr.name)
        target["entity"] = text(expr.entity)
        target["op"] = text(expr.op)
        target["distinct"] = bool(expr.distinct)
        target["children"] = children_out
        for child in expr.children:
            if not isinstance(child, Expression):
                raise RustPbipDaxError("PBIP DAX expression children must be Expression nodes.")
            child_id = id(child)
            if child_id in path:
                raise RustPbipDaxError("PBIP DAX expression cycle is unsupported.")
            child_dict: dict[str, Any] = {}
            children_out.append(child_dict)
            pending.append((child, child_dict, depth + 1, path | {child_id}))
    return root_out


def _request(expr: Expression, default_entity: str) -> bytes:
    if not isinstance(default_entity, str):
        raise RustPbipDaxError("PBIP DAX default_entity must be a str.")
    text = _Text(escapes={})
    request: dict[str, Any] = {
        "protocol": PROTOCOL,
        "default_entity": text(default_entity),
        "expr": _serialize_expr(expr, text),
        "escapes": text.escapes,
    }
    try:
        payload = json.dumps(
            request, ensure_ascii=True, allow_nan=False, separators=(",", ":")
        ).encode("ascii")
    except (TypeError, ValueError, RecursionError):
        raise RustPbipDaxError("PBIP DAX request is not encodable.") from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustPbipDaxError("PBIP DAX request budget exceeded.")
    return payload


def _binary() -> Path:
    return configured_rust_binary(
        "dataviz-pbip-dax",
        BINARY_ENV,
        RustPbipDaxError,
        "PBIP DAX",
        check_override_parents=False,
        empty_override_uses_default=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = _binary()
    limits = replace(_limits(), max_request_bytes=max(MAX_REQUEST_BYTES, len(payload)))
    return _BRIDGE.invoke(payload, deadline, binary=binary, limits=limits)


def _pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustPbipDaxError("PBIP DAX duplicate JSON key.")
        result[key] = value
    return result


def _reject_constant(_value: str) -> Any:
    raise RustPbipDaxError("PBIP DAX nonfinite JSON number.")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise RustPbipDaxError("PBIP DAX nonfinite JSON number.")
    return value


def _response(raw: bytes) -> dict[str, Any]:
    if len(raw) > MAX_RESPONSE_BYTES:
        raise RustPbipDaxError("PBIP DAX response budget exceeded.")
    depth = 0
    quoted = escaped = False
    for byte in raw:
        if quoted:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                quoted = False
        elif byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
        elif byte in (125, 93):
            depth -= 1
        if depth < 0 or depth > MAX_RESPONSE_DEPTH:
            raise RustPbipDaxError("PBIP DAX response structural budget exceeded.")
    if depth or quoted:
        raise RustPbipDaxError("PBIP DAX malformed response.")
    try:
        result = json.loads(
            raw,
            object_pairs_hook=_pairs,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except RustPbipDaxError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustPbipDaxError("PBIP DAX invalid JSON response.") from None
    if not isinstance(result, dict) or result.get("protocol") != PROTOCOL:
        raise RustPbipDaxError("PBIP DAX response protocol mismatch.")
    return result


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        error = (
            _ORACLE_ERRORS.get(response["class"]) if isinstance(response["class"], str) else None
        )
        if error is not None and isinstance(response["message"], str):
            raise error(response["message"])
    _BRIDGE.rejected(response)


def _reconstruct(response: dict[str, Any]) -> tuple[str, list[str]]:
    if set(response) != {"protocol", "status", "dax", "notes"}:
        raise RustPbipDaxError("PBIP DAX response shape is invalid.")
    dax_text = response["dax"]
    notes = response["notes"]
    if type(dax_text) is not str:
        raise RustPbipDaxError("PBIP DAX formula payload must be a str.")
    if not isinstance(notes, list) or not all(type(note) is str for note in notes):
        raise RustPbipDaxError("PBIP DAX notes shape is invalid.")
    return dax_text, list(notes)


def translate_native(expr: Expression, *, default_entity: str = "") -> tuple[str, list[str]]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request(expr, default_entity)
    raw = _invoke(payload, deadline)
    response = _response(raw)
    if response.get("status") == "ok":
        return _reconstruct(response)
    _fail(response)
    raise RustPbipDaxError("PBIP DAX worker returned an unsupported response.")
