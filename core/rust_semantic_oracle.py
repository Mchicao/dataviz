from __future__ import annotations

import json
import logging
import math
import os
import stat
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import workspace_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.semantic_oracle.v1"
MODE_ENV = "DATAVIZ_SEMANTIC_ORACLE_MODE"
BINARY_ENV = "DATAVIZ_SEMANTIC_ORACLE_BINARY"
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 64 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_FILE_BYTES = 16 * 1024 * 1024
MAX_VALUE_DEPTH = 96
MAX_VALUE_NODES = 1_000_000
MAX_RESPONSE_DEPTH = 160
TIMEOUT_SECONDS = 20.0
_REPORT_KEYS = frozenset(
    {
        "schemaVersion",
        "oracle",
        "migrationRoot",
        "success",
        "measures",
        "visualCoverage",
        "visualCoverageGaps",
    }
)
_MEASURE_KEYS = ("actual", "expected", "dax", "contexts", "errors")
_PLAN_KEYS = frozenset({"schemaVersion", "names", "measures", "executions", "daxTables"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustSemanticOracleError(ValueError):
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
    "rust_semantic_oracle",
    "Semantic oracle",
    RustSemanticOracleError,
    _limits,
    logger=_logger,
    messages={**PROCESS_MESSAGES, Failure.NO_PIPES: "{label} pipes are unavailable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _default_binary() -> Path:
    return workspace_binary("dataviz-semantic-oracle")


def _is_link(path: Path) -> bool:
    return path.is_symlink() or bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def _linked(path: Path) -> bool:
    return any(_is_link(item) for item in (path, *path.parents))


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if BINARY_ENV in os.environ and (not raw or "\x00" in raw):
        raise RustSemanticOracleError(
            "Semantic oracle binary requires an absolute regular executable."
        )
    binary = Path(raw) if raw else _default_binary()
    if not binary.is_absolute() or _linked(binary):
        raise RustSemanticOracleError("Semantic oracle binary requires an absolute non-link path.")
    try:
        status = binary.lstat()
    except OSError:
        raise RustSemanticOracleError("Semantic oracle binary does not exist.") from None
    if not stat.S_ISREG(status.st_mode):
        raise RustSemanticOracleError("Semantic oracle binary must be a regular file.")
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise RustSemanticOracleError("Semantic oracle binary must be a .exe on Windows.")
    elif not os.access(binary, os.X_OK):
        raise RustSemanticOracleError("Semantic oracle binary must be executable.")
    return binary


def checked_path(raw: str | Path) -> Path:
    path = Path(raw).absolute()
    if _linked(path):
        raise RustSemanticOracleError("Semantic oracle input path must not traverse links.")
    return path.resolve()


def inside(root: Path, path: Path) -> Path:
    candidate = Path(os.path.normpath(path))
    if not candidate.is_relative_to(root):
        raise RustSemanticOracleError("Semantic oracle input escapes its root directory.")
    current = root
    for part in candidate.relative_to(root).parts:
        current = current / part
        if _is_link(current):
            raise RustSemanticOracleError("Semantic oracle input must not traverse links.")
    return candidate


def read_text(path: Path) -> str:
    if _is_link(path):
        raise RustSemanticOracleError("Semantic oracle input must not be a link.")
    status = path.lstat()
    if not stat.S_ISREG(status.st_mode):
        raise RustSemanticOracleError("Semantic oracle input must be a regular file.")
    if status.st_size > MAX_FILE_BYTES:
        raise RustSemanticOracleError("Semantic oracle input file budget exceeded.")
    with path.open("rb") as handle:
        raw = handle.read(MAX_FILE_BYTES + 1)
    if len(raw) > MAX_FILE_BYTES:
        raise RustSemanticOracleError("Semantic oracle input file budget exceeded.")
    return raw.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        message = response["message"]
        if type(message) is str and response["class"] == "KeyError":
            raise KeyError(message)
        if type(message) is str and response["class"] == "ValueError":
            raise ValueError(message)
    _BRIDGE.rejected(response)


def _plain(value: Any) -> None:
    pending: list[tuple[Any, int]] = [(value, 0)]
    nodes = 0
    while pending:
        item, depth = pending.pop()
        nodes += 1
        if nodes > MAX_VALUE_NODES or depth > MAX_VALUE_DEPTH:
            raise RustSemanticOracleError("Semantic oracle input structural budget exceeded.")
        kind = type(item)
        if kind is dict:
            if any(type(key) is not str for key in item):
                raise RustSemanticOracleError("Semantic oracle input keys must be str.")
            pending.extend((child, depth + 1) for child in item.values())
        elif kind is list:
            pending.extend((child, depth + 1) for child in item)
        elif kind is int:
            if not -(2**63) <= item < 2**64:
                raise RustSemanticOracleError("Semantic oracle input integer out of range.")
        elif kind is float:
            if not math.isfinite(item):
                raise RustSemanticOracleError("Semantic oracle nonfinite input number.")
        elif item is not None and kind not in (str, bool):
            raise RustSemanticOracleError("Semantic oracle input is not plain JSON.")


def _execute(request: dict[str, Any], keys: frozenset[str]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    try:
        payload = json.dumps(
            {"protocol": PROTOCOL, **request},
            ensure_ascii=False,
            allow_nan=False,
            separators=(",", ":"),
        ).encode("utf-8")
    except (TypeError, ValueError, RecursionError, UnicodeError):
        raise RustSemanticOracleError("Semantic oracle request is not encodable.") from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustSemanticOracleError("Semantic oracle request budget exceeded.")
    response = parse_response(_invoke(payload, deadline))
    if response.get("status") != "ok":
        _fail(response)
    if set(response) != {"protocol", "status", *keys}:
        raise RustSemanticOracleError("Semantic oracle response shape is invalid.")
    return response


def _shape(condition: bool) -> None:
    if not condition:
        raise RustSemanticOracleError("Semantic oracle response shape is invalid.")


def _dict(value: Any) -> dict[str, Any]:
    _shape(type(value) is dict)
    return value


def _str_list(value: Any) -> list[str]:
    _shape(type(value) is list and all(type(item) is str for item in value))
    return value


def plan_native(oracle_text: str, manifest_text: str | None) -> dict[str, Any]:
    response = _execute(
        {"op": "plan", "oracle": oracle_text, "manifest": manifest_text},
        frozenset(_PLAN_KEYS),
    )
    plan = {key: response[key] for key in _PLAN_KEYS}
    names = _str_list(plan["names"])
    measures, executions = plan["measures"], plan["executions"]
    _shape(type(measures) is list and type(executions) is list)
    _shape(len(names) == len(measures) == len(executions))
    _shape(all(type(item) is dict for item in measures))
    for execution in executions:
        _shape(
            execution is None
            or (
                type(execution) is dict
                and set(execution) == {"function", "csv"}
                and all(type(item) is str for item in execution.values())
            )
        )
    _str_list(plan["daxTables"])
    _shape(type(plan["schemaVersion"]) is int)
    return plan


def report_native(
    plan: dict[str, Any],
    request: dict[str, Any],
) -> dict[str, Any]:
    response = _execute({"op": "report", **request}, frozenset({"report"}))
    report = _dict(response["report"])
    _shape(set(report) == _REPORT_KEYS)
    measures = _dict(report["measures"])
    _shape(set(measures) == set(plan["names"]))
    for value in measures.values():
        entry = _dict(value)
        _shape(tuple(entry) == _MEASURE_KEYS)
        _str_list(entry["errors"])
    _shape(type(report["success"]) is bool)
    _shape(type(report["visualCoverage"]) is dict)
    _shape(type(report["visualCoverageGaps"]) is list)
    return report


def derive_native(case: dict[str, Any]) -> dict[str, Any]:
    _plain(case)
    result = _execute({"op": "derive", "case": case}, frozenset({"result"}))["result"]
    _shape(type(result) is dict)
    return result


def build_native(matrix: dict[str, Any]) -> dict[str, Any]:
    _plain(matrix)
    result = _execute({"op": "build", "matrix": matrix}, frozenset({"result"}))["result"]
    _shape(type(result) is dict)
    return result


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


def dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)
