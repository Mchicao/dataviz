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

from core.compilers.render_plan import ForecastSpec, RenderPlan
from core.contracts.query_ast import Predicate, QuerySpec
from core.contracts.semantic_ir import Expression, SemanticModel
from core.rust_binary import configured_rust_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.validation.dax_query_generator import VisualDaxQuery

PROTOCOL = "dataviz.dax_query_generator.v1"
MODE_ENV = "DATAVIZ_DAX_QUERY_GENERATOR_MODE"
BINARY_ENV = "DATAVIZ_DAX_QUERY_GENERATOR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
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


class RustDaxQueryGeneratorError(ValueError):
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
    "rust_dax_query_generator",
    "DAX query generator",
    RustDaxQueryGeneratorError,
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
        "dataviz-dax-query-generator", BINARY_ENV, RustDaxQueryGeneratorError, "DAX query generator",
        check_override_parents=False,
    )


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustDaxQueryGeneratorError("DAX query generator path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustDaxQueryGeneratorError("DAX query generator path must be valid UTF-8.") from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustDaxQueryGeneratorError("DAX query generator path budget exceeded.")


def _read_bounded_json_file(path_like: Any) -> str:
    if isinstance(path_like, Path):
        path = path_like
    elif isinstance(path_like, (str, os.PathLike)):
        raw_path = os.fspath(path_like)
        if not isinstance(raw_path, str):
            raise RustDaxQueryGeneratorError("DAX query generator path must be a str or Path.")
        path = Path(raw_path)
    else:
        raise RustDaxQueryGeneratorError("DAX query generator path must be a str or Path.")
    _check_path_budget(str(path))
    if (
        path.is_symlink()
        or _is_junction(path)
        or path.parent.is_symlink()
        or _is_junction(path.parent)
    ):
        raise RustDaxQueryGeneratorError(
            "DAX query generator must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        raise RustDaxQueryGeneratorError("DAX query generator failed to stat input file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustDaxQueryGeneratorError(
            "DAX query generator must not read symlink or junction files."
        )
    if not stat.S_ISREG(st.st_mode):
        raise RustDaxQueryGeneratorError("DAX query generator requires regular input files.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustDaxQueryGeneratorError("DAX query generator input file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError:
        raise RustDaxQueryGeneratorError("DAX query generator failed to read input file.") from None
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustDaxQueryGeneratorError("DAX query generator input file exceeds byte budget.")
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustDaxQueryGeneratorError(
            "DAX query generator input file must be valid UTF-8."
        ) from None


def _check_str(value: Any, text_bytes: list[int]) -> str:
    if not isinstance(value, str):
        raise RustDaxQueryGeneratorError("DAX query generator text must be a str.")
    raw = str(value)
    if len(raw) > MAX_STRING:
        raise RustDaxQueryGeneratorError("DAX query generator text budget exceeded.")
    try:
        encoded = raw.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxQueryGeneratorError(
            "DAX query generator text encoding is unsupported."
        ) from None
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustDaxQueryGeneratorError("DAX query generator request budget exceeded.")
    return raw


def _encode_scalar(
    value: Any,
    text_bytes: list[int],
    scalar_counter: list[int],
) -> list[Any]:
    scalar_counter[0] += 1
    if scalar_counter[0] > MAX_SCALAR_NODES:
        raise RustDaxQueryGeneratorError("DAX query generator scalar node budget exceeded.")
    if value is None:
        return ["null", None]
    if isinstance(value, bool):
        return ["bool", bool(value)]
    if isinstance(value, int):
        if value.bit_length() > 14_285:
            raise RustDaxQueryGeneratorError("DAX query generator integer budget exceeded.")
        raw = str(int(value))
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustDaxQueryGeneratorError("DAX query generator integer budget exceeded.")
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
    raise RustDaxQueryGeneratorError("DAX query generator scalar type is unsupported.")


def _serialize_expr(
    expression: Expression,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> dict[str, Any]:
    if not isinstance(expression, Expression):
        raise RustDaxQueryGeneratorError("DAX query generator expression must be an Expression.")
    root_out: dict[str, Any] = {}
    pending: list[tuple[Expression, dict[str, Any], int, frozenset[int]]] = [
        (expression, root_out, 1, frozenset({id(expression)}))
    ]
    while pending:
        expr, target, depth, path = pending.pop()
        expr_counter[0] += 1
        if depth > MAX_EXPR_DEPTH or expr_counter[0] > MAX_EXPR_NODES:
            raise RustDaxQueryGeneratorError("DAX query generator expression budget exceeded.")
        if not isinstance(expr, Expression) or not isinstance(expr.children, tuple):
            raise RustDaxQueryGeneratorError("DAX query generator expression shape is invalid.")
        if len(expr.children) > MAX_ITEMS:
            raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")
        if expr.kind == "literal":
            encoded_value = _encode_scalar(expr.value, text_bytes, scalar_counter)
        else:
            scalar_counter[0] += 1
            if scalar_counter[0] > MAX_SCALAR_NODES:
                raise RustDaxQueryGeneratorError("DAX query generator scalar node budget exceeded.")
            encoded_value = ["null", None]
        children_out: list[dict[str, Any]] = []
        target["kind"] = _check_str(expr.kind, text_bytes)
        target["value"] = encoded_value
        target["name"] = _check_str(expr.name, text_bytes)
        target["entity"] = _check_str(expr.entity, text_bytes)
        target["op"] = _check_str(expr.op, text_bytes)
        target["children"] = children_out
        for child in expr.children:
            if not isinstance(child, Expression):
                raise RustDaxQueryGeneratorError(
                    "DAX query generator expression children must be Expression nodes."
                )
            child_id = id(child)
            if child_id in path:
                raise RustDaxQueryGeneratorError(
                    "DAX query generator expression cycle is unsupported."
                )
            child_dict: dict[str, Any] = {}
            children_out.append(child_dict)
            pending.append((child, child_dict, depth + 1, path | {child_id}))
    return root_out


def _serialize_predicate(
    pred: Predicate,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> dict[str, Any]:
    if not isinstance(pred, Predicate):
        raise RustDaxQueryGeneratorError("DAX query generator predicate must be a Predicate.")
    if not isinstance(pred.values, (list, tuple)):
        raise RustDaxQueryGeneratorError("DAX query generator predicate values must be a sequence.")
    if len(pred.values) > MAX_ITEMS:
        raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")
    return {
        "op": _check_str(pred.op, text_bytes),
        "expression": _serialize_expr(pred.expression, text_bytes, expr_counter, scalar_counter),
        "values": [_encode_scalar(v, text_bytes, scalar_counter) for v in pred.values],
    }


def _serialize_query(
    query: QuerySpec,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> dict[str, Any]:
    if not isinstance(query, QuerySpec):
        raise RustDaxQueryGeneratorError("DAX query generator query must be a QuerySpec.")
    if not isinstance(query.select, Sequence) or isinstance(query.select, (str, bytes)):
        raise RustDaxQueryGeneratorError("DAX query generator query.select must be a sequence.")
    if not isinstance(query.group_by, Sequence) or isinstance(query.group_by, (str, bytes)):
        raise RustDaxQueryGeneratorError("DAX query generator query.group_by must be a sequence.")
    if not isinstance(query.filters, Sequence) or isinstance(query.filters, (str, bytes)):
        raise RustDaxQueryGeneratorError("DAX query generator query.filters must be a sequence.")
    if (
        len(query.select) > MAX_ITEMS
        or len(query.group_by) > MAX_ITEMS
        or len(query.filters) > MAX_ITEMS
    ):
        raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")
    encoded_select: list[dict[str, Any] | None] = []
    for item in query.select:
        expression = getattr(item, "expression", None)
        if expression is None:
            encoded_select.append(None)
        else:
            encoded_select.append(
                _serialize_expr(expression, text_bytes, expr_counter, scalar_counter)
            )
    return {
        "from_datasource": _check_str(query.from_datasource, text_bytes),
        "select": encoded_select,
        "group_by": [
            _serialize_expr(expr, text_bytes, expr_counter, scalar_counter)
            for expr in query.group_by
        ],
        "filters": [
            _serialize_predicate(pred, text_bytes, expr_counter, scalar_counter)
            for pred in query.filters
        ],
    }


def _serialize_forecast(forecast: ForecastSpec, text_bytes: list[int]) -> dict[str, Any]:
    if not isinstance(forecast, ForecastSpec):
        raise RustDaxQueryGeneratorError("DAX query generator forecast must be a ForecastSpec.")
    if isinstance(forecast.ignore_last, bool) or not isinstance(forecast.ignore_last, int):
        raise RustDaxQueryGeneratorError("DAX query generator forecast.ignore_last must be an int.")
    ignore_last = int(forecast.ignore_last)
    if ignore_last < -(2**63) or ignore_last >= 2**63:
        raise RustDaxQueryGeneratorError("DAX query generator forecast.ignore_last out of range.")
    return {
        "time_field": _check_str(forecast.time_field, text_bytes),
        "period": _check_str(forecast.period, text_bytes),
        "ignore_last": ignore_last,
    }


def _serialize_case_surrogates(
    case_surrogates: Mapping[tuple[str, str], str] | None,
    text_bytes: list[int],
) -> list[list[str]]:
    if case_surrogates is None:
        return []
    if not isinstance(case_surrogates, Mapping):
        raise RustDaxQueryGeneratorError(
            "DAX query generator case_surrogates must be a mapping or None."
        )
    if len(case_surrogates) > MAX_ITEMS:
        raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")
    encoded: list[list[str]] = []
    for key, value in case_surrogates.items():
        if type(key) is not tuple or len(key) != 2:
            raise RustDaxQueryGeneratorError(
                "DAX query generator case_surrogates keys must be (str, str) tuples."
            )
        encoded.append(
            [
                _check_str(key[0], text_bytes),
                _check_str(key[1], text_bytes),
                _check_str(value, text_bytes),
            ]
        )
    return encoded


def _request(
    plan: RenderPlan,
    model: SemanticModel,
    case_surrogates: Mapping[tuple[str, str], str] | None,
) -> bytes:
    if not isinstance(plan, RenderPlan):
        raise RustDaxQueryGeneratorError("DAX query generator plan must be a RenderPlan.")
    if not isinstance(model, SemanticModel):
        raise RustDaxQueryGeneratorError("DAX query generator model must be a SemanticModel.")
    if not isinstance(plan.visuals, Sequence) or isinstance(plan.visuals, (str, bytes)):
        raise RustDaxQueryGeneratorError("DAX query generator visuals must be a sequence.")
    if not isinstance(model.metrics, Sequence) or isinstance(model.metrics, (str, bytes)):
        raise RustDaxQueryGeneratorError("DAX query generator metrics must be a sequence.")
    if len(plan.visuals) > MAX_ITEMS or len(model.metrics) > MAX_ITEMS:
        raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")

    text_bytes = [0]
    expr_counter = [0]
    scalar_counter = [0]
    encoded_visuals: list[dict[str, Any]] = []
    for visual in plan.visuals:
        if not isinstance(visual.data_roles, Mapping):
            raise RustDaxQueryGeneratorError(
                "DAX query generator visual.data_roles must be a mapping."
            )
        if len(visual.data_roles) > MAX_ITEMS:
            raise RustDaxQueryGeneratorError("DAX query generator collection budget exceeded.")
        encoded_roles = {
            _check_str(role, text_bytes): _check_str(ref, text_bytes)
            for role, ref in visual.data_roles.items()
        }
        encoded_visuals.append(
            {
                "name": _check_str(visual.name, text_bytes),
                "data_roles": encoded_roles,
                "forecast": (
                    _serialize_forecast(visual.forecast, text_bytes)
                    if visual.forecast is not None
                    else None
                ),
                "query": (
                    _serialize_query(visual.query, text_bytes, expr_counter, scalar_counter)
                    if visual.query is not None
                    else None
                ),
            }
        )

    encoded_metrics = [_check_str(metric.name, text_bytes) for metric in model.metrics]
    encoded_surrogates = _serialize_case_surrogates(case_surrogates, text_bytes)
    request = {
        "protocol": PROTOCOL,
        "visuals": encoded_visuals,
        "metrics": encoded_metrics,
        "case_surrogates": encoded_surrogates,
    }
    return _BRIDGE.encode(request)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def _response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _reconstruct(response: dict[str, Any]) -> list[VisualDaxQuery]:
    from core.validation.dax_query_generator import VisualDaxQuery

    if response.get("status") != "ok":
        _BRIDGE.rejected(response)
    if set(response) != {"protocol", "status", "queries"}:
        raise RustDaxQueryGeneratorError(
            "DAX query generator worker returned an unsupported response."
        )
    raw_queries = response["queries"]
    if not isinstance(raw_queries, list):
        raise RustDaxQueryGeneratorError("DAX query generator queries payload must be a list.")
    queries: list[VisualDaxQuery] = []
    for item in raw_queries:
        if not isinstance(item, dict) or set(item) != {"visual_id", "measure", "dax"}:
            raise RustDaxQueryGeneratorError("DAX query generator query item shape is invalid.")
        visual_id = item["visual_id"]
        measure = item["measure"]
        dax = item["dax"]
        if type(visual_id) is not str or type(measure) is not str or type(dax) is not str:
            raise RustDaxQueryGeneratorError("DAX query generator query fields must be str.")
        queries.append(VisualDaxQuery(visual_id=visual_id, measure=measure, dax=dax))
    return queries


def generate_dax_queries_from_objects_native(
    plan: RenderPlan,
    model: SemanticModel,
    *,
    case_surrogates: Mapping[tuple[str, str], str] | None = None,
) -> list[VisualDaxQuery]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request(plan, model, case_surrogates)
    raw = _invoke(payload, deadline)
    response = _response(raw)
    return _reconstruct(response)


def generate_dax_queries_native(
    render_plan_path: Path,
    semantic_ir_path: Path,
) -> list[VisualDaxQuery]:
    plan_text = _read_bounded_json_file(render_plan_path)
    model_text = _read_bounded_json_file(semantic_ir_path)
    try:
        plan = RenderPlan.from_json(plan_text)
        model = SemanticModel.from_json(model_text)
    except (json.JSONDecodeError, ValueError, TypeError, KeyError):
        raise RustDaxQueryGeneratorError(
            "DAX query generator failed to parse input JSON."
        ) from None
    return generate_dax_queries_from_objects_native(plan, model)


def _equivalent(
    native: list[VisualDaxQuery],
    original: list[VisualDaxQuery],
) -> bool:
    if (
        not isinstance(native, list)
        or not isinstance(original, list)
        or len(native) != len(original)
    ):
        return False
    return all(
        type(a.visual_id) is str
        and type(b.visual_id) is str
        and type(a.measure) is str
        and type(b.measure) is str
        and type(a.dax) is str
        and type(b.dax) is str
        and a.visual_id == b.visual_id
        and a.measure == b.measure
        and a.dax == b.dax
        for a, b in zip(native, original, strict=True)
    )


def _dispatch(
    oracle_call: Callable[[], list[VisualDaxQuery]],
    native_call: Callable[[], list[VisualDaxQuery]],
) -> list[VisualDaxQuery]:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_equivalent)


def dispatch_generate_dax_queries_from_objects(
    plan: RenderPlan,
    model: SemanticModel,
    oracle: Callable[..., list[VisualDaxQuery]],
    *,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> list[VisualDaxQuery]:
    return _dispatch(
        lambda: oracle(plan, model, case_surrogates=case_surrogates),
        lambda: generate_dax_queries_from_objects_native(
            plan, model, case_surrogates=case_surrogates
        ),
    )


def dispatch_generate_dax_queries(
    render_plan_path: Path,
    semantic_ir_path: Path,
    oracle: Callable[[Path, Path], list[VisualDaxQuery]],
) -> list[VisualDaxQuery]:
    return _dispatch(
        lambda: oracle(render_plan_path, semantic_ir_path),
        lambda: generate_dax_queries_native(render_plan_path, semantic_ir_path),
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustDaxQueryGeneratorError",
    "configured_binary",
    "configured_mode",
    "dispatch_generate_dax_queries",
    "dispatch_generate_dax_queries_from_objects",
    "generate_dax_queries_from_objects_native",
    "generate_dax_queries_native",
]
