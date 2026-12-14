from __future__ import annotations

import logging
import os
import time
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import Any, BinaryIO, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

PROTOCOL = "dataviz.service_path_traversal.v1"
MODE_ENV = "DATAVIZ_SERVICE_PATH_TRAVERSAL_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_PATH_TRAVERSAL_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_WARNING_BY_MESSAGE: dict[str, str] = {
    "Null bytes in path are forbidden.": "Path traversal boundary: null byte detected in path",
    "UNC and device paths are forbidden.": "Path traversal boundary: UNC or device path detected",
    "Absolute paths are forbidden.": "Path traversal boundary: absolute path detected",
    "Directory traversal ('..') is forbidden.": (
        "Path traversal boundary: directory traversal '..' detected"
    ),
    "Alternate Data Streams (':') in path are forbidden.": (
        "Path traversal boundary: alternate data stream ':' detected"
    ),
    "Path resolves outside base directory.": "Path traversal boundary: resolved path escaped base",
    "Symbolic links in ZIP archives are forbidden.": "Zip boundary: symlink entry detected",
    "ZIP uncompressed payload size limit exceeded.": (
        "Zip boundary: uncompressed size exceeds max"
    ),
    "Zip bomb detected (excessive compression ratio).": (
        "Zip boundary: compression ratio exceeds cap"
    ),
    "Zip bomb detected (zero compressed size for non-empty payload).": (
        "Zip boundary: uncompressed size with zero compressed size"
    ),
}
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServicePathTraversalError(ValueError):
    pass


def _limits() -> BridgeLimits:
    return BridgeLimits(
        TIMEOUT_SECONDS,
        MAX_REQUEST_BYTES,
        MAX_RESPONSE_BYTES,
        MAX_RESPONSE_DEPTH,
        MAX_RESPONSE_NODES,
        MAX_STDERR_BYTES,
    )


_BRIDGE = RustBridge(
    "rust_service_path_traversal",
    "Service path traversal",
    RustServicePathTraversalError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-path-traversal", BINARY_ENV, RustServicePathTraversalError, "Service path traversal"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _raise_oracle_error(message: str) -> None:
    from apps.dataviz_service.security.path_traversal import PathTraversalError

    warning = _WARNING_BY_MESSAGE.get(message)
    if warning is not None:
        logging.getLogger("dataviz_service.security.path_traversal").warning(warning)
    elif message.startswith("Reserved device name ") or message.startswith(
        "ZIP contains too many files "
    ):
        logging.getLogger("dataviz_service.security.path_traversal").warning(
            "Path traversal boundary: %s", message
        )
    raise PathTraversalError(message)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        if response["class"] == "PathTraversalError" and type(response["message"]) is str:
            _raise_oracle_error(response["message"])
    _BRIDGE.rejected(response)


def _require_result_str(response: dict[str, Any]) -> str:
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustServicePathTraversalError("Service path traversal response shape is invalid.")
    return response["result"]


def _require_cleaned_rel(response: dict[str, Any]) -> str:
    if (
        set(response) != {"protocol", "status", "cleaned_rel"}
        or type(response["cleaned_rel"]) is not str
    ):
        raise RustServicePathTraversalError("Service path traversal response shape is invalid.")
    return response["cleaned_rel"]


def _require_contained(response: dict[str, Any]) -> None:
    if (
        set(response) != {"protocol", "status", "contained"}
        or response["contained"] is not True
    ):
        raise RustServicePathTraversalError("Service path traversal response shape is invalid.")


def _require_result_str_list(response: dict[str, Any]) -> list[str]:
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not list:
        raise RustServicePathTraversalError("Service path traversal response shape is invalid.")
    items = response["result"]
    if not all(type(item) is str for item in items):
        raise RustServicePathTraversalError("Service path traversal response shape is invalid.")
    return items


def _serialize_opt_str(value: Any) -> str | None:
    return value if type(value) is str else None


def sanitize_relative_path_native(path: Any) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "sanitize_relative_path",
            "path": _serialize_opt_str(path),
        }
    )
    return _require_result_str(response)


def safe_join_native(base_dir: str | Path, target_path: str | Path) -> Path:
    base = Path(base_dir).resolve()
    raw_target = str(target_path)
    prep = _execute(
        {
            "protocol": PROTOCOL,
            "op": "safe_join",
            "base_dir": str(base),
            "target_path": raw_target,
            "resolved_target": None,
            "is_windows": os.name == "nt",
        }
    )
    cleaned_rel = _require_cleaned_rel(prep)
    target = (base / cleaned_rel).resolve()
    check = _execute(
        {
            "protocol": PROTOCOL,
            "op": "safe_join",
            "base_dir": str(base),
            "target_path": cleaned_rel,
            "resolved_target": str(target),
            "is_windows": os.name == "nt",
        }
    )
    _require_contained(check)
    return target


def validate_zip_archive_native(
    archive_source: str | Path | BinaryIO,
    *,
    max_uncompressed_bytes: int = 100_000_000,
    max_files: int = 1000,
    max_ratio: float = 100.0,
) -> list[str]:
    from apps.dataviz_service.security.path_traversal import PathTraversalError

    try:
        zf = zipfile.ZipFile(archive_source, "r")
    except zipfile.BadZipFile as exc:
        raise PathTraversalError("Invalid or corrupted ZIP archive.") from exc

    with zf:
        entries = [
            {
                "filename": info.filename,
                "external_attr": info.external_attr,
                "file_size": info.file_size,
                "compress_size": info.compress_size,
            }
            for info in zf.infolist()
        ]

    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_zip_archive",
            "entries": entries,
            "max_uncompressed_bytes": max_uncompressed_bytes,
            "max_files": max_files,
            "max_ratio": max_ratio,
        }
    )
    return _require_result_str_list(response)


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False))


def dispatch_sanitize_relative_path(
    path: Any,
    oracle: Callable[[Any], str],
) -> str:
    return _dispatch(
        lambda: oracle(path),
        lambda: sanitize_relative_path_native(path),
    )


def dispatch_safe_join(
    base_dir: str | Path,
    target_path: str | Path,
    oracle: Callable[[str | Path, str | Path], Path],
) -> Path:
    return _dispatch(
        lambda: oracle(base_dir, target_path),
        lambda: safe_join_native(base_dir, target_path),
    )


def dispatch_validate_zip_archive(
    archive_source: str | Path | BinaryIO,
    max_uncompressed_bytes: int,
    max_files: int,
    max_ratio: float,
    oracle: Callable[..., list[str]],
) -> list[str]:
    return _dispatch(
        lambda: oracle(
            archive_source,
            max_uncompressed_bytes=max_uncompressed_bytes,
            max_files=max_files,
            max_ratio=max_ratio,
        ),
        lambda: validate_zip_archive_native(
            archive_source,
            max_uncompressed_bytes=max_uncompressed_bytes,
            max_files=max_files,
            max_ratio=max_ratio,
        ),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustServicePathTraversalError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_safe_join",
    "dispatch_sanitize_relative_path",
    "dispatch_validate_zip_archive",
    "parse_response",
    "safe_join_native",
    "sanitize_relative_path_native",
    "validate_zip_archive_native",
]
