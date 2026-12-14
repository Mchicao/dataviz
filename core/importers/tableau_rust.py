from __future__ import annotations

import json
import logging
import math
import os
import subprocess
import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.contracts.provenance import OriginKind, ProvenanceRecord
from core.contracts.source_ast import SourceAST

if TYPE_CHECKING:
    from core.importers.tableau import TableauImporter, TableauPackage

ENGINE_ENV = "DATAVIZ_TABLEAU_IMPORT_ENGINE"
BINARY_ENV = "DATAVIZ_TABLEAU_RUST_IMPORTER_PATH"
PROTOCOL = "dataviz.tableau_import.v1"
MAX_XML_BYTES = 16 * 1024 * 1024
MAX_REQUEST_BYTES = MAX_XML_BYTES * 6 + 65536
MAX_OUTPUT_BYTES = 64 * 1024 * 1024
_REJECTION_CODES = frozenset(
    {
        "io",
        "input_limit",
        "invalid_request",
        "invalid_xml",
        "unsafe_xml",
        "depth_limit",
        "scalar_limit",
        "node_limit",
        "attribute_limit",
        "traversal_limit",
        "output_limit",
        "invalid_identity",
        "identity_limit",
        "duplicate_identity",
        "unsupported_literal",
        "unsupported_structure",
        "unsupported_encoding",
        "conflicting_bindings",
        "invalid_numeric",
        "internal",
    }
)
logger = logging.getLogger(__name__)


class RustImportFailed(RuntimeError):
    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(f"Rust Tableau import failed: {code}")


@dataclass(frozen=True)
class ImportOutcome:
    mode: str
    engine: str
    status: str
    reason: str | None = None
    differences: int = 0

    def as_log(self) -> dict[str, Any]:
        return {
            "mode": self.mode,
            "engine": self.engine,
            "status": self.status,
            "reason": self.reason,
            "differences": self.differences,
        }


def configured_binary() -> Path:
    raw = os.environ.get(BINARY_ENV, "").strip()
    if not raw:
        raise RustImportFailed("binary_not_configured")
    path = Path(raw)
    if not path.is_absolute():
        raise RustImportFailed("binary_path_not_absolute")
    if path.suffix.lower() in {".bat", ".cmd", ".ps1"}:
        raise RustImportFailed("binary_not_executable")
    if not path.is_file():
        raise RustImportFailed("binary_missing")
    return path


def run_bounded(
    command: Sequence[str],
    input_bytes: bytes,
    *,
    timeout_seconds: float = 60.0,
    max_output_bytes: int = MAX_OUTPUT_BYTES,
) -> bytes:
    if len(input_bytes) > MAX_REQUEST_BYTES:
        raise RustImportFailed("input_limit")
    if timeout_seconds <= 0 or max_output_bytes <= 0:
        raise ValueError("Process limits must be positive")
    root = os.environ.get("SYSTEMROOT")
    environment = {"SYSTEMROOT": root} if os.name == "nt" and root else {}
    try:
        process = subprocess.Popen(
            list(command),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
            close_fds=True,
        )
    except OSError:
        raise RustImportFailed("spawn_failed") from None
    stdout, stdin = process.stdout, process.stdin
    if stdout is None or stdin is None:
        process.kill()
        process.wait(timeout=5)
        raise RustImportFailed("spawn_failed")
    chunks: list[bytes] = []
    overflow = threading.Event()

    def feed() -> None:
        try:
            stdin.write(input_bytes)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stdin.close()
            except (OSError, ValueError):
                pass

    def drain() -> None:
        size = 0
        try:
            while block := stdout.read(64 * 1024):
                size += len(block)
                if size > max_output_bytes:
                    overflow.set()
                    process.kill()
                    return
                chunks.append(block)
        except (OSError, ValueError):
            return

    reader = threading.Thread(target=drain, name="tableau-rust-stdout", daemon=True)
    writer = threading.Thread(target=feed, name="tableau-rust-stdin", daemon=True)
    deadline = time.monotonic() + timeout_seconds
    reader.start()
    writer.start()
    try:
        reader.join(max(0.0, deadline - time.monotonic()))
        if reader.is_alive():
            raise RustImportFailed("timeout")
        if overflow.is_set():
            raise RustImportFailed("output_limit")
        try:
            returncode = process.wait(timeout=max(0.0, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            raise RustImportFailed("timeout") from None
        if returncode != 0:
            raise RustImportFailed("exit_status")
        return b"".join(chunks)
    finally:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            logger.error("tableau_rust_reap_timeout")
        writer.join(5)
        reader.join(5)
        if not reader.is_alive():
            stdout.close()


def parse_envelope(output: bytes) -> SourceAST:
    if len(output) > MAX_OUTPUT_BYTES:
        raise RustImportFailed("output_limit")
    try:
        envelope = json.loads(output)
    except (ValueError, RecursionError):
        raise RustImportFailed("malformed_output") from None
    if not isinstance(envelope, dict) or envelope.get("protocol") != PROTOCOL:
        raise RustImportFailed("protocol")
    if envelope.get("status") == "rejected":
        if (
            set(envelope) != {"protocol", "status", "code"}
            or not isinstance(envelope.get("code"), str)
            or envelope["code"] not in _REJECTION_CODES
        ):
            raise RustImportFailed("protocol")
        raise RustImportFailed(envelope["code"])
    if envelope.get("status") != "ok" or set(envelope) != {"protocol", "status", "source_ast"}:
        raise RustImportFailed("protocol")
    try:
        payload = envelope["source_ast"]
        if not isinstance(payload, dict) or set(payload) != {
            "schema_version",
            "origin_kind",
            "root",
            "provenance",
            "metadata",
        }:
            raise ValueError
        document = SourceAST.from_dict(payload)
        if document.origin_kind is not OriginKind.TABLEAU:
            raise ValueError
        if document.to_dict() != payload:
            raise ValueError
        return document
    except (ValueError, TypeError, KeyError, AttributeError, RecursionError):
        raise RustImportFailed("invalid_source_ast") from None


def import_with_rust(binary: Path, importer: TableauImporter, package: TableauPackage) -> SourceAST:
    from core.importers.tableau import _sanitize_workbook_path

    try:
        with package.workbook_path.open("rb") as handle:
            xml_bytes = handle.read(MAX_XML_BYTES + 1)
    except OSError:
        raise RustImportFailed("io") from None
    if len(xml_bytes) > MAX_XML_BYTES:
        raise RustImportFailed("input_limit")
    try:
        xml = xml_bytes.decode("utf-8-sig")
    except UnicodeDecodeError:
        raise RustImportFailed("unsupported_encoding") from None
    provenance = ProvenanceRecord(
        artifact_path=_sanitize_workbook_path(importer.source_path, importer.workspace_root),
        artifact_hash=package.artifact_hash,
        origin=OriginKind.TABLEAU.value,
    )
    request = {
        "protocol": PROTOCOL,
        "xml": xml,
        "workbook_name": importer.source_path.stem,
        "source_name": importer.source_path.name,
        "provenance": provenance.model_dump(),
    }
    document = parse_envelope(
        run_bounded(
            [str(binary)],
            json.dumps(request, ensure_ascii=False, allow_nan=False).encode("utf-8"),
        )
    )
    if document.provenance != provenance or document.metadata != {
        "source_name": importer.source_path.name
    }:
        raise RustImportFailed("provenance_mismatch")
    return document


def difference_count(left: Any, right: Any) -> int:
    count = 0
    pending = [(left, right)]
    visits = 0
    while pending:
        visits += 1
        if visits > 2_000_000:
            raise RustImportFailed("comparison_limit")
        a, b = pending.pop()
        if type(a) is not type(b):
            count += 1
        elif isinstance(a, dict):
            count += len(a.keys() ^ b.keys())
            pending.extend((a[key], b[key]) for key in a.keys() & b.keys())
        elif isinstance(a, list):
            count += abs(len(a) - len(b))
            pending.extend(zip(a, b, strict=False))
        elif isinstance(a, float) and a == b == 0.0:
            count += math.copysign(1.0, a) != math.copysign(1.0, b)
        elif a != b:
            count += 1
    return count


def dispatch_import(
    importer: TableauImporter,
    package: TableauPackage,
    python_import: Callable[[TableauPackage], SourceAST],
) -> tuple[SourceAST, ImportOutcome]:
    mode = os.environ.get(ENGINE_ENV, "python").strip().lower() or "python"
    if mode not in {"python", "shadow", "rust"}:
        raise ValueError(f"{ENGINE_ENV} must be python, shadow or rust")
    if mode == "python":
        return python_import(package), ImportOutcome(mode, "python", "selected")
    if mode == "rust":
        document = import_with_rust(configured_binary(), importer, package)
        outcome = ImportOutcome(mode, "rust", "selected")
    else:
        document = python_import(package)
        try:
            binary = configured_binary()
        except RustImportFailed as exc:
            outcome = ImportOutcome(mode, "python", "skipped", exc.code)
        else:
            try:
                candidate = import_with_rust(binary, importer, package)
                differences = difference_count(document.to_dict(), candidate.to_dict())
                outcome = ImportOutcome(
                    mode,
                    "python",
                    "match" if differences == 0 else "mismatch",
                    differences=differences,
                )
            except RustImportFailed as exc:
                outcome = ImportOutcome(mode, "python", "rejected", exc.code)
    logger.info("tableau_import_engine", extra={"tableau_import": outcome.as_log()})
    return document, outcome
