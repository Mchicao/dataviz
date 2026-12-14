from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Iterable, Iterator, Mapping
from pathlib import Path
from typing import TYPE_CHECKING, Any, BinaryIO, NoReturn, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from apps.dataviz_service.security.upload import _FileMeta

PROTOCOL = "dataviz.service_upload.v1"
MODE_ENV = "DATAVIZ_SERVICE_UPLOAD_MODE"
BINARY_ENV = "DATAVIZ_SERVICE_UPLOAD_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_WARNING_BY_MESSAGE: dict[str, str] = {
    "Upload filename failed traversal hardening.": "Upload boundary: unsafe filename",
    "Upload filename must not contain path separators.": (
        "Upload boundary: path separator in filename"
    ),
    "Control characters in Content-Type are forbidden.": (
        "Upload boundary: control character in Content-Type"
    ),
    "Content-Type is not permitted by upload policy.": (
        "Upload boundary: Content-Type not in allowlist"
    ),
}
_WARNING_PREFIXES: tuple[str, ...] = (
    "Upload filename exceeds maximum length of ",
    "Upload exceeds per-file size limit of ",
    "Upload batch exceeds total size limit of ",
    "Upload batch exceeds file count limit of ",
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustServiceUploadError(ValueError):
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
    "rust_service_upload",
    "Service upload",
    RustServiceUploadError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-service-upload", BINARY_ENV, RustServiceUploadError, "Service upload"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, deadline, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _raise_oracle_error(message: str) -> NoReturn:
    from apps.dataviz_service.security.upload import UploadError

    upload_logger = logging.getLogger("dataviz_service.security.upload")
    warning = _WARNING_BY_MESSAGE.get(message)
    if warning is not None:
        upload_logger.warning(warning)
    elif message.startswith(_WARNING_PREFIXES):
        upload_logger.warning("Upload boundary: %s", message)
    raise UploadError(message)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        if response["class"] == "UploadError" and type(response["message"]) is str:
            _raise_oracle_error(response["message"])
    _BRIDGE.rejected(response)


def _serialize_opt_str(value: Any) -> str | None:
    if type(value) is str:
        return value
    if isinstance(value, str):
        return str(value)
    return None


def _serialize_declared_size(value: Any) -> Any:
    if isinstance(value, bool):
        return value
    if isinstance(value, int):
        ival = int(value)
        if ival < -(1 << 63):
            return -(1 << 63)
        if ival > (1 << 64) - 1:
            return (1 << 64) - 1
        return ival
    if isinstance(value, float):
        return float(value) if math.isfinite(value) else None
    if isinstance(value, str):
        return str(value)
    return None


def _serialize_int_param(value: Any, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise RustServiceUploadError(f"Service upload {name} must be an integer.")
    return int(value)


def _serialize_allowlist(allowed_content_types: Iterable[str]) -> list[str]:
    items = list(allowed_content_types)
    if not all(isinstance(item, str) for item in items):
        raise RustServiceUploadError("Service upload allowlist entries must be strings.")
    return [item if type(item) is str else str(item) for item in items]


def _parse_file_meta(raw: Any) -> _FileMeta:
    from apps.dataviz_service.security.upload import _FileMeta

    if not isinstance(raw, dict) or set(raw) != {"filename", "content_type", "size"}:
        raise RustServiceUploadError("Service upload response shape is invalid.")
    filename = raw["filename"]
    content_type = raw["content_type"]
    size = raw["size"]
    if type(filename) is not str or type(content_type) is not str or type(size) is not int:
        raise RustServiceUploadError("Service upload response shape is invalid.")
    return _FileMeta(filename=filename, content_type=content_type, size=size)


def validate_filename_native(filename: Any, *, max_length: int = 255) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_filename",
            "filename": _serialize_opt_str(filename),
            "max_length": _serialize_int_param(max_length, "max_length"),
        }
    )
    if set(response) != {"protocol", "status", "result"} or type(response["result"]) is not str:
        raise RustServiceUploadError("Service upload response shape is invalid.")
    return response["result"]


def validate_file_metadata_native(
    filename: Any,
    content_type: Any,
    declared_size: Any,
    *,
    allowed_content_types: Iterable[str],
    max_individual_size: int,
    max_filename_length: int,
) -> _FileMeta:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_file_metadata",
            "filename": _serialize_opt_str(filename),
            "content_type": _serialize_opt_str(content_type),
            "declared_size": _serialize_declared_size(declared_size),
            "allowed_content_types": _serialize_allowlist(allowed_content_types),
            "max_individual_size": _serialize_int_param(
                max_individual_size, "max_individual_size"
            ),
            "max_filename_length": _serialize_int_param(
                max_filename_length, "max_filename_length"
            ),
        }
    )
    if set(response) != {"protocol", "status", "meta"}:
        raise RustServiceUploadError("Service upload response shape is invalid.")
    return _parse_file_meta(response["meta"])


def validate_batch_native(
    files: Iterable[Any],
    *,
    allowed_content_types: Iterable[str],
    max_individual_size: int,
    max_total_size: int,
    max_file_count: int,
    max_filename_length: int,
) -> list[_FileMeta]:
    encoded_entries: list[Any] = []
    for entry in files:
        if isinstance(entry, tuple) and len(entry) == 3:
            encoded_entries.append(
                [
                    _serialize_opt_str(entry[0]),
                    _serialize_opt_str(entry[1]),
                    _serialize_declared_size(entry[2]),
                ]
            )
        else:
            encoded_entries.append(None)

    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_batch",
            "entries": encoded_entries,
            "allowed_content_types": _serialize_allowlist(allowed_content_types),
            "max_individual_size": _serialize_int_param(
                max_individual_size, "max_individual_size"
            ),
            "max_total_size": _serialize_int_param(max_total_size, "max_total_size"),
            "max_file_count": _serialize_int_param(max_file_count, "max_file_count"),
            "max_filename_length": _serialize_int_param(
                max_filename_length, "max_filename_length"
            ),
        }
    )
    if set(response) != {"protocol", "status", "metas"} or type(response["metas"]) is not list:
        raise RustServiceUploadError("Service upload response shape is invalid.")
    return [_parse_file_meta(item) for item in response["metas"]]


def validate_stream_bounds_native(max_bytes: int, chunk_size: int = 64 * 1024) -> tuple[int, int]:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "validate_stream_bounds",
            "max_bytes": _serialize_int_param(max_bytes, "max_bytes"),
            "chunk_size": _serialize_int_param(chunk_size, "chunk_size"),
        }
    )
    if (
        set(response) != {"protocol", "status", "max_bytes", "chunk_size"}
        or type(response["max_bytes"]) is not int
        or type(response["chunk_size"]) is not int
    ):
        raise RustServiceUploadError("Service upload response shape is invalid.")
    return (response["max_bytes"], response["chunk_size"])


def _same(left: Any, right: Any) -> bool:
    from apps.dataviz_service.security.upload import _FileMeta

    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if isinstance(a, _FileMeta):
            pending.append((a.filename, b.filename))
            pending.append((a.content_type, b.content_type))
            pending.append((a.size, b.size))
        elif type(a) is float:
            if a.hex() != b.hex():
                return False
        elif isinstance(a, Mapping):
            if a.keys() != b.keys():
                return False
            pending.extend((a[k], b[k]) for k in a)
        elif type(a) in (list, tuple):
            if len(a) != len(b):
                return False
            pending.extend(zip(a, b, strict=True))
        elif a != b:
            return False
    return True


def _dispatch(
    oracle_call: Callable[[], _T],
    native_call: Callable[[], _T],
    *,
    mode_override: str | None = None,
) -> _T:
    mode = configured_mode() if mode_override is None else mode_override
    return _BRIDGE.dispatch(mode, oracle_call, native_call, equivalent=_same)


def dispatch_validate_filename(
    filename: str,
    max_length: int,
    oracle: Callable[..., str],
) -> str:
    return _dispatch(
        lambda: oracle(filename, max_length=max_length),
        lambda: validate_filename_native(filename, max_length=max_length),
    )


def dispatch_validate_file_metadata(
    filename: str,
    content_type: str,
    declared_size: int,
    allowed_content_types: Iterable[str],
    max_individual_size: int,
    max_filename_length: int,
    oracle: Callable[..., _FileMeta],
) -> _FileMeta:
    mode = configured_mode()
    if mode == "python":
        return oracle(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        )
    if mode == "rust":
        return validate_file_metadata_native(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        )
    allowed_snapshot = tuple(allowed_content_types)
    return _dispatch(
        lambda: oracle(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_snapshot,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        ),
        lambda: validate_file_metadata_native(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_snapshot,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        ),
        mode_override="shadow",
    )


def dispatch_validate_batch(
    files: Iterable[tuple[str, str, int]],
    allowed_content_types: Iterable[str],
    max_individual_size: int,
    max_total_size: int,
    max_file_count: int,
    max_filename_length: int,
    oracle: Callable[..., list[_FileMeta]],
) -> list[_FileMeta]:
    mode = configured_mode()
    if mode == "python":
        return oracle(
            files,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        )
    if mode == "rust":
        return validate_batch_native(
            files,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        )
    files_snapshot = tuple(files)
    allowed_snapshot = tuple(allowed_content_types)
    return _dispatch(
        lambda: oracle(
            files_snapshot,
            allowed_content_types=allowed_snapshot,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        ),
        lambda: validate_batch_native(
            files_snapshot,
            allowed_content_types=allowed_snapshot,
            max_individual_size=max_individual_size,
            max_total_size=max_total_size,
            max_file_count=max_file_count,
            max_filename_length=max_filename_length,
        ),
        mode_override="shadow",
    )


def _validate_stream_bounds_python(max_bytes: int, chunk_size: int) -> tuple[int, int]:
    from apps.dataviz_service.security.upload import UploadError

    if max_bytes < 0:
        raise UploadError("max_bytes must not be negative.")
    if chunk_size <= 0:
        raise UploadError("chunk_size must be positive.")
    return (max_bytes, chunk_size)


def dispatch_capped_reader(
    stream: BinaryIO,
    max_bytes: int,
    chunk_size: int,
    oracle: Callable[..., Iterator[bytes]],
) -> Iterator[bytes]:
    mode = configured_mode()
    if mode == "python":
        return oracle(stream, max_bytes, chunk_size=chunk_size)

    def _stream() -> Iterator[bytes]:
        if mode == "rust":
            validate_stream_bounds_native(max_bytes, chunk_size=chunk_size)
        else:
            _dispatch(
                lambda: _validate_stream_bounds_python(max_bytes, chunk_size),
                lambda: validate_stream_bounds_native(max_bytes, chunk_size=chunk_size),
                mode_override="shadow",
            )
        yield from oracle(stream, max_bytes, chunk_size=chunk_size)

    return _stream()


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
    "RustServiceUploadError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_capped_reader",
    "dispatch_validate_batch",
    "dispatch_validate_file_metadata",
    "dispatch_validate_filename",
    "parse_response",
    "validate_batch_native",
    "validate_file_metadata_native",
    "validate_filename_native",
    "validate_stream_bounds_native",
]
