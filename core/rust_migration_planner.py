from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable, Mapping
from datetime import datetime
from enum import Enum
from hashlib import sha256
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge

if TYPE_CHECKING:
    from core.calculation_extractor import WorkbookCalculations
    from core.connection_analyzer import WorkbookConnectionAnalysis
    from core.migration_planner import MigrationEffort, MigrationPlan
    from core.optimization_recommender import OptimizationReport
    from core.twb_column_auditor import WorkbookAudit

ANALYZER_VERSION = "1.1.0"
PROTOCOL = "dataviz.migration_planner.v1"
MODE_ENV = "DATAVIZ_MIGRATION_PLANNER_MODE"
BINARY_ENV = "DATAVIZ_MIGRATION_PLANNER_BINARY"
MAX_REQUEST_BYTES = 24 * 1024 * 1024
MAX_RESPONSE_BYTES = 16 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_EVIDENCE_BYTES = 64 * 1024 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0
INT64_MIN = -(2**63)
INT64_MAX = 2**63 - 1

_EFFORT_KEYS = frozenset({"complexity_level", "estimated_hours", "rationale"})
_PLAN_KEYS = frozenset(
    {
        "workbook_name",
        "generated_at",
        "summary",
        "effort",
        "risks",
        "strategy_steps",
        "coverage",
        "sources",
        "visuals",
        "calculations",
        "filters",
        "interactions",
        "dependencies",
        "manual_work",
        "recommendations",
        "expected_result",
        "evidence",
        "universal_migration_claim",
    }
)
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustMigrationPlannerError(ValueError):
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
    "rust_migration_planner",
    "Migration planner",
    RustMigrationPlannerError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-migration-planner", BINARY_ENV, RustMigrationPlannerError, "Migration planner"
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


def _require_str(value: Any, name: str) -> str:
    if type(value) is not str:
        raise RustMigrationPlannerError(f"Migration planner {name} must be a str.")
    if len(value) > MAX_STRING:
        raise RustMigrationPlannerError(f"Migration planner {name} exceeds string budget.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    return _require_str(value, name)


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustMigrationPlannerError(f"Migration planner {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustMigrationPlannerError(f"Migration planner {name} must be an int.")
    if value < INT64_MIN or value > INT64_MAX:
        raise RustMigrationPlannerError(f"Migration planner {name} is out of int64 range.")
    return value


def _require_str_list(value: Any, name: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustMigrationPlannerError(f"Migration planner {name} must be a list.")
    return [_require_str(item, f"{name}[]") for item in value]


def _encode_json_value(
    value: Any,
    *,
    depth: int = 0,
    seen: set[int] | None = None,
    nodes: list[int] | None = None,
) -> Any:
    if depth > MAX_RESPONSE_DEPTH:
        raise RustMigrationPlannerError("Migration planner payload nesting budget exceeded.")
    if nodes is None:
        nodes = [0]
    nodes[0] += 1
    if nodes[0] > MAX_RESPONSE_NODES:
        raise RustMigrationPlannerError("Migration planner payload node budget exceeded.")
    if seen is None:
        seen = set()
    if isinstance(value, Enum):
        return _encode_json_value(value.value, depth=depth, seen=seen, nodes=nodes)
    if isinstance(value, Path):
        value = str(value)
    if value is None:
        return None
    if isinstance(value, bool):
        return bool(value)
    if isinstance(value, int):
        int_val = int(value)
        if int_val < INT64_MIN or int_val > INT64_MAX:
            raise RustMigrationPlannerError("Migration planner integer is out of int64 range.")
        return int_val
    if isinstance(value, float):
        float_val = float(value)
        if not math.isfinite(float_val):
            raise RustMigrationPlannerError("Migration planner contains a non-finite number.")
        return float_val
    if isinstance(value, str):
        text = str(value)
        if len(text) > MAX_STRING:
            raise RustMigrationPlannerError("Migration planner string exceeds budget.")
        return text
    obj_id = id(value)
    if obj_id in seen:
        raise RustMigrationPlannerError("Migration planner payload contains a reference cycle.")
    if isinstance(value, dict):
        if len(value) > MAX_ITEMS:
            raise RustMigrationPlannerError("Migration planner dict exceeds item budget.")
        seen.add(obj_id)
        try:
            return {
                _require_str(str(k), "key"): _encode_json_value(
                    v, depth=depth + 1, seen=seen, nodes=nodes
                )
                for k, v in value.items()
            }
        finally:
            seen.remove(obj_id)
    if isinstance(value, (list, tuple)):
        if len(value) > MAX_ITEMS:
            raise RustMigrationPlannerError("Migration planner sequence exceeds item budget.")
        seen.add(obj_id)
        try:
            return [
                _encode_json_value(item, depth=depth + 1, seen=seen, nodes=nodes)
                for item in value
            ]
        finally:
            seen.remove(obj_id)
    if isinstance(value, set):
        if len(value) > MAX_ITEMS:
            raise RustMigrationPlannerError("Migration planner set exceeds item budget.")
        seen.add(obj_id)
        try:
            encoded_items = [
                _encode_json_value(item, depth=depth + 1, seen=seen, nodes=nodes)
                for item in value
            ]
            try:
                return sorted(encoded_items)
            except TypeError:
                raise RustMigrationPlannerError(
                    "Migration planner set contains unorderable values."
                ) from None
        finally:
            seen.remove(obj_id)
    raise RustMigrationPlannerError(
        f"Migration planner contains unsupported value: {type(value).__name__}."
    )


def _evidence_reference_bounded(value: object) -> dict[str, object]:
    locator = str(value)
    if len(locator) > MAX_STRING or "\x00" in locator:
        raise RustMigrationPlannerError("Migration planner evidence locator is invalid.")
    path = Path(locator)
    artifact_hash: str | None = None
    try:
        is_file = path.is_file()
    except OSError:
        is_file = False
    if is_file:
        hasher = sha256()
        total = 0
        try:
            with path.open("rb") as handle:
                while chunk := handle.read(65_536):
                    total += len(chunk)
                    if total > MAX_EVIDENCE_BYTES:
                        raise RustMigrationPlannerError(
                            "Migration planner evidence file budget exceeded."
                        )
                    hasher.update(chunk)
        except RustMigrationPlannerError:
            raise
        except OSError:
            raise RustMigrationPlannerError(
                "Migration planner evidence file could not be read."
            ) from None
        artifact_hash = hasher.hexdigest()
    return {
        "artifact_hash": artifact_hash,
        "locator": path.name,
        "diagnostic": "Caller-supplied migration evidence reference",
        "analyzer_version": ANALYZER_VERSION,
    }


def _serialize_audit_for_effort(audit: WorkbookAudit) -> dict[str, Any]:
    if not hasattr(audit, "datasources") or not hasattr(audit, "total_columns"):
        raise RustMigrationPlannerError("Migration planner audit must be a WorkbookAudit.")
    datasources = audit.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner audit.datasources must be a list.")
    return {
        "datasources_count": len(datasources),
        "total_columns": _require_int(audit.total_columns, "audit.total_columns"),
    }


def _serialize_audit_for_plan(audit: WorkbookAudit) -> dict[str, Any]:
    if (
        not hasattr(audit, "workbook_name")
        or not hasattr(audit, "datasources")
        or not hasattr(audit, "worksheets_count")
        or not hasattr(audit, "dashboards_count")
        or not hasattr(audit, "total_columns")
    ):
        raise RustMigrationPlannerError("Migration planner audit must be a WorkbookAudit.")
    datasources = audit.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner audit.datasources must be a list.")
    return {
        "workbook_name": _require_str(audit.workbook_name, "audit.workbook_name"),
        "datasources_count": len(datasources),
        "worksheets_count": _require_int(audit.worksheets_count, "audit.worksheets_count"),
        "dashboards_count": _require_int(audit.dashboards_count, "audit.dashboards_count"),
        "total_columns": _require_int(audit.total_columns, "audit.total_columns"),
    }


def _serialize_conn_for_effort(
    conn: WorkbookConnectionAnalysis | None,
) -> dict[str, Any] | None:
    if conn is None:
        return None
    if not hasattr(conn, "datasources"):
        raise RustMigrationPlannerError(
            "Migration planner conn must be a WorkbookConnectionAnalysis."
        )
    datasources = conn.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner conn.datasources must be a list.")
    types: list[str] = []
    for ds in datasources:
        raw_type = getattr(ds, "connection_type", None)
        conn_type = getattr(raw_type, "value", raw_type)
        types.append(_require_str(conn_type, "ds.connection_type"))
    return {"connection_types": types}


def _serialize_conn_for_plan(
    conn: WorkbookConnectionAnalysis | None,
) -> dict[str, Any] | None:
    if conn is None:
        return None
    if not hasattr(conn, "datasources"):
        raise RustMigrationPlannerError(
            "Migration planner conn must be a WorkbookConnectionAnalysis."
        )
    datasources = conn.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner conn.datasources must be a list.")
    serialized_ds: list[dict[str, Any]] = []
    for ds in datasources:
        raw_type = getattr(ds, "connection_type", None)
        conn_type = getattr(raw_type, "value", raw_type)
        issues = getattr(ds, "issues", None)
        if not isinstance(issues, list) or len(issues) > MAX_ITEMS:
            raise RustMigrationPlannerError("Migration planner ds.issues must be a list.")
        serialized_issues = [
            {
                "issue_type": _require_str(getattr(issue, "issue_type", None), "issue.issue_type"),
                "severity": _require_str(getattr(issue, "severity", None), "issue.severity"),
                "description": _require_str(
                    getattr(issue, "description", None), "issue.description"
                ),
                "suggestion": _require_str(
                    getattr(issue, "suggestion", None), "issue.suggestion"
                ),
            }
            for issue in issues
        ]
        serialized_ds.append(
            {
                "name": _require_str(getattr(ds, "datasource_name", None), "ds.datasource_name"),
                "caption": _require_str(
                    getattr(ds, "datasource_caption", None), "ds.datasource_caption"
                ),
                "type": _require_str(conn_type, "ds.connection_type"),
                "table": _require_opt_str(getattr(ds, "table_name", None), "ds.table_name"),
                "schema": _require_opt_str(getattr(ds, "schema_name", None), "ds.schema_name"),
                "server": _require_opt_str(getattr(ds, "server", None), "ds.server"),
                "database": _require_opt_str(getattr(ds, "database", None), "ds.database"),
                "custom_sql": _require_opt_str(getattr(ds, "custom_sql", None), "ds.custom_sql"),
                "issues": serialized_issues,
            }
        )
    return {"datasources": serialized_ds}


def _serialize_calc_for_effort(calc: WorkbookCalculations | None) -> dict[str, Any] | None:
    if calc is None:
        return None
    if not hasattr(calc, "lod_count") or not hasattr(calc, "table_calc_count"):
        raise RustMigrationPlannerError("Migration planner calc must be a WorkbookCalculations.")
    return {
        "lod_count": _require_int(calc.lod_count, "calc.lod_count"),
        "table_calc_count": _require_int(calc.table_calc_count, "calc.table_calc_count"),
    }


def _serialize_calc_for_plan(calc: WorkbookCalculations | None) -> dict[str, Any] | None:
    if calc is None:
        return None
    if (
        not hasattr(calc, "total_calculations")
        or not hasattr(calc, "lod_count")
        or not hasattr(calc, "table_calc_count")
        or not hasattr(calc, "calculated_fields")
    ):
        raise RustMigrationPlannerError("Migration planner calc must be a WorkbookCalculations.")
    fields = calc.calculated_fields
    if not isinstance(fields, list) or len(fields) > MAX_ITEMS:
        raise RustMigrationPlannerError(
            "Migration planner calc.calculated_fields must be a list."
        )
    serialized_fields: list[dict[str, Any]] = []
    for item in fields:
        raw_type = getattr(item, "calc_type", None)
        calc_type = getattr(raw_type, "value", raw_type)
        ref_cols = getattr(item, "referenced_columns", None)
        used_ws = getattr(item, "used_by_worksheets", None)
        if not isinstance(ref_cols, (list, tuple, set)) or len(ref_cols) > MAX_ITEMS:
            raise RustMigrationPlannerError(
                "Migration planner calc field referenced_columns must be a sequence."
            )
        if not isinstance(used_ws, (list, tuple, set)) or len(used_ws) > MAX_ITEMS:
            raise RustMigrationPlannerError(
                "Migration planner calc field used_by_worksheets must be a sequence."
            )
        serialized_fields.append(
            {
                "name": _require_str(getattr(item, "name", None), "calc_field.name"),
                "type": _require_str(calc_type, "calc_field.calc_type"),
                "complexity": _require_int(
                    getattr(item, "complexity_score", None), "calc_field.complexity_score"
                ),
                "referenced_columns": [
                    _require_str(col, "referenced_column") for col in ref_cols
                ],
                "used_by_worksheets": [
                    _require_str(ws, "used_by_worksheet") for ws in used_ws
                ],
            }
        )
    return {
        "total_calculations": _require_int(calc.total_calculations, "calc.total_calculations"),
        "lod_count": _require_int(calc.lod_count, "calc.lod_count"),
        "table_calc_count": _require_int(calc.table_calc_count, "calc.table_calc_count"),
        "calculated_fields": serialized_fields,
    }


def _serialize_opt(opt: OptimizationReport | None) -> dict[str, Any] | None:
    if opt is None:
        return None
    if not hasattr(opt, "high_priority_count"):
        raise RustMigrationPlannerError("Migration planner opt must be an OptimizationReport.")
    return {
        "high_priority_count": _require_int(opt.high_priority_count, "opt.high_priority_count")
    }


def _serialize_dict_list(items: list[dict[str, object]] | None, name: str) -> list[dict[str, Any]]:
    if items is None:
        return []
    if not isinstance(items, list) or len(items) > MAX_ITEMS:
        raise RustMigrationPlannerError(f"Migration planner {name} must be a list.")
    out: list[dict[str, Any]] = []
    for item in items:
        if not isinstance(item, dict):
            raise RustMigrationPlannerError(f"Migration planner {name}[] must be a dict.")
        out.append(_encode_json_value(item))
    return out


def _serialize_evidence(evidence: list[object] | None, fallback_file_path: str) -> list[Any]:
    if evidence is not None and (not isinstance(evidence, list) or len(evidence) > MAX_ITEMS):
        raise RustMigrationPlannerError("Migration planner evidence must be a list.")
    items = list(evidence or [])
    if not items:
        items.append(fallback_file_path)
    out: list[Any] = []
    for item in items:
        if isinstance(item, dict):
            out.append(_encode_json_value(item))
        else:
            out.append(_evidence_reference_bounded(item))
    return out


def _serialize_plan_for_dict(plan: MigrationPlan) -> dict[str, Any]:
    if not hasattr(plan, "effort") or not hasattr(plan, "coverage"):
        raise RustMigrationPlannerError("Migration planner plan must be a MigrationPlan.")
    effort = plan.effort
    if (
        not hasattr(effort, "complexity_level")
        or not hasattr(effort, "estimated_hours")
        or not hasattr(effort, "rationale")
    ):
        raise RustMigrationPlannerError("Migration planner effort must be a MigrationEffort.")
    if not isinstance(plan.coverage, dict):
        raise RustMigrationPlannerError("Migration planner coverage must be a dict.")
    for list_field in (
        "risks",
        "strategy_steps",
        "sources",
        "visuals",
        "calculations",
        "filters",
        "interactions",
        "dependencies",
        "manual_work",
        "recommendations",
        "evidence",
    ):
        raw = getattr(plan, list_field, None)
        if not isinstance(raw, list) or len(raw) > MAX_ITEMS:
            raise RustMigrationPlannerError(f"Migration planner {list_field} must be a list.")
    if not isinstance(effort.rationale, list) or len(effort.rationale) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner effort.rationale must be a list.")
    return {
        "workbook_name": _encode_json_value(plan.workbook_name),
        "generated_at": _encode_json_value(plan.generated_at),
        "summary": _encode_json_value(plan.summary),
        "effort": {
            "complexity_level": _encode_json_value(effort.complexity_level),
            "estimated_hours": _encode_json_value(effort.estimated_hours),
            "rationale": _encode_json_value(list(effort.rationale)),
        },
        "risks": _encode_json_value(list(plan.risks)),
        "strategy_steps": _encode_json_value(list(plan.strategy_steps)),
        "coverage": _encode_json_value(plan.coverage),
        "sources": _encode_json_value(plan.sources),
        "visuals": _encode_json_value(plan.visuals),
        "calculations": _encode_json_value(plan.calculations),
        "filters": _encode_json_value(plan.filters),
        "interactions": _encode_json_value(plan.interactions),
        "dependencies": _encode_json_value(plan.dependencies),
        "manual_work": _encode_json_value(list(plan.manual_work)),
        "recommendations": _encode_json_value(list(plan.recommendations)),
        "expected_result": _encode_json_value(plan.expected_result),
        "evidence": _encode_json_value(list(plan.evidence)),
        "universal_migration_claim": _encode_json_value(plan.universal_migration_claim),
    }


def _serialize_plan_for_markdown(plan: MigrationPlan) -> dict[str, Any]:
    if not hasattr(plan, "effort"):
        raise RustMigrationPlannerError("Migration planner plan must be a MigrationPlan.")
    effort = plan.effort
    if (
        not hasattr(effort, "complexity_level")
        or not hasattr(effort, "estimated_hours")
        or not hasattr(effort, "rationale")
    ):
        raise RustMigrationPlannerError("Migration planner effort must be a MigrationEffort.")
    return {
        "workbook_name": _require_str(plan.workbook_name, "plan.workbook_name"),
        "generated_at": _require_str(plan.generated_at, "plan.generated_at"),
        "summary": _require_str(plan.summary, "plan.summary"),
        "expected_result": _require_str(plan.expected_result, "plan.expected_result"),
        "effort": {
            "complexity_level": _require_str(
                effort.complexity_level, "effort.complexity_level"
            ),
            "estimated_hours": _require_int(effort.estimated_hours, "effort.estimated_hours"),
            "rationale": _require_str_list(effort.rationale, "effort.rationale"),
        },
        "risks": _require_str_list(plan.risks, "plan.risks"),
        "manual_work": _require_str_list(plan.manual_work, "plan.manual_work"),
        "strategy_steps": _require_str_list(plan.strategy_steps, "plan.strategy_steps"),
    }


def _reconstruct_effort(payload: Any) -> MigrationEffort:
    from core.migration_planner import MigrationEffort

    if not isinstance(payload, dict) or set(payload) != _EFFORT_KEYS:
        raise RustMigrationPlannerError("Migration planner effort payload shape is invalid.")
    return MigrationEffort(
        complexity_level=_require_str(payload["complexity_level"], "effort.complexity_level"),
        estimated_hours=_require_int(payload["estimated_hours"], "effort.estimated_hours"),
        rationale=_require_str_list(payload["rationale"], "effort.rationale"),
    )


def _require_dict_list(value: Any, name: str) -> list[dict[str, object]]:
    if not isinstance(value, list) or len(value) > MAX_ITEMS:
        raise RustMigrationPlannerError(f"Migration planner {name} must be a list.")
    out: list[dict[str, object]] = []
    for item in value:
        if not isinstance(item, dict):
            raise RustMigrationPlannerError(f"Migration planner {name}[] must be a dict.")
        out.append(item)
    return out


def _reconstruct_plan(payload: Any, expected_workbook_name: str) -> MigrationPlan:
    from core.migration_planner import MigrationPlan

    if not isinstance(payload, dict) or set(payload) != _PLAN_KEYS:
        raise RustMigrationPlannerError("Migration planner plan payload shape is invalid.")
    workbook_name = _require_str(payload["workbook_name"], "plan.workbook_name")
    if workbook_name != expected_workbook_name:
        raise RustMigrationPlannerError("Migration planner workbook_name mismatch.")
    coverage = payload["coverage"]
    if not isinstance(coverage, dict):
        raise RustMigrationPlannerError("Migration planner coverage must be a dict.")
    evidence = payload["evidence"]
    if not isinstance(evidence, list) or len(evidence) > MAX_ITEMS:
        raise RustMigrationPlannerError("Migration planner evidence must be a list.")
    return MigrationPlan(
        workbook_name=workbook_name,
        generated_at=_require_str(payload["generated_at"], "plan.generated_at"),
        summary=_require_str(payload["summary"], "plan.summary"),
        effort=_reconstruct_effort(payload["effort"]),
        risks=_require_str_list(payload["risks"], "plan.risks"),
        strategy_steps=_require_str_list(payload["strategy_steps"], "plan.strategy_steps"),
        coverage=coverage,
        sources=_require_dict_list(payload["sources"], "plan.sources"),
        visuals=_require_dict_list(payload["visuals"], "plan.visuals"),
        calculations=_require_dict_list(payload["calculations"], "plan.calculations"),
        filters=_require_dict_list(payload["filters"], "plan.filters"),
        interactions=_require_dict_list(payload["interactions"], "plan.interactions"),
        dependencies=_require_dict_list(payload["dependencies"], "plan.dependencies"),
        manual_work=_require_str_list(payload["manual_work"], "plan.manual_work"),
        recommendations=_require_dict_list(payload["recommendations"], "plan.recommendations"),
        expected_result=_require_str(payload["expected_result"], "plan.expected_result"),
        evidence=evidence,
        universal_migration_claim=_require_bool(
            payload["universal_migration_claim"], "plan.universal_migration_claim"
        ),
    )


def calculate_effort_native(
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None,
    calc: WorkbookCalculations | None,
    opt: OptimizationReport | None,
) -> MigrationEffort:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "calculate_effort",
            "audit": _serialize_audit_for_effort(audit),
            "conn": _serialize_conn_for_effort(conn),
            "calc": _serialize_calc_for_effort(calc),
            "opt": _serialize_opt(opt),
        }
    )
    if set(response) != {"protocol", "status", "effort"}:
        raise RustMigrationPlannerError("Migration planner response shape is invalid.")
    return _reconstruct_effort(response["effort"])


def generate_migration_plan_native(
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None,
    calc: WorkbookCalculations | None,
    opt: OptimizationReport | None,
    *,
    filters: list[dict[str, object]] | None = None,
    interactions: list[dict[str, object]] | None = None,
    dependencies: list[dict[str, object]] | None = None,
    evidence: list[object] | None = None,
) -> MigrationPlan:
    audit_payload = _serialize_audit_for_plan(audit)
    conn_payload = _serialize_conn_for_plan(conn)
    calc_payload = _serialize_calc_for_plan(calc)
    opt_payload = _serialize_opt(opt)
    fallback_file_path = _require_str(
        conn.file_path if conn is not None else audit.file_path, "file_path"
    )
    generated_at = datetime.now().strftime("%Y-%m-%d %H:%M")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_migration_plan",
            "generated_at": generated_at,
            "audit": audit_payload,
            "conn": conn_payload,
            "calc": calc_payload,
            "opt": opt_payload,
            "filters": _serialize_dict_list(filters, "filters"),
            "interactions": _serialize_dict_list(interactions, "interactions"),
            "dependencies": _serialize_dict_list(dependencies, "dependencies"),
            "evidence": _serialize_evidence(evidence, fallback_file_path),
        }
    )
    if set(response) != {"protocol", "status", "plan"}:
        raise RustMigrationPlannerError("Migration planner response shape is invalid.")
    return _reconstruct_plan(response["plan"], audit_payload["workbook_name"])


def migration_plan_to_dict_native(
    plan: MigrationPlan,
    *,
    local_only: bool = False,
) -> dict[str, object]:
    if type(local_only) is not bool:
        raise RustMigrationPlannerError("Migration planner local_only must be a bool.")
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "migration_plan_to_dict",
            "local_only": local_only,
            "plan": _serialize_plan_for_dict(plan),
        }
    )
    if set(response) != {"protocol", "status", "result"} or not isinstance(
        response["result"], dict
    ):
        raise RustMigrationPlannerError("Migration planner to_dict response shape is invalid.")
    return response["result"]


def migration_plan_to_markdown_native(plan: MigrationPlan) -> str:
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "migration_plan_to_markdown",
            "plan": _serialize_plan_for_markdown(plan),
        }
    )
    if (
        set(response) != {"protocol", "status", "markdown"}
        or type(response["markdown"]) is not str
    ):
        raise RustMigrationPlannerError("Migration planner markdown response shape is invalid.")
    return response["markdown"]


def _within_minute_boundary(left: str, right: str) -> bool:
    if left == right:
        return True
    try:
        dt_left = datetime.strptime(left, "%Y-%m-%d %H:%M")
        dt_right = datetime.strptime(right, "%Y-%m-%d %H:%M")
    except ValueError:
        return False
    return abs((dt_left - dt_right).total_seconds()) <= 60.0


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
        elif hasattr(a, "__dataclass_fields__"):
            fields = tuple(a.__dataclass_fields__)
            for field_name in fields:
                if (
                    field_name == "generated_at"
                    and "expected_result" in a.__dataclass_fields__
                ):
                    val_a = getattr(a, field_name)
                    val_b = getattr(b, field_name)
                    if type(val_a) is not str or type(val_b) is not str:
                        return False
                    if not _within_minute_boundary(val_a, val_b):
                        return False
                else:
                    pending.append((getattr(a, field_name), getattr(b, field_name)))
        elif a != b:
            return False
    return True


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(configured_mode(), oracle_call, native_call, equivalent=_same)


def dispatch_calculate_effort(
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None,
    calc: WorkbookCalculations | None,
    opt: OptimizationReport | None,
    oracle: Callable[
        [
            WorkbookAudit,
            WorkbookConnectionAnalysis | None,
            WorkbookCalculations | None,
            OptimizationReport | None,
        ],
        MigrationEffort,
    ],
) -> MigrationEffort:
    return _dispatch(
        lambda: oracle(audit, conn, calc, opt),
        lambda: calculate_effort_native(audit, conn, calc, opt),
    )


def dispatch_generate_migration_plan(
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None,
    calc: WorkbookCalculations | None,
    opt: OptimizationReport | None,
    filters: list[dict[str, object]] | None,
    interactions: list[dict[str, object]] | None,
    dependencies: list[dict[str, object]] | None,
    evidence: list[object] | None,
    oracle: Callable[..., MigrationPlan],
) -> MigrationPlan:
    return _dispatch(
        lambda: oracle(
            audit,
            conn,
            calc,
            opt,
            filters=filters,
            interactions=interactions,
            dependencies=dependencies,
            evidence=evidence,
        ),
        lambda: generate_migration_plan_native(
            audit,
            conn,
            calc,
            opt,
            filters=filters,
            interactions=interactions,
            dependencies=dependencies,
            evidence=evidence,
        ),
    )


def dispatch_migration_plan_to_dict(
    plan: MigrationPlan,
    local_only: bool,
    oracle: Callable[..., dict[str, object]],
) -> dict[str, object]:
    return _dispatch(
        lambda: oracle(plan, local_only=local_only),
        lambda: migration_plan_to_dict_native(plan, local_only=local_only),
    )


def dispatch_migration_plan_to_markdown(
    plan: MigrationPlan,
    oracle: Callable[[MigrationPlan], str],
) -> str:
    return _dispatch(
        lambda: oracle(plan),
        lambda: migration_plan_to_markdown_native(plan),
    )


__all__ = [
    "ANALYZER_VERSION",
    "BINARY_ENV",
    "MAX_EVIDENCE_BYTES",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_RESPONSE_DEPTH",
    "MAX_RESPONSE_NODES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustMigrationPlannerError",
    "TIMEOUT_SECONDS",
    "calculate_effort_native",
    "configured_binary",
    "configured_mode",
    "dispatch_calculate_effort",
    "dispatch_generate_migration_plan",
    "dispatch_migration_plan_to_dict",
    "dispatch_migration_plan_to_markdown",
    "generate_migration_plan_native",
    "migration_plan_to_dict_native",
    "migration_plan_to_markdown_native",
    "parse_response",
]
