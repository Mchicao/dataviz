from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.validation.visual_rubric import DimensionScore, RubricEvaluation

PROTOCOL = "dataviz.visual_rubric.v1"
MODE_ENV = "DATAVIZ_VISUAL_RUBRIC_MODE"
BINARY_ENV = "DATAVIZ_VISUAL_RUBRIC_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_DEPTH = 64
MAX_NODES = 1_500_000
MAX_ITEMS = 262_144
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0

_DIMENSION_ORDER = (
    "layout",
    "densidad",
    "color",
    "titulos",
    "interaccion",
    "fidelidad_al_origen",
)
_DIM_KEYS = frozenset({"dimension", "status", "score", "cause", "observations"})
_DIM_STATUSES = frozenset({"scored", "not_evaluable", "requires_manual_review"})
_EVAL_KEYS = frozenset(
    {
        "case_id",
        "dimensions",
        "score_intrinseco",
        "score_fidelidad",
        "verdict",
        "causes",
        "p0_breaches",
    }
)
_VERDICTS = frozenset({"design_equivalence", "partial", "requires_manual_review", "blocked"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustVisualRubricError(ValueError):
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
    "rust_visual_rubric",
    "Visual rubric",
    RustVisualRubricError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-visual-rubric", BINARY_ENV, RustVisualRubricError, "Visual rubric",
        check_override_parents=False,
    )


def _check_str(value: Any, text_bytes: list[int]) -> str:
    if type(value) is not str:
        raise RustVisualRubricError("Visual rubric text must be a str.")
    if len(value) > MAX_STRING:
        raise RustVisualRubricError("Visual rubric text budget exceeded.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise RustVisualRubricError("Visual rubric text encoding is unsupported.") from None
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustVisualRubricError("Visual rubric request budget exceeded.")
    return value


def _encode_value(
    value: Any,
    depth: int,
    nodes: list[int],
    text_bytes: list[int],
    active: set[int],
) -> Any:
    nodes[0] += 1
    if depth > MAX_DEPTH or nodes[0] > MAX_NODES:
        raise RustVisualRubricError("Visual rubric structural budget exceeded.")
    if value is None:
        return None
    val_type = type(value)
    if val_type is bool:
        return value
    if val_type is int:
        if value.bit_length() > 14_285:
            raise RustVisualRubricError("Visual rubric integer budget exceeded.")
        raw = str(value)
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustVisualRubricError("Visual rubric integer budget exceeded.")
        return value
    if val_type is float:
        if not math.isfinite(value):
            raise RustVisualRubricError("Visual rubric nonfinite float is unsupported.")
        return value
    if val_type is str:
        return _check_str(value, text_bytes)
    if val_type is list:
        if len(value) > MAX_ITEMS:
            raise RustVisualRubricError("Visual rubric collection budget exceeded.")
        obj_id = id(value)
        if obj_id in active:
            raise RustVisualRubricError("Visual rubric input contains a reference cycle.")
        active.add(obj_id)
        try:
            return [_encode_value(item, depth + 1, nodes, text_bytes, active) for item in value]
        finally:
            active.discard(obj_id)
    if val_type is dict:
        if len(value) > MAX_ITEMS:
            raise RustVisualRubricError("Visual rubric collection budget exceeded.")
        obj_id = id(value)
        if obj_id in active:
            raise RustVisualRubricError("Visual rubric input contains a reference cycle.")
        active.add(obj_id)
        try:
            encoded: dict[str, Any] = {}
            for k, v in value.items():
                encoded[_check_str(k, text_bytes)] = _encode_value(
                    v, depth + 1, nodes, text_bytes, active
                )
            return encoded
        finally:
            active.discard(obj_id)
    raise RustVisualRubricError("Visual rubric input value type is unsupported.")


def _encode_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def _response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _reconstruct_envelope(response: dict[str, Any]) -> Any:
    if response.get("status") != "ok":
        _BRIDGE.rejected(response)
    if set(response) != {"protocol", "status", "result"}:
        raise RustVisualRubricError("Visual rubric worker returned an unsupported response.")
    return response["result"]


def _validate_opt_float(value: Any, label: str) -> float | None:
    if value is None:
        return None
    if type(value) is not float or not math.isfinite(value):
        raise RustVisualRubricError(f"Visual rubric {label} must be float or None.")
    return value


def _validate_dimension(raw: Any, expected_dimension: str | None = None) -> DimensionScore:
    from core.validation.visual_rubric import DimensionScore

    if type(raw) is not dict or set(raw) != _DIM_KEYS:
        raise RustVisualRubricError("Visual rubric dimension schema mismatch.")
    dimension = raw["dimension"]
    if type(dimension) is not str or dimension not in _DIMENSION_ORDER:
        raise RustVisualRubricError("Visual rubric dimension name is invalid.")
    if expected_dimension is not None and dimension != expected_dimension:
        raise RustVisualRubricError("Visual rubric dimension name mismatch.")
    status = raw["status"]
    if type(status) is not str or status not in _DIM_STATUSES:
        raise RustVisualRubricError("Visual rubric dimension status is invalid.")
    score = _validate_opt_float(raw["score"], "score")
    cause = raw["cause"]
    if cause is not None and type(cause) is not str:
        raise RustVisualRubricError("Visual rubric dimension cause must be str or None.")
    observations = raw["observations"]
    if type(observations) is not dict:
        raise RustVisualRubricError("Visual rubric dimension observations must be dict.")
    return DimensionScore(
        dimension=dimension,
        status=status,
        score=score,
        cause=cause,
        observations=observations,
    )


def _validate_evaluation(raw: Any, expected_case_id: str) -> RubricEvaluation:
    from core.validation.visual_rubric import RubricEvaluation

    if type(raw) is not dict or set(raw) != _EVAL_KEYS:
        raise RustVisualRubricError("Visual rubric evaluation schema mismatch.")
    case_id = raw["case_id"]
    if type(case_id) is not str or case_id != expected_case_id:
        raise RustVisualRubricError("Visual rubric evaluation case_id mismatch.")
    dims_raw = raw["dimensions"]
    if type(dims_raw) is not dict or tuple(dims_raw) != _DIMENSION_ORDER:
        raise RustVisualRubricError("Visual rubric evaluation dimensions order mismatch.")
    dimensions = {
        name: _validate_dimension(dims_raw[name], expected_dimension=name)
        for name in _DIMENSION_ORDER
    }
    score_intrinseco = _validate_opt_float(raw["score_intrinseco"], "score_intrinseco")
    score_fidelidad = _validate_opt_float(raw["score_fidelidad"], "score_fidelidad")
    verdict = raw["verdict"]
    if type(verdict) is not str or verdict not in _VERDICTS:
        raise RustVisualRubricError("Visual rubric evaluation verdict is invalid.")
    causes_raw = raw["causes"]
    if type(causes_raw) is not list or not all(type(item) is str for item in causes_raw):
        raise RustVisualRubricError("Visual rubric evaluation causes must be list[str].")
    breaches_raw = raw["p0_breaches"]
    if type(breaches_raw) is not list or not all(type(item) is dict for item in breaches_raw):
        raise RustVisualRubricError("Visual rubric evaluation p0_breaches must be list[dict].")
    return RubricEvaluation(
        case_id=case_id,
        dimensions=dimensions,
        score_intrinseco=score_intrinseco,
        score_fidelidad=score_fidelidad,
        verdict=verdict,
        causes=tuple(causes_raw),
        p0_breaches=tuple(breaches_raw),
    )


def _run_worker(request: dict[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _encode_request(request)
    raw = _invoke(payload, deadline)
    response = _response(raw)
    return _reconstruct_envelope(response)


def _require_dict_or_none(value: Any, label: str) -> dict[str, Any] | None:
    if value is None:
        return None
    if type(value) is not dict:
        raise RustVisualRubricError(f"Visual rubric {label} must be a dict or None.")
    return value


def _require_list(value: Any, label: str) -> list[Any]:
    if type(value) is not list:
        raise RustVisualRubricError(f"Visual rubric {label} must be a list.")
    return value


def _require_list_or_none(value: Any, label: str) -> list[Any] | None:
    if value is None:
        return None
    if type(value) is not list:
        raise RustVisualRubricError(f"Visual rubric {label} must be a list or None.")
    return value


def score_layout_native(visuals: list[dict[str, Any]]) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_layout",
        "visuals": _encode_value(_require_list(visuals, "visuals"), 2, nodes, text_bytes, active),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="layout")


def score_density_native(
    visuals: list[dict[str, Any]],
    results_visuals: dict[str, Any] | None,
) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_density",
        "visuals": _encode_value(_require_list(visuals, "visuals"), 2, nodes, text_bytes, active),
        "results_visuals": _encode_value(
            _require_dict_or_none(results_visuals, "results_visuals"), 2, nodes, text_bytes, active
        ),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="densidad")


def score_titles_native(visuals: list[dict[str, Any]]) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_titles",
        "visuals": _encode_value(_require_list(visuals, "visuals"), 2, nodes, text_bytes, active),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="titulos")


def score_color_native(visuals: list[dict[str, Any]]) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_color",
        "visuals": _encode_value(_require_list(visuals, "visuals"), 2, nodes, text_bytes, active),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="color")


def score_interaction_native(
    visuals: list[dict[str, Any]],
    interactions: list[dict[str, Any]] | None,
) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_interaction",
        "visuals": _encode_value(_require_list(visuals, "visuals"), 2, nodes, text_bytes, active),
        "interactions": _encode_value(
            _require_list_or_none(interactions, "interactions"), 2, nodes, text_bytes, active
        ),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="interaccion")


def score_fidelity_native(
    reference_payload: dict[str, Any] | None,
    actual_payload: dict[str, Any] | None,
) -> DimensionScore:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    request = {
        "protocol": PROTOCOL,
        "op": "score_fidelity",
        "reference_payload": _encode_value(
            _require_dict_or_none(reference_payload, "reference_payload"),
            2,
            nodes,
            text_bytes,
            active,
        ),
        "actual_payload": _encode_value(
            _require_dict_or_none(actual_payload, "actual_payload"),
            2,
            nodes,
            text_bytes,
            active,
        ),
    }
    return _validate_dimension(_run_worker(request), expected_dimension="fidelidad_al_origen")


def evaluate_case_native(
    case_id: str,
    payload: dict[str, Any] | None,
    reference_payload: dict[str, Any] | None = None,
) -> RubricEvaluation:
    text_bytes = [0]
    nodes = [1]
    active: set[int] = set()
    checked_case_id = _check_str(case_id, text_bytes)
    request = {
        "protocol": PROTOCOL,
        "op": "evaluate_case",
        "case_id": checked_case_id,
        "payload": _encode_value(
            _require_dict_or_none(payload, "payload"), 2, nodes, text_bytes, active
        ),
        "reference_payload": _encode_value(
            _require_dict_or_none(reference_payload, "reference_payload"),
            2,
            nodes,
            text_bytes,
            active,
        ),
    }
    return _validate_evaluation(_run_worker(request), checked_case_id)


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
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    comparable: Callable[[_T], dict[str, Any]],
) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(),
        oracle_call,
        native_call,
        equivalent=lambda native, original: _equal(comparable(native), comparable(original)),
    )


def dispatch_score_layout(
    visuals: list[dict[str, Any]],
    oracle: Callable[[list[dict[str, Any]]], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(visuals),
        lambda: score_layout_native(visuals),
        lambda score: score.to_dict(),
    )


def dispatch_score_density(
    visuals: list[dict[str, Any]],
    results_visuals: dict[str, Any] | None,
    oracle: Callable[[list[dict[str, Any]], dict[str, Any] | None], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(visuals, results_visuals),
        lambda: score_density_native(visuals, results_visuals),
        lambda score: score.to_dict(),
    )


def dispatch_score_titles(
    visuals: list[dict[str, Any]],
    oracle: Callable[[list[dict[str, Any]]], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(visuals),
        lambda: score_titles_native(visuals),
        lambda score: score.to_dict(),
    )


def dispatch_score_color(
    visuals: list[dict[str, Any]],
    oracle: Callable[[list[dict[str, Any]]], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(visuals),
        lambda: score_color_native(visuals),
        lambda score: score.to_dict(),
    )


def dispatch_score_interaction(
    visuals: list[dict[str, Any]],
    interactions: list[dict[str, Any]] | None,
    oracle: Callable[[list[dict[str, Any]], list[dict[str, Any]] | None], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(visuals, interactions),
        lambda: score_interaction_native(visuals, interactions),
        lambda score: score.to_dict(),
    )


def dispatch_score_fidelity(
    reference_payload: dict[str, Any] | None,
    actual_payload: dict[str, Any] | None,
    oracle: Callable[[dict[str, Any] | None, dict[str, Any] | None], DimensionScore],
) -> DimensionScore:
    return _dispatch(
        lambda: oracle(reference_payload, actual_payload),
        lambda: score_fidelity_native(reference_payload, actual_payload),
        lambda score: score.to_dict(),
    )


def dispatch_evaluate_case(
    case_id: str,
    payload: dict[str, Any] | None,
    reference_payload: dict[str, Any] | None,
    oracle: Callable[[str, dict[str, Any] | None, dict[str, Any] | None], RubricEvaluation],
) -> RubricEvaluation:
    return _dispatch(
        lambda: oracle(case_id, payload, reference_payload),
        lambda: evaluate_case_native(case_id, payload, reference_payload),
        lambda evaluation: evaluation.to_dict(),
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustVisualRubricError",
    "configured_binary",
    "configured_mode",
    "dispatch_evaluate_case",
    "dispatch_score_color",
    "dispatch_score_density",
    "dispatch_score_fidelity",
    "dispatch_score_interaction",
    "dispatch_score_layout",
    "dispatch_score_titles",
    "evaluate_case_native",
    "score_color_native",
    "score_density_native",
    "score_fidelity_native",
    "score_interaction_native",
    "score_layout_native",
    "score_titles_native",
]
