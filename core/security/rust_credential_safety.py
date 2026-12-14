from __future__ import annotations

import base64
import logging
import os
import time
from collections.abc import Callable
from dataclasses import fields, is_dataclass, replace
from pathlib import Path
from typing import Any, TypeVar
from zipfile import ZipFile

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge
from core.security.credential_safety import (
    _ARCHIVE_SUFFIXES,
    _MAX_SCAN_FILE_BYTES,
    _TEXT_SUFFIXES,
    REDACTED,
    CredentialFinding,
    CredentialScanReport,
    _hash_safe_text_python,
    _report_from_json_python,
    _sanitize_json_value_python,
    _sanitize_text_python,
    _scan_artifact_python,
)

PROTOCOL = "dataviz.credential_safety.v1"
MODE_ENV = "DATAVIZ_CREDENTIAL_SAFETY_MODE"
BINARY_ENV = "DATAVIZ_CREDENTIAL_SAFETY_BINARY"
MAX_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 64
MAX_NODES = 200_000
MAX_RESPONSE_NODES = 2_000_000
MAX_TEXT_BYTES = 4 * 1024 * 1024
MAX_FILE_BYTES = _MAX_SCAN_FILE_BYTES
MAX_TOTAL_BYTES = 8 * 1024 * 1024
MAX_FILES = 4_096
MAX_WALK_ENTRIES = 65_536
TIMEOUT_SECONDS = 10.0

_KINDS = frozenset({"embedded_secret", "bearer_token", "sensitive_field"})
_SEVERITIES = frozenset({"high", "warning"})
_HEX_DIGITS = frozenset("0123456789abcdef")
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustCredentialSafetyError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_BYTES,
        MAX_BYTES,
        MAX_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_credential_safety",
    "Credential safety",
    RustCredentialSafetyError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-credential-safety", BINARY_ENV, RustCredentialSafetyError, "Credential safety",
        check_override_parents=False,
    )


def _utf8_length(value: str) -> int:
    try:
        return len(value.encode("utf-8"))
    except UnicodeError:
        raise RustCredentialSafetyError("Credential safety text contains invalid UTF-8.") from None


def _encode_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    status = envelope.get("status")
    if status == "error":
        if set(envelope) != {"protocol", "status", "code", "message"}:
            raise RustCredentialSafetyError("Credential safety error shape is invalid.")
        raise RustCredentialSafetyError("Credential safety worker rejected the request.")
    if status != "ok" or set(envelope) != {"protocol", "status", "result"}:
        raise RustCredentialSafetyError("Credential safety response shape is invalid.")
    result = envelope["result"]
    if not isinstance(result, dict):
        raise RustCredentialSafetyError("Credential safety result payload is invalid.")
    return result


def _call(operation: str, **fields_: Any) -> dict[str, Any]:
    request = {"protocol": PROTOCOL, "op": operation, **fields_}
    return parse_response(_invoke(_encode_request(request)))


def _expect_keys(result: dict[str, Any], expected: set[str]) -> None:
    if set(result) != expected:
        raise RustCredentialSafetyError("Credential safety result shape is invalid.")


def _count(value: Any) -> int:
    if type(value) is not int or value < 0:
        raise RustCredentialSafetyError("Credential safety report counter is invalid.")
    return value


def _parse_finding(raw: Any) -> CredentialFinding:
    if not isinstance(raw, dict) or set(raw) != {"kind", "severity", "source", "line", "message"}:
        raise RustCredentialSafetyError("Credential safety finding shape is invalid.")
    kind, severity, source, line, message = (
        raw["kind"],
        raw["severity"],
        raw["source"],
        raw["line"],
        raw["message"],
    )
    if kind not in _KINDS or severity not in _SEVERITIES:
        raise RustCredentialSafetyError("Credential safety finding classification is invalid.")
    if type(source) is not str or type(message) is not str:
        raise RustCredentialSafetyError("Credential safety finding text is invalid.")
    if line is not None and (type(line) is not int or line < 1):
        raise RustCredentialSafetyError("Credential safety finding line is invalid.")
    return CredentialFinding(
        kind=kind, severity=severity, source=source, line=line, message=message
    )


def _parse_report(raw: Any) -> CredentialScanReport:
    if not isinstance(raw, dict) or set(raw) != {
        "findings",
        "scanned_files",
        "redactions",
        "skipped_files",
    }:
        raise RustCredentialSafetyError("Credential safety report shape is invalid.")
    findings = raw["findings"]
    if not isinstance(findings, list):
        raise RustCredentialSafetyError("Credential safety report findings are invalid.")
    return CredentialScanReport(
        tuple(_parse_finding(item) for item in findings),
        scanned_files=_count(raw["scanned_files"]),
        redactions=_count(raw["redactions"]),
        skipped_files=_count(raw["skipped_files"]),
    )


def sanitize_text_native(
    text: Any, *, source: str = "artifact"
) -> tuple[Any, CredentialScanReport]:
    if not isinstance(text, str) or not text:
        return text, CredentialScanReport()
    if type(source) is not str:
        raise RustCredentialSafetyError("Credential safety source must be a string.")
    if _utf8_length(text) > MAX_TEXT_BYTES:
        raise RustCredentialSafetyError("Credential safety text budget exceeded.")
    result = _call("sanitize_text", text=text, source=source)
    _expect_keys(result, {"text", "report"})
    safe = result["text"]
    if type(safe) is not str:
        raise RustCredentialSafetyError("Credential safety sanitized text is invalid.")
    return (text if safe == text else safe), _parse_report(result["report"])


def _is_blank(child: Any) -> bool | None:
    try:
        return child in (None, "", False)
    except Exception:
        return None


class _Encoder:
    def __init__(self) -> None:
        self.nodes: list[Any] = []
        self.text_bytes = 0
        self.active: set[int] = set()

    def charge(self, text: str) -> None:
        self.text_bytes += _utf8_length(text)
        if self.text_bytes > MAX_TEXT_BYTES:
            raise RustCredentialSafetyError("Credential safety text budget exceeded.")

    def enter(self, container: Any) -> None:
        if id(container) in self.active:
            raise RustCredentialSafetyError("Credential safety input contains a reference cycle.")
        self.active.add(id(container))

    def encode(self, item: Any, depth: int) -> None:
        if depth > MAX_DEPTH or len(self.nodes) >= MAX_NODES:
            raise RustCredentialSafetyError("Credential safety structural budget exceeded.")
        if isinstance(item, str):
            self.charge(item)
            self.nodes.append(["s", item])
        elif isinstance(item, dict):
            self.enter(item)
            try:
                entries = list(item.items())
                keys = [str(key) for key, _ in entries]
                for key_text in keys:
                    self.charge(key_text)
                self.nodes.append(["d", keys, [_is_blank(child) for _, child in entries]])
                for _, child in entries:
                    self.encode(child, depth + 1)
            finally:
                self.active.discard(id(item))
        elif isinstance(item, (list, tuple)):
            self.enter(item)
            try:
                self.nodes.append(["l" if isinstance(item, list) else "u", len(item)])
                for child in list(item):
                    self.encode(child, depth + 1)
            finally:
                self.active.discard(id(item))
        else:
            self.nodes.append(["o"])


class _Decoder:
    def __init__(self, nodes: Any) -> None:
        if not isinstance(nodes, list):
            raise RustCredentialSafetyError("Credential safety value nodes are invalid.")
        self.nodes: list[Any] = nodes
        self.cursor = 0

    def take(self) -> list[Any]:
        if self.cursor >= len(self.nodes):
            raise RustCredentialSafetyError("Credential safety value nodes are truncated.")
        node = self.nodes[self.cursor]
        self.cursor += 1
        if not isinstance(node, list) or not node or type(node[0]) is not str:
            raise RustCredentialSafetyError("Credential safety value node is invalid.")
        return node

    def take_redaction(self) -> bool:
        if self.cursor < len(self.nodes) and self.nodes[self.cursor] == ["s", REDACTED]:
            self.cursor += 1
            return True
        return False

    def rebuild(self, original: Any) -> Any:
        node = self.take()
        tag = node[0]
        if isinstance(original, str):
            if tag != "s" or len(node) != 2 or type(node[1]) is not str:
                raise RustCredentialSafetyError("Credential safety string node is invalid.")
            return original if node[1] == original else node[1]
        if isinstance(original, dict):
            self.expect_count(node, "d", len(original))
            output: dict[Any, Any] = {}
            for key, child in list(original.items()):
                output[key] = (
                    REDACTED
                    if not isinstance(child, str) and self.take_redaction()
                    else self.rebuild(child)
                )
            return output
        if isinstance(original, (list, tuple)):
            self.expect_count(node, "l" if isinstance(original, list) else "u", len(original))
            items = [self.rebuild(child) for child in list(original)]
            return items if isinstance(original, list) else tuple(items)
        if tag != "o" or len(node) != 1:
            raise RustCredentialSafetyError("Credential safety opaque node is invalid.")
        return original

    @staticmethod
    def expect_count(node: list[Any], tag: str, length: int) -> None:
        if node[0] != tag or len(node) != 2 or type(node[1]) is not int or node[1] != length:
            raise RustCredentialSafetyError("Credential safety container node is invalid.")


def _json_call(operation: str, value: Any, source: str) -> dict[str, Any]:
    if type(source) is not str:
        raise RustCredentialSafetyError("Credential safety source must be a string.")
    encoder = _Encoder()
    encoder.encode(value, 0)
    return _call(operation, source=source, nodes=encoder.nodes)


def sanitize_json_value_native(
    value: Any, *, source: str = "artifact"
) -> tuple[Any, CredentialScanReport]:
    result = _json_call("sanitize_json_value", value, source)
    _expect_keys(result, {"nodes", "report"})
    decoder = _Decoder(result["nodes"])
    safe = decoder.rebuild(value)
    if decoder.cursor != len(decoder.nodes):
        raise RustCredentialSafetyError("Credential safety value nodes have trailing entries.")
    return safe, _parse_report(result["report"])


def report_from_json_native(value: Any, *, source: str = "artifact") -> CredentialScanReport:
    result = _json_call("report_from_json", value, source)
    _expect_keys(result, {"report"})
    return _parse_report(result["report"])


def hash_safe_text_native(text: Any) -> str:
    if not isinstance(text, str):
        raise RustCredentialSafetyError("Credential safety hash input must be a string.")
    result = _call("hash_safe_text", text=text)
    _expect_keys(result, {"digest"})
    digest = result["digest"]
    if type(digest) is not str or len(digest) != 64 or not set(digest) <= _HEX_DIGITS:
        raise RustCredentialSafetyError("Credential safety digest is invalid.")
    return digest


class _ScanBudget:
    def __init__(self) -> None:
        self.files = 0
        self.total = 0

    def admit(self, size: int) -> None:
        self.files += 1
        self.total += size
        if self.files > MAX_FILES:
            raise RustCredentialSafetyError("Credential safety file count budget exceeded.")
        if self.total > MAX_TOTAL_BYTES:
            raise RustCredentialSafetyError("Credential safety total byte budget exceeded.")


def _scan_entry(source: str, raw: bytes) -> dict[str, str]:
    if len(raw) > MAX_FILE_BYTES:
        raise RustCredentialSafetyError("Credential safety file budget exceeded.")
    _utf8_length(source)
    return {"source": source, "raw_b64": base64.b64encode(raw).decode("ascii")}


def _walk_regular_files(root: Path) -> list[Path]:
    found: list[Path] = []
    pending = [root]
    visited = 0
    while pending:
        with os.scandir(pending.pop()) as entries:
            for entry in entries:
                visited += 1
                if visited > MAX_WALK_ENTRIES:
                    raise RustCredentialSafetyError("Credential safety walk budget exceeded.")
                entry_path = Path(entry.path)
                if entry.is_symlink() or _is_junction(entry_path):
                    raise RustCredentialSafetyError(
                        "Credential safety artifact must not contain symlinks."
                    )
                if entry.is_dir(follow_symlinks=False):
                    pending.append(entry_path)
                elif entry.is_file(follow_symlinks=False):
                    found.append(entry_path)
    return found


def _collect_scan_entries(path: str | Path) -> tuple[list[dict[str, str]], int]:
    root = Path(path)
    if root.is_symlink() or _is_junction(root):
        raise RustCredentialSafetyError("Credential safety artifact must not be a symlink.")
    budget = _ScanBudget()
    entries: list[dict[str, str]] = []
    skipped = 0

    if root.is_file() and root.suffix.lower() in _ARCHIVE_SUFFIXES:
        with ZipFile(root) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                if (
                    info.file_size > MAX_FILE_BYTES
                    or Path(info.filename).suffix.lower() not in _TEXT_SUFFIXES
                ):
                    skipped += 1
                    continue
                budget.admit(info.file_size)
                entries.append(_scan_entry(info.filename, archive.read(info)))
        return entries, skipped

    is_directory = root.is_dir()
    if root.is_file():
        candidates = [root]
    elif is_directory:
        candidates = _walk_regular_files(root)
    else:
        return entries, 1

    for file_path in sorted(candidates):
        size = file_path.lstat().st_size
        if size > MAX_FILE_BYTES or file_path.suffix.lower() not in _TEXT_SUFFIXES:
            skipped += 1
            continue
        budget.admit(size)
        with file_path.open("rb") as handle:
            raw = handle.read(MAX_FILE_BYTES + 1)
        source = file_path.relative_to(root).as_posix() if is_directory else file_path.name
        entries.append(_scan_entry(source, raw))
    return entries, skipped


def scan_artifact_native(path: str | Path) -> CredentialScanReport:
    entries, skipped = _collect_scan_entries(path)
    result = _call("scan_artifact", files=entries)
    _expect_keys(result, {"report"})
    report = _parse_report(result["report"])
    return replace(report, skipped_files=report.skipped_files + skipped)


def _equal(left: Any, right: Any) -> bool:
    if left is right:
        return True
    if type(left) is not type(right):
        return False
    if isinstance(left, float):
        return left.hex() == right.hex()
    if isinstance(left, dict):
        return len(left) == len(right) and all(
            _equal(lk, rk) and _equal(left[lk], right[rk])
            for lk, rk in zip(left, right, strict=True)
        )
    if isinstance(left, (list, tuple)):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    if is_dataclass(left):
        return all(
            _equal(getattr(left, field.name), getattr(right, field.name)) for field in fields(left)
        )
    return bool(left == right)


def _dispatch(python_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), python_call, native_call, equivalent=_equal)


def sanitize_text(text: str, *, source: str = "artifact") -> tuple[str, CredentialScanReport]:
    return _dispatch(
        lambda: _sanitize_text_python(text, source=source),
        lambda: sanitize_text_native(text, source=source),
    )


def sanitize_json_value(
    value: Any, *, source: str = "artifact"
) -> tuple[Any, CredentialScanReport]:
    return _dispatch(
        lambda: _sanitize_json_value_python(value, source=source),
        lambda: sanitize_json_value_native(value, source=source),
    )


def report_from_json(value: Any, *, source: str = "artifact") -> CredentialScanReport:
    return _dispatch(
        lambda: _report_from_json_python(value, source=source),
        lambda: report_from_json_native(value, source=source),
    )


def scan_artifact(path: str | Path) -> CredentialScanReport:
    return _dispatch(lambda: _scan_artifact_python(path), lambda: scan_artifact_native(path))


def hash_safe_text(text: str) -> str:
    return _dispatch(lambda: _hash_safe_text_python(text), lambda: hash_safe_text_native(text))


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustCredentialSafetyError",
    "configured_binary",
    "configured_mode",
    "hash_safe_text",
    "hash_safe_text_native",
    "parse_response",
    "report_from_json",
    "report_from_json_native",
    "sanitize_json_value",
    "sanitize_json_value_native",
    "sanitize_text",
    "sanitize_text_native",
    "scan_artifact",
    "scan_artifact_native",
]
