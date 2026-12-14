from __future__ import annotations

import copy
import json
import subprocess
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path

import pytest

from core.compilers import rust_render_plan as bridge
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Filter,
    Metric,
    Parameter,
    SemanticModel,
)
from core.rust_binary import workspace_binary
from tests.compilers.test_render_plan_snapshot import _interaction

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-render-plan")


def _forbidden(*args, **kwargs):
    raise AssertionError("The full Python compiler must not run in native tests")


@pytest.fixture
def native(monkeypatch):
    assert BINARY.is_file(), "Build the locked offline render-plan worker first"
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    for method in ("_compile_python", "_compile_from_semantic", "_compile_from_snapshot"):
        monkeypatch.setattr(DataVIZRenderPlanCompiler, method, _forbidden)
    return DataVIZRenderPlanCompiler(origin="tableau")


def _field(name="amount", entity="sales"):
    return Expression(kind="field_ref", name=name, entity=entity)


def _model():
    return SemanticModel(
        MODEL_SCHEMA_VERSION,
        "synthetic",
        entities=[Entity("sales", [Field("region"), Field("amount", DataType.INTEGER)])],
        metrics=[
            Metric(
                "total", Expression(kind="agg", name="sum", children=(_field(),)), entity="sales"
            )
        ],
        parameters=[Parameter("choice", DataType.STRING)],
    )


def _visual(name="chart", bindings=None, **kwargs):
    return VisualPresentation(
        visual_id=name,
        intent=VisualIntentKind.BAR,
        bindings=bindings
        if bindings is not None
        else (
            DataBinding("x", "region", FieldRole.X_AXIS),
            DataBinding("y", "total", FieldRole.Y_AXIS),
        ),
        **kwargs,
    )


def _presentation(*visuals, page_id="summary", name="Summary"):
    return PresentationIR(
        doc_id="synthetic",
        pages=(PagePresentation(page_id, name, visuals=visuals or (_visual(),)),),
    )


def _compile(native, model=None, presentation=None, interaction=None):
    return native.compile(model or _model(), presentation or _presentation(), interaction).body


def test_semantic_cards_entities_hidden_and_envelope(native):
    model = _model()
    model.metrics.extend(
        [
            Metric("hidden", Expression(kind="literal", value=1), hidden=True),
            Metric("visible", Expression(kind="literal", value=2), format_string="0.00%"),
        ]
    )
    model.entities.extend(
        [Entity("hidden", [], hidden=True), Entity("empty", [Field("secret", hidden=True)])]
    )
    envelope = native.compile(model)
    assert (
        envelope.destination,
        envelope.origin,
        envelope.source_model,
        envelope.source_schema_version,
    ) == (
        "dataviz_render",
        "tableau",
        "synthetic",
        MODEL_SCHEMA_VERSION,
    )
    assert [v["name"] for v in envelope.body["visuals"]] == [
        "card_total",
        "card_visible",
        "table_sales",
        "table_empty",
    ]
    assert envelope.body["visuals"][1]["format_string"] == "0.00%"
    assert envelope.body["visuals"][2]["data_roles"] == {
        "region": "entity:sales.region",
        "amount": "entity:sales.amount",
    }
    assert envelope.body["visuals"][3]["data_roles"] == {}
    assert envelope.body["interactions"] == []
    assert "metadata" not in envelope.body


def test_snapshot_query_grouping_sort_limit_role_aliases_and_dedup(native):
    bindings = (
        DataBinding("region", "region", FieldRole.X_AXIS, sort_order="desc"),
        DataBinding("raw", "sales.amount", FieldRole.VALUE),
        DataBinding("sum", "sales.amount", FieldRole.VALUE, aggregation="sum", sort_order="asc"),
        DataBinding("avg", "sales.amount", FieldRole.VALUE, aggregation="avg"),
        DataBinding("duplicate", "sales.amount", FieldRole.VALUE, aggregation="avg"),
        DataBinding("parameter", "choice", FieldRole.FILTER_TARGET),
    )
    plan = _compile(
        native,
        presentation=_presentation(_visual(bindings=bindings, properties={"query_limit": 7})),
    )
    visual = plan["visuals"][0]
    assert list(visual["data_roles"].items()) == [
        ("x_axis", "field:region"),
        ("value", "field:sales.amount"),
        ("value_2", "field:sales.amount__sum"),
        ("value_3", "field:sales.amount__avg"),
        ("filter_target", "parameter:choice"),
    ]
    query = visual["query"]
    assert query["from_datasource"] == "sales"
    assert [item["alias"] for item in query["select"]] == [
        "region",
        "sales.amount",
        "sales.amount__sum",
        "sales.amount__avg",
    ]
    assert [item["name"] for item in query["group_by"]] == ["region", "amount"]
    assert [item["direction"] for item in query["sort_by"]] == ["desc", "asc"]
    assert query["limit"] == 7 and query["parameters"] == {} and query["selections"] == []


@pytest.mark.parametrize("limit", [None, 0, 10**90])
def test_distinct_column_arbitrary_integer_limits(native, limit):
    visual = _visual(
        bindings=(DataBinding("a", "amount", FieldRole.VALUE),), properties={"query_limit": limit}
    )
    query = _compile(native, presentation=_presentation(visual))["visuals"][0]["query"]
    assert [field["name"] for field in query["group_by"]] == ["amount"]
    assert query["limit"] == limit
    assert type(query["limit"]) is type(limit)


@pytest.mark.parametrize("value", [True, 1.0, -1, "2"])
def test_invalid_limits_keep_exact_diagnostic(native, value):
    plan = _compile(native, presentation=_presentation(_visual(properties={"query_limit": value})))
    assert plan["visuals"][0]["query"] is None
    assert (
        plan["metadata"]["diagnostics"][0]["reason"]
        == "Executable query unavailable: query_limit must be a non-negative integer"
    )


def test_filter_scalar_types_are_exact(native):
    model = _model()
    values = [None, False, True, 0, 1, 1.0, -0.0, 10**100, "sí"]
    for index, value in enumerate(values):
        model.filters.append(Filter(f"typed{index}", _field(), "eq", [value]))
    query = _compile(native, model=model)["visuals"][0]["query"]
    for condition, value in zip(query["filters"], values, strict=True):
        actual = condition["values"][0]
        assert type(actual) is type(value) and actual == value


def test_unicode_casefold_scopes_and_stable_page_visual_order(native):
    model = _model()
    model.filters.append(Filter("scope", _field(), "gt", [1], applies_to=[" STRASSE "]))
    presentation = PresentationIR(
        doc_id="unicode",
        pages=(
            PagePresentation("Ü", "Straße", visuals=(_visual("Σ"), _visual("İ"))),
            PagePresentation("other", "Other", visuals=(_visual("保持"),)),
        ),
    )
    plan = _compile(native, model=model, presentation=presentation)
    assert [v["name"] for v in plan["visuals"]] == ["Σ", "İ", "保持"]
    assert [len(v["query"]["filters"]) for v in plan["visuals"]] == [1, 1, 0]


def test_calculated_field_metric_entity_context_and_same_named_field(native):
    model = _model()
    model.entities[0].fields.extend(
        [
            Field(
                "twice",
                expression=Expression(kind="binary", op="add", children=(_field(), _field())),
            ),
            Field(
                "group_total", expression=Expression(kind="agg", name="sum", children=(_field(),))
            ),
        ]
    )
    model.entities.append(Entity("other", [Field("amount")]))
    model.metrics.extend(
        [
            Metric(
                "amount",
                Expression(kind="agg", name="sum", children=(_field(entity=""),)),
                entity="sales",
            ),
            Metric("derived", Expression(kind="measure_ref", name="amount")),
        ]
    )
    bindings = (
        DataBinding("c", "sales.twice", FieldRole.ROW),
        DataBinding("m", "derived", FieldRole.VALUE),
    )
    query = _compile(native, model, _presentation(_visual(bindings=bindings)))["visuals"][0][
        "query"
    ]
    assert query["from_datasource"] == "sales"
    assert query["select"][1]["expression"]["kind"] == "measure_ref"
    assert [e["name"] for e in query["group_by"]] == ["twice"]


@pytest.mark.parametrize(
    "kind,reason",
    [
        ("metric", "cyclic metric dependency"),
        ("field", "cyclic calculated field dependency"),
        ("missing_metric", "metric 'missing' is missing"),
        ("unknown", "field 'missing' is missing or ambiguous"),
        ("opaque", "opaque expression cannot be executed"),
        (
            "cross_source",
            "visual query requires exactly one unambiguous entity; cross-source joins are not inferred",
        ),
    ],
)
def test_recursive_missing_opaque_and_multientity_fail_closed(native, kind, reason):
    model = _model()
    target = "total"
    if kind == "metric":
        model.metrics[0] = replace(
            model.metrics[0], expression=Expression(kind="measure_ref", name="total")
        )
    elif kind == "field":
        model.entities[0].fields.append(Field("loop", expression=_field("loop")))
        target = "loop"
    elif kind == "missing_metric":
        model.metrics[0] = replace(
            model.metrics[0], expression=Expression(kind="measure_ref", name="missing")
        )
    elif kind == "unknown":
        target = "missing"
    elif kind == "opaque":
        model.metrics[0] = replace(
            model.metrics[0],
            expression=Expression(kind="opaque", name="dax", value="SUM(sales[amount])"),
        )
    else:
        model.entities.append(Entity("other", [Field("x")]))
        model.metrics[0] = replace(
            model.metrics[0],
            expression=Expression(
                kind="binary", op="add", children=(_field(), _field("x", "other"))
            ),
        )
    plan = _compile(
        native, model, _presentation(_visual(bindings=(DataBinding("b", target, FieldRole.VALUE),)))
    )
    assert plan["visuals"][0]["query"] is None
    assert plan["metadata"]["diagnostics"] == [
        {
            "kind": "query",
            "name": "chart",
            "page_id": "summary",
            "reason": f"Executable query unavailable: {reason}",
        }
    ]


def test_all_interaction_families_keep_order_and_reasons(native):
    plan = _compile(native, interaction=_interaction())
    assert [item["kind"] for item in plan["interactions"]] == [
        "filter",
        "filter",
        "highlight",
        "drill",
        "page_navigation",
    ]
    assert [item["name"] for item in plan["interactions"]] == [
        "cf_sales_to_kpi->total_kpi",
        "cf_sales_to_kpi->region_filter",
        "cf_highlight->sales_by_region",
        "drill_sales",
        "nav_details",
    ]
    assert [item["kind"] for item in plan["metadata"]["diagnostics"]] == [
        "cross_filter",
        "navigation",
        "selection",
        "tooltip",
        "filter",
        "filter",
    ]
    assert plan["metadata"]["diagnostics"][-1]["page_id"] == ""


def test_interaction_filters_scopes_and_aggregate_semantic_filter(native):
    model = _model()
    model.filters.append(
        Filter(
            "aggregate",
            Expression(kind="measure_ref", name="total"),
            "gt",
            [1],
            applies_to=["visual:blocked"],
        )
    )
    interaction = InteractionIR(
        doc_id="filters",
        global_filters=(
            FilterCondition("global", "Global", "region", FilterOperator.EQUALS, values=("West",)),
        ),
        pages=(
            PageInteractionSpec(
                "summary",
                filters=(
                    FilterCondition(
                        "target",
                        "Target",
                        "amount",
                        FilterOperator.GREATER_THAN,
                        values=(1,),
                        scope=FilterScope.VISUAL,
                        target_visual_ids=("chart",),
                    ),
                ),
            ),
        ),
    )
    plan = _compile(native, model, _presentation(_visual(), _visual("blocked")), interaction)
    assert [item["op"] for item in plan["visuals"][0]["query"]["filters"]] == ["eq", "gt"]
    assert plan["visuals"][1]["query"] is None
    assert "requires an aggregate predicate" in plan["metadata"]["diagnostics"][0]["reason"]


def test_hidden_geometry_title_and_format_precedence(native):
    visual = replace(
        _visual(),
        intent=VisualIntentKind.KPI_CARD,
        title="Total Σ",
        geometry=VisualGeometry(x=-0.0, y=3, width=500.0, height=40.0, z_index=2),
        bindings=(
            DataBinding("y", "total", FieldRole.Y_AXIS, format_string="y"),
            DataBinding("v", "total", FieldRole.VALUE, format_string="value"),
        ),
    )
    plan = _compile(native, presentation=_presentation(_visual("hidden", is_visible=False), visual))
    assert len(plan["visuals"]) == 1
    result = plan["visuals"][0]
    assert (
        result["kind"] == "kpi"
        and result["format_string"] == "value"
        and result["title"] == "Total Σ"
    )
    assert result["geometry"] == {
        "x": -0.0,
        "y": 3,
        "width": 500.0,
        "height": 40.0,
        "z_index": 2,
        "layout_mode": "tiled",
    }
    assert type(result["geometry"]["y"]) is int
    assert plan["metadata"]["diagnostics"][0]["kind"] == "visual"


def test_custom_spec_is_closed_and_normalized(native):
    spec = {
        "schema_version": "1.0.0",
        "max_data_points": 20,
        "layers": [
            {
                "mark": "line",
                "x_role": "x_axis",
                "y_role": "y_axis",
                "color": None,
                "show_points": True,
            },
        ],
    }
    visual = replace(
        _visual(), intent=VisualIntentKind.CUSTOM_VISUAL, properties={"custom_visual_spec": spec}
    )
    result = _compile(native, presentation=_presentation(visual))["visuals"][0]
    assert result["custom_spec"]["layers"] == [
        {"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": True}
    ]
    spec["html"] = "arbitrary"
    with pytest.raises(ValueError, match="unknown field"):
        _compile(native, presentation=_presentation(visual))


_V2_SPEC = {
    "schema_version": "2.0.0",
    "max_data_points": 25,
    "layers": [
        {
            "mark": "bar",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "series_role": "series",
            "position": "stack",
        },
        {
            "mark": "rect",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "y2_role": "comparison_metric",
            "axis": "right",
        },
        {"mark": "rule", "y_role": "y_axis", "color": "#aa00CC"},
        {"mark": "rule", "value": 0, "label": "Target"},
        {"mark": "rect", "y_min": -2.5, "y_max": 0},
        {"mark": "text", "x_role": "x_axis", "y_role": "y_axis", "label_role": "label"},
    ],
    "axes": {"left": {"title": "Sales", "format": "currency"}, "right": {"format": "percent"}},
    "palette": "diverging",
    "selection": {"role": "series"},
}
_V2_NORMALIZED = {
    **_V2_SPEC,
    "layers": [
        {
            "mark": "bar",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "series_role": "series",
            "axis": "left",
            "position": "stack",
        },
        _V2_SPEC["layers"][1],
        {"mark": "rule", "y_role": "y_axis", "color": "#aa00CC", "axis": "left"},
        {"mark": "rule", "axis": "left", "value": 0, "label": "Target"},
        {"mark": "rect", "axis": "left", "y_min": -2.5, "y_max": 0},
        {
            "mark": "text",
            "x_role": "x_axis",
            "y_role": "y_axis",
            "label_role": "label",
            "axis": "left",
        },
    ],
}


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
@pytest.mark.parametrize(("limit", "expected"), [(None, 25), (7, 7), (0, 0), (10**90, 25)])
def test_custom_v2_spec_is_normalized_and_bounds_query(monkeypatch, caplog, mode, limit, expected):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    properties = {"custom_visual_spec": copy.deepcopy(_V2_SPEC)}
    if limit is not None:
        properties["query_limit"] = limit
    custom = replace(
        _visual("custom"), intent=VisualIntentKind.CUSTOM_VISUAL, properties=properties
    )
    with caplog.at_level("INFO", logger=bridge.__name__):
        plan = DataVIZRenderPlanCompiler().compile(_model(), _presentation(custom, _visual()))
    result, plain = plan.body["visuals"]
    assert result["custom_spec"] == _V2_NORMALIZED
    assert result["query"]["limit"] == expected and type(result["query"]["limit"]) is int
    assert plain["query"]["limit"] is None and "custom_spec" not in plain
    assert ("rust_render_plan status=match" in caplog.messages) is (mode == "shadow")


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_custom_v2_selection_must_reference_a_layer_role(monkeypatch, mode):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    spec = {**copy.deepcopy(_V2_SPEC), "selection": {"role": "size"}}
    custom = replace(
        _visual(), intent=VisualIntentKind.CUSTOM_VISUAL, properties={"custom_visual_spec": spec}
    )
    with pytest.raises(ValueError, match="selection must reference a layer role"):
        DataVIZRenderPlanCompiler().compile(_model(), _presentation(custom))


def test_native_worker_bounds_custom_v2_query_directly():
    visual = replace(
        _visual(),
        intent=VisualIntentKind.CUSTOM_VISUAL,
        properties={"custom_visual_spec": copy.deepcopy(_V2_SPEC), "query_limit": 40},
    )
    response = json.loads(
        subprocess.run(
            [str(BINARY)],
            input=bridge._request(_model(), _presentation(visual), None),
            capture_output=True,
            timeout=5,
            check=True,
        ).stdout
    )
    result = response["body"]["visuals"][0]
    assert result["query"]["limit"] == 25 and result["custom_spec"] == _V2_NORMALIZED
    request = json.loads(bridge._request(_model(), _presentation(visual), None))
    request["presentation"]["pages"][0]["visuals"][0]["properties"]["custom_visual_spec"][
        "palette"
    ] = "neon"
    response = json.loads(
        subprocess.run(
            [str(BINARY)],
            input=json.dumps(request).encode(),
            capture_output=True,
            timeout=5,
            check=True,
        ).stdout
    )
    assert response == {"protocol": bridge.PROTOCOL, "status": "error"}


def test_all_visual_intents_are_compiled_from_snapshot(native):
    visuals = [replace(_visual(intent.value), intent=intent) for intent in VisualIntentKind]
    result = _compile(native, presentation=_presentation(*visuals))["visuals"]
    aliases = {"kpi_card": "kpi", "pivot_matrix": "matrix", "slicer_filter": "slicer"}
    assert {v["name"]: v["kind"] for v in result} == {
        intent.value: aliases.get(intent.value, intent.value) for intent in VisualIntentKind
    }


def test_empty_model_and_empty_snapshot(native):
    model = SemanticModel(MODEL_SCHEMA_VERSION, "empty")
    assert native.compile(model).body["visuals"] == []
    assert native.compile(model, PresentationIR(doc_id="empty")).body["visuals"] == []


def test_large_bounded_snapshot_uses_one_native_request(native, monkeypatch):
    original = bridge._invoke
    requests = []

    def invoke(payload):
        requests.append(len(payload))
        return original(payload)

    monkeypatch.setattr(bridge, "_invoke", invoke)
    presentation = _presentation(*(_visual(f"v{index}") for index in range(128)))
    plan = _compile(native, presentation=presentation)
    assert [v["name"] for v in plan["visuals"]] == [f"v{index}" for index in range(128)]
    assert len(requests) == 1
    assert all(v["query"]["from_datasource"] == "sales" for v in plan["visuals"])


def test_nonprinting_unicode_query_diagnostics_match_python_repr(native):
    names = ["unknown\u200b", "unknown\ue000", "unknown\u00a0", "unknown\x1c", "both'\"\\"]
    visuals = [
        _visual(f"v{i}", bindings=(DataBinding("u", name, FieldRole.VALUE),))
        for i, name in enumerate(names)
    ]
    plan = _compile(native, presentation=_presentation(*visuals))
    assert [item["reason"] for item in plan["metadata"]["diagnostics"]] == [
        f"Executable query unavailable: field {name!r} is missing or ambiguous" for name in names
    ]


def test_exponential_dependency_work_is_rejected_before_worker(native, monkeypatch):
    model = _model()
    for index in range(24):
        child = Expression(kind="measure_ref", name="total" if index == 0 else f"d{index - 1}")
        model.metrics.append(
            Metric(f"d{index}", Expression(kind="binary", op="add", children=(child, child)))
        )
    monkeypatch.setattr(bridge, "_invoke", _forbidden)
    with pytest.raises(bridge.RustRenderPlanError, match="work"):
        _compile(native, model)


def test_semantic_output_expansion_is_bounded(native):
    model = SemanticModel(
        MODEL_SCHEMA_VERSION,
        "bounded",
        entities=[
            Entity("e" * 16_000, [Field(str(index)) for index in range(300)]),
        ],
    )
    with pytest.raises(bridge.RustRenderPlanError, match="worker rejected"):
        native.compile(model)


def test_shadow_match_uses_native_and_returns_python_identity(monkeypatch, caplog):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", "shadow")
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    compiler = DataVIZRenderPlanCompiler()
    original = compiler._compile_python(_model(), _presentation(), None)
    monkeypatch.setattr(compiler, "_compile_python", lambda *args: original)
    with caplog.at_level("INFO", logger=bridge.__name__):
        assert compiler.compile(_model(), _presentation()) is original
    assert caplog.messages == ["rust_render_plan status=match"]


@pytest.mark.parametrize(
    "mutation",
    [
        "missing",
        "reordered",
        "roles",
        "forged_query",
        "filter",
        "raw_expression",
        "unknown",
        "diagnostic",
        "geometry_bool",
        "limit_float",
        "filter_bool",
    ],
)
def test_worker_response_is_independently_checked(native, monkeypatch, mutation):
    model = _model()
    model.filters.append(Filter("f", _field(), "eq", [1]))
    presentation = _presentation(
        _visual(),
        _visual("second"),
        _visual("unavailable", properties={"query_unavailable_reason": "source"}),
    )
    response = json.loads(bridge._invoke(bridge._request(model, presentation, None)))
    body = response["body"]
    if mutation == "missing":
        body["visuals"].pop()
    elif mutation == "reordered":
        body["visuals"].reverse()
    elif mutation == "roles":
        body["visuals"][0]["data_roles"] = dict(
            reversed(list(body["visuals"][0]["data_roles"].items()))
        )
    elif mutation == "forged_query":
        body["visuals"][0]["query"]["select"][0]["expression"]["name"] = "amount"
    elif mutation == "filter":
        body["visuals"][0]["query"]["filters"] = []
    elif mutation == "raw_expression":
        body["visuals"][0]["query"]["select"][0]["expression"] = {
            "kind": "raw",
            "value": "SELECT 1",
        }
    elif mutation == "unknown":
        body["visuals"][0]["query_available"] = True
    elif mutation == "diagnostic":
        body["metadata"].pop("diagnostics")
    elif mutation == "geometry_bool":
        body["visuals"][0]["geometry"]["z_index"] = False
    elif mutation == "filter_bool":
        body["visuals"][0]["query"]["filters"][0]["values"] = [True]
    else:
        body["visuals"][0]["query"]["limit"] = 1.0
    monkeypatch.setattr(bridge, "_invoke", lambda payload: json.dumps(response).encode())
    with pytest.raises(bridge.RustRenderPlanError):
        native.compile(model, presentation)


@pytest.mark.parametrize(
    "raw",
    [
        b'{"protocol":"dataviz.render_plan.v1","protocol":"dataviz.render_plan.v1","status":"ok","body":{}}',
        b'{"protocol":"dataviz.render_plan.v1","status":"ok","body":{"schema_version":"2.1.0","visuals":[],"interactions":[],"description":"","unknown":1}}',
        b'{"protocol":"dataviz.render_plan.v1","status":"ok","body":NaN}',
        b"{}",
        b"garbage",
        b"[]",
    ],
)
def test_malformed_response_is_rejected(native, monkeypatch, raw):
    monkeypatch.setattr(bridge, "_invoke", lambda payload: raw)
    with pytest.raises(bridge.RustRenderPlanError):
        native.compile(_model())


def test_native_worker_rejects_duplicate_unknown_and_wrong_types(native):
    request = json.loads(bridge._request(_model(), _presentation(), None))
    bad = []
    bad.append(
        bridge._request(_model(), None, None).replace(
            b'"protocol":', b'"protocol":"duplicate","protocol":', 1
        )
    )
    for change in ("unknown", "type", "nested_duplicate", "bad_spec"):
        altered = copy.deepcopy(request)
        if change == "unknown":
            altered["model"]["sql"] = "no"
        elif change == "type":
            altered["presentation"]["pages"][0]["visuals"][0]["is_visible"] = 1
        elif change == "bad_spec":
            visual = altered["presentation"]["pages"][0]["visuals"][0]
            visual["intent"] = "custom_visual"
            visual["properties"] = {"custom_visual_spec": {"html": "no"}}
        raw = json.dumps(altered).encode()
        if change == "nested_duplicate":
            raw = raw.replace(b'"hidden": false', b'"hidden": false, "hidden": false', 1)
        bad.append(raw)
    for payload in bad:
        response = json.loads(
            subprocess.run(
                [str(BINARY)], input=payload, capture_output=True, timeout=5, check=True
            ).stdout
        )
        assert response == {"protocol": bridge.PROTOCOL, "status": "error"}


@pytest.mark.parametrize(
    "which", ["pages", "visuals", "bindings", "nodes", "depth", "bytes", "geometry", "work"]
)
def test_input_budgets_fail_before_launch(native, monkeypatch, which):
    monkeypatch.setattr(bridge, "_invoke", _forbidden)
    model = _model()
    presentation = _presentation()
    if which == "pages":
        presentation = replace(
            presentation, pages=tuple(PagePresentation(str(n), str(n)) for n in range(65))
        )
    elif which == "visuals":
        presentation = _presentation(*(_visual(str(n), bindings=()) for n in range(1025)))
    elif which == "bindings":
        presentation = _presentation(
            _visual(
                bindings=tuple(DataBinding(str(n), "region", FieldRole.X_AXIS) for n in range(129))
            )
        )
    elif which == "nodes":
        model.parameters[0] = replace(model.parameters[0], allowed_values=[0] * bridge.MAX_NODES)
    elif which == "depth":
        expr = _field()
        for _ in range(34):
            expr = Expression(kind="unary", op="neg", children=(expr,))
        model.metrics[0] = replace(model.metrics[0], expression=expr)
    elif which == "bytes":
        model = replace(model, description="x" * (bridge.MAX_STRING + 1))
    elif which == "geometry":
        presentation = _presentation(_visual(geometry=VisualGeometry(x=float("inf"))))
    else:
        monkeypatch.setattr(bridge, "MAX_WORK", 1)
    with pytest.raises(bridge.RustRenderPlanError):
        native.compile(model, presentation)


def test_worker_resource_bounds(native):
    for payload in (
        b"[" * 65 + b"0" + b"]" * 65,
        b"[" + b"0," * 100_001 + b"0]",
        b" " * (bridge.MAX_BYTES + 1),
    ):
        response = subprocess.run(
            [str(BINARY)], input=payload, capture_output=True, timeout=5, check=True
        )
        assert json.loads(response.stdout)["status"] == "error"
        assert not response.stderr


def test_opaque_raw_values_unused_properties_and_principal_are_not_sent(native):
    model = _model()
    model.metrics[0] = replace(
        model.metrics[0],
        expression=Expression(kind="opaque", name="dax", value="SUM(sales[amount])"),
    )
    presentation = _presentation(_visual(properties={"retained_source_text": "irrelevant"}))
    request = bridge._request(model, presentation, None)
    assert (
        b"SUM(" not in request
        and b"retained_source_text" not in request
        and b"rls_intents" not in request
    )
    assert _compile(native, model, presentation)["visuals"][0]["query"] is None


def test_default_mode_preserves_original_and_explicit_rust_never_falls_back(monkeypatch):
    monkeypatch.delenv("DATAVIZ_RENDER_PLAN_MODE", raising=False)
    monkeypatch.delenv("DATAVIZ_RENDER_PLAN_BINARY", raising=False)
    original = object()
    monkeypatch.setattr(DataVIZRenderPlanCompiler, "_compile_python", lambda *args: original)
    compiler = DataVIZRenderPlanCompiler()
    assert compiler.compile(_model()) is original
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", "rust")
    with pytest.raises(bridge.RustRenderPlanError, match="absolute server-owned"):
        compiler.compile(_model())


def test_shadow_returns_exact_result_and_original_exception(monkeypatch, caplog):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", "shadow")
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", "relative")
    compiler = DataVIZRenderPlanCompiler()
    expected = compiler._compile_python(_model())
    monkeypatch.setattr(compiler, "_compile_python", lambda *args: expected)
    with caplog.at_level("INFO", logger=bridge.__name__):
        assert compiler.compile(_model()) is expected
    assert caplog.messages == ["rust_render_plan status=rejected"]
    error = ValueError("private fixture text")

    def fail(*args):
        raise error

    monkeypatch.setattr(compiler, "_compile_python", fail)
    with pytest.raises(ValueError) as caught:
        compiler.compile(_model())
    assert caught.value is error
    assert "private fixture text" not in caplog.text


def test_concurrent_native_compilations_are_isolated(native):
    def run(index):
        return _compile(native, presentation=_presentation(_visual(str(index))))["visuals"][0][
            "name"
        ]

    with ThreadPoolExecutor(max_workers=4) as pool:
        assert list(pool.map(run, range(12))) == [str(index) for index in range(12)]


@pytest.mark.parametrize("failure", ["flood", "timeout", "crash", "cancel"])
def test_process_failures_cleanup_owned_worker(native, monkeypatch, failure):
    real_popen = subprocess.Popen
    children = []
    code = {
        "flood": "import sys; sys.stdout.buffer.write(b'x' * 5000000); sys.stdout.flush()",
        "timeout": "import time; time.sleep(30)",
        "crash": "import sys; sys.exit(7)",
        "cancel": "import time; time.sleep(30)",
    }[failure]

    def launch(args, **kwargs):
        assert kwargs["env"].keys() <= {"SystemRoot", "WINDIR", "TEMP", "TMP"}
        child = real_popen([sys.executable, "-c", code], **kwargs)
        children.append(child)
        return child

    monkeypatch.setattr(bridge.subprocess, "Popen", launch)
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", 0.15)
    if failure == "cancel":
        original_wait = real_popen.wait
        cancelled = False

        def wait(process, timeout=None):
            nonlocal cancelled
            if not cancelled:
                cancelled = True
                raise KeyboardInterrupt
            return original_wait(process, timeout=timeout)

        monkeypatch.setattr(real_popen, "wait", wait)
    initial_threads = set(threading.enumerate())
    with pytest.raises(KeyboardInterrupt if failure == "cancel" else bridge.RustRenderPlanError):
        native.compile(_model(), _presentation())
    assert children and all(child.poll() is not None for child in children)
    assert set(threading.enumerate()) == initial_threads


@pytest.mark.parametrize("target", ["filter", "geometry"])
def test_forged_signed_zero_substitution_is_rejected(native, monkeypatch, target):
    model = _model()
    model.filters.append(Filter("zero", _field(), "eq", [-0.0]))
    presentation = _presentation(_visual(geometry=VisualGeometry(x=-0.0)))
    response = json.loads(bridge._invoke(bridge._request(model, presentation, None)))
    visual = response["body"]["visuals"][0]
    if target == "filter":
        visual["query"]["filters"][0]["values"][0] = 0.0
    else:
        visual["geometry"]["x"] = 0.0
    monkeypatch.setattr(bridge, "_invoke", lambda payload: json.dumps(response).encode())
    with pytest.raises(bridge.RustRenderPlanError):
        native.compile(model, presentation)


def test_shadow_propagates_native_cancellation(monkeypatch):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", "shadow")
    error = KeyboardInterrupt()

    def cancel(*args):
        raise error

    monkeypatch.setattr(bridge, "compile_native", cancel)
    with pytest.raises(KeyboardInterrupt) as caught:
        DataVIZRenderPlanCompiler().compile(_model())
    assert caught.value is error


def _formatted_model():
    total = Expression(kind="agg", name="sum", children=(_field(),))
    model = _model()
    model.metrics.extend(
        Metric(name, total, entity="sales") for name in ("revenue", "cost", "margin", "units")
    )
    return model


def _format_of(intent, *bindings):
    visual = replace(
        _visual(),
        intent=intent,
        bindings=tuple(
            DataBinding(f"{role}_{index}", name, role, aggregation=aggregation, format_string=fmt)
            for index, (name, role, aggregation, fmt) in enumerate(bindings)
        ),
    )
    plan = DataVIZRenderPlanCompiler().compile(_formatted_model(), _presentation(visual))
    return plan.body["visuals"][0].get("format_string")


_REGION = ("region", FieldRole.X_AXIS, None, "@")


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
@pytest.mark.parametrize(
    ("intent", "fmt"),
    [
        (VisualIntentKind.COLUMN, "$#,##0"),
        (VisualIntentKind.TABLE, "0.0%"),
        (VisualIntentKind.PIVOT_MATRIX, "$#,##0"),
    ],
)
def test_single_measure_chart_table_matrix_inherit_format(monkeypatch, mode, intent, fmt):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    assert _format_of(intent, _REGION, ("revenue", FieldRole.Y_AXIS, None, fmt)) == fmt


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_shared_quantitative_format_is_inherited(monkeypatch, mode):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    assert _format_of(
        VisualIntentKind.LINE,
        _REGION,
        ("revenue", FieldRole.Y_AXIS, None, "$#,##0"),
        ("cost", FieldRole.Y_AXIS, None, "$#,##0"),
        ("revenue", FieldRole.TOOLTIP, None, None),
        ("amount", FieldRole.LABEL, "sum", "$#,##0"),
    ) == "$#,##0"


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
@pytest.mark.parametrize(
    "bindings",
    [
        (("revenue", FieldRole.Y_AXIS, None, "$#,##0"), ("margin", FieldRole.Y_AXIS, None, "0.0%")),
        (("revenue", FieldRole.Y_AXIS, None, "$#,##0"), ("units", FieldRole.TOOLTIP, None, None)),
        (("revenue", FieldRole.Y_AXIS, None, "$#,##0"), ("amount", FieldRole.TOOLTIP, "count", "$#,##0")),
        (_REGION,),
    ],
    ids=["conflict", "unformatted_measure", "count_aggregate", "dimension_only"],
)
def test_ambiguous_quantitative_formats_are_omitted(monkeypatch, mode, bindings):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    assert _format_of(VisualIntentKind.COMBO, *bindings) is None


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_scalar_and_other_kinds_keep_existing_format_rules(monkeypatch, mode):
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(BINARY))
    conflicting = (
        ("margin", FieldRole.LABEL, None, "0.0%"),
        ("revenue", FieldRole.VALUE, None, "$#,##0"),
    )
    assert _format_of(VisualIntentKind.KPI_CARD, *conflicting) == "$#,##0"
    single = ("revenue", FieldRole.VALUE, None, "$#,##0")
    assert _format_of(VisualIntentKind.GAUGE, single) is None
    assert _format_of(VisualIntentKind.SLICER_FILTER, single) is None
