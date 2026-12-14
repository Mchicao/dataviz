from __future__ import annotations

import hashlib
import json
from pathlib import Path

import pytest

from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_VERSION
from core.compilers.render_plan import ForecastSpec, RenderPlan, VisualSpec
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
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
from core.rust_binary import workspace_binary
from core.validation import dax_pending_corpus
from core.validation import rust_dax_pending_corpus as bridge
from core.validation.web_numeric_oracle import executable_demo_payloads

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-dax-pending-corpus")
LOGGER = "core.validation.rust_dax_pending_corpus"
G0_INVENTORY = ROOT / "output/validation/dataviz_g0_20260829/corpus/g0_corpus_inventory_20260829.json"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-pending-corpus worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _base_model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_VERSION,
        name="demo",
        entities=[
            Entity(
                name="sales",
                fields=[
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.DECIMAL),
                    Field(name="order_date", data_type=DataType.DATE),
                ],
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


def _write_case(case_dir: Path, plan: RenderPlan, model: SemanticModel) -> str:
    case_dir.mkdir(parents=True, exist_ok=True)
    payload_bytes = json.dumps(
        {"plan": plan.to_dict(), "results": {"visuals": {}}}, ensure_ascii=False
    ).encode("utf-8")
    context_bytes = json.dumps(
        {"datasets": {}, "semantic_model": model.to_dict()}, ensure_ascii=False
    ).encode("utf-8")
    (case_dir / "payload.json").write_bytes(payload_bytes)
    (case_dir / "query_context.json").write_bytes(context_bytes)
    return hashlib.sha256(payload_bytes).hexdigest()


def test_three_mode_parity_missing_invalid_and_ready_cases_with_tmdl_surrogates(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    missing_both = tmp_path / "01_missing_both"
    missing_both.mkdir()

    missing_context = tmp_path / "02_missing_context"
    missing_context.mkdir()
    (missing_context / "payload.json").write_text("{}", encoding="utf-8")

    bad_json = tmp_path / "03_bad_json"
    bad_json.mkdir()
    (bad_json / "payload.json").write_text("{bad json", encoding="utf-8")
    (bad_json / "query_context.json").write_text("{}", encoding="utf-8")

    bad_plan = tmp_path / "04_bad_plan"
    bad_plan.mkdir()
    (bad_plan / "payload.json").write_text(
        json.dumps({"plan": {"schema_version": "0.0.1"}}), encoding="utf-8"
    )
    (bad_plan / "query_context.json").write_text("{}", encoding="utf-8")

    bad_model = tmp_path / "05_bad_model"
    bad_model.mkdir()
    plan = RenderPlan(
        schema_version=RENDER_PLAN_VERSION,
        visuals=[
            VisualSpec(
                name="card_a",
                kind="card",
                data_roles={"value": "measure:total_amount"},
            ),
            VisualSpec(
                name="bar_grouped",
                kind="bar",
                data_roles={
                    "value": "measure:total_amount",
                    "category": "entity:sales.region",
                },
                query=QuerySpec(
                    from_datasource="sales",
                    select=[
                        SelectItem(
                            expression=Expression(kind="measure_ref", name="total_amount"),
                            alias="total_amount",
                        )
                    ],
                    group_by=[Expression(kind="field_ref", entity="sales", name="region")],
                    filters=[
                        Predicate(
                            op="in",
                            expression=Expression(
                                kind="field_ref", entity="", name="region"
                            ),
                            values=["North", 'South"East'],
                        ),
                        Predicate(
                            op="between",
                            expression=Expression(
                                kind="field_ref", entity="sales", name="amount"
                            ),
                            values=[10, 99.5],
                        ),
                    ],
                ),
            ),
            VisualSpec(
                name="line_forecast",
                kind="line",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(
                    from_datasource="sales",
                    group_by=[Expression(kind="field_ref", entity="", name="order_date")],
                ),
                forecast=ForecastSpec(
                    time_field="order_date",
                    value_field="total_amount",
                    period="month",
                    horizon=6,
                    ignore_last=1,
                ),
            ),
            VisualSpec(
                name="skip_unmapped_measure",
                kind="card",
                data_roles={"value": "measure:unknown_metric"},
            ),
            VisualSpec(
                name="skip_unsupported_func",
                kind="card",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(
                    from_datasource="sales",
                    filters=[
                        Predicate(
                            op="eq",
                            expression=Expression(
                                kind="func",
                                name="cast",
                                children=(
                                    Expression(kind="field_ref", entity="sales", name="amount"),
                                ),
                            ),
                            values=[1],
                        )
                    ],
                ),
            ),
        ],
    )
    (bad_model / "payload.json").write_text(
        json.dumps({"plan": plan.to_dict()}), encoding="utf-8"
    )
    (bad_model / "query_context.json").write_text(
        json.dumps({"semantic_model": {"schema_version": "0.0.1"}}), encoding="utf-8"
    )

    ready_case = tmp_path / "06_ready"
    _write_case(ready_case, plan, _base_model())

    pbip_dir = tmp_path / "pbip_ready"
    (pbip_dir / "tables").mkdir(parents=True)
    (pbip_dir / "tables" / "sales.tmdl").write_text(
        "table 'sales'\n"
        "\tcolumn __bridge_case_region = [region]\n"
        '\t\tannotation PBI_Bridge_CaseOriginal = "region"\n',
        encoding="utf-8",
    )

    case_paths = {
        "z_missing_both": missing_both,
        "y_missing_context": missing_context,
        "x_bad_json": bad_json,
        "w_bad_plan": bad_plan,
        "v_bad_model": bad_model,
        "a_ready": ready_case,
    }
    pbip_roots = {"a_ready": pbip_dir}

    monkeypatch.setenv(bridge.MODE_ENV, "python")
    py_report = dax_pending_corpus.build_pending_dax_report(case_paths, pbip_roots=pbip_roots)

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    shadow_report = dax_pending_corpus.build_pending_dax_report(case_paths, pbip_roots=pbip_roots)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_report = dax_pending_corpus.build_pending_dax_report(case_paths, pbip_roots=pbip_roots)

    assert bridge._same_report(py_report, shadow_report)
    assert bridge._same_report(py_report, rust_report)
    assert list(rust_report["demos"].keys()) == sorted(case_paths.keys())

    ready_demo = rust_report["demos"]["a_ready"]
    assert ready_demo["query_count"] == 3
    assert ready_demo["error"] is None
    assert "'sales'[__bridge_case_region]" in ready_demo["queries"][1]["dax"]
    assert "TOPN(MAX(0, COUNTROWS(__g0_all_periods) - 1)" in ready_demo["queries"][2]["dax"]

    assert (
        rust_report["demos"]["z_missing_both"]["error"]
        == "falta payload.json o query_context.json"
    )
    assert rust_report["demos"]["z_missing_both"]["payload_sha256"] is None
    assert (
        rust_report["demos"]["y_missing_context"]["error"]
        == "falta payload.json o query_context.json"
    )
    assert rust_report["demos"]["y_missing_context"]["payload_sha256"] is not None
    assert rust_report["demos"]["x_bad_json"]["error"].startswith("error generando: ")
    assert rust_report["demos"]["w_bad_plan"]["error"].startswith("error generando: ")
    assert rust_report["demos"]["v_bad_model"]["error"].startswith("error generando: ")

    invalid = bridge.pending_for_case_native("x_bad_json", bad_json)
    assert invalid.to_dict() == rust_report["demos"]["x_bad_json"]

    ambig_pbip = tmp_path / "pbip_ambig"
    ambig_pbip.mkdir()
    (ambig_pbip / "model.tmdl").write_text(
        "table sales\n"
        "\tcolumn c1\n"
        '\t\tannotation PBI_Bridge_CaseOriginal = "region"\n'
        "\tcolumn c2\n"
        '\t\tannotation PBI_Bridge_CaseOriginal = "region"\n',
        encoding="utf-8",
    )
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with pytest.raises(ValueError):
            dax_pending_corpus.build_pending_dax_report(
                {"a_ready": ready_case}, pbip_roots={"a_ready": ambig_pbip}
            )


def test_python_rust_parity_on_real_g0_corpus(monkeypatch: pytest.MonkeyPatch) -> None:
    inventory = json.loads(G0_INVENTORY.read_text(encoding="utf-8"))
    case_paths = executable_demo_payloads(inventory)
    assert len(case_paths) == 8

    monkeypatch.setenv(bridge.MODE_ENV, "python")
    py_report = dax_pending_corpus.build_pending_dax_report(case_paths)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_report = dax_pending_corpus.build_pending_dax_report(case_paths)

    assert bridge._same_report(py_report, rust_report)
    assert sum(demo["query_count"] for demo in rust_report["demos"].values()) > 0
