
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest

from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_VERSION
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION as MODEL_VERSION,
)
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)
from scripts import run_dax_numeric_validation

_SCRIPT = Path("scripts/run_dax_numeric_validation.py")


def _write_render_plan(path: Path, visuals: list[dict]) -> Path:
    payload = {"schema_version": RENDER_PLAN_VERSION, "visuals": visuals}
    path.write_text(json.dumps(payload), encoding="utf-8")
    return path


def _write_semantic_model(path: Path) -> Path:
    model = SemanticModel(
        schema_version=MODEL_VERSION,
        name="demo",
        entities=[
            Entity(
                name="sales",
                fields=[
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.DECIMAL),
                ],
            )
        ],
        metrics=[
            Metric(name="constant_ratio", expression=Expression(kind="literal", value=42)),
            Metric(
                name="total_amount",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", entity="sales", name="amount"),),
                ),
            ),
        ],
    )
    path.write_text(model.to_json(), encoding="utf-8")
    return path


def _write_trace(path: Path, rows: list[dict | str]) -> Path:
    lines = [row if isinstance(row, str) else json.dumps(row) for row in rows]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return path


def _run_cli(trace: Path, report: Path, plan: Path | None = None, ir: Path | None = None) -> dict:
    cmd = ["--trace", str(trace), "--report", str(report)]
    if plan is not None and ir is not None:
        cmd += ["--render-plan", str(plan), "--semantic-ir", str(ir)]
    assert run_dax_numeric_validation.main(cmd) == 0
    return json.loads(report.read_text(encoding="utf-8"))


def _row(visual_id: str, measure: str, **overrides: object) -> dict:
    row: dict = {
        "visual_id": visual_id,
        "measure": measure,
        "query": f"EVALUATE ROW(\"value\", [{measure}])",
        "status": "executed",
        "value": 42.0,
        "cause": None,
    }
    row.update(overrides)
    return row


def _fixtures(tmp_path: Path) -> tuple[Path, Path]:
    plan = _write_render_plan(
        tmp_path / "plan.json",
        [
            {"name": "card_match", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
            {"name": "card_mismatch", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
            {"name": "card_error", "kind": "card", "data_roles": {"value": "measure:total_amount"}},
            {"name": "card_skipped", "kind": "card", "data_roles": {"value": "measure:total_amount"}},
            {"name": "card_missing", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
        ],
    )
    ir = _write_semantic_model(tmp_path / "model.json")
    return plan, ir


def test_match_mismatch_error_skipped_invalid_and_missing_row(tmp_path: Path) -> None:
    plan, ir = _fixtures(tmp_path)
    trace = _write_trace(
        tmp_path / "trace.jsonl",
        [
            _row("card_match", "constant_ratio"),
            _row("card_mismatch", "constant_ratio", value=99.0),
            _row("card_error", "total_amount", status="error", value=None, cause="timeout PBID"),
            _row("card_skipped", "total_amount", status="skipped", value=None, cause="sin canal"),
            "{no es json",
            _row("card_badstatus", "constant_ratio", status="weird"),
            _row("card_no_value", "constant_ratio", value=None),
        ],
    )
    report = _run_cli(trace, tmp_path / "report.json", plan, ir)

    assert report["pending_execution"] is False
    assert "T" in report["generated_at"]
    counts = report["counts"]
    assert counts["match"] == 1
    assert counts["mismatch"] == 1
    assert counts["not_evaluable"] == 3
    assert counts["input_errors"] == 3

    by_id = {c["visual_id"]: c for c in report["comparisons"]}
    assert by_id["card_match"]["status"] == "match"
    assert by_id["card_mismatch"]["status"] == "mismatch"
    assert "expected=42.0" in by_id["card_mismatch"]["detail"]
    assert by_id["card_error"]["status"] == "not_evaluable"
    assert by_id["card_error"]["reason"] == "timeout PBID"
    assert by_id["card_skipped"]["reason"] == "sin canal"
    assert by_id["card_missing"]["status"] == "not_evaluable"
    assert by_id["card_missing"]["reason"] == "missing trace row"
    assert "card_badstatus" not in by_id
    assert "card_no_value" not in by_id


def test_trace_without_oracles_reports_rows_as_not_evaluable(tmp_path: Path) -> None:
    trace = _write_trace(tmp_path / "trace.jsonl", [_row("card_match", "constant_ratio")])
    report = _run_cli(trace, tmp_path / "report.json")

    assert report["counts"] == {"match": 0, "mismatch": 0, "not_evaluable": 1, "input_errors": 0}
    entry = report["comparisons"][0]
    assert entry["visual_id"] == "card_match"
    assert entry["status"] == "not_evaluable"
    assert "oráculo" in entry["reason"]


def test_trace_with_plan_without_value_roles_reports_attempts_as_not_evaluable(
    tmp_path: Path,
) -> None:
    plan = _write_render_plan(
        tmp_path / "plan.json",
        [{"name": "bar_a", "kind": "bar", "data_roles": {"x_axis": "measure:total_amount"}}],
    )
    ir = _write_semantic_model(tmp_path / "model.json")
    trace = _write_trace(
        tmp_path / "trace.jsonl",
        [_row("bar_a", "total_amount", status="error", value=None, cause="BLANK")],
    )

    report = _run_cli(trace, tmp_path / "report.json", plan, ir)

    assert report["counts"] == {"match": 0, "mismatch": 0, "not_evaluable": 1, "input_errors": 0}
    assert report["comparisons"] == [
        {
            "visual_id": "bar_a",
            "measure": "total_amount",
            "status": "not_evaluable",
            "detail": "missing expected_value",
            "reason": "BLANK",
        }
    ]


def test_partial_oracle_args_rejected(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    trace = _write_trace(tmp_path / "trace.jsonl", [_row("v", "m")])
    for extra in (["--render-plan", "plan.json"], ["--semantic-ir", "model.json"]):
        cmd = ["--trace", str(trace), "--report", str(tmp_path / "r.json"), *extra]
        with pytest.raises(SystemExit) as error:
            run_dax_numeric_validation.main(cmd)
        assert error.value.code == 2
        assert "--render-plan y --semantic-ir" in capsys.readouterr().err


def test_ambiguous_measures_not_silently_overwritten(tmp_path: Path) -> None:
    plan = _write_render_plan(
        tmp_path / "plan.json",
        [{"name": "card_a", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}],
    )
    ir = _write_semantic_model(tmp_path / "model.json")
    trace = _write_trace(
        tmp_path / "trace.jsonl",
        [
            _row("card_a", "constant_ratio", value=42.0),
            _row("card_a", "total_amount", value=7.0),
        ],
    )
    report = _run_cli(trace, tmp_path / "report.json", plan, ir)

    entry = report["comparisons"][0]
    assert entry["status"] == "not_evaluable"
    assert "ambiguous" in entry["reason"]


def test_duplicate_same_measure_is_input_error(tmp_path: Path) -> None:
    plan, ir = _fixtures(tmp_path)
    trace = _write_trace(
        tmp_path / "trace.jsonl",
        [_row("card_match", "constant_ratio", value=42.0), _row("card_match", "constant_ratio", value=99.0)],
    )

    report = _run_cli(trace, tmp_path / "report.json", plan, ir)

    assert report["counts"]["input_errors"] == 1
    assert report["comparisons"][0]["status"] == "not_evaluable"
    assert "duplicate" in report["comparisons"][0]["reason"]


def test_trace_visual_without_oracle_is_preserved(tmp_path: Path) -> None:
    plan = _write_render_plan(
        tmp_path / "plan.json",
        [{"name": "card_a", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}],
    )
    ir = _write_semantic_model(tmp_path / "model.json")
    trace = _write_trace(
        tmp_path / "trace.jsonl",
        [_row("card_a", "constant_ratio"), _row("card_trace_only", "total_amount", value=7.0)],
    )

    report = _run_cli(trace, tmp_path / "report.json", plan, ir)

    by_id = {entry["visual_id"]: entry for entry in report["comparisons"]}
    assert by_id["card_trace_only"]["status"] == "not_evaluable"
    assert "oráculo" in by_id["card_trace_only"]["reason"]


def test_measure_mismatch_never_compares_against_wrong_oracle(tmp_path: Path) -> None:
    plan = _write_render_plan(
        tmp_path / "plan.json",
        [{"name": "card_a", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}],
    )
    ir = _write_semantic_model(tmp_path / "model.json")
    trace_path = _write_trace(
        tmp_path / "trace.jsonl", [_row("card_a", "total_amount", value=42.0)]
    )

    report = _run_cli(trace_path, tmp_path / "report.json", plan, ir)

    entry = report["comparisons"][0]
    assert entry["status"] == "not_evaluable"
    assert entry["detail"] == "measure mismatch"


def test_g0_flow_generates_pending_dax_and_web_oracle(tmp_path: Path) -> None:
    from core.validation.dax_pending_corpus import (
        PENDING_OPERATOR_CAUSE,
        PENDING_OPERATOR_STATUS,
    )

    plan = {
        "schema_version": RENDER_PLAN_VERSION,
        "visuals": [
            {
                "name": "card_a",
                "page": "p1",
                "kind": "card",
                "data_roles": {"value": "measure:total_amount"},
                "forecast": None,
                "geometry": {"x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0, "z_index": 0},
                "liveness_policy": "requires_marks",
                "title": "card_a",
                "query": {
                    "from_datasource": "sales",
                    "filters": [],
                    "group_by": [],
                    "select": [
                        {
                            "alias": "total_amount",
                            "expression": {
                                "kind": "measure_ref",
                                "name": "total_amount",
                                "children": [],
                                "entity": "",
                                "op": "",
                                "value": None,
                                "data_type": "unknown",
                                "distinct": False,
                            },
                        }
                    ],
                    "sort_by": [],
                    "limit": None,
                },
            }
        ],
    }
    model = SemanticModel(
        schema_version=MODEL_VERSION,
        name="demo",
        entities=[
            Entity(
                name="sales",
                fields=[Field(name="amount", data_type=DataType.DECIMAL)],
            )
        ],
        metrics=[
            Metric(
                name="total_amount",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", entity="sales", name="amount"),),
                ),
            )
        ],
    )
    context = {
        "datasets": {"sales": {"rows": [{"amount": 10.0}, {"amount": 15.0}]}},
        "semantic_model": json.loads(model.to_json()),
    }
    case_dir = tmp_path / "demo-fake"
    case_dir.mkdir()
    (case_dir / "payload.json").write_text(json.dumps({"plan": plan, "results": {"visuals": {}}}), encoding="utf-8")
    (case_dir / "query_context.json").write_text(json.dumps(context), encoding="utf-8")

    inventory = tmp_path / "inventory.json"
    inventory.write_text(
        json.dumps(
            {
                "package": "G0-CORPUS",
                "denominator": {"totals": {"demos": 1, "visuals_unique": 1}},
                "artifacts": [
                    {
                        "case_id": "demo-fake",
                        "type": "web_payload",
                        "executable": True,
                        "path": str(case_dir / "payload.json"),
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    web_report_path = tmp_path / "web_oracle.json"
    dax_report_path = tmp_path / "dax_pending.json"
    cmd = [
        sys.executable,
        str(_SCRIPT),
        "--g0-inventory",
        str(inventory),
        "--web-oracle-report",
        str(web_report_path),
        "--dax-pending-report",
        str(dax_report_path),
    ]
    subprocess.run(cmd, check=True, capture_output=True, text=True)

    web = json.loads(web_report_path.read_text(encoding="utf-8"))
    assert web["totals"]["visuals"] == 1
    assert web["totals"]["checked_values"] > 0 or web["totals"]["not_evaluable"] == 1
    assert web["dax_side"]["operator_status"] == PENDING_OPERATOR_STATUS

    dax = json.loads(dax_report_path.read_text(encoding="utf-8"))
    demo = dax["demos"]["demo-fake"]
    assert dax["operator_status"] == PENDING_OPERATOR_STATUS
    assert demo["status"] == PENDING_OPERATOR_STATUS
    assert demo["cause"] == PENDING_OPERATOR_CAUSE
    assert len(demo["queries"]) == 1
    assert demo["queries"][0]["dax"].startswith("EVALUATE")
