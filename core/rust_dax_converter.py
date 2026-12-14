from __future__ import annotations

import json
import logging
import math
import time
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

PROTOCOL = "dataviz.dax_converter.v1"
MODE_ENV = "DATAVIZ_DAX_CONVERTER_MODE"
BINARY_ENV = "DATAVIZ_DAX_CONVERTER_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_VALUE_DEPTH = 16
MAX_SCALAR_NODES = 262_144
MAX_ITEMS = 65_536
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0
_ORACLE_ERRORS: dict[str, type[Exception]] = {
    "ValueError": ValueError,
    "TypeError": TypeError,
    "KeyError": KeyError,
}
_DIAGNOSTIC_KEYS = frozenset({"status", "category", "original", "dax", "reason", "manual_steps"})
_SUGGESTION_KEYS = frozenset(
    {
        "original",
        "dax_suggestion",
        "complexity",
        "notes",
        "manual_steps",
        "guide",
        "translation_status",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustDaxConverterError(ValueError):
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
    "rust_dax_converter",
    "DAX converter",
    RustDaxConverterError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def _mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif type(a) is dict:
            if a.keys() != b.keys():
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            fields = tuple(a.__dataclass_fields__)
            pending.extend((getattr(a, f), getattr(b, f)) for f in fields)
        elif a != b:
            return False
    return True


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(_mode(), oracle_call, native_call, equivalent=_same)


@dataclass
class _Text:
    escapes: dict[str, str]
    size: int = 0

    def __call__(self, value: str) -> str:
        if not isinstance(value, str):
            raise RustDaxConverterError("DAX converter text must be a str.")
        if len(value) > MAX_STRING:
            raise RustDaxConverterError("DAX converter text budget exceeded.")
        try:
            encoded = value.encode("utf-8")
        except UnicodeEncodeError:
            raise RustDaxConverterError("DAX converter text encoding is unsupported.") from None
        self.size += len(encoded)
        if self.size > MAX_REQUEST_BYTES:
            raise RustDaxConverterError("DAX converter request budget exceeded.")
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
        raise RustDaxConverterError("DAX converter scalar depth budget exceeded.")
    counter[0] += 1
    if counter[0] > MAX_SCALAR_NODES:
        raise RustDaxConverterError("DAX converter scalar node budget exceeded.")
    if value is None:
        return ["null", None]
    if isinstance(value, bool):
        return ["bool", bool(value)]
    if isinstance(value, int):
        if value.bit_length() > 14_285:
            raise RustDaxConverterError("DAX converter integer budget exceeded.")
        raw = str(int(value))
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustDaxConverterError("DAX converter integer budget exceeded.")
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
            raise RustDaxConverterError("DAX converter value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustDaxConverterError("DAX converter collection budget exceeded.")
        tag = "list" if isinstance(value, list) else "tuple"
        inner_path = path | {obj_id}
        return [
            tag,
            [_encode_scalar(item, text, counter, depth + 1, inner_path) for item in value],
        ]
    if isinstance(value, Mapping):
        obj_id = id(value)
        if obj_id in path:
            raise RustDaxConverterError("DAX converter value cycle is unsupported.")
        if len(value) > MAX_ITEMS:
            raise RustDaxConverterError("DAX converter collection budget exceeded.")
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
    raise RustDaxConverterError("DAX converter value type is unsupported.")


def _encode_str_collection(items: Any, text: _Text) -> list[str]:
    if items is None:
        return []
    if not isinstance(items, (set, frozenset, list, tuple)):
        raise RustDaxConverterError("DAX converter collection must be a set or sequence.")
    if len(items) > MAX_ITEMS:
        raise RustDaxConverterError("DAX converter collection budget exceeded.")
    out: list[str] = []
    for item in items:
        if not isinstance(item, str):
            raise RustDaxConverterError("DAX converter collection items must be strings.")
        out.append(text(item))
    return out


def _binary() -> Path:
    return configured_rust_binary(
        "dataviz-dax-converter",
        BINARY_ENV,
        RustDaxConverterError,
        "DAX converter",
        check_override_parents=False,
        empty_override_uses_default=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=_binary())


def _response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        error = (
            _ORACLE_ERRORS.get(response["class"]) if isinstance(response["class"], str) else None
        )
        if error is not None and isinstance(response["message"], str):
            raise error(response["message"])
    _BRIDGE.rejected(response)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    try:
        payload = json.dumps(
            request, ensure_ascii=True, allow_nan=False, separators=(",", ":")
        ).encode("ascii")
    except (TypeError, ValueError, RecursionError):
        raise RustDaxConverterError("DAX converter request is not encodable.") from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustDaxConverterError("DAX converter request budget exceeded.")
    raw = _invoke(payload, deadline)
    response = _response(raw)
    if response.get("status") == "ok":
        return response
    _fail(response)
    raise RustDaxConverterError("DAX converter worker returned an unsupported response.")


def _parse_str_list(value: Any) -> list[str]:
    if not isinstance(value, list) or not all(type(item) is str for item in value):
        raise RustDaxConverterError("DAX converter string list payload is invalid.")
    return list(value)


def _reconstruct_diagnostic(payload: Any, diagnostic_cls: Callable[..., _T]) -> _T:
    if not isinstance(payload, dict) or set(payload) != _DIAGNOSTIC_KEYS:
        raise RustDaxConverterError("DAX converter diagnostic payload shape is invalid.")
    status = payload["status"]
    category = payload["category"]
    original = payload["original"]
    dax = payload["dax"]
    reason = payload["reason"]
    if (
        type(status) is not str
        or type(category) is not str
        or type(original) is not str
        or (dax is not None and type(dax) is not str)
        or type(reason) is not str
    ):
        raise RustDaxConverterError("DAX converter diagnostic field types are invalid.")
    manual_steps = _parse_str_list(payload["manual_steps"])
    return diagnostic_cls(
        status=status,
        category=category,
        original=original,
        dax=dax,
        reason=reason,
        manual_steps=manual_steps,
    )


def _reconstruct_suggestion(payload: Any) -> dict[str, Any]:
    if not isinstance(payload, dict) or set(payload) != _SUGGESTION_KEYS:
        raise RustDaxConverterError("DAX converter suggestion payload shape is invalid.")
    original = payload["original"]
    dax_suggestion = payload["dax_suggestion"]
    complexity = payload["complexity"]
    guide = payload["guide"]
    translation_status = payload["translation_status"]
    if (
        type(original) is not str
        or (dax_suggestion is not None and type(dax_suggestion) is not str)
        or type(complexity) is not str
        or (guide is not None and type(guide) is not str)
        or type(translation_status) is not str
    ):
        raise RustDaxConverterError("DAX converter suggestion field types are invalid.")
    return {
        "original": original,
        "dax_suggestion": dax_suggestion,
        "complexity": complexity,
        "notes": _parse_str_list(payload["notes"]),
        "manual_steps": _parse_str_list(payload["manual_steps"]),
        "guide": guide,
        "translation_status": translation_status,
    }


def contains_tableau_residual_syntax_native(expression: str) -> bool:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "contains_tableau_residual_syntax",
            "expression": text(expression),
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not bool:
        raise RustDaxConverterError("DAX converter residual syntax response is invalid.")
    return response["result"]


def convert_tableau_to_dax_native(
    tableau_formula: str,
    table_name: str = "Table",
    known_measures: set[str] | None = None,
    known_columns: set[str] | None = None,
) -> str | None:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "convert_tableau_to_dax",
            "tableau_formula": text(tableau_formula),
            "table_name": text(table_name),
            "known_measures": _encode_str_collection(known_measures, text),
            "known_columns": _encode_str_collection(known_columns, text),
        }
    )
    if set(response) != {"protocol", "status", "dax"}:
        raise RustDaxConverterError("DAX converter response shape is invalid.")
    dax = response["dax"]
    if dax is not None and type(dax) is not str:
        raise RustDaxConverterError("DAX converter formula payload must be a str or None.")
    return dax


def convert_tableau_to_dax_diagnostic_native(
    tableau_formula: str,
    table_name: str,
    known_measures: set[str] | None,
    known_columns: set[str] | None,
    diagnostic_cls: type[_T],
) -> _T:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "convert_tableau_to_dax_diagnostic",
            "tableau_formula": text(tableau_formula),
            "table_name": text(table_name),
            "known_measures": _encode_str_collection(known_measures, text),
            "known_columns": _encode_str_collection(known_columns, text),
        }
    )
    if set(response) != {"protocol", "status", "diagnostic"}:
        raise RustDaxConverterError("DAX converter diagnostic response shape is invalid.")
    return _reconstruct_diagnostic(response["diagnostic"], diagnostic_cls)


def diagnose_filter_native(
    field: str,
    kind: str,
    values: list[str] | None,
    min_value: str | None,
    max_value: str | None,
    is_action: bool,
    diagnostic_cls: type[_T],
) -> _T:
    if min_value is not None and not isinstance(min_value, str):
        raise RustDaxConverterError("DAX converter min_value must be a str or None.")
    if max_value is not None and not isinstance(max_value, str):
        raise RustDaxConverterError("DAX converter max_value must be a str or None.")
    if not isinstance(is_action, bool):
        raise RustDaxConverterError("DAX converter is_action must be a bool.")
    text = _Text(escapes={})
    encoded_values: list[str] | None = None
    if values is not None:
        if not isinstance(values, (list, tuple)):
            raise RustDaxConverterError("DAX converter filter values must be a list.")
        if len(values) > MAX_ITEMS:
            raise RustDaxConverterError("DAX converter collection budget exceeded.")
        encoded_values = [text(v) for v in values]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "diagnose_filter",
            "field": text(field),
            "kind": text(kind),
            "values": encoded_values,
            "min_value": text(min_value) if min_value is not None else None,
            "max_value": text(max_value) if max_value is not None else None,
            "is_action": bool(is_action),
            "escapes": text.escapes,
        }
    )
    if set(response) != {"protocol", "status", "diagnostic"}:
        raise RustDaxConverterError("DAX converter diagnostic response shape is invalid.")
    return _reconstruct_diagnostic(response["diagnostic"], diagnostic_cls)


def suggest_dax_native(tableau_formula: str) -> dict[str, Any]:
    text = _Text(escapes={})
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "suggest_dax",
            "tableau_formula": text(tableau_formula),
        }
    )
    if set(response) != {"protocol", "status", "suggestion"}:
        raise RustDaxConverterError("DAX converter suggestion response shape is invalid.")
    return _reconstruct_suggestion(response["suggestion"])


def generate_dax_report_native(calculations: list[dict[str, Any]]) -> str:
    if not isinstance(calculations, (list, tuple)):
        raise RustDaxConverterError("DAX converter calculations must be a list.")
    if len(calculations) > MAX_ITEMS:
        raise RustDaxConverterError("DAX converter collection budget exceeded.")
    text = _Text(escapes={})
    counter = [0]
    encoded_calcs: list[Any] = []
    for item in calculations:
        if not isinstance(item, Mapping):
            raise RustDaxConverterError("DAX converter calculation entry must be a mapping.")
        encoded_calcs.append(_encode_scalar(item, text, counter))
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_dax_report",
            "calculations": encoded_calcs,
            "escapes": text.escapes,
        }
    )
    if set(response) != {"protocol", "status", "report"} or type(response["report"]) is not str:
        raise RustDaxConverterError("DAX converter report response is invalid.")
    return response["report"]


def dispatch_contains_tableau_residual_syntax(
    expression: str,
    oracle: Callable[[str], bool],
) -> bool:
    return _dispatch(
        lambda: oracle(expression),
        lambda: contains_tableau_residual_syntax_native(expression),
    )


def dispatch_convert_tableau_to_dax(
    tableau_formula: str,
    table_name: str,
    known_measures: set[str] | None,
    known_columns: set[str] | None,
    oracle: Callable[[str, str, set[str] | None, set[str] | None], str | None],
) -> str | None:
    return _dispatch(
        lambda: oracle(tableau_formula, table_name, known_measures, known_columns),
        lambda: convert_tableau_to_dax_native(
            tableau_formula, table_name, known_measures, known_columns
        ),
    )


def dispatch_convert_tableau_to_dax_diagnostic(
    tableau_formula: str,
    table_name: str,
    known_measures: set[str] | None,
    known_columns: set[str] | None,
    oracle: Callable[[str, str, set[str] | None, set[str] | None], _T],
    diagnostic_cls: type[_T],
) -> _T:
    return _dispatch(
        lambda: oracle(tableau_formula, table_name, known_measures, known_columns),
        lambda: convert_tableau_to_dax_diagnostic_native(
            tableau_formula, table_name, known_measures, known_columns, diagnostic_cls
        ),
    )


def dispatch_diagnose_filter(
    field: str,
    kind: str,
    values: list[str] | None,
    min_value: str | None,
    max_value: str | None,
    is_action: bool,
    oracle: Callable[[str, str, list[str] | None, str | None, str | None, bool], _T],
    diagnostic_cls: type[_T],
) -> _T:
    return _dispatch(
        lambda: oracle(field, kind, values, min_value, max_value, is_action),
        lambda: diagnose_filter_native(
            field, kind, values, min_value, max_value, is_action, diagnostic_cls
        ),
    )


def dispatch_suggest_dax(
    tableau_formula: str,
    oracle: Callable[[str], dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(tableau_formula),
        lambda: suggest_dax_native(tableau_formula),
    )


def dispatch_generate_dax_report(
    calculations: list[dict[str, Any]],
    oracle: Callable[[list[dict[str, Any]]], str],
) -> str:
    return _dispatch(
        lambda: oracle(calculations),
        lambda: generate_dax_report_native(calculations),
    )
