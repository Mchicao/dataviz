from __future__ import annotations

import logging
import math
import os
import re
import stat
import time
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import workspace_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.validation.dax_result_comparator import ComparisonResult

PROTOCOL = "dataviz.dax_result_comparator.v1"
MODE_ENV = "DATAVIZ_DAX_RESULT_COMPARATOR_MODE"
BINARY_ENV = "DATAVIZ_DAX_RESULT_COMPARATOR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 4 * 1024 * 1024
MAX_PATH_BYTES = 16_384
MAX_DEPTH = 32
MAX_NODES = 1_500_000
MAX_ITEMS = 262_144
MAX_INT_DIGITS = 4_300
MAX_RESPONSE_DEPTH = 32
TIMEOUT_SECONDS = 10.0

_INT_MIN = -(2**63)
_INT_MAX = 2**63 - 1
_REASON = re.compile(r"^[a-z0-9_]{1,64}$")
_RESULT_KEYS = frozenset({"visual_id", "measure", "status", "detail"})
_ORACLE_KEYS = frozenset({"visual_id", "measure", "expected_value", "tolerance"})
_QUERY_KEYS = frozenset({"visual_id", "measure"})
_NOT_EVALUABLE_DETAILS = frozenset({"missing expected_value", "missing dax_value"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustDaxResultComparatorError(ValueError):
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
    "rust_dax_result_comparator",
    "DAX result comparator",
    RustDaxResultComparatorError,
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
    return workspace_binary("dataviz-dax-result-comparator")


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if BINARY_ENV in os.environ and (not raw or "\x00" in raw):
        raise RustDaxResultComparatorError(
            "DAX result comparator binary requires an absolute regular executable."
        )
    try:
        raw_bytes = raw.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxResultComparatorError(
            "DAX result comparator binary path must be valid UTF-8."
        ) from None
    if len(raw_bytes) > MAX_PATH_BYTES:
        raise RustDaxResultComparatorError("DAX result comparator binary path budget exceeded.")
    binary = Path(raw) if raw else _default_binary()
    if not binary.is_absolute() or _is_link(binary) or any(_is_link(p) for p in binary.parents):
        raise RustDaxResultComparatorError(
            "DAX result comparator binary requires an absolute non-symlink executable path."
        )
    try:
        st = binary.lstat()
    except OSError:
        raise RustDaxResultComparatorError(
            "DAX result comparator binary does not exist."
        ) from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise RustDaxResultComparatorError(
            "DAX result comparator binary must be a regular file."
        )
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise RustDaxResultComparatorError(
                "DAX result comparator binary must be a .exe on Windows."
            )
    elif not os.access(binary, os.X_OK):
        raise RustDaxResultComparatorError(
            "DAX result comparator binary must be executable."
        )
    return binary


def _check_str(value: Any, text_bytes: list[int], nodes: list[int], label: str) -> str:
    if type(value) is not str:
        raise RustDaxResultComparatorError(f"DAX result comparator {label} must be a str.")
    nodes[0] += 1
    if nodes[0] > MAX_NODES:
        raise RustDaxResultComparatorError("DAX result comparator node budget exceeded.")
    if len(value) > MAX_STRING:
        raise RustDaxResultComparatorError("DAX result comparator text budget exceeded.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise RustDaxResultComparatorError(
            "DAX result comparator text encoding is unsupported."
        ) from None
    if len(encoded) > MAX_STRING:
        raise RustDaxResultComparatorError("DAX result comparator text budget exceeded.")
    text_bytes[0] += len(encoded)
    if text_bytes[0] > MAX_REQUEST_BYTES:
        raise RustDaxResultComparatorError("DAX result comparator request budget exceeded.")
    return value


def _encode_num(value: Any, nodes: list[int], label: str) -> bool | int | float:
    nodes[0] += 1
    if nodes[0] > MAX_NODES:
        raise RustDaxResultComparatorError("DAX result comparator node budget exceeded.")
    val_type = type(value)
    if val_type is bool:
        return value
    if val_type is int:
        if not _INT_MIN <= value <= _INT_MAX:
            raise RustDaxResultComparatorError(
                f"DAX result comparator {label} integer out of range."
            )
        return value
    if val_type is float:
        if not math.isfinite(value):
            raise RustDaxResultComparatorError(
                f"DAX result comparator {label} nonfinite float is unsupported."
            )
        return value
    raise RustDaxResultComparatorError(f"DAX result comparator {label} must be numeric.")


def _encode_opt_num(value: Any, nodes: list[int], label: str) -> bool | int | float | None:
    if value is None:
        nodes[0] += 1
        if nodes[0] > MAX_NODES:
            raise RustDaxResultComparatorError("DAX result comparator node budget exceeded.")
        return None
    return _encode_num(value, nodes, label)


def _encode_json_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _request_compare_visual(
    visual_id: str,
    measure: str,
    expected_value: float | None,
    tolerance: float,
    dax_value: float | None,
) -> bytes:
    text_bytes = [0]
    nodes = [1]
    request = {
        "protocol": PROTOCOL,
        "op": "compare_visual",
        "visual_id": _check_str(visual_id, text_bytes, nodes, "visual_id"),
        "measure": _check_str(measure, text_bytes, nodes, "measure"),
        "expected_value": _encode_opt_num(expected_value, nodes, "expected_value"),
        "tolerance": _encode_num(tolerance, nodes, "tolerance"),
        "dax_value": _encode_opt_num(dax_value, nodes, "dax_value"),
    }
    return _encode_json_request(request)


def _request_compare_corpus(
    oracles: list[dict[str, Any]],
    queries: list[dict[str, Any]],
    results: dict[str, float | None],
) -> tuple[bytes, list[str]]:
    if type(oracles) is not list:
        raise RustDaxResultComparatorError("DAX result comparator oracles must be a list.")
    if type(queries) is not list:
        raise RustDaxResultComparatorError("DAX result comparator queries must be a list.")
    if type(results) is not dict:
        raise RustDaxResultComparatorError("DAX result comparator results must be a dict.")
    if len(oracles) > MAX_ITEMS or len(queries) > MAX_ITEMS or len(results) > MAX_ITEMS:
        raise RustDaxResultComparatorError("DAX result comparator collection budget exceeded.")

    text_bytes = [0]
    nodes = [4]
    encoded_oracles: list[dict[str, Any]] = []
    expected_visual_ids: list[str] = []

    for oracle in oracles:
        if type(oracle) is not dict or "visual_id" not in oracle:
            raise RustDaxResultComparatorError(
                "DAX result comparator oracle item must be a dict with visual_id."
            )
        if not set(oracle).issubset(_ORACLE_KEYS):
            raise RustDaxResultComparatorError(
                "DAX result comparator oracle item contains unsupported keys."
            )
        nodes[0] += 1
        if nodes[0] > MAX_NODES:
            raise RustDaxResultComparatorError("DAX result comparator node budget exceeded.")
        vid = _check_str(oracle["visual_id"], text_bytes, nodes, "oracle.visual_id")
        expected_visual_ids.append(vid)
        item_out: dict[str, Any] = {"visual_id": vid}
        if "measure" in oracle:
            raw_measure = oracle["measure"]
            if raw_measure is None:
                nodes[0] += 1
                item_out["measure"] = None
            else:
                item_out["measure"] = _check_str(
                    raw_measure, text_bytes, nodes, "oracle.measure"
                )
        if "expected_value" in oracle:
            item_out["expected_value"] = _encode_opt_num(
                oracle["expected_value"], nodes, "oracle.expected_value"
            )
        if "tolerance" in oracle:
            item_out["tolerance"] = _encode_opt_num(
                oracle["tolerance"], nodes, "oracle.tolerance"
            )
        encoded_oracles.append(item_out)

    encoded_queries: list[dict[str, Any]] = []
    for query in queries:
        if type(query) is not dict or "visual_id" not in query:
            raise RustDaxResultComparatorError(
                "DAX result comparator query item must be a dict with visual_id."
            )
        if not set(query).issubset(_QUERY_KEYS):
            raise RustDaxResultComparatorError(
                "DAX result comparator query item contains unsupported keys."
            )
        nodes[0] += 1
        if nodes[0] > MAX_NODES:
            raise RustDaxResultComparatorError("DAX result comparator node budget exceeded.")
        q_vid = _check_str(query["visual_id"], text_bytes, nodes, "query.visual_id")
        q_out: dict[str, Any] = {"visual_id": q_vid}
        if "measure" in query:
            raw_q_measure = query["measure"]
            if raw_q_measure is None:
                nodes[0] += 1
                q_out["measure"] = None
            else:
                q_out["measure"] = _check_str(
                    raw_q_measure, text_bytes, nodes, "query.measure"
                )
        encoded_queries.append(q_out)

    encoded_results: dict[str, Any] = {}
    for key, val in results.items():
        k_str = _check_str(key, text_bytes, nodes, "results key")
        encoded_results[k_str] = _encode_opt_num(val, nodes, "results value")

    request = {
        "protocol": PROTOCOL,
        "op": "compare_corpus",
        "oracles": encoded_oracles,
        "queries": encoded_queries,
        "results": encoded_results,
    }
    return _encode_json_request(request), expected_visual_ids


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _validate_comparison_item(
    item: Any,
    *,
    expected_visual_id: str | None = None,
    expected_measure: str | None = None,
) -> ComparisonResult:
    from core.validation.dax_result_comparator import ComparisonResult

    if type(item) is not dict or set(item) != _RESULT_KEYS:
        raise RustDaxResultComparatorError("DAX result comparator item schema mismatch.")
    visual_id = item["visual_id"]
    measure = item["measure"]
    status = item["status"]
    detail = item["detail"]
    if (
        type(visual_id) is not str
        or type(measure) is not str
        or type(status) is not str
        or type(detail) is not str
    ):
        raise RustDaxResultComparatorError("DAX result comparator item fields must be str.")
    if expected_visual_id is not None and visual_id != expected_visual_id:
        raise RustDaxResultComparatorError("DAX result comparator item visual_id mismatch.")
    if expected_measure is not None and measure != expected_measure:
        raise RustDaxResultComparatorError("DAX result comparator item measure mismatch.")
    if status == "match":
        if detail != "":
            raise RustDaxResultComparatorError(
                "DAX result comparator match item must have empty detail."
            )
    elif status == "mismatch":
        if not detail.startswith("expected=") or " dax=" not in detail:
            raise RustDaxResultComparatorError(
                "DAX result comparator mismatch item detail is malformed."
            )
    elif status == "not_evaluable":
        if detail not in _NOT_EVALUABLE_DETAILS:
            raise RustDaxResultComparatorError(
                "DAX result comparator not_evaluable item detail is invalid."
            )
    else:
        raise RustDaxResultComparatorError("DAX result comparator item status is invalid.")
    return ComparisonResult(
        visual_id=visual_id,
        measure=measure,
        status=status,
        detail=detail,
    )


def _check_rejected(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "rejected" and set(response) == {"protocol", "status", "reason"}:
        reason = response["reason"]
        if isinstance(reason, str) and _REASON.fullmatch(reason):
            raise RustDaxResultComparatorError(
                f"DAX result comparator worker rejected the request: {reason}."
            )


def _reconstruct_visual(
    response: dict[str, Any],
    expected_visual_id: str,
    expected_measure: str,
) -> ComparisonResult:
    _check_rejected(response)
    if response.get("status") != "ok" or set(response) != {"protocol", "status", "result"}:
        raise RustDaxResultComparatorError(
            "DAX result comparator worker returned an unsupported response."
        )
    return _validate_comparison_item(
        response["result"],
        expected_visual_id=expected_visual_id,
        expected_measure=expected_measure,
    )


def _reconstruct_corpus(
    response: dict[str, Any],
    expected_visual_ids: list[str],
) -> list[ComparisonResult]:
    _check_rejected(response)
    if response.get("status") != "ok" or set(response) != {"protocol", "status", "results"}:
        raise RustDaxResultComparatorError(
            "DAX result comparator worker returned an unsupported response."
        )
    raw_results = response["results"]
    if type(raw_results) is not list or len(raw_results) != len(expected_visual_ids):
        raise RustDaxResultComparatorError("DAX result comparator results count mismatch.")
    return [
        _validate_comparison_item(item, expected_visual_id=vid)
        for item, vid in zip(raw_results, expected_visual_ids, strict=True)
    ]


def compare_visual_native(
    visual_id: str,
    measure: str,
    expected_value: float | None,
    tolerance: float,
    dax_value: float | None,
) -> ComparisonResult:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload = _request_compare_visual(visual_id, measure, expected_value, tolerance, dax_value)
    raw = _invoke(payload, deadline)
    response = parse_response(raw)
    return _reconstruct_visual(response, visual_id, measure)


def compare_corpus_native(
    oracles: list[dict[str, Any]],
    queries: list[dict[str, Any]],
    results: dict[str, float | None],
) -> list[ComparisonResult]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    payload, expected_visual_ids = _request_compare_corpus(oracles, queries, results)
    raw = _invoke(payload, deadline)
    response = parse_response(raw)
    return _reconstruct_corpus(response, expected_visual_ids)


def _same_item(left: ComparisonResult, right: ComparisonResult) -> bool:
    return (
        type(left) is type(right)
        and type(left.visual_id) is str
        and type(right.visual_id) is str
        and type(left.measure) is str
        and type(right.measure) is str
        and type(left.status) is str
        and type(right.status) is str
        and type(left.detail) is str
        and type(right.detail) is str
        and left.visual_id == right.visual_id
        and left.measure == right.measure
        and left.status == right.status
        and left.detail == right.detail
    )


def _same_list(left: list[ComparisonResult], right: list[ComparisonResult]) -> bool:
    return (
        type(left) is list
        and type(right) is list
        and len(left) == len(right)
        and all(_same_item(a, b) for a, b in zip(left, right, strict=True))
    )


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[_T, _T], bool],
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=same)


def dispatch_compare_visual(
    visual_id: str,
    measure: str,
    expected_value: float | None,
    tolerance: float,
    dax_value: float | None,
    oracle: Callable[..., ComparisonResult],
) -> ComparisonResult:
    return _dispatch(
        lambda: oracle(visual_id, measure, expected_value, tolerance, dax_value),
        lambda: compare_visual_native(visual_id, measure, expected_value, tolerance, dax_value),
        _same_item,
    )


def dispatch_compare_corpus(
    oracles: list[dict[str, Any]],
    queries: list[dict[str, Any]],
    results: dict[str, float | None],
    oracle: Callable[..., list[ComparisonResult]],
) -> list[ComparisonResult]:
    return _dispatch(
        lambda: oracle(oracles, queries, results),
        lambda: compare_corpus_native(oracles, queries, results),
        _same_list,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_DEPTH",
    "MAX_ITEMS",
    "MAX_NODES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "TIMEOUT_SECONDS",
    "RustDaxResultComparatorError",
    "compare_corpus_native",
    "compare_visual_native",
    "configured_binary",
    "configured_mode",
    "dispatch_compare_corpus",
    "dispatch_compare_visual",
    "parse_response",
]
