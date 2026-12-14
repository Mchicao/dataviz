from __future__ import annotations

import json
import logging
import math
import os
import stat
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.semantic_ir import Expression, Metric, SemanticModel
from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, Failure, RustBridge

if TYPE_CHECKING:
    from core.validation.dax_oracle import VisualOracle

PROTOCOL = "dataviz.dax_oracle.v1"
MODE_ENV = "DATAVIZ_DAX_ORACLE_MODE"
BINARY_ENV = "DATAVIZ_DAX_ORACLE_BINARY"
MAX_INPUT_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_PATH_BYTES = 16_384
MAX_EXPR_DEPTH = 64
MAX_EXPR_NODES = 200_000
MAX_SCALAR_NODES = 262_144
MAX_ITEMS = 65_536
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0

_logger = logging.getLogger(__name__)


class RustDaxOracleError(ValueError):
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
    "rust_dax_oracle",
    "DAX oracle",
    RustDaxOracleError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-dax-oracle", BINARY_ENV, RustDaxOracleError, "DAX oracle",
        check_override_parents=False,
    )


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustDaxOracleError("DAX oracle path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustDaxOracleError("DAX oracle path must be valid UTF-8.") from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustDaxOracleError("DAX oracle path budget exceeded.")


def _read_bounded_json_file(path_like: Any) -> str:
    if isinstance(path_like, Path):
        path = path_like
    elif isinstance(path_like, (str, os.PathLike)):
        raw_path = os.fspath(path_like)
        if not isinstance(raw_path, str):
            raise RustDaxOracleError("DAX oracle path must be a str or Path.")
        path = Path(raw_path)
    else:
        raise RustDaxOracleError("DAX oracle path must be a str or Path.")
    _check_path_budget(str(path))
    if (
        path.is_symlink()
        or _is_junction(path)
        or path.parent.is_symlink()
        or _is_junction(path.parent)
    ):
        raise RustDaxOracleError("DAX oracle must not traverse symlinks or junctions.")
    try:
        st = path.lstat()
    except OSError:
        raise RustDaxOracleError("DAX oracle failed to stat input file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustDaxOracleError("DAX oracle must not read symlink or junction files.")
    if not stat.S_ISREG(st.st_mode):
        raise RustDaxOracleError("DAX oracle requires regular input files.")
    if st.st_size > MAX_INPUT_BYTES:
        raise RustDaxOracleError("DAX oracle input file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_INPUT_BYTES + 1)
    except OSError:
        raise RustDaxOracleError("DAX oracle failed to read input file.") from None
    if len(raw_bytes) > MAX_INPUT_BYTES:
        raise RustDaxOracleError("DAX oracle input file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustDaxOracleError("DAX oracle input file must be valid UTF-8.") from None


def _check_str(value: Any, text_bytes: list[int]) -> str:
    if not isinstance(value, str):
        raise RustDaxOracleError("DAX oracle text must be a str.")
    raw = str(value)
    if len(raw) > MAX_STRING:
        raise RustDaxOracleError("DAX oracle text budget exceeded.")
    try:
        encoded = raw.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxOracleError("DAX oracle text encoding is unsupported.") from None
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustDaxOracleError("DAX oracle request budget exceeded.")
    return raw


def _encode_scalar(
    value: Any,
    text_bytes: list[int],
    scalar_counter: list[int],
) -> list[Any]:
    scalar_counter[0] += 1
    if scalar_counter[0] > MAX_SCALAR_NODES:
        raise RustDaxOracleError("DAX oracle scalar node budget exceeded.")
    if value is None:
        return ["null", None]
    if isinstance(value, bool):
        return ["bool", bool(value)]
    if isinstance(value, int):
        if value.bit_length() > 14_285:
            raise RustDaxOracleError("DAX oracle integer budget exceeded.")
        raw = str(int(value))
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustDaxOracleError("DAX oracle integer budget exceeded.")
        return ["int", raw]
    if isinstance(value, float):
        fval = float(value)
        if math.isfinite(fval):
            return ["float", fval]
        if math.isnan(fval):
            return ["nonfinite", "nan"]
        return ["nonfinite", "inf" if fval > 0 else "-inf"]
    if isinstance(value, str):
        return ["str", _check_str(value, text_bytes)]
    raise RustDaxOracleError("DAX oracle scalar type is unsupported.")


def _serialize_expr(
    expression: Expression,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> dict[str, Any]:
    if not isinstance(expression, Expression):
        raise RustDaxOracleError("DAX oracle expression must be an Expression.")
    root_out: dict[str, Any] = {}
    pending: list[tuple[Expression, dict[str, Any], int, frozenset[int]]] = [
        (expression, root_out, 1, frozenset({id(expression)}))
    ]
    while pending:
        expr, target, depth, path = pending.pop()
        expr_counter[0] += 1
        if depth > MAX_EXPR_DEPTH or expr_counter[0] > MAX_EXPR_NODES:
            raise RustDaxOracleError("DAX oracle expression budget exceeded.")
        if not isinstance(expr, Expression) or not isinstance(expr.children, tuple):
            raise RustDaxOracleError("DAX oracle expression shape is invalid.")
        if len(expr.children) > MAX_ITEMS:
            raise RustDaxOracleError("DAX oracle collection budget exceeded.")
        if expr.kind == "literal":
            encoded_value = _encode_scalar(expr.value, text_bytes, scalar_counter)
        else:
            scalar_counter[0] += 1
            if scalar_counter[0] > MAX_SCALAR_NODES:
                raise RustDaxOracleError("DAX oracle scalar node budget exceeded.")
            encoded_value = ["null", None]
        children_out: list[dict[str, Any]] = []
        target["kind"] = _check_str(expr.kind, text_bytes)
        target["value"] = encoded_value
        target["op"] = _check_str(expr.op, text_bytes)
        target["children"] = children_out
        for child in expr.children:
            if not isinstance(child, Expression):
                raise RustDaxOracleError("DAX oracle expression children must be Expression nodes.")
            child_id = id(child)
            if child_id in path:
                raise RustDaxOracleError("DAX oracle expression cycle is unsupported.")
            child_dict: dict[str, Any] = {}
            children_out.append(child_dict)
            pending.append((child, child_dict, depth + 1, path | {child_id}))
    return root_out


def _request(plan: RenderPlan, model: SemanticModel) -> bytes:
    if not isinstance(plan, RenderPlan):
        raise RustDaxOracleError("DAX oracle plan must be a RenderPlan.")
    if not isinstance(model, SemanticModel):
        raise RustDaxOracleError("DAX oracle model must be a SemanticModel.")
    if not isinstance(plan.visuals, Sequence) or isinstance(plan.visuals, (str, bytes)):
        raise RustDaxOracleError("DAX oracle visuals must be a sequence.")
    if not isinstance(model.metrics, Sequence) or isinstance(model.metrics, (str, bytes)):
        raise RustDaxOracleError("DAX oracle metrics must be a sequence.")
    if len(plan.visuals) > MAX_ITEMS or len(model.metrics) > MAX_ITEMS:
        raise RustDaxOracleError("DAX oracle collection budget exceeded.")

    text_bytes = [0]
    expr_counter = [0]
    scalar_counter = [0]

    encoded_visuals: list[dict[str, Any]] = []
    for visual in plan.visuals:
        if not isinstance(visual, VisualSpec):
            raise RustDaxOracleError("DAX oracle visual must be a VisualSpec.")
        if not isinstance(visual.data_roles, Mapping):
            raise RustDaxOracleError("DAX oracle visual.data_roles must be a mapping.")
        if len(visual.data_roles) > MAX_ITEMS:
            raise RustDaxOracleError("DAX oracle collection budget exceeded.")
        encoded_roles = {
            _check_str(role, text_bytes): _check_str(ref, text_bytes)
            for role, ref in visual.data_roles.items()
        }
        encoded_visuals.append(
            {
                "name": _check_str(visual.name, text_bytes),
                "data_roles": encoded_roles,
            }
        )

    encoded_metrics: list[dict[str, Any]] = []
    for metric in model.metrics:
        if not isinstance(metric, Metric):
            raise RustDaxOracleError("DAX oracle metric must be a Metric.")
        encoded_metrics.append(
            {
                "name": _check_str(metric.name, text_bytes),
                "expression": _serialize_expr(
                    metric.expression, text_bytes, expr_counter, scalar_counter
                ),
            }
        )

    request = {
        "protocol": PROTOCOL,
        "visuals": encoded_visuals,
        "metrics": encoded_metrics,
    }
    return _BRIDGE.encode(request)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _reconstruct(response: dict[str, Any]) -> list[VisualOracle]:
    from core.validation.dax_oracle import VisualOracle

    if response.get("status") != "ok":
        _BRIDGE.rejected(response)
    if set(response) != {"protocol", "status", "oracles"}:
        raise _BRIDGE.fail(Failure.RESPONSE_UNSUPPORTED)
    raw_oracles = response["oracles"]
    if not isinstance(raw_oracles, list) or len(raw_oracles) > MAX_ITEMS:
        raise RustDaxOracleError("DAX oracle payload must be a bounded list.")
    oracles: list[VisualOracle] = []
    expected_keys = {"visual_id", "measure", "expected_value", "tolerance", "status", "reason"}
    for item in raw_oracles:
        if not isinstance(item, dict) or set(item) != expected_keys:
            raise RustDaxOracleError("DAX oracle item shape is invalid.")
        visual_id = item["visual_id"]
        measure = item["measure"]
        expected_value = item["expected_value"]
        tolerance = item["tolerance"]
        item_status = item["status"]
        reason = item["reason"]
        if type(visual_id) is not str or type(measure) is not str:
            raise RustDaxOracleError("DAX oracle identifier fields must be str.")
        if type(tolerance) not in (int, float) or isinstance(tolerance, bool):
            raise RustDaxOracleError("DAX oracle tolerance must be a finite number.")
        tol = float(tolerance)
        if not math.isfinite(tol) or tol < 0.0:
            raise RustDaxOracleError("DAX oracle tolerance must be finite and non-negative.")
        if item_status == "expected":
            if (
                expected_value is None
                or isinstance(expected_value, bool)
                or type(expected_value) not in (int, float)
            ):
                raise RustDaxOracleError("DAX oracle expected_value must be numeric.")
            exp_val = float(expected_value)
            if not math.isfinite(exp_val) or reason is not None:
                raise RustDaxOracleError("DAX oracle expected item shape is invalid.")
            oracles.append(
                VisualOracle(
                    visual_id=visual_id,
                    measure=measure,
                    expected_value=exp_val,
                    tolerance=tol,
                    status="expected",
                    reason=None,
                )
            )
        elif item_status == "not_evaluable":
            if expected_value is not None or type(reason) is not str:
                raise RustDaxOracleError("DAX oracle not_evaluable item shape is invalid.")
            oracles.append(
                VisualOracle(
                    visual_id=visual_id,
                    measure=measure,
                    expected_value=None,
                    tolerance=tol,
                    status="not_evaluable",
                    reason=reason,
                )
            )
        else:
            raise RustDaxOracleError("DAX oracle item status is unsupported.")
    return oracles


def extract_visual_oracles_from_objects_native(
    plan: RenderPlan,
    model: SemanticModel,
) -> list[VisualOracle]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request(plan, model)
    raw = _invoke(payload, deadline)
    response = parse_response(raw)
    return _reconstruct(response)


def extract_visual_oracles_native(
    render_plan_path: Path,
    semantic_ir_path: Path,
) -> list[VisualOracle]:
    plan_text = _read_bounded_json_file(render_plan_path)
    model_text = _read_bounded_json_file(semantic_ir_path)
    try:
        plan = RenderPlan.from_json(plan_text)
        model = SemanticModel.from_json(model_text)
    except (json.JSONDecodeError, ValueError, TypeError, KeyError):
        raise RustDaxOracleError("DAX oracle failed to parse input JSON.") from None
    return extract_visual_oracles_from_objects_native(plan, model)


def _equivalent(
    native: list[VisualOracle],
    original: list[VisualOracle],
) -> bool:
    if (
        not isinstance(native, list)
        or not isinstance(original, list)
        or len(native) != len(original)
    ):
        return False
    for a, b in zip(native, original, strict=True):
        if (
            type(a.visual_id) is not str
            or type(b.visual_id) is not str
            or type(a.measure) is not str
            or type(b.measure) is not str
            or type(a.status) is not str
            or type(b.status) is not str
            or type(a.tolerance) is not float
            or type(b.tolerance) is not float
            or a.visual_id != b.visual_id
            or a.measure != b.measure
            or a.status != b.status
            or a.reason != b.reason
            or a.tolerance != b.tolerance
        ):
            return False
        if a.expected_value is None or b.expected_value is None:
            if a.expected_value is not b.expected_value:
                return False
        elif (
            type(a.expected_value) is not float
            or type(b.expected_value) is not float
            or not math.isfinite(a.expected_value)
            or not math.isfinite(b.expected_value)
            or a.expected_value != b.expected_value
        ):
            return False
    return True


def _dispatch(
    oracle_call: Callable[[], list[VisualOracle]],
    native_call: Callable[[], list[VisualOracle]],
) -> list[VisualOracle]:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_equivalent)


def dispatch_extract_visual_oracles_from_objects(
    plan: RenderPlan,
    model: SemanticModel,
    oracle: Callable[[RenderPlan, SemanticModel], list[VisualOracle]],
) -> list[VisualOracle]:
    return _dispatch(
        lambda: oracle(plan, model),
        lambda: extract_visual_oracles_from_objects_native(plan, model),
    )


def dispatch_extract_visual_oracles(
    render_plan_path: Path,
    semantic_ir_path: Path,
    oracle: Callable[[Path, Path], list[VisualOracle]],
) -> list[VisualOracle]:
    return _dispatch(
        lambda: oracle(render_plan_path, semantic_ir_path),
        lambda: extract_visual_oracles_native(render_plan_path, semantic_ir_path),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_EXPR_DEPTH",
    "MAX_INPUT_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "TIMEOUT_SECONDS",
    "RustDaxOracleError",
    "configured_binary",
    "configured_mode",
    "dispatch_extract_visual_oracles",
    "dispatch_extract_visual_oracles_from_objects",
    "extract_visual_oracles_from_objects_native",
    "extract_visual_oracles_native",
    "parse_response",
]
