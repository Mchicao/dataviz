from __future__ import annotations

import logging
import os
import stat
import time
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from core.report_usage_analyzer import ReportUsage

PROTOCOL = "dataviz.report_usage_analyzer.v1"
MODE_ENV = "DATAVIZ_REPORT_USAGE_ANALYZER_MODE"
BINARY_ENV = "DATAVIZ_REPORT_USAGE_ANALYZER_BINARY"
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_TOTAL_FILE_BYTES = 20 * 1024 * 1024
MAX_FILES = 8_192
MAX_ITEMS = 65_536
MAX_PATH_BYTES = 16_384
MAX_SCAN_DEPTH = 128
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_USAGE_KEYS = frozenset(
    {
        "report_name",
        "used_columns",
        "used_measures",
        "scanned_files",
        "errors",
        "evidence",
    }
)
_EVIDENCE_KEYS = frozenset(
    {
        "artifact_hash",
        "locator",
        "diagnostic",
        "analyzer_version",
    }
)
_TO_DICT_KEYS = frozenset(
    {
        "report_name",
        "used_columns",
        "used_measures",
        "scanned_files",
        "errors",
        "coverage",
        "evidence",
    }
)
_COVERAGE_KEYS = frozenset({"status", "complete", "scanned_files", "reason"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustReportUsageAnalyzerError(ValueError):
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
    "rust_report_usage_analyzer",
    "Report usage analyzer",
    RustReportUsageAnalyzerError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def _is_junction(path: Path) -> bool:
    return bool(getattr(os.path, "isjunction", lambda _path: False)(path))


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-report-usage-analyzer", BINARY_ENV, RustReportUsageAnalyzerError, "Report usage analyzer"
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
        raise RustReportUsageAnalyzerError("Report usage analyzer path contains null byte.")
    try:
        encoded = value.encode("utf-8")
    except UnicodeError:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer path must be valid UTF-8."
        ) from None
    if len(encoded) > MAX_PATH_BYTES:
        raise RustReportUsageAnalyzerError("Report usage analyzer path budget exceeded.")


def _check_not_symlink_or_junction(path: Path) -> None:
    if path.is_symlink() or _is_junction(path):
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer must not traverse symlinks or junctions."
        )
    try:
        st = path.lstat()
    except OSError:
        return
    if stat.S_ISLNK(st.st_mode):
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer must not traverse symlinks or junctions."
        )


def _list_dir_bounded(path: Path) -> list[str]:
    try:
        entries = os.listdir(path)
    except OSError:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer failed to list directory."
        ) from None
    if len(entries) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer directory entry budget exceeded."
        )
    for entry in entries:
        _check_path_budget(entry)
    return entries


def _read_pbir_entry(
    path_str: str,
    resolved_root: Path,
    total_bytes: list[int],
    total_files: list[int],
) -> dict[str, Any]:
    _check_path_budget(path_str)
    path = Path(path_str)
    _check_not_symlink_or_junction(path)
    try:
        st = path.lstat()
    except OSError as exc:
        return {"path": path_str, "readable": False, "content": "", "error": str(exc)}
    if stat.S_ISLNK(st.st_mode) or _is_junction(path):
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer must not read symlink or junction files."
        )
    if not stat.S_ISREG(st.st_mode):
        return {
            "path": path_str,
            "readable": False,
            "content": "",
            "error": "not a regular file",
        }
    try:
        resolved = path.resolve(strict=True)
    except OSError as exc:
        return {"path": path_str, "readable": False, "content": "", "error": str(exc)}
    if not resolved.is_relative_to(resolved_root):
        raise RustReportUsageAnalyzerError("Report usage analyzer file escapes root directory.")
    total_files[0] += 1
    if total_files[0] > MAX_FILES:
        raise RustReportUsageAnalyzerError("Report usage analyzer file count budget exceeded.")
    if st.st_size > MAX_FILE_BYTES:
        raise RustReportUsageAnalyzerError("Report usage analyzer file exceeds byte budget.")
    try:
        with path.open("rb") as stream:
            raw_bytes = stream.read(MAX_FILE_BYTES + 1)
    except OSError as exc:
        return {"path": path_str, "readable": False, "content": "", "error": str(exc)}
    if len(raw_bytes) > MAX_FILE_BYTES:
        raise RustReportUsageAnalyzerError("Report usage analyzer file exceeds byte budget.")
    total_bytes[0] += len(raw_bytes)
    if total_bytes[0] > MAX_TOTAL_FILE_BYTES:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer total file budget exceeded."
        )
    try:
        decoded = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        return {"path": path_str, "readable": False, "content": "", "error": str(exc)}
    return {"path": path_str, "readable": True, "content": decoded, "error": None}


def _collect_pbir_entries(definition_folder: str) -> list[dict[str, Any]]:
    if type(definition_folder) is not str or not definition_folder or "\x00" in definition_folder:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer definition_folder must be a valid string."
        )
    _check_path_budget(definition_folder)
    root = Path(definition_folder)
    _check_not_symlink_or_junction(root)
    for parent in root.parents:
        _check_not_symlink_or_junction(parent)
    if not root.exists() or not root.is_dir():
        return []
    try:
        resolved_root = root.resolve(strict=True)
    except OSError:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer failed to resolve definition folder."
        ) from None

    matched_paths: list[str] = []
    pages_dir_str = os.path.join(definition_folder, "pages")
    _check_path_budget(pages_dir_str)
    pages_dir = Path(pages_dir_str)
    _check_not_symlink_or_junction(pages_dir)
    if pages_dir.is_dir():
        try:
            resolved_pages = pages_dir.resolve(strict=True)
        except OSError:
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer failed to resolve pages directory."
            ) from None
        if not resolved_pages.is_relative_to(resolved_root):
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer pages directory escapes root."
            )
        stack: list[tuple[str, Path, int]] = [(pages_dir_str, pages_dir, 0)]
        while stack:
            cur_str, cur_path, depth = stack.pop()
            if depth > MAX_SCAN_DEPTH:
                raise RustReportUsageAnalyzerError(
                    "Report usage analyzer directory depth budget exceeded."
                )
            for name in _list_dir_bounded(cur_path):
                if name.startswith("."):
                    continue
                child_str = os.path.join(cur_str, name)
                _check_path_budget(child_str)
                child_path = Path(child_str)
                _check_not_symlink_or_junction(child_path)
                try:
                    st = child_path.lstat()
                except OSError:
                    continue
                if stat.S_ISLNK(st.st_mode):
                    raise RustReportUsageAnalyzerError(
                        "Report usage analyzer must not traverse symlinks or junctions."
                    )
                if stat.S_ISDIR(st.st_mode):
                    try:
                        resolved_child = child_path.resolve(strict=True)
                    except OSError:
                        raise RustReportUsageAnalyzerError(
                            "Report usage analyzer failed to resolve directory."
                        ) from None
                    if not resolved_child.is_relative_to(resolved_root):
                        raise RustReportUsageAnalyzerError(
                            "Report usage analyzer directory escapes root."
                        )
                    if name.endswith(".json"):
                        matched_paths.append(child_str)
                    stack.append((child_str, child_path, depth + 1))
                elif name.endswith(".json"):
                    matched_paths.append(child_str)
        matched_paths.sort()

    report_json_str = os.path.join(definition_folder, "report.json")
    _check_path_budget(report_json_str)
    report_json = Path(report_json_str)
    _check_not_symlink_or_junction(report_json)
    if os.path.lexists(report_json_str):
        try:
            st_rep = report_json.lstat()
        except OSError:
            st_rep = None
        if st_rep is not None and stat.S_ISLNK(st_rep.st_mode):
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer must not traverse symlinks or junctions."
            )
        if report_json.exists():
            matched_paths.append(report_json_str)

    if len(matched_paths) > MAX_FILES:
        raise RustReportUsageAnalyzerError("Report usage analyzer file count budget exceeded.")

    total_bytes = [0]
    total_files = [0]
    return [
        _read_pbir_entry(path_str, resolved_root, total_bytes, total_files)
        for path_str in matched_paths
    ]


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustReportUsageAnalyzerError(f"Report usage analyzer {name} must be a str.")
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustReportUsageAnalyzerError(f"Report usage analyzer {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int or value < 0:
        raise RustReportUsageAnalyzerError(
            f"Report usage analyzer {name} must be a non-negative int."
        )
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError(f"Report usage analyzer {name} must be a list.")
    return [_require_str(item, f"{name}[]") for item in value]


def _validate_evidence(value: Any) -> list[dict[str, object]]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError("Report usage analyzer evidence must be a list.")
    out: list[dict[str, object]] = []
    for item in value:
        if not isinstance(item, dict) or set(item) != _EVIDENCE_KEYS:
            raise RustReportUsageAnalyzerError("Report usage analyzer evidence item is invalid.")
        out.append(
            {
                "artifact_hash": _require_str(item["artifact_hash"], "evidence.artifact_hash"),
                "locator": _require_str(item["locator"], "evidence.locator"),
                "diagnostic": _require_str(item["diagnostic"], "evidence.diagnostic"),
                "analyzer_version": _require_str(
                    item["analyzer_version"], "evidence.analyzer_version"
                ),
            }
        )
    return out


def _reconstruct_usage(payload: Any) -> ReportUsage:
    from core.report_usage_analyzer import ReportUsage

    if not isinstance(payload, dict) or set(payload) != _USAGE_KEYS:
        raise RustReportUsageAnalyzerError("Report usage analyzer usage payload shape is invalid.")
    return ReportUsage(
        report_name=_require_str(payload["report_name"], "report_name"),
        used_columns=set(_require_str_list(payload["used_columns"], "used_columns")),
        used_measures=set(_require_str_list(payload["used_measures"], "used_measures")),
        scanned_files=_require_str_list(payload["scanned_files"], "scanned_files"),
        errors=_require_str_list(payload["errors"], "errors"),
        evidence=_validate_evidence(payload["evidence"]),
    )


def analyze_usage_native(definition_folder: str) -> ReportUsage:
    files = _collect_pbir_entries(definition_folder)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "analyze_usage",
            "files": files,
        }
    )
    if set(response) != {"protocol", "status", "usage"}:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer analyze_usage response shape is invalid."
        )
    return _reconstruct_usage(response["usage"])


def scan_visuals_native(
    json_node: Any, source_entities: dict[str, str] | None = None
) -> tuple[set[str], set[str]]:
    if source_entities is None:
        entities: dict[str, str] = {}
    elif isinstance(source_entities, dict) and len(source_entities) <= MAX_ITEMS:
        entities = {}
        for k, v in source_entities.items():
            if type(k) is not str or type(v) is not str:
                raise RustReportUsageAnalyzerError(
                    "Report usage analyzer source_entities must map str to str."
                )
            entities[k] = v
    else:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer source_entities must be a dict."
        )
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "scan_visuals",
            "node": json_node,
            "source_entities": entities,
        }
    )
    if set(response) != {"protocol", "status", "used_columns", "used_measures"}:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer scan_visuals response shape is invalid."
        )
    return (
        set(_require_str_list(response["used_columns"], "used_columns")),
        set(_require_str_list(response["used_measures"], "used_measures")),
    )


def _serialize_usage(usage: ReportUsage) -> dict[str, Any]:
    required = (
        "report_name",
        "used_columns",
        "used_measures",
        "scanned_files",
        "errors",
        "evidence",
    )
    if any(not hasattr(usage, attr) for attr in required):
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer usage must be a ReportUsage."
        )
    if not isinstance(usage.used_columns, set) or len(usage.used_columns) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer used_columns must be a set."
        )
    if not isinstance(usage.used_measures, set) or len(usage.used_measures) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer used_measures must be a set."
        )
    if not isinstance(usage.scanned_files, list) or len(usage.scanned_files) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer scanned_files must be a list."
        )
    if not isinstance(usage.errors, list) or len(usage.errors) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError("Report usage analyzer errors must be a list.")
    if not isinstance(usage.evidence, list) or len(usage.evidence) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError("Report usage analyzer evidence must be a list.")
    serialized_evidence: list[dict[str, Any]] = []
    for item in usage.evidence:
        if not isinstance(item, dict):
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer evidence item must be a dict."
            )
        if any(type(k) is not str for k in item):
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer evidence keys must be strings."
            )
        serialized_evidence.append(dict(item))
    return {
        "report_name": _require_str(usage.report_name, "report_name"),
        "used_columns": sorted(_require_str(c, "used_columns[]") for c in usage.used_columns),
        "used_measures": sorted(_require_str(m, "used_measures[]") for m in usage.used_measures),
        "scanned_files": [_require_str(f, "scanned_files[]") for f in usage.scanned_files],
        "errors": [_require_str(e, "errors[]") for e in usage.errors],
        "evidence": serialized_evidence,
    }


def _validate_to_dict_result(payload: Any) -> dict[str, object]:
    if not isinstance(payload, dict) or set(payload) != _TO_DICT_KEYS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer to_dict result shape is invalid."
        )
    coverage = payload["coverage"]
    if not isinstance(coverage, dict) or set(coverage) != _COVERAGE_KEYS:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer coverage shape is invalid."
        )
    _require_str(coverage["status"], "coverage.status")
    _require_bool(coverage["complete"], "coverage.complete")
    _require_int(coverage["scanned_files"], "coverage.scanned_files")
    _require_str(coverage["reason"], "coverage.reason")
    if not isinstance(payload["evidence"], list) or len(payload["evidence"]) > MAX_ITEMS:
        raise RustReportUsageAnalyzerError("Report usage analyzer evidence must be a list.")
    for item in payload["evidence"]:
        if not isinstance(item, dict):
            raise RustReportUsageAnalyzerError(
                "Report usage analyzer evidence item must be a dict."
            )
    return {
        "report_name": _require_str(payload["report_name"], "report_name"),
        "used_columns": _require_str_list(payload["used_columns"], "used_columns"),
        "used_measures": _require_str_list(payload["used_measures"], "used_measures"),
        "scanned_files": _require_str_list(payload["scanned_files"], "scanned_files"),
        "errors": _require_str_list(payload["errors"], "errors"),
        "coverage": dict(coverage),
        "evidence": [dict(item) for item in payload["evidence"]],
    }


def to_dict_native(usage: ReportUsage, *, local_only: bool = False) -> dict[str, object]:
    if type(local_only) is not bool:
        raise RustReportUsageAnalyzerError("Report usage analyzer local_only must be a bool.")
    payload = _serialize_usage(usage)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "to_dict",
            "usage": payload,
            "local_only": local_only,
            "cwd": os.getcwd(),
        }
    )
    if set(response) != {"protocol", "status", "result"}:
        raise RustReportUsageAnalyzerError(
            "Report usage analyzer to_dict response shape is invalid."
        )
    return _validate_to_dict_result(response["result"])


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def dispatch_analyze_usage(
    definition_folder: str,
    oracle: Callable[[], ReportUsage],
) -> ReportUsage:
    return _dispatch(
        oracle,
        lambda: analyze_usage_native(definition_folder),
    )


def dispatch_scan_visuals(
    json_node: Any,
    source_entities: dict[str, str] | None,
    oracle: Callable[[Any, dict[str, str] | None], tuple[set[str], set[str]]],
) -> tuple[set[str], set[str]]:
    return _dispatch(
        lambda: oracle(json_node, source_entities),
        lambda: scan_visuals_native(json_node, source_entities),
    )


def dispatch_to_dict(
    usage: ReportUsage,
    *,
    local_only: bool,
    oracle: Callable[[ReportUsage, bool], dict[str, object]],
) -> dict[str, object]:
    return _dispatch(
        lambda: oracle(usage, local_only),
        lambda: to_dict_native(usage, local_only=local_only),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_FILES",
    "MAX_FILE_BYTES",
    "MAX_ITEMS",
    "MAX_PATH_BYTES",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_SCAN_DEPTH",
    "MAX_STDERR_BYTES",
    "MAX_TOTAL_FILE_BYTES",
    "MODE_ENV",
    "PROTOCOL",
    "RustReportUsageAnalyzerError",
    "TIMEOUT_SECONDS",
    "analyze_usage_native",
    "configured_binary",
    "configured_mode",
    "dispatch_analyze_usage",
    "dispatch_scan_visuals",
    "dispatch_to_dict",
    "parse_response",
    "scan_visuals_native",
    "to_dict_native",
]
