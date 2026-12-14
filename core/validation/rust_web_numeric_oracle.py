from __future__ import annotations

import hashlib
import json
import logging
import os
import stat
import time
from collections.abc import Callable, Mapping
from datetime import datetime
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.validation.web_numeric_oracle import VisualVerdict

PROTOCOL = "dataviz.web_numeric_oracle.v1"
MODE_ENV = "DATAVIZ_WEB_NUMERIC_ORACLE_MODE"
BINARY_ENV = "DATAVIZ_WEB_NUMERIC_ORACLE_BINARY"
MAX_REQUEST_BYTES = 32 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_REQUEST_DEPTH = 100
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 1_000_000
TIMEOUT_SECONDS = 15.0

_INT_MIN = -(2**63)
_INT_MAX = 2**63 - 1
_COUNT_KEYS = ("match", "mismatch", "not_evaluable")
_STATUSES = frozenset(_COUNT_KEYS)
_VERDICT_KEYS = (
    "visual_id",
    "page",
    "kind",
    "status",
    "cause",
    "limitations",
    "checked_values",
    "groups",
    "differences",
)
_CASE_KEYS = (
    "case_id",
    "payload_path",
    "payload_sha256",
    "query_context_sha256",
    "source_artifact",
    "source_sha256",
    "status",
    "cause",
    "counts",
    "checked_values",
    "groups",
    "visuals",
)
_MISSING_CASE_KEYS = ("case_id", "status", "cause", "counts", "checked_values", "groups", "visuals")
_REPORT_KEYS = ("schema_version", "oracle", "generated_at", "tolerances", "cases", "totals")
_REPO_ROOT = Path(__file__).resolve().parents[2]
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustWebNumericOracleError(ValueError):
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
    "rust_web_numeric_oracle",
    "Web numeric oracle",
    RustWebNumericOracleError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _is_link(path: Path) -> bool:
    return path.is_symlink() or _is_junction(path)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-web-numeric-oracle", BINARY_ENV, RustWebNumericOracleError, "Web numeric oracle"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _check_request(root: Any) -> None:
    pending: list[tuple[Any, int]] = [(root, 0)]
    while pending:
        value, depth = pending.pop()
        if depth > MAX_REQUEST_DEPTH:
            raise RustWebNumericOracleError("Web numeric oracle request nesting budget exceeded.")
        kind = type(value)
        if kind is dict:
            if any(type(key) is not str for key in value):
                raise RustWebNumericOracleError("Web numeric oracle request keys must be str.")
            pending.extend((item, depth + 1) for item in value.values())
        elif kind is list:
            pending.extend((item, depth + 1) for item in value)
        elif kind is int:
            if not _INT_MIN <= value <= _INT_MAX:
                raise RustWebNumericOracleError("Web numeric oracle request integer out of range.")
        elif kind not in (str, float, bool, type(None)):
            raise RustWebNumericOracleError("Web numeric oracle request contains a non-JSON value.")


def _execute(request: dict[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    _check_request(request)
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    status = response.get("status")
    if status == "ok" and set(response) == {"protocol", "status", "result"}:
        return response["result"]
    _BRIDGE.rejected(response)


def _require(condition: bool, what: str) -> None:
    if not condition:
        raise RustWebNumericOracleError(f"Web numeric oracle response has an invalid {what}.")


def _is_count(value: Any) -> bool:
    return type(value) is int and value >= 0


def _is_str_list(value: Any) -> bool:
    return type(value) is list and all(type(item) is str for item in value)


def _validate_verdict(payload: Any, keys: tuple[str, ...]) -> dict[str, Any]:
    _require(type(payload) is dict and tuple(payload) == keys, "verdict")
    for name in ("visual_id", "page", "kind"):
        _require(type(payload[name]) is str, name)
    _require(payload["status"] in _STATUSES, "status")
    _require(payload["cause"] is None or type(payload["cause"]) is str, "cause")
    _require(_is_str_list(payload["limitations"]), "limitations")
    _require(_is_str_list(payload["differences"]), "differences")
    _require(_is_count(payload["checked_values"]) and _is_count(payload["groups"]), "counter")
    return payload


def _validate_counts(payload: Any) -> None:
    _require(type(payload) is dict and tuple(payload) == _COUNT_KEYS, "counts")
    _require(all(_is_count(value) for value in payload.values()), "counts")


def _validate_case(payload: Any) -> dict[str, Any]:
    _require(type(payload) is dict, "case")
    keys = tuple(payload)
    _require(keys in (_CASE_KEYS, _MISSING_CASE_KEYS), "case")
    _require(type(payload["case_id"]) is str, "case_id")
    _require(payload["status"] in _STATUSES, "case status")
    _require(payload["cause"] is None or type(payload["cause"]) is str, "case cause")
    _validate_counts(payload["counts"])
    _require(_is_count(payload["checked_values"]) and _is_count(payload["groups"]), "case counter")
    _require(type(payload["visuals"]) is list, "case visuals")
    for visual in payload["visuals"]:
        _validate_verdict(visual, _VERDICT_KEYS)
    return payload


def _verdict_type() -> type[VisualVerdict]:
    from core.validation.web_numeric_oracle import VisualVerdict

    return VisualVerdict


def evaluate_visual_native(
    visual: dict[str, Any], runtime_result: dict[str, Any] | None, context: dict[str, Any]
) -> VisualVerdict:
    result = _execute(
        {
            "protocol": PROTOCOL,
            "op": "evaluate_visual",
            "visual": visual,
            "runtime_result": runtime_result,
            "context": context,
        }
    )
    payload = _validate_verdict(result, (*_VERDICT_KEYS, "detail"))
    _require(type(payload["detail"]) is str, "detail")
    return _verdict_type()(
        payload["visual_id"],
        payload["page"],
        payload["kind"],
        payload["status"],
        payload["cause"],
        tuple(payload["limitations"]),
        payload["checked_values"],
        payload["groups"],
        tuple(payload["differences"]),
        detail=payload["detail"],
    )


def _require_unlinked(path: Path) -> None:
    if _is_link(path):
        raise RustWebNumericOracleError("Web numeric oracle refuses symlinked or junction case files.")


def _regular_file(path: Path) -> bool:
    _require_unlinked(path)
    try:
        return stat.S_ISREG(path.lstat().st_mode)
    except OSError:
        return False


def _read_bounded(path: Path) -> bytes:
    with path.open("rb") as stream:
        raw = stream.read(MAX_REQUEST_BYTES + 1)
    if len(raw) > MAX_REQUEST_BYTES:
        raise RustWebNumericOracleError("Web numeric oracle case file exceeds its budget.")
    return raw


def _file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _resolve_source(source: Any) -> Path | None:
    if not isinstance(source, str) or not source:
        return None
    path = Path(source)
    candidates = [path] if path.is_absolute() else [_REPO_ROOT / path, Path.cwd() / path]
    for candidate in candidates:
        if _regular_file(candidate):
            return candidate
    return None


def _case_request(case_dir: Path) -> dict[str, Any]:
    _require_unlinked(case_dir)
    payload_path = case_dir / "payload.json"
    context_path = case_dir / "query_context.json"
    if not _regular_file(payload_path) or not _regular_file(context_path):
        return {"case_id": case_dir.name, "missing": True}
    payload_raw = _read_bounded(payload_path)
    context_raw = _read_bounded(context_path)
    payload = json.loads(payload_raw.decode("utf-8"))
    context = json.loads(context_raw.decode("utf-8"))
    summary: Any = {}
    summary_path = case_dir / "summary.json"
    if _regular_file(summary_path):
        try:
            summary = json.loads(_read_bounded(summary_path).decode("utf-8"))
        except json.JSONDecodeError:
            summary = {}
    if not isinstance(summary, dict):
        raise RustWebNumericOracleError("Web numeric oracle summary.json must be an object.")
    source_artifact = summary.get("source")
    source = _resolve_source(source_artifact)
    return {
        "case_id": case_dir.name,
        "missing": False,
        "payload_path": str(payload_path),
        "payload_sha256": hashlib.sha256(payload_raw).hexdigest(),
        "query_context_sha256": hashlib.sha256(context_raw).hexdigest(),
        "source_artifact": source_artifact,
        "source_sha256": _file_sha256(source) if source else None,
        "payload": payload,
        "context": context,
    }


def evaluate_case_native(case_dir: Path) -> dict[str, Any]:
    case = _case_request(Path(case_dir))
    return _validate_case(_execute({"protocol": PROTOCOL, "op": "evaluate_case", "case": case}))


def evaluate_corpus_native(case_paths: Mapping[str, Path]) -> dict[str, Any]:
    cases = [evaluate_case_native(Path(path)) for _case_id, path in sorted(case_paths.items())]
    report = _execute(
        {
            "protocol": PROTOCOL,
            "op": "summarize_corpus",
            "generated_at": datetime.now().astimezone().isoformat(),
            "cases": cases,
        }
    )
    _require(type(report) is dict and tuple(report) == _REPORT_KEYS, "report")
    _require(type(report["generated_at"]) is str, "generated_at")
    returned: Any = report["cases"]
    _require(type(returned) is list and len(returned) == len(cases), "cases")
    for case in returned:
        _validate_case(case)
    return report


def _valid_timestamp(value: Any) -> bool:
    if type(value) is not str:
        return False
    try:
        datetime.fromisoformat(value)
    except ValueError:
        return False
    return True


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
        elif hasattr(a, "__dataclass_fields__"):
            pending.extend((getattr(a, f), getattr(b, f)) for f in a.__dataclass_fields__)
        elif a != b:
            return False
    return True


def _same_report(left: Any, right: Any) -> bool:
    if not (isinstance(left, dict) and isinstance(right, dict)):
        return False
    if not (_valid_timestamp(left.get("generated_at")) and _valid_timestamp(right.get("generated_at"))):
        return False
    return _same({**left, "generated_at": ""}, {**right, "generated_at": ""})


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    same: Callable[[Any, Any], bool] = _same,
) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=same)


def dispatch_evaluate_visual(
    visual: dict[str, Any],
    runtime_result: dict[str, Any] | None,
    context: dict[str, Any],
    oracle: Callable[[dict[str, Any], dict[str, Any] | None, dict[str, Any]], VisualVerdict],
) -> VisualVerdict:
    return _dispatch(
        lambda: oracle(visual, runtime_result, context),
        lambda: evaluate_visual_native(visual, runtime_result, context),
    )


def dispatch_evaluate_case(
    case_dir: Path, oracle: Callable[[Path], dict[str, Any]]
) -> dict[str, Any]:
    return _dispatch(lambda: oracle(case_dir), lambda: evaluate_case_native(case_dir))


def dispatch_evaluate_corpus(
    case_paths: Mapping[str, Path], oracle: Callable[[Mapping[str, Path]], dict[str, Any]]
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(case_paths),
        lambda: evaluate_corpus_native(case_paths),
        _same_report,
    )


__all__ = [
    "BINARY_ENV",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustWebNumericOracleError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_evaluate_case",
    "dispatch_evaluate_corpus",
    "dispatch_evaluate_visual",
    "evaluate_case_native",
    "evaluate_corpus_native",
    "evaluate_visual_native",
    "parse_response",
]
