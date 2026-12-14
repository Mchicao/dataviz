from __future__ import annotations

import logging
import os
import stat
import time
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

PROTOCOL = "dataviz.static_semantic_audit.v1"
MODE_ENV = "DATAVIZ_STATIC_SEMANTIC_AUDIT_MODE"
BINARY_ENV = "DATAVIZ_STATIC_SEMANTIC_AUDIT_BINARY"
MAX_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 12 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 32
MAX_NODES = 200_000
MAX_FILES = 4_096
MAX_PATH_BYTES = 16_384
TIMEOUT_SECONDS = 10.0

_SUMMARY_KEYS = frozenset({"tables", "objects", "expressionReferences", "relationships"})
_COUNT_REPORT_KEYS = frozenset({"ok", "evidence", "errors", "limits"})
_FULL_REPORT_KEYS = frozenset({"ok", "evidence", "model", "summary", "errors", "limits"})
_logger = logging.getLogger(__name__)


class RustStaticSemanticAuditError(ValueError):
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
    "rust_static_semantic_audit",
    "Static semantic audit",
    RustStaticSemanticAuditError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable.", Failure.RESPONSE_UNSUPPORTED: "{label} response shape is invalid."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-static-semantic-audit", BINARY_ENV, RustStaticSemanticAuditError, "Static semantic audit",
        check_override_parents=False,
    )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    rel = path.relative_to(anchor)
    cur = anchor
    if cur.is_symlink() or _is_junction(cur):
        raise RustStaticSemanticAuditError("Static semantic audit must not traverse symlinks.")
    for part in rel.parts:
        cur = cur / part
        if cur.is_symlink() or _is_junction(cur):
            raise RustStaticSemanticAuditError("Static semantic audit must not traverse symlinks.")


def _read_bounded_tmdl(
    path: Path,
    anchor: Path,
    root: Path,
    cache: dict[Path, str],
    total_bytes: list[int],
    total_files: list[int],
) -> str:
    raw_path_str = str(path)
    if len(raw_path_str.encode("utf-8")) > MAX_PATH_BYTES:
        raise RustStaticSemanticAuditError("Static semantic audit path budget exceeded.")
    _check_no_symlink_chain(path, anchor)
    try:
        st = path.lstat()
    except OSError:
        raise RustStaticSemanticAuditError(
            "Static semantic audit failed to stat model file."
        ) from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path) or not stat.S_ISREG(st.st_mode):
        raise RustStaticSemanticAuditError(
            "Static semantic audit requires regular non-symlink TMDL files."
        )
    try:
        resolved_file = path.resolve(strict=True)
    except OSError:
        raise RustStaticSemanticAuditError(
            "Static semantic audit failed to resolve model file."
        ) from None
    if not resolved_file.is_relative_to(root):
        raise RustStaticSemanticAuditError(
            "Static semantic audit model file escapes migration root."
        )
    if path in cache:
        return cache[path]
    total_files[0] += 1
    if total_files[0] > MAX_FILES:
        raise RustStaticSemanticAuditError("Static semantic audit file count budget exceeded.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustStaticSemanticAuditError("Static semantic audit file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError:
        raise RustStaticSemanticAuditError(
            "Static semantic audit failed to read model file."
        ) from None
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustStaticSemanticAuditError("Static semantic audit file exceeds byte budget.")
    total_bytes[0] += len(raw_bytes)
    if total_bytes[0] > MAX_TOTAL_FILE_BYTES:
        raise RustStaticSemanticAuditError("Static semantic audit total file budget exceeded.")
    try:
        decoded = raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        raise RustStaticSemanticAuditError(
            "Static semantic audit TMDL file must be valid UTF-8."
        ) from None
    text = decoded.replace("\r\n", "\n").replace("\r", "\n")
    cache[path] = text
    return text


def _collect_tmdl_entries(
    paths: list[Path],
    anchor: Path,
    root: Path,
    cache: dict[Path, str],
    total_bytes: list[int],
    total_files: list[int],
) -> list[dict[str, str]]:
    if len(paths) > MAX_FILES:
        raise RustStaticSemanticAuditError("Static semantic audit file count budget exceeded.")
    entries: list[dict[str, str]] = []
    for path in paths:
        content = _read_bounded_tmdl(path, anchor, root, cache, total_bytes, total_files)
        entries.append({"path": str(path), "content": content})
    return entries


def _build_request(migration_root: str | Path) -> tuple[bytes, int, str]:
    if not isinstance(migration_root, (str, Path)) or "\x00" in str(migration_root):
        raise RustStaticSemanticAuditError(
            "Static semantic audit migration_root must be a valid path."
        )
    try:
        root = Path(migration_root).resolve()
    except OSError:
        raise RustStaticSemanticAuditError(
            "Static semantic audit failed to resolve migration_root."
        ) from None
    semantic_models = [path for path in root.glob("*.SemanticModel") if path.is_dir()]
    model_count = len(semantic_models)
    model_path = ""
    table_files: list[dict[str, str]] = []
    all_tmdl_files: list[dict[str, str]] = []
    if model_count == 1:
        model_dir = semantic_models[0]
        if model_dir.is_symlink() or _is_junction(model_dir):
            raise RustStaticSemanticAuditError(
                "Static semantic audit model directory must not be a symlink."
            )
        model_path = str(model_dir)
        if len(model_path.encode("utf-8")) > MAX_PATH_BYTES:
            raise RustStaticSemanticAuditError("Static semantic audit model path budget exceeded.")
        definition_dir = model_dir / "definition"
        if definition_dir.is_symlink() or _is_junction(definition_dir):
            raise RustStaticSemanticAuditError(
                "Static semantic audit definition directory must not be a symlink."
            )
        tables_dir = definition_dir / "tables"
        if tables_dir.is_symlink() or _is_junction(tables_dir):
            raise RustStaticSemanticAuditError(
                "Static semantic audit tables directory must not be a symlink."
            )
        cache: dict[Path, str] = {}
        total_bytes = [0]
        total_files = [0]
        if tables_dir.is_dir():
            table_paths = sorted(tables_dir.glob("*.tmdl"))
            table_files = _collect_tmdl_entries(
                table_paths, tables_dir, root, cache, total_bytes, total_files
            )
        if definition_dir.is_dir():
            all_paths = sorted(definition_dir.rglob("*.tmdl"))
            all_tmdl_files = _collect_tmdl_entries(
                all_paths, definition_dir, root, cache, total_bytes, total_files
            )
    request = {
        "protocol": PROTOCOL,
        "semantic_model_count": model_count,
        "model_path": model_path,
        "table_files": table_files,
        "all_tmdl_files": all_tmdl_files,
    }
    return _BRIDGE.encode(request), model_count, model_path


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    if envelope.get("status") != "ok":
        _BRIDGE.rejected(envelope)
    if set(envelope) != {"protocol", "status", "report"}:
        raise RustStaticSemanticAuditError("Static semantic audit response shape is invalid.")
    report = envelope["report"]
    if not isinstance(report, dict):
        raise RustStaticSemanticAuditError("Static semantic audit report payload is invalid.")
    return report


def _verify_report(
    report: dict[str, Any],
    model_count: int,
    model_path: str,
) -> dict[str, Any]:
    if report.get("evidence") != "static_tmdl_only":
        raise RustStaticSemanticAuditError("Static semantic audit report evidence mismatch.")
    limits = report.get("limits")
    if not isinstance(limits, list) or not all(type(item) is str for item in limits):
        raise RustStaticSemanticAuditError("Static semantic audit report limits invalid.")
    errors = report.get("errors")
    if not isinstance(errors, list) or not all(isinstance(item, dict) for item in errors):
        raise RustStaticSemanticAuditError("Static semantic audit report errors invalid.")
    ok = report.get("ok")
    if type(ok) is not bool:
        raise RustStaticSemanticAuditError("Static semantic audit report ok flag invalid.")
    if model_count != 1:
        if set(report) != _COUNT_REPORT_KEYS or ok is not False:
            raise RustStaticSemanticAuditError(
                "Static semantic audit model count report schema mismatch."
            )
        if errors != [{"code": "SEMANTIC_MODEL_COUNT", "actual": model_count}]:
            raise RustStaticSemanticAuditError("Static semantic audit model count error mismatch.")
        return report
    if set(report) != _FULL_REPORT_KEYS or ok is not (len(errors) == 0):
        raise RustStaticSemanticAuditError("Static semantic audit report schema mismatch.")
    if report.get("model") != model_path:
        raise RustStaticSemanticAuditError("Static semantic audit report model path mismatch.")
    summary = report.get("summary")
    if (
        not isinstance(summary, dict)
        or set(summary) != _SUMMARY_KEYS
        or any(type(v) is not int or v < 0 for v in summary.values())
    ):
        raise RustStaticSemanticAuditError("Static semantic audit report summary invalid.")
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


def audit_native(migration_root: str | Path) -> dict[str, Any]:
    payload, model_count, model_path = _build_request(migration_root)
    report = parse_response(_invoke(payload))
    return _verify_report(report, model_count, model_path)


def dispatch(migration_root: str | Path) -> dict[str, Any]:
    from core.static_semantic_audit import _audit_static_semantic_model_python

    return _BRIDGE.dispatch(
        configured_mode(),
        lambda: _audit_static_semantic_model_python(migration_root),
        lambda: audit_native(migration_root),
        equivalent=_equal,
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustStaticSemanticAuditError",
    "audit_native",
    "configured_binary",
    "configured_mode",
    "dispatch",
    "parse_response",
]
