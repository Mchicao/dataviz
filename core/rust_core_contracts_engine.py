from __future__ import annotations

import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary

PROTOCOL = "dataviz.core_contracts_engine.v1"
MODE_ENV = "DATAVIZ_CORE_CONTRACTS_ENGINE_MODE"
BINARY_ENV = "DATAVIZ_CORE_CONTRACTS_ENGINE_BIN"
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 64 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 96
MAX_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_LOG = logging.getLogger(__name__)
_ENCODER = json.JSONEncoder(ensure_ascii=False, allow_nan=False, separators=(",", ":"))
_JSON_MARKS = re.compile(rb'["\\{}\[\],:]')
_T = TypeVar("_T")
_DOMAIN_ERRORS = {cls.__name__: cls for cls in (ValueError, TypeError, AttributeError)}
_COMPARABLE_ERRORS = (TypeError, ValueError, AttributeError, SyntaxError)


class RustCoreContractsEngineError(RuntimeError):
    pass


class RequestEncodingError(RustCoreContractsEngineError):
    pass


def configured_mode() -> str:
    mode = os.environ.get(MODE_ENV, "python")
    if mode not in {"python", "shadow", "rust"}:
        raise RustCoreContractsEngineError(
            "Core contracts engine mode must be python, shadow or rust."
        )
    return mode


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-core-contracts-engine",
        BINARY_ENV,
        RustCoreContractsEngineError,
        "Core contracts engine",
        reject_override_traversal=True,
    )


def _check_tree(root: Any) -> None:
    stack: list[tuple[Iterator[Any], int | None]] = [(iter((root,)), None)]
    active: set[int] = set()
    nodes = 0
    non_string_keys = False
    while stack:
        iterator, container = stack[-1]
        try:
            value = next(iterator)
        except StopIteration:
            stack.pop()
            if container is not None:
                active.remove(container)
            continue
        nodes += 1
        if nodes > MAX_NODES or len(stack) > MAX_DEPTH + 1:
            raise RustCoreContractsEngineError(
                "Core contracts engine JSON depth or node budget exceeded."
            )
        if isinstance(value, dict):
            nodes += len(value)
            if nodes + len(value) > MAX_NODES:
                raise RustCoreContractsEngineError(
                    "Core contracts engine JSON depth or node budget exceeded."
                )
            non_string_keys |= any(not isinstance(key, str) for key in value)
            children = iter(value.values())
        elif isinstance(value, (list, tuple)):
            children = iter(value)
        else:
            continue
        identity = id(value)
        if identity in active:
            raise RequestEncodingError(
                "Core contracts engine request contains a circular reference."
            )
        active.add(identity)
        stack.append((children, identity))
    if non_string_keys:
        raise RequestEncodingError("Core contracts engine JSON keys must be strings.")


def encode_request(op: str, payload: dict[str, Any]) -> bytes:
    request = {"protocol": PROTOCOL, "op": op, "payload": payload}
    _check_tree(request)
    encoded = bytearray()
    try:
        for part in _ENCODER.iterencode(request):
            chunk = part.encode("utf-8")
            if len(encoded) + len(chunk) > MAX_REQUEST_BYTES:
                raise RustCoreContractsEngineError(
                    "Core contracts engine request byte budget exceeded."
                )
            encoded.extend(chunk)
    except (TypeError, ValueError, RecursionError):
        raise RequestEncodingError("Core contracts engine request is not JSON encodable.") from None
    return bytes(encoded)


def _finite(token: str) -> float:
    number = float(token)
    if not math.isfinite(number):
        raise RustCoreContractsEngineError("Core contracts engine returned a non-finite number.")
    return number


def _object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value: dict[str, Any] = {}
    for key, item in pairs:
        if key in value:
            raise RustCoreContractsEngineError(
                "Core contracts engine returned duplicate JSON keys."
            )
        value[key] = item
    return value


def parse_response(raw: bytes) -> dict[str, Any]:
    if not raw or len(raw) > MAX_RESPONSE_BYTES:
        raise RustCoreContractsEngineError("Core contracts engine response byte budget exceeded.")
    depth = marks = escaped_at = 0
    quoted = False
    for match in _JSON_MARKS.finditer(raw):
        if quoted and match.start() == escaped_at:
            continue
        token = raw[match.start()]
        if token == 34:
            quoted = not quoted
        elif quoted:
            if token == 92:
                escaped_at = match.end()
        else:
            if token in (91, 123):
                depth += 1
            elif token in (93, 125):
                depth -= 1
            marks += 1
            if depth > MAX_DEPTH + 1 or marks > 3 * MAX_NODES:
                raise RustCoreContractsEngineError(
                    "Core contracts engine response JSON budget exceeded."
                )
    try:
        result = json.loads(
            raw.decode("utf-8"),
            object_pairs_hook=_object,
            parse_float=_finite,
            parse_constant=_finite,
        )
    except (ValueError, RecursionError):
        raise RustCoreContractsEngineError(
            "Core contracts engine response is invalid JSON."
        ) from None
    _check_tree(result)
    if type(result) is not dict or result.get("protocol") != PROTOCOL:
        raise RustCoreContractsEngineError("Core contracts engine response protocol mismatch.")
    return result


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    if time.monotonic() >= deadline:
        raise RustCoreContractsEngineError("Core contracts engine timed out.")
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            shell=False,
            env={},
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError:
        raise RustCoreContractsEngineError(
            "Core contracts engine process could not start."
        ) from None
    stdin, stdout, stderr = process.stdin, process.stdout, process.stderr
    assert stdin is not None and stdout is not None and stderr is not None
    output = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            with stdin:
                pending = memoryview(payload)
                while pending:
                    count = stdin.write(pending)
                    if not count:
                        break
                    pending = pending[count:]
        except OSError:
            pass

    def read(stream: Any, limit: int, sink: bytearray | None = None) -> None:
        size = 0
        try:
            with stream:
                while chunk := stream.read(min(65_536, limit + 1 - size)):
                    size += len(chunk)
                    if size > limit:
                        flooded.set()
                        break
                    if sink is not None:
                        sink.extend(chunk)
        except OSError:
            pass

    threads = [
        threading.Thread(target=write, daemon=True),
        threading.Thread(target=read, args=(stdout, MAX_RESPONSE_BYTES, output), daemon=True),
        threading.Thread(target=read, args=(stderr, MAX_STDERR_BYTES), daemon=True),
    ]
    try:
        for thread in threads:
            thread.start()
        while process.poll() is None:
            if flooded.is_set():
                raise RustCoreContractsEngineError("Core contracts engine output budget exceeded.")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise RustCoreContractsEngineError("Core contracts engine timed out.")
            try:
                process.wait(timeout=min(0.02, remaining))
            except subprocess.TimeoutExpired:
                pass
        for thread in threads:
            thread.join(timeout=max(0, deadline - time.monotonic()))
        if flooded.is_set():
            raise RustCoreContractsEngineError("Core contracts engine output budget exceeded.")
        if any(thread.is_alive() for thread in threads):
            raise RustCoreContractsEngineError(
                "Core contracts engine timed out waiting for its pipes."
            )
        if process.returncode:
            raise RustCoreContractsEngineError("Core contracts engine process failed.")
        return bytes(output)
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()


def execute(op: str, payload: dict[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(encode_request(op, payload), deadline))
    status = response.get("status")
    if status == "ok" and response.keys() == {"protocol", "status", "result"}:
        return response["result"]
    if status == "error" and response.keys() == {"protocol", "status", "class", "message"}:
        name, message = response["class"], response["message"]
        if isinstance(name, str) and name in _DOMAIN_ERRORS and isinstance(message, str):
            raise _DOMAIN_ERRORS[name](message)
    if status == "rejected" and response.keys() == {"protocol", "status", "reason"}:
        reason = response["reason"]
        if reason in ("invalid_request", "unknown_operation", "budget_exceeded", "invalid_payload"):
            raise RustCoreContractsEngineError(f"Core contracts engine rejected request: {reason}.")
    raise RustCoreContractsEngineError("Core contracts engine response shape is invalid.")


def result_as(value: Any, expected: type[_T]) -> _T:
    if type(value) is not expected:
        raise RustCoreContractsEngineError("Core contracts engine result has an invalid type.")
    return value


def _same(a: Any, b: Any) -> bool:
    if type(a) is not type(b):
        return False
    if type(a) is float:
        return a.hex() == b.hex()
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(_same(a[key], b[key]) for key in a)
    if isinstance(a, (tuple, list)):
        return len(a) == len(b) and all(_same(x, y) for x, y in zip(a, b, strict=True))
    return a == b


def dispatch(op: str, oracle: Callable[[], _T], native: Callable[[], _T]) -> _T:
    mode = configured_mode()
    if mode == "python":
        return oracle()
    if mode == "rust":
        return native()
    try:
        original = oracle()
    except _COMPARABLE_ERRORS as error:
        try:
            native()
        except _COMPARABLE_ERRORS as candidate:
            status = (
                "match"
                if type(error) is type(candidate) and error.args == candidate.args
                else "mismatch"
            )
        except Exception:
            status = "rejected"
        else:
            status = "mismatch"
        _LOG.info("rust_core_contracts_engine op=%s status=%s", op, status)
        raise
    try:
        status = "match" if _same(original, native()) else "mismatch"
    except _COMPARABLE_ERRORS:
        status = "mismatch"
    except Exception:
        status = "rejected"
    _LOG.info("rust_core_contracts_engine op=%s status=%s", op, status)
    return original


def validate(
    op: str,
    oracle: Callable[[], str | None],
    payload: Callable[[], dict[str, Any]],
) -> str | None:
    def native() -> str | None:
        try:
            result = execute(op, payload())
        except RequestEncodingError:
            return oracle()
        return result if result is None else result_as(result, str)

    return dispatch(op, oracle, native)
