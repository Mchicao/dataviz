from __future__ import annotations

import hashlib
import json
import logging
import math
import os
import re
import stat
import time
from collections.abc import Callable, Mapping, Sequence
from datetime import datetime
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.compilers.render_plan import ForecastSpec, RenderPlan, VisualSpec
from core.contracts.query_ast import Predicate, QuerySpec
from core.contracts.semantic_ir import Expression, Metric, SemanticModel
from core.rust_binary import workspace_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.validation.dax_pending_corpus import PendingQueries

PROTOCOL = "dataviz.dax_pending_corpus.v1"
MODE_ENV = "DATAVIZ_DAX_PENDING_CORPUS_MODE"
BINARY_ENV = "DATAVIZ_DAX_PENDING_CORPUS_BINARY"
SCHEMA_VERSION = "1.0.0"
PENDING_OPERATOR_STATUS = "blocked_pending_operator"
PENDING_OPERATOR_CAUSE = "requiere Power BI Desktop (operador Luna)"
PENDING_OPERATOR_NOTE = (
    "Consultas generadas pero NO ejecutadas; la ejecuci\u00f3n DAX contra "
    "Power BI Desktop normal corresponde al operador UI (Luna)."
)

MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 32 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 128 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_PATH_BYTES = 16_384
MAX_EXPR_DEPTH = 64
MAX_EXPR_NODES = 200_000
MAX_SCALAR_NODES = 262_144
MAX_ITEMS = 65_536
MAX_FILES = 4_096
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 1_000_000
TIMEOUT_SECONDS = 10.0

_REASON = re.compile(r"^[a-z0-9_]{1,64}$")
_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
_DEMO_KEYS = ("status", "cause", "query_count", "queries", "payload_sha256", "error")
_CASE_RESULT_KEYS = ("case_id", *_DEMO_KEYS)
_REPORT_KEYS = ("schema_version", "generated_at", "operator_status", "cause", "note", "demos")
_QUERY_KEYS = ("visual_id", "measure", "dax")
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustDaxPendingCorpusError(ValueError):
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
    "rust_dax_pending_corpus",
    "DAX pending corpus",
    RustDaxPendingCorpusError,
    _limits,
    logger=_logger,
    messages=PROCESS_MESSAGES,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _is_link(path: Path) -> bool:
    return path.is_symlink() or _is_junction(path)


def _default_binary() -> Path:
    return workspace_binary("dataviz-dax-pending-corpus")


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustDaxPendingCorpusError("DAX pending corpus path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus path must be valid UTF-8."
        ) from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustDaxPendingCorpusError("DAX pending corpus path budget exceeded.")


def _check_not_symlink_or_junction(path: Path) -> None:
    if _is_link(path):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus must not traverse symlinks or junctions."
        )


def _check_path_hierarchy(path: Path) -> None:
    _check_not_symlink_or_junction(path)
    for parent in path.parents:
        _check_not_symlink_or_junction(parent)


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if BINARY_ENV in os.environ and (not raw or "\x00" in raw):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus binary requires an absolute regular executable."
        )
    if raw:
        _check_path_budget(raw)
    binary = Path(raw) if raw else _default_binary()
    if not binary.is_absolute() or _is_link(binary) or any(_is_link(p) for p in binary.parents):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus binary requires an absolute non-symlink executable path."
        )
    try:
        st = binary.lstat()
    except OSError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus binary does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus binary must be a regular file."
        )
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise RustDaxPendingCorpusError(
                "DAX pending corpus binary must be a .exe on Windows."
            )
    elif not os.access(binary, os.X_OK):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus binary must be executable."
        )
    return binary


def _check_str(value: Any, text_bytes: list[int]) -> str:
    if type(value) is not str:
        raise RustDaxPendingCorpusError("DAX pending corpus text must be a str.")
    if len(value) > MAX_STRING:
        raise RustDaxPendingCorpusError("DAX pending corpus text budget exceeded.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus text encoding is unsupported."
        ) from None
    if len(encoded) > MAX_STRING:
        raise RustDaxPendingCorpusError("DAX pending corpus text budget exceeded.")
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustDaxPendingCorpusError("DAX pending corpus request budget exceeded.")
    return value


def _coerce_path(path_like: Any, *, require_path_instance: bool = False) -> Path:
    if isinstance(path_like, Path):
        path = path_like
    elif not require_path_instance and isinstance(path_like, (str, os.PathLike)):
        raw_path = os.fspath(path_like)
        if not isinstance(raw_path, str):
            raise RustDaxPendingCorpusError("DAX pending corpus path must be a str or Path.")
        path = Path(raw_path)
    else:
        raise RustDaxPendingCorpusError("DAX pending corpus path must be a Path.")
    _check_path_budget(str(path))
    _check_path_hierarchy(path)
    return path


def _read_regular_file_if_present(
    path: Path,
    total_bytes: list[int],
    total_files: list[int],
) -> bytes | None:
    _check_path_budget(str(path))
    _check_not_symlink_or_junction(path)
    try:
        st = path.lstat()
    except OSError:
        return None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus must not read symlink or junction files."
        )
    if not stat.S_ISREG(st.st_mode):
        return None
    total_files[0] += 1
    if total_files[0] > MAX_FILES:
        raise RustDaxPendingCorpusError("DAX pending corpus file count budget exceeded.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustDaxPendingCorpusError("DAX pending corpus input file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus failed to read input file."
        ) from None
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustDaxPendingCorpusError("DAX pending corpus input file exceeds byte budget.")
    total_bytes[0] += len(raw_bytes)
    if total_bytes[0] > MAX_TOTAL_FILE_BYTES:
        raise RustDaxPendingCorpusError("DAX pending corpus total file budget exceeded.")
    return raw_bytes


def _collect_tmdl_files(
    pbip_root: Any,
    text_bytes: list[int],
    total_bytes: list[int],
    total_files: list[int],
) -> list[str]:
    if pbip_root is None:
        return []
    root = _coerce_path(pbip_root)
    if not root.exists():
        return []
    try:
        root_st = root.lstat()
    except OSError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus failed to stat pbip_root."
        ) from None
    if stat.S_ISLNK(root_st.st_mode) or _is_junction(root):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus pbip_root must not be a symlink or junction."
        )
    if not stat.S_ISDIR(root_st.st_mode):
        return []
    resolved_root = root.resolve()
    stack: list[Path] = [root]
    tmdl_paths: list[Path] = []
    visited_dirs = 0
    while stack:
        current = stack.pop()
        visited_dirs += 1
        if visited_dirs > MAX_FILES:
            raise RustDaxPendingCorpusError("DAX pending corpus directory budget exceeded.")
        try:
            entries = os.listdir(current)
        except OSError:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus failed to list pbip directory."
            ) from None
        if len(entries) > MAX_ITEMS:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus directory entry budget exceeded."
            )
        for name in entries:
            _check_path_budget(name)
            child = current / name
            _check_path_budget(str(child))
            _check_not_symlink_or_junction(child)
            try:
                st = child.lstat()
            except OSError:
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus failed to stat pbip entry."
                ) from None
            if stat.S_ISLNK(st.st_mode) or _is_junction(child):
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus must not traverse symlinks or junctions."
                )
            resolved_child = child.resolve()
            if not resolved_child.is_relative_to(resolved_root):
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus pbip entry escapes pbip_root."
                )
            if stat.S_ISDIR(st.st_mode):
                if name.endswith(".tmdl"):
                    raise RustDaxPendingCorpusError(
                        "DAX pending corpus TMDL entry must be a regular file."
                    )
                stack.append(child)
            elif stat.S_ISREG(st.st_mode):
                if name.endswith(".tmdl"):
                    tmdl_paths.append(child)
            elif name.endswith(".tmdl"):
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus TMDL entry must be a regular file."
                )
    tmdl_paths.sort()
    contents: list[str] = []
    for tmdl_path in tmdl_paths:
        raw_bytes = _read_regular_file_if_present(tmdl_path, total_bytes, total_files)
        if raw_bytes is None:
            raise RustDaxPendingCorpusError("DAX pending corpus failed to read TMDL file.")
        try:
            decoded = raw_bytes.decode("utf-8")
        except UnicodeDecodeError:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus TMDL file must be valid UTF-8."
            ) from None
        contents.append(_check_str(decoded, text_bytes))
    return contents


def _encode_scalar(
    value: Any,
    text_bytes: list[int],
    scalar_counter: list[int],
) -> list[Any]:
    scalar_counter[0] += 1
    if scalar_counter[0] > MAX_SCALAR_NODES:
        raise RustDaxPendingCorpusError("DAX pending corpus scalar node budget exceeded.")
    if value is None:
        return ["null", None]
    if isinstance(value, bool):
        return ["bool", bool(value)]
    if isinstance(value, int):
        if value.bit_length() > 14_285:
            raise RustDaxPendingCorpusError("DAX pending corpus integer budget exceeded.")
        raw = str(int(value))
        digits = raw[1:] if raw.startswith("-") else raw
        if len(digits) > MAX_INT_DIGITS:
            raise RustDaxPendingCorpusError("DAX pending corpus integer budget exceeded.")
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
    raise RustDaxPendingCorpusError("DAX pending corpus scalar type is unsupported.")


def _serialize_expr(
    expression: Expression,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> dict[str, Any]:
    if not isinstance(expression, Expression):
        raise RustDaxPendingCorpusError("DAX pending corpus expression must be an Expression.")
    root_out: dict[str, Any] = {}
    pending: list[tuple[Expression, dict[str, Any], int, frozenset[int]]] = [
        (expression, root_out, 1, frozenset({id(expression)}))
    ]
    while pending:
        expr, target, depth, path = pending.pop()
        expr_counter[0] += 1
        if depth > MAX_EXPR_DEPTH or expr_counter[0] > MAX_EXPR_NODES:
            raise RustDaxPendingCorpusError("DAX pending corpus expression budget exceeded.")
        if not isinstance(expr, Expression) or not isinstance(expr.children, tuple):
            raise RustDaxPendingCorpusError("DAX pending corpus expression shape is invalid.")
        if len(expr.children) > MAX_ITEMS:
            raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
        if expr.kind == "literal":
            encoded_value = _encode_scalar(expr.value, text_bytes, scalar_counter)
        else:
            scalar_counter[0] += 1
            if scalar_counter[0] > MAX_SCALAR_NODES:
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus scalar node budget exceeded."
                )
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
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus expression children must be Expression nodes."
                )
            child_id = id(child)
            if child_id in path:
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus expression cycle is unsupported."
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
        raise RustDaxPendingCorpusError("DAX pending corpus predicate must be a Predicate.")
    if not isinstance(pred.values, (list, tuple)):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus predicate values must be a sequence."
        )
    if len(pred.values) > MAX_ITEMS:
        raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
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
        raise RustDaxPendingCorpusError("DAX pending corpus query must be a QuerySpec.")
    if not isinstance(query.select, Sequence) or isinstance(query.select, (str, bytes)):
        raise RustDaxPendingCorpusError("DAX pending corpus query.select must be a sequence.")
    if not isinstance(query.group_by, Sequence) or isinstance(query.group_by, (str, bytes)):
        raise RustDaxPendingCorpusError("DAX pending corpus query.group_by must be a sequence.")
    if not isinstance(query.filters, Sequence) or isinstance(query.filters, (str, bytes)):
        raise RustDaxPendingCorpusError("DAX pending corpus query.filters must be a sequence.")
    if (
        len(query.select) > MAX_ITEMS
        or len(query.group_by) > MAX_ITEMS
        or len(query.filters) > MAX_ITEMS
    ):
        raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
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
        raise RustDaxPendingCorpusError("DAX pending corpus forecast must be a ForecastSpec.")
    if isinstance(forecast.ignore_last, bool) or not isinstance(forecast.ignore_last, int):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus forecast.ignore_last must be an int."
        )
    ignore_last = int(forecast.ignore_last)
    if ignore_last < -(2**63) or ignore_last >= 2**63:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus forecast.ignore_last out of range."
        )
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
        raise RustDaxPendingCorpusError(
            "DAX pending corpus case_surrogates must be a mapping or None."
        )
    if len(case_surrogates) > MAX_ITEMS:
        raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
    encoded: list[list[str]] = []
    for key, value in case_surrogates.items():
        if type(key) is not tuple or len(key) != 2:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus case_surrogates keys must be (str, str) tuples."
            )
        encoded.append(
            [
                _check_str(key[0], text_bytes),
                _check_str(key[1], text_bytes),
                _check_str(value, text_bytes),
            ]
        )
    return encoded


def _serialize_plan_and_model(
    plan: RenderPlan,
    model: SemanticModel,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
) -> tuple[list[dict[str, Any]], list[str]]:
    if not isinstance(plan, RenderPlan) or not isinstance(model, SemanticModel):
        raise RustDaxPendingCorpusError(
            "DAX pending corpus plan and model must be valid IR instances."
        )
    if not isinstance(plan.visuals, Sequence) or isinstance(plan.visuals, (str, bytes)):
        raise RustDaxPendingCorpusError("DAX pending corpus visuals must be a sequence.")
    if not isinstance(model.metrics, Sequence) or isinstance(model.metrics, (str, bytes)):
        raise RustDaxPendingCorpusError("DAX pending corpus metrics must be a sequence.")
    if len(plan.visuals) > MAX_ITEMS or len(model.metrics) > MAX_ITEMS:
        raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
    encoded_visuals: list[dict[str, Any]] = []
    for visual in plan.visuals:
        if not isinstance(visual, VisualSpec):
            raise RustDaxPendingCorpusError("DAX pending corpus visual must be a VisualSpec.")
        if not isinstance(visual.data_roles, Mapping):
            raise RustDaxPendingCorpusError(
                "DAX pending corpus visual.data_roles must be a mapping."
            )
        if len(visual.data_roles) > MAX_ITEMS:
            raise RustDaxPendingCorpusError("DAX pending corpus collection budget exceeded.")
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
    encoded_metrics: list[str] = []
    for metric in model.metrics:
        if not isinstance(metric, Metric):
            raise RustDaxPendingCorpusError("DAX pending corpus metric must be a Metric.")
        encoded_metrics.append(_check_str(metric.name, text_bytes))
    return encoded_visuals, encoded_metrics


def _build_case_input(
    case_id: Any,
    case_dir: Any,
    *,
    case_surrogates: Mapping[tuple[str, str], str] | None,
    pbip_root: Any,
    require_path_instance: bool,
    text_bytes: list[int],
    expr_counter: list[int],
    scalar_counter: list[int],
    total_bytes: list[int],
    total_files: list[int],
) -> dict[str, Any]:
    checked_case_id = _check_str(case_id, text_bytes)
    checked_dir = _coerce_path(case_dir, require_path_instance=require_path_instance)
    encoded_surrogates = _serialize_case_surrogates(case_surrogates, text_bytes)
    encoded_tmdl = _collect_tmdl_files(pbip_root, text_bytes, total_bytes, total_files)

    if checked_dir.exists():
        try:
            dir_st = checked_dir.lstat()
        except OSError:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus failed to stat case_dir."
            ) from None
        if stat.S_ISLNK(dir_st.st_mode) or _is_junction(checked_dir):
            raise RustDaxPendingCorpusError(
                "DAX pending corpus case_dir must not be a symlink or junction."
            )
        is_dir = stat.S_ISDIR(dir_st.st_mode)
    else:
        is_dir = False

    payload_bytes = (
        _read_regular_file_if_present(
            checked_dir / "payload.json", total_bytes, total_files
        )
        if is_dir
        else None
    )
    context_bytes = (
        _read_regular_file_if_present(
            checked_dir / "query_context.json", total_bytes, total_files
        )
        if is_dir
        else None
    )
    payload_hash = (
        hashlib.sha256(payload_bytes).hexdigest() if payload_bytes is not None else None
    )
    if payload_bytes is None or context_bytes is None:
        return {
            "case_id": checked_case_id,
            "state": "missing",
            "payload_sha256": payload_hash,
            "error": None,
            "visuals": [],
            "metrics": [],
            "case_surrogates": encoded_surrogates,
            "tmdl_files": encoded_tmdl,
        }
    try:
        payload_text = payload_bytes.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")
        context_text = context_bytes.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")
        payload = json.loads(payload_text)
        context = json.loads(context_text)
        plan = RenderPlan.from_json(json.dumps(payload.get("plan", {})))
        model = SemanticModel.from_json(json.dumps(context.get("semantic_model", {})))
    except (json.JSONDecodeError, ValueError, KeyError, TypeError) as exc:
        return {
            "case_id": checked_case_id,
            "state": "error",
            "payload_sha256": payload_hash,
            "error": _check_str(f"error generando: {exc}", text_bytes),
            "visuals": [],
            "metrics": [],
            "case_surrogates": encoded_surrogates,
            "tmdl_files": encoded_tmdl,
        }
    except AttributeError:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus payload, context, plan and semantic_model must be JSON objects."
        ) from None

    encoded_visuals, encoded_metrics = _serialize_plan_and_model(
        plan, model, text_bytes, expr_counter, scalar_counter
    )
    return {
        "case_id": checked_case_id,
        "state": "ready",
        "payload_sha256": payload_hash,
        "error": None,
        "visuals": encoded_visuals,
        "metrics": encoded_metrics,
        "case_surrogates": encoded_surrogates,
        "tmdl_files": encoded_tmdl,
    }


def _encode_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _check_rejected(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "rejected" and set(response) == {"protocol", "status", "reason"}:
        reason = response["reason"]
        if isinstance(reason, str) and _REASON.fullmatch(reason):
            raise RustDaxPendingCorpusError(
                f"DAX pending corpus worker rejected the request: {reason}."
            )


def _validate_queries(raw_queries: Any) -> list[dict[str, str]]:
    if type(raw_queries) is not list or len(raw_queries) > MAX_ITEMS:
        raise RustDaxPendingCorpusError("DAX pending corpus queries must be a bounded list.")
    queries: list[dict[str, str]] = []
    for item in raw_queries:
        if type(item) is not dict or tuple(item.keys()) != _QUERY_KEYS:
            raise RustDaxPendingCorpusError("DAX pending corpus query item shape is invalid.")
        visual_id = item["visual_id"]
        measure = item["measure"]
        dax = item["dax"]
        if type(visual_id) is not str or type(measure) is not str or type(dax) is not str:
            raise RustDaxPendingCorpusError(
                "DAX pending corpus query item fields must be str."
            )
        queries.append({"visual_id": visual_id, "measure": measure, "dax": dax})
    return queries


def _validate_demo_dict(demo: Any) -> dict[str, Any]:
    if type(demo) is not dict or tuple(demo.keys()) != _DEMO_KEYS:
        raise RustDaxPendingCorpusError("DAX pending corpus demo entry shape is invalid.")
    if demo["status"] != PENDING_OPERATOR_STATUS:
        raise RustDaxPendingCorpusError("DAX pending corpus demo status mismatch.")
    if demo["cause"] != PENDING_OPERATOR_CAUSE:
        raise RustDaxPendingCorpusError("DAX pending corpus demo cause mismatch.")
    queries = _validate_queries(demo["queries"])
    query_count = demo["query_count"]
    if type(query_count) is not int or query_count != len(queries):
        raise RustDaxPendingCorpusError("DAX pending corpus demo query_count mismatch.")
    payload_sha256 = demo["payload_sha256"]
    if payload_sha256 is not None and (
        type(payload_sha256) is not str or _SHA256_RE.fullmatch(payload_sha256) is None
    ):
        raise RustDaxPendingCorpusError("DAX pending corpus demo payload_sha256 is invalid.")
    error = demo["error"]
    if error is not None:
        if type(error) is not str or not error or queries:
            raise RustDaxPendingCorpusError("DAX pending corpus demo error shape is invalid.")
    return {
        "status": PENDING_OPERATOR_STATUS,
        "cause": PENDING_OPERATOR_CAUSE,
        "query_count": query_count,
        "queries": queries,
        "payload_sha256": payload_sha256,
        "error": error,
    }


def _reconstruct_pending_queries(
    response: dict[str, Any],
    expected_case_id: str,
) -> PendingQueries:
    from core.validation.dax_pending_corpus import PendingQueries

    _check_rejected(response)
    if response.get("status") != "ok" or set(response) != {"protocol", "status", "result"}:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus worker returned an unsupported response."
        )
    raw = response["result"]
    if type(raw) is not dict or tuple(raw.keys()) != _CASE_RESULT_KEYS:
        raise RustDaxPendingCorpusError("DAX pending corpus case result shape is invalid.")
    if raw["case_id"] != expected_case_id:
        raise RustDaxPendingCorpusError("DAX pending corpus case_id mismatch.")
    demo = _validate_demo_dict({k: raw[k] for k in _DEMO_KEYS})
    return PendingQueries(
        case_id=expected_case_id,
        queries=demo["queries"],
        payload_sha256=demo["payload_sha256"],
        error=demo["error"],
    )


def _valid_timestamp(value: Any) -> bool:
    if type(value) is not str or "T" not in value:
        return False
    try:
        dt = datetime.fromisoformat(value)
    except ValueError:
        return False
    return dt.tzinfo is not None


def _reconstruct_report(
    response: dict[str, Any],
    expected_case_ids: list[str],
) -> dict[str, Any]:
    _check_rejected(response)
    if response.get("status") != "ok" or set(response) != {"protocol", "status", "report"}:
        raise RustDaxPendingCorpusError(
            "DAX pending corpus worker returned an unsupported response."
        )
    report = response["report"]
    if type(report) is not dict or tuple(report.keys()) != _REPORT_KEYS:
        raise RustDaxPendingCorpusError("DAX pending corpus report shape is invalid.")
    if report["schema_version"] != SCHEMA_VERSION:
        raise RustDaxPendingCorpusError("DAX pending corpus report schema_version mismatch.")
    if not _valid_timestamp(report["generated_at"]):
        raise RustDaxPendingCorpusError("DAX pending corpus report generated_at is invalid.")
    if report["operator_status"] != PENDING_OPERATOR_STATUS:
        raise RustDaxPendingCorpusError("DAX pending corpus report operator_status mismatch.")
    if report["cause"] != PENDING_OPERATOR_CAUSE:
        raise RustDaxPendingCorpusError("DAX pending corpus report cause mismatch.")
    if report["note"] != PENDING_OPERATOR_NOTE:
        raise RustDaxPendingCorpusError("DAX pending corpus report note mismatch.")
    raw_demos = report["demos"]
    if type(raw_demos) is not dict or list(raw_demos.keys()) != expected_case_ids:
        raise RustDaxPendingCorpusError("DAX pending corpus report demos keys mismatch.")
    demos: dict[str, Any] = {}
    for case_id in expected_case_ids:
        demos[case_id] = _validate_demo_dict(raw_demos[case_id])
    return {
        "schema_version": SCHEMA_VERSION,
        "generated_at": report["generated_at"],
        "operator_status": PENDING_OPERATOR_STATUS,
        "cause": PENDING_OPERATOR_CAUSE,
        "note": PENDING_OPERATOR_NOTE,
        "demos": demos,
    }


def pending_for_case_native(
    case_id: str,
    case_dir: Path,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> PendingQueries:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    text_bytes = [0]
    expr_counter = [0]
    scalar_counter = [0]
    total_bytes = [0]
    total_files = [0]
    case_input = _build_case_input(
        case_id,
        case_dir,
        case_surrogates=case_surrogates,
        pbip_root=None,
        require_path_instance=True,
        text_bytes=text_bytes,
        expr_counter=expr_counter,
        scalar_counter=scalar_counter,
        total_bytes=total_bytes,
        total_files=total_files,
    )
    payload = _encode_request(
        {
            "protocol": PROTOCOL,
            "op": "pending_for_case",
            "case": case_input,
        }
    )
    raw = _invoke(payload, deadline)
    response = parse_response(raw)
    return _reconstruct_pending_queries(response, case_input["case_id"])


def build_pending_dax_report_native(
    case_paths: Mapping[str, Path],
    *,
    pbip_roots: Mapping[str, Path] | None = None,
) -> dict[str, Any]:
    if not isinstance(case_paths, Mapping):
        raise RustDaxPendingCorpusError("DAX pending corpus case_paths must be a mapping.")
    if len(case_paths) > MAX_ITEMS:
        raise RustDaxPendingCorpusError("DAX pending corpus case_paths budget exceeded.")
    if pbip_roots is not None:
        if not isinstance(pbip_roots, Mapping):
            raise RustDaxPendingCorpusError(
                "DAX pending corpus pbip_roots must be a mapping or None."
            )
        if len(pbip_roots) > MAX_ITEMS:
            raise RustDaxPendingCorpusError("DAX pending corpus pbip_roots budget exceeded.")
        for root_key, root_val in pbip_roots.items():
            if type(root_key) is not str:
                raise RustDaxPendingCorpusError(
                    "DAX pending corpus pbip_roots keys must be str."
                )
            if root_val is not None:
                _coerce_path(root_val)

    deadline = time.monotonic() + TIMEOUT_SECONDS
    text_bytes = [0]
    expr_counter = [0]
    scalar_counter = [0]
    total_bytes = [0]
    total_files = [0]

    for raw_key in case_paths:
        if type(raw_key) is not str:
            raise RustDaxPendingCorpusError("DAX pending corpus case_paths keys must be str.")

    sorted_items = sorted(case_paths.items(), key=lambda item: item[0])
    roots_map = pbip_roots or {}
    cases_payload: list[dict[str, Any]] = []
    expected_case_ids: list[str] = []
    for case_id, case_dir in sorted_items:
        pbip_root = roots_map.get(case_id)
        case_input = _build_case_input(
            case_id,
            case_dir,
            case_surrogates=None,
            pbip_root=pbip_root,
            require_path_instance=False,
            text_bytes=text_bytes,
            expr_counter=expr_counter,
            scalar_counter=scalar_counter,
            total_bytes=total_bytes,
            total_files=total_files,
        )
        expected_case_ids.append(case_input["case_id"])
        cases_payload.append(case_input)

    generated_at = _check_str(datetime.now().astimezone().isoformat(), text_bytes)
    payload = _encode_request(
        {
            "protocol": PROTOCOL,
            "op": "build_pending_dax_report",
            "generated_at": generated_at,
            "cases": cases_payload,
        }
    )
    raw = _invoke(payload, deadline)
    response = parse_response(raw)
    return _reconstruct_report(response, expected_case_ids)


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if list(a.keys()) != list(b.keys()):
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def _same_report(left: dict[str, Any], right: dict[str, Any]) -> bool:
    if type(left) is not dict or type(right) is not dict:
        return False
    if list(left.keys()) != list(right.keys()):
        return False
    if not (
        _valid_timestamp(left.get("generated_at"))
        and _valid_timestamp(right.get("generated_at"))
    ):
        return False
    return _same({**left, "generated_at": ""}, {**right, "generated_at": ""})


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[_T, _T], bool],
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=same)


def dispatch_build_pending_dax_report(
    case_paths: Mapping[str, Path],
    oracle: Callable[..., dict[str, Any]],
    *,
    pbip_roots: Mapping[str, Path] | None = None,
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(case_paths, pbip_roots=pbip_roots),
        lambda: build_pending_dax_report_native(case_paths, pbip_roots=pbip_roots),
        _same_report,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_EXPR_DEPTH",
    "MAX_FILE_BYTES",
    "MAX_FILES",
    "MAX_ITEMS",
    "MAX_PATH_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_TOTAL_FILE_BYTES",
    "MODE_ENV",
    "PENDING_OPERATOR_CAUSE",
    "PENDING_OPERATOR_NOTE",
    "PENDING_OPERATOR_STATUS",
    "PROTOCOL",
    "TIMEOUT_SECONDS",
    "RustDaxPendingCorpusError",
    "build_pending_dax_report_native",
    "configured_binary",
    "configured_mode",
    "dispatch_build_pending_dax_report",
    "parse_response",
    "pending_for_case_native",
]
