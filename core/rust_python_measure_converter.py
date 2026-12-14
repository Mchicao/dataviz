from __future__ import annotations

import json
import logging
import os
import stat
import time
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import workspace_binary
from core.rust_bridge import PROCESS_MESSAGES, BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.python_measure_converter.v1"
MODE_ENV = "DATAVIZ_PYTHON_MEASURE_CONVERTER_MODE"
BINARY_ENV = "DATAVIZ_PYTHON_MEASURE_CONVERTER_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 32 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING_BYTES = 1024 * 1024
MAX_FORMULA_CHARS = 65_536
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 8
TIMEOUT_SECONDS = 10.0
_MANIFEST_KEYS = ("name", "table", "formula", "function", "status", "reason")
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")

Candidate = tuple[str, str | None, str]
SpecFields = tuple[str, str, str]
Rendered = tuple[list[str], list[tuple[str, str]], list[str], list[dict[str, str]]]


class RustPythonMeasureConverterError(ValueError):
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
    "rust_python_measure_converter",
    "Python measure converter",
    RustPythonMeasureConverterError,
    _limits,
    logger=_logger,
    messages={**PROCESS_MESSAGES, Failure.NO_PIPES: "{label} pipes are unavailable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _default_binary() -> Path:
    return workspace_binary("dataviz-python-measure-converter")


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "")
    if BINARY_ENV in os.environ and (not raw or "\x00" in raw):
        raise RustPythonMeasureConverterError(
            "Python measure converter binary requires an absolute regular executable."
        )
    binary = Path(raw) if raw else _default_binary()
    if (
        not binary.is_absolute()
        or binary.is_symlink()
        or _is_junction(binary)
        or any(parent.is_symlink() or _is_junction(parent) for parent in binary.parents)
    ):
        raise RustPythonMeasureConverterError(
            "Python measure converter binary requires an absolute non-symlink path."
        )
    try:
        status = binary.lstat()
    except OSError:
        raise RustPythonMeasureConverterError(
            "Python measure converter binary does not exist."
        ) from None
    if not stat.S_ISREG(status.st_mode):
        raise RustPythonMeasureConverterError(
            "Python measure converter binary must be a regular file."
        )
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise RustPythonMeasureConverterError(
                "Python measure converter binary must be a .exe on Windows."
            )
    elif not os.access(binary, os.X_OK):
        raise RustPythonMeasureConverterError("Python measure converter binary must be executable.")
    return binary


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _fail(response: dict[str, Any]) -> None:
    status = response.get("status")
    if (
        status == "oracle_error"
        and set(response) == {"protocol", "status", "class", "message"}
        and response["class"] == "KeyError"
        and type(response["message"]) is str
    ):
        raise KeyError(response["message"])
    _BRIDGE.rejected(response)


def _execute(request: dict[str, Any], keys: frozenset[str]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    try:
        payload = json.dumps(
            {"protocol": PROTOCOL, **request},
            ensure_ascii=True,
            allow_nan=False,
            separators=(",", ":"),
        ).encode("ascii")
    except (TypeError, ValueError, RecursionError):
        raise RustPythonMeasureConverterError(
            "Python measure converter request is not encodable."
        ) from None
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustPythonMeasureConverterError("Python measure converter request budget exceeded.")
    response = parse_response(_invoke(payload, deadline))
    if response.get("status") != "ok":
        _fail(response)
    if set(response) != {"protocol", "status", *keys}:
        raise RustPythonMeasureConverterError("Python measure converter response shape is invalid.")
    return response


def _text(value: Any, *, formula: bool = False) -> str:
    if type(value) is not str:
        raise RustPythonMeasureConverterError("Python measure converter text must be a str.")
    if len(value) > (MAX_FORMULA_CHARS if formula else MAX_STRING_BYTES):
        raise RustPythonMeasureConverterError("Python measure converter text budget exceeded.")
    try:
        size = len(value.encode("utf-8"))
    except UnicodeEncodeError:
        raise RustPythonMeasureConverterError(
            "Python measure converter text encoding is unsupported."
        ) from None
    if size > MAX_STRING_BYTES:
        raise RustPythonMeasureConverterError("Python measure converter text budget exceeded.")
    return value


def _items(values: Sequence[Any]) -> list[Any]:
    items = list(values)
    if len(items) > MAX_ITEMS:
        raise RustPythonMeasureConverterError("Python measure converter item budget exceeded.")
    return items


def _response_list(value: Any, length: int | None = None) -> list[Any]:
    if type(value) is not list or (length is not None and len(value) != length):
        raise RustPythonMeasureConverterError("Python measure converter response shape is invalid.")
    return value


def _response_text(value: Any) -> str:
    if type(value) is not str:
        raise RustPythonMeasureConverterError("Python measure converter response shape is invalid.")
    return value


def convert_candidates_native(formulas: Sequence[str]) -> list[Candidate]:
    payload = [_text(formula, formula=True) for formula in _items(formulas)]
    response = _execute({"op": "convert", "formulas": payload}, frozenset({"results"}))
    candidates: list[Candidate] = []
    for item in _response_list(response["results"], len(payload)):
        if type(item) is not dict or set(item) != {"status", "expression", "reason"}:
            raise RustPythonMeasureConverterError(
                "Python measure converter candidate shape is invalid."
            )
        status, expression, reason = item["status"], item["expression"], item["reason"]
        valid = (status == "candidate" and type(expression) is str and reason == "") or (
            status == "unsupported" and expression is None and type(reason) is str and reason
        )
        if not valid:
            raise RustPythonMeasureConverterError(
                "Python measure converter candidate shape is invalid."
            )
        candidates.append((status, expression, reason))
    return candidates


def render_module_native(
    specs: Sequence[SpecFields],
    diagnostics: Sequence[tuple[str, str | None, str]],
) -> Rendered:
    spec_items = _items(specs)
    diagnostic_items = _items(diagnostics)
    if len(spec_items) != len(diagnostic_items):
        raise RustPythonMeasureConverterError("Python measure converter diagnostic count mismatch.")
    spec_payload = [
        {"name": _text(name), "formula": _text(formula, formula=True), "table": _text(table)}
        for name, formula, table in spec_items
    ]
    diagnostic_payload = [
        {
            "status": _text(status),
            "expression": None if expression is None else _text(expression),
            "reason": _text(reason),
        }
        for status, expression, reason in diagnostic_items
    ]
    response = _execute(
        {"op": "render", "specs": spec_payload, "diagnostics": diagnostic_payload},
        frozenset({"prefix", "parameters", "suffix", "manifest"}),
    )
    prefix = [_response_text(line) for line in _response_list(response["prefix"])]
    suffix = [_response_text(line) for line in _response_list(response["suffix"])]
    parameters: list[tuple[str, str]] = []
    for pair in _response_list(response["parameters"]):
        name, raw = _response_list(pair, 2)
        parameters.append((_response_text(name), _response_text(raw)))
    manifest: list[dict[str, str]] = []
    entries = _response_list(response["manifest"], len(spec_items))
    for entry, spec, diagnostic in zip(entries, spec_payload, diagnostic_payload, strict=True):
        if type(entry) is not dict or tuple(entry) != _MANIFEST_KEYS:
            raise RustPythonMeasureConverterError(
                "Python measure converter manifest shape is invalid."
            )
        function = _response_text(entry["function"])
        echoed = (
            entry["name"] == spec["name"]
            and entry["table"] == spec["table"]
            and entry["formula"] == spec["formula"]
            and entry["status"] == diagnostic["status"]
            and entry["reason"] == diagnostic["reason"]
        )
        if not echoed or not function.isidentifier():
            raise RustPythonMeasureConverterError(
                "Python measure converter manifest does not echo its request."
            )
        manifest.append({key: entry[key] for key in _MANIFEST_KEYS})
    return prefix, parameters, suffix, manifest


def dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call)
