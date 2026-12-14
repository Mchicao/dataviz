from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Any

import pytest

from core import optimization_recommender, rust_bridge
from core import rust_optimization_recommender as bridge
from core.blending_detector import BlendedWorksheet
from core.connection_analyzer import (
    ConnectionAnalysis,
    ConnectionType,
    CustomSQLIssue,
    WorkbookConnectionAnalysis,
)
from core.optimization_recommender import (
    Effort,
    OptimizationReport,
    Priority,
    Recommendation,
    RecommendationType,
)
from core.rust_binary import workspace_binary
from core.twb_column_auditor import ColumnInfo, DatasourceAudit, WorkbookAudit

ROOT = Path(__file__).resolve().parent.parent
BINARY = (
    workspace_binary("dataviz-optimization-recommender")
)
LOGGER = "core.rust_optimization_recommender"


class _FakeCalcType(Enum):
    LOD = "lod"
    CONDITIONAL = "conditional"
    SIMPLE = "simple"


@dataclass
class _FakeCalcField:
    name: str
    caption: str
    formula: str
    datatype: str
    calc_type: _FakeCalcType
    complexity_score: int = 1


@dataclass
class _FakeWorkbookCalculations:
    file_path: str
    calculated_fields: list[_FakeCalcField] = field(default_factory=list)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release optimization-recommender worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_recommendations_parity(
    monkeypatch: pytest.MonkeyPatch,
    audit: WorkbookAudit,
    conn_analysis: WorkbookConnectionAnalysis | None = None,
    calc_analysis: Any = None,
    blended_sheets: list[Any] | None = None,
) -> OptimizationReport:
    expected = optimization_recommender._generate_recommendations_python(
        audit, conn_analysis, calc_analysis, blended_sheets
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = optimization_recommender.generate_recommendations(
        audit, conn_analysis, calc_analysis, blended_sheets
    )
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_markdown_parity(
    monkeypatch: pytest.MonkeyPatch,
    report: OptimizationReport,
) -> str:
    expected = optimization_recommender._generate_report_markdown_python(report)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = optimization_recommender.generate_report_markdown(report)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _sample_audit(total_cols: int = 30, used_cols: int = 22) -> WorkbookAudit:
    columns = [
        ColumnInfo(
            name=f"col_{i}",
            local_name=f"col_{i}",
            data_type="string",
            width=100,
            is_used=(i < used_cols),
            is_hidden=False,
            is_calculated=(i == 0),
        )
        for i in range(total_cols)
    ]
    ds = DatasourceAudit(
        name="ds_1",
        caption="Sales DS",
        table="fact_sales",
        schema="dbo",
        server="srv",
        database="wh",
        total_columns=total_cols,
        used_columns=used_cols,
        unused_columns=total_cols - used_cols,
        hidden_columns=0,
        columns=columns,
    )
    return WorkbookAudit(
        file_path="sales.twb",
        workbook_name="SalesWorkbook",
        datasources=[ds],
        total_columns=total_cols,
        total_used=used_cols,
        total_unused=total_cols - used_cols,
    )


def test_rust_mode_rejects_corrupt_oversized_and_bad_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    audit = _sample_audit(total_cols=10, used_cols=2)

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","report":{},"report":{}}',
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","report":{"workbook_name":"SalesWorkbook","recommendations":[]}}',
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","report":{"workbook_name":"Other","recommendations":[]}}',
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","report":{"workbook_name":"SalesWorkbook","recommendations":[{"rec_type":"unknown"}]}}',
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustOptimizationRecommenderError):
            optimization_recommender.generate_recommendations(audit)

    oversized_response = (
        b'{"protocol":"dataviz.optimization_recommender.v1","status":"ok","markdown":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustOptimizationRecommenderError):
        optimization_recommender.generate_report_markdown(
            OptimizationReport(workbook_name="SalesWorkbook")
        )

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    bad_audit: Any = "not an audit"
    with pytest.raises(bridge.RustOptimizationRecommenderError):
        optimization_recommender.generate_recommendations(bad_audit)

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustOptimizationRecommenderError):
        optimization_recommender.generate_recommendations(audit)


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = b'{"protocol":"dataviz.optimization_recommender.v1","op":"generate_report_markdown","report":{"workbook_name":"x","recommendations":[]},"op":"generate_report_markdown"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed = bridge.parse_response(raw)
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.optimization_recommender.v1","op":"generate_report_markdown","report":{"workbook_name":"x","recommendations":[]}}{}'
    raw_trailing = bridge._invoke(
        trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS
    )
    parsed_trailing = bridge.parse_response(raw_trailing)
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_parity_datasource_hide_and_view_over_20_columns(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    audit_over_20 = _sample_audit(total_cols=35, used_cols=23)
    report = _assert_recommendations_parity(monkeypatch, audit_over_20)
    view_recs = [
        r for r in report.recommendations if r.rec_type == RecommendationType.CREATE_VIEW
    ]
    assert len(view_recs) == 1
    assert "-- ... 2 más" in (view_recs[0].sql_suggestion or "")
    _assert_markdown_parity(monkeypatch, report)

    ds_medium_hide = DatasourceAudit(
        name="ds_med",
        caption="Medium Usage",
        table="orders",
        schema="public",
        server=None,
        database=None,
        total_columns=20,
        used_columns=11,
        unused_columns=9,
        hidden_columns=2,
        columns=[
            ColumnInfo(
                name=f"c{i}",
                local_name=f"c{i}",
                data_type="integer",
                is_used=(i < 11),
                is_hidden=(i >= 18),
            )
            for i in range(20)
        ],
    )
    ds_no_schema = DatasourceAudit(
        name="ds_no_schema",
        caption="No Schema",
        table="tbl",
        schema="",
        server=None,
        database=None,
        total_columns=10,
        used_columns=2,
        unused_columns=8,
        hidden_columns=4,
        columns=[
            ColumnInfo(
                name=f"k{i}",
                local_name=f"k{i}",
                data_type="string",
                is_used=(i < 2),
                is_hidden=(i >= 6),
            )
            for i in range(10)
        ],
    )
    audit_mixed = WorkbookAudit(
        file_path="mixed.twb",
        workbook_name="MixedAudit",
        datasources=[ds_medium_hide, ds_no_schema],
    )
    report_mixed = _assert_recommendations_parity(monkeypatch, audit_mixed)
    assert any(r.priority == Priority.MEDIUM for r in report_mixed.recommendations)
    _assert_markdown_parity(monkeypatch, report_mixed)


def test_parity_connections_calculations_blending_and_markdown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    audit = _sample_audit(total_cols=30, used_cols=10)
    conn_analysis = WorkbookConnectionAnalysis(
        file_path="wb.twb",
        datasources=[
            ConnectionAnalysis(
                datasource_name="sql_ds",
                datasource_caption="Custom SQL DS",
                connection_type=ConnectionType.CUSTOM_SQL,
                issues=[
                    CustomSQLIssue(
                        issue_type="select_star",
                        severity="high",
                        description="d1",
                        suggestion="s1",
                    ),
                    CustomSQLIssue(
                        issue_type="no_where",
                        severity="medium",
                        description="d2",
                        suggestion="s2",
                    ),
                    CustomSQLIssue(
                        issue_type="subquery",
                        severity="low",
                        description="d3",
                        suggestion="s3",
                    ),
                ],
            ),
            ConnectionAnalysis(
                datasource_name="native_ds",
                datasource_caption="Native DS",
                connection_type=ConnectionType.NATIVE_TABLE,
                issues=[
                    CustomSQLIssue(
                        issue_type="select_star",
                        severity="high",
                        description="ignored",
                        suggestion="ignored",
                    )
                ],
            ),
        ],
    )
    calc_analysis = _FakeWorkbookCalculations(
        file_path="wb.twb",
        calculated_fields=[
            _FakeCalcField(
                name="lod1",
                caption="LOD 1",
                formula="{FIXED [A]: SUM([B])}",
                datatype="real",
                calc_type=_FakeCalcType.LOD,
                complexity_score=7,
            ),
            _FakeCalcField(
                name="lod2",
                caption="LOD 2",
                formula="{INCLUDE [A]: SUM([B])}",
                datatype="real",
                calc_type=_FakeCalcType.LOD,
                complexity_score=9,
            ),
            _FakeCalcField(
                name="lod_low",
                caption="LOD Low",
                formula="{EXCLUDE [A]: SUM([B])}",
                datatype="real",
                calc_type=_FakeCalcType.LOD,
                complexity_score=6,
            ),
            _FakeCalcField(
                name="lod3",
                caption="LOD 3",
                formula="{FIXED [C]: AVG([D])}",
                datatype="real",
                calc_type=_FakeCalcType.LOD,
                complexity_score=8,
            ),
            _FakeCalcField(
                name="lod4",
                caption="LOD 4 Capped",
                formula="{FIXED [E]: MIN([F])}",
                datatype="real",
                calc_type=_FakeCalcType.LOD,
                complexity_score=10,
            ),
            _FakeCalcField(
                name="case_med",
                caption="Case Medium",
                formula="CASE [X] WHEN 1 THEN 'a' WHEN 2 THEN 'b' WHEN 3 THEN 'c' WHEN 4 THEN 'd' END",
                datatype="string",
                calc_type=_FakeCalcType.CONDITIONAL,
                complexity_score=5,
            ),
            _FakeCalcField(
                name="case_high",
                caption="Case High",
                formula="CASE [X] " + " ".join(f"WHEN {i} THEN '{i}'" for i in range(10)) + " END",
                datatype="string",
                calc_type=_FakeCalcType.CONDITIONAL,
                complexity_score=10,
            ),
            _FakeCalcField(
                name="case_fallthrough_if",
                caption="Case + IF",
                formula="IF [A]=1 THEN 'CASE' ELSEIF [A]=2 THEN '2' ELSEIF [A]=3 THEN '3' ELSEIF [A]=4 THEN '4' END",
                datatype="string",
                calc_type=_FakeCalcType.CONDITIONAL,
                complexity_score=4,
            ),
            _FakeCalcField(
                name="iif_calc",
                caption="Nested IIF",
                formula="IIF(a, 1, IIF (b, 2, IIF(c, 3, IIF(d, 4, 5))))",
                datatype="integer",
                calc_type=_FakeCalcType.CONDITIONAL,
                complexity_score=4,
            ),
        ],
    )
    blended_sheets = [
        BlendedWorksheet(
            worksheet_name="Executive Overview",
            primary_datasource="Sales DS",
            secondary_datasources=["Targets", "Budget"],
        )
    ]

    report = _assert_recommendations_parity(
        monkeypatch, audit, conn_analysis, calc_analysis, blended_sheets
    )
    assert any(r.rec_type == RecommendationType.FIX_CUSTOM_SQL for r in report.recommendations)
    assert any(r.rec_type == RecommendationType.ADD_FILTER for r in report.recommendations)
    assert any("LOD 1" in r.title for r in report.recommendations)
    assert not any("LOD 4 Capped" in r.title for r in report.recommendations)
    assert any("Case High" in r.title and r.priority == Priority.HIGH for r in report.recommendations)
    assert any("Case + IF" in r.title for r in report.recommendations)
    assert any("Nested IIF" in r.title for r in report.recommendations)
    assert any("Evitar Blending" in r.title for r in report.recommendations)
    _assert_markdown_parity(monkeypatch, report)

    empty_report = _assert_recommendations_parity(
        monkeypatch,
        WorkbookAudit(file_path="empty.twb", workbook_name="Empty"),
        blended_sheets=[],
    )
    assert empty_report.total_recommendations == 0
    _assert_markdown_parity(monkeypatch, empty_report)

    manual_report = OptimizationReport(
        workbook_name="Manual",
        recommendations=[
            Recommendation(
                rec_type=RecommendationType.CHANGE_DATATYPE,
                priority=Priority.LOW,
                effort=Effort.EASY,
                title="Change type",
                description="Use int",
                datasource=None,
                estimated_savings="",
                sql_suggestion=None,
            )
        ],
    )
    _assert_markdown_parity(monkeypatch, manual_report)
