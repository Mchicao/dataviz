from __future__ import annotations

import logging
from collections.abc import Iterable, Iterator
from typing import BinaryIO

from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security.path_traversal import PathTraversalBoundary, PathTraversalError

logger = logging.getLogger("dataviz_service.security.upload")


class UploadError(SanitizedServiceError):

    def __init__(self, message: str = "Upload rejected by safety boundary.") -> None:
        super().__init__(message, status_code=413, error_code="UPLOAD_REJECTED")


DEFAULT_ALLOWED_CONTENT_TYPES: frozenset[str] = frozenset(
    {
        "application/json",
        "application/xml",
        "application/zip",
        "application/octet-stream",
        "application/x-tableau-workbook",
        "application/x-pbip",
        "text/xml",
        "text/plain",
    }
)

DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES: int = 50 * 1024 * 1024

DEFAULT_MAX_TOTAL_SIZE_BYTES: int = 200 * 1024 * 1024

DEFAULT_MAX_FILE_COUNT: int = 50

DEFAULT_MAX_FILENAME_LENGTH: int = 255


class _FileMeta:

    __slots__ = ("filename", "content_type", "size")

    def __init__(self, filename: str, content_type: str, size: int) -> None:
        self.filename = filename
        self.content_type = content_type
        self.size = size


def _validate_filename_python(
    filename: str, *, max_length: int = DEFAULT_MAX_FILENAME_LENGTH
) -> str:
    if not isinstance(filename, str) or not filename.strip():
        raise UploadError("Upload filename must not be empty.")

    cleaned = filename.strip()

    try:
        safe = PathTraversalBoundary.sanitize_relative_path(cleaned)
    except PathTraversalError as exc:
        logger.warning("Upload boundary: unsafe filename '%s'", cleaned)
        raise UploadError("Upload filename failed traversal hardening.") from exc

    if "/" in safe:
        logger.warning("Upload boundary: path separator in filename '%s'", cleaned)
        raise UploadError("Upload filename must not contain path separators.")

    if len(safe.encode("utf-8")) > max_length:
        logger.warning("Upload boundary: filename length exceeds cap (%d)", max_length)
        raise UploadError(f"Upload filename exceeds maximum length of {max_length} bytes.")

    return safe


def _normalize_content_type_python(content_type: str) -> str:
    if not isinstance(content_type, str) or not content_type.strip():
        raise UploadError("Content-Type must not be empty.")

    if "\x00" in content_type or "\r" in content_type or "\n" in content_type:
        logger.warning("Upload boundary: control character in Content-Type")
        raise UploadError("Control characters in Content-Type are forbidden.")

    return content_type.split(";", 1)[0].strip().lower()


def _validate_file_metadata_python(
    filename: str,
    content_type: str,
    declared_size: int,
    *,
    allowed_content_types: Iterable[str] = DEFAULT_ALLOWED_CONTENT_TYPES,
    max_individual_size: int = DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
    max_filename_length: int = DEFAULT_MAX_FILENAME_LENGTH,
) -> _FileMeta:
    safe_name = _validate_filename_python(filename, max_length=max_filename_length)
    normalized_ct = _normalize_content_type_python(content_type)

    allowed = {c.strip().lower() for c in allowed_content_types}
    if normalized_ct not in allowed:
        logger.warning(
            "Upload boundary: Content-Type '%s' not in allowlist %s",
            normalized_ct,
            sorted(allowed),
        )
        raise UploadError("Content-Type is not permitted by upload policy.")

    if not isinstance(declared_size, int) or isinstance(declared_size, bool):
        raise UploadError("Declared upload size must be an integer.")

    if declared_size < -1:
        raise UploadError("Declared upload size is invalid.")

    if declared_size > max_individual_size:
        logger.warning(
            "Upload boundary: declared size %d exceeds per-file cap %d",
            declared_size,
            max_individual_size,
        )
        raise UploadError(f"Upload exceeds per-file size limit of {max_individual_size} bytes.")

    return _FileMeta(filename=safe_name, content_type=normalized_ct, size=declared_size)


def _validate_batch_python(
    files: Iterable[tuple[str, str, int]],
    *,
    allowed_content_types: Iterable[str] = DEFAULT_ALLOWED_CONTENT_TYPES,
    max_individual_size: int = DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
    max_total_size: int = DEFAULT_MAX_TOTAL_SIZE_BYTES,
    max_file_count: int = DEFAULT_MAX_FILE_COUNT,
    max_filename_length: int = DEFAULT_MAX_FILENAME_LENGTH,
) -> list[_FileMeta]:
    accepted: list[_FileMeta] = []
    total = 0

    for index, entry in enumerate(files):
        if not isinstance(entry, tuple) or len(entry) != 3:
            raise UploadError(f"Upload entry {index} is malformed.")
        filename, content_type, declared_size = entry
        meta = _validate_file_metadata_python(
            filename,
            content_type,
            declared_size,
            allowed_content_types=allowed_content_types,
            max_individual_size=max_individual_size,
            max_filename_length=max_filename_length,
        )

        if meta.size >= 0:
            total += meta.size
            if total > max_total_size:
                logger.warning(
                    "Upload boundary: aggregate size %d exceeds batch cap %d",
                    total,
                    max_total_size,
                )
                raise UploadError(
                    f"Upload batch exceeds total size limit of {max_total_size} bytes."
                )

        accepted.append(meta)
        if len(accepted) > max_file_count:
            logger.warning(
                "Upload boundary: file count %d exceeds cap %d",
                len(accepted),
                max_file_count,
            )
            raise UploadError(f"Upload batch exceeds file count limit of {max_file_count}.")

    return accepted


def _capped_reader_python(
    stream: BinaryIO, max_bytes: int, *, chunk_size: int = 64 * 1024
) -> Iterator[bytes]:
    if max_bytes < 0:
        raise UploadError("max_bytes must not be negative.")
    if chunk_size <= 0:
        raise UploadError("chunk_size must be positive.")

    consumed = 0
    while True:
        chunk = stream.read(chunk_size)
        if not chunk:
            break
        consumed += len(chunk)
        if consumed > max_bytes:
            logger.warning("Upload boundary: stream overflow %d > cap %d", consumed, max_bytes)
            raise UploadError(f"Upload stream exceeded maximum size of {max_bytes} bytes.")
        yield chunk


class UploadBoundary:

    @staticmethod
    def validate_filename(filename: str, *, max_length: int = DEFAULT_MAX_FILENAME_LENGTH) -> str:
        from apps.dataviz_service.security.rust_upload import dispatch_validate_filename

        return dispatch_validate_filename(filename, max_length, _validate_filename_python)

    @staticmethod
    def _normalize_content_type(content_type: str) -> str:
        return _normalize_content_type_python(content_type)

    @classmethod
    def validate_file_metadata(
        cls,
        filename: str,
        content_type: str,
        declared_size: int,
        *,
        allowed_content_types: Iterable[str] = DEFAULT_ALLOWED_CONTENT_TYPES,
        max_individual_size: int = DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
        max_filename_length: int = DEFAULT_MAX_FILENAME_LENGTH,
    ) -> _FileMeta:
        from apps.dataviz_service.security.rust_upload import dispatch_validate_file_metadata

        return dispatch_validate_file_metadata(
            filename,
            content_type,
            declared_size,
            allowed_content_types,
            max_individual_size,
            max_filename_length,
            _validate_file_metadata_python,
        )

    @classmethod
    def validate_batch(
        cls,
        files: Iterable[tuple[str, str, int]],
        *,
        allowed_content_types: Iterable[str] = DEFAULT_ALLOWED_CONTENT_TYPES,
        max_individual_size: int = DEFAULT_MAX_INDIVIDUAL_SIZE_BYTES,
        max_total_size: int = DEFAULT_MAX_TOTAL_SIZE_BYTES,
        max_file_count: int = DEFAULT_MAX_FILE_COUNT,
        max_filename_length: int = DEFAULT_MAX_FILENAME_LENGTH,
    ) -> list[_FileMeta]:
        from apps.dataviz_service.security.rust_upload import dispatch_validate_batch

        return dispatch_validate_batch(
            files,
            allowed_content_types,
            max_individual_size,
            max_total_size,
            max_file_count,
            max_filename_length,
            _validate_batch_python,
        )

    @staticmethod
    def capped_reader(
        stream: BinaryIO, max_bytes: int, *, chunk_size: int = 64 * 1024
    ) -> Iterator[bytes]:
        from apps.dataviz_service.security.rust_upload import dispatch_capped_reader

        return dispatch_capped_reader(
            stream,
            max_bytes,
            chunk_size,
            _capped_reader_python,
        )
