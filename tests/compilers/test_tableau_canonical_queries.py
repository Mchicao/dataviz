
import csv
from dataclasses import replace
from datetime import date
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.ast_render_plan import _visual_kind, compile_source_ast
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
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
from core.importers.tableau import import_tableau


def _plan(model, presentation, interaction=None):
    return RenderPlan.from_json(RenderPlan.from_dict(
        DataVIZRenderPlanCompiler().compile(model, presentation, interaction).body
    ).to_json())


def _presentation(field="Revenue"):
    return PresentationIR(
        schema_version="1.0.0", doc_id="synthetic", title="Synthetic",
        pages=(PagePresentation("overview", "overview", visuals=(VisualPresentation(
            "total", VisualIntentKind.KPI_CARD,
            bindings=(DataBinding("value", field, FieldRole.VALUE),),
        ),)),),
    )


def _model(expression=None, *, entities=None):
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="synthetic",
        entities=entities or [Entity("orders", fields=[Field("Revenue", DataType.INTEGER)])],
        metrics=[Metric("Revenue", expression or Expression(
            kind="agg", name="sum", children=(Expression(kind="field_ref", name="Revenue"),),
        ), entity="orders")],
    )


def test_implicit_metric_and_physical_field_are_distinct_identities():
    model = _model()
    plan = _plan(model, _presentation())
    assert plan.visuals[0].query is not None, plan.metadata
    result = QueryExecutor(model).execute(
        plan.visuals[0].query, Dataset.from_records("orders", [{"Revenue": 7}, {"Revenue": 11}]),
    )
    assert list(result.rows) == [{"Revenue": 18}]


@pytest.mark.parametrize("filtered,revenue,profit", [(False, 3090, 1460), (True, 790, 376)])
def test_synthetic_original_survives_durable_three_ir_recompile(filtered, revenue, profit):
    source = Path("Demos/migration_showcase/RetailOperations.twb")
    bundle = compile_source_ast(import_tableau(source))
    model = SemanticModel.from_dict(bundle.semantic_model.to_dict())
    assert len(model.filters) == 4
    if not filtered:
        model = replace(model, filters=[])
    presentation = PresentationIR.from_dict(bundle.presentation_ir.to_dict())
    interaction = InteractionIR.from_dict(bundle.interaction_ir.to_dict()) if filtered else None
    with source.with_name("orders.csv").open(encoding="utf-8", newline="") as stream:
        records = [{key: int(value) if key in {"OrderId", "Revenue", "Cost", "Units"} else value
                    for key, value in row.items()} for row in csv.DictReader(stream)]
    assert len(records) == 12
    dataset = Dataset.from_records("Orders", records)
    for plan in (RenderPlan.from_dict(bundle.render_plan.body), _plan(model, presentation, interaction)):
        if not filtered and plan.metadata.get("derivation") != "semantic+presentation":
            continue
        for visual in plan.visuals:
            assert visual.query is not None, plan.metadata
            result = QueryExecutor(model).execute(visual.query, dataset)
            if visual.name.endswith(" total"):
                metric, expected = ("TotalRevenue", revenue) if "TotalRevenue" in visual.name else ("GrossProfit", profit)
                assert list(result.rows) == [{metric: expected}]
                assert visual.kind == "kpi"
            elif "Revenue by category" in visual.name:
                expected = {"Hardware": 400, "Supplies": 90, "Services": 300} if filtered else {
                    "Hardware": 1320, "Supplies": 420, "Services": 1350,
                }
                assert {row["Category"]: row["TotalRevenue"] for row in result.rows} == expected


@pytest.mark.parametrize("kind", ["field_ref", "measure_ref"])
def test_true_dependency_cycles_remain_unavailable(kind):
    expression = Expression(kind=kind, name="Revenue")
    model = _model(expression)
    if kind == "field_ref":
        model = replace(model, entities=[Entity("orders", fields=[Field(
            "Revenue", DataType.INTEGER, expression=Expression(kind="measure_ref", name="Revenue"),
        )])])
    plan = _plan(model, _presentation())
    assert plan.visuals[0].query is None
    assert "cyclic" in str(plan.metadata)


@pytest.mark.parametrize("grouped,expected", [(False, "kpi"), (True, "table")])
def test_quantitative_text_marks_preserve_grain(grouped, expected):
    roles = {"y_axis": "measure:Revenue", "label": "measure:Revenue"}
    if grouped:
        roles["x_axis"] = "field:Region"
    assert _visual_kind("text", {"rows": ["Revenue"]}, roles) == expected


def test_static_text_remains_annotation():
    assert _visual_kind("text", {"title": "Read the totals"}, {}) == "text_box"


def test_counts_and_projected_shelf_sort_survive_recompile(tmp_path):
    source = tmp_path / "payments.twb"
    source.write_text("""<workbook><datasources><datasource name="orders">
      <column name="[Area]" datatype="string" role="dimension"/>
      <column name="[Receipt]" datatype="string" role="dimension"/>
      <column name="[Amount]" datatype="real" role="measure"/>
    </datasource></datasources><worksheets><worksheet name="Payments"><table><view>
      <datasource-dependencies datasource="orders"/>
      <shelf-sort-v2 dimension-to-sort="[orders].[none:Area:nk]" direction="DESC"
        measure-to-sort-by="[orders].[sum:Amount:qk]" shelf="rows"/>
    </view><rows>[orders].[none:Area:nk]</rows>
    <cols>([orders].[sum:Amount:qk] + [orders].[cnt:Receipt:qk] + [orders].[cntd:Receipt:qk])</cols>
    <panes><pane><encodings><text column="[orders].[sum:Amount:qk]"/></encodings></pane></panes>
    </table></worksheet></worksheets></workbook>""", encoding="utf-8")
    bundle = compile_source_ast(import_tableau(source))
    model = SemanticModel.from_dict(bundle.semantic_model.to_dict())
    presentation = PresentationIR.from_dict(bundle.presentation_ir.to_dict())
    dataset = Dataset.from_records("orders", [
        {"Area": "A", "Receipt": "a", "Amount": 7},
        {"Area": "B", "Receipt": "b", "Amount": 4},
        {"Area": "B", "Receipt": "b", "Amount": 5},
        {"Area": "B", "Receipt": None, "Amount": 1},
    ])
    for plan in (RenderPlan.from_dict(bundle.render_plan.body), _plan(model, presentation)):
        query = plan.visuals[0].query
        assert query is not None, plan.metadata
        assert [key.direction for key in query.sort_by] == ["desc"]
        assert list(QueryExecutor(model).execute(query, dataset).rows) == [
            {"Area": "B", "Amount": 10, "Receipt": 2, "Receipt__count_distinct": 1},
            {"Area": "A", "Amount": 7, "Receipt": 1, "Receipt__count_distinct": 1},
        ]


def test_public_superstore_sorts_by_the_projected_label_once():
    bundle = compile_source_ast(import_tableau(Path("Demos/Sample Superstore Dashboard.twbx")))
    lines = [v for v in RenderPlan.from_dict(bundle.render_plan.body).visuals if v.kind == "line"]
    assert len(lines) == 3
    for visual in lines:
        query = visual.query
        assert query is not None
        label = visual.data_roles["label"].removeprefix("measure:")
        assert [(key.expression.name, key.direction) for key in query.sort_by] == [(label, "desc")]
        sheet = next(v for p in bundle.presentation_ir.pages for v in p.visuals if v.visual_id == visual.name)
        assert [(b.field_name, b.sort_order) for b in sheet.bindings if b.sort_order] == [(label, "desc")]


@pytest.mark.parametrize("version", ["legacy", "v2"])
def test_public_customer_payments_counts_checks_per_customer(version):
    path = Path(f"Demos/tableau_hierarchy_navigator/hierarchy-navigator-{version}.twbx")
    bundle = compile_source_ast(import_tableau(path))
    query = next(v.query for v in RenderPlan.from_dict(bundle.render_plan.body).visuals
                 if "See Customer Payments" in v.name)
    assert query is not None
    assert {expr.name for expr in query.group_by} == {"customerName", "employeeNumber"}
    count = next(item.expression for item in query.select if item.alias == "checkNumber")
    assert (count.kind, count.name, count.children[0].name) == ("agg", "count", "checkNumber")


def test_public_tableau_default_formats_reach_unambiguous_visuals_only():
    path = Path("Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx")
    plan = RenderPlan.from_dict(compile_source_ast(import_tableau(path)).render_plan.body)
    formats = {visual.name.rpartition("::")[2]: visual.format_string for visual in plan.visuals}
    assert len(formats) > 2
    assert {name: value for name, value in formats.items() if value} == {
        "Ship cost per Segment": "0%",
        "Tree map": '"$"#,##0',
    }


def test_tableau_shelf_averages_and_cohort_years_survive_recompile(tmp_path):
    source = tmp_path / "grains.twb"
    source.write_text("""<workbook><datasources><datasource name="orders">
      <column name="[Area]" datatype="string" role="dimension"/>
      <column name="[Buyer]" datatype="string" role="dimension"/>
      <column name="[Placed]" datatype="date" role="dimension"/>
      <column name="[Amount]" datatype="real" role="measure"/>
      <column name="[Spend]" datatype="real" role="measure">
        <calculation class="tableau" formula="{INCLUDE [Buyer] : SUM([Amount])}"/>
      </column>
      <column name="[First]" datatype="date" role="dimension">
        <calculation class="tableau" formula="{FIXED [Buyer] : MIN([Placed])}"/>
      </column>
    </datasource></datasources><worksheets>
      <worksheet name="Means"><table><view><datasource-dependencies datasource="orders"/></view>
        <rows>[orders].[none:Area:nk]</rows>
        <cols>([orders].[avg:Amount:qk] + [orders].[avg:Spend:qk])</cols>
      </table></worksheet>
      <worksheet name="Cohorts"><table><view><datasource-dependencies datasource="orders"/></view>
        <cols>[orders].[yr:Placed:ok]</cols><rows>[orders].[sum:Amount:qk]</rows>
        <panes><pane><encodings><color column="[orders].[yr:First:ok]"/></encodings></pane></panes>
      </table></worksheet>
    </worksheets></workbook>""", encoding="utf-8")
    bundle = compile_source_ast(import_tableau(source))
    model = SemanticModel.from_dict(bundle.semantic_model.to_dict())
    presentation = PresentationIR.from_dict(bundle.presentation_ir.to_dict())
    dataset = Dataset.from_records("orders", [
        {"Area": "A", "Buyer": "X", "Placed": date(2020, 1, 1), "Amount": 3},
        {"Area": "A", "Buyer": "X", "Placed": date(2020, 2, 2), "Amount": 5},
        {"Area": "A", "Buyer": "Y", "Placed": date(2020, 3, 3), "Amount": 10},
        {"Area": "B", "Buyer": "X", "Placed": date(2021, 1, 1), "Amount": 4},
        {"Area": "B", "Buyer": "Z", "Placed": date(2021, 2, 2), "Amount": 4},
    ])
    for plan in (RenderPlan.from_dict(bundle.render_plan.body), _plan(model, presentation)):
        queries = {visual.name: visual.query for visual in plan.visuals}
        assert all(queries.values()), plan.metadata
        executor = QueryExecutor(model)
        assert list(executor.execute(queries["Means"], dataset).rows) == [
            {"Area": "A", "Amount": 6, "Spend": 9},
            {"Area": "B", "Amount": 4, "Spend": 4},
        ]
        assert list(executor.execute(queries["Cohorts"], dataset).rows) == [
            {"Placed": 2020, "First": 2020, "Amount": 18},
            {"Placed": 2021, "First": 2020, "Amount": 4},
            {"Placed": 2021, "First": 2021, "Amount": 4},
        ]


@pytest.mark.parametrize("qualified", [False, True])
def test_metric_entity_disambiguates_homonymous_physical_fields(qualified):
    model = _model(Expression(kind="agg", name="sum", children=(Expression(
        kind="field_ref", name="Revenue", entity="orders" if qualified else "",
    ),)), entities=[
        Entity("orders", fields=[Field("Revenue", DataType.INTEGER)]),
        Entity("budget", fields=[Field("Revenue", DataType.INTEGER)]),
    ])
    plan = _plan(model, _presentation())
    assert plan.visuals[0].query is not None, plan.metadata
    assert plan.visuals[0].query.from_datasource == "orders"
    model = replace(model, metrics=[])
    ambiguous = _plan(model, _presentation())
    assert ambiguous.visuals[0].query is None
    assert "ambiguous" in str(ambiguous.metadata)
    assert _plan(model, _presentation("orders.Revenue")).visuals[0].query is not None


@pytest.mark.parametrize("expression,reason", [
    (Expression(kind="opaque", name="dax", value="SUM([Revenue])"), "opaque"),
])
def test_unexecutable_dependencies_fail_closed(expression, reason):
    plan = _plan(_model(expression), _presentation())
    assert plan.visuals[0].query is None
    assert reason in str(plan.metadata)


def test_empty_filtered_total_is_missing_rather_than_zero():
    bundle = compile_source_ast(import_tableau(Path("Demos/migration_showcase/RetailOperations.twb")))
    model = replace(bundle.semantic_model, filters=[
        replace(condition, values=["No matching region"]) for condition in bundle.semantic_model.filters
    ])
    plan = _plan(model, bundle.presentation_ir)
    dataset = Dataset.from_records("Orders", [{
        "Revenue": 50, "Cost": 20, "Region": "North", "Category": "Hardware", "Month": "2026-01",
    }])
    for visual in plan.visuals:
        assert visual.query is not None, plan.metadata
        result = QueryExecutor(model).execute(visual.query, dataset)
        if visual.kind == "kpi":
            assert list(result.rows) == [{key: None for key in result.columns}]
        else:
            assert not result.rows


def test_multiple_quantitative_text_values_are_a_table():
    assert _visual_kind("text", {}, {"label": "measure:A", "label_2": "measure:B"}) == "table"


def test_total_keeps_caption_roles_and_binding_number_format():
    presentation = _presentation()
    page = presentation.pages[0]
    visual = replace(page.visuals[0], title="Net revenue", bindings=(
        DataBinding("axis", "Revenue", FieldRole.Y_AXIS, display_name="Revenue", format_string="$#,##0.00"),
        DataBinding("label", "Revenue", FieldRole.LABEL, display_name="Revenue"),
    ))
    presentation = replace(presentation, pages=(replace(page, visuals=(visual,)),))
    compiled = _plan(_model(), presentation).visuals[0]
    assert compiled.title == "Net revenue"
    assert compiled.format_string == "$#,##0.00"
    assert compiled.data_roles == {"label": "measure:Revenue", "y_axis": "measure:Revenue"}
    assert len(compiled.query.select) == 1


@pytest.mark.parametrize("grouping", ["rows", "detail"])
def test_imported_grouped_text_retains_all_measures_and_groups(tmp_path, grouping):
    source = tmp_path / "grouped_text.twb"
    source.write_text(f"""<workbook><datasources><datasource name='orders'>
      <column name='[Region]' datatype='string' role='dimension'/>
      <column name='[Revenue]' datatype='integer' role='measure'/>
      <column name='[Cost]' datatype='integer' role='measure'/>
    </datasource></datasources><worksheets><worksheet name='Grouped totals'><table>
      <view><datasource-dependencies datasource='orders'/></view>
      <rows>{'[orders].[Region]' if grouping == 'rows' else ''}</rows>
      <panes><pane><mark class='Text'/><encodings>
        <text column='[orders].[Revenue]'/><text column='[orders].[Cost]'/>
        {"<lod column='[orders].[Region]'/>" if grouping == 'detail' else ''}
      </encodings></pane></panes>
    </table></worksheet></worksheets></workbook>""", encoding="utf-8")
    bundle = compile_source_ast(import_tableau(source))
    model = SemanticModel.from_dict(bundle.semantic_model.to_dict())
    presentation = PresentationIR.from_dict(bundle.presentation_ir.to_dict())
    dataset = Dataset.from_records("orders", [
        {"Region": "North", "Revenue": 7, "Cost": 3},
        {"Region": "North", "Revenue": 11, "Cost": 4},
        {"Region": "South", "Revenue": 13, "Cost": 6},
    ])
    for plan in (RenderPlan.from_dict(bundle.render_plan.body), _plan(model, presentation)):
        visual = plan.visuals[0]
        assert visual.kind == "table"
        assert visual.query is not None, plan.metadata
        assert set(visual.data_roles.values()) == {"field:Region", "measure:Revenue", "measure:Cost"}
        result = QueryExecutor(model).execute(visual.query, dataset)
        assert list(result.rows) == [
            {"Region": "North", "Revenue": 18, "Cost": 7},
            {"Region": "South", "Revenue": 13, "Cost": 6},
        ]
