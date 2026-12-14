from __future__ import annotations

import json
import logging
import os
import stat
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, Failure, RustBridge
from core.validation.expected_sheets import normalizar

PROTOCOL = "dataviz.validate_pbip_output.v1"
MODE_ENV = "DATAVIZ_VALIDATE_PBIP_OUTPUT_MODE"
BINARY_ENV = "DATAVIZ_VALIDATE_PBIP_OUTPUT_BINARY"
MAX_BYTES = 16 * 1024 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 12 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_DEPTH = 32
MAX_NODES = 200_000
MAX_FILES = 4_096
MAX_ITEMS = 8_192
MAX_PATH_BYTES = 16_384
TIMEOUT_SECONDS = 10.0

_RESULT_BASE_KEYS = frozenset(
    {
        "exito",
        "total_creadas",
        "total_visuales",
        "faltantes",
        "dax_residuals",
        "errores",
        "paginas_vacias_esperadas",
        "mensaje",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustValidatePbipOutputError(ValueError):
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
    "rust_validate_pbip_output",
    "Validate PBIP output",
    RustValidatePbipOutputError,
    _limits,
    logger=_logger,
    messages={Failure.REQUEST_UNENCODABLE: "{label} request is not serializable.", Failure.RESPONSE_UNSUPPORTED: "{label} response status is invalid."},
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-validate-pbip-output", BINARY_ENV, RustValidatePbipOutputError, "Validate PBIP output",
        check_override_parents=False,
    )


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustValidatePbipOutputError("Validate PBIP output path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustValidatePbipOutputError(
            "Validate PBIP output path must be valid UTF-8."
        ) from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustValidatePbipOutputError("Validate PBIP output path budget exceeded.")


def _check_not_symlink_or_junction(path: Path) -> None:
    if path.is_symlink() or _is_junction(path):
        raise RustValidatePbipOutputError(
            "Validate PBIP output must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise RustValidatePbipOutputError(
            "Validate PBIP output must not traverse symlinks or junctions."
        )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    _check_not_symlink_or_junction(anchor)
    rel = path.relative_to(anchor)
    cur = anchor
    for part in rel.parts:
        cur = cur / part
        _check_not_symlink_or_junction(cur)


def _read_bounded_text(
    path: Path,
    anchor: Path,
    resolved_root: Path,
    total_bytes: list[int],
    total_files: list[int],
    *,
    catch_os_error: bool,
    catch_decode_error: bool,
) -> tuple[bool, str]:
    _check_path_budget(str(path))
    _check_no_symlink_chain(path, anchor)
    try:
        st = path.lstat()
    except OSError:
        if catch_os_error:
            return False, ""
        raise RustValidatePbipOutputError("Validate PBIP output failed to stat file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustValidatePbipOutputError(
            "Validate PBIP output must not read symlink or junction files."
        )
    if not stat.S_ISREG(st.st_mode):
        if catch_os_error:
            return False, ""
        raise RustValidatePbipOutputError("Validate PBIP output requires regular files.")
    try:
        resolved = path.resolve(strict=True)
    except OSError:
        if catch_os_error:
            return False, ""
        raise RustValidatePbipOutputError("Validate PBIP output failed to resolve file.") from None
    if not resolved.is_relative_to(resolved_root):
        raise RustValidatePbipOutputError("Validate PBIP output file escapes root directory.")
    total_files[0] += 1
    if total_files[0] > MAX_FILES:
        raise RustValidatePbipOutputError("Validate PBIP output file count budget exceeded.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustValidatePbipOutputError("Validate PBIP output file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError:
        if catch_os_error:
            return False, ""
        raise RustValidatePbipOutputError("Validate PBIP output failed to read file.") from None
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustValidatePbipOutputError("Validate PBIP output file exceeds byte budget.")
    total_bytes[0] += len(raw_bytes)
    if total_bytes[0] > MAX_TOTAL_FILE_BYTES:
        raise RustValidatePbipOutputError("Validate PBIP output total file budget exceeded.")
    try:
        decoded = raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        if catch_decode_error:
            return False, ""
        raise RustValidatePbipOutputError(
            "Validate PBIP output file must be valid UTF-8."
        ) from None
    return True, decoded.replace("\r\n", "\n").replace("\r", "\n")


def _list_dir_bounded(path: Path) -> list[str]:
    try:
        entries = os.listdir(path)
    except OSError:
        raise RustValidatePbipOutputError(
            "Validate PBIP output failed to list directory."
        ) from None
    if len(entries) > MAX_ITEMS:
        raise RustValidatePbipOutputError("Validate PBIP output directory entry budget exceeded.")
    for entry in entries:
        _check_path_budget(entry)
    return entries


def _collect_tmdl_files(
    tables_dir: Path,
    resolved_root: Path,
    total_bytes: list[int],
    total_files: list[int],
    *,
    sorted_order: bool,
    catch_decode_error: bool,
) -> tuple[bool, list[str], list[dict[str, Any]]]:
    _check_not_symlink_or_junction(tables_dir)
    if not tables_dir.exists():
        return False, [], []
    if not tables_dir.is_dir():
        return False, [], []
    resolved_dir = tables_dir.resolve()
    if not resolved_dir.is_relative_to(resolved_root):
        raise RustValidatePbipOutputError("Validate PBIP output tables directory escapes root.")
    raw_entries = _list_dir_bounded(tables_dir)
    iter_entries = sorted(raw_entries) if sorted_order else raw_entries
    tmdl_files: list[dict[str, Any]] = []
    for filename in iter_entries:
        if not filename.endswith(".tmdl"):
            continue
        readable, content = _read_bounded_text(
            tables_dir / filename,
            tables_dir,
            resolved_root,
            total_bytes,
            total_files,
            catch_os_error=True,
            catch_decode_error=catch_decode_error,
        )
        tmdl_files.append({"filename": filename, "readable": readable, "content": content})
    return True, raw_entries, tmdl_files


def _read_page_display_name_bounded(
    page_json: Path,
    anchor: Path,
    resolved_root: Path,
    total_bytes: list[int],
    total_files: list[int],
) -> tuple[bool, str]:
    _check_no_symlink_chain(page_json, anchor)
    if not page_json.exists():
        return False, ""
    readable, text = _read_bounded_text(
        page_json,
        anchor,
        resolved_root,
        total_bytes,
        total_files,
        catch_os_error=True,
        catch_decode_error=False,
    )
    if not readable:
        return True, ""
    try:
        data = json.loads(text)
    except json.JSONDecodeError:
        return True, ""
    if isinstance(data, dict):
        value = data.get("displayName")
        if isinstance(value, str):
            return True, value
    return True, ""


def _collect_pages_for_bindings(
    pages_dir: Path,
    resolved_root: Path,
    total_bytes: list[int],
    total_files: list[int],
) -> tuple[bool, list[dict[str, Any]]]:
    _check_not_symlink_or_junction(pages_dir)
    if not pages_dir.exists() or not pages_dir.is_dir():
        return False, []
    resolved_pages = pages_dir.resolve()
    if not resolved_pages.is_relative_to(resolved_root):
        raise RustValidatePbipOutputError("Validate PBIP output pages directory escapes root.")
    pages: list[dict[str, Any]] = []
    for page_dir_name in _list_dir_bounded(pages_dir):
        page_path = pages_dir / page_dir_name
        _check_not_symlink_or_junction(page_path)
        if not page_path.is_dir():
            continue
        _, display_name = _read_page_display_name_bounded(
            page_path / "page.json",
            page_path,
            resolved_root,
            total_bytes,
            total_files,
        )
        visuals_path = page_path / "visuals"
        _check_not_symlink_or_junction(visuals_path)
        if not visuals_path.is_dir():
            continue
        visuals: list[dict[str, Any]] = []
        for vd in _list_dir_bounded(visuals_path):
            vd_path = visuals_path / vd
            _check_not_symlink_or_junction(vd_path)
            vj = vd_path / "visual.json"
            _check_not_symlink_or_junction(vj)
            if vj.exists():
                readable, content = _read_bounded_text(
                    vj,
                    visuals_path,
                    resolved_root,
                    total_bytes,
                    total_files,
                    catch_os_error=True,
                    catch_decode_error=True,
                )
                visuals.append({"folder": vd, "readable": readable, "content": content})
        pages.append(
            {
                "folder": page_dir_name,
                "display_name": display_name,
                "normalized_display_name": normalizar(display_name),
                "visuals": visuals,
            }
        )
    return True, pages


def _collect_report_candidate(
    project_dir: Path,
    resolved_root: Path,
    key: str,
    *,
    is_pbip_ref: bool,
    total_bytes: list[int],
    total_files: list[int],
) -> dict[str, Any]:
    report_dir = project_dir / key
    _check_no_symlink_chain(report_dir, project_dir)
    is_dir = report_dir.is_dir()
    pages_path_str = os.path.join(os.path.join(str(project_dir), key), "definition", "pages")
    _check_path_budget(pages_path_str)
    pages_dir = report_dir / "definition" / "pages"
    _check_no_symlink_chain(pages_dir, project_dir)
    pages_dir_exists = pages_dir.exists() and pages_dir.is_dir()
    pages_json_exists = False
    pages: list[dict[str, Any]] = []
    if pages_dir_exists:
        resolved_pages = pages_dir.resolve()
        if not resolved_pages.is_relative_to(resolved_root):
            raise RustValidatePbipOutputError("Validate PBIP output pages directory escapes root.")
        pages_json = pages_dir / "pages.json"
        _check_not_symlink_or_junction(pages_json)
        pages_json_exists = pages_json.exists()
        for folder in _list_dir_bounded(pages_dir):
            page_path = pages_dir / folder
            _check_not_symlink_or_junction(page_path)
            if not page_path.is_dir():
                continue
            page_json_exists, display_name = _read_page_display_name_bounded(
                page_path / "page.json",
                page_path,
                resolved_root,
                total_bytes,
                total_files,
            )
            visuals_dir = page_path / "visuals"
            _check_not_symlink_or_junction(visuals_dir)
            visuals_dir_exists = visuals_dir.exists() and visuals_dir.is_dir()
            visuals: list[dict[str, Any]] = []
            if visuals_dir_exists:
                for vd in _list_dir_bounded(visuals_dir):
                    vd_path = visuals_dir / vd
                    _check_not_symlink_or_junction(vd_path)
                    vd_is_dir = vd_path.is_dir()
                    vj = vd_path / "visual.json"
                    _check_not_symlink_or_junction(vj)
                    vj_exists = vj.exists()
                    readable = False
                    content = ""
                    if vj_exists:
                        readable, content = _read_bounded_text(
                            vj,
                            visuals_dir,
                            resolved_root,
                            total_bytes,
                            total_files,
                            catch_os_error=True,
                            catch_decode_error=True,
                        )
                    visuals.append(
                        {
                            "folder": vd,
                            "is_dir": vd_is_dir,
                            "visual_json_exists": vj_exists,
                            "readable": readable,
                            "content": content,
                        }
                    )
            pages.append(
                {
                    "folder": folder,
                    "page_json_exists": page_json_exists,
                    "display_name": display_name,
                    "normalized_display_name": normalizar(display_name),
                    "visuals_dir_exists": visuals_dir_exists,
                    "visuals": visuals,
                }
            )
    return {
        "key": key,
        "is_pbip_ref": is_pbip_ref,
        "is_dir": is_dir,
        "pages_path": pages_path_str,
        "pages_dir_exists": pages_dir_exists,
        "pages_json_exists": pages_json_exists,
        "pages": pages,
    }


def _encode_request(request: dict[str, Any]) -> bytes:
    return _BRIDGE.encode(request)


def _build_check_tmdl_residual_syntax_request(tables_folder: str) -> bytes:
    if type(tables_folder) is not str:
        raise RustValidatePbipOutputError("tables_folder must be a string.")
    _check_path_budget(tables_folder)
    tables_dir = Path(tables_folder)
    _check_not_symlink_or_junction(tables_dir)
    total_bytes = [0]
    total_files = [0]
    if tables_dir.exists() and tables_dir.is_dir():
        resolved_root = tables_dir.resolve()
        tables_dir_exists, _, tmdl_files = _collect_tmdl_files(
            tables_dir,
            resolved_root,
            total_bytes,
            total_files,
            sorted_order=True,
            catch_decode_error=False,
        )
    else:
        tables_dir_exists = False
        tmdl_files = []
    return _encode_request(
        {
            "protocol": PROTOCOL,
            "op": "check_tmdl_residual_syntax",
            "tables_dir_exists": tables_dir_exists,
            "tmdl_files": tmdl_files,
        }
    )


def _build_check_semantic_bindings_request(
    path_pages: str,
    tables_folder: str,
    expected_empty_pages: set[str] | None,
) -> bytes:
    if type(path_pages) is not str or type(tables_folder) is not str:
        raise RustValidatePbipOutputError("path_pages and tables_folder must be strings.")
    _check_path_budget(path_pages)
    _check_path_budget(tables_folder)
    if expected_empty_pages is not None:
        if not isinstance(expected_empty_pages, (set, frozenset, list, tuple)):
            raise RustValidatePbipOutputError("expected_empty_pages must be a set or None.")
        if len(expected_empty_pages) > MAX_ITEMS:
            raise RustValidatePbipOutputError("expected_empty_pages budget exceeded.")
        for item in expected_empty_pages:
            if type(item) is not str:
                raise RustValidatePbipOutputError("expected_empty_pages entries must be strings.")
            _check_path_budget(item)

    total_bytes = [0]
    total_files = [0]
    tables_dir = Path(tables_folder)
    _check_not_symlink_or_junction(tables_dir)
    if tables_dir.exists():
        if not tables_dir.is_dir():
            raise RustValidatePbipOutputError("tables_folder must be a directory.")
        tables_dir_exists, _, tmdl_files = _collect_tmdl_files(
            tables_dir,
            tables_dir.resolve(),
            total_bytes,
            total_files,
            sorted_order=False,
            catch_decode_error=True,
        )
    else:
        tables_dir_exists = False
        tmdl_files = []

    pages_dir = Path(path_pages)
    _check_not_symlink_or_junction(pages_dir)
    if pages_dir.exists() and pages_dir.is_dir():
        pages_dir_exists, pages = _collect_pages_for_bindings(
            pages_dir,
            pages_dir.resolve(),
            total_bytes,
            total_files,
        )
    else:
        pages_dir_exists = False
        pages = []

    encoded_empty = sorted(expected_empty_pages) if expected_empty_pages is not None else None
    return _encode_request(
        {
            "protocol": PROTOCOL,
            "op": "check_semantic_bindings",
            "tables_dir_exists": tables_dir_exists,
            "tmdl_files": tmdl_files,
            "pages_dir_exists": pages_dir_exists,
            "pages": pages,
            "expected_empty_pages": encoded_empty,
        }
    )


def _validate_relative_report_path(report_path: str) -> None:
    _check_path_budget(report_path)
    if report_path.startswith(("/", "\\")):
        raise RustValidatePbipOutputError("PBIP report path must be relative.")
    rel = Path(report_path)
    if rel.is_absolute() or rel.drive or rel.root or ".." in rel.parts:
        raise RustValidatePbipOutputError("PBIP report path must not escape project root.")


def _build_validar_proyecto_request(
    ruta_proyecto: str,
    expected_pages: Sequence[str] | None,
    expected_empty_pages: Sequence[str] | None,
) -> bytes:
    if type(ruta_proyecto) is not str:
        raise RustValidatePbipOutputError("ruta_proyecto must be a string.")
    _check_path_budget(ruta_proyecto)

    encoded_expected_pages: list[dict[str, str]] | None = None
    if expected_pages is not None:
        if not isinstance(expected_pages, Sequence) or isinstance(expected_pages, (str, bytes)):
            raise RustValidatePbipOutputError("expected_pages must be a sequence of strings.")
        if len(expected_pages) > MAX_ITEMS:
            raise RustValidatePbipOutputError("expected_pages budget exceeded.")
        encoded_expected_pages = []
        for item in expected_pages:
            if type(item) is not str:
                raise RustValidatePbipOutputError("expected_pages entries must be strings.")
            _check_path_budget(item)
            if item:
                encoded_expected_pages.append({"raw": item, "normalized": normalizar(item)})

    encoded_expected_empty: list[str] | None = None
    if expected_empty_pages is not None:
        if not isinstance(expected_empty_pages, Sequence) or isinstance(
            expected_empty_pages, (str, bytes)
        ):
            raise RustValidatePbipOutputError("expected_empty_pages must be a sequence of strings.")
        if len(expected_empty_pages) > MAX_ITEMS:
            raise RustValidatePbipOutputError("expected_empty_pages budget exceeded.")
        encoded_expected_empty = []
        for item in expected_empty_pages:
            if type(item) is not str:
                raise RustValidatePbipOutputError("expected_empty_pages entries must be strings.")
            _check_path_budget(item)
            if item:
                encoded_expected_empty.append(normalizar(item))

    selected_pbip: str | None = None
    project_dir_str = ruta_proyecto
    if ruta_proyecto.lower().endswith(".pbip"):
        selected_pbip = os.path.basename(ruta_proyecto)
        project_dir_str = os.path.dirname(ruta_proyecto)

    total_bytes = [0]
    total_files = [0]

    project_dir = Path(project_dir_str) if project_dir_str else None
    if project_dir is not None:
        _check_not_symlink_or_junction(project_dir)

    project_exists = (
        bool(project_dir_str) and project_dir is not None and os.path.exists(project_dir_str)
    )
    root_entries: list[str] = []
    pbip_files: list[dict[str, Any]] = []
    report_candidates: list[dict[str, Any]] = []
    semantic_model: dict[str, Any] = {
        "found": False,
        "tables_dir_exists": False,
        "tables_entries": [],
        "tmdl_files": [],
        "model_bim_exists": False,
    }

    if project_exists and project_dir is not None:
        if not project_dir.is_dir():
            raise RustValidatePbipOutputError("Project path must be a directory.")
        resolved_root = project_dir.resolve()
        root_entries = _list_dir_bounded(project_dir)

        pbip_names = (
            [selected_pbip] if selected_pbip else [f for f in root_entries if f.endswith(".pbip")]
        )
        seen_pbip_refs: set[str] = set()
        for pbip_name in pbip_names:
            pbip_path = project_dir / pbip_name
            _check_not_symlink_or_junction(pbip_path)
            readable, content = _read_bounded_text(
                pbip_path,
                project_dir,
                resolved_root,
                total_bytes,
                total_files,
                catch_os_error=True,
                catch_decode_error=False,
            )
            pbip_files.append({"filename": pbip_name, "readable": readable, "content": content})
            if readable:
                try:
                    parsed_pbip = json.loads(content)
                except json.JSONDecodeError:
                    continue
                if isinstance(parsed_pbip, dict) and isinstance(parsed_pbip.get("artifacts"), list):
                    for artifact in parsed_pbip["artifacts"]:
                        if not isinstance(artifact, dict):
                            continue
                        report_obj = artifact.get("report")
                        if not isinstance(report_obj, dict):
                            continue
                        report_path = report_obj.get("path")
                        if isinstance(report_path, str) and report_path:
                            _validate_relative_report_path(report_path)
                            if report_path not in seen_pbip_refs:
                                seen_pbip_refs.add(report_path)
                                candidate_dir = project_dir / report_path
                                _check_no_symlink_chain(candidate_dir, project_dir)
                                if candidate_dir.is_dir():
                                    report_candidates.append(
                                        _collect_report_candidate(
                                            project_dir,
                                            resolved_root,
                                            report_path,
                                            is_pbip_ref=True,
                                            total_bytes=total_bytes,
                                            total_files=total_files,
                                        )
                                    )

        for item in root_entries:
            if item.endswith(".Report"):
                report_candidates.append(
                    _collect_report_candidate(
                        project_dir,
                        resolved_root,
                        item,
                        is_pbip_ref=False,
                        total_bytes=total_bytes,
                        total_files=total_files,
                    )
                )
                break

        for item in root_entries:
            if item.endswith(".SemanticModel"):
                sem_dir = project_dir / item
                _check_not_symlink_or_junction(sem_dir)
                def_dir = sem_dir / "definition"
                _check_not_symlink_or_junction(def_dir)
                tables_dir = def_dir / "tables"
                _check_not_symlink_or_junction(tables_dir)
                tables_dir_exists = tables_dir.exists()
                tables_entries: list[str] = []
                tmdl_files: list[dict[str, Any]] = []
                if tables_dir_exists:
                    if not tables_dir.is_dir():
                        raise RustValidatePbipOutputError(
                            "Semantic tables path must be a directory."
                        )
                    _, tables_entries, tmdl_files = _collect_tmdl_files(
                        tables_dir,
                        resolved_root,
                        total_bytes,
                        total_files,
                        sorted_order=True,
                        catch_decode_error=False,
                    )
                model_bim = sem_dir / "model.bim"
                _check_not_symlink_or_junction(model_bim)
                semantic_model = {
                    "found": True,
                    "tables_dir_exists": tables_dir_exists,
                    "tables_entries": tables_entries,
                    "tmdl_files": tmdl_files,
                    "model_bim_exists": model_bim.exists(),
                }
                break

    return _encode_request(
        {
            "protocol": PROTOCOL,
            "op": "validar_proyecto",
            "project_exists": project_exists,
            "root_entries": root_entries,
            "selected_pbip": selected_pbip,
            "pbip_files": pbip_files,
            "report_candidates": report_candidates,
            "semantic_model": semantic_model,
            "expected_pages": encoded_expected_pages,
            "expected_empty_pages": encoded_expected_empty,
        }
    )


def _invoke(payload: bytes) -> bytes:
    binary = configured_binary()
    return _BRIDGE.invoke(payload, time.monotonic() + TIMEOUT_SECONDS, binary=binary)


def parse_response(raw: bytes) -> dict[str, Any]:
    envelope = _BRIDGE.decode(raw, PROTOCOL)
    if envelope.get("status") != "ok":
        _BRIDGE.rejected(envelope)
    return envelope


def _verify_str_list(value: Any, label: str) -> list[str]:
    if not isinstance(value, list) or not all(type(item) is str for item in value):
        raise RustValidatePbipOutputError(
            f"Validate PBIP output {label} must be a list of strings."
        )
    return value


def _verify_resultado(resultado: Any, expect_extras: bool) -> dict[str, Any]:
    if not isinstance(resultado, dict):
        raise RustValidatePbipOutputError("Validate PBIP output resultado must be an object.")
    expected_keys = _RESULT_BASE_KEYS | ({"extras"} if expect_extras else set())
    if set(resultado) != expected_keys:
        raise RustValidatePbipOutputError("Validate PBIP output resultado schema mismatch.")
    if type(resultado["exito"]) is not bool:
        raise RustValidatePbipOutputError("Validate PBIP output exito must be a bool.")
    if type(resultado["total_creadas"]) is not int or resultado["total_creadas"] < 0:
        raise RustValidatePbipOutputError("Validate PBIP output total_creadas invalid.")
    if type(resultado["total_visuales"]) is not int or resultado["total_visuales"] < 0:
        raise RustValidatePbipOutputError("Validate PBIP output total_visuales invalid.")
    _verify_str_list(resultado["faltantes"], "faltantes")
    _verify_str_list(resultado["dax_residuals"], "dax_residuals")
    _verify_str_list(resultado["errores"], "errores")
    _verify_str_list(resultado["paginas_vacias_esperadas"], "paginas_vacias_esperadas")
    if type(resultado["mensaje"]) is not str:
        raise RustValidatePbipOutputError("Validate PBIP output mensaje must be a string.")
    if expect_extras:
        _verify_str_list(resultado["extras"], "extras")
    return resultado


def check_tmdl_residual_syntax_native(tables_folder: str) -> list[str]:
    payload = _build_check_tmdl_residual_syntax_request(tables_folder)
    resp = parse_response(_invoke(payload))
    if set(resp) != {"protocol", "status", "residuals"}:
        raise RustValidatePbipOutputError("Validate PBIP output residuals response shape invalid.")
    return _verify_str_list(resp["residuals"], "residuals")


def check_semantic_bindings_native(
    path_pages: str,
    tables_folder: str,
    expected_empty_pages: set[str] | None = None,
) -> tuple[list[str], list[str]]:
    payload = _build_check_semantic_bindings_request(
        path_pages, tables_folder, expected_empty_pages
    )
    resp = parse_response(_invoke(payload))
    if set(resp) != {"protocol", "status", "errors", "paginas_vacias_esperadas"}:
        raise RustValidatePbipOutputError("Validate PBIP output bindings response shape invalid.")
    errors = _verify_str_list(resp["errors"], "errors")
    empty_pages = _verify_str_list(resp["paginas_vacias_esperadas"], "paginas_vacias_esperadas")
    return errors, empty_pages


def validar_proyecto_native(
    ruta_proyecto: str,
    expected_pages: Sequence[str] | None = None,
    expected_empty_pages: Sequence[str] | None = None,
) -> dict[str, Any]:
    payload = _build_validar_proyecto_request(ruta_proyecto, expected_pages, expected_empty_pages)
    resp = parse_response(_invoke(payload))
    if set(resp) != {"protocol", "status", "resultado"}:
        raise RustValidatePbipOutputError("Validate PBIP output proyecto response shape invalid.")
    return _verify_resultado(resp["resultado"], expect_extras=expected_pages is not None)


def _equal(left: Any, right: Any) -> bool:
    if type(left) is float and type(right) is float:
        return left.hex() == right.hex()
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        return list(left) == list(right) and all(_equal(left[key], right[key]) for key in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    if isinstance(left, tuple) and isinstance(right, tuple):
        return len(left) == len(right) and all(
            _equal(a, b) for a, b in zip(left, right, strict=True)
        )
    return type(left) is type(right) and left == right


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_equal)


def dispatch_check_tmdl_residual_syntax(
    tables_folder: str,
    oracle: Callable[[str], list[str]],
) -> list[str]:
    return _dispatch(
        lambda: oracle(tables_folder),
        lambda: check_tmdl_residual_syntax_native(tables_folder),
    )


def dispatch_check_semantic_bindings(
    path_pages: str,
    tables_folder: str,
    expected_empty_pages: set[str] | None,
    oracle: Callable[[str, str, set[str] | None], tuple[list[str], list[str]]],
) -> tuple[list[str], list[str]]:
    return _dispatch(
        lambda: oracle(path_pages, tables_folder, expected_empty_pages),
        lambda: check_semantic_bindings_native(path_pages, tables_folder, expected_empty_pages),
    )


def dispatch_validar_proyecto(
    ruta_proyecto: str,
    expected_pages: Sequence[str] | None,
    expected_empty_pages: Sequence[str] | None,
    oracle: Callable[[str, Sequence[str] | None, Sequence[str] | None], dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(ruta_proyecto, expected_pages, expected_empty_pages),
        lambda: validar_proyecto_native(ruta_proyecto, expected_pages, expected_empty_pages),
    )


__all__ = [
    "BINARY_ENV",
    "MODE_ENV",
    "PROTOCOL",
    "RustValidatePbipOutputError",
    "check_semantic_bindings_native",
    "check_tmdl_residual_syntax_native",
    "configured_binary",
    "configured_mode",
    "dispatch_check_semantic_bindings",
    "dispatch_check_tmdl_residual_syntax",
    "dispatch_validar_proyecto",
    "parse_response",
    "validar_proyecto_native",
]
