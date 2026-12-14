from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from datetime import date, datetime
from decimal import DefaultContext, getcontext
from pathlib import Path
from typing import Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

PROTOCOL = "dataviz.dax_table_result_comparator.v1"
MODE_ENV = "DATAVIZ_DAX_TABLE_RESULT_COMPARATOR_MODE"
BINARY_ENV = "DATAVIZ_DAX_TABLE_RESULT_COMPARATOR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_DEPTH = 32
MAX_NODES = 1_500_000
MAX_ITEMS = 262_144
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0

_NOT_EVALUABLE_KEYS = frozenset(
    {
        "visual_id",
        "measure",
        "status",
        "cause",
        "expected_rows",
        "actual_rows",
        "checked_values",
        "missing_groups",
        "extra_groups",
        "ignored_blank_extra_groups",
        "key_type_coercions",
        "case_surrogate_coercions",
        "value_mismatches",
    }
)
_EVALUATED_KEYS = _NOT_EVALUABLE_KEYS | frozenset(
    {
        "duplicate_expected_groups",
        "duplicate_actual_groups",
        "malformed_rows",
        "ignored_forecast_rows",
    }
)
_logger = logging.getLogger(__name__)


class RustDaxTableResultComparatorError(ValueError):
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
    "rust_dax_table_result_comparator",
    "DAX table result comparator",
    RustDaxTableResultComparatorError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-dax-table-result-comparator", BINARY_ENV, RustDaxTableResultComparatorError, "DAX table result comparator",
        check_override_parents=False,
    )


def _check_decimal_context() -> None:
    ctx = getcontext()
    if (
        ctx.prec != DefaultContext.prec
        or ctx.rounding != DefaultContext.rounding
        or ctx.Emin != DefaultContext.Emin
        or ctx.Emax != DefaultContext.Emax
        or ctx.clamp != DefaultContext.clamp
        or ctx.traps != DefaultContext.traps
    ):
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator requires default decimal context."
        )


def _check_str(value: Any, text_bytes: list[int]) -> str:
    if type(value) is not str:
        raise RustDaxTableResultComparatorError("DAX table result comparator text must be a str.")
    if len(value) > MAX_STRING:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator text budget exceeded."
        )
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator text encoding is unsupported."
        ) from None
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator request budget exceeded."
        )
    return value


def _encode_value(
    value: Any,
    depth: int,
    nodes: list[int],
    text_bytes: list[int],
) -> Any:
    nodes[0] += 1
    if depth > MAX_DEPTH or nodes[0] > MAX_NODES:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator structural budget exceeded."
        )
    if value is None:
        return None
    val_type = type(value)
    if val_type is bool:
        return value
    if val_type is int:
        if value.bit_length() > 14_285:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator integer budget exceeded."
            )
        raw = str(value)
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator integer budget exceeded."
            )
        return value
    if val_type is float:
        if not math.isfinite(value):
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator nonfinite float is unsupported."
            )
        return value
    if val_type is datetime:
        normalized = (
            value.date().isoformat()
            if value.time().isoformat() == "00:00:00"
            else value.isoformat()
        )
        return _check_str(normalized, text_bytes)
    if val_type is date:
        return _check_str(value.isoformat(), text_bytes)
    if val_type is str:
        return _check_str(value, text_bytes)
    if val_type is list:
        if len(value) > MAX_ITEMS:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator collection budget exceeded."
            )
        return [_encode_value(item, depth + 1, nodes, text_bytes) for item in value]
    if val_type is dict:
        if len(value) > MAX_ITEMS:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator collection budget exceeded."
            )
        encoded: dict[str, Any] = {}
        for k, v in value.items():
            encoded[_check_str(k, text_bytes)] = _encode_value(v, depth + 1, nodes, text_bytes)
        return encoded
    raise RustDaxTableResultComparatorError(
        "DAX table result comparator input value type is unsupported."
    )


def _check_tolerance(value: Any, label: str) -> float:
    if type(value) not in (int, float):
        raise RustDaxTableResultComparatorError(
            f"DAX table result comparator {label} must be numeric."
        )
    fval = float(value)
    if not math.isfinite(fval) or fval < 0.0:
        raise RustDaxTableResultComparatorError(
            f"DAX table result comparator {label} must be finite and non-negative."
        )
    return fval


def _encode_field_set(
    value: set[str] | None,
    text_bytes: list[int],
    label: str,
) -> list[str]:
    if value is None:
        return []
    if type(value) not in (set, frozenset):
        raise RustDaxTableResultComparatorError(
            f"DAX table result comparator {label} must be a set or None."
        )
    if len(value) > MAX_ITEMS:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator collection budget exceeded."
        )
    return sorted(_check_str(item, text_bytes) for item in value)


def _encode_surrogates(
    value: dict[str, str] | None,
    text_bytes: list[int],
) -> dict[str, str]:
    if value is None:
        return {}
    if type(value) is not dict:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator case_surrogate_group_fields must be a dict or None."
        )
    if len(value) > MAX_ITEMS:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator collection budget exceeded."
        )
    return {_check_str(k, text_bytes): _check_str(v, text_bytes) for k, v in value.items()}


def _request(
    visual_id: str,
    measure: str,
    visual: dict[str, Any],
    expected_result: dict[str, list[Any]],
    actual_rows: list[dict[str, Any]],
    *,
    relative_tolerance: float,
    absolute_tolerance: float,
    blank_false_group_fields: set[str] | None,
    blank_empty_string_group_fields: set[str] | None,
    case_surrogate_group_fields: dict[str, str] | None,
) -> bytes:
    _check_decimal_context()
    text_bytes = [0]
    nodes = [1]
    if type(visual) is not dict:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator visual must be a dict."
        )
    if type(expected_result) is not dict:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator expected_result must be a dict."
        )
    if type(actual_rows) is not list:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator actual_rows must be a list."
        )
    request = {
        "protocol": PROTOCOL,
        "visual_id": _check_str(visual_id, text_bytes),
        "measure": _check_str(measure, text_bytes),
        "visual": _encode_value(visual, 2, nodes, text_bytes),
        "expected_result": _encode_value(expected_result, 2, nodes, text_bytes),
        "actual_rows": _encode_value(actual_rows, 2, nodes, text_bytes),
        "relative_tolerance": _check_tolerance(relative_tolerance, "relative_tolerance"),
        "absolute_tolerance": _check_tolerance(absolute_tolerance, "absolute_tolerance"),
        "blank_false_group_fields": _encode_field_set(
            blank_false_group_fields, text_bytes, "blank_false_group_fields"
        ),
        "blank_empty_string_group_fields": _encode_field_set(
            blank_empty_string_group_fields, text_bytes, "blank_empty_string_group_fields"
        ),
        "case_surrogate_group_fields": _encode_surrogates(
            case_surrogate_group_fields, text_bytes
        ),
    }
    return _BRIDGE.encode(request)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def _response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _validate_result(result: Any) -> dict[str, Any]:
    if type(result) is not dict:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator result must be an object."
        )
    status = result.get("status")
    if status == "not_evaluable":
        if set(result) != _NOT_EVALUABLE_KEYS:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator not_evaluable schema mismatch."
            )
        if type(result["cause"]) is not str:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator not_evaluable cause must be a str."
            )
    elif status in {"match", "mismatch"}:
        if set(result) != _EVALUATED_KEYS:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator evaluated schema mismatch."
            )
        if result["cause"] is not None:
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator evaluated cause must be None."
            )
        if (
            type(result["ignored_forecast_rows"]) is not int
            or result["ignored_forecast_rows"] < 0
        ):
            raise RustDaxTableResultComparatorError(
                "DAX table result comparator ignored_forecast_rows invalid."
            )
        for list_field in ("duplicate_expected_groups", "duplicate_actual_groups", "malformed_rows"):
            if type(result[list_field]) is not list:
                raise RustDaxTableResultComparatorError(
                    f"DAX table result comparator {list_field} must be a list."
                )
    else:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator status is invalid."
        )
    if type(result["visual_id"]) is not str or type(result["measure"]) is not str:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator identifiers must be str."
        )
    for int_field in ("expected_rows", "actual_rows", "checked_values"):
        if type(result[int_field]) is not int or result[int_field] < 0:
            raise RustDaxTableResultComparatorError(
                f"DAX table result comparator {int_field} invalid."
            )
    for list_field in (
        "missing_groups",
        "extra_groups",
        "ignored_blank_extra_groups",
        "key_type_coercions",
        "case_surrogate_coercions",
        "value_mismatches",
    ):
        if type(result[list_field]) is not list:
            raise RustDaxTableResultComparatorError(
                f"DAX table result comparator {list_field} must be a list."
            )
    return result


def _reconstruct(response: dict[str, Any]) -> dict[str, Any]:
    if response.get("status") != "ok":
        _BRIDGE.rejected(response)
    if set(response) != {"protocol", "status", "result"}:
        raise RustDaxTableResultComparatorError(
            "DAX table result comparator worker returned an unsupported response."
        )
    return _validate_result(response["result"])


def compare_visual_rows_native(
    visual_id: str,
    measure: str,
    visual: dict[str, Any],
    expected_result: dict[str, list[Any]],
    actual_rows: list[dict[str, Any]],
    *,
    relative_tolerance: float = 1e-9,
    absolute_tolerance: float = 1e-8,
    blank_false_group_fields: set[str] | None = None,
    blank_empty_string_group_fields: set[str] | None = None,
    case_surrogate_group_fields: dict[str, str] | None = None,
) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request(
        visual_id,
        measure,
        visual,
        expected_result,
        actual_rows,
        relative_tolerance=relative_tolerance,
        absolute_tolerance=absolute_tolerance,
        blank_false_group_fields=blank_false_group_fields,
        blank_empty_string_group_fields=blank_empty_string_group_fields,
        case_surrogate_group_fields=case_surrogate_group_fields,
    )
    raw = _invoke(payload, deadline)
    response = _response(raw)
    return _reconstruct(response)


def _equal(left: Any, right: Any) -> bool:
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return list(left) == list(right) and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    if isinstance(left, tuple) and isinstance(right, tuple):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _dispatch(
    oracle_call: Callable[[], dict[str, Any]],
    native_call: Callable[[], dict[str, Any]],
) -> dict[str, Any]:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_equal)


def dispatch_compare_visual_rows(
    visual_id: str,
    measure: str,
    visual: dict[str, Any],
    expected_result: dict[str, list[Any]],
    actual_rows: list[dict[str, Any]],
    oracle: Callable[..., dict[str, Any]],
    *,
    relative_tolerance: float = 1e-9,
    absolute_tolerance: float = 1e-8,
    blank_false_group_fields: set[str] | None = None,
    blank_empty_string_group_fields: set[str] | None = None,
    case_surrogate_group_fields: dict[str, str] | None = None,
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(
            visual_id,
            measure,
            visual,
            expected_result,
            actual_rows,
            relative_tolerance=relative_tolerance,
            absolute_tolerance=absolute_tolerance,
            blank_false_group_fields=blank_false_group_fields,
            blank_empty_string_group_fields=blank_empty_string_group_fields,
            case_surrogate_group_fields=case_surrogate_group_fields,
        ),
        lambda: compare_visual_rows_native(
            visual_id,
            measure,
            visual,
            expected_result,
            actual_rows,
            relative_tolerance=relative_tolerance,
            absolute_tolerance=absolute_tolerance,
            blank_false_group_fields=blank_false_group_fields,
            blank_empty_string_group_fields=blank_empty_string_group_fields,
            case_surrogate_group_fields=case_surrogate_group_fields,
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustDaxTableResultComparatorError",
    "compare_visual_rows_native",
    "configured_binary",
    "configured_mode",
    "dispatch_compare_visual_rows",
]
