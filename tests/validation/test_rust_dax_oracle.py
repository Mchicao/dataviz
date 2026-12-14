from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_VERSION
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION as MODEL_VERSION,
)
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)
from core.rust_binary import workspace_binary
from core.validation import dax_oracle
from core.validation import rust_dax_oracle as bridge

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-dax-oracle")
LOGGER = "core.validation.rust_dax_oracle"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-oracle worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _write_inputs(
    tmp_path: Path,
    visuals: list[VisualSpec],
    metrics: list[Metric],
) -> tuple[Path, Path, RenderPlan, SemanticModel]:
    plan = RenderPlan(schema_version=RENDER_PLAN_VERSION, visuals=visuals)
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
        parameters=[Parameter(name="p1", data_type=DataType.DECIMAL, default_value=1.0)],
        metrics=metrics,
    )
    plan_path = tmp_path / "plan.json"
    model_path = tmp_path / "model.json"
    plan_path.write_text(json.dumps(plan.to_dict()), encoding="utf-8")
    model_path.write_text(model.to_json(), encoding="utf-8")
    return plan_path, model_path, plan, model


def _assert_all_modes_parity(
    monkeypatch: pytest.MonkeyPatch,
    plan_path: Path,
    model_path: Path,
    plan: RenderPlan,
    model: SemanticModel,
) -> list[dax_oracle.VisualOracle]:
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    py_out = dax_oracle.extract_visual_oracles(plan_path, model_path)
    obj_out = bridge.extract_visual_oracles_from_objects_native(plan, model)
    assert obj_out == py_out

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_out = dax_oracle.extract_visual_oracles(plan_path, model_path)
    assert rust_out == py_out

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    shadow_out = dax_oracle.extract_visual_oracles(plan_path, model_path)
    assert shadow_out == py_out

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return py_out


def test_parity_constant_folding_errors_and_visual_order(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    metrics = [
        Metric(name="m_int", expression=Expression(kind="literal", value=42)),
        Metric(
            name="m_unary_neg",
            expression=Expression(
                kind="unary",
                op="neg",
                children=(Expression(kind="literal", value=3.5),),
            ),
        ),
        Metric(
            name="m_unary_not",
            expression=Expression(
                kind="unary",
                op="not",
                children=(Expression(kind="literal", value=1),),
            ),
        ),
        Metric(
            name="m_unary_non_num_child",
            expression=Expression(
                kind="unary",
                op="not",
                children=(Expression(kind="literal", value="abc"),),
            ),
        ),
        Metric(
            name="m_arith",
            expression=Expression(
                kind="binary",
                op="div",
                children=(
                    Expression(
                        kind="binary",
                        op="mul",
                        children=(
                            Expression(
                                kind="binary",
                                op="add",
                                children=(
                                    Expression(kind="literal", value=10),
                                    Expression(kind="literal", value=5),
                                ),
                            ),
                            Expression(
                                kind="binary",
                                op="sub",
                                children=(
                                    Expression(kind="literal", value=8),
                                    Expression(kind="literal", value=2),
                                ),
                            ),
                        ),
                    ),
                    Expression(kind="literal", value=3),
                ),
            ),
        ),
        Metric(
            name="m_binary_non_arith",
            expression=Expression(
                kind="binary",
                op="eq",
                children=(
                    Expression(kind="literal", value=1),
                    Expression(kind="literal", value=2),
                ),
            ),
        ),
        Metric(
            name="m_div_zero",
            expression=Expression(
                kind="binary",
                op="div",
                children=(
                    Expression(kind="literal", value=10),
                    Expression(kind="literal", value=0.0),
                ),
            ),
        ),
        Metric(name="m_bool_true", expression=Expression(kind="literal", value=True)),
        Metric(name="m_bool_false", expression=Expression(kind="literal", value=False)),
        Metric(name="m_null", expression=Expression(kind="literal", value=None)),
        Metric(name="m_str_quote", expression=Expression(kind="literal", value="a'b")),
        Metric(
            name="m_field",
            expression=Expression(kind="field_ref", entity="sales", name="amount"),
        ),
        Metric(
            name="m_agg",
            expression=Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", entity="sales", name="amount"),),
            ),
        ),
        Metric(name="m_mref", expression=Expression(kind="measure_ref", name="m_int")),
        Metric(name="m_pref", expression=Expression(kind="parameter_ref", name="p1")),
        Metric(
            name="m_other_kind",
            expression=Expression(
                kind="func",
                name="today",
                children=(),
            ),
        ),
    ]
    visuals = [
        VisualSpec(name="v_skip", kind="table", data_roles={"rows": "entity:sales.region"}),
        VisualSpec(name="v_int", kind="card", data_roles={"value": "measure:m_int"}),
        VisualSpec(name="v_neg", kind="card", data_roles={"value": "measure:m_unary_neg"}),
        VisualSpec(name="v_not", kind="card", data_roles={"value": "measure:m_unary_not"}),
        VisualSpec(
            name="v_not_str",
            kind="card",
            data_roles={"value": "measure:m_unary_non_num_child"},
        ),
        VisualSpec(name="v_arith", kind="card", data_roles={"value": "measure:m_arith"}),
        VisualSpec(
            name="v_bin_eq", kind="card", data_roles={"value": "measure:m_binary_non_arith"}
        ),
        VisualSpec(name="v_div0", kind="card", data_roles={"value": "measure:m_div_zero"}),
        VisualSpec(name="v_bool_t", kind="card", data_roles={"value": "measure:m_bool_true"}),
        VisualSpec(name="v_bool_f", kind="card", data_roles={"value": "measure:m_bool_false"}),
        VisualSpec(name="v_null", kind="card", data_roles={"value": "measure:m_null"}),
        VisualSpec(name="v_str", kind="card", data_roles={"value": "measure:m_str_quote"}),
        VisualSpec(name="v_field", kind="card", data_roles={"value": "measure:m_field"}),
        VisualSpec(name="v_agg", kind="card", data_roles={"value": "measure:m_agg"}),
        VisualSpec(name="v_mref", kind="card", data_roles={"value": "measure:m_mref"}),
        VisualSpec(name="v_pref", kind="card", data_roles={"value": "measure:m_pref"}),
        VisualSpec(name="v_func", kind="card", data_roles={"value": "measure:m_other_kind"}),
        VisualSpec(name="v_missing", kind="card", data_roles={"value": "measure:unknown_m"}),
    ]
    plan_path, model_path, plan, model = _write_inputs(tmp_path, visuals, metrics)
    out = _assert_all_modes_parity(monkeypatch, plan_path, model_path, plan, model)

    assert [o.visual_id for o in out] == [v.name for v in visuals[1:]]
    by_id = {o.visual_id: o for o in out}
    assert by_id["v_int"].expected_value == 42.0
    assert by_id["v_neg"].expected_value == -3.5
    assert by_id["v_arith"].expected_value == 30.0
    assert by_id["v_div0"].reason == "división por cero en expresión constante"
    assert by_id["v_bool_t"].reason == "constante no numérica: True"
    assert by_id["v_bool_f"].reason == "constante no numérica: False"
    assert by_id["v_null"].reason == "constante no numérica: None"
    assert by_id["v_str"].reason == "constante no numérica: \"a'b\""
    assert by_id["v_not"].reason == "operador unario no aritmético: 'not'"
    assert by_id["v_not_str"].reason == "constante no numérica: 'abc'"
    assert by_id["v_bin_eq"].reason == "operador binario no aritmético: 'eq'"
    assert by_id["v_missing"].reason == "medida no declarada en la IR semántica"
