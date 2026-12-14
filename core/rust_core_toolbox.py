from __future__ import annotations

import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary

PROTOCOL = "dataviz.core_toolbox.v1"
MODE_ENV = "DATAVIZ_CORE_TOOLBOX_MODE"
BINARY_ENV = "DATAVIZ_CORE_TOOLBOX_BIN"
MODES = frozenset({"python", "shadow", "rust"})
MAX_REQUEST_BYTES = 64 * 1024 * 1024
MAX_RESPONSE_BYTES = 64 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_REQUEST_DEPTH = 48
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 4_000_000
TIMEOUT_SECONDS = 30.0
INT64_MIN = -(2**63)
INT64_MAX = 2**63 - 1

_REASON = re.compile(r"^[a-z0-9_]{1,64}$")
_CODE = re.compile(r"^[a-z0-9_]{1,64}$")
_XML_ENCODING = re.compile(r"^<\?xml[^>]*?\bencoding\s*=\s*([\"'])([^\"']*)\1")
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustCoreToolboxError(ValueError):
    pass


class RustCoreToolboxRaised(Exception):
    def __init__(self, code: str, detail: dict[str, Any]) -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def configured_mode() -> str:
    mode = os.environ.get(MODE_ENV, "python")
    if mode not in MODES:
        raise RustCoreToolboxError("Core toolbox mode must be python, shadow or rust.")
    return mode


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-core-toolbox", BINARY_ENV, RustCoreToolboxError, "Core toolbox",
        reject_override_traversal=True,
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustCoreToolboxError("Core toolbox request budget exceeded.")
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
        raise RustCoreToolboxError("Core toolbox process could not start.") from None
    stdin, stdout, stderr = process.stdin, process.stdout, process.stderr
    if stdin is None or stdout is None or stderr is None:
        process.kill()
        process.wait()
        raise RustCoreToolboxError("Core toolbox process pipes are unavailable.")
    output = bytearray()
    errors = bytearray()
    flooded = threading.Event()

    def write() -> None:
        try:
            pending = memoryview(payload)
            while pending:
                count = stdin.write(pending)
                if count is None or count <= 0:
                    break
                pending = pending[count:]
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except OSError:
                pass

    def drain(stream: Any, sink: bytearray, limit: int) -> None:
        try:
            while chunk := stream.read(min(65_536, limit + 1 - len(sink))):
                sink.extend(chunk)
                if len(sink) > limit:
                    flooded.set()
                    break
        except (OSError, ValueError):
            pass

    threads = [
        threading.Thread(target=write, daemon=True),
        threading.Thread(target=drain, args=(stdout, output, MAX_RESPONSE_BYTES), daemon=True),
        threading.Thread(target=drain, args=(stderr, errors, MAX_STDERR_BYTES), daemon=True),
    ]
    for thread in threads:
        thread.start()
    try:
        while process.poll() is None:
            if flooded.is_set() or time.monotonic() > deadline:
                raise RustCoreToolboxError("Core toolbox worker exceeded its budget.")
            try:
                process.wait(timeout=min(0.02, max(0.001, deadline - time.monotonic())))
            except subprocess.TimeoutExpired:
                pass
        if process.returncode:
            raise RustCoreToolboxError("Core toolbox worker failed.")
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        for thread in threads:
            thread.join(timeout=1.0)
        for stream in (stdin, stdout, stderr):
            try:
                stream.close()
            except OSError:
                pass
    if flooded.is_set() or any(thread.is_alive() for thread in threads) or not output:
        raise RustCoreToolboxError("Core toolbox response exceeded its budget.")
    return bytes(output)


def _reject_constant(_value: str) -> Any:
    raise RustCoreToolboxError("Core toolbox response contains non-finite number.")


def _finite_float(token: str) -> float:
    value = float(token)
    if not math.isfinite(value):
        raise RustCoreToolboxError("Core toolbox response contains non-finite number.")
    return value


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise RustCoreToolboxError("Core toolbox response contains duplicate keys.")
        result[key] = value
    return result


def parse_response(raw: bytes) -> dict[str, Any]:
    if not raw or len(raw) > MAX_RESPONSE_BYTES:
        raise RustCoreToolboxError("Core toolbox response budget exceeded.")
    depth = 0
    nodes = 1
    quoted = False
    escaped = False
    for byte in raw:
        if quoted:
            if escaped:
                escaped = False
            elif byte == 92:
                escaped = True
            elif byte == 34:
                quoted = False
        elif byte == 34:
            quoted = True
        elif byte in (123, 91):
            depth += 1
            nodes += 1
        elif byte in (125, 93):
            depth -= 1
        elif byte in (44, 58):
            nodes += 1
        if depth < 0 or depth > MAX_RESPONSE_DEPTH or nodes > MAX_RESPONSE_NODES:
            raise RustCoreToolboxError("Core toolbox response nesting budget exceeded.")
    if depth != 0 or quoted:
        raise RustCoreToolboxError("Core toolbox response is malformed JSON.")
    try:
        envelope = json.loads(
            raw.decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_reject_constant,
            parse_float=_finite_float,
        )
    except RustCoreToolboxError:
        raise
    except (ValueError, UnicodeError, RecursionError):
        raise RustCoreToolboxError("Core toolbox response is invalid JSON.") from None
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustCoreToolboxError("Core toolbox response protocol mismatch.")
    return envelope


def _plain(value: Any, depth: int) -> Any:
    if depth > MAX_REQUEST_DEPTH:
        raise RustCoreToolboxError("Core toolbox request nesting budget exceeded.")
    if value is None or type(value) in (bool, str):
        return value
    if type(value) is int:
        if value < INT64_MIN or value > INT64_MAX:
            raise RustCoreToolboxError("Core toolbox request integer is out of int64 range.")
        return value
    if type(value) is float:
        if not math.isfinite(value):
            raise RustCoreToolboxError("Core toolbox request contains non-finite number.")
        return value
    if type(value) is list:
        return [_plain(item, depth + 1) for item in value]
    if isinstance(value, Mapping):
        plain: dict[str, Any] = {}
        for key, item in value.items():
            if type(key) is not str:
                raise RustCoreToolboxError("Core toolbox request object keys must be str.")
            plain[key] = _plain(item, depth + 1)
        return plain
    raise RustCoreToolboxError(
        f"Core toolbox request value of type {type(value).__name__} is not supported."
    )


def encode_request(op: str, args: Mapping[str, Any]) -> bytes:
    request = {"protocol": PROTOCOL, "op": op, "args": _plain(args, 0)}
    encoded = bytearray()
    try:
        for part in json.JSONEncoder(
            ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).iterencode(request):
            chunk = part.encode("utf-8")
            if len(encoded) + len(chunk) > MAX_REQUEST_BYTES:
                raise RustCoreToolboxError("Core toolbox request budget exceeded.")
            encoded.extend(chunk)
    except RustCoreToolboxError:
        raise
    except (TypeError, ValueError, RecursionError, UnicodeError):
        raise RustCoreToolboxError("Core toolbox request is not encodable.") from None
    return bytes(encoded)


def execute(op: str, args: Mapping[str, Any]) -> Any:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(encode_request(op, args), deadline))
    status = response.get("status")
    if status == "ok" and set(response) == {"protocol", "status", "result"}:
        return response["result"]
    if status == "raised" and set(response) == {"protocol", "status", "error"}:
        error = response["error"]
        if isinstance(error, dict) and isinstance(error.get("code"), str):
            code = error["code"]
            if _CODE.fullmatch(code):
                detail = {key: value for key, value in error.items() if key != "code"}
                raise RustCoreToolboxRaised(code, detail)
    if status == "rejected" and set(response) == {"protocol", "status", "reason"}:
        reason = response["reason"]
        if isinstance(reason, str) and _REASON.fullmatch(reason):
            raise RustCoreToolboxError(f"Core toolbox worker rejected the request: {reason}.")
    raise RustCoreToolboxError("Core toolbox worker returned an unsupported response.")


def attempt(op: str, args: Mapping[str, Any]) -> Any:
    try:
        return execute(op, args)
    except RustCoreToolboxRaised as raised:
        return raised


def unexpected(error: RustCoreToolboxRaised) -> RustCoreToolboxError:
    return RustCoreToolboxError(f"Core toolbox raised an unexpected error: {error.code}.")


def require(value: Any, kind: type | tuple[type, ...], name: str) -> Any:
    if not isinstance(value, kind) or (kind is int and isinstance(value, bool)):
        raise RustCoreToolboxError(f"Core toolbox {name} has an unexpected type.")
    return value


def require_list(value: Any, kind: type | tuple[type, ...], name: str) -> list[Any]:
    require(value, list, name)
    return [require(item, kind, f"{name}[]") for item in value]


def read_xml_text(path: str | os.PathLike[str]) -> str:
    raw = Path(path).read_bytes()
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        raise RustCoreToolboxError("Core toolbox XML input must be UTF-8 encoded.") from None
    declared = _XML_ENCODING.match(text)
    if declared and declared.group(2).strip().lower() not in {"utf-8", "utf8"}:
        raise RustCoreToolboxError("Core toolbox XML input must declare UTF-8 encoding.")
    return text


def same(left: Any, right: Any) -> bool:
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
            pending.extend((a[key], b[key]) for key in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif hasattr(a, "__dataclass_fields__"):
            pending.extend((getattr(a, name), getattr(b, name)) for name in a.__dataclass_fields__)
        elif a != b:
            return False
    return True


def _same_error(left: BaseException, right: BaseException) -> bool:
    return type(left) is type(right) and str(left) == str(right)


def dispatch(op: str, oracle: Callable[[], _T], native: Callable[[], _T]) -> _T:
    mode = configured_mode()
    if mode == "python":
        return oracle()
    if mode == "rust":
        return native()
    try:
        original = oracle()
    except Exception as python_error:
        try:
            native()
            status = "mismatch"
        except RustCoreToolboxError:
            status = "rejected"
        except Exception as rust_error:
            status = "match" if _same_error(python_error, rust_error) else "mismatch"
        _logger.info("rust_core_toolbox op=%s status=%s outcome=error", op, status)
        raise
    try:
        status = "match" if same(native(), original) else "mismatch"
    except RustCoreToolboxError:
        status = "rejected"
    except Exception:
        status = "mismatch"
    _logger.info("rust_core_toolbox op=%s status=%s outcome=value", op, status)
    return original


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustCoreToolboxError",
    "RustCoreToolboxRaised",
    "attempt",
    "configured_binary",
    "configured_mode",
    "dispatch",
    "encode_request",
    "execute",
    "parse_response",
    "read_xml_text",
    "require",
    "require_list",
    "same",
    "unexpected",
]
