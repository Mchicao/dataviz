from __future__ import annotations

import os
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Any

import pytest

from core import migration_planner
from core import rust_migration_planner as bridge
from core.calculation_extractor import CalculatedField, CalculationType, WorkbookCalculations
from core.connection_analyzer import (
    ConnectionAnalysis,
    ConnectionType,
    CustomSQLIssue,
    WorkbookConnectionAnalysis,
)
from core.migration_planner import MigrationEffort, MigrationPlan
from core.optimization_recommender import (
    Effort,
    OptimizationReport,
    Priority,
    Recommendation,
    RecommendationType,
)
from core.rust_binary import workspace_binary
from core.twb_column_auditor import DatasourceAudit, WorkbookAudit

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-migration-planner")
LOGGER = "core.rust_migration_planner"


class _FakeEnum(Enum):
    ALPHA = "alpha"


@dataclass
class _FakeCalc:
    file_path: str
    calculated_fields: list[CalculatedField] = field(default_factory=list)
    lod_count: int = 0
    table_calc_count: int = 0

    @property
    def total_calculations(self) -> int:
        return len(self.calculated_fields)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release migration-planner worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _sample_audit(
    *,
    file_path: str = "sales.twb",
    workbook_name: str = "SalesWorkbook",
    datasources_count: int = 1,
    worksheets_count: int = 3,
    dashboards_count: int = 1,
    total_columns: int = 20,
) -> WorkbookAudit:
    datasources = [
        DatasourceAudit(
            name=f"ds_{i}",
            caption=f"DS {i}",
            table="fact_sales",
            schema="dbo",
            server="srv.internal",
            database="wh",
            total_columns=total_columns if i == 0 else 0,
            used_columns=0,
            unused_columns=0,
        )
        for i in range(datasources_count)
    ]
    return WorkbookAudit(
        file_path=file_path,
        workbook_name=workbook_name,
        datasources=datasources,
        worksheets_count=worksheets_count,
        dashboards_count=dashboards_count,
        total_columns=total_columns,
    )


def _assert_effort_parity(
    monkeypatch: pytest.MonkeyPatch,
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None = None,
    calc: Any = None,
    opt: OptimizationReport | None = None,
) -> MigrationEffort:
    expected = migration_planner._calculate_effort_python(audit, conn, calc, opt)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = migration_planner.calculate_effort(audit, conn, calc, opt)
    assert bridge._same(dispatched, expected), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_plan_parity(
    monkeypatch: pytest.MonkeyPatch,
    audit: WorkbookAudit,
    conn: WorkbookConnectionAnalysis | None = None,
    calc: Any = None,
    opt: OptimizationReport | None = None,
    *,
    filters: list[dict[str, object]] | None = None,
    interactions: list[dict[str, object]] | None = None,
    dependencies: list[dict[str, object]] | None = None,
    evidence: list[object] | None = None,
) -> MigrationPlan:
    expected = migration_planner._generate_migration_plan_python(
        audit,
        conn,
        calc,
        opt,
        filters=filters,
        interactions=interactions,
        dependencies=dependencies,
        evidence=evidence,
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = migration_planner.generate_migration_plan(
        audit,
        conn,
        calc,
        opt,
        filters=filters,
        interactions=interactions,
        dependencies=dependencies,
        evidence=evidence,
    )
    assert bridge._same(dispatched, expected), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_dict_and_markdown_parity(
    monkeypatch: pytest.MonkeyPatch,
    plan: MigrationPlan,
) -> None:
    for local_only in (False, True):
        expected_dict = migration_planner._migration_plan_to_dict_python(
            plan, local_only=local_only
        )
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        dispatched_dict = plan.to_dict(local_only=local_only)
        assert bridge._same(dispatched_dict, expected_dict), (dispatched_dict, expected_dict)
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)

    expected_md = migration_planner._migration_plan_to_markdown_python(plan)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched_md = plan.to_markdown()
    assert dispatched_md == expected_md
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)


def test_rust_mode_rejects_corrupt_oversized_and_non_finite_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    audit = _sample_audit()

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.migration_planner.v1","status":"ok","effort":{},"effort":{}}',
        b'{"protocol":"dataviz.migration_planner.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","effort":{"complexity_level":"Low","estimated_hours":4,"rationale":[]}}',
        b'{"protocol":"dataviz.migration_planner.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.migration_planner.v1","status":"ok","effort":{"complexity_level":"Low"}}',
        b'{"protocol":"dataviz.migration_planner.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustMigrationPlannerError):
            migration_planner.calculate_effort(audit, None, None, None)

    plan = migration_planner._generate_migration_plan_python(audit, None, None, None)
    oversized_response = (
        b'{"protocol":"dataviz.migration_planner.v1","status":"ok","markdown":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustMigrationPlannerError):
        plan.to_markdown()

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    bad_plan = MigrationPlan(
        workbook_name="wb",
        generated_at="2026-01-01 00:00",
        summary="s",
        effort=MigrationEffort("Low", 4, ["base"]),
        coverage={"metric": float("nan")},
    )
    with pytest.raises(ValueError):
        bad_plan.to_dict()
    bad_plan.coverage = {"metric": float("inf")}
    with pytest.raises(ValueError):
        bad_plan.to_dict()

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustMigrationPlannerError):
        migration_planner.calculate_effort(audit, None, None, None)


def test_rust_worker_rejects_duplicate_keys_trailing_data_and_non_finite() -> None:
    dup = b'{"protocol":"dataviz.migration_planner.v1","op":"calculate_effort","audit":{"datasources_count":1,"total_columns":10},"conn":null,"calc":null,"opt":null,"op":"calculate_effort"}'
    parsed = bridge.parse_response(
        bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.migration_planner.v1","op":"calculate_effort","audit":{"datasources_count":1,"total_columns":10},"conn":null,"calc":null,"opt":null}{}'
    parsed_trailing = bridge.parse_response(
        bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    )
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_effort_thresholds_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    low = _assert_effort_parity(
        monkeypatch, _sample_audit(datasources_count=1, total_columns=450)
    )
    assert (low.complexity_level, low.estimated_hours) == ("Low", 4)

    med_cols = _assert_effort_parity(
        monkeypatch, _sample_audit(datasources_count=1, total_columns=451)
    )
    assert (med_cols.complexity_level, med_cols.estimated_hours) == ("Medium", 8)

    high_lod_boundary = _assert_effort_parity(
        monkeypatch,
        _sample_audit(datasources_count=1, total_columns=10),
        calc=_FakeCalc(file_path="a.twb", lod_count=5, table_calc_count=0),
    )
    assert (high_lod_boundary.complexity_level, high_lod_boundary.estimated_hours) == ("Low", 14)

    high_lod = _assert_effort_parity(
        monkeypatch,
        _sample_audit(datasources_count=1, total_columns=10),
        calc=_FakeCalc(file_path="a.twb", lod_count=6, table_calc_count=0),
    )
    assert (high_lod.complexity_level, high_lod.estimated_hours) == ("High", 16)

    med_over_20 = _assert_effort_parity(
        monkeypatch,
        _sample_audit(datasources_count=1, total_columns=10),
        opt=OptimizationReport(
            workbook_name="wb",
            recommendations=[
                Recommendation(
                    rec_type=RecommendationType.HIDE_COLUMNS,
                    priority=Priority.HIGH,
                    effort=Effort.EASY,
                    title="t",
                    description="d",
                )
                for _ in range(9)
            ],
        ),
    )
    assert (med_over_20.complexity_level, med_over_20.estimated_hours) == ("Medium", 22)

    critical = _assert_effort_parity(
        monkeypatch,
        _sample_audit(datasources_count=1, total_columns=451),
        conn=WorkbookConnectionAnalysis(
            file_path="a.twb",
            datasources=[
                ConnectionAnalysis("ds1", "DS 1", ConnectionType.CUSTOM_SQL),
                ConnectionAnalysis("ds2", "DS 2", ConnectionType.CUSTOM_SQL),
            ],
        ),
        calc=_FakeCalc(file_path="a.twb", lod_count=6, table_calc_count=5),
        opt=OptimizationReport(
            workbook_name="wb",
            recommendations=[
                Recommendation(
                    rec_type=RecommendationType.HIDE_COLUMNS,
                    priority=Priority.HIGH,
                    effort=Effort.EASY,
                    title="t",
                    description="d",
                )
                for _ in range(3)
            ],
        ),
    )
    assert (critical.complexity_level, critical.estimated_hours) == ("Critical", 49)


def test_full_and_empty_plan_parity_and_redaction(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    empty_audit = WorkbookAudit(
        file_path=str(tmp_path / "missing.twb"),
        workbook_name="EmptyWB",
        datasources=[],
        worksheets_count=0,
        dashboards_count=0,
        total_columns=0,
    )
    empty_plan = _assert_plan_parity(monkeypatch, empty_audit)
    assert empty_plan.risks == []
    assert len(empty_plan.manual_work) == 1
    empty_evidence: Any = empty_plan.evidence[0]
    assert empty_evidence["artifact_hash"] is None
    _assert_dict_and_markdown_parity(monkeypatch, empty_plan)

    twb_file = tmp_path / "full_sample.twb"
    twb_file.write_text("<workbook/>", encoding="utf-8")
    full_audit = _sample_audit(
        file_path=str(twb_file),
        workbook_name="FullWB",
        datasources_count=2,
        worksheets_count=5,
        dashboards_count=2,
        total_columns=120,
    )
    conn = WorkbookConnectionAnalysis(
        file_path=str(twb_file),
        datasources=[
            ConnectionAnalysis(
                datasource_name="ds_sql",
                datasource_caption="SQL Source",
                connection_type=ConnectionType.CUSTOM_SQL,
                table_name="orders",
                schema_name="dbo",
                server="sql.internal",
                database="prod_db",
                custom_sql="SELECT * FROM dbo.orders",
                issues=[
                    CustomSQLIssue("select_star", "high", "Avoid SELECT *", "List columns")
                ],
            ),
            ConnectionAnalysis(
                datasource_name="ds_native",
                datasource_caption="Native Source",
                connection_type=ConnectionType.NATIVE_TABLE,
                table_name="dim_date",
                schema_name=None,
                server="pg.internal",
                database="dwh",
                custom_sql=None,
            ),
        ],
    )
    calc = WorkbookCalculations(
        file_path=str(twb_file),
        calculated_fields=[
            CalculatedField(
                name="[c_lod]",
                caption="LOD Margin",
                formula="{FIXED [Region]: SUM([Profit])}",
                datatype="real",
                calc_type=CalculationType.LOD,
                referenced_columns=["[Profit]", "[Region]"],
                complexity_score=7,
                used_by_worksheets=["Sheet B", "Sheet A"],
            ),
            *[
                CalculatedField(
                    name=f"[tc_{i}]",
                    caption=f"TC {i}",
                    formula="RUNNING_SUM(SUM([Sales]))",
                    datatype="real",
                    calc_type=CalculationType.TABLE_CALC,
                    referenced_columns=["[Sales]"],
                    complexity_score=8,
                    used_by_worksheets=["Sheet A"],
                )
                for i in range(6)
            ],
        ],
    )
    opt = OptimizationReport(
        workbook_name="FullWB",
        recommendations=[
            Recommendation(
                rec_type=RecommendationType.FIX_CUSTOM_SQL,
                priority=Priority.HIGH,
                effort=Effort.MEDIUM,
                title="Fix SQL",
                description="Use view",
            )
        ],
    )
    full_plan = _assert_plan_parity(
        monkeypatch,
        full_audit,
        conn,
        calc,
        opt,
        filters=[{"field": "Region", "table": "orders", "raw_sql": "Region = 'West'"}],
        interactions=[{"source": "Sheet A", "target": "Sheet B"}],
        dependencies=[{"artifact_path": str(twb_file), "kind": "source"}],
        evidence=[str(twb_file), {"custom": "ref", "sql": "SELECT 1", "path": "rel/a"}],
    )
    full_evidence: Any = full_plan.evidence[0]
    assert full_evidence["artifact_hash"] is not None
    assert full_plan.calculations[0]["referenced_columns"] == ["[Profit]", "[Region]"]
    assert full_plan.calculations[0]["used_by_worksheets"] == ["Sheet A", "Sheet B"]
    _assert_dict_and_markdown_parity(monkeypatch, full_plan)

    abs_sample = r"C:\secret\hidden.twb" if os.name == "nt" else "/etc/secret/hidden.twb"
    custom_plan = MigrationPlan(
        workbook_name="RedactionCheck",
        generated_at="2026-11-16 01:00",
        summary="Summary",
        effort=MigrationEffort("Medium", 12, ["r1"]),
        risks=["risk1"],
        strategy_steps=["step1"],
        coverage={"custom_sql": "SELECT 1", "table": None, "enum_val": _FakeEnum.ALPHA},
        sources=[
            {
                "server": "db.internal",
                "database": "sales",
                "schema": "dbo",
                "table": "fact",
                "raw_sql": "SELECT 1",
                "sql": "SELECT 2",
                "file_path": "rel.twb",
                "path": "rel/path",
                "artifact_path": None,
                "nested": {"note": abs_sample, "rel": "ok/relative.twb"},
            }
        ],
        evidence=[abs_sample, "relative.twb", Path("sub/file.twb"), {"b", "a"}],
        filters=[{"pair": ("x", abs_sample)}],
    )
    _assert_dict_and_markdown_parity(monkeypatch, custom_plan)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    public_dict: Any = custom_plan.to_dict(local_only=False)
    local_dict: Any = custom_plan.to_dict(local_only=True)
    assert public_dict["coverage"]["custom_sql"] == "[REDACTED]"
    assert public_dict["coverage"]["table"] is None
    assert public_dict["coverage"]["status"] == "incomplete"
    assert public_dict["coverage"]["complete"] is False
    assert public_dict["coverage"]["enum_val"] == "alpha"
    assert public_dict["sources"][0]["server"] == "[REDACTED]"
    assert public_dict["sources"][0]["artifact_path"] is None
    assert public_dict["sources"][0]["nested"]["note"] == "[REDACTED]"
    assert public_dict["sources"][0]["nested"]["rel"] == "ok/relative.twb"
    assert public_dict["evidence"][0] == "[REDACTED]"
    assert public_dict["evidence"][1] == "relative.twb"
    assert public_dict["evidence"][3] == ["a", "b"]
    assert public_dict["filters"][0]["pair"] == ["x", "[REDACTED]"]
    assert local_dict["coverage"]["custom_sql"] == "SELECT 1"
    assert local_dict["sources"][0]["server"] == "db.internal"
    assert local_dict["evidence"][0] == abs_sample
