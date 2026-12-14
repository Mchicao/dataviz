from __future__ import annotations

import json
import logging
import os
import subprocess
import threading
import time
from collections.abc import Sequence
from dataclasses import dataclass, field
from enum import StrEnum
from pathlib import Path
from typing import Any

from core.contracts.source_ast import SourceAST

ENGINE_ENV = "DATAVIZ_POWERBI_IMPORT_ENGINE"
BINARY_ENV = "DATAVIZ_POWERBI_RUST_IMPORTER_PATH"
PROTOCOL = "dataviz.powerbi_import.v1"
DEFAULT_TIMEOUT_SECONDS = 120.0
DEFAULT_MAX_OUTPUT_BYTES = 128 * 1024 * 1024
MAX_REPORTED_PATHS = 8
MAX_COMPARED_VALUES = 1_000_000
_READ_CHUNK_BYTES = 64 * 1024
_REAP_SECONDS = 5.0
_REJECTION_CODES = frozenset(
    {"io", "input_limit", "unsafe_entry", "invalid_input", "sensitive_input", "unsupported"}
)
_STRUCTURAL_KEYS = frozenset(
    {
        "schema_version",
        "origin_kind",
        "root",
        "provenance",
        "metadata",
        "node_id",
        "kind",
        "origin_tag",
        "name",
        "attributes",
        "raw_payload",
        "children",
        "artifact_path",
        "artifact_hash",
        "hash_algorithm",
        "origin",
        "source_name",
        "data_sources",
    }
)

logger = logging.getLogger("core.importers.powerbi.rust_engine")


class ImportEngine(StrEnum):
    PYTHON = "python"
    SHADOW = "shadow"
    RUST = "rust"


class RustImporterUnavailable(RuntimeError):
    def __init__(self, code: str) -> None:
        super().__init__(f"Rust Power BI importer is not available: {code}")
        self.code = code


class RustImportFailed(RuntimeError):
    def __init__(
        self, code: str, returncode: int | None = None, output: bytes = b""
    ) -> None:
        super().__init__(f"Rust Power BI importer failed: {code}")
        self.code = code
        self.returncode = returncode
        self.output = output


@dataclass(frozen=True)
class RustImport:
    document: SourceAST | None
    rejection: str | None = None


@dataclass(frozen=True)
class ImportOutcome:
    mode: ImportEngine
    engine: str
    status: str
    reason: str | None = None
    differences: int = 0
    paths: tuple[str, ...] = field(default_factory=tuple)

    def as_log(self) -> dict[str, Any]:
        return {
            "mode": self.mode.value,
            "engine": self.engine,
            "status": self.status,
            "reason": self.reason,
            "differences": self.differences,
            "paths": list(self.paths),
        }


def configured_engine() -> ImportEngine:
    raw = os.environ.get(ENGINE_ENV, "").strip().lower()
    if not raw:
        return ImportEngine.SHADOW
    try:
        return ImportEngine(raw)
    except ValueError as exc:
        raise ValueError(f"{ENGINE_ENV} must be one of python, shadow or rust") from exc


def binary_configured() -> bool:
    return bool(os.environ.get(BINARY_ENV, "").strip())


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    if not raw:
        raise RustImporterUnavailable("binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise RustImporterUnavailable("binary_path_not_absolute")
    if not path.is_file():
        raise RustImporterUnavailable("binary_missing")
    return path


def _child_environment() -> dict[str, str]:
    root = os.environ.get("SYSTEMROOT")
    return {"SYSTEMROOT": root} if os.name == "nt" and root else {}


def run_bounded(
    command: Sequence[str],
    *,
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
    input_bytes: bytes | None = None,
) -> bytes:
    try:
        process = subprocess.Popen(
            list(command),
            stdin=subprocess.DEVNULL if input_bytes is None else subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=_child_environment(),
            close_fds=True,
        )
    except OSError as exc:
        raise RustImportFailed("spawn_failed") from exc
    chunks: list[bytes] = []
    overflow = threading.Event()
    stdout = process.stdout
    stdin = process.stdin
    if stdout is None or (input_bytes is not None and stdin is None):
        process.kill()
        process.wait(timeout=_REAP_SECONDS)
        raise RustImportFailed("spawn_failed")

    def feed() -> None:
        if stdin is None or input_bytes is None:
            return
        try:
            stdin.write(input_bytes)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

    writer = threading.Thread(target=feed, name="powerbi-rust-import-stdin", daemon=True)

    def drain() -> None:
        size = 0
        try:
            while block := stdout.read(_READ_CHUNK_BYTES):
                size += len(block)
                if size > max_output_bytes:
                    overflow.set()
                    process.kill()
                    return
                chunks.append(block)
        except (OSError, ValueError):
            return

    reader = threading.Thread(target=drain, name="powerbi-rust-import-stdout", daemon=True)
    deadline = time.monotonic() + timeout_seconds
    reader.start()
    writer.start()
    try:
        reader.join(timeout_seconds)
        if reader.is_alive():
            raise RustImportFailed("timeout")
        if overflow.is_set():
            raise RustImportFailed("output_limit")
        try:
            returncode = process.wait(timeout=max(deadline - time.monotonic(), 0.0))
        except subprocess.TimeoutExpired as exc:
            raise RustImportFailed("timeout") from exc
        if returncode != 0:
            raise RustImportFailed("exit_status", returncode=returncode, output=b"".join(chunks))
        return b"".join(chunks)
    finally:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=_REAP_SECONDS)
        except subprocess.TimeoutExpired:
            logger.error("powerbi_rust_import_reap_timeout")
        writer.join(_REAP_SECONDS)
        reader.join(_REAP_SECONDS)
        if not reader.is_alive():
            stdout.close()


def import_with_rust(
    binary: Path,
    source: Path,
    workspace: Path,
    *,
    timeout_seconds: float = DEFAULT_TIMEOUT_SECONDS,
    max_output_bytes: int = DEFAULT_MAX_OUTPUT_BYTES,
) -> RustImport:
    output = run_bounded(
        [str(binary), str(source), str(workspace.resolve())],
        timeout_seconds=timeout_seconds,
        max_output_bytes=max_output_bytes,
    )
    return parse_envelope(output)


def parse_envelope(output: bytes) -> RustImport:
    try:
        envelope = json.loads(output)
    except (ValueError, RecursionError) as exc:
        raise RustImportFailed("malformed_output") from exc
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustImportFailed("protocol")
    status = envelope.get("status")
    if status == "unsupported":
        code = envelope.get("code")
        if code not in _REJECTION_CODES or set(envelope) != {"protocol", "status", "code"}:
            raise RustImportFailed("protocol")
        return RustImport(document=None, rejection=str(code))
    if status != "ok" or set(envelope) != {"protocol", "status", "source_ast"}:
        raise RustImportFailed("protocol")
    payload = envelope["source_ast"]
    if not isinstance(payload, dict):
        raise RustImportFailed("protocol")
    try:
        return RustImport(document=SourceAST.from_dict(payload))
    except (TypeError, ValueError, KeyError, RecursionError) as exc:
        raise RustImportFailed("invalid_source_ast") from exc


def canonical_json(document: SourceAST) -> str:
    return json.dumps(
        document.to_dict(),
        sort_keys=True,
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
    )


def _redacted(path: tuple[str | int, ...]) -> str:
    return "/".join(
        str(part) if isinstance(part, int) or part in _STRUCTURAL_KEYS else "*" for part in path
    )


def redacted_differences(expected: Any, actual: Any) -> tuple[int, tuple[str, ...]]:
    count = 0
    paths: list[str] = []
    visited = 0
    pending: list[tuple[tuple[str | int, ...], Any, Any]] = [((), expected, actual)]

    def record(path: tuple[str | int, ...], detail: str) -> None:
        nonlocal count
        count += 1
        if len(paths) < MAX_REPORTED_PATHS:
            paths.append(f"{_redacted(path) or '/'}:{detail}")

    while pending:
        visited += 1
        if visited > MAX_COMPARED_VALUES:
            record((), "comparison_limit")
            break
        path, left, right = pending.pop()
        if type(left) is not type(right):
            record(path, f"type:{type(left).__name__}!={type(right).__name__}")
        elif isinstance(left, dict):
            for key in sorted(left.keys() - right.keys()):
                record((*path, key), "missing_in_rust")
            for key in sorted(right.keys() - left.keys()):
                record((*path, key), "extra_in_rust")
            pending.extend(
                ((*path, key), left[key], right[key])
                for key in sorted(left.keys() & right.keys(), reverse=True)
            )
        elif isinstance(left, list):
            if len(left) != len(right):
                record(path, f"length:{len(left)}!={len(right)}")
            pending.extend(
                ((*path, index), item, right[index])
                for index, item in enumerate(left[: len(right)])
            )
        elif left != right:
            record(path, "value")
    return count, tuple(sorted(paths))


__all__ = [
    "BINARY_ENV",
    "ENGINE_ENV",
    "PROTOCOL",
    "ImportEngine",
    "ImportOutcome",
    "RustImport",
    "RustImportFailed",
    "RustImporterUnavailable",
    "binary_configured",
    "canonical_json",
    "configured_binary",
    "configured_engine",
    "import_with_rust",
    "parse_envelope",
    "redacted_differences",
    "run_bounded",
]
