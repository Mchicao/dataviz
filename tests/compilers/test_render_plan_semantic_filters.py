
from dataclasses import replace
from datetime import date
from decimal import Decimal

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.materializer import (
    RuntimeMaterializationError,
    materialize_runtime_results,
)
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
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
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)


def _model(*filters: dict[str, object]) -> SemanticModel:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="synthetic_filters",
        entities=[Entity(name="orders", fields=[
            Field("id", DataType.STRING), Field("label", DataType.STRING),
            Field("amount", DataType.DECIMAL), Field("day", DataType.DATE),
            Field("active", DataType.BOOLEAN), Field("note", DataType.STRING),
        ])],
    )
    return SemanticModel.from_dict({**model.to_dict(), "filters": list(filters)})


def _filter(
    field: str, operator: str, values: list[object], *,
    name: str = "canonical", scopes: list[str] | None = None, **flags: bool,
) -> dict[str, object]:
    return {
        "name": name,
        "target": {"kind": "field_ref", "entity": "orders", "name": field},
        "operator": operator, "values": values, "applies_to": scopes or [], **flags,
    }


def _presentation() -> PresentationIR:
    def visual(name: str) -> VisualPresentation:
        return VisualPresentation(
            visual_id=name, intent=VisualIntentKind.TABLE,
            bindings=(DataBinding(f"{name}_id", "orders.id", FieldRole.ROW),),
        )

    return PresentationIR(
        schema_version="1.0.0", doc_id="filters", title="Synthetic filters",
        pages=(
            PagePresentation("overview", "summary", display_name="Overview title",
                             visuals=(visual("first"), visual("second"))),
            PagePresentation("details", "detail", visuals=(visual("third"),)),
        ),
    )


def _dataset() -> Dataset:
    return Dataset.from_records("orders", [
        {"id": "a", "label": "Alpha", "amount": Decimal("0.1"), "day": date(2026, 1, 1),
         "active": True, "note": None},
        {"id": "b", "label": "Beta", "amount": Decimal("0.2"), "day": date(2026, 1, 2),
         "active": False, "note": "set"},
        {"id": "c", "label": "Alphabet", "amount": Decimal("0.3"), "day": date(2026, 1, 3),
         "active": True, "note": ""},
        {"id": "d", "label": None, "amount": None, "day": None, "active": None, "note": None},
    ])


def _compile(
    model: SemanticModel, interaction: InteractionIR | None = None,
    presentation: PresentationIR | None = None,
) -> RenderPlan:
    envelope = DataVIZRenderPlanCompiler().compile(model, presentation or _presentation(), interaction)
    return RenderPlan.from_json(RenderPlan.from_dict(envelope.body).to_json())


def _results(model: SemanticModel, plan: RenderPlan) -> dict[str, list[str]]:
    executor = QueryExecutor(model)
    result = {}
    for visual in plan.visuals:
        assert visual.query is not None, plan.metadata
        result[visual.name] = [row["orders.id"] for row in executor.execute(visual.query, _dataset()).rows]
    return result


@pytest.mark.parametrize(("field", "operator", "values", "expected"), [
    ("amount", "eq", [0.1], ["a"]),
    ("amount", "ne", [0.1], ["b", "c", "d"]),
    ("amount", "gt", [0.1], ["b", "c"]),
    ("amount", "gte", [0.2], ["b", "c"]),
    ("amount", "lt", [0.2], ["a"]),
    ("amount", "lte", [0.2], ["a", "b"]),
    ("amount", "between", [0.1, 0.2], ["a", "b"]),
    ("amount", "in", [0.1, 0.3], ["a", "c"]),
    ("amount", "not_in", [0.1, 0.3], ["b", "d"]),
    ("label", "contains", ["PH"], ["a", "c"]),
    ("label", "not_contains", ["PH"], ["b"]),
    ("label", "starts_with", ["al"], ["a", "c"]),
    ("label", "ends_with", ["ta"], ["b"]),
    ("note", "is_null", [], ["a", "d"]),
    ("note", "is_not_null", [], ["b", "c"]),
    ("day", "eq", ["2026-01-02"], ["b"]),
    ("day", "between", ["2026-01-01", "2026-01-02"], ["a", "b"]),
    ("active", "eq", [True], ["a", "c"]),
    ("active", "eq", [False], ["b"]),
    ("active", "eq", [1], []),
])
def test_canonical_operators_execute_typed_ui_operands(field, operator, values, expected) -> None:
    model = _model(_filter(field, operator, values))
    plan = _compile(model)

    assert _results(model, plan) == {name: expected for name in ("first", "second", "third")}
    for visual in plan.visuals:
        assert visual.query.filters[0].op == operator
        assert visual.query.filters[0].values == values
        assert [type(value) for value in visual.query.filters[0].values] == [type(value) for value in values]


def test_canonical_scopes_and_interaction_filters_are_anded_even_when_hidden_or_locked() -> None:
    model = _model(
        _filter("amount", "is_not_null", [], name="report", viewer_hidden=True),
        _filter("amount", "gte", [0.2], name="page", scopes=["page:overview"], viewer_locked=True),
        _filter("amount", "lte", [0.2], name="visual", scopes=["visual:first"],
                viewer_hidden=True, viewer_locked=True),
    )
    interaction = InteractionIR(
        schema_version="1.0.0", doc_id="interactions",
        global_filters=(FilterCondition("global", "global", "orders.id", FilterOperator.NOT_EQUALS,
                                        ("d",), FilterScope.WORKBOOK),),
        pages=(PageInteractionSpec(page_id="details", filters=(
            FilterCondition("page", "page", "orders.id", FilterOperator.NOT_EQUALS, ("a",)),
        )),),
    )

    plan = _compile(model, interaction)

    assert _results(model, plan) == {"first": ["b"], "second": ["b", "c"], "third": ["b", "c"]}
    assert [len(visual.query.filters) for visual in plan.visuals] == [4, 3, 3]


@pytest.mark.parametrize("scopes", [
    ["page:overview"], ["summary"], ["Overview title"], ["page:1"], ["  PAGE:OVERVIEW  "], ["page: overview"],
    ["visual:first", "visual:second"],
])
def test_scope_aliases_and_multiple_targets_do_not_filter_other_pages(scopes) -> None:
    model = _model(_filter("id", "eq", ["b"], scopes=scopes))
    assert _results(model, _compile(model)) == {
        "first": ["b"], "second": ["b"], "third": ["a", "b", "c", "d"],
    }


@pytest.mark.parametrize("scopes", [["report"], ["workbook"], []])
def test_report_scope_aliases_apply_to_every_visual(scopes) -> None:
    model = _model(_filter("id", "eq", ["b"], scopes=scopes))
    assert _results(model, _compile(model)) == {name: ["b"] for name in ("first", "second", "third")}


@pytest.mark.parametrize("scopes", [
    ["not-a-scope"], ["page:"], ["visual:"], ["unknown:first"], [""], ["   "], ["report", " "],
])
def test_unknown_scopes_fail_closed_with_query_diagnostics(scopes) -> None:
    plan = _compile(_model(_filter("id", "eq", ["b"], scopes=scopes)))
    assert all(visual.query is None for visual in plan.visuals)
    assert all("scope" in item["reason"] for item in plan.metadata["diagnostics"])


def test_aggregate_measure_filter_fails_closed_only_for_applicable_visual() -> None:
    model = _model()
    total = Metric("total", Expression(kind="agg", name="sum", children=(
        Expression(kind="field_ref", entity="orders", name="amount"),)), data_type=DataType.DECIMAL)
    model = replace(model, metrics=[total])
    payload = model.to_dict()
    payload["filters"] = [{
        "name": "measure_filter", "target": {"kind": "measure_ref", "name": "total"},
        "operator": "gte", "values": [0.2], "applies_to": ["visual:first"],
    }]
    model = SemanticModel.from_dict(payload)
    plan = _compile(model)

    assert plan.visuals[0].query is None
    assert all(visual.query is not None for visual in plan.visuals[1:])
    assert "aggregate" in plan.metadata["diagnostics"][0]["reason"]
    with pytest.raises(RuntimeMaterializationError, match="no executable result"):
        materialize_runtime_results(plan, model, {"orders": _dataset()})


def test_field_filter_preserves_identity_when_a_measure_has_the_same_name() -> None:
    model = _model(_filter("amount", "eq", [0.1]))
    model = replace(model, metrics=[Metric(
        "amount", Expression(kind="literal", value=99), data_type=DataType.DECIMAL,
    )])
    assert _results(model, _compile(model)) == {name: ["a"] for name in ("first", "second", "third")}


def test_filter_on_another_entity_does_not_infer_a_join_or_emit_unfiltered_query() -> None:
    model = _model()
    model = replace(model, entities=[*model.entities, Entity("other", [Field("id", DataType.STRING)])])
    payload = model.to_dict()
    payload["filters"] = [_filter("id", "eq", ["a"])]
    payload["filters"][0]["target"]["entity"] = "other"
    plan = _compile(SemanticModel.from_dict(payload))
    assert all(visual.query is None for visual in plan.visuals)
    assert all("cross-source" in item["reason"] for item in plan.metadata["diagnostics"])


def test_filter_applies_before_aggregation_and_preserves_exact_decimal_total() -> None:
    report_filter = _filter("amount", "between", [0.1, 0.2])
    del report_filter["applies_to"]
    model = _model(report_filter)
    presentation = _presentation()
    page = presentation.pages[0]
    summary = replace(page.visuals[0], bindings=(
        DataBinding("total", "orders.amount", FieldRole.VALUE, aggregation="sum"),
    ))
    presentation = replace(presentation, pages=(replace(page, visuals=(summary,)),))
    query = _compile(model, presentation=presentation).visuals[0].query

    assert query is not None
    assert QueryExecutor(model).execute(query, _dataset()).rows == ({"orders.amount": Decimal("0.3")},)


def test_scalar_measure_filter_resolves_its_source_and_executes() -> None:
    model = _model()
    model = replace(model, metrics=[Metric(
        "row_amount", Expression(kind="field_ref", entity="orders", name="amount"),
        data_type=DataType.DECIMAL,
    )])
    payload = model.to_dict()
    payload["filters"] = [{
        "name": "row_filter", "target": {"kind": "measure_ref", "name": "row_amount"},
        "operator": "eq", "values": [0.1],
    }]
    model = SemanticModel.from_dict(payload)
    assert _results(model, _compile(model)) == {name: ["a"] for name in ("first", "second", "third")}


def test_page_names_cannot_widen_an_explicit_visual_scope() -> None:
    model = _model(_filter("id", "eq", ["b"], scopes=["visual:first"]))
    presentation = _presentation()
    presentation = replace(presentation, pages=(
        presentation.pages[0], replace(presentation.pages[1], name="visual:first"),
    ))
    assert _results(model, _compile(model, presentation=presentation)) == {
        "first": ["b"], "second": ["a", "b", "c", "d"], "third": ["a", "b", "c", "d"],
    }


def test_explicit_scope_targets_absent_from_a_presentation_subset_are_nonmatching() -> None:
    model = _model(
        _filter("id", "eq", ["b"], name="other_page", scopes=["page:details"]),
        _filter("id", "eq", ["c"], name="other_visual", scopes=["visual:third"]),
    )
    presentation = _presentation()
    subset = replace(presentation, pages=presentation.pages[:1])
    assert _results(model, _compile(model, presentation=subset)) == {
        "first": ["a", "b", "c", "d"], "second": ["a", "b", "c", "d"],
    }


def test_field_filter_with_nested_aggregate_dependency_fails_closed() -> None:
    model = _model()
    entity = model.entities[0]
    total = Field("total", DataType.DECIMAL, expression=Expression(
        kind="agg", name="sum", children=(Expression(kind="field_ref", entity="orders", name="amount"),),
    ))
    indirect = Field("indirect", DataType.DECIMAL, expression=Expression(
        kind="field_ref", entity="orders", name="total",
    ))
    model = replace(model, entities=[replace(entity, fields=[*entity.fields, total, indirect])])
    payload = model.to_dict()
    payload["filters"] = [_filter("indirect", "gte", [0.2])]
    plan = _compile(SemanticModel.from_dict(payload))

    assert all(visual.query is None for visual in plan.visuals)
    assert all("aggregate" in item["reason"] for item in plan.metadata["diagnostics"])
