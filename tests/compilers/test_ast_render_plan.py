
from __future__ import annotations

import zipfile
from datetime import date
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.ast_render_plan import (
    compile_source_ast,
)
from core.compilers.pbip.dax import expression_to_dax
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_PLAN_SCHEMA_VERSION
from core.compilers.render_plan import RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import SCHEMA_VERSION as INTERACTION_SCHEMA_VERSION
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import SCHEMA_VERSION as PRESENTATION_SCHEMA_VERSION
from core.contracts.presentation_ir import PresentationIR, VisualIntentKind
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import DataType, SemanticIR, SemanticModel, Support
from core.contracts.source_ast import (
    SCHEMA_VERSION as SOURCE_AST_SCHEMA_VERSION,
)
from core.contracts.source_ast import SourceAST
from core.importers.tableau import TableauImporter, import_tableau, open_tableau_package


@pytest.mark.parametrize("reference", ["Code", "Area"])
def test_worksheet_filter_resolves_dependency_identity(tmp_path: Path, reference: str) -> None:
    twb = tmp_path / "dependency.twb"
    twb.write_text(
        f"""<workbook><datasources><datasource name="orders">
        <column name="[Amount]" role="measure"/>
        <filter column="[{reference}]"/></datasource></datasources>
        <worksheets><worksheet name="W"><table><view>
        <datasource-dependencies datasource="orders">
        <column name="[Code]" caption="Area" role="dimension" datatype="string"/>
        </datasource-dependencies>
        <filter column="[orders].[none:{reference}:nk]">
        <groupfilter function="member" member="North"/></filter></view>
        <cols>[orders].[none:{reference}:nk]</cols></table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    result = compile_source_ast(import_tableau(twb))
    query = QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"])
    assert query.select[0].expression.name == "Code"
    assert query.filters[0].expression.name == "Code"
    assert result.semantic_model.filters[0].target.name == "Code"
    assert result.semantic_model.filters[0].target.entity == "orders"


@pytest.mark.parametrize("selector", ["usr:Rank:qk", "none:Position:nk"])
@pytest.mark.parametrize(
    ("condition", "expected_limit"),
    [
        ('<range min="1" max="3"/>', 3),
        ('<groupfilter function="member" member="1"/>', 1),
    ],
)
def test_index_filter_single_partition_lowers_to_post_agg_sort_and_limit(
    tmp_path: Path, selector: str, condition: str, expected_limit: int
) -> None:
    twb = tmp_path / "index.twb"
    twb.write_text(
        f"""<workbook><datasources><datasource name="orders">
        <column name="[Code]" datatype="string" role="dimension"/>
        <column name="[Sales]" datatype="real" role="measure"/>
        <column name="[Rank]" caption="Position" role="measure">
        <calculation formula="iNdEx ( )"/></column>
        </datasource></datasources><worksheets><worksheet name="W"><table><view>
        <datasource-dependencies datasource="orders"/>
        <filter column="[orders].[{selector}]">{condition}</filter>
        </view><cols>[orders].[Code]</cols><rows>[orders].[sum:Sales:qk]</rows>
        </table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    result = compile_source_ast(import_tableau(twb))
    query = QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"])
    assert query.filters == []
    assert [(key.expression.name, key.direction) for key in query.sort_by] == [("Code", "asc")]
    assert query.offset is None
    assert query.limit == expected_limit
    dataset = Dataset.from_records(
        "orders",
        [
            {"Code": "D", "Sales": 40.0},
            {"Code": "B", "Sales": 20.0},
            {"Code": "A", "Sales": 10.0},
            {"Code": "C", "Sales": 30.0},
            {"Code": "B", "Sales": 5.0},
        ],
    )
    executed = QueryExecutor(result.semantic_model).execute(query, dataset)
    expected_rows = (
        {"Code": "A", "Sales": 10.0},
        {"Code": "B", "Sales": 25.0},
        {"Code": "C", "Sales": 30.0},
    )[:expected_limit]
    assert executed.rows == expected_rows


def test_index_filter_compute_using_sorts_conditionals_offset_and_rust_parity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from core.rust_binary import workspace_binary

    twb = tmp_path / "index_full.twb"
    twb.write_text(
        """<workbook><datasources>
        <datasource name="Parameters">
          <column name="[TopK]" datatype="integer" param-domain-type="range" value="2"/>
        </datasource>
        <datasource name="orders">
          <column name="[Region]" datatype="string" role="dimension"/>
          <column name="[Category]" datatype="string" role="dimension"/>
          <column name="[Status]" datatype="string" role="dimension"/>
          <column name="[Sales]" datatype="real" role="measure"/>
          <column name="[Idx]" role="measure" datatype="integer">
            <calculation formula="INDEX()"><table-calc ordering-type="Rows"/></calculation>
          </column>
          <column name="[KeepIf]" role="measure" datatype="string">
            <calculation formula="IF [Idx] &lt; 3 THEN 'Keep' ELSE 'Rest' END"/>
          </column>
          <column name="[KeepIif]" role="measure" datatype="string">
            <calculation formula="IIF([Idx] &lt;= [Parameters].[TopK], 'Top', 'Other')"/>
          </column>
        </datasource></datasources><worksheets>
        <worksheet name="ComputedField"><table><view>
          <datasource-dependencies datasource="orders">
            <column-instance column="[Idx]" derivation="User" name="[usr:Idx:4]" type="quantitative">
              <table-calc ordering-field="[orders].[none:Region:nk]" ordering-type="Field"/>
            </column-instance>
          </datasource-dependencies>
          <computed-sort column="[orders].[none:Region:nk]" direction="DESC" using="[orders].[sum:Sales:qk]"/>
          <filter class="categorical" column="[orders].[none:Status:nk]">
            <groupfilter function="member" member="'Open'"/>
          </filter>
          <filter class="quantitative" column="[orders].[usr:Idx:4]" included-values="in-range">
            <min>2</min><max>3</max>
          </filter>
        </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[sum:Sales:qk]</cols>
        </table></worksheet>
        <worksheet name="ShelfIifDown"><table><view>
          <datasource-dependencies datasource="orders">
            <column-instance column="[KeepIif]" derivation="User" name="[usr:KeepIif:1]" type="nominal">
              <table-calc ordering-type="Columns"/>
              <table-calc field="[orders].[Idx]" ordering-type="Columns"/>
            </column-instance>
          </datasource-dependencies>
          <shelf-sorts>
            <shelf-sort-v2 dimension-to-sort="[orders].[none:Region:nk]" direction="DESC"
              is-on-innermost-dimension="true" measure-to-sort-by="[orders].[sum:Sales:qk]" shelf="rows"/>
          </shelf-sorts>
          <filter class="categorical" column="[orders].[usr:KeepIif:1]">
            <groupfilter function="member" member="'Top'"/>
          </filter>
        </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[sum:Sales:qk]</cols>
        </table></worksheet>
        <worksheet name="TableAcrossThenDown"><table><view>
          <datasource-dependencies datasource="orders">
            <column-instance column="[KeepIf]" derivation="User" name="[usr:KeepIf:nk]" type="nominal">
              <table-calc ordering-type="Table"/>
              <table-calc field="[orders].[Idx]" ordering-type="Table"/>
            </column-instance>
          </datasource-dependencies>
          <filter class="categorical" column="[orders].[usr:KeepIf:nk]">
            <groupfilter function="member" member="'Keep'"/>
          </filter>
        </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[none:Category:nk]</cols>
        <panes><pane><encodings><text column="[orders].[sum:Sales:qk]"/></encodings></pane></panes>
        </table></worksheet>
        <worksheet name="TableDownThenAcross"><table><view>
          <datasource-dependencies datasource="orders">
            <column-instance column="[KeepIf]" derivation="User" name="[usr:KeepIf:nk]" type="nominal">
              <table-calc ordering-type="ColumnsThenRows"/>
              <table-calc field="[orders].[Idx]" ordering-type="ColumnsThenRows"/>
            </column-instance>
          </datasource-dependencies>
          <filter class="categorical" column="[orders].[usr:KeepIf:nk]">
            <groupfilter function="member" member="'Keep'"/>
          </filter>
        </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[none:Category:nk]</cols>
        <panes><pane><encodings><text column="[orders].[sum:Sales:qk]"/></encodings></pane></panes>
        </table></worksheet>
        <worksheet name="CellAll"><table><view>
          <datasource-dependencies datasource="orders">
            <column-instance column="[Idx]" derivation="User" name="[usr:Idx:1]" type="quantitative">
              <table-calc ordering-type="Cell"/>
            </column-instance>
          </datasource-dependencies>
          <filter class="quantitative" column="[orders].[usr:Idx:1]" included-values="in-range">
            <min>1</min><max>1</max>
          </filter>
        </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[sum:Sales:qk]</cols>
        </table></worksheet>
        </worksheets></workbook>""",
        encoding="utf-8",
    )

    ast_py = import_tableau(twb)
    importer_bin = workspace_binary("tableau-importer")
    if importer_bin.is_file():
        monkeypatch.setenv("DATAVIZ_TABLEAU_RUST_IMPORTER_PATH", str(importer_bin.resolve()))
        monkeypatch.setenv("DATAVIZ_TABLEAU_IMPORT_ENGINE", "rust")
        assert import_tableau(twb).to_dict() == ast_py.to_dict()
        monkeypatch.delenv("DATAVIZ_TABLEAU_IMPORT_ENGINE", raising=False)

    comp_py = compile_source_ast(ast_py)
    plan_bin = workspace_binary("dataviz-ast-render-plan")
    if plan_bin.is_file():
        monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", str(plan_bin.resolve()))
        monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "rust")
        comp_rust = compile_source_ast(ast_py)
        assert comp_rust.render_plan.to_dict() == comp_py.render_plan.to_dict()
        assert comp_rust.semantic_model.to_dict() == comp_py.semantic_model.to_dict()
        monkeypatch.delenv("DATAVIZ_AST_RENDER_PLAN_MODE", raising=False)

    visuals = {v["name"]: QuerySpec.from_dict(v["query"]) for v in comp_py.render_plan.body["visuals"]}
    dataset = Dataset.from_records(
        "orders",
        [
            {"Region": "East", "Category": "B", "Status": "Open", "Sales": 100.0},
            {"Region": "East", "Category": "A", "Status": "Open", "Sales": 20.0},
            {"Region": "West", "Category": "A", "Status": "Open", "Sales": 50.0},
            {"Region": "West", "Category": "B", "Status": "Open", "Sales": 30.0},
            {"Region": "North", "Category": "A", "Status": "Open", "Sales": 80.0},
            {"Region": "South", "Category": "A", "Status": "Closed", "Sales": 999.0},
            {"Region": "South", "Category": "A", "Status": "Open", "Sales": 10.0},
        ],
    )
    executor = QueryExecutor(comp_py.semantic_model)

    cf = executor.execute(visuals["ComputedField"], dataset)
    assert cf.rows == (
        {"Region": "North", "Sales": 80.0},
        {"Region": "West", "Sales": 80.0},
    )
    si = executor.execute(visuals["ShelfIifDown"], dataset)
    assert si.rows == (
        {"Region": "South", "Sales": 1009.0},
        {"Region": "East", "Sales": 120.0},
    )
    across_down = executor.execute(visuals["TableAcrossThenDown"], dataset)
    assert [(r["Region"], r["Category"]) for r in across_down.rows] == [
        ("East", "A"),
        ("East", "B"),
    ]
    down_across = executor.execute(visuals["TableDownThenAcross"], dataset)
    assert [(r["Region"], r["Category"]) for r in down_across.rows] == [
        ("East", "A"),
        ("North", "A"),
    ]
    cell_all = executor.execute(visuals["CellAll"], dataset)
    assert len(cell_all.rows) == 4


@pytest.mark.parametrize(
    ("extra_xml", "match"),
    [
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders">
              <column-instance column="[Rank]" derivation="User" name="[usr:Rank:1]" type="quantitative">
                <table-calc ordering-type="Rows"/>
              </column-instance>
            </datasource-dependencies>
            <filter column="[orders].[usr:Rank:1]"><range min="1" max="2"/></filter>
            </view><rows>[orders].[none:Region:nk]</rows><cols>[orders].[none:Code:nk]</cols>
            </table></worksheet></worksheets>""",
            r"multiple partitions",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders">
              <column-instance column="[Rank]" derivation="User" name="[usr:Rank:1]" type="quantitative">
                <table-calc ordering-type="Field" ordering-field="[orders].[none:Missing:nk]"/>
              </column-instance>
            </datasource-dependencies>
            <filter column="[orders].[usr:Rank:1]"><range min="1" max="2"/></filter>
            </view><cols>[orders].[none:Code:nk]</cols>
            </table></worksheet></worksheets>""",
            r"absent from worksheet view dimensions",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders">
              <column-instance column="[Rank]" derivation="User" name="[usr:Rank:1]" type="quantitative">
                <table-calc ordering-type="Columns" restarting-every="[orders].[none:Region:nk]"/>
              </column-instance>
            </datasource-dependencies>
            <filter column="[orders].[usr:Rank:1]"><range min="1" max="2"/></filter>
            </view><rows>[orders].[none:Code:nk]</rows>
            </table></worksheet></worksheets>""",
            r"restarting-every",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders">
              <column-instance column="[Rank]" derivation="User" name="[usr:Rank:1]" type="quantitative">
                <table-calc ordering-type="Columns"/>
              </column-instance>
            </datasource-dependencies>
            <manual-sort column="[orders].[none:Code:nk]"/>
            <filter column="[orders].[usr:Rank:1]"><range min="1" max="2"/></filter>
            </view><rows>[orders].[none:Code:nk]</rows>
            </table></worksheet></worksheets>""",
            r"unsupported sort kind",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders"/>
            <filter column="[orders].[usr:Rank:qk]">
              <groupfilter function="member" member="1"/>
              <groupfilter function="member" member="3"/>
            </filter>
            </view><cols>[orders].[none:Code:nk]</cols>
            </table></worksheet></worksheets>""",
            r"non-contiguous",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders"/>
            <filter column="[orders].[usr:Keep:nk]"><range min="1" max="3"/></filter>
            </view><cols>[orders].[none:Code:nk]</cols>
            </table></worksheet></worksheets>""",
            r"numeric INDEX\(\)",
        ),
        (
            """<worksheets><worksheet name="W"><table><view>
            <datasource-dependencies datasource="orders"/>
            <filter column="[orders].[usr:Keep:nk]"><groupfilter function="member" member="1"/></filter>
            </view><cols>[orders].[none:Code:nk]</cols>
            </table></worksheet></worksheets>""",
            r"Boolean INDEX\(\)",
        ),
    ],
)
def test_index_filter_fails_closed_when_unresolvable(
    tmp_path: Path, extra_xml: str, match: str
) -> None:
    twb = tmp_path / "index_fail.twb"
    twb.write_text(
        f"""<workbook><datasources><datasource name="orders">
        <column name="[Code]" datatype="string" role="dimension"/>
        <column name="[Region]" datatype="string" role="dimension"/>
        <column name="[Rank]" role="measure"><calculation formula="INDEX()"/></column>
        <column name="[Keep]" role="dimension"><calculation formula="[Rank] = 1"/></column>
        </datasource></datasources>{extra_xml}</workbook>""",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=match):
        compile_source_ast(import_tableau(twb))


def test_datasource_level_index_filter_fails_closed(tmp_path: Path) -> None:
    twb = tmp_path / "ds_index_fail.twb"
    twb.write_text(
        """<workbook><datasources><datasource name="orders">
        <column name="[Code]" datatype="string" role="dimension"/>
        <column name="[Rank]" role="measure"><calculation formula="INDEX()"/></column>
        <filter column="[orders].[usr:Rank:qk]"><range min="1" max="2"/></filter>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=r"datasource filter.*INDEX\(\)"):
        compile_source_ast(import_tableau(twb))


@pytest.mark.parametrize("argument", ["[Code]", "", "[Code], [Code]"])
def test_calculated_dimension_filter_isnull(tmp_path: Path, argument: str) -> None:
    twb = tmp_path / "null_filter.twb"
    twb.write_text(
        f"""<workbook><datasources>
        <datasource name="other"><column name="[Code]"/></datasource>
        <datasource name="orders"><column name="[Code]" datatype="string"/>
        <column name="[Id]" datatype="integer"/>
        <column name="[Calculation_1]" role="dimension" datatype="string">
        <calculation formula="IF IsNull({argument}) THEN 'missing' ELSE 'present' END"/>
        </column></datasource></datasources>
        <worksheets><worksheet name="W"><table><view>
        <datasource-dependencies datasource="orders"/>
        <filter column="Calculation_1"><groupfilter function="member" member="missing"/></filter>
        </view><cols>[orders].[Id]</cols></table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    ast = import_tableau(twb)
    if argument != "[Code]":
        with pytest.raises(ValueError, match=r"unknown field orders\.Calculation_1"):
            compile_source_ast(ast)
        return
    result = compile_source_ast(ast)
    target = result.semantic_model.filters[0].target
    assert (target.entity, target.name) == ("orders", "Calculation_1")
    query = QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"])
    dataset = Dataset.from_records(
        "orders", [{"Id": 1, "Code": None}, {"Id": 2, "Code": ""}, {"Id": 3, "Code": "A"}]
    )
    assert QueryExecutor(result.semantic_model).execute(query, dataset).rows == ({"Id": 1},)


@pytest.mark.parametrize(
    ("formula", "selector", "supported"),
    [
        ("UPPER([Code])", "Bucket", True),
        ("UPPER(IFNULL([Code], 'INDEX()')) // INDEX()", "Bucket", True),
        ("UPPER([Code])", "[orders].[none:Area:nk]", True),
        ("MIN([Code])", "Bucket", False),
        ("{FIXED : MIN([Code])}", "Bucket", False),
        ("WINDOW_MIN([Code])", "Bucket", False),
        ("UPPER([Grouped])", "Bucket", False),
        ("UPPER([Missing])", "Bucket", False),
        ("UPPER([Code])", "[orders].[min:Bucket:qk]", False),
        ("UPPER([Code])", "[other].[Bucket]", False),
    ],
)
def test_row_filter_on_calculated_measure(
    tmp_path: Path, formula: str, selector: str, supported: bool
) -> None:
    twb = tmp_path / "row_filter.twb"
    twb.write_text(
        f"""<workbook><datasources>
        <datasource name="other"><column name="[Code]"/></datasource>
        <datasource name="orders"><column name="[Code]" datatype="string"/>
        <column name="[Id]" datatype="integer"/>
        <column name="[Grouped]" role="dimension" datatype="string">
        <calculation formula="MIN([Code])"/></column>
        <column name="[Bucket]" caption="Area" role="measure" datatype="string" aggregation="min">
        <calculation formula="{formula}"/></column></datasource></datasources>
        <worksheets><worksheet name="W"><table><view>
        <datasource-dependencies datasource="orders"/>
        <filter column="{selector}"><groupfilter function="member" member="WEST"/></filter>
        </view><cols>[orders].[Id]</cols><rows>[orders].[min:Bucket:qk]</rows>
        </table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    ast = import_tableau(twb)
    if not supported:
        with pytest.raises(ValueError, match=r"unknown field orders\.Bucket"):
            compile_source_ast(ast)
        return
    result = compile_source_ast(ast)
    model = result.semantic_model
    assert (model.filters[0].target.entity, model.filters[0].target.name) == ("orders", "Bucket")
    assert [(m.name, m.entity, m.expression.name) for m in model.metrics] == [
        ("Bucket", "orders", "min")
    ]
    query = QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"])
    assert any(item.expression.kind == "measure_ref" for item in query.select)
    dataset = Dataset.from_records("orders", [{"Id": 1, "Code": "west"}, {"Id": 2, "Code": "east"}])
    assert QueryExecutor(model).execute(query, dataset).rows == ({"Id": 1, "Bucket": "WEST"},)


@pytest.mark.parametrize(
    ("leaf", "aggregate_filter"),
    [
        ("TRIM([Code])", False),
        ("TRIM([Code])", True),
        ("MIN([Code])", False),
        ("[Bucket]", False),
        ("[Foreign]", False),
        ("RAWSQL_STR('x')", False),
    ],
)
def test_usr_filter_requires_row_level_measure_chain(
    tmp_path: Path, leaf: str, aggregate_filter: bool
) -> None:
    twb = tmp_path / "measure_chain.twb"
    extra = (
        '<filter column="[orders].[min:Clean:qk]"><groupfilter function="member" member="west"/></filter>'
        if aggregate_filter else ""
    )
    twb.write_text(
        f"""<workbook><datasources>
        <datasource name="other"><column name="[Foreign]" role="measure">
        <calculation formula="'west'"/></column></datasource>
        <datasource name="orders"><column name="[Code]" datatype="string"/>
        <column name="[Id]" datatype="integer"/>
        <column name="[Bucket]" role="measure" datatype="string" aggregation="min">
        <calculation formula="UPPER([Normalized])"/></column>
        <column name="[Normalized]" role="measure" datatype="string" aggregation="min">
        <calculation formula="LOWER([Clean])"/></column>
        <column name="[Clean]" role="measure" datatype="string" aggregation="min">
        <calculation formula="{leaf}"/></column></datasource></datasources>
        <worksheets><worksheet name="W"><table><view>
        <datasource-dependencies datasource="orders"/>
        <filter column="[orders].[usr:Bucket:qk]"><groupfilter function="member" member="WEST"/></filter>
        {extra}
        </view><cols>[orders].[Id]</cols></table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    ast = import_tableau(twb)
    if leaf != "TRIM([Code])" or aggregate_filter:
        with pytest.raises(ValueError, match=r"unknown field orders\.Bucket"):
            compile_source_ast(ast)
        return
    result = compile_source_ast(ast)
    model = result.semantic_model
    assert {metric.name for metric in model.metrics if metric.entity == "orders"} == {
        "Bucket", "Normalized", "Clean"
    }
    assert model.filters[0].target.name == "Bucket"
    query = QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"])
    dataset = Dataset.from_records("orders", [{"Id": 1, "Code": " WeSt "}, {"Id": 2, "Code": "east"}])
    assert QueryExecutor(model).execute(query, dataset).rows == ({"Id": 1},)


def test_ambiguous_filter_caption_still_fails_validation(tmp_path: Path) -> None:
    twb = tmp_path / "ambiguous.twb"
    twb.write_text(
        """<workbook><datasources><datasource name="orders">
        <column name="[A]" caption="Area"/><column name="[B]" caption="Area"/>
        </datasource></datasources><worksheets><worksheet name="W">
        <table><cols>[orders].[A]</cols></table>
        <filter column="[Area]"><groupfilter function="member" member="North"/></filter>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match=r"unknown field orders\.Area"):
        compile_source_ast(import_tableau(twb))


def test_compiles_tableau_filter_action_to_real_visual_ids(tmp_path: Path) -> None:
    twb = tmp_path / "action.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Region]' role='dimension'/><column name='[Sales]' role='measure'/>
        </datasource></datasources><worksheets>
        <worksheet name='Source'><table><view><cols>[orders].[Region]</cols>
        <rows>[orders].[Sales]</rows></view><panes><pane mark-class='bar'/></panes></table></worksheet>
        <worksheet name='Target'><table><view><cols>[orders].[Region]</cols>
        <rows>[orders].[Sales]</rows></view><panes><pane mark-class='bar'/></panes></table></worksheet>
        </worksheets><dashboards><dashboard name='Dashboard'><zones>
        <zone id='1' name='Source' type='worksheet' x='0' y='0' w='400' h='300'/>
        <zone id='2' name='Target' type='worksheet' x='400' y='0' w='400' h='300'/>
        </zones></dashboard></dashboards><actions><datasources/>
        <action name='Filter'><activation type='on-select' auto-clear='true'/>
        <source dashboard='Dashboard' worksheet='Source'/>
        <command command='tsc:tsl-filter'><param name='target' value='Dashboard'/></command>
        </action></actions></workbook>""",
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))
    rules = result.interaction_ir.pages[0].cross_filters

    assert len(rules) == 1
    assert rules[0].source_visual_id == "Dashboard::Source"
    assert rules[0].target_visual_ids == ("Dashboard::Target",)
    assert rules[0].behavior.value == "filter"
    interactions = result.render_plan.body["interactions"]
    assert interactions[0]["source"] == "Dashboard::Source"
    assert interactions[0]["target"] == "Dashboard::Target"
    assert interactions[0]["kind"] == "filter"
    action_capability = result.capability_report.capabilities_for("action")[0]
    assert action_capability.status.value == "supported"


def test_url_action_is_preserved_as_manual_not_cross_filter(tmp_path: Path) -> None:
    twb = tmp_path / "url-action.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[City]' role='dimension'/></datasource></datasources>
        <worksheets><worksheet name='Map'><table><view><cols>[orders].[City]</cols></view>
        <panes><pane mark-class='map'/></panes></table></worksheet></worksheets>
        <dashboards><dashboard name='Dashboard'><zones><zone id='1' name='Map'
        type='worksheet' x='0' y='0' w='400' h='300'/></zones></dashboard></dashboards>
        <actions><action name='Link'><activation type='on-select'/>
        <source dashboard='Dashboard' worksheet='Map'/>
        <link expression='https://example.test/&lt;[City]&gt;'/></action></actions></workbook>""",
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))

    assert result.render_plan.body["interactions"] == []
    capability = result.capability_report.capabilities_for("action")[0]
    assert capability.status.value == "manual"
    assert capability.reason == "URL action execution pending"


def test_semantic_ir_annotates_parameter_and_field_reference_types(tmp_path: Path) -> None:
    twb = tmp_path / "typed-comparison.twb"
    twb.write_text(
        """<workbook><datasources>
        <datasource name='Parameters'>
          <column name='[Parameter 1]' datatype='integer' param-domain-type='any' value='5'/>
        </datasource>
        <datasource name='employees'>
          <column name='[employeeNumber]' datatype='string' role='dimension'/>
          <column name='[Selected]' datatype='boolean' role='dimension'>
            <calculation formula='[Parameters].[Parameter 1]=[employeeNumber]'/>
          </column>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    model = compile_source_ast(import_tableau(twb)).semantic_model
    selected = next(field for field in model.entities[0].fields if field.name == "Selected")
    assert selected.expression is not None
    left, right = selected.expression.children
    assert left.kind == "parameter_ref" and left.data_type is DataType.INTEGER
    assert right.kind == "field_ref" and right.data_type is DataType.STRING


def test_table_calc_metadata_is_propagated_to_window_expression(tmp_path: Path) -> None:
    twb = tmp_path / "table-calc.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='employees'>
        <column name='[EmployeeId]' role='dimension'/>
        <column name='[EmployeeName]' role='dimension'/>
        <column name='[ManagerId]' role='dimension'/>
        <column caption='Total records' datatype='integer' name='[Size Calc]' role='measure'>
          <calculation class='tableau' formula='size()'>
            <table-calc ordering-type='Field'>
              <order field='[employees].[EmployeeId]'/>
              <order field='[employees].[EmployeeName]'/>
              <order field='[employees].[ManagerId]'/>
            </table-calc>
          </calculation>
        </column></datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))
    metric = next(metric for metric in result.semantic_model.metrics if metric.name == "Size Calc")

    assert metric.expression.kind == "window"
    assert metric.expression.name == "size"
    assert metric.expression.value == {
        "ordering_type": "Field",
        "order_fields": ["EmployeeId", "EmployeeName", "ManagerId"],
    }


def test_real_dimensional_flat_infers_automatic_tableau_marks() -> None:
    source = Path("Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx")
    with open_tableau_package(source) as package:
        ast = TableauImporter(source, workspace_root=source.parent).import_package(package)

    result = compile_source_ast(ast)
    kinds = {visual["title"]: visual["kind"] for visual in result.render_plan.body["visuals"]}

    assert kinds["Tree map"] == "treemap"
    assert kinds["Ship cost per Segment"] == "bar"
    assert kinds["As a % of total sales"] == "bar"
    assert kinds["You are currently viewing:"] == "text_box"
    tree_map = next(
        visual for visual in result.render_plan.body["visuals"] if visual["title"] == "Tree map"
    )
    query_filter = tree_map["query"]["filters"][0]
    assert query_filter["op"] == "eq"
    assert query_filter["expression"]["kind"] == "field_ref"
    assert query_filter["expression"]["name"] == "Dynamic Filter (copy)_2499990414244757508"
    assert query_filter["values"] == [True]


def test_real_dimensional_flat_lowers_declared_product_drill_to_interaction_ir() -> None:
    source = Path("Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx")
    compilation = compile_source_ast(import_tableau(source))
    page = next(
        page
        for page in compilation.interaction_ir.pages
        if page.page_id == "Dimensional Hierarchy Example"
    )

    assert [drill.to_dict() for drill in page.drills] == [
        {
            "drill_id": (
                "Dimensional Hierarchy Example:source-drill:"
                "Dimensional Hierarchy Example::Source Sheet"
            ),
            "target_visual_id": "Dimensional Hierarchy Example::Source Sheet",
            "hierarchy_levels": [
                "Category",
                "Sub-Category",
                "Product Name (group)",
                "Product Name",
            ],
            "current_level_index": 0,
            "allow_drill_down": True,
            "allow_drill_up": True,
            "drill_through_page_id": None,
        }
    ]
    assert [
        interaction
        for interaction in compilation.render_plan.body["interactions"]
        if interaction["kind"] == "drill"
    ] == [
        {
            "name": (
                "Dimensional Hierarchy Example:source-drill:"
                "Dimensional Hierarchy Example::Source Sheet"
            ),
            "source": "Dimensional Hierarchy Example::Source Sheet",
            "target": "Dimensional Hierarchy Example::Source Sheet",
            "kind": "drill",
            "data_role": "",
            "values": [],
        }
    ]


def test_sample_superstore_humanizes_titles_and_calculation_bindings() -> None:
    source = Path("Demos/Sample Superstore Dashboard.twbx")
    with open_tableau_package(source) as package:
        ast = TableauImporter(source, workspace_root=source.parent).import_package(package)

    result = compile_source_ast(ast)
    trend = next(
        visual
        for visual in result.render_plan.body["visuals"]
        if visual["name"] == "Superstore Dashboard::Sales Trend Furniture"
    )
    bars = next(
        visual
        for page in result.presentation_ir.pages
        for visual in page.visuals
        if visual.visual_id == "Superstore Dashboard::Sales - Furniture"
    )
    metric_binding = next(
        binding
        for binding in bars.bindings
        if binding.field_name == "Calculation_695243206596276224"
    )

    assert trend["title"] == "Sales Trend Furniture"
    assert metric_binding.display_name == "Parameter Metric"
    headline = next(
        visual
        for visual in result.render_plan.body["visuals"]
        if visual["name"] == "Superstore Dashboard::Total Sales/Profit Furniture"
    )
    assert headline["kind"] == "kpi"
    map_visual = next(
        visual
        for page in result.presentation_ir.pages
        for visual in page.visuals
        if visual.visual_id == "Superstore Dashboard::Sales Furniture by Region"
    )
    assert map_visual.intent is VisualIntentKind.MAP

_SAMPLE_TWB_XML = """<?xml version='1.0' encoding='utf-8' ?>
<workbook version='18.1'>
  <datasources>
    <datasource caption='Sales Data' name='federated.1'>
      <column datatype='real' name='[Sales]' role='measure' type='quantitative' />
      <column caption='Total Sales' datatype='real' name='[Calculation_001]' role='measure'>
        <calculation class='tableau' formula='SUM([Sales])' />
      </column>
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Sales Sheet'>
      <table>
        <view>
          <rows>[federated.1].[Calculation_001]</rows>
          <cols>[federated.1].[Sales]</cols>
        </view>
        <panes>
          <pane id='1' mark-class='bar'><mark class='bar' /></pane>
        </panes>
      </table>
    </worksheet>
  </worksheets>
  <dashboards>
    <dashboard name='Sales Dashboard'>
      <zones>
        <zone id='1' type='layout-basic' x='0' y='0' w='1000' h='800'>
          <zone id='2' name='Sales Sheet' type='worksheet' x='0' y='0' w='500' h='800' />
        </zone>
      </zones>
    </dashboard>
  </dashboards>
</workbook>
"""


def test_compiles_real_tableau_importer_output(tmp_path: Path) -> None:
    twb = tmp_path / "real_workbook.twb"
    twb.write_text(_SAMPLE_TWB_XML, encoding="utf-8")
    source_ast = import_tableau(twb)

    result = compile_source_ast(source_ast)

    visuals = result.render_plan.body["visuals"]
    assert len(visuals) == 1
    sheet = visuals[0]
    assert sheet["kind"] == "bar"
    assert sheet["name"] == "Sales Dashboard::Sales Sheet"
    assert sheet["geometry"]["width"] == 500.0
    assert sheet["geometry"]["height"] == 800.0
    assert sheet["data_roles"] == {
        "x_axis": "measure:Sales",
        "y_axis": "measure:Calculation_001",
    }
    calc_caps = result.capability_report.capabilities_for("calculated_field")
    assert len(calc_caps) == 1
    assert calc_caps[0].status.value == "supported"
    assert result.semantic_model.entities[0].fields[0].name == "Sales"
    assert {metric.name for metric in result.semantic_model.metrics} >= {
        "Sales",
        "Calculation_001",
    }
    assert result.semantic_model.metrics[0].expression.kind == "agg"


def test_real_tableau_lod_fixture_has_golden_fixed_exclude_and_fail_closed_include() -> None:
    source = Path("Demos/Tableau LOD Expressions.twbx")
    compilation = compile_source_ast(import_tableau(source))
    entity = compilation.semantic_model.entities[0]
    table = entity.name.replace("'", "''")

    fixed_field = next(
        field for field in entity.fields if field.name == "Calculation_1193172493884456960"
    )
    assert fixed_field.expression is not None
    fixed_dax, fixed_notes = expression_to_dax(
        fixed_field.expression, default_entity=entity.name
    )
    assert fixed_dax == (
        f"CALCULATE(MIN('{table}'[Order Date]), "
        f"ALLEXCEPT('{table}', '{table}'[Customer ID]))"
    )
    assert fixed_notes == []

    metrics = {metric.name: metric for metric in compilation.semantic_model.metrics}
    include = metrics["Calculation_1193172493886013441"]
    include_dax, include_notes = expression_to_dax(
        include.expression, default_entity=include.entity
    )
    assert include_dax == "BLANK()"
    assert any("include" in note and "emitted BLANK" in note for note in include_notes)

    exclude = metrics["Calculation_1193172493887516674"]
    exclude_dax, exclude_notes = expression_to_dax(
        exclude.expression, default_entity=exclude.entity
    )
    assert exclude_dax == f"CALCULATE([Sales], REMOVEFILTERS('{table}'[Region]))"
    assert not any("emitted BLANK" in note for note in exclude_notes)


def test_real_tableau_set_lod_never_drops_set_dimension_in_pbip_dax() -> None:
    source = Path(
        "Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx"
    )
    compilation = compile_source_ast(import_tableau(source))
    metrics = {metric.name: metric for metric in compilation.semantic_model.metrics}

    for name in (
        "Calculation_2534119255183245312",
        "Products as a % of total sales (copy)_2534119255185891331",
    ):
        metric = metrics[name]
        dax, notes = expression_to_dax(metric.expression, default_entity=metric.entity)
        assert dax.startswith("(BLANK() / ")
        assert any(
            "non-column dimension" in note and "emitted BLANK" in note
            for note in notes
        )


def test_omits_tableau_internal_object_identifier_columns(tmp_path: Path) -> None:
    twb = tmp_path / "internal-columns.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Category]' role='dimension' datatype='string'/>
        <column name='[__tableau_internal_object_id__].[Orders_DEADBEEF]' role='dimension'/>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    model = compile_source_ast(import_tableau(twb)).semantic_model

    assert [field.name for field in model.entities[0].fields] == ["Category"]


def test_normalizes_tableau_dashboard_coordinates_to_runtime_canvas(tmp_path: Path) -> None:
    twb = tmp_path / "normalized_workbook.twb"
    twb.write_text(
        _SAMPLE_TWB_XML.replace(
            "x='0' y='0' w='1000' h='800'",
            "x='0' y='0' w='100000' h='100000'",
        ).replace(
            "x='0' y='0' w='500' h='800'",
            "x='33333' y='19125' w='33334' h='79875'",
        ),
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))

    geometry = result.render_plan.body["visuals"][0]["geometry"]
    assert geometry["x"] == pytest.approx(426.6624)
    assert geometry["y"] == pytest.approx(137.7)
    assert geometry["width"] == pytest.approx(426.6752)
    assert geometry["height"] == pytest.approx(575.1)
    assert geometry["x"] + geometry["width"] <= 1280
    assert geometry["y"] + geometry["height"] <= 720


def test_compiles_real_tableau_importer_twbx(tmp_path: Path) -> None:
    twbx = tmp_path / "real_workbook.twbx"
    with zipfile.ZipFile(twbx, "w") as zf:
        zf.writestr("real_workbook.twb", _SAMPLE_TWB_XML)
    source_ast = import_tableau(twbx)
    result = compile_source_ast(source_ast)
    assert result.render_plan.body["visuals"]


@pytest.mark.parametrize(
    "source_name",
    (
        "dimensional-flat-v2018.2.twbx",
        "hierarchy-navigator-legacy.twbx",
        "hierarchy-navigator-v2.twbx",
    ),
)
def test_public_demos_produce_versioned_traceable_artifacts(source_name: str) -> None:
    source = Path("Demos/tableau_hierarchy_navigator") / source_name
    source_ast = import_tableau(source, workspace_root=Path.cwd())
    compilation = compile_source_ast(source_ast)

    SourceAST.from_json(source_ast.to_json())
    SemanticModel.from_json(compilation.semantic_model.to_json())
    render_plan = RenderPlan.from_dict(compilation.render_plan.body)
    semantic_ir = SemanticIR.from_json(compilation.capability_report.to_json())
    presentation_ir = PresentationIR.from_json(compilation.presentation_ir.to_json())
    interaction_ir = InteractionIR.from_json(compilation.interaction_ir.to_json())
    source_metadata = render_plan.metadata["source"]

    assert source_ast.provenance is not None
    assert source_ast.schema_version == SOURCE_AST_SCHEMA_VERSION
    assert semantic_ir.source_schema_version == SOURCE_AST_SCHEMA_VERSION
    assert presentation_ir.schema_version == PRESENTATION_SCHEMA_VERSION
    assert interaction_ir.schema_version == INTERACTION_SCHEMA_VERSION
    assert render_plan.schema_version == RENDER_PLAN_SCHEMA_VERSION
    assert compilation.semantic_model.entities or compilation.semantic_model.metrics
    assert render_plan.visuals
    assert presentation_ir.pages
    assert source_metadata["artifact_path"] == source_ast.provenance.artifact_path
    assert source_metadata["artifact_name"] == source.name
    assert source_metadata["artifact_hash"] == source_ast.provenance.artifact_hash
    assert source_metadata["source_ast_schema_version"] == SOURCE_AST_SCHEMA_VERSION
    assert presentation_ir.metadata["origin"] == "tableau"
    assert presentation_ir.metadata["source"] == source_metadata
    assert presentation_ir.metadata["source"]["artifact_name"] == source.name
    assert presentation_ir.metadata["source"]["artifact_hash"] == source_metadata["artifact_hash"]
    assert presentation_ir.metadata["source"]["artifact_path"] == source_metadata["artifact_path"]
    assert interaction_ir.metadata["origin"] == "tableau"
    assert interaction_ir.metadata["source"] == source_metadata
    assert interaction_ir.metadata["source"]["artifact_name"] == source.name
    assert interaction_ir.metadata["source"]["artifact_hash"] == source_metadata["artifact_hash"]
    assert interaction_ir.metadata["source"]["artifact_path"] == source_metadata["artifact_path"]
    assert len(render_plan.visuals) == sum(len(page.visuals) for page in presentation_ir.pages)


def test_qualified_measure_names_is_not_compiled_as_a_physical_field(tmp_path: Path) -> None:
    twb = tmp_path / "measure_names.twb"
    twb.write_text(
        _SAMPLE_TWB_XML.replace(
            "[federated.1].[Sales]</cols>",
            "[Sample - Superstore].[:Measure Names]</cols>",
        ).replace(
            "</worksheet>",
            "<filter column='[Sample - Superstore].[:Measure Names]' /></worksheet>",
        ),
        encoding="utf-8",
    )

    visual = compile_source_ast(import_tableau(twb)).render_plan.body["visuals"][0]

    assert visual["data_roles"] == {"y_axis": "measure:Calculation_001"}
    assert len(visual["query"]["select"]) == 1
    selected = visual["query"]["select"][0]
    assert selected["alias"] == "Calculation_001"
    assert selected["expression"]["kind"] == "measure_ref"
    assert selected["expression"]["name"] == "Calculation_001"
    assert visual["query"]["filters"] == []
    capability = compile_source_ast(import_tableau(twb)).capability_report.capabilities_for(
        "filter"
    )[0]
    assert capability.status.value == "manual"
    assert "virtual-field" in capability.reason


def test_tableau_identity_set_is_not_lowered_as_ordinary_parameter(tmp_path: Path) -> None:
    twb = tmp_path / "rls.twb"
    twb.write_text(
        """<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>
        <datasources><datasource name='Sales'>
          <column name='[Region]' datatype='string' role='dimension'/>
          <group name='[RLS User Filter]' user:ui-builder='identity-set'>
            <groupfilter expression="USERNAME() = 'alice'" function='filter'>
              <groupfilter function='member' level='[Region]' member='&quot;West&quot;'/>
            </groupfilter>
          </group>
        </datasource></datasources>
        </workbook>""",
        encoding="utf-8",
    )

    compilation = compile_source_ast(import_tableau(twb))

    assert compilation.semantic_model.parameters == []
    capability = next(
        item
        for item in compilation.capability_report.capabilities
        if item.kind == "source_security_policy"
    )
    assert capability.status is Support.MANUAL
    assert "RLS translation review" in capability.reason


def test_compiles_tableau_set_membership_against_its_physical_field(tmp_path: Path) -> None:
    twb = tmp_path / "set.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Burst Out Set list]' role='dimension' datatype='string'/>
        <column name='[Show]' role='dimension' datatype='string'>
          <calculation formula='IF [BurstoutSet] THEN &quot;Selected&quot; ELSE &quot;Not Selected&quot; END'/>
        </column>
        <group name='[BurstoutSet]'><groupfilter function='member'
          level='[none:Burst Out Set list:nk]' member='&quot;6112&quot;'/></group>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    model = compile_source_ast(import_tableau(twb)).semantic_model
    calculated = next(field for field in model.entities[0].fields if field.name == "Show")

    assert calculated.expression is not None
    membership = calculated.expression.children[0]
    assert membership.kind == "set_membership"
    assert membership.name == "BurstoutSet"
    assert membership.entity == "Burst Out Set list"
    assert membership.value == ("6112",)
    assert model.parameters[0].is_set is True
    assert model.parameters[0].data_type is DataType.STRING
    assert model.parameters[0].default_value == ("6112",)
    assert membership.value == model.parameters[0].default_value


def test_empty_set_filter_allows_an_initial_empty_visual(tmp_path: Path) -> None:
    twb = tmp_path / "empty-set.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[employeeNumber]' role='dimension' datatype='integer'/>
        <column name='[Selected]' role='dimension' datatype='boolean'>
          <calculation formula='[Employee Set]'/>
        </column>
        <group name='[Employee Set]'><groupfilter function='empty-level'
          member='[employeeNumber]'/></group>
        </datasource></datasources><worksheets><worksheet name='Employees'>
        <table><view><rows>[orders].[employeeNumber]</rows></view>
        <panes><pane mark-class='bar'/></panes></table>
        <filter column='[Selected]'><groupfilter function='member' member='true'/></filter>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    compilation = compile_source_ast(import_tableau(twb))

    assert compilation.semantic_model.parameters[0].is_set is True
    assert compilation.semantic_model.parameters[0].default_value == ()
    selected = next(
        field for field in compilation.semantic_model.entities[0].fields if field.name == "Selected"
    )
    assert selected.expression is not None
    assert selected.expression.value == ()
    assert compilation.render_plan.body["visuals"][0]["liveness_policy"] == ("allows_empty_state")


def test_control_slicers_declare_explicit_liveness(tmp_path: Path) -> None:
    twb = tmp_path / "control-liveness.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Region]' role='dimension' datatype='string'/>
        <column name='[employeeNumber]' role='dimension' datatype='integer'/>
        <column name='[Selected]' role='dimension' datatype='boolean'>
          <calculation formula='[Employee Set]'/>
        </column>
        <group name='[Employee Set]'><groupfilter function='empty-level'
          member='[employeeNumber]'/></group>
        </datasource></datasources><worksheets><worksheet name='Sheet'>
        <table><view><rows>[orders].[Region]</rows></view>
        <panes><pane mark-class='bar'/></panes></table>
        </worksheet></worksheets><dashboards><dashboard name='Board'><zones>
        <zone id='1' name='Sheet' type='worksheet' x='0' y='0' w='600' h='600'/>
        <zone id='2' type='filter' field='[Selected]' x='600' y='0' w='200' h='100'/>
        <zone id='3' type='filter' field='[Region]' x='600' y='100' w='200' h='100'/>
        <zone id='4' type='paramctrl' param='[Employee Set]' x='600' y='200' w='200' h='100'/>
        </zones></dashboard></dashboards></workbook>""",
        encoding="utf-8",
    )

    slicers = {
        v["name"]: v
        for v in compile_source_ast(import_tableau(twb)).render_plan.body["visuals"]
        if v["kind"] == "slicer"
    }

    assert slicers["Board::control_0"]["data_roles"] == {"filter_target": "field:Selected"}
    assert slicers["Board::control_0"]["liveness_policy"] == "allows_empty_state"
    assert slicers["Board::control_1"]["data_roles"] == {"filter_target": "field:Region"}
    assert slicers["Board::control_1"]["liveness_policy"] == "requires_marks"
    assert slicers["Board::control_2"]["data_roles"] == {
        "filter_target": "parameter:Employee Set"
    }
    assert slicers["Board::control_2"]["liveness_policy"] == "allows_empty_state"
    assert all(v["liveness_policy"] for v in slicers.values())


def test_unparseable_wildcard_is_loudly_unsupported(tmp_path: Path) -> None:
    twb = tmp_path / "manual-wildcard.twb"
    twb.write_text(
        """<workbook><worksheets><worksheet name='W'><filter column='[Product]'>
        <groupfilter function='filter' expression='CONTAINS(LOWER([Product]),&quot;x&quot;)' />
        </filter></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    result = compile_source_ast(import_tableau(twb))
    capability = result.capability_report.capabilities_for("filter")[0]
    assert capability.status.value == "unsupported"
    assert "unparseable wildcard" in capability.reason


def test_compiles_range_and_exclusion_filters_without_silent_advanced_support(
    tmp_path: Path,
) -> None:
    twb = tmp_path / "filter_semantics.twb"
    twb.write_text(
        """<workbook xmlns:user='urn:user'><datasources>
        <datasource name='orders'><column name='[Region]' role='dimension' />
        <column name='[Sales]' role='measure' />
        <column name='[Order Date]' role='dimension' datatype='date'/></datasource></datasources>
        <worksheets><worksheet name='W'><table><view><cols>[orders].[Region]</cols>
        <rows>[orders].[Sales]</rows></view><panes><pane mark-class='bar'/></panes></table>
        <filter class='quantitative' column='[Sales]'><range from='100' to='500'/></filter>
        <filter column='[Region]'><groupfilter function='member' member='North'
          user:ui-enumeration='exclusive'/></filter>
        <filter class='relative-date' column='[Order Date]' period-type='month'/>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))
    filters = result.render_plan.body["visuals"][0]["query"]["filters"]
    assert [(item["op"], item["values"]) for item in filters[:2]] == [
        ("between", [100, 500]),
        ("ne", ["North"]),
    ]
    assert filters[2]["op"] == "between"
    lower, upper = (date.fromisoformat(value) for value in filters[2]["values"])
    assert lower.day == 1
    assert upper >= lower
    capabilities = result.capability_report.capabilities_for("filter")
    assert [cap.status.value for cap in capabilities] == [
        "supported",
        "supported",
        "supported",
    ]

    output = QueryExecutor(result.semantic_model).execute(
        QuerySpec.from_dict(result.render_plan.body["visuals"][0]["query"]),
        Dataset.from_records(
            "orders",
            [
                {"Region": "South", "Sales": 200, "Order Date": date.today().isoformat()},
                {
                    "Region": "South",
                    "Sales": 200,
                    "Order Date": date(date.today().year - 1, 1, 1).isoformat(),
                },
                {"Region": "North", "Sales": 200, "Order Date": date.today().isoformat()},
            ],
        ),
    )
    assert output.rows == ({"Region": "South", "Sales": 200},)


def test_compiles_static_top_n_to_sort_and_limit(tmp_path: Path) -> None:
    twb = tmp_path / "top-n.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Region]' role='dimension'/><column name='[Sales]' role='measure'/>
        </datasource></datasources><worksheets><worksheet name='W'><table><view>
        <cols>[orders].[Region]</cols><rows>[orders].[Sales]</rows></view>
        <panes><pane mark-class='bar'/></panes></table><filter column='[Region]'>
        <groupfilter function='end' end='top' count='2'><groupfilter function='order'
          direction='DESC' expression='SUM([Sales])'/></groupfilter></filter>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    result = compile_source_ast(import_tableau(twb))
    query = result.render_plan.body["visuals"][0]["query"]

    assert query["limit"] == 2
    assert len(query["sort_by"]) == 1
    assert query["sort_by"][0]["direction"] == "desc"
    assert query["sort_by"][0]["expression"]["kind"] == "measure_ref"
    assert query["sort_by"][0]["expression"]["name"] == "Sales"
    assert result.capability_report.capabilities_for("filter")[0].status.value == "supported"

    output = QueryExecutor(result.semantic_model).execute(
        QuerySpec.from_dict(query),
        Dataset.from_records(
            "orders",
            [
                {"Region": "North", "Sales": 10},
                {"Region": "South", "Sales": 30},
                {"Region": "East", "Sales": 20},
            ],
        ),
    )
    assert [row["Region"] for row in output.rows] == ["South", "East"]


if __name__ == "__main__":
    raise SystemExit(pytest.main([__file__, "-q"]))


def test_render_plan_metadata_preserves_declared_tableau_drill_paths() -> None:
    source = Path("Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx")
    render_plan = RenderPlan.from_dict(compile_source_ast(import_tableau(source)).render_plan.body)

    paths = {item["name"]: item["levels"] for item in render_plan.metadata["drill_paths"]}
    assert paths["Product"] == ["Category", "Sub-Category", "Product Name (group)", "Product Name"]
    assert paths["Location"] == ["Country/Region", "State", "City", "Postal Code"]


def test_render_plan_metadata_normalizes_hierarchy_navigator_bindings() -> None:
    source = Path("Demos/tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx")
    render_plan = RenderPlan.from_dict(compile_source_ast(import_tableau(source)).render_plan.body)

    navigators = {
        item["page_id"]: item for item in render_plan.metadata["navigation_contracts"]
    }
    example2 = navigators["Example 2 - Navigate"]
    assert example2["mode"] == "recursive"
    assert example2["selection_parameters"]["id"] == "Parameter 9"
    assert example2["selection_parameters"]["label"] == "Parameter 10"
    assert example2["data"]["id_field"] == "EmployeeId"
    assert example2["data"]["label_field"] == "EmployeeName"
    assert example2["data"]["parent_field"] == "ManagerId"
    assert example2["source_visual_id"] == (
        "Example 2 - Navigate::Example 2 - Hierarchy.xlsx"
    )
    example2_controls = {
        visual.data_roles.get("filter_target", ""): visual.title
        for visual in render_plan.visuals
        if visual.page == "Example 2 - Navigate" and visual.kind == "slicer"
    }
    assert example2_controls["parameter:Parameter 9"] == "Example 2 ID"
    assert example2_controls["parameter:Parameter 10"] == "Example 2 Name"
    assert example2["geometry"] == {
        "x": pytest.approx(7.4112),
        "y": pytest.approx(229.9176),
        "width": pytest.approx(632.5248),
        "height": pytest.approx(483.8184),
        "z_index": 0,
        "layout_mode": "tiled",
    }


def test_multi_datasource_dashboard_materializes_qualified_controls(tmp_path: Path) -> None:
    twb = tmp_path / "multi_datasource_controls.twb"
    twb.write_text(
        """<workbook>
  <datasources>
    <datasource caption='Sales' name='sales.ds'>
      <column datatype='string' name='[Region]' role='dimension' type='nominal' />
      <column datatype='real' name='[Sales]' role='measure' type='quantitative' />
    </datasource>
    <datasource caption='Budget' name='budget.ds'>
      <column datatype='string' name='[Region]' role='dimension' type='nominal' />
      <column datatype='real' name='[Budget]' role='measure' type='quantitative' />
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Sales Sheet'><table><view>
      <datasource-dependencies datasource='sales.ds' />
    </view><rows>[sales.ds].[sum:Sales:qk]</rows><cols>[sales.ds].[none:Region:nk]</cols>
    <panes><pane><mark class='Bar' /></pane></panes></table></worksheet>
    <worksheet name='Budget Sheet'><table><view>
      <datasource-dependencies datasource='budget.ds' />
    </view><rows>[budget.ds].[sum:Budget:qk]</rows><cols>[budget.ds].[none:Region:nk]</cols>
    <panes><pane><mark class='Bar' /></pane></panes></table></worksheet>
  </worksheets>
  <dashboards><dashboard name='Overview'><zones>
    <zone id='1' name='Sales Sheet' type='worksheet' x='0' y='0' w='400' h='300' />
    <zone id='2' name='Budget Sheet' type='worksheet' x='400' y='0' w='400' h='300' />
    <zone id='3' name='[sales.ds].[Region]' field='[sales.ds].[Region]' type='filter' x='0' y='300' w='200' h='80' />
    <zone id='4' name='[budget.ds].[Region]' field='[budget.ds].[Region]' type='filter' x='200' y='300' w='200' h='80' />
  </zones></dashboard></dashboards>
</workbook>""",
        encoding="utf-8",
    )

    bundle = compile_source_ast(import_tableau(twb))
    plan = RenderPlan.from_dict(bundle.render_plan.body)
    queries = {visual.name: visual.query for visual in plan.visuals if visual.page == "Overview"}

    assert queries["Overview::Sales Sheet"].from_datasource == "sales.ds"
    assert queries["Overview::Budget Sheet"].from_datasource == "budget.ds"
    assert queries["Overview::control_0"].from_datasource == "sales.ds"
    assert queries["Overview::control_1"].from_datasource == "budget.ds"


def test_real_tableau_top_n_set_is_dynamic_not_explicitly_empty() -> None:
    source = Path("Demos/tableau_document_api/shapes-test.twb")
    model = compile_source_ast(import_tableau(source)).semantic_model
    top_n = next(p for p in model.parameters if p.name == "Top Customers by Profit")

    assert top_n.is_set is True
    assert top_n.default_value is None
    assert top_n.data_type is DataType.STRING
