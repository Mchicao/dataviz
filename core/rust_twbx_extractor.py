from __future__ import annotations

import builtins
import hashlib
import logging
import math
import os
import stat
import tempfile
import time
import zipfile
from pathlib import Path
from typing import TYPE_CHECKING, Any

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge

if TYPE_CHECKING:
    from core.twbx_extractor import TWBXExtractor

PROTOCOL = "dataviz.twbx_extractor.v1"
MODE_ENV = "DATAVIZ_TWBX_EXTRACTOR_MODE"
BINARY_ENV = "DATAVIZ_TWBX_EXTRACTOR_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = 1024 * 1024
MAX_ENTRIES = 100_000
MAX_RESPONSE_DEPTH = 64
MAX_RESPONSE_NODES = 1_500_000
TIMEOUT_SECONDS = 10.0
_COPY_CHUNK_BYTES = 65536

_ENTRY_KEYS = frozenset({"filename", "external_attr", "file_size", "compress_size", "is_dir"})
_PLAN_ITEM_KEYS = frozenset({"index", "relative_path", "is_dir"})
_RESPONSE_OK_KEYS = frozenset(
    {
        "protocol",
        "status",
        "twb_relative_path",
        "total_uncompressed_size",
        "total_compressed_size",
        "plan",
    }
)
_SELECTIVE_TWB_OK_KEYS = frozenset(
    {
        "protocol",
        "status",
        "twb_index",
        "twb_relative_path",
        "twb_file_size",
        "twb_compress_size",
    }
)
_logger = logging.getLogger(__name__)
_extractor_logger = logging.getLogger("TWBXExtractor")


class RustTwbxExtractorError(ValueError):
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
    "rust_twbx_extractor",
    "TWBX extractor",
    RustTwbxExtractorError,
    _limits,
    logger=_logger,
    messages={Failure.NO_PIPES: "{label} pipes are unavailable."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_link(path: Path) -> bool:
    if path.is_symlink():
        return True
    if bool(getattr(os.path, "isjunction", lambda _p: False)(path)):
        return True
    try:
        st = path.lstat()
    except OSError:
        return False
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0)
    return stat.S_ISLNK(st.st_mode) or bool(getattr(st, "st_file_attributes", 0) & reparse_flag)


def _linked(path: Path) -> bool:
    return any(_is_link(item) for item in (path, *path.parents))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-twbx-extractor", BINARY_ENV, RustTwbxExtractorError, "TWBX extractor",
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    raw = _invoke(_BRIDGE.encode(request), deadline)
    response = parse_response(raw)
    status = response.get("status")
    if status == "ok":
        return response
    if status == "oracle_error" and set(response) == {"protocol", "status", "class", "message"}:
        err_class = response["class"]
        message = response["message"]
        if type(message) is str and err_class == "ValueError":
            raise ValueError(message)
        if type(message) is str and err_class == "FileNotFoundError":
            raise FileNotFoundError(message)
    _BRIDGE.rejected(response)


def _validate_entries_payload(entries: Any) -> list[dict[str, Any]]:
    if not isinstance(entries, list) or len(entries) > MAX_ENTRIES:
        raise RustTwbxExtractorError("TWBX extractor entries must be a bounded list.")
    validated: list[dict[str, Any]] = []
    for item in entries:
        if not isinstance(item, dict) or set(item) != _ENTRY_KEYS:
            raise RustTwbxExtractorError("TWBX extractor entry has invalid keys.")
        filename = item["filename"]
        external_attr = item["external_attr"]
        file_size = item["file_size"]
        compress_size = item["compress_size"]
        is_dir = item["is_dir"]
        if type(filename) is not str or len(filename.encode("utf-8")) > MAX_STRING:
            raise RustTwbxExtractorError("TWBX extractor entry filename is invalid.")
        if type(external_attr) is not int or not (0 <= external_attr < 2**64):
            raise RustTwbxExtractorError("TWBX extractor entry external_attr is invalid.")
        if type(file_size) is not int or not (0 <= file_size < 2**64):
            raise RustTwbxExtractorError("TWBX extractor entry file_size is invalid.")
        if type(compress_size) is not int or not (0 <= compress_size < 2**64):
            raise RustTwbxExtractorError("TWBX extractor entry compress_size is invalid.")
        if type(is_dir) is not bool:
            raise RustTwbxExtractorError("TWBX extractor entry is_dir must be a bool.")
        validated.append(
            {
                "filename": filename,
                "external_attr": external_attr,
                "file_size": file_size,
                "compress_size": compress_size,
                "is_dir": is_dir,
            }
        )
    return validated


def _check_i64(value: Any, name: str) -> None:
    if type(value) is not int or not (-(2**63) <= value < 2**63):
        raise RustTwbxExtractorError(f"TWBX extractor {name} must be a 64-bit int.")


def _check_common_inputs(output_dir: str, archive_size: int, max_ratio: float) -> None:
    if (
        type(output_dir) is not str
        or not output_dir
        or "\x00" in output_dir
        or len(output_dir.encode("utf-8")) > MAX_STRING
    ):
        raise RustTwbxExtractorError("TWBX extractor output_dir must be a valid string.")
    if type(archive_size) is not int or not (0 <= archive_size < 2**64):
        raise RustTwbxExtractorError("TWBX extractor archive_size must be a non-negative int.")
    if type(max_ratio) not in (int, float) or not math.isfinite(float(max_ratio)):
        raise RustTwbxExtractorError("TWBX extractor max_ratio must be a finite number.")


def plan_extract_native(
    entries: list[dict[str, Any]],
    output_dir: str,
    *,
    archive_size: int = 0,
    max_size_bytes: int = 524_288_000,
    max_ratio: float = 100,
) -> dict[str, Any]:
    _check_common_inputs(output_dir, archive_size, max_ratio)
    _check_i64(max_size_bytes, "max_size_bytes")
    checked_entries = _validate_entries_payload(entries)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "plan_extract",
            "output_dir": output_dir,
            "is_windows": os.name == "nt",
            "archive_size": archive_size,
            "max_size_bytes": max_size_bytes,
            "max_ratio": float(max_ratio),
            "max_ratio_text": str(max_ratio),
            "entries": checked_entries,
        }
    )
    if set(response) != _RESPONSE_OK_KEYS:
        raise RustTwbxExtractorError("TWBX extractor response shape is invalid.")
    twb_rel = response["twb_relative_path"]
    total_uncompressed = response["total_uncompressed_size"]
    total_compressed = response["total_compressed_size"]
    plan = response["plan"]
    if type(twb_rel) is not str or not twb_rel or "\x00" in twb_rel:
        raise RustTwbxExtractorError("TWBX extractor twb_relative_path is invalid.")
    if type(total_uncompressed) is not int or total_uncompressed < 0:
        raise RustTwbxExtractorError("TWBX extractor total_uncompressed_size is invalid.")
    if type(total_compressed) is not int or total_compressed < 0:
        raise RustTwbxExtractorError("TWBX extractor total_compressed_size is invalid.")
    if not isinstance(plan, list) or len(plan) != len(checked_entries):
        raise RustTwbxExtractorError("TWBX extractor plan length mismatch.")
    file_rel_paths: set[str] = set()
    for idx, item in enumerate(plan):
        if not isinstance(item, dict) or set(item) != _PLAN_ITEM_KEYS:
            raise RustTwbxExtractorError("TWBX extractor plan item shape is invalid.")
        if type(item["index"]) is not int or item["index"] != idx:
            raise RustTwbxExtractorError("TWBX extractor plan item index is invalid.")
        rel_path = item["relative_path"]
        is_dir = item["is_dir"]
        if type(rel_path) is not str or "\x00" in rel_path:
            raise RustTwbxExtractorError("TWBX extractor plan item relative_path is invalid.")
        if type(is_dir) is not bool:
            raise RustTwbxExtractorError("TWBX extractor plan item is_dir is invalid.")
        if not is_dir:
            if not rel_path:
                raise RustTwbxExtractorError("TWBX extractor file relative_path is empty.")
            file_rel_paths.add(rel_path)
    if twb_rel not in file_rel_paths:
        raise RustTwbxExtractorError("TWBX extractor twb_relative_path not in plan.")
    return response


def plan_selective_twb_native(
    entries: list[dict[str, Any]],
    output_dir: str,
    *,
    archive_size: int = 0,
    max_archive_bytes: int = 524_288_000,
    max_members: int = 10_000,
    max_twb_bytes: int = 67_108_864,
    max_file_bytes: int = 524_288_000,
    max_total_bytes: int = 1_073_741_824,
    max_ratio: float = 100,
) -> dict[str, Any]:
    _check_common_inputs(output_dir, archive_size, max_ratio)
    for val, name in (
        (max_archive_bytes, "max_archive_bytes"),
        (max_members, "max_members"),
        (max_twb_bytes, "max_twb_bytes"),
        (max_file_bytes, "max_file_bytes"),
        (max_total_bytes, "max_total_bytes"),
    ):
        _check_i64(val, name)
    checked_entries = _validate_entries_payload(entries)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "plan_selective_twb",
            "output_dir": output_dir,
            "is_windows": os.name == "nt",
            "archive_size": archive_size,
            "max_archive_bytes": max_archive_bytes,
            "max_members": max_members,
            "max_twb_bytes": max_twb_bytes,
            "max_file_bytes": max_file_bytes,
            "max_total_bytes": max_total_bytes,
            "max_ratio": float(max_ratio),
            "max_ratio_text": str(max_ratio),
            "entries": checked_entries,
        }
    )
    if set(response) != _SELECTIVE_TWB_OK_KEYS:
        raise RustTwbxExtractorError("TWBX extractor selective twb response shape is invalid.")
    twb_index = response["twb_index"]
    twb_rel = response["twb_relative_path"]
    if type(twb_index) is not int or not (0 <= twb_index < len(checked_entries)):
        raise RustTwbxExtractorError("TWBX extractor twb_index is invalid.")
    if type(twb_rel) is not str or not twb_rel or "\x00" in twb_rel:
        raise RustTwbxExtractorError("TWBX extractor twb_relative_path is invalid.")
    if type(response["twb_file_size"]) is not int or response["twb_file_size"] < 0:
        raise RustTwbxExtractorError("TWBX extractor twb_file_size is invalid.")
    if type(response["twb_compress_size"]) is not int or response["twb_compress_size"] < 0:
        raise RustTwbxExtractorError("TWBX extractor twb_compress_size is invalid.")
    return response


def plan_selective_members_native(
    entries: list[dict[str, Any]],
    referenced_paths: list[str],
    output_dir: str,
    *,
    archive_size: int = 0,
    max_archive_bytes: int = 524_288_000,
    max_members: int = 10_000,
    max_file_bytes: int = 524_288_000,
    max_total_bytes: int = 1_073_741_824,
    max_ratio: float = 100,
) -> dict[str, Any]:
    _check_common_inputs(output_dir, archive_size, max_ratio)
    for val, name in (
        (max_archive_bytes, "max_archive_bytes"),
        (max_members, "max_members"),
        (max_file_bytes, "max_file_bytes"),
        (max_total_bytes, "max_total_bytes"),
    ):
        _check_i64(val, name)
    if not isinstance(referenced_paths, list) or len(referenced_paths) > MAX_ENTRIES:
        raise RustTwbxExtractorError("TWBX extractor referenced_paths must be a bounded list.")
    checked_refs: list[str] = []
    for ref in referenced_paths:
        if type(ref) is not str or "\x00" in ref or len(ref.encode("utf-8")) > MAX_STRING:
            raise RustTwbxExtractorError("TWBX extractor referenced_path is invalid.")
        checked_refs.append(ref)
    checked_entries = _validate_entries_payload(entries)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "plan_selective_members",
            "output_dir": output_dir,
            "is_windows": os.name == "nt",
            "archive_size": archive_size,
            "max_archive_bytes": max_archive_bytes,
            "max_members": max_members,
            "max_file_bytes": max_file_bytes,
            "max_total_bytes": max_total_bytes,
            "max_ratio": float(max_ratio),
            "max_ratio_text": str(max_ratio),
            "referenced_paths": checked_refs,
            "entries": checked_entries,
        }
    )
    if set(response) != _RESPONSE_OK_KEYS:
        raise RustTwbxExtractorError("TWBX extractor selective response shape is invalid.")
    twb_rel = response["twb_relative_path"]
    total_uncompressed = response["total_uncompressed_size"]
    total_compressed = response["total_compressed_size"]
    plan = response["plan"]
    if type(twb_rel) is not str or not twb_rel or "\x00" in twb_rel:
        raise RustTwbxExtractorError("TWBX extractor twb_relative_path is invalid.")
    if type(total_uncompressed) is not int or total_uncompressed < 0:
        raise RustTwbxExtractorError("TWBX extractor total_uncompressed_size is invalid.")
    if type(total_compressed) is not int or total_compressed < 0:
        raise RustTwbxExtractorError("TWBX extractor total_compressed_size is invalid.")
    if not isinstance(plan, list) or len(plan) > len(checked_entries):
        raise RustTwbxExtractorError("TWBX extractor selective plan length is invalid.")
    seen_indices: set[int] = set()
    for item in plan:
        if not isinstance(item, dict) or set(item) != _PLAN_ITEM_KEYS:
            raise RustTwbxExtractorError("TWBX extractor plan item shape is invalid.")
        idx = item["index"]
        rel_path = item["relative_path"]
        is_dir = item["is_dir"]
        if type(idx) is not int or not (0 <= idx < len(checked_entries)) or idx in seen_indices:
            raise RustTwbxExtractorError("TWBX extractor plan item index is invalid.")
        seen_indices.add(idx)
        if type(rel_path) is not str or not rel_path or "\x00" in rel_path:
            raise RustTwbxExtractorError("TWBX extractor plan item relative_path is invalid.")
        if is_dir is not False:
            raise RustTwbxExtractorError("TWBX extractor selective plan item must be a file.")
    return response


def _open_native_zip(twbx_path_or_file: Any) -> tuple[zipfile.ZipFile, int]:
    archive_size = 0
    if isinstance(twbx_path_or_file, (str, Path)):
        raw_archive = Path(twbx_path_or_file)
        if _linked(raw_archive):
            raise RustTwbxExtractorError("TWBX extractor archive path must not traverse links.")
        archive_path = raw_archive.resolve()
        if not zipfile.is_zipfile(archive_path):
            raise ValueError(
                f"El archivo especificado no es un archivo ZIP válido: {archive_path}"
            )
        archive_size = archive_path.stat().st_size
        return zipfile.ZipFile(archive_path, "r"), archive_size
    if hasattr(twbx_path_or_file, "tell") and hasattr(twbx_path_or_file, "seek"):
        try:
            start_pos = twbx_path_or_file.tell()
            twbx_path_or_file.seek(0, os.SEEK_END)
            archive_size = int(twbx_path_or_file.tell())
            twbx_path_or_file.seek(start_pos)
        except (OSError, ValueError):
            archive_size = 0
    return zipfile.ZipFile(twbx_path_or_file, "r"), archive_size


def _zip_entries(infos: list[zipfile.ZipInfo]) -> list[dict[str, Any]]:
    return [
        {
            "filename": info.filename,
            "external_attr": int(info.external_attr),
            "file_size": int(info.file_size),
            "compress_size": int(info.compress_size),
            "is_dir": bool(info.is_dir() or info.filename.endswith("/")),
        }
        for info in infos
    ]


def _resolve_target(output_dir: Path, rel_path: str) -> Path:
    target_path = (output_dir / rel_path).resolve() if rel_path else output_dir
    try:
        target_path.relative_to(output_dir)
    except ValueError as err:
        raise RustTwbxExtractorError("TWBX extractor target escaped output_dir.") from err
    return target_path


def extract_native(
    twbx_path_or_file: Any,
    output_dir: Path,
    *,
    max_size_bytes: int = 524_288_000,
    max_ratio: float = 100,
    log_completion: bool = True,
) -> Path:
    from core import twbx_extractor

    configured_binary()
    if not isinstance(output_dir, Path):
        output_dir = Path(output_dir)
    if _linked(output_dir):
        raise RustTwbxExtractorError("TWBX extractor output_dir must not traverse links.")
    output_dir = output_dir.resolve()
    if output_dir.exists() and any(output_dir.iterdir()):
        raise ValueError(
            "El directorio de extracción debe estar vacío para preservar archivos existentes."
        )
    output_dir.mkdir(parents=True, exist_ok=True)

    try:
        zip_ref, archive_size = _open_native_zip(twbx_path_or_file)

        with zip_ref as zf:
            infos = zf.infolist()
            entries = _zip_entries(infos)
            plan_response = plan_extract_native(
                entries,
                str(output_dir),
                archive_size=archive_size,
                max_size_bytes=max_size_bytes,
                max_ratio=max_ratio,
            )
            file_open = getattr(twbx_extractor, "open", builtins.open)
            extracted_bytes = 0
            for item in plan_response["plan"]:
                target_path = _resolve_target(output_dir, item["relative_path"])
                if item["is_dir"]:
                    target_path.mkdir(parents=True, exist_ok=True)
                else:
                    target_path.parent.mkdir(parents=True, exist_ok=True)
                    info = infos[item["index"]]
                    with zf.open(info) as source, file_open(target_path, "wb") as target:
                        while chunk := source.read(_COPY_CHUNK_BYTES):
                            extracted_bytes += len(chunk)
                            twbx_extractor._check_total_size_limit(extracted_bytes, max_size_bytes)
                            target.write(chunk)

            twb_file_path = _resolve_target(output_dir, plan_response["twb_relative_path"])
            if not twb_file_path.is_file():
                raise RustTwbxExtractorError("TWBX extractor twb file was not written.")

        if log_completion:
            _extractor_logger.info(
                f"Extracción segura de TWBX completada. TWB principal: {twb_file_path}"
            )
        return twb_file_path
    except Exception as ex:
        _extractor_logger.error("Error durante la extracción del TWBX. Limpiando residuos...")
        twbx_extractor.cleanup_temp_dir(str(output_dir))
        raise ex


def extract_selective_native(
    twbx_path_or_file: Any,
    output_dir: Path,
    *,
    max_archive_bytes: int = 524_288_000,
    max_members: int = 10_000,
    max_twb_bytes: int = 67_108_864,
    max_file_bytes: int = 524_288_000,
    max_total_bytes: int = 1_073_741_824,
    max_ratio: float = 100,
    log_completion: bool = True,
) -> Path:
    from core import twbx_extractor

    configured_binary()
    if not isinstance(output_dir, Path):
        output_dir = Path(output_dir)
    if _linked(output_dir):
        raise RustTwbxExtractorError("TWBX extractor output_dir must not traverse links.")
    output_dir = output_dir.resolve()
    if output_dir.exists() and any(output_dir.iterdir()):
        raise ValueError(
            "El directorio de extracción debe estar vacío para preservar archivos existentes."
        )
    output_dir.mkdir(parents=True, exist_ok=True)

    try:
        zip_ref, archive_size = _open_native_zip(twbx_path_or_file)

        with zip_ref as zf:
            infos = zf.infolist()
            entries = _zip_entries(infos)
            twb_plan = plan_selective_twb_native(
                entries,
                str(output_dir),
                archive_size=archive_size,
                max_archive_bytes=max_archive_bytes,
                max_members=max_members,
                max_twb_bytes=max_twb_bytes,
                max_file_bytes=max_file_bytes,
                max_total_bytes=max_total_bytes,
                max_ratio=max_ratio,
            )
            file_open = getattr(twbx_extractor, "open", builtins.open)
            twb_file_path = _resolve_target(output_dir, twb_plan["twb_relative_path"])
            twb_info = infos[twb_plan["twb_index"]]
            extracted_bytes = twbx_extractor._stream_member_to_file(
                zf,
                twb_info,
                twb_file_path,
                max_file_bytes=min(max_twb_bytes, max_file_bytes),
                max_total_bytes=max_total_bytes,
                already_extracted_bytes=0,
                max_ratio=max_ratio,
                archive_size=archive_size,
                file_open=file_open,
            )

            referenced_paths = twbx_extractor.extract_referenced_packaged_files(twb_file_path)
            member_plan = plan_selective_members_native(
                entries,
                referenced_paths,
                str(output_dir),
                archive_size=archive_size,
                max_archive_bytes=max_archive_bytes,
                max_members=max_members,
                max_file_bytes=max_file_bytes,
                max_total_bytes=max_total_bytes,
                max_ratio=max_ratio,
            )
            for item in member_plan["plan"]:
                target_path = _resolve_target(output_dir, item["relative_path"])
                info = infos[item["index"]]
                extracted_bytes += twbx_extractor._stream_member_to_file(
                    zf,
                    info,
                    target_path,
                    max_file_bytes=max_file_bytes,
                    max_total_bytes=max_total_bytes,
                    already_extracted_bytes=extracted_bytes,
                    max_ratio=max_ratio,
                    archive_size=archive_size,
                    file_open=file_open,
                )

            if not twb_file_path.is_file():
                raise RustTwbxExtractorError("TWBX extractor twb file was not written.")

        if log_completion:
            _extractor_logger.info(
                f"Extracción selectiva segura de TWBX completada. TWB principal: {twb_file_path}"
            )
        return twb_file_path
    except Exception as ex:
        _extractor_logger.error("Error durante la extracción del TWBX. Limpiando residuos...")
        twbx_extractor.cleanup_temp_dir(str(output_dir))
        raise ex


def _file_digest(path: Path) -> bytes:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(_COPY_CHUNK_BYTES):
            digest.update(chunk)
    return digest.digest()


def _snapshot_tree(root: Path) -> dict[str, tuple[bool, bytes | None]]:
    tree: dict[str, tuple[bool, bytes | None]] = {}
    for entry in sorted(root.rglob("*")):
        rel = entry.relative_to(root).as_posix()
        if entry.is_dir():
            tree[rel] = (True, None)
        else:
            tree[rel] = (False, _file_digest(entry))
    return tree


def _same_extraction(
    original_twb: Path,
    output_root: Path,
    native_twb: Path,
    shadow_root: Path,
) -> bool:
    if not isinstance(original_twb, Path) or not isinstance(native_twb, Path):
        return False
    try:
        orig_rel = original_twb.resolve().relative_to(output_root.resolve()).as_posix()
        nat_rel = native_twb.resolve().relative_to(shadow_root.resolve()).as_posix()
    except ValueError:
        return False
    if orig_rel != nat_rel:
        return False
    return _snapshot_tree(output_root.resolve()) == _snapshot_tree(shadow_root.resolve())


def _capture_stream_pos(twbx_path_or_file: Any) -> tuple[int | None, Any]:
    if isinstance(twbx_path_or_file, (str, Path)):
        return None, None
    tell_fn = getattr(twbx_path_or_file, "tell", None)
    seek_fn = getattr(twbx_path_or_file, "seek", None)
    if callable(tell_fn) and callable(seek_fn):
        try:
            pos = tell_fn()
            if isinstance(pos, int):
                return pos, seek_fn
        except OSError:
            return None, None
    return None, None


def dispatch_extract(
    extractor: TWBXExtractor,
    twbx_path_or_file: Any,
    output_dir: Path,
) -> Path:
    from core.twbx_extractor import cleanup_temp_dir

    mode = configured_mode()
    if mode == "python":
        return extractor._extract_python(twbx_path_or_file, output_dir)
    if mode == "rust":
        return extract_native(
            twbx_path_or_file,
            output_dir,
            max_size_bytes=extractor.max_size_bytes,
            max_ratio=extractor.max_ratio,
        )
    stream_pos, stream_seek = _capture_stream_pos(twbx_path_or_file)
    try:
        original = extractor._extract_python(twbx_path_or_file, output_dir)
    except Exception:
        _logger.info("rust_twbx_extractor status=python_error")
        raise
    shadow_dir = Path(tempfile.mkdtemp())
    try:
        if stream_pos is not None and callable(stream_seek):
            stream_seek(stream_pos)
        native = extract_native(
            twbx_path_or_file,
            shadow_dir,
            max_size_bytes=extractor.max_size_bytes,
            max_ratio=extractor.max_ratio,
            log_completion=False,
        )
        status = (
            "match"
            if _same_extraction(original, Path(output_dir), native, shadow_dir)
            else "mismatch"
        )
    except Exception:
        status = "rejected"
    finally:
        cleanup_temp_dir(str(shadow_dir))
    _logger.info("rust_twbx_extractor status=%s", status)
    return original


def dispatch_extract_selective(
    extractor: TWBXExtractor,
    twbx_path_or_file: Any,
    output_dir: Path,
) -> Path:
    from core.twbx_extractor import cleanup_temp_dir

    mode = configured_mode()
    if mode == "python":
        return extractor._extract_selective_python(twbx_path_or_file, output_dir)
    if mode == "rust":
        return extract_selective_native(
            twbx_path_or_file,
            output_dir,
            max_archive_bytes=extractor.max_archive_bytes,
            max_members=extractor.max_members,
            max_twb_bytes=extractor.max_twb_bytes,
            max_file_bytes=extractor.max_file_bytes,
            max_total_bytes=extractor.max_total_bytes,
            max_ratio=extractor.max_ratio,
        )
    stream_pos, stream_seek = _capture_stream_pos(twbx_path_or_file)
    try:
        original = extractor._extract_selective_python(twbx_path_or_file, output_dir)
    except Exception:
        _logger.info("rust_twbx_extractor status=python_error")
        raise
    shadow_dir = Path(tempfile.mkdtemp())
    try:
        if stream_pos is not None and callable(stream_seek):
            stream_seek(stream_pos)
        native = extract_selective_native(
            twbx_path_or_file,
            shadow_dir,
            max_archive_bytes=extractor.max_archive_bytes,
            max_members=extractor.max_members,
            max_twb_bytes=extractor.max_twb_bytes,
            max_file_bytes=extractor.max_file_bytes,
            max_total_bytes=extractor.max_total_bytes,
            max_ratio=extractor.max_ratio,
            log_completion=False,
        )
        status = (
            "match"
            if _same_extraction(original, Path(output_dir), native, shadow_dir)
            else "mismatch"
        )
    except Exception:
        status = "rejected"
    finally:
        cleanup_temp_dir(str(shadow_dir))
    _logger.info("rust_twbx_extractor status=%s", status)
    return original


__all__ = [
    "BINARY_ENV",
    "MAX_ENTRIES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustTwbxExtractorError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_extract",
    "dispatch_extract_selective",
    "extract_native",
    "extract_selective_native",
    "parse_response",
    "plan_extract_native",
    "plan_selective_members_native",
    "plan_selective_twb_native",
]
