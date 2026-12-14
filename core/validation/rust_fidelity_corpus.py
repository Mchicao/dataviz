from __future__ import annotations

import base64
import logging
import math
import os
import stat
import time
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.fidelity_corpus.v1"
MODE_ENV = "DATAVIZ_FIDELITY_CORPUS_MODE"
BINARY_ENV = "DATAVIZ_FIDELITY_CORPUS_BINARY"
MAX_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 64
MAX_NODES = 200_000
MAX_STRING = 16_384
MAX_FILES = 4_096
MAX_ITEMS = 8_192
TIMEOUT_SECONDS = 10.0

_STATUSES = frozenset({"observed", "missing", "blocked", "not_evaluated"})
_FIDELITY_FIELDS = frozenset(
    {"axes", "colors", "layout", "filters", "actions", "timings", "dom", "cpu", "heap"}
)
_DIMENSIONS = frozenset({"numeric", "semantic", "visual", "interactive", "operational"})
_REPORT_KEYS = frozenset(
    {
        "schema_version",
        "corpus_id",
        "scope_complete",
        "acceptance",
        "accepted",
        "corpus_status",
        "demo_count",
        "visual_count",
        "counts",
        "fidelity_counts",
        "visuals",
        "dimension_counts",
        "observations",
        "blockers",
    }
)
_logger = logging.getLogger(__name__)


class RustFidelityCorpusError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_BYTES,
        MAX_BYTES,
        MAX_DEPTH,
        MAX_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_fidelity_corpus",
    "Fidelity corpus",
    RustFidelityCorpusError,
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
        "dataviz-fidelity-corpus", BINARY_ENV, RustFidelityCorpusError, "Fidelity corpus",
        check_override_parents=False,
    )


def _check_string(value: str) -> None:
    if len(value) > MAX_STRING:
        raise RustFidelityCorpusError("Fidelity corpus string budget exceeded.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustFidelityCorpusError("Fidelity corpus string contains invalid UTF-8.") from None
    if len(encoded) > MAX_STRING:
        raise RustFidelityCorpusError("Fidelity corpus string byte budget exceeded.")


def _bounded_normalize(root: Any) -> Any:
    if not isinstance(root, Mapping):
        raise RustFidelityCorpusError("Fidelity corpus manifest must be a mapping.")
    count = 0
    active: set[int] = set()

    def walk(node: Any, depth: int) -> Any:
        nonlocal count
        count += 1
        if count > MAX_NODES or depth > MAX_DEPTH:
            raise RustFidelityCorpusError("Fidelity corpus structural budget exceeded.")
        if node is None or type(node) is bool:
            return node
        if type(node) is int:
            if node.bit_length() > 3398:
                raise RustFidelityCorpusError("Fidelity corpus integer budget exceeded.")
            return node
        if type(node) is float:
            if not math.isfinite(node):
                raise RustFidelityCorpusError("Fidelity corpus scalar must be finite.")
            return node
        if type(node) is str:
            _check_string(node)
            return node
        if isinstance(node, list):
            nid = id(node)
            if nid in active:
                raise RustFidelityCorpusError("Fidelity corpus input contains a reference cycle.")
            if len(node) > MAX_ITEMS or len(node) > MAX_NODES - count:
                raise RustFidelityCorpusError("Fidelity corpus list budget exceeded.")
            active.add(nid)
            try:
                return [walk(item, depth + 1) for item in node]
            finally:
                active.discard(nid)
        if isinstance(node, Mapping):
            nid = id(node)
            if nid in active:
                raise RustFidelityCorpusError("Fidelity corpus input contains a reference cycle.")
            if len(node) > MAX_ITEMS or len(node) > MAX_NODES - count:
                raise RustFidelityCorpusError("Fidelity corpus mapping budget exceeded.")
            active.add(nid)
            try:
                result: dict[str, Any] = {}
                for key, value in node.items():
                    if type(key) is not str:
                        raise RustFidelityCorpusError("Fidelity corpus keys must be strings.")
                    _check_string(key)
                    result[key] = walk(value, depth + 1)
                return result
            finally:
                active.discard(nid)
        raise RustFidelityCorpusError("Fidelity corpus value type is unsupported.")

    return walk(root, 0)


def _candidate_paths(manifest: Mapping[str, Any]) -> list[str]:
    candidates: list[str] = []
    demos = manifest.get("demos")
    if not isinstance(demos, list):
        return candidates
    for demo in demos:
        if not isinstance(demo, Mapping):
            continue
        source = demo.get("source")
        if isinstance(source, Mapping):
            raw_source_path = source.get("path")
            if isinstance(raw_source_path, str):
                candidates.append(raw_source_path)
        visuals = demo.get("visuals")
        if not isinstance(visuals, list):
            continue
        for visual in visuals:
            if not isinstance(visual, Mapping):
                continue
            checks = visual.get("checks")
            if not isinstance(checks, Mapping):
                continue
            for check in checks.values():
                if not isinstance(check, Mapping):
                    continue
                evidence = check.get("evidence")
                if isinstance(evidence, Mapping):
                    raw_evidence_path = evidence.get("path")
                    if isinstance(raw_evidence_path, str):
                        candidates.append(raw_evidence_path)
    return candidates


def _collect_files(manifest: Mapping[str, Any], root: Path) -> dict[str, dict[str, Any]]:
    files: dict[str, dict[str, Any]] = {}
    resolved_root = root.resolve()
    total_file_bytes = 0
    for raw_path in _candidate_paths(manifest):
        if not raw_path.strip() or "\x00" in raw_path:
            continue
        if raw_path.startswith(("/", "\\")):
            continue
        rel = Path(raw_path)
        if rel.is_absolute() or rel.drive or rel.root or ".." in rel.parts:
            continue
        rel_key = rel.as_posix()
        if rel_key in files:
            continue
        if len(files) >= MAX_FILES:
            raise RustFidelityCorpusError("Fidelity corpus file count budget exceeded.")
        cur = root
        traversed_missing = False
        for part in rel.parts:
            cur = cur / part
            if cur.is_symlink() or _is_junction(cur):
                raise RustFidelityCorpusError(
                    "Fidelity corpus artifact must not traverse symlinks."
                )
            try:
                cur.lstat()
            except OSError:
                traversed_missing = True
                break
        if traversed_missing:
            files[rel_key] = {"is_file": False, "raw_b64": None}
            continue
        resolved = root / rel
        try:
            st = resolved.lstat()
        except OSError:
            files[rel_key] = {"is_file": False, "raw_b64": None}
            continue
        if stat.S_ISLNK(st.st_mode) or _is_junction(resolved):
            raise RustFidelityCorpusError("Fidelity corpus artifact must not be a symlink.")
        if not stat.S_ISREG(st.st_mode):
            files[rel_key] = {"is_file": False, "raw_b64": None}
            continue
        try:
            resolved_file = resolved.resolve(strict=True)
        except OSError:
            files[rel_key] = {"is_file": False, "raw_b64": None}
            continue
        if not resolved_file.is_relative_to(resolved_root):
            raise RustFidelityCorpusError("Fidelity corpus artifact escapes corpus root.")
        if st.st_size > MAX_FILE_BYTES:
            raise RustFidelityCorpusError("Fidelity corpus artifact exceeds file budget.")
        try:
            with resolved.open("rb") as stream:
                raw_bytes = stream.read(MAX_FILE_BYTES + 1)
        except OSError:
            files[rel_key] = {"is_file": False, "raw_b64": None}
            continue
        if len(raw_bytes) > MAX_FILE_BYTES:
            raise RustFidelityCorpusError("Fidelity corpus artifact exceeds file budget.")
        total_file_bytes += len(raw_bytes)
        if total_file_bytes > MAX_BYTES:
            raise RustFidelityCorpusError("Fidelity corpus total artifact budget exceeded.")
        files[rel_key] = {
            "is_file": True,
            "raw_b64": base64.b64encode(raw_bytes).decode("ascii"),
        }
    return files


def _build_request(manifest: Mapping[str, Any], *, root: Path | None) -> bytes:
    normalized_manifest = _bounded_normalize(manifest)
    files_payload = _collect_files(normalized_manifest, Path(root)) if root is not None else {}
    request = {
        "protocol": PROTOCOL,
        "manifest": normalized_manifest,
        "has_root": root is not None,
        "files": files_payload,
    }
    return _BRIDGE.encode(request)


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    status = envelope.get("status")
    if status == "error":
        if set(envelope) != {"protocol", "status", "code", "message"}:
            raise RustFidelityCorpusError("Fidelity corpus error shape is invalid.")
        code = envelope["code"]
        message = envelope["message"]
        if code == "invalid_input" and type(message) is str:
            raise ValueError(message)
        raise RustFidelityCorpusError("Fidelity corpus worker rejected the request.")
    if status != "ok" or set(envelope) != {"protocol", "status", "report"}:
        raise RustFidelityCorpusError("Fidelity corpus response shape is invalid.")
    report = envelope["report"]
    if not isinstance(report, dict):
        raise RustFidelityCorpusError("Fidelity corpus report payload is invalid.")
    return report


def _verify_report(report: dict[str, Any], manifest: Mapping[str, Any]) -> dict[str, Any]:
    if set(report) != _REPORT_KEYS:
        raise RustFidelityCorpusError("Fidelity corpus report schema mismatch.")
    if report["schema_version"] != "2.0.0":
        raise RustFidelityCorpusError("Fidelity corpus report schema_version mismatch.")
    if report["corpus_id"] != manifest.get("corpus_id"):
        raise RustFidelityCorpusError("Fidelity corpus report corpus_id mismatch.")
    scope_complete = report["scope_complete"]
    if type(scope_complete) is not bool or scope_complete is not manifest.get("scope_complete"):
        raise RustFidelityCorpusError("Fidelity corpus report scope_complete mismatch.")
    acceptance = report["acceptance"]
    if acceptance != manifest.get("acceptance") or acceptance not in {
        "blocked",
        "not_evaluated",
        "accepted",
    }:
        raise RustFidelityCorpusError("Fidelity corpus report acceptance mismatch.")
    accepted = report["accepted"]
    if type(accepted) is not bool or accepted != (acceptance == "accepted"):
        raise RustFidelityCorpusError("Fidelity corpus report accepted flag mismatch.")
    if report["corpus_status"] not in _STATUSES:
        raise RustFidelityCorpusError("Fidelity corpus report corpus_status invalid.")
    if report["demo_count"] != 3 or type(report["visual_count"]) is not int:
        raise RustFidelityCorpusError("Fidelity corpus report counts invalid.")
    visuals = report["visuals"]
    if not isinstance(visuals, list) or len(visuals) != report["visual_count"]:
        raise RustFidelityCorpusError("Fidelity corpus report visuals count mismatch.")
    counts = report["counts"]
    if (
        not isinstance(counts, dict)
        or set(counts) != _STATUSES
        or any(type(v) is not int or v < 0 for v in counts.values())
        or sum(counts.values()) != report["visual_count"]
    ):
        raise RustFidelityCorpusError("Fidelity corpus report counts breakdown invalid.")
    fidelity_counts = report["fidelity_counts"]
    if not isinstance(fidelity_counts, dict) or set(fidelity_counts) != _FIDELITY_FIELDS:
        raise RustFidelityCorpusError("Fidelity corpus report fidelity_counts invalid.")
    dimension_counts = report["dimension_counts"]
    if not isinstance(dimension_counts, dict) or set(dimension_counts) != _DIMENSIONS:
        raise RustFidelityCorpusError("Fidelity corpus report dimension_counts invalid.")
    if not isinstance(report["observations"], list) or not isinstance(report["blockers"], list):
        raise RustFidelityCorpusError("Fidelity corpus report observations/blockers invalid.")
    if accepted and report["blockers"]:
        raise RustFidelityCorpusError("Fidelity corpus accepted report must have no blockers.")
    if not accepted and not report["blockers"]:
        raise RustFidelityCorpusError("Fidelity corpus non-accepted report requires blockers.")
    return report


def _equal(left: Any, right: Any) -> bool:
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return list(left) == list(right) and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def validate_native(manifest: Mapping[str, Any], *, root: Path | None = None) -> dict[str, Any]:
    payload = _build_request(manifest, root=root)
    report = parse_response(_invoke(payload))
    return _verify_report(report, manifest)


def dispatch(manifest: Mapping[str, Any], *, root: Path | None = None) -> dict[str, Any]:
    from core.validation.fidelity_corpus import _validate_fidelity_corpus_python

    return _BRIDGE.dispatch(
        configured_mode(),
        lambda: _validate_fidelity_corpus_python(manifest, root=root),
        lambda: validate_native(manifest, root=root),
        equivalent=_equal,
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustFidelityCorpusError",
    "configured_binary",
    "configured_mode",
    "dispatch",
    "parse_response",
    "validate_native",
]
