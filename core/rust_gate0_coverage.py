from __future__ import annotations

import json
import logging
import os
import stat
import time
from collections.abc import Callable, Mapping
from pathlib import Path
from typing import Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

PROTOCOL = "dataviz.gate0_coverage.v1"
MODE_ENV = "DATAVIZ_GATE0_COVERAGE_MODE"
BINARY_ENV = "DATAVIZ_GATE0_COVERAGE_BINARY"
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 20 * 1024 * 1024
MAX_SOURCE_BYTES = 128 * 1024 * 1024
MAX_FILES = 8_192
MAX_ITEMS = 65_536
MAX_PATH_BYTES = 16_384
MAX_STRING = MAX_REQUEST_BYTES
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_REPORT_KEYS = frozenset(
    {
        "sourceFile",
        "migrationRun",
        "source",
        "target",
        "comparison",
        "omissions",
        "assurance",
    }
)
_TARGET_KEYS = frozenset(
    {
        "pageCount",
        "pageNames",
        "pages",
        "pagesWithoutVisuals",
        "visualCount",
        "visualTypes",
        "slicerCount",
        "filterContractEntryCount",
        "semanticObjectNames",
        "calculationStatuses",
    }
)
_COMPARISON_KEYS = frozenset(
    {
        "matchedExpectedPages",
        "missingExpectedPages",
        "extraTargetPages",
        "representedCalculations",
        "unsupportedCalculations",
        "unrepresentedCalculations",
        "parameterStatusTraceable",
    }
)
_ASSURANCE_KEYS = frozenset(
    {
        "structuralCoverage",
        "numericFidelity",
        "semanticFidelity",
        "visualFidelity",
        "interactionFidelity",
    }
)
_OMISSION_KEYS = frozenset({"category", "sourceItem", "reason", "evidence"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustGate0CoverageError(ValueError):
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
    "rust_gate0_coverage",
    "Gate 0 coverage",
    RustGate0CoverageError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-gate0-coverage", BINARY_ENV, RustGate0CoverageError, "Gate 0 coverage"
    )


def _invoke(payload: bytes, deadline: float) -> bytes:
    return _BRIDGE.invoke(payload, deadline, binary=configured_binary())


def parse_response(raw: bytes) -> dict[str, Any]:
    return _BRIDGE.decode(raw, PROTOCOL)


def _execute(request: dict[str, Any]) -> dict[str, Any]:
    deadline = time.monotonic() + TIMEOUT_SECONDS
    response = parse_response(_invoke(_BRIDGE.encode(request), deadline))
    if response.get("status") == "ok":
        return response
    _BRIDGE.rejected(response)


def _check_path_budget(value: str) -> None:
    if "\x00" in value:
        raise RustGate0CoverageError("Gate 0 coverage path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustGate0CoverageError("Gate 0 coverage path must be valid UTF-8.") from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustGate0CoverageError("Gate 0 coverage path budget exceeded.")


def _check_not_symlink_or_junction(path: Path) -> None:
    if path.is_symlink() or _is_junction(path):
        raise RustGate0CoverageError(
            "Gate 0 coverage must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise RustGate0CoverageError(
            "Gate 0 coverage must not traverse symlinks or junctions."
        )


def _check_no_symlink_chain(path: Path, anchor: Path) -> None:
    _check_not_symlink_or_junction(anchor)
    rel = path.relative_to(anchor)
    cur = anchor
    for part in rel.parts:
        cur = cur / part
        _check_not_symlink_or_junction(cur)


def _list_dir_bounded(path: Path) -> list[str]:
    try:
        entries = os.listdir(path)
    except OSError:
        raise RustGate0CoverageError("Gate 0 coverage failed to list directory.") from None
    if len(entries) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage directory entry budget exceeded.")
    for entry in entries:
        _check_path_budget(entry)
    return entries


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
        raise RustGate0CoverageError("Gate 0 coverage failed to stat file.") from None
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustGate0CoverageError(
            "Gate 0 coverage must not read symlink or junction files."
        )
    if not stat.S_ISREG(st.st_mode):
        if catch_os_error:
            return False, ""
        raise RustGate0CoverageError("Gate 0 coverage requires regular files.")
    try:
        resolved = path.resolve(strict=True)
    except OSError:
        if catch_os_error:
            return False, ""
        raise RustGate0CoverageError("Gate 0 coverage failed to resolve file.") from None
    if not resolved.is_relative_to(resolved_root):
        raise RustGate0CoverageError("Gate 0 coverage file escapes root directory.")
    total_files[0] += 1
    if total_files[0] > MAX_FILES:
        raise RustGate0CoverageError("Gate 0 coverage file count budget exceeded.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustGate0CoverageError("Gate 0 coverage file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError:
        if catch_os_error:
            return False, ""
        raise RustGate0CoverageError("Gate 0 coverage failed to read file.") from None
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustGate0CoverageError("Gate 0 coverage file exceeds byte budget.")
    total_bytes[0] += len(raw_bytes)
    if total_bytes[0] > MAX_TOTAL_FILE_BYTES:
        raise RustGate0CoverageError("Gate 0 coverage total file budget exceeded.")
    try:
        decoded = raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        if catch_decode_error:
            return False, ""
        raise RustGate0CoverageError("Gate 0 coverage file must be valid UTF-8.") from None
    return True, decoded.replace("\r\n", "\n").replace("\r", "\n")


def _collect_report_candidate(
    report_dir: Path,
    resolved_root: Path,
    key: str,
    total_bytes: list[int],
    total_files: list[int],
) -> dict[str, Any]:
    pages_dir = report_dir / "definition" / "pages"
    _check_no_symlink_chain(pages_dir, report_dir)
    if not pages_dir.exists() or not pages_dir.is_dir():
        return {"key": key, "pages_dir_exists": False, "pages": []}
    resolved_pages = pages_dir.resolve()
    if not resolved_pages.is_relative_to(resolved_root):
        raise RustGate0CoverageError("Gate 0 coverage pages directory escapes root.")
    pages: list[dict[str, Any]] = []
    for page_folder_name in sorted(_list_dir_bounded(pages_dir)):
        page_path = pages_dir / page_folder_name
        _check_not_symlink_or_junction(page_path)
        if not page_path.is_dir():
            continue
        page_json = page_path / "page.json"
        _check_not_symlink_or_junction(page_json)
        if page_json.exists():
            page_json_readable, page_json_content = _read_bounded_text(
                page_json,
                page_path,
                resolved_root,
                total_bytes,
                total_files,
                catch_os_error=True,
                catch_decode_error=False,
            )
        else:
            page_json_readable, page_json_content = False, ""
        visuals_dir = page_path / "visuals"
        _check_not_symlink_or_junction(visuals_dir)
        visuals_dir_exists = visuals_dir.is_dir()
        visuals: list[dict[str, Any]] = []
        if visuals_dir_exists:
            resolved_visuals = visuals_dir.resolve()
            if not resolved_visuals.is_relative_to(resolved_root):
                raise RustGate0CoverageError("Gate 0 coverage visuals directory escapes root.")
            for vis_folder_name in sorted(_list_dir_bounded(visuals_dir)):
                vis_dir = visuals_dir / vis_folder_name
                _check_not_symlink_or_junction(vis_dir)
                if not vis_dir.is_dir():
                    continue
                vis_json = vis_dir / "visual.json"
                _check_not_symlink_or_junction(vis_json)
                if vis_json.exists():
                    v_read, v_content = _read_bounded_text(
                        vis_json,
                        vis_dir,
                        resolved_root,
                        total_bytes,
                        total_files,
                        catch_os_error=True,
                        catch_decode_error=False,
                    )
                    visuals.append(
                        {
                            "folder": vis_folder_name,
                            "readable": v_read,
                            "content": v_content,
                        }
                    )
        pages.append(
            {
                "folder": page_folder_name,
                "page_json_readable": page_json_readable,
                "page_json_content": page_json_content,
                "visuals_dir_exists": visuals_dir_exists,
                "visuals": visuals,
            }
        )
    return {"key": key, "pages_dir_exists": True, "pages": pages}


def _lexical_within_root(root: Path, raw_rel: str) -> Path | None:
    rel_path = Path(raw_rel)
    if rel_path.is_absolute() or rel_path.drive or rel_path.root:
        return None
    parts: list[str] = []
    for part in rel_path.parts:
        if part in ("", "."):
            continue
        if part == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(part)
    cur = root
    for part in parts:
        cur = cur / part
    return cur


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustGate0CoverageError(f"Gate 0 coverage {name} must be a str.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int or value < 0:
        raise RustGate0CoverageError(f"Gate 0 coverage {name} must be a non-negative int.")
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustGate0CoverageError(f"Gate 0 coverage {name} must be a list.")
    return [_require_str(item, f"{name}[]") for item in value]


def _validate_case_report(
    payload: Any,
    expected_source_file: str,
    expected_migration_run: str,
) -> dict[str, Any]:
    if not isinstance(payload, dict) or set(payload) != _REPORT_KEYS:
        raise RustGate0CoverageError("Gate 0 coverage report shape is invalid.")
    if _require_str(payload["sourceFile"], "sourceFile") != expected_source_file:
        raise RustGate0CoverageError("Gate 0 coverage sourceFile mismatch.")
    if _require_str(payload["migrationRun"], "migrationRun") != expected_migration_run:
        raise RustGate0CoverageError("Gate 0 coverage migrationRun mismatch.")
    target = payload["target"]
    if not isinstance(target, dict) or set(target) != _TARGET_KEYS:
        raise RustGate0CoverageError("Gate 0 coverage target shape is invalid.")
    _require_int(target["pageCount"], "target.pageCount")
    _require_str_list(target["pageNames"], "target.pageNames")
    _require_str_list(target["pagesWithoutVisuals"], "target.pagesWithoutVisuals")
    _require_int(target["visualCount"], "target.visualCount")
    _require_int(target["slicerCount"], "target.slicerCount")
    _require_int(target["filterContractEntryCount"], "target.filterContractEntryCount")
    _require_str_list(target["semanticObjectNames"], "target.semanticObjectNames")
    if not isinstance(target["pages"], list) or len(target["pages"]) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage target.pages is invalid.")
    for page in target["pages"]:
        if not isinstance(page, dict) or set(page) != {"name", "visualCount", "visualTypes"}:
            raise RustGate0CoverageError("Gate 0 coverage target page item is invalid.")
        _require_str(page["name"], "page.name")
        _require_int(page["visualCount"], "page.visualCount")
        _require_str_list(page["visualTypes"], "page.visualTypes")
    if not isinstance(target["visualTypes"], dict) or len(target["visualTypes"]) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage target.visualTypes is invalid.")
    for k, v in target["visualTypes"].items():
        _require_str(k, "visualTypes key")
        _require_int(v, "visualTypes value")
    if not isinstance(target["calculationStatuses"], list) or len(target["calculationStatuses"]) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage target.calculationStatuses is invalid.")
    for st in target["calculationStatuses"]:
        if not isinstance(st, dict) or set(st) != {"name", "status", "reason"}:
            raise RustGate0CoverageError("Gate 0 coverage calculationStatus item is invalid.")
        _require_str(st["name"], "calculationStatus.name")

    comparison = payload["comparison"]
    if not isinstance(comparison, dict) or set(comparison) != _COMPARISON_KEYS:
        raise RustGate0CoverageError("Gate 0 coverage comparison shape is invalid.")
    for key in _COMPARISON_KEYS:
        _require_str_list(comparison[key], f"comparison.{key}")

    omissions = payload["omissions"]
    if not isinstance(omissions, list) or len(omissions) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage omissions shape is invalid.")
    for item in omissions:
        if not isinstance(item, dict) or set(item) != _OMISSION_KEYS:
            raise RustGate0CoverageError("Gate 0 coverage omission item is invalid.")
        for key in _OMISSION_KEYS:
            _require_str(item[key], f"omission.{key}")

    assurance = payload["assurance"]
    if not isinstance(assurance, dict) or set(assurance) != _ASSURANCE_KEYS:
        raise RustGate0CoverageError("Gate 0 coverage assurance shape is invalid.")
    for key in _ASSURANCE_KEYS:
        _require_str(assurance[key], f"assurance.{key}")

    return payload


def analyze_gate0_case_native(source_path: Path, migration_root: Path) -> dict[str, Any]:
    from core.gate0_coverage import _source_inventory

    if not isinstance(source_path, Path) or not isinstance(migration_root, Path):
        raise RustGate0CoverageError("Gate 0 coverage requires Path arguments.")
    _check_path_budget(str(source_path))
    _check_path_budget(str(migration_root))
    _check_not_symlink_or_junction(source_path)
    _check_not_symlink_or_junction(migration_root)

    resolved_source = source_path.resolve()
    resolved_root = migration_root.resolve()
    if not resolved_source.is_file():
        raise FileNotFoundError(resolved_source)
    if not resolved_root.is_dir():
        raise NotADirectoryError(resolved_root)

    source_stat = resolved_source.lstat()
    if stat.S_ISLNK(source_stat.st_mode) or not stat.S_ISREG(source_stat.st_mode):
        raise RustGate0CoverageError("Gate 0 coverage source must be a regular file.")
    if source_stat.st_size > MAX_SOURCE_BYTES:
        raise RustGate0CoverageError("Gate 0 coverage source file exceeds byte budget.")

    source_inv = _source_inventory(resolved_source)

    total_bytes = [0]
    total_files = [0]
    root_entries = sorted(_list_dir_bounded(resolved_root))
    pbip_files: list[dict[str, Any]] = []
    resolved_pbip_dirs: dict[str, str] = {}
    report_candidates_map: dict[str, dict[str, Any]] = {}

    for entry in root_entries:
        if not entry.endswith(".pbip"):
            continue
        pbip_path = resolved_root / entry
        _check_not_symlink_or_junction(pbip_path)
        readable, content = _read_bounded_text(
            pbip_path,
            resolved_root,
            resolved_root,
            total_bytes,
            total_files,
            catch_os_error=True,
            catch_decode_error=False,
        )
        pbip_files.append({"filename": entry, "readable": readable, "content": content})
        if not readable:
            continue
        try:
            parsed_pbip = json.loads(content)
        except json.JSONDecodeError:
            continue
        if not isinstance(parsed_pbip, dict) or not isinstance(parsed_pbip.get("artifacts"), list):
            continue
        for artifact in parsed_pbip["artifacts"]:
            if not isinstance(artifact, dict) or not isinstance(artifact.get("report"), dict):
                continue
            rp = artifact["report"].get("path")
            if not isinstance(rp, str) or not rp or rp in resolved_pbip_dirs:
                continue
            _check_path_budget(rp)
            lexical_candidate = _lexical_within_root(resolved_root, rp)
            if lexical_candidate is None:
                continue
            _check_no_symlink_chain(lexical_candidate, resolved_root)
            resolved_candidate = lexical_candidate.resolve()
            if not resolved_candidate.is_relative_to(resolved_root) or not resolved_candidate.is_dir():
                continue
            rel_key = resolved_candidate.relative_to(resolved_root).as_posix()
            resolved_pbip_dirs[rp] = rel_key
            if rel_key not in report_candidates_map:
                report_candidates_map[rel_key] = _collect_report_candidate(
                    resolved_candidate,
                    resolved_root,
                    rel_key,
                    total_bytes,
                    total_files,
                )

    root_report_folders: list[str] = []
    for entry in root_entries:
        if not entry.endswith(".Report"):
            continue
        cand_path = resolved_root / entry
        _check_not_symlink_or_junction(cand_path)
        if cand_path.is_dir():
            root_report_folders.append(entry)
            if entry not in report_candidates_map:
                report_candidates_map[entry] = _collect_report_candidate(
                    cand_path,
                    resolved_root,
                    entry,
                    total_bytes,
                    total_files,
                )

    tmdl_files: list[dict[str, Any]] = []
    for entry in root_entries:
        if not entry.endswith(".SemanticModel"):
            continue
        sem_dir = resolved_root / entry
        _check_not_symlink_or_junction(sem_dir)
        if not sem_dir.is_dir():
            continue
        tables_dir = sem_dir / "definition" / "tables"
        _check_no_symlink_chain(tables_dir, sem_dir)
        if not tables_dir.is_dir():
            continue
        resolved_tables = tables_dir.resolve()
        if not resolved_tables.is_relative_to(resolved_root):
            raise RustGate0CoverageError("Gate 0 coverage tables directory escapes root.")
        for fname in sorted(_list_dir_bounded(tables_dir)):
            if not fname.endswith(".tmdl"):
                continue
            tmdl_path = tables_dir / fname
            _check_not_symlink_or_junction(tmdl_path)
            readable, content = _read_bounded_text(
                tmdl_path,
                tables_dir,
                resolved_root,
                total_bytes,
                total_files,
                catch_os_error=True,
                catch_decode_error=False,
            )
            tmdl_files.append(
                {"filename": f"{entry}/{fname}", "readable": readable, "content": content}
            )

    pm_dir = resolved_root / "PythonMeasures"
    _check_not_symlink_or_junction(pm_dir)
    manifest_path = pm_dir / "measures.manifest.json"
    _check_not_symlink_or_junction(manifest_path)
    if manifest_path.exists():
        m_read, m_content = _read_bounded_text(
            manifest_path,
            resolved_root,
            resolved_root,
            total_bytes,
            total_files,
            catch_os_error=True,
            catch_decode_error=False,
        )
        manifest_payload = {"readable": m_read, "content": m_content}
    else:
        manifest_payload = {"readable": False, "content": ""}

    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "analyze_gate0_case",
            "source_file": resolved_source.name,
            "migration_run": resolved_root.name,
            "source": source_inv,
            "pbip_files": pbip_files,
            "resolved_pbip_dirs": resolved_pbip_dirs,
            "root_report_folders": root_report_folders,
            "report_candidates": list(report_candidates_map.values()),
            "tmdl_files": tmdl_files,
            "manifest": manifest_payload,
        }
    )
    if set(response) != {"protocol", "status", "report"}:
        raise RustGate0CoverageError("Gate 0 coverage analyze response shape is invalid.")
    return _validate_case_report(response["report"], resolved_source.name, resolved_root.name)


def _serialize_render_case(case: Any) -> dict[str, Any]:
    if not isinstance(case, Mapping):
        raise RustGate0CoverageError("Gate 0 coverage render case must be a mapping.")
    for req_key in ("sourceFile", "source", "target", "comparison", "omissions"):
        if req_key not in case:
            raise RustGate0CoverageError(f"Gate 0 coverage render case missing {req_key}.")
    source = case["source"]
    target = case["target"]
    comparison = case["comparison"]
    raw_omissions = case["omissions"]
    if not isinstance(source, Mapping) or not isinstance(target, Mapping) or not isinstance(comparison, Mapping):
        raise RustGate0CoverageError("Gate 0 coverage render case sections must be mappings.")
    if not isinstance(raw_omissions, list) or len(raw_omissions) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage render case omissions must be a list.")

    serialized_omissions: list[dict[str, str]] = []
    for item in raw_omissions:
        if not isinstance(item, Mapping):
            raise RustGate0CoverageError("Gate 0 coverage omission must be a mapping.")
        for key in ("category", "sourceItem", "reason", "evidence"):
            if key not in item:
                raise RustGate0CoverageError(f"Gate 0 coverage omission missing {key}.")
        serialized_omissions.append(
            {
                "category": str(item["category"]),
                "sourceItem": str(item["sourceItem"]),
                "reason": str(item["reason"]),
                "evidence": str(item["evidence"]),
            }
        )

    for key in ("matchedExpectedPages", "representedCalculations", "unsupportedCalculations", "unrepresentedCalculations", "parameterStatusTraceable"):
        if not isinstance(comparison.get(key), list):
            raise RustGate0CoverageError(f"Gate 0 coverage comparison.{key} must be a list.")

    return {
        "sourceFile": str(case["sourceFile"]),
        "worksheetCount": _require_int(source.get("worksheetCount"), "source.worksheetCount"),
        "dashboardCount": _require_int(source.get("dashboardCount"), "source.dashboardCount"),
        "expectedPageCount": _require_int(source.get("expectedPageCount"), "source.expectedPageCount"),
        "calculationCount": _require_int(source.get("calculationCount"), "source.calculationCount"),
        "parameterCount": _require_int(source.get("parameterCount"), "source.parameterCount"),
        "filterOccurrenceCount": _require_int(
            source.get("filterOccurrenceCount"), "source.filterOccurrenceCount"
        ),
        "visualCount": _require_int(target.get("visualCount"), "target.visualCount"),
        "slicerCount": _require_int(target.get("slicerCount"), "target.slicerCount"),
        "filterContractEntryCount": _require_int(
            target.get("filterContractEntryCount"), "target.filterContractEntryCount"
        ),
        "matchedExpectedPageCount": len(comparison["matchedExpectedPages"]),
        "representedCalculationCount": len(comparison["representedCalculations"]),
        "unsupportedCalculationCount": len(comparison["unsupportedCalculations"]),
        "unrepresentedCalculationCount": len(comparison["unrepresentedCalculations"]),
        "parameterStatusTraceableCount": len(comparison["parameterStatusTraceable"]),
        "omissions": serialized_omissions,
    }


def render_gate0_markdown_native(cases: list[dict[str, Any]]) -> str:
    if not isinstance(cases, list) or len(cases) > MAX_ITEMS:
        raise RustGate0CoverageError("Gate 0 coverage cases must be a list.")
    serialized_cases = [_serialize_render_case(case) for case in cases]
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "render_gate0_markdown",
            "cases": serialized_cases,
        }
    )
    if set(response) != {"protocol", "status", "markdown"} or type(response["markdown"]) is not str:
        raise RustGate0CoverageError("Gate 0 coverage markdown response shape is invalid.")
    return response["markdown"]


def _same(left: Any, right: Any) -> bool:
    pending: list[tuple[Any, Any]] = [(left, right)]
    while pending:
        a, b = pending.pop()
        if type(a) is not type(b):
            return False
        if type(a) is float:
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


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_analyze_gate0_case(
    source_path: Path,
    migration_root: Path,
    oracle: Callable[[Path, Path], dict[str, Any]],
) -> dict[str, Any]:
    return _dispatch(
        lambda: oracle(source_path, migration_root),
        lambda: analyze_gate0_case_native(source_path, migration_root),
    )


def dispatch_render_gate0_markdown(
    cases: list[dict[str, Any]],
    oracle: Callable[[list[dict[str, Any]]], str],
) -> str:
    return _dispatch(
        lambda: oracle(cases),
        lambda: render_gate0_markdown_native(cases),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_FILES",
    "MAX_FILE_BYTES",
    "MAX_ITEMS",
    "MAX_PATH_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_SOURCE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MAX_TOTAL_FILE_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustGate0CoverageError",
    "TIMEOUT_SECONDS",
    "analyze_gate0_case_native",
    "configured_binary",
    "configured_mode",
    "dispatch_analyze_gate0_case",
    "dispatch_render_gate0_markdown",
    "parse_response",
    "render_gate0_markdown_native",
]
