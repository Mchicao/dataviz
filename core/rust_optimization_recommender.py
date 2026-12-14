from __future__ import annotations

import logging
import math
import time
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, TypeVar

from core.rust_binary import configured_rust_binary
from core.rust_bridge import BridgeLimits, RustBridge, ShadowPolicy

if TYPE_CHECKING:
    from core.calculation_extractor import WorkbookCalculations
    from core.connection_analyzer import WorkbookConnectionAnalysis
    from core.optimization_recommender import OptimizationReport, Recommendation
    from core.twb_column_auditor import WorkbookAudit

PROTOCOL = "dataviz.optimization_recommender.v1"
MODE_ENV = "DATAVIZ_OPTIMIZATION_MODE"
BINARY_ENV = "DATAVIZ_OPTIMIZATION_BINARY"
MAX_REQUEST_BYTES = 16 * 1024 * 1024
MAX_RESPONSE_BYTES = 8 * 1024 * 1024
MAX_STDERR_BYTES = 64 * 1024
MAX_STRING = MAX_REQUEST_BYTES
MAX_ITEMS = 65_536
MAX_RESPONSE_DEPTH = 32
MAX_RESPONSE_NODES = 500_000
TIMEOUT_SECONDS = 10.0

_REC_KEYS = frozenset(
    {
        "rec_type",
        "priority",
        "effort",
        "title",
        "description",
        "datasource",
        "estimated_savings",
        "sql_suggestion",
    }
)
_REPORT_KEYS = frozenset({"workbook_name", "recommendations"})
_logger = logging.getLogger(__name__)
_T = TypeVar("_T")


class RustOptimizationRecommenderError(ValueError):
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
    "rust_optimization_recommender",
    "Optimization recommender",
    RustOptimizationRecommenderError,
    _limits,
    logger=_logger,
)


def configured_mode() -> str:
    return _BRIDGE.mode(MODE_ENV)


def configured_binary() -> Path:
    return configured_rust_binary(
        "dataviz-optimization-recommender", BINARY_ENV, RustOptimizationRecommenderError, "Optimization recommender"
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
        raise RustOptimizationRecommenderError(f"Optimization recommender {name} must be a str.")
    return value


def _require_opt_str(value: Any, name: str) -> str | None:
    if value is None:
        return None
    if type(value) is not str:
        raise RustOptimizationRecommenderError(
            f"Optimization recommender {name} must be a str or None."
        )
    return value


def _require_bool(value: Any, name: str) -> bool:
    if type(value) is not bool:
        raise RustOptimizationRecommenderError(f"Optimization recommender {name} must be a bool.")
    return value


def _require_int(value: Any, name: str) -> int:
    if type(value) is not int:
        raise RustOptimizationRecommenderError(f"Optimization recommender {name} must be an int.")
    return value


def _require_opt_int(value: Any, name: str) -> int | None:
    if value is None:
        return None
    return _require_int(value, name)


def _require_opt_finite_float(value: Any, name: str) -> float | None:
    if value is None:
        return None
    if type(value) not in (int, float):
        raise RustOptimizationRecommenderError(
            f"Optimization recommender {name} must be numeric."
        )
    out = float(value)
    if not math.isfinite(out):
        raise RustOptimizationRecommenderError(
            f"Optimization recommender {name} must be finite."
        )
    return out


def _serialize_audit(audit: WorkbookAudit) -> dict[str, Any]:
    if not hasattr(audit, "workbook_name") or not hasattr(audit, "datasources"):
        raise RustOptimizationRecommenderError(
            "Optimization recommender audit must be a WorkbookAudit."
        )
    workbook_name = _require_str(audit.workbook_name, "workbook_name")
    datasources = audit.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender audit.datasources must be a list."
        )
    serialized_ds: list[dict[str, Any]] = []
    for ds in datasources:
        if not hasattr(ds, "columns"):
            raise RustOptimizationRecommenderError(
                "Optimization recommender datasource must have columns."
            )
        columns = ds.columns
        if not isinstance(columns, list) or len(columns) > MAX_ITEMS:
            raise RustOptimizationRecommenderError(
                "Optimization recommender ds.columns must be a list."
            )
        serialized_cols = [
            {
                "name": _require_str(getattr(col, "name", None), "column.name"),
                "is_used": _require_bool(getattr(col, "is_used", None), "column.is_used"),
                "is_hidden": _require_bool(getattr(col, "is_hidden", None), "column.is_hidden"),
                "is_calculated": _require_bool(
                    getattr(col, "is_calculated", None), "column.is_calculated"
                ),
                "estimated_bytes": _require_int(
                    getattr(col, "estimated_bytes", None), "column.estimated_bytes"
                ),
            }
            for col in columns
        ]
        raw_usage = getattr(ds, "usage_percent", None)
        raw_savings = getattr(ds, "estimated_savings_bytes_per_row", None)
        serialized_ds.append(
            {
                "caption": _require_str(getattr(ds, "caption", None), "ds.caption"),
                "table": _require_opt_str(getattr(ds, "table", None), "ds.table"),
                "schema": _require_opt_str(getattr(ds, "schema", None), "ds.schema"),
                "total_columns": _require_int(
                    getattr(ds, "total_columns", None), "ds.total_columns"
                ),
                "used_columns": _require_int(
                    getattr(ds, "used_columns", None), "ds.used_columns"
                ),
                "hidden_columns": _require_int(
                    getattr(ds, "hidden_columns", None), "ds.hidden_columns"
                ),
                "usage_percent": _require_opt_finite_float(raw_usage, "ds.usage_percent"),
                "estimated_savings_bytes_per_row": _require_opt_int(
                    raw_savings, "ds.estimated_savings_bytes_per_row"
                ),
                "columns": serialized_cols,
            }
        )
    return {"workbook_name": workbook_name, "datasources": serialized_ds}


def _serialize_conn_analysis(
    conn_analysis: WorkbookConnectionAnalysis | None,
) -> dict[str, Any] | None:
    if conn_analysis is None:
        return None
    if not hasattr(conn_analysis, "datasources"):
        raise RustOptimizationRecommenderError(
            "Optimization recommender conn_analysis must have datasources."
        )
    datasources = conn_analysis.datasources
    if not isinstance(datasources, list) or len(datasources) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender conn_analysis.datasources must be a list."
        )
    serialized_ds: list[dict[str, Any]] = []
    for conn in datasources:
        raw_type = getattr(conn, "connection_type", None)
        conn_type = getattr(raw_type, "value", raw_type)
        issues = getattr(conn, "issues", None)
        if not isinstance(issues, list) or len(issues) > MAX_ITEMS:
            raise RustOptimizationRecommenderError(
                "Optimization recommender conn.issues must be a list."
            )
        serialized_issues = [
            {"issue_type": _require_str(getattr(issue, "issue_type", None), "issue.issue_type")}
            for issue in issues
        ]
        serialized_ds.append(
            {
                "datasource_caption": _require_str(
                    getattr(conn, "datasource_caption", None), "conn.datasource_caption"
                ),
                "connection_type": _require_str(conn_type, "conn.connection_type"),
                "issues": serialized_issues,
            }
        )
    return {"datasources": serialized_ds}


def _serialize_calc_analysis(
    calc_analysis: WorkbookCalculations | None,
) -> dict[str, Any] | None:
    if calc_analysis is None:
        return None
    if not hasattr(calc_analysis, "calculated_fields"):
        raise RustOptimizationRecommenderError(
            "Optimization recommender calc_analysis must have calculated_fields."
        )
    fields = calc_analysis.calculated_fields
    if not isinstance(fields, list) or len(fields) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender calc_analysis.calculated_fields must be a list."
        )
    serialized_fields: list[dict[str, Any]] = []
    for calc in fields:
        raw_type = getattr(calc, "calc_type", None)
        calc_type = getattr(raw_type, "value", raw_type)
        serialized_fields.append(
            {
                "caption": _require_str(getattr(calc, "caption", None), "calc.caption"),
                "formula": _require_str(getattr(calc, "formula", None), "calc.formula"),
                "calc_type": _require_str(calc_type, "calc.calc_type"),
                "complexity_score": _require_int(
                    getattr(calc, "complexity_score", None), "calc.complexity_score"
                ),
            }
        )
    return {"calculated_fields": serialized_fields}


def _serialize_blended_sheets(
    blended_sheets: list[Any] | None,
) -> list[dict[str, Any]] | None:
    if blended_sheets is None:
        return None
    if not isinstance(blended_sheets, list) or len(blended_sheets) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender blended_sheets must be a list."
        )
    serialized: list[dict[str, Any]] = []
    for sheet in blended_sheets:
        secondary = getattr(sheet, "secondary_datasources", None)
        if not isinstance(secondary, list) or len(secondary) > MAX_ITEMS:
            raise RustOptimizationRecommenderError(
                "Optimization recommender sheet.secondary_datasources must be a list."
            )
        serialized.append(
            {
                "worksheet_name": _require_str(
                    getattr(sheet, "worksheet_name", None), "sheet.worksheet_name"
                ),
                "primary_datasource": _require_str(
                    getattr(sheet, "primary_datasource", None), "sheet.primary_datasource"
                ),
                "secondary_datasources": [
                    _require_str(item, "secondary_datasource") for item in secondary
                ],
            }
        )
    return serialized


def _serialize_report(report: OptimizationReport) -> dict[str, Any]:
    from core.optimization_recommender import Effort, Priority, RecommendationType

    if not hasattr(report, "workbook_name") or not hasattr(report, "recommendations"):
        raise RustOptimizationRecommenderError(
            "Optimization recommender report must be an OptimizationReport."
        )
    workbook_name = _require_str(report.workbook_name, "workbook_name")
    recs = report.recommendations
    if not isinstance(recs, list) or len(recs) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender report.recommendations must be a list."
        )
    serialized_recs: list[dict[str, Any]] = []
    for rec in recs:
        if not isinstance(rec.rec_type, RecommendationType):
            raise RustOptimizationRecommenderError(
                "Optimization recommender rec_type must be a RecommendationType."
            )
        if not isinstance(rec.priority, Priority):
            raise RustOptimizationRecommenderError(
                "Optimization recommender priority must be a Priority."
            )
        if not isinstance(rec.effort, Effort):
            raise RustOptimizationRecommenderError(
                "Optimization recommender effort must be an Effort."
            )
        serialized_recs.append(
            {
                "rec_type": rec.rec_type.value,
                "priority": rec.priority.value,
                "effort": rec.effort.value,
                "title": _require_str(rec.title, "rec.title"),
                "description": _require_str(rec.description, "rec.description"),
                "datasource": _require_opt_str(rec.datasource, "rec.datasource"),
                "estimated_savings": _require_opt_str(
                    rec.estimated_savings, "rec.estimated_savings"
                ),
                "sql_suggestion": _require_opt_str(rec.sql_suggestion, "rec.sql_suggestion"),
            }
        )
    return {"workbook_name": workbook_name, "recommendations": serialized_recs}


def _reconstruct_recommendation(payload: Any) -> Recommendation:
    from core.optimization_recommender import (
        Effort,
        Priority,
        Recommendation,
        RecommendationType,
    )

    if not isinstance(payload, dict) or set(payload) != _REC_KEYS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender recommendation payload shape is invalid."
        )
    try:
        rec_type = RecommendationType(_require_str(payload["rec_type"], "rec_type"))
        priority = Priority(_require_str(payload["priority"], "priority"))
        effort = Effort(_require_str(payload["effort"], "effort"))
    except ValueError:
        raise RustOptimizationRecommenderError(
            "Optimization recommender enum value is invalid."
        ) from None
    return Recommendation(
        rec_type=rec_type,
        priority=priority,
        effort=effort,
        title=_require_str(payload["title"], "title"),
        description=_require_str(payload["description"], "description"),
        datasource=_require_opt_str(payload["datasource"], "datasource"),
        estimated_savings=_require_opt_str(payload["estimated_savings"], "estimated_savings"),
        sql_suggestion=_require_opt_str(payload["sql_suggestion"], "sql_suggestion"),
    )


def _reconstruct_report(payload: Any, expected_workbook_name: str) -> OptimizationReport:
    from core.optimization_recommender import OptimizationReport

    if not isinstance(payload, dict) or set(payload) != _REPORT_KEYS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender report payload shape is invalid."
        )
    workbook_name = _require_str(payload["workbook_name"], "workbook_name")
    if workbook_name != expected_workbook_name:
        raise RustOptimizationRecommenderError(
            "Optimization recommender workbook_name mismatch."
        )
    raw_recs = payload["recommendations"]
    if not isinstance(raw_recs, list) or len(raw_recs) > MAX_ITEMS:
        raise RustOptimizationRecommenderError(
            "Optimization recommender recommendations payload is invalid."
        )
    recommendations = [_reconstruct_recommendation(item) for item in raw_recs]
    return OptimizationReport(workbook_name=workbook_name, recommendations=recommendations)


def generate_recommendations_native(
    audit: WorkbookAudit,
    conn_analysis: WorkbookConnectionAnalysis | None = None,
    calc_analysis: WorkbookCalculations | None = None,
    blended_sheets: list[Any] | None = None,
) -> OptimizationReport:
    audit_payload = _serialize_audit(audit)
    conn_payload = _serialize_conn_analysis(conn_analysis)
    calc_payload = _serialize_calc_analysis(calc_analysis)
    blended_payload = _serialize_blended_sheets(blended_sheets)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_recommendations",
            "audit": audit_payload,
            "conn_analysis": conn_payload,
            "calc_analysis": calc_payload,
            "blended_sheets": blended_payload,
        }
    )
    if set(response) != {"protocol", "status", "report"}:
        raise RustOptimizationRecommenderError(
            "Optimization recommender response shape is invalid."
        )
    return _reconstruct_report(response["report"], audit_payload["workbook_name"])


def generate_report_markdown_native(report: OptimizationReport) -> str:
    payload = _serialize_report(report)
    response = _execute(
        {
            "protocol": PROTOCOL,
            "op": "generate_report_markdown",
            "report": payload,
        }
    )
    if set(response) != {"protocol", "status", "markdown"} or type(response["markdown"]) is not str:
        raise RustOptimizationRecommenderError(
            "Optimization recommender markdown response shape is invalid."
        )
    return response["markdown"]


def _dispatch(oracle_call: Callable[[], _T], native_call: Callable[[], _T]) -> _T:
    return _BRIDGE.dispatch(
        configured_mode(), oracle_call, native_call, policy=ShadowPolicy(ordered_mapping=False)
    )


def dispatch_generate_recommendations(
    audit: WorkbookAudit,
    conn_analysis: WorkbookConnectionAnalysis | None,
    calc_analysis: WorkbookCalculations | None,
    blended_sheets: list[Any] | None,
    oracle: Callable[
        [
            WorkbookAudit,
            WorkbookConnectionAnalysis | None,
            WorkbookCalculations | None,
            list[Any] | None,
        ],
        OptimizationReport,
    ],
) -> OptimizationReport:
    return _dispatch(
        lambda: oracle(audit, conn_analysis, calc_analysis, blended_sheets),
        lambda: generate_recommendations_native(audit, conn_analysis, calc_analysis, blended_sheets),
    )


def dispatch_generate_report_markdown(
    report: OptimizationReport,
    oracle: Callable[[OptimizationReport], str],
) -> str:
    return _dispatch(
        lambda: oracle(report),
        lambda: generate_report_markdown_native(report),
    )


__all__ = [
    "BINARY_ENV",
    "MAX_ITEMS",
    "MAX_REQUEST_BYTES",
    "MAX_RESPONSE_BYTES",
    "MAX_STDERR_BYTES",
    "MAX_STRING",
    "MODE_ENV",
    "PROTOCOL",
    "RustOptimizationRecommenderError",
    "TIMEOUT_SECONDS",
    "configured_binary",
    "configured_mode",
    "dispatch_generate_recommendations",
    "dispatch_generate_report_markdown",
    "generate_recommendations_native",
    "generate_report_markdown_native",
    "parse_response",
]
