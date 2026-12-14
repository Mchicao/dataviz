from __future__ import annotations

import base64
import json
import logging
import math
import os
import re
import subprocess
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from core.security.credential_safety import sanitize_text

_LOGGER = logging.getLogger(__name__)

JSON_PROTOCOL_VERSION = 1
MAX_REQUEST_BYTES = 16 * 1024 * 1024
DEFAULT_MAX_JSON_BYTES = 8 * 1024 * 1024
DEFAULT_MAX_JSON_ROWS = 100_000
DEFAULT_MAX_JSON_COLUMNS = 1_024
MAX_JSON_COLUMNS_CAP = 4_096
DEFAULT_MAX_JSON_CELLS = 2_000_000
DEFAULT_MAX_JSON_NODES = 2_000_000
DEFAULT_MAX_JSON_DEPTH = 64
MAX_JSON_DEPTH_CAP = 128
DEFAULT_MAX_JSON_STRING_BYTES = 4 * 1024 * 1024
DEFAULT_MAX_JSON_INT_BITS = 14_284
MAX_JSON_INT_DIGITS = 4_300
DEFAULT_MAX_JSON_WORK_UNITS = 4_000_000
MAX_JSON_WORK_UNITS_CAP = 8_000_000
DEFAULT_MAX_JSON_MEMORY_BYTES = 128 * 1024 * 1024
DEFAULT_MAX_JSON_OUTPUT_BYTES = 64 * 1024 * 1024
DEFAULT_JSON_DEADLINE_MS = 10_000

_INT64_MIN = -(2**63)
_INT64_MAX = 2**63 - 1
_MAX_ERROR_CHARS = 240
_BASE64_CHUNK_BYTES = 49_152

_WS_RE = re.compile(r"[ \t\r\n]*")
_PLAIN_STR_RE = re.compile(r'[^"\\\x00-\x1f]*')
_HEX4_RE = re.compile(r"[0-9a-fA-F]{4}")
_NUM_RE = re.compile(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
_DELIM_CHARS = frozenset(" \t\r\n,}]")


class RustJsonError(RuntimeError):
    pass


class RustJsonUnsupported(RustJsonError):
    pass


class RustJsonResourceError(RustJsonError):
    pass


class RustJsonValidationError(ValueError):
    pass


def redact_error_text(message: str) -> str:
    sanitized, _ = sanitize_text(message)
    cleaned = re.sub(r"\s+", " ", sanitized).strip()
    if len(cleaned) > _MAX_ERROR_CHARS:
        return cleaned[: _MAX_ERROR_CHARS - 3] + "..."
    return cleaned or "JSON ingest failed."


@dataclass(frozen=True)
class RustJsonConfig:
    mode: str = "python"
    binary: Path | None = None
    timeout_seconds: float = float(DEFAULT_JSON_DEADLINE_MS) / 1000.0
    max_bytes: int = DEFAULT_MAX_JSON_BYTES
    max_rows: int = DEFAULT_MAX_JSON_ROWS
    max_columns: int = DEFAULT_MAX_JSON_COLUMNS
    max_cells: int = DEFAULT_MAX_JSON_CELLS
    max_nodes: int = DEFAULT_MAX_JSON_NODES
    max_depth: int = DEFAULT_MAX_JSON_DEPTH
    max_string_bytes: int = DEFAULT_MAX_JSON_STRING_BYTES
    max_int_bits: int = DEFAULT_MAX_JSON_INT_BITS
    max_work_units: int = DEFAULT_MAX_JSON_WORK_UNITS
    max_memory_bytes: int = DEFAULT_MAX_JSON_MEMORY_BYTES
    max_output_bytes: int = DEFAULT_MAX_JSON_OUTPUT_BYTES
    deadline_ms: int = DEFAULT_JSON_DEADLINE_MS

    def __post_init__(self) -> None:
        if self.mode not in {"python", "shadow", "rust"}:
            raise ValueError("JSON ingest mode must be python, shadow or rust.")
        if not math.isfinite(self.timeout_seconds) or not 0 < self.timeout_seconds <= 30:
            raise ValueError("JSON ingest timeout must be within (0, 30] seconds.")
        if self.binary is not None and not self.binary.is_absolute():
            raise ValueError("JSON ingest binary must be an absolute server-owned path.")
        if type(self.max_bytes) is not int or not 1 <= self.max_bytes <= DEFAULT_MAX_JSON_BYTES:
            raise ValueError("JSON ingest max_bytes is out of bounds.")
        if type(self.max_rows) is not int or not 0 <= self.max_rows <= DEFAULT_MAX_JSON_ROWS:
            raise ValueError("JSON ingest max_rows is out of bounds.")
        if type(self.max_columns) is not int or not 1 <= self.max_columns <= MAX_JSON_COLUMNS_CAP:
            raise ValueError("JSON ingest max_columns is out of bounds.")
        if type(self.max_cells) is not int or not 0 <= self.max_cells <= DEFAULT_MAX_JSON_CELLS:
            raise ValueError("JSON ingest max_cells is out of bounds.")
        if type(self.max_nodes) is not int or not 1 <= self.max_nodes <= DEFAULT_MAX_JSON_NODES:
            raise ValueError("JSON ingest max_nodes is out of bounds.")
        if type(self.max_depth) is not int or not 1 <= self.max_depth <= MAX_JSON_DEPTH_CAP:
            raise ValueError("JSON ingest max_depth is out of bounds.")
        if (
            type(self.max_string_bytes) is not int
            or not 1 <= self.max_string_bytes <= DEFAULT_MAX_JSON_BYTES
        ):
            raise ValueError("JSON ingest max_string_bytes is out of bounds.")
        if (
            type(self.max_int_bits) is not int
            or not 1 <= self.max_int_bits <= DEFAULT_MAX_JSON_INT_BITS
        ):
            raise ValueError("JSON ingest max_int_bits is out of bounds.")
        if (
            type(self.max_work_units) is not int
            or not 1 <= self.max_work_units <= MAX_JSON_WORK_UNITS_CAP
        ):
            raise ValueError("JSON ingest max_work_units is out of bounds.")
        if (
            type(self.max_memory_bytes) is not int
            or not 256 <= self.max_memory_bytes <= DEFAULT_MAX_JSON_MEMORY_BYTES
        ):
            raise ValueError("JSON ingest max_memory_bytes is out of bounds.")
        if (
            type(self.max_output_bytes) is not int
            or not 128 <= self.max_output_bytes <= DEFAULT_MAX_JSON_OUTPUT_BYTES
        ):
            raise ValueError("JSON ingest max_output_bytes is out of bounds.")
        if type(self.deadline_ms) is not int or not 1 <= self.deadline_ms <= 30_000:
            raise ValueError("JSON ingest deadline_ms is out of bounds.")

    @classmethod
    def from_environment(cls) -> RustJsonConfig:
        binary = os.environ.get("DATAVIZ_JSON_INGEST_BINARY")
        return cls(
            mode=os.environ.get("DATAVIZ_JSON_INGEST_MODE", "python"),
            binary=Path(binary) if binary else None,
        )


@dataclass(frozen=True)
class PreparedJsonData:
    columns: tuple[str, ...]
    column_types: tuple[str, ...]
    row_count: int
    column_values: tuple[list[Any], ...]


class _BoundedByteSink:
    def __init__(self, limit: int) -> None:
        self._limit = limit
        self._buf = bytearray()

    def write(self, data: bytes) -> None:
        if len(self._buf) + len(data) > self._limit:
            raise RustJsonResourceError("JSON ingest request byte budget exceeded.")
        self._buf.extend(data)

    def finish(self) -> bytes:
        return bytes(self._buf)


def _limits_payload(config: RustJsonConfig) -> dict[str, int]:
    return {
        "max_bytes": config.max_bytes,
        "max_rows": config.max_rows,
        "max_columns": config.max_columns,
        "max_cells": config.max_cells,
        "max_nodes": config.max_nodes,
        "max_depth": config.max_depth,
        "max_string_bytes": config.max_string_bytes,
        "max_int_bits": config.max_int_bits,
        "max_work_units": config.max_work_units,
        "max_memory_bytes": config.max_memory_bytes,
        "max_output_bytes": config.max_output_bytes,
        "deadline_ms": config.deadline_ms,
    }


def _preflight_json_bytes(raw_bytes: bytes, config: RustJsonConfig) -> None:
    input_len = len(raw_bytes)
    if input_len > config.max_bytes:
        raise RustJsonResourceError("JSON exceeds the import byte budget.")
    encoded_b64_len = ((input_len + 2) // 3) * 4
    if encoded_b64_len + 512 > MAX_REQUEST_BYTES:
        raise RustJsonResourceError("JSON ingest request byte budget exceeded.")
    if raw_bytes.startswith(b"\xef\xbb\xbf"):
        raise RustJsonValidationError("invalid JSON: unexpected UTF-8 BOM")
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise RustJsonValidationError("JSON file is not valid UTF-8") from exc

    work_units = max(1, (input_len + 63) // 64)
    if work_units > config.max_work_units:
        raise RustJsonResourceError("JSON exceeds the import work budget.")
    memory_bytes = input_len
    if memory_bytes > config.max_memory_bytes:
        raise RustJsonResourceError("JSON exceeds the import memory budget.")

    nodes = 0
    started = time.monotonic()
    deadline_secs = config.deadline_ms / 1000.0
    max_nodes = config.max_nodes
    max_work = config.max_work_units
    max_mem = config.max_memory_bytes
    max_string_bytes = config.max_string_bytes
    max_depth = config.max_depth
    max_int_bits = config.max_int_bits
    text_len = len(text)

    def check_deadline() -> None:
        if time.monotonic() - started >= deadline_secs:
            raise RustJsonResourceError("JSON exceeds the import time budget.")

    def charge_work(units: int) -> None:
        nonlocal work_units
        work_units += units
        if work_units > max_work:
            raise RustJsonResourceError("JSON exceeds the import work budget.")
        if work_units % 1024 == 0:
            check_deadline()

    def admit_memory(extra: int) -> None:
        nonlocal memory_bytes
        memory_bytes += extra
        if memory_bytes > max_mem:
            raise RustJsonResourceError("JSON exceeds the import memory budget.")

    def admit_node(extra_mem: int) -> None:
        nonlocal nodes
        nodes += 1
        if nodes > max_nodes:
            raise RustJsonResourceError("JSON exceeds the import node budget.")
        admit_memory(extra_mem)
        charge_work(1)

    def admit_pending(pending: int, additional: int) -> None:
        total_pending = pending + additional
        if nodes + total_pending > max_nodes:
            raise RustJsonResourceError("JSON exceeds the import node budget.")
        if memory_bytes + total_pending * 64 > max_mem:
            raise RustJsonResourceError("JSON exceeds the import memory budget.")

    def skip_ws(pos: int) -> int:
        match = _WS_RE.match(text, pos)
        return match.end() if match is not None else pos

    def scan_string(pos: int) -> tuple[str, int]:
        if pos >= text_len or text[pos] != '"':
            raise RustJsonValidationError("invalid JSON: expected string")
        pos += 1
        parts: list[str] = []
        utf8_bytes = 0
        while pos < text_len:
            plain = _PLAIN_STR_RE.match(text, pos)
            if plain is not None and plain.end() > pos:
                chunk = plain.group(0)
                chunk_bytes = len(chunk) if chunk.isascii() else len(chunk.encode("utf-8"))
                utf8_bytes += chunk_bytes
                if utf8_bytes > max_string_bytes:
                    raise RustJsonResourceError("JSON string exceeds the import string byte budget.")
                parts.append(chunk)
                pos = plain.end()
            if pos >= text_len:
                break
            ch = text[pos]
            if ch == '"':
                pos += 1
                return "".join(parts), pos
            if ord(ch) < 0x20:
                raise RustJsonValidationError("invalid JSON: unescaped control character")
            if ch == "\\":
                pos += 1
                if pos >= text_len:
                    raise RustJsonValidationError("invalid JSON: unterminated escape")
                esc = text[pos]
                pos += 1
                if esc in {'"', "\\", "/"}:
                    decoded = esc
                elif esc == "b":
                    decoded = "\b"
                elif esc == "f":
                    decoded = "\f"
                elif esc == "n":
                    decoded = "\n"
                elif esc == "r":
                    decoded = "\r"
                elif esc == "t":
                    decoded = "\t"
                elif esc == "u":
                    m1 = _HEX4_RE.match(text, pos)
                    if m1 is None:
                        raise RustJsonValidationError("invalid JSON: incomplete unicode escape")
                    code = int(m1.group(0), 16)
                    pos += 4
                    if 0xD800 <= code <= 0xDBFF:
                        if text[pos : pos + 2] != "\\u":
                            raise RustJsonValidationError("JSON contains an unpaired UTF-16 surrogate.")
                        pos += 2
                        m2 = _HEX4_RE.match(text, pos)
                        if m2 is None:
                            raise RustJsonValidationError("invalid JSON: incomplete unicode escape")
                        low = int(m2.group(0), 16)
                        if not 0xDC00 <= low <= 0xDFFF:
                            raise RustJsonValidationError("JSON contains an unpaired UTF-16 surrogate.")
                        pos += 4
                        cp = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00))
                        decoded = chr(cp)
                    elif 0xDC00 <= code <= 0xDFFF:
                        raise RustJsonValidationError("JSON contains an unpaired UTF-16 surrogate.")
                    else:
                        decoded = chr(code)
                else:
                    raise RustJsonValidationError("invalid JSON: invalid escape sequence")
                dec_bytes = 1 if ord(decoded) < 0x80 else len(decoded.encode("utf-8"))
                utf8_bytes += dec_bytes
                if utf8_bytes > max_string_bytes:
                    raise RustJsonResourceError("JSON string exceeds the import string byte budget.")
                parts.append(decoded)
                continue
        raise RustJsonValidationError("invalid JSON: unterminated string")

    def scan_scalar_nonstring(pos: int) -> tuple[int, int]:
        if text.startswith("true", pos):
            return pos + 4, 16
        if text.startswith("false", pos):
            return pos + 5, 16
        if text.startswith("null", pos):
            return pos + 4, 16
        for kw in ("NaN", "Infinity", "-Infinity"):
            if text.startswith(kw, pos):
                after = pos + len(kw)
                if after == text_len or text[after] in _DELIM_CHARS:
                    raise RustJsonUnsupported("non-finite JSON number is unsupported in native ingest")
        m_num = _NUM_RE.match(text, pos)
        if m_num is None:
            raise RustJsonValidationError("invalid JSON: malformed number")
        token = m_num.group(0)
        end = m_num.end()
        if "." in token or "e" in token or "E" in token:
            try:
                val = float(token)
            except ValueError as exc:
                raise RustJsonValidationError("invalid JSON: malformed float") from exc
            if not math.isfinite(val):
                raise RustJsonUnsupported("non-finite JSON number is unsupported in native ingest")
            return end, 16
        digits = token[1:] if token.startswith("-") else token
        trimmed = digits.lstrip("0")
        if trimmed:
            if len(trimmed) > MAX_JSON_INT_DIGITS:
                raise RustJsonResourceError("JSON integer exceeds bit budget.")
            min_bits = ((len(trimmed) - 1) * 332_192) // 100_000 + 1
            if min_bits > max_int_bits:
                raise RustJsonResourceError("JSON integer exceeds bit budget.")
            bits = int(trimmed).bit_length()
            if bits > max_int_bits:
                raise RustJsonResourceError("JSON integer exceeds bit budget.")
        if -(2**63) <= (int(token) if len(trimmed) <= 20 else 2**64) <= 2**63 - 1:
            return end, 16
        return end, 24 + len(token)

    def scan_nested_container(pos: int) -> int:
        if 3 > max_depth:
            raise RustJsonResourceError("JSON exceeds the import nesting depth budget.")
        admit_pending(0, 1)
        admit_node(48)
        first = text[pos]
        pos += 1
        frames: list[list[Any]] = [
            ["[" if first == "[" else "{", 0, None if first == "[" else set()]
        ]
        while frames:
            frame = frames[-1]
            is_array = frame[0] == "["
            need_comma = frame[1] > 0
            close_ch = "]" if is_array else "}"
            pos = skip_ws(pos)
            if pos >= text_len:
                raise RustJsonValidationError("invalid JSON: unterminated container")
            if text[pos] == close_ch:
                pos += 1
                frames.pop()
                charge_work(1)
                continue
            if need_comma:
                if text[pos] != ",":
                    raise RustJsonValidationError("invalid JSON: expected comma")
                pos += 1
            if not is_array:
                pos = skip_ws(pos)
                key, pos = scan_string(pos)
                key_len = len(key) if key.isascii() else len(key.encode("utf-8"))
                admit_node(24 + key_len)
                if key in frame[2]:
                    raise RustJsonUnsupported("duplicate JSON object key is unsupported in native ingest")
                frame[2].add(key)
                pos = skip_ws(pos)
                if pos >= text_len or text[pos] != ":":
                    raise RustJsonValidationError("invalid JSON: expected colon")
                pos += 1
            frame[1] += 1
            pos = skip_ws(pos)
            if pos >= text_len:
                raise RustJsonValidationError("invalid JSON: expected value")
            ch = text[pos]
            if ch == "{" or ch == "[":
                next_depth = 2 + len(frames) + 1
                if next_depth > max_depth:
                    raise RustJsonResourceError("JSON exceeds the import nesting depth budget.")
                admit_pending(len(frames), 1)
                admit_node(48)
                pos += 1
                frames.append(["[" if ch == "[" else "{", 0, None if ch == "[" else set()])
            elif ch == '"':
                val_str, pos = scan_string(pos)
                val_len = len(val_str) if val_str.isascii() else len(val_str.encode("utf-8"))
                admit_node(24 + val_len)
                charge_work(1)
            else:
                pos, mem_cost = scan_scalar_nonstring(pos)
                admit_node(mem_cost)
                charge_work(1)
        return pos

    pos = skip_ws(0)
    if pos >= text_len:
        raise RustJsonValidationError("invalid JSON: empty document")
    if text[pos] != "[":
        raise RustJsonValidationError("root JSON must be an array of objects")
    if 1 > max_depth:
        raise RustJsonResourceError("JSON exceeds the import nesting depth budget.")
    admit_node(32)
    pos += 1

    columns_seen: set[str] = set()
    row_count = 0
    parsed_cells = 0

    pos = skip_ws(pos)
    if pos < text_len and text[pos] == "]":
        pos += 1
    else:
        while True:
            pos = skip_ws(pos)
            if pos >= text_len:
                raise RustJsonValidationError("invalid JSON: unterminated root array")
            if text[pos] != "{":
                raise RustJsonValidationError(f"element {row_count} is not a JSON object")
            if row_count >= config.max_rows:
                raise RustJsonResourceError("JSON exceeds the import row budget.")
            if 2 > max_depth:
                raise RustJsonResourceError("JSON exceeds the import nesting depth budget.")
            admit_node(48)
            pos += 1

            row_seen: set[str] = set()
            pos = skip_ws(pos)
            if pos < text_len and text[pos] == "}":
                pos += 1
            else:
                while True:
                    pos = skip_ws(pos)
                    key, pos = scan_string(pos)
                    key_len = len(key) if key.isascii() else len(key.encode("utf-8"))
                    admit_node(24 + key_len)
                    if key in row_seen:
                        raise RustJsonUnsupported("duplicate JSON object key is unsupported in native ingest")
                    row_seen.add(key)
                    pos = skip_ws(pos)
                    if pos >= text_len or text[pos] != ":":
                        raise RustJsonValidationError("invalid JSON: expected colon")
                    pos += 1

                    if key not in columns_seen:
                        if len(columns_seen) >= config.max_columns:
                            raise RustJsonResourceError("JSON exceeds the import column budget.")
                        projected_cells = (row_count + 1) * (len(columns_seen) + 1)
                        if projected_cells > config.max_cells:
                            raise RustJsonResourceError("JSON exceeds the import cell budget.")
                        admit_memory(64 + key_len + row_count * 16)
                        columns_seen.add(key)

                    parsed_cells += 1
                    if parsed_cells > config.max_cells:
                        raise RustJsonResourceError("JSON exceeds the import cell budget.")

                    pos = skip_ws(pos)
                    if pos >= text_len:
                        raise RustJsonValidationError("invalid JSON: expected value")
                    val_ch = text[pos]
                    if val_ch == "{" or val_ch == "[":
                        pos = scan_nested_container(pos)
                    elif val_ch == '"':
                        val_str, pos = scan_string(pos)
                        val_len = len(val_str) if val_str.isascii() else len(val_str.encode("utf-8"))
                        admit_node(24 + val_len)
                    else:
                        pos, mem_cost = scan_scalar_nonstring(pos)
                        admit_node(mem_cost)

                    pos = skip_ws(pos)
                    if pos >= text_len:
                        raise RustJsonValidationError("invalid JSON: expected comma or object end")
                    if text[pos] == ",":
                        pos += 1
                    elif text[pos] == "}":
                        pos += 1
                        break
                    else:
                        raise RustJsonValidationError("invalid JSON: expected comma or object end")

            row_count += 1
            if row_count * len(columns_seen) > config.max_cells:
                raise RustJsonResourceError("JSON exceeds the import cell budget.")

            pos = skip_ws(pos)
            if pos >= text_len:
                raise RustJsonValidationError("invalid JSON: expected comma or array end")
            if text[pos] == ",":
                pos += 1
            elif text[pos] == "]":
                pos += 1
                break
            else:
                raise RustJsonValidationError("invalid JSON: expected comma or array end")

    pos = skip_ws(pos)
    if pos < text_len:
        raise RustJsonValidationError("invalid JSON: trailing data")
    check_deadline()


def _encode_prepare_request_streaming(
    raw_bytes: bytes,
    *,
    include_values: bool,
    config: RustJsonConfig,
) -> bytes:
    limits_bytes = json.dumps(
        _limits_payload(config),
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
    ).encode("utf-8")
    inc_bytes = b"true" if include_values else b"false"
    sink = _BoundedByteSink(MAX_REQUEST_BYTES)
    sink.write(
        b'{"protocol":1,"op":"prepare_json","json_version":1,"include_values":'
        + inc_bytes
        + b',"limits":'
        + limits_bytes
        + b',"body_base64":"'
    )
    view = memoryview(raw_bytes)
    for offset in range(0, len(view), _BASE64_CHUNK_BYTES):
        chunk = view[offset : offset + _BASE64_CHUNK_BYTES]
        sink.write(base64.b64encode(chunk))
    sink.write(b'"}')
    return sink.finish()


def _invoke(payload: bytes, config: RustJsonConfig) -> bytes:
    binary = config.binary
    if (
        binary is None
        or not binary.is_absolute()
        or binary.is_symlink()
        or not binary.is_file()
        or (os.name == "nt" and binary.suffix.lower() != ".exe")
    ):
        raise RustJsonError("JSON ingest server binary is unavailable.")
    if len(payload) > MAX_REQUEST_BYTES:
        raise RustJsonResourceError("JSON ingest request byte budget exceeded.")
    environment = {
        key: os.environ[key]
        for key in ("SystemRoot", "WINDIR", "TEMP", "TMP")
        if key in os.environ
    }
    output: list[bytes] = []
    try:
        process = subprocess.Popen(
            [str(binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            shell=False,
            bufsize=0,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
    except OSError as exc:
        raise RustJsonError("JSON ingest worker could not start.") from exc
    assert process.stdin is not None and process.stdout is not None
    stdin, stdout = process.stdin, process.stdout

    def write_input() -> None:
        try:
            remaining = memoryview(payload)
            while remaining:
                written = stdin.write(remaining)
                if written is None or written <= 0:
                    break
                remaining = remaining[written:]
        except (OSError, ValueError):
            pass
        finally:
            stdin.close()

    def read_output() -> None:
        buffer = bytearray()
        try:
            while chunk := stdout.read(min(65_536, config.max_output_bytes + 1 - len(buffer))):
                buffer.extend(chunk)
                if len(buffer) > config.max_output_bytes:
                    process.kill()
                    break
        except (OSError, ValueError):
            pass
        finally:
            output.append(bytes(buffer))

    writer = threading.Thread(target=write_input, daemon=True)
    reader = threading.Thread(target=read_output, daemon=True)
    writer.start()
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=config.timeout_seconds)
    except subprocess.TimeoutExpired:
        timed_out = True
    finally:
        if process.poll() is None:
            process.kill()
        process.wait()
        writer.join(timeout=1)
        reader.join(timeout=1)
        stdin.close()
        stdout.close()
    if timed_out or writer.is_alive() or reader.is_alive():
        raise RustJsonResourceError("JSON ingest deadline exceeded.")
    if not output or len(output[0]) > config.max_output_bytes:
        raise RustJsonResourceError("JSON ingest output byte budget exceeded.")
    if process.returncode != 0:
        raise RustJsonError("JSON ingest failed.")
    return output[0]


def _reject_constant(token: str) -> Any:
    raise ValueError(f"Unexpected JSON constant: {token}")


def _strict_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj: dict[str, Any] = {}
    for key, value in pairs:
        if key in obj:
            raise ValueError("Duplicate JSON object key.")
        obj[key] = value
    return obj


def _parse_prepare_response(
    raw: bytes,
    *,
    include_values: bool,
    config: RustJsonConfig,
) -> PreparedJsonData:
    if len(raw) > config.max_output_bytes:
        raise RustJsonResourceError("JSON ingest output byte budget exceeded.")
    try:
        result = json.loads(raw, object_pairs_hook=_strict_object, parse_constant=_reject_constant)
    except (TypeError, ValueError, RecursionError, UnicodeError) as exc:
        raise RustJsonError("JSON ingest returned an invalid response.") from exc
    if not isinstance(result, dict) or type(result.get("protocol")) is not int or result["protocol"] != 1:
        raise RustJsonError("JSON ingest returned an invalid response.")
    status = result.get("status")
    message = result.get("message")
    text = redact_error_text(message) if isinstance(message, str) and message else "JSON ingest failed."
    if status == "budget":
        raise RustJsonResourceError(text)
    if status == "unsupported":
        raise RustJsonUnsupported(text)
    if status == "invalid":
        if result.get("code") == "protocol_invalid":
            raise RustJsonError(text)
        raise RustJsonValidationError(text)
    if status != "ok":
        raise RustJsonError("JSON ingest returned an invalid status.")

    expected_keys = {
        "protocol",
        "status",
        "op",
        "json_version",
        "columns",
        "column_types",
        "row_count",
        "column_values",
    }
    if set(result) != expected_keys:
        raise RustJsonError("JSON ingest returned an invalid response envelope.")
    if result["op"] != "prepare_json" or type(result["json_version"]) is not int or result["json_version"] != JSON_PROTOCOL_VERSION:
        raise RustJsonError("JSON ingest returned an invalid response version.")

    raw_columns = result["columns"]
    raw_types = result["column_types"]
    row_count = result["row_count"]
    raw_col_values = result["column_values"]

    if (
        not isinstance(raw_columns, list)
        or not isinstance(raw_types, list)
        or len(raw_columns) != len(raw_types)
        or len(raw_columns) > config.max_columns
    ):
        raise RustJsonError("JSON ingest returned an invalid schema.")
    seen_cols: set[str] = set()
    for col in raw_columns:
        if type(col) is not str or col in seen_cols:
            raise RustJsonError("JSON ingest returned invalid column names.")
        seen_cols.add(col)
    for ty in raw_types:
        if type(ty) is not str or ty not in {"string", "boolean", "integer", "float"}:
            raise RustJsonError("JSON ingest returned invalid column types.")
    if type(row_count) is not int or not 0 <= row_count <= config.max_rows:
        raise RustJsonError("JSON ingest returned an invalid row count.")
    if row_count * len(raw_columns) > config.max_cells:
        raise RustJsonResourceError("JSON exceeds the import cell budget.")

    if not include_values:
        if raw_col_values != []:
            raise RustJsonError("JSON ingest returned unexpected column values.")
        return PreparedJsonData(
            columns=tuple(raw_columns),
            column_types=tuple(raw_types),
            row_count=row_count,
            column_values=(),
        )

    if not isinstance(raw_col_values, list) or len(raw_col_values) != len(raw_columns):
        raise RustJsonError("JSON ingest returned mismatched column values.")

    decoded_columns: list[list[Any]] = []
    for neutral, raw_col in zip(raw_types, raw_col_values, strict=True):
        if not isinstance(raw_col, list) or len(raw_col) != row_count:
            raise RustJsonError("JSON ingest returned ragged column values.")
        decoded_col: list[Any] = []
        if neutral == "string":
            for cell in raw_col:
                if cell is not None and type(cell) is not str:
                    raise RustJsonError("JSON ingest returned invalid string cell.")
                decoded_col.append(cell)
        elif neutral == "boolean":
            for cell in raw_col:
                if cell is not None and type(cell) is not bool:
                    raise RustJsonError("JSON ingest returned invalid boolean cell.")
                decoded_col.append(cell)
        elif neutral == "integer":
            for cell in raw_col:
                if cell is None:
                    decoded_col.append(None)
                    continue
                if type(cell) is not str:
                    raise RustJsonError("JSON ingest returned invalid integer cell.")
                try:
                    val = int(cell)
                except ValueError as exc:
                    raise RustJsonError("JSON ingest returned invalid integer cell.") from exc
                if not _INT64_MIN <= val <= _INT64_MAX or str(val) != cell:
                    raise RustJsonError("JSON ingest returned out-of-range integer cell.")
                decoded_col.append(val)
        elif neutral == "float":
            for cell in raw_col:
                if cell is None:
                    decoded_col.append(None)
                    continue
                if type(cell) is not float or not math.isfinite(cell):
                    raise RustJsonError("JSON ingest returned invalid float cell.")
                decoded_col.append(cell)
        decoded_columns.append(decoded_col)

    return PreparedJsonData(
        columns=tuple(raw_columns),
        column_types=tuple(raw_types),
        row_count=row_count,
        column_values=tuple(decoded_columns),
    )


def _independent_canonical_scalar(value: Any) -> Any:
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, str):
        return value
    if isinstance(value, int):
        if _INT64_MIN <= value <= _INT64_MAX:
            return value
        return str(value)
    if isinstance(value, float):
        return value
    if isinstance(value, (dict, list)):
        return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return str(value)


def _independent_infer_type(values: list[Any]) -> str:
    non_null = [value for value in values if value is not None]
    if not non_null:
        return "string"
    if all(isinstance(value, bool) for value in non_null):
        return "boolean"
    if all(isinstance(value, int) for value in non_null):
        return "integer"
    if all(isinstance(value, (int, float)) for value in non_null):
        return "float"
    return "string"


def _independent_convert_scalar(value: Any, neutral: str) -> Any:
    if value is None:
        return None
    if neutral == "string":
        if isinstance(value, str):
            return value
        if isinstance(value, bool):
            return "true" if value else "false"
        return str(value)
    if neutral == "boolean":
        return bool(value)
    if neutral == "integer":
        return int(value)
    if neutral == "float":
        return float(value)
    return value


def _verify_prepare_response(
    raw_bytes: bytes,
    prepared: PreparedJsonData,
    *,
    include_values: bool,
) -> None:
    try:
        records = json.loads(
            raw_bytes.decode("utf-8"),
            object_pairs_hook=_strict_object,
            parse_constant=_reject_constant,
        )
    except (ValueError, UnicodeError, RecursionError) as exc:
        raise RustJsonError("JSON ingest verification failed on source bytes.") from exc
    if not isinstance(records, list) or any(not isinstance(item, dict) for item in records):
        raise RustJsonError("JSON ingest verification failed on source structure.")

    exp_columns: list[str] = []
    seen: set[str] = set()
    for record in records:
        for key in record:
            if key not in seen:
                seen.add(key)
                exp_columns.append(key)

    if prepared.columns != tuple(exp_columns) or prepared.row_count != len(records):
        raise RustJsonError("JSON ingest returned mismatched columns or row count.")

    col_raw: list[list[Any]] = [[] for _ in exp_columns]
    for record in records:
        for idx, col_name in enumerate(exp_columns):
            col_raw[idx].append(_independent_canonical_scalar(record.get(col_name)))

    exp_types = tuple(_independent_infer_type(col) for col in col_raw)
    if prepared.column_types != exp_types:
        raise RustJsonError("JSON ingest returned mismatched column types.")

    if not include_values:
        return

    if len(prepared.column_values) != len(exp_columns):
        raise RustJsonError("JSON ingest returned mismatched value columns.")
    for neutral, raw_col, got_col in zip(exp_types, col_raw, prepared.column_values, strict=True):
        if len(got_col) != len(raw_col):
            raise RustJsonError("JSON ingest returned mismatched column length.")
        for raw_val, got_val in zip(raw_col, got_col, strict=True):
            exp_val = _independent_convert_scalar(raw_val, neutral)
            if exp_val is None or got_val is None:
                if exp_val is not got_val:
                    raise RustJsonError("JSON ingest returned mismatched null cell.")
                continue
            if type(exp_val) is not type(got_val):
                raise RustJsonError("JSON ingest returned mismatched cell type.")
            if neutral == "float":
                if got_val != exp_val or math.copysign(1.0, got_val) != math.copysign(1.0, exp_val):
                    raise RustJsonError("JSON ingest returned mismatched float cell.")
            elif got_val != exp_val:
                raise RustJsonError("JSON ingest returned mismatched scalar cell.")


def prepare_json_native(
    raw_bytes: bytes,
    *,
    include_values: bool,
    config: RustJsonConfig,
) -> PreparedJsonData:
    if not isinstance(raw_bytes, (bytes, bytearray)):
        raise TypeError("JSON body must be bytes.")
    raw = bytes(raw_bytes)
    _preflight_json_bytes(raw, config)
    request_bytes = _encode_prepare_request_streaming(
        raw,
        include_values=include_values,
        config=config,
    )
    response_bytes = _invoke(request_bytes, config)
    prepared = _parse_prepare_response(
        response_bytes,
        include_values=include_values,
        config=config,
    )
    _verify_prepare_response(raw, prepared, include_values=include_values)
    return prepared


def _shadow_results_equal(left: PreparedJsonData, right: PreparedJsonData) -> bool:
    if (
        left.columns != right.columns
        or left.column_types != right.column_types
        or left.row_count != right.row_count
        or len(left.column_values) != len(right.column_values)
    ):
        return False
    for neutral, l_col, r_col in zip(
        left.column_types, left.column_values, right.column_values, strict=True
    ):
        if len(l_col) != len(r_col):
            return False
        for lv, rv in zip(l_col, r_col, strict=True):
            if lv is None or rv is None:
                if lv is not rv:
                    return False
                continue
            if type(lv) is not type(rv) or lv != rv:
                return False
            if neutral == "float" and math.copysign(1.0, lv) != math.copysign(1.0, rv):
                return False
    return True


def prepare_json_with_mode(
    raw_bytes: bytes,
    *,
    include_values: bool,
    python_oracle: Callable[[bytes, bool], PreparedJsonData],
    config: RustJsonConfig | None = None,
) -> PreparedJsonData:
    resolved = RustJsonConfig.from_environment() if config is None else config
    if resolved.mode == "python":
        return python_oracle(raw_bytes, include_values)
    if resolved.mode == "rust":
        return prepare_json_native(raw_bytes, include_values=include_values, config=resolved)

    py_result: PreparedJsonData | None = None
    py_exc: BaseException | None = None
    try:
        py_result = python_oracle(raw_bytes, include_values)
    except BaseException as exc:
        py_exc = exc

    shadow_status = "ok"
    try:
        rust_result = prepare_json_native(
            raw_bytes,
            include_values=include_values,
            config=resolved,
        )
    except RustJsonUnsupported:
        shadow_status = "unsupported"
    except (RustJsonError, RustJsonValidationError):
        shadow_status = "failed"
    else:
        if py_exc is not None or py_result is None or not _shadow_results_equal(py_result, rust_result):
            shadow_status = "mismatch"

    _LOGGER.info("json_ingest_shadow status=%s include_values=%s", shadow_status, include_values)

    if py_exc is not None:
        raise py_exc
    assert py_result is not None
    return py_result
