import hashlib
import logging
import ntpath
import os
import re
import shutil
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import Any

from core.rust_twbx_extractor import (
    configured_mode,
    dispatch_extract,
    dispatch_extract_selective,
)

logger = logging.getLogger("TWBXExtractor")
_windows_is_reserved = getattr(
    ntpath, "isreserved", lambda value: PureWindowsPath(value).is_reserved()
)

DEFAULT_MAX_UNCOMPRESSED_SIZE = 524288000
DEFAULT_MAX_EXPANSION_RATIO = 100
DEFAULT_MAX_ARCHIVE_BYTES = 524288000
DEFAULT_MAX_MEMBERS = 10000
DEFAULT_MAX_TWB_BYTES = 67_108_864
DEFAULT_MAX_FILE_BYTES = 524_288_000
DEFAULT_MAX_SELECTIVE_TOTAL_BYTES = 1_073_741_824
_COPY_CHUNK_BYTES = 65536
_REFERENCED_SUFFIXES = frozenset({".csv", ".hyper", ".xls", ".xlsx"})
_DRIVE_PREFIX_RE = re.compile(r"^[A-Za-z]:/")
_UNSAFE_PROLOG_RE = re.compile(rb"<!\s*(?:doctype|entity)\b", re.IGNORECASE)


def _is_symlink_info(info: zipfile.ZipInfo) -> bool:
    return ((info.external_attr >> 16) & 0o170000) == 0o120000


def _measure_stream_size(stream: Any) -> int:
    tell = getattr(stream, "tell", None)
    seek = getattr(stream, "seek", None)
    if not (callable(tell) and callable(seek)):
        return 0
    try:
        position = tell()
        seek(0, os.SEEK_END)
        end = tell()
        seek(position, os.SEEK_SET)
        return max(0, int(end))
    except (OSError, ValueError, TypeError):
        return 0


def _check_archive_size(archive_size: int, max_archive_bytes: int) -> None:
    if max_archive_bytes < 0 or archive_size > max_archive_bytes:
        raise ValueError(
            f"Límite de tamaño del archivo TWBX superado. "
            f"Límite: {max_archive_bytes} bytes, Requerido: {archive_size} bytes."
        )


def _check_member_budget(member_count: int, max_members: int) -> None:
    if max_members < 0 or member_count > max_members:
        raise ValueError(
            f"Límite de miembros del archivo TWBX superado. "
            f"Límite: {max_members}, Requerido: {member_count}."
        )


def _check_file_size_limit(file_size: int, max_file_bytes: int) -> None:
    if max_file_bytes < 0 or file_size > max_file_bytes:
        raise ValueError(
            f"Límite de tamaño descomprimido por archivo superado. "
            f"Límite: {max_file_bytes} bytes, Requerido: {file_size} bytes."
        )


def _check_total_size_limit(total_size: int, max_total_bytes: int) -> None:
    if max_total_bytes < 0 or total_size > max_total_bytes:
        raise ValueError(
            f"Límite de tamaño descomprimido superado. "
            f"Límite: {max_total_bytes} bytes, Requerido: {total_size} bytes."
        )


def _check_expansion_ratio(
    total_uncompressed_size: int,
    archive_size: int,
    total_compressed_size: int,
    max_ratio: float,
) -> None:
    compressed_basis = archive_size if archive_size > 0 else total_compressed_size
    if total_uncompressed_size > 0:
        if compressed_basis <= 0 or max_ratio < 0:
            raise ValueError(
                f"Ratio de expansión anormal detectado (posible Zip Bomb). "
                f"Ratio: inf, Límite: {max_ratio}"
            )
        ratio = total_uncompressed_size / compressed_basis
        if ratio > max_ratio:
            raise ValueError(
                f"Ratio de expansión anormal detectado (posible Zip Bomb). "
                f"Ratio: {ratio:.2f}, Límite: {max_ratio}"
            )


def _has_unsafe_member_part(member: str) -> bool:
    if not member or "\x00" in member or ":" in member:
        return True
    return any(
        part not in {".", ".."} and (part.endswith((".", " ")) or _windows_is_reserved(part))
        for part in PureWindowsPath(member).parts
    )


def _resolve_relative_parts(member: str) -> list[str]:
    if member.startswith(("/", "\\")):
        raise ValueError(
            f"Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
        )
    parts: list[str] = []
    for segment in re.split(r"[/\\]", member):
        if not segment or segment == ".":
            continue
        if segment == "..":
            if not parts:
                raise ValueError(
                    f"Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
                )
            parts.pop()
        else:
            parts.append(segment)
    return parts


def _validate_zip_members(
    infos: list[zipfile.ZipInfo],
    output_dir: Path,
) -> tuple[list[tuple[int, zipfile.ZipInfo, Path, str, bool]], int]:
    extracted_files: set[Path] = set()
    validated: list[tuple[int, zipfile.ZipInfo, Path, str, bool]] = []
    twb_index: int | None = None
    for index, info in enumerate(infos):
        member = info.filename
        if _is_symlink_info(info) or _has_unsafe_member_part(member):
            raise ValueError(f"Ruta de extracción insegura dentro del TWBX: {member}")
        rel_parts = _resolve_relative_parts(member)
        is_dir = bool(info.is_dir() or member.endswith("/") or member.endswith("\\"))
        if not is_dir and not rel_parts:
            raise ValueError(f"Ruta de extracción insegura dentro del TWBX: {member}")
        rel_posix = "/".join(rel_parts)
        target_path = (output_dir / rel_posix).resolve() if rel_posix else output_dir
        try:
            target_path.relative_to(output_dir)
        except ValueError as err:
            raise ValueError(
                f"Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
            ) from err
        if not is_dir:
            if target_path in extracted_files:
                raise ValueError(f"Ruta de extracción duplicada dentro del TWBX: {member}")
            extracted_files.add(target_path)
            if member.lower().endswith(".twb"):
                twb_index = index
        validated.append((index, info, target_path, rel_posix, is_dir))
    if twb_index is None:
        raise FileNotFoundError("No se encontró ningún archivo .twb principal en el paquete .twbx")
    return validated, twb_index


def _check_xml_prolog(twb_path: Path) -> None:
    prolog = bytearray()
    with open(twb_path, "rb") as handle:
        while len(prolog) < 65536:
            chunk = handle.read(4096)
            if not chunk:
                break
            prolog.extend(chunk)
            lowered = bytes(prolog).lower()
            workbook_pos = lowered.find(b"<workbook")
            if workbook_pos != -1:
                if _UNSAFE_PROLOG_RE.search(lowered[:workbook_pos]):
                    raise ValueError("El archivo .twb contiene declaraciones DTD/ENTITY no permitidas.")
                return
    if _UNSAFE_PROLOG_RE.search(bytes(prolog)):
        raise ValueError("El archivo .twb contiene declaraciones DTD/ENTITY no permitidas.")


def extract_referenced_packaged_files(twb_path: Path) -> list[str]:
    _check_xml_prolog(twb_path)
    referenced: list[str] = []
    seen: set[str] = set()
    try:
        for _event, elem in ET.iterparse(twb_path, events=("end",)):
            tag = elem.tag.rsplit("}", 1)[-1] if "}" in elem.tag else elem.tag
            if tag == "connection":
                for key in ("dbname", "filename"):
                    raw = str(elem.attrib.get(key, "")).replace("\\", "/").strip()
                    if not raw or "\x00" in raw or _DRIVE_PREFIX_RE.match(raw):
                        continue
                    path = PurePosixPath(raw)
                    if (
                        path.is_absolute()
                        or ".." in path.parts
                        or path.suffix.lower() not in _REFERENCED_SUFFIXES
                    ):
                        continue
                    normalized = "/".join(part for part in path.parts if part not in {"", "."})
                    if normalized and normalized not in seen:
                        seen.add(normalized)
                        referenced.append(normalized)
            elem.clear()
    except ET.ParseError as err:
        raise ValueError(f"El archivo .twb no contiene XML válido: {err}") from err
    return referenced


def _stream_member_to_file(
    zf: zipfile.ZipFile,
    info: zipfile.ZipInfo,
    target_path: Path,
    *,
    max_file_bytes: int,
    max_total_bytes: int,
    already_extracted_bytes: int,
    max_ratio: float,
    archive_size: int,
    file_open: Any = open,
) -> int:
    target_path.parent.mkdir(parents=True, exist_ok=True)
    entry_basis = info.compress_size if info.compress_size > 0 else archive_size
    file_bytes = 0
    with zf.open(info) as source, file_open(target_path, "wb") as target:
        while chunk := source.read(_COPY_CHUNK_BYTES):
            file_bytes += len(chunk)
            _check_file_size_limit(file_bytes, max_file_bytes)
            _check_total_size_limit(already_extracted_bytes + file_bytes, max_total_bytes)
            _check_expansion_ratio(file_bytes, 0, entry_basis, max_ratio)
            target.write(chunk)
    return file_bytes


class TWBXExtractor:

    def __init__(
        self,
        max_size_bytes: int = DEFAULT_MAX_UNCOMPRESSED_SIZE,
        max_ratio: float = DEFAULT_MAX_EXPANSION_RATIO,
        *,
        max_archive_bytes: int = DEFAULT_MAX_ARCHIVE_BYTES,
        max_members: int = DEFAULT_MAX_MEMBERS,
        max_file_bytes: int = DEFAULT_MAX_FILE_BYTES,
        max_total_bytes: int = DEFAULT_MAX_SELECTIVE_TOTAL_BYTES,
        max_twb_bytes: int = DEFAULT_MAX_TWB_BYTES,
    ) -> None:
        self.max_size_bytes = max_size_bytes
        self.max_ratio = max_ratio
        self.max_archive_bytes = max_archive_bytes
        self.max_members = max_members
        self.max_file_bytes = max_file_bytes
        self.max_total_bytes = max_total_bytes
        self.max_twb_bytes = max_twb_bytes

    def calculate_sha256(self, file_path: Path) -> str:
        sha256 = hashlib.sha256()
        with open(file_path, "rb") as f:
            for chunk in iter(lambda: f.read(8192), b""):
                sha256.update(chunk)
        return sha256.hexdigest()

    def _preflight_rust_budgets(self, twbx_path_or_file: Any, output_dir: Path) -> None:
        from core.rust_twbx_extractor import _linked, configured_binary

        configured_binary()
        out = output_dir if isinstance(output_dir, Path) else Path(output_dir)
        if _linked(out):
            return
        resolved_out = out.resolve()
        if resolved_out.exists() and any(resolved_out.iterdir()):
            return
        if isinstance(twbx_path_or_file, (str, Path)):
            raw_archive = Path(twbx_path_or_file)
            if _linked(raw_archive):
                return
            archive_path = raw_archive.resolve()
            if not zipfile.is_zipfile(archive_path):
                return
            archive_size = archive_path.stat().st_size
            _check_archive_size(archive_size, self.max_archive_bytes)
            with zipfile.ZipFile(archive_path, "r") as zf:
                _check_member_budget(len(zf.infolist()), self.max_members)
        else:
            archive_size = _measure_stream_size(twbx_path_or_file)
            _check_archive_size(archive_size, self.max_archive_bytes)
            tell = getattr(twbx_path_or_file, "tell", None)
            seek = getattr(twbx_path_or_file, "seek", None)
            position = tell() if callable(tell) else None
            try:
                with zipfile.ZipFile(twbx_path_or_file, "r") as zf:
                    infos = zf.infolist()
                    _check_member_budget(len(infos), self.max_members)
                    total_uncompressed = sum(info.file_size for info in infos)
                    total_compressed = sum(info.compress_size for info in infos)
                    if total_uncompressed <= self.max_size_bytes:
                        _check_expansion_ratio(
                            total_uncompressed,
                            archive_size,
                            total_compressed,
                            self.max_ratio,
                        )
            finally:
                if position is not None and callable(seek):
                    seek(position, os.SEEK_SET)

    def _open_zip(self, twbx_path_or_file: Any) -> tuple[zipfile.ZipFile, int]:
        if isinstance(twbx_path_or_file, (str, Path)):
            archive_path = Path(twbx_path_or_file).resolve()
            if not zipfile.is_zipfile(archive_path):
                raise ValueError(
                    f"El archivo especificado no es un archivo ZIP válido: {archive_path}"
                )
            archive_size = archive_path.stat().st_size
            _check_archive_size(archive_size, self.max_archive_bytes)
            return zipfile.ZipFile(archive_path, "r"), archive_size
        archive_size = _measure_stream_size(twbx_path_or_file)
        _check_archive_size(archive_size, self.max_archive_bytes)
        return zipfile.ZipFile(twbx_path_or_file, "r"), archive_size

    def _extract_python(self, twbx_path_or_file: Any, output_dir: Path) -> Path:
        output_dir = output_dir.resolve()
        if output_dir.exists() and any(output_dir.iterdir()):
            raise ValueError(
                "El directorio de extracción debe estar vacío para preservar archivos existentes."
            )
        output_dir.mkdir(parents=True, exist_ok=True)

        twb_file_path: Path | None = None
        total_uncompressed_size = 0
        total_compressed_size = 0

        try:
            zip_ref, archive_size = self._open_zip(twbx_path_or_file)

            with zip_ref as zf:
                infos = zf.infolist()
                _check_member_budget(len(infos), self.max_members)
                for info in infos:
                    total_uncompressed_size += info.file_size
                    total_compressed_size += info.compress_size

                _check_total_size_limit(total_uncompressed_size, self.max_size_bytes)

                _check_expansion_ratio(
                    total_uncompressed_size,
                    archive_size,
                    total_compressed_size,
                    self.max_ratio,
                )

                extracted_files: set[Path] = set()
                extracted_bytes = 0
                for info in infos:
                    member = info.filename
                    if _is_symlink_info(info) or _has_unsafe_member_part(member):
                        raise ValueError(f"Ruta de extracción insegura dentro del TWBX: {member}")
                    target_path = Path(output_dir / member).resolve()

                    try:
                        target_path.relative_to(output_dir)
                    except ValueError as e:
                        raise ValueError(
                            f"Ruta de extracción maliciosa detectada / Ruta insegura dentro del TWBX: {member} (Zip Slip)"
                        ) from e

                    if member.endswith("/"):
                        target_path.mkdir(parents=True, exist_ok=True)
                    else:
                        if target_path in extracted_files:
                            raise ValueError(
                                f"Ruta de extracción duplicada dentro del TWBX: {member}"
                            )
                        extracted_files.add(target_path)
                        target_path.parent.mkdir(parents=True, exist_ok=True)
                        with zf.open(info) as source, open(target_path, "wb") as target:
                            while chunk := source.read(_COPY_CHUNK_BYTES):
                                extracted_bytes += len(chunk)
                                _check_total_size_limit(extracted_bytes, self.max_size_bytes)
                                target.write(chunk)

                        if member.lower().endswith(".twb"):
                            twb_file_path = target_path

            if not twb_file_path:
                raise FileNotFoundError(
                    "No se encontró ningún archivo .twb principal en el paquete .twbx"
                )

            logger.info(f"Extracción segura de TWBX completada. TWB principal: {twb_file_path}")
            return twb_file_path

        except Exception as ex:
            logger.error("Error durante la extracción del TWBX. Limpiando residuos...")
            cleanup_temp_dir(str(output_dir))
            raise ex

    def _extract_selective_python(self, twbx_path_or_file: Any, output_dir: Path) -> Path:
        output_dir = output_dir.resolve()
        if output_dir.exists() and any(output_dir.iterdir()):
            raise ValueError(
                "El directorio de extracción debe estar vacío para preservar archivos existentes."
            )
        output_dir.mkdir(parents=True, exist_ok=True)

        try:
            zip_ref, archive_size = self._open_zip(twbx_path_or_file)
            with zip_ref as zf:
                infos = zf.infolist()
                _check_member_budget(len(infos), self.max_members)
                validated, twb_index = _validate_zip_members(infos, output_dir)
                _, twb_info, twb_target, _twb_rel, _ = validated[twb_index]

                effective_twb_limit = min(self.max_twb_bytes, self.max_file_bytes)
                _check_file_size_limit(twb_info.file_size, effective_twb_limit)
                _check_total_size_limit(twb_info.file_size, self.max_total_bytes)
                twb_basis = twb_info.compress_size if twb_info.compress_size > 0 else archive_size
                _check_expansion_ratio(twb_info.file_size, 0, twb_basis, self.max_ratio)

                extracted_bytes = _stream_member_to_file(
                    zf,
                    twb_info,
                    twb_target,
                    max_file_bytes=effective_twb_limit,
                    max_total_bytes=self.max_total_bytes,
                    already_extracted_bytes=0,
                    max_ratio=self.max_ratio,
                    archive_size=archive_size,
                    file_open=open,
                )

                referenced_paths = extract_referenced_packaged_files(twb_target)
                exact_map: dict[str, int] = {}
                ci_map: dict[str, list[int]] = {}
                for idx, _info, _target, rel_posix, is_dir in validated:
                    if is_dir:
                        continue
                    exact_map[rel_posix] = idx
                    ci_map.setdefault(rel_posix.lower(), []).append(idx)

                selected_indices: set[int] = set()
                for raw_ref in referenced_paths:
                    if _has_unsafe_member_part(raw_ref):
                        continue
                    try:
                        parts = _resolve_relative_parts(raw_ref)
                    except ValueError:
                        continue
                    if not parts:
                        continue
                    normalized = "/".join(parts)
                    if normalized in exact_map:
                        if exact_map[normalized] != twb_index:
                            selected_indices.add(exact_map[normalized])
                        continue
                    candidates = ci_map.get(normalized.lower(), ())
                    if len(candidates) == 1 and candidates[0] != twb_index:
                        selected_indices.add(candidates[0])

                declared_uncompressed = twb_info.file_size
                declared_compressed = twb_info.compress_size
                selected_items: list[tuple[zipfile.ZipInfo, Path]] = []
                for idx, info, target_path, _rel_posix, is_dir in validated:
                    if is_dir or idx not in selected_indices:
                        continue
                    _check_file_size_limit(info.file_size, self.max_file_bytes)
                    item_basis = info.compress_size if info.compress_size > 0 else archive_size
                    _check_expansion_ratio(info.file_size, 0, item_basis, self.max_ratio)
                    declared_uncompressed += info.file_size
                    declared_compressed += info.compress_size
                    selected_items.append((info, target_path))

                _check_total_size_limit(declared_uncompressed, self.max_total_bytes)
                total_basis = declared_compressed if declared_compressed > 0 else archive_size
                _check_expansion_ratio(declared_uncompressed, 0, total_basis, self.max_ratio)

                for info, target_path in selected_items:
                    extracted_bytes += _stream_member_to_file(
                        zf,
                        info,
                        target_path,
                        max_file_bytes=self.max_file_bytes,
                        max_total_bytes=self.max_total_bytes,
                        already_extracted_bytes=extracted_bytes,
                        max_ratio=self.max_ratio,
                        archive_size=archive_size,
                        file_open=open,
                    )

            logger.info(
                f"Extracción selectiva segura de TWBX completada. TWB principal: {twb_target}"
            )
            return twb_target

        except Exception as ex:
            logger.error("Error durante la extracción del TWBX. Limpiando residuos...")
            cleanup_temp_dir(str(output_dir))
            raise ex

    def extract(self, twbx_path_or_file: Any, output_dir: Path) -> Path:
        if configured_mode() == "rust":
            self._preflight_rust_budgets(twbx_path_or_file, output_dir)
        return dispatch_extract(self, twbx_path_or_file, output_dir)

    def extract_selective(self, twbx_path_or_file: Any, output_dir: Path) -> Path:
        return dispatch_extract_selective(self, twbx_path_or_file, output_dir)


def extract_twb_from_twbx(file_obj: Any, *, selective: bool = False) -> tuple[str, str]:
    temp_dir = tempfile.mkdtemp()
    try:
        extractor = TWBXExtractor()
        if selective:
            twb_path = extractor.extract_selective(file_obj, Path(temp_dir))
        else:
            twb_path = extractor.extract(file_obj, Path(temp_dir))
        return str(twb_path), temp_dir
    except Exception as e:
        cleanup_temp_dir(temp_dir)
        raise e


def cleanup_temp_dir(temp_dir: str) -> None:
    if os.path.exists(temp_dir):
        shutil.rmtree(temp_dir, ignore_errors=True)
