
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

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
from scripts.generate_dax_validation_report import build_report

PROJECT_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = PROJECT_ROOT / "scripts" / "generate_dax_validation_report.py"
PENDING_REASON = "dax execution channel pending"


def _write_inputs(tmp_path: Path, visuals: list[dict]) -> tuple[Path, Path]:
    plan_path = tmp_path / "plan.json"
    plan_path.write_text(
        json.dumps({"schema_version": RENDER_PLAN_VERSION, "visuals": visuals}),
        encoding="utf-8",
    )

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
    model_path = tmp_path / "model.json"
    model_path.write_text(model.to_json(), encoding="utf-8")
    return plan_path, model_path


def _run_script(plan_path: Path, model_path: Path, out_path: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(SCRIPT),
            "--render-plan",
            str(plan_path),
            "--semantic-ir",
            str(model_path),
            "--out",
            str(out_path),
        ],
        cwd=PROJECT_ROOT,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def test_report_flags_pending_execution_with_consistent_counts(tmp_path: Path) -> None:
    plan_path, model_path = _write_inputs(
        tmp_path,
        [
            {
                "name": "card_constant",
                "kind": "card",
                "data_roles": {"value": "measure:constant_ratio"},
            },
            {
                "name": "card_total",
                "kind": "card",
                "data_roles": {"value": "measure:total_amount"},
            },
        ],
    )
    out_path = tmp_path / "reports" / "report.json"

    result = _run_script(plan_path, model_path, out_path)

    assert result.returncode == 0, result.stderr
    report = json.loads(out_path.read_text(encoding="utf-8"))
    assert set(report) == {
        "generated_at",
        "oracles",
        "queries",
        "comparisons",
        "pending_execution",
    }
    assert report["pending_execution"] is True
    assert report["oracles"] == 2
    assert report["queries"] == 2
    assert [entry["visual_id"] for entry in report["comparisons"]] == [
        "card_constant",
        "card_total",
    ]
    assert all(entry["status"] == "not_evaluable" for entry in report["comparisons"])
    assert all(entry["reason"] == PENDING_REASON for entry in report["comparisons"])
    assert len(report["comparisons"]) == report["oracles"]


def test_dimensional_visuals_produce_empty_corpus(tmp_path: Path) -> None:
    plan_path, model_path = _write_inputs(
        tmp_path,
        [
            {
                "name": "table_sales",
                "kind": "table",
                "data_roles": {"rows": "entity:sales.region"},
            },
        ],
    )
    report = build_report(plan_path, model_path)
    assert report["oracles"] == 0
    assert report["queries"] == 0
    assert report["comparisons"] == []
    assert report["pending_execution"] is True
