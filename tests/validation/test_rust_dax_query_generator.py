from __future__ import annotations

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
from core.validation import dax_query_generator
from core.validation import rust_dax_query_generator as bridge

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-dax-query-generator")
LOGGER = "core.validation.rust_dax_query_generator"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-query-generator worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _base_model(*metric_names: str) -> SemanticModel:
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
                name=name,
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", entity="sales", name="amount"),),
                ),
            )
            for name in metric_names
        ],
    )


def _assert_parity(
    monkeypatch: pytest.MonkeyPatch,
    plan: RenderPlan,
    model: SemanticModel,
    *,
    case_surrogates: dict[tuple[str, str], str] | None = None,
) -> list[dax_query_generator.VisualDaxQuery]:
    expected = dax_query_generator._generate_dax_queries_from_objects_python(
        plan, model, case_surrogates=case_surrogates
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = dax_query_generator.generate_dax_queries_from_objects(
        plan, model, case_surrogates=case_surrogates
    )
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_parity_scalars_predicates_and_expressions(monkeypatch: pytest.MonkeyPatch) -> None:
    big_int = 10**50 + 7
    scalar_filters = [
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="", name="flag"),
            values=[True],
        ),
        Predicate(
            op="ne",
            expression=Expression(kind="field_ref", entity="O'Brien", name="flag2"),
            values=[False],
        ),
        Predicate(
            op="gt",
            expression=Expression(kind="field_ref", entity="sales", name="big"),
            values=[big_int],
        ),
        Predicate(
            op="gte",
            expression=Expression(kind="field_ref", entity="sales", name="neg"),
            values=[-42],
        ),
        Predicate(
            op="lt",
            expression=Expression(kind="field_ref", entity="sales", name="zero"),
            values=[0.0],
        ),
        Predicate(
            op="lte",
            expression=Expression(kind="field_ref", entity="sales", name="neg_zero"),
            values=[-0.0],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="sci_hi"),
            values=[1e16],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="sci_lo"),
            values=[1e-5],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="plain_hi"),
            values=[1e15],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="plain_lo"),
            values=[0.0001],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="dec"),
            values=[12.345],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="nan_v"),
            values=[float("nan")],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="inf_v"),
            values=[float("inf")],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="ninf_v"),
            values=[float("-inf")],
        ),
        Predicate(
            op="eq",
            expression=Expression(kind="field_ref", entity="sales", name="empty"),
            values=[None],
        ),
        Predicate(
            op="in",
            expression=Expression(kind="field_ref", entity="sales", name="region"),
            values=['a"b', "café"],
        ),
        Predicate(
            op="not_in",
            expression=Expression(kind="field_ref", entity="sales", name="region"),
            values=["south", "north"],
        ),
        Predicate(
            op="between",
            expression=Expression(kind="field_ref", entity="sales", name="amount"),
            values=[10, 99.5],
        ),
        Predicate(
            op="is_null",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=[],
        ),
        Predicate(
            op="is_not_null",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=[],
        ),
        Predicate(
            op="contains",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=["promo"],
        ),
        Predicate(
            op="not_contains",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=["spam"],
        ),
        Predicate(
            op="starts_with",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=["pre"],
        ),
        Predicate(
            op="ends_with",
            expression=Expression(kind="field_ref", entity="sales", name="notes"),
            values=["suf"],
        ),
        Predicate(
            op="eq",
            expression=Expression(
                kind="conditional",
                children=(
                    Expression(
                        kind="binary",
                        op="and",
                        children=(
                            Expression(
                                kind="binary",
                                op="gt",
                                children=(
                                    Expression(
                                        kind="func",
                                        name="abs",
                                        children=(
                                            Expression(
                                                kind="unary",
                                                op="neg",
                                                children=(
                                                    Expression(
                                                        kind="field_ref",
                                                        entity="sales",
                                                        name="amount",
                                                    ),
                                                ),
                                            ),
                                        ),
                                    ),
                                    Expression(kind="parameter_ref", name="threshold"),
                                ),
                            ),
                            Expression(
                                kind="unary",
                                op="not",
                                children=(
                                    Expression(
                                        kind="func",
                                        name="is_blank",
                                        children=(
                                            Expression(kind="measure_ref", name="total_amount"),
                                        ),
                                    ),
                                ),
                            ),
                        ),
                    ),
                    Expression(
                        kind="modify",
                        children=(
                            Expression(
                                kind="agg",
                                name="count_distinct",
                                children=(
                                    Expression(kind="field_ref", entity="sales", name="region"),
                                    Expression(
                                        kind="binary",
                                        op="eq",
                                        children=(
                                            Expression(
                                                kind="func",
                                                name="lower",
                                                children=(
                                                    Expression(
                                                        kind="field_ref",
                                                        entity="sales",
                                                        name="region",
                                                    ),
                                                ),
                                            ),
                                            Expression(kind="literal", value="west"),
                                        ),
                                    ),
                                ),
                            ),
                            Expression(
                                kind="binary",
                                op="ne",
                                children=(
                                    Expression(kind="field_ref", entity="sales", name="region"),
                                    Expression(kind="literal", value="east"),
                                ),
                            ),
                        ),
                    ),
                    Expression(
                        kind="agg",
                        name="sum",
                        children=(Expression(kind="field_ref", entity="sales", name="amount"),),
                    ),
                ),
            ),
            values=[1],
        ),
    ]
    plan = RenderPlan(
        schema_version=RENDER_PLAN_VERSION,
        visuals=[
            VisualSpec(
                name="complex_card",
                kind="card",
                data_roles={"value": "measure:missing_measure"},
                query=QuerySpec(
                    from_datasource="O'Brien",
                    select=[
                        SelectItem(
                            expression=Expression(kind="measure_ref", name="total_amount"),
                            alias="total_amount",
                        )
                    ],
                    filters=scalar_filters,
                ),
            )
        ],
    )
    model = _base_model("total_amount")
    result = _assert_parity(monkeypatch, plan, model)
    assert len(result) == 1
    assert "'O''Brien'[flag] = TRUE()" in result[0].dax
    assert str(big_int) in result[0].dax


def test_parity_all_scalar_funcs_aggs_and_binary_ops(monkeypatch: pytest.MonkeyPatch) -> None:
    binary_ops = [
        "add",
        "sub",
        "mul",
        "div",
        "concat",
        "eq",
        "ne",
        "lt",
        "le",
        "gt",
        "ge",
        "and",
        "or",
    ]
    func_names = [
        "abs",
        "round",
        "floor",
        "ceil",
        "coalesce",
        "is_blank",
        "lower",
        "upper",
        "substring",
        "length",
        "trim",
        "year",
        "month",
        "day",
        "quarter",
        "date_add",
        "date_diff",
        "today",
        "now",
        "contains",
        "to_string",
    ]
    agg_names = ["sum", "avg", "count", "count_distinct", "min", "max", "median"]

    filters: list[Predicate] = []
    for op in binary_ops:
        filters.append(
            Predicate(
                op="eq",
                expression=Expression(
                    kind="binary",
                    op=op,
                    children=(
                        Expression(kind="field_ref", entity="sales", name="a"),
                        Expression(kind="field_ref", entity="sales", name="b"),
                    ),
                ),
                values=[1],
            )
        )
    for fn in func_names:
        filters.append(
            Predicate(
                op="eq",
                expression=Expression(
                    kind="func",
                    name=fn,
                    children=(Expression(kind="field_ref", entity="sales", name="a"),),
                ),
                values=[1],
            )
        )
    for ag in agg_names:
        filters.append(
            Predicate(
                op="eq",
                expression=Expression(
                    kind="agg",
                    name=ag,
                    children=(Expression(kind="field_ref", entity="sales", name="a"),),
                ),
                values=[1],
            )
        )
    plan = RenderPlan(
        schema_version=RENDER_PLAN_VERSION,
        visuals=[
            VisualSpec(
                name="all_ops",
                kind="card",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(from_datasource="sales", filters=filters),
            )
        ],
    )
    model = _base_model("total_amount")
    result = _assert_parity(monkeypatch, plan, model)
    assert len(result) == 1


def test_parity_forecast_periods_grouping_and_skips(monkeypatch: pytest.MonkeyPatch) -> None:
    invalid_period_forecast = ForecastSpec(
        time_field="order_date",
        value_field="total_amount",
        period="month",
        horizon=6,
        ignore_last=0,
    )
    object.__setattr__(invalid_period_forecast, "period", "hour")

    bad_between_pred = Predicate(
        op="between",
        expression=Expression(kind="field_ref", entity="sales", name="amount"),
        values=[1, 2],
    )
    object.__setattr__(bad_between_pred, "values", [1])

    visuals = [
        VisualSpec(
            name=f"forecast_{period}_{ignore}",
            kind="line",
            data_roles={
                "value": "measure:total_amount",
                "category": "entity:sales.order_date",
            },
            query=QuerySpec(
                from_datasource="sales",
                group_by=[Expression(kind="field_ref", entity="", name="order_date")],
                filters=(
                    [
                        Predicate(
                            op="eq",
                            expression=Expression(kind="field_ref", entity="sales", name="region"),
                            values=["west"],
                        )
                    ]
                    if ignore > 0
                    else []
                ),
            ),
            forecast=ForecastSpec(
                time_field="order_date",
                value_field="total_amount",
                period=period,
                horizon=6,
                ignore_last=ignore,
            ),
        )
        for period, ignore in [
            ("day", 0),
            ("week", 2),
            ("month", 1),
            ("quarter", 0),
            ("year", 3),
        ]
    ]
    visuals.extend(
        [
            VisualSpec(
                name="dedup_and_surrogates",
                kind="bar",
                data_roles={
                    "value": "measure:total_amount",
                    "category": "entity:sales.region",
                    "legend": "entity:sales.region",
                    "detail": "entity:other.city",
                    "extra": "parameter:p1",
                },
                query=QuerySpec(
                    from_datasource="sales",
                    group_by=[
                        Expression(kind="field_ref", entity="", name="region"),
                        Expression(kind="literal", value=1),
                    ],
                ),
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
            VisualSpec(
                name="skip_unsupported_kind",
                kind="card",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(
                    from_datasource="sales",
                    filters=[
                        Predicate(
                            op="eq",
                            expression=Expression(
                                kind="opaque", name="dax", value="[total_amount]"
                            ),
                            values=[1],
                        )
                    ],
                ),
            ),
            VisualSpec(
                name="skip_unsupported_pred_op",
                kind="card",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(
                    from_datasource="sales",
                    filters=[
                        Predicate(
                            op="not_starts_with",
                            expression=Expression(kind="field_ref", entity="sales", name="region"),
                            values=["x"],
                        )
                    ],
                ),
            ),
            VisualSpec(
                name="skip_invalid_forecast_period",
                kind="line",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(
                    from_datasource="sales",
                    group_by=[Expression(kind="field_ref", entity="sales", name="order_date")],
                ),
                forecast=invalid_period_forecast,
            ),
            VisualSpec(
                name="skip_bad_between",
                kind="card",
                data_roles={"value": "measure:total_amount"},
                query=QuerySpec(from_datasource="sales", filters=[bad_between_pred]),
            ),
        ]
    )
    plan = RenderPlan(schema_version=RENDER_PLAN_VERSION, visuals=visuals)
    model = _base_model("total_amount")
    result = _assert_parity(
        monkeypatch,
        plan,
        model,
        case_surrogates={
            ("sales", "region"): "__surr_region",
            ("other", "city"): "__surr_city",
        },
    )
    assert [q.visual_id for q in result] == [
        "forecast_day_0",
        "forecast_week_2",
        "forecast_month_1",
        "forecast_quarter_0",
        "forecast_year_3",
        "dedup_and_surrogates",
    ]


def test_file_entrypoint_parity_and_shadow(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    plan = RenderPlan(
        schema_version=RENDER_PLAN_VERSION,
        visuals=[
            VisualSpec(
                name="sales_by_region",
                kind="bar",
                data_roles={
                    "value": "measure:total_amount",
                    "category": "entity:sales.region",
                },
                query=QuerySpec(
                    from_datasource="sales",
                    group_by=[Expression(kind="field_ref", entity="sales", name="region")],
                ),
            )
        ],
    )
    model = _base_model("total_amount")
    plan_path = tmp_path / "plan.json"
    model_path = tmp_path / "model.json"
    plan_path.write_text(json.dumps(plan.to_dict()), encoding="utf-8")
    model_path.write_text(model.to_json(), encoding="utf-8")

    py_out = dax_query_generator.generate_dax_queries(plan_path, model_path)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_out = dax_query_generator.generate_dax_queries(plan_path, model_path)
    assert rust_out == py_out

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    shadow_out = dax_query_generator.generate_dax_queries(plan_path, model_path)
    assert shadow_out == py_out
