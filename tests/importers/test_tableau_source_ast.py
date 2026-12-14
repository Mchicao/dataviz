
import html
import json
import warnings
import zipfile
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.ast_render_plan import compile_source_ast
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import QuerySpec
from core.contracts.source_ast import SCHEMA_VERSION, NodeKind, SourceAST, SourceNode
from core.importers.tableau import import_tableau

_SAMPLE_TWB_XML = """<?xml version='1.0' encoding='utf-8' ?>
<workbook version='18.1' xmlns:user='http://www.tableausoftware.com/xml/user'>
  <preferences />
  <datasources>
    <datasource name='Parameters' inline='true' version='18.1'>
      <column caption='Top N' datatype='integer' name='[Parameter 1]' param-domain-type='range' value='10'>
        <range min='1' max='50' />
      </column>
    </datasource>
    <datasource caption='Sales Data' inline='true' name='federated.123' version='18.1'>
      <connection class='federated'>
        <named-connections>
          <named-connection name='sqlserver.1'>
            <connection class='sqlserver' server='localhost' />
          </named-connection>
        </named-connections>
        <relation connection='sqlserver.1' name='Orders' table='[dbo].[Orders]' type='table' />
        <relation type='text' name='CustomSQL'>
          SELECT * FROM Orders WHERE Amount &gt; 100
        </relation>
        <connection class='hyper' dbname='Data/Extracts/orders.hyper' />
      </connection>
      <column datatype='integer' name='[OrderID]' role='dimension' type='ordinal' />
      <column datatype='real' name='[Sales]' role='measure' type='quantitative' />
      <column caption='Profit Ratio' datatype='real' name='[Calculation_001]' role='measure' type='quantitative'>
        <calculation class='tableau' formula='[Profit] / [Sales]' />
      </column>
      <filter column='[OrderID]' filter-group='2'>
        <groupfilter function='level-members' level='[OrderID]' />
      </filter>
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Sales Sheet'>
      <style>
        <format attr='border-style' value='none' />
      </style>
      <table>
        <view>
          <datasource-dependencies datasource='federated.123' />
          <rows>[federated.123].[Sales]</rows>
          <cols>[federated.123].[OrderID]</cols>
        </view>
        <panes>
          <pane id='1' mark-class='bar'>
            <mark class='bar' />
            <encodings><color column='[federated.123].[OrderID]' /></encodings>
          </pane>
        </panes>
        <forecast-specification auto-forecast-agg='true'
          band-confidence-level='95.000000' enabled='true'
          fill-type='fill-missing' ignore-last='1'
          model-type='auto-season' range-type='auto'
          show-prediction-bands='true' />
      </table>
      <filter column='[Sales]' />
    </worksheet>
  </worksheets>
  <dashboards>
    <dashboard name='Sales Dashboard'>
      <style />
      <zones>
        <zone id='1' type='layout-basic' x='0' y='0' w='1000' h='800'>
          <zone id='2' name='Sales Sheet' type='worksheet' x='0' y='0' w='500' h='800' />
          <zone id='3' name='[federated.123].[OrderID]' type='filter' x='500' y='0' w='200' h='100' />
        </zone>
      </zones>
      <actions>
        <action name='FilterAction1' type='filter'>
          <source sheet='Sales Sheet' />
        </action>
      </actions>
    </dashboard>
  </dashboards>
  <actions>
    <action name='GlobalAction' type='highlight' />
  </actions>
</workbook>
"""


@pytest.fixture(scope="module")
def ast_doc(tmp_path_factory: pytest.TempPathFactory) -> SourceAST:
    file_path = tmp_path_factory.mktemp("tableau") / "test_workbook.twb"
    file_path.write_text(_SAMPLE_TWB_XML, encoding="utf-8")
    return import_tableau(file_path)


@pytest.fixture
def twbx_file(tmp_path: Path) -> Path:
    file_path = tmp_path / "test_workbook.twbx"
    with zipfile.ZipFile(file_path, "w") as zf:
        zf.writestr("test_workbook.twb", _SAMPLE_TWB_XML)
    return file_path


def test_import_tableau_marks_identity_set_as_source_security_policy(tmp_path: Path) -> None:
    path = tmp_path / "rls.twb"
    path.write_text(
        """<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>
        <datasources><datasource name='Sales'>
          <column name='[Region]' datatype='string' role='dimension'/>
          <group name='[RLS User Filter]' user:ui-builder='identity-set'>
            <groupfilter function='intersection'>
              <groupfilter function='level-members' level='[Region]'/>
              <groupfilter expression="ISMEMBEROF('Managers')" function='filter'>
                <groupfilter function='member' level='[Region]' member='&quot;West&quot;'/>
              </groupfilter>
            </groupfilter>
          </group>
        </datasource></datasources>
        </workbook>""",
        encoding="utf-8",
    )

    doc = import_tableau(path)
    policy = next(
        child
        for datasource in doc.root.children
        if datasource.kind is NodeKind.DATASOURCE
        for child in datasource.children
        if child.name == "[RLS User Filter]"
    )
    assert policy.kind is NodeKind.PARAMETER
    assert policy.origin_tag == "set"
    assert policy.attributes["security_policy"] is True
    assert policy.attributes["security_kind"] == "tableau_identity_set"
    assert policy.attributes["requires_manual_review"] is True
    assert policy.attributes["security_expressions"] == ["ISMEMBEROF('Managers')"]


def test_import_tableau_twb_basic(ast_doc: SourceAST) -> None:
    assert isinstance(ast_doc, SourceAST)
    assert ast_doc.schema_version == SCHEMA_VERSION
    assert ast_doc.origin_kind == OriginKind.TABLEAU
    assert ast_doc.provenance is not None
    assert ast_doc.provenance.origin == OriginKind.TABLEAU
    assert ast_doc.root.kind == NodeKind.DOCUMENT
    ast_doc.validate()


def test_import_tableau_twbx_basic(twbx_file: Path) -> None:
    ast_doc = import_tableau(twbx_file)
    assert isinstance(ast_doc, SourceAST)
    assert ast_doc.schema_version == SCHEMA_VERSION
    assert ast_doc.origin_kind == OriginKind.TABLEAU
    ast_doc.validate()


def test_import_tableau_missing_file() -> None:
    with pytest.raises(FileNotFoundError):
        import_tableau("non_existent_file.twb")


def test_preserves_datasources_and_parameters(ast_doc: SourceAST) -> None:
    datasources = [c for c in ast_doc.root.children if c.kind == NodeKind.DATASOURCE]
    assert len(datasources) == 2

    param_ds = next(ds for ds in datasources if ds.name == "Parameters")
    params = [c for c in param_ds.children if c.kind == NodeKind.PARAMETER]
    assert len(params) == 1
    assert params[0].name == "[Parameter 1]"
    assert params[0].attributes["caption"] == "Top N"

    sales_ds = next(ds for ds in datasources if ds.name == "federated.123")
    assert sales_ds.attributes["packaged_files"] == ["Data/Extracts/orders.hyper"]
    assert sales_ds.attributes["federation"] == {"kind": "table", "name": "Orders"}
    fields = [c for c in sales_ds.children if c.kind == NodeKind.FIELD]
    assert any(f.name == "[OrderID]" for f in fields)
    assert any(f.name == "[Sales]" for f in fields)


def test_preserves_relations_and_custom_sql(ast_doc: SourceAST) -> None:
    sales_ds = next(c for c in ast_doc.root.children if c.name == "federated.123")

    def collect_relationships(node: SourceNode) -> list[SourceNode]:
        res = []
        if node.kind == NodeKind.RELATIONSHIP:
            res.append(node)
        for child in node.children:
            res.extend(collect_relationships(child))
        return res

    all_rels = collect_relationships(sales_ds)
    assert len(all_rels) >= 2
    sql_rel = next(r for r in all_rels if r.name == "CustomSQL")
    assert "SELECT * FROM Orders" in sql_rel.attributes.get("text", "")


def test_preserves_nested_three_table_federation_spec(tmp_path: Path) -> None:
    twb = tmp_path / "nested-join.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='Nested'>
        <connection class='excel-direct' filename='Data/nested.xlsx'>
          <relation type='join' join='inner'>
            <relation type='join' join='inner'>
              <relation type='table' name='A' table='[A$]'/>
              <relation type='table' name='B' table='[B$]'/>
              <clause type='join'><expression op='='>
                <expression op='[A].[b_id]'/>
                <expression op='[B].[id]'/>
              </expression></clause>
            </relation>
            <relation type='table' name='C' table='[C$]'/>
            <clause type='join'><expression op='='>
              <expression op='[B].[id]'/>
              <expression op='[C].[id]'/>
            </expression></clause>
          </relation>
        </connection>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    ast_doc = import_tableau(twb)
    datasource = next(node for node in ast_doc.root.children if node.name == "Nested")

    assert datasource.attributes["federation"] == {
        "kind": "join",
        "join": "inner",
        "left": {
            "kind": "join",
            "join": "inner",
            "left": {"kind": "table", "name": "A"},
            "right": {"kind": "table", "name": "B"},
            "left_table": "A",
            "left_field": "b_id",
            "right_table": "B",
            "right_field": "id",
        },
        "right": {"kind": "table", "name": "C"},
        "left_table": "B",
        "left_field": "id",
        "right_table": "C",
        "right_field": "id",
    }


def test_preserves_calculations(ast_doc: SourceAST) -> None:
    sales_ds = next(c for c in ast_doc.root.children if c.name == "federated.123")
    calcs = [c for c in sales_ds.children if c.kind == NodeKind.CALCULATION]
    assert len(calcs) == 1
    calc = calcs[0]
    assert calc.name == "[Calculation_001]"
    assert calc.attributes["formula"] == "[Profit] / [Sales]"


def test_preserves_table_calc_ordering_metadata(tmp_path: Path) -> None:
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
        </column>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    ast_doc = import_tableau(twb)
    datasource = next(node for node in ast_doc.root.children if node.name == "employees")
    calculation = next(node for node in datasource.children if node.name == "[Size Calc]")

    assert calculation.attributes["table_calc"] == {
        "ordering_type": "Field",
        "order_fields": ["EmployeeId", "EmployeeName", "ManagerId"],
    }


def test_preserves_worksheets_marks_shelves_and_filters(ast_doc: SourceAST) -> None:
    pages = [
        c for c in ast_doc.root.children if c.kind == NodeKind.PAGE and c.origin_tag == "worksheet"
    ]
    assert len(pages) == 1
    ws = pages[0]
    assert ws.name == "Sales Sheet"

    marks = [c for c in ws.children if c.kind == NodeKind.VISUAL]
    assert len(marks) == 1
    assert marks[0].name == "bar"
    assert ws.attributes["rows"] == ["Sales"]
    assert ws.attributes["columns"] == ["OrderID"]
    assert ws.attributes["datasources"] == ["federated.123"]
    assert ws.attributes["encodings"] == {"color": ["OrderID"]}

    shelves = [c for c in ws.children if c.kind == NodeKind.LAYOUT_ZONE and c.origin_tag == "shelf"]
    assert len(shelves) == 2
    assert any(s.name == "rows" for s in shelves)
    assert any(s.name == "cols" for s in shelves)

    filters = [c for c in ws.children if c.kind == NodeKind.FILTER]
    assert len(filters) == 1
    assert filters[0].name == "[Sales]"

_NAMESPACED_LEAF_TWB_XML = """<?xml version='1.0' encoding='utf-8' ?>
<workbook version='18.1' xmlns='http://www.tableausoftware.com/xml/workbook'>
  <datasources>
    <datasource name='orders' inline='true'>
      <column name='[A]' datatype='real' role='measure' />
      <column name='[B]' datatype='real' role='measure' />
      <column caption='Ratio' name='[Ratio]' datatype='real' role='measure'>
        <calculation class='tableau' formula='[A] / [B]' />
      </column>
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Leaf Sheet'>
      <table>
        <view>
          <datasource-dependencies datasource='orders' />
        </view>
        <panes>
          <pane>
            <mark class='line' />
            <encodings><color column='[A]' /></encodings>
          </pane>
        </panes>
      </table>
    </worksheet>
  </worksheets>
</workbook>
"""


def test_namespaced_workbook_preserves_empty_leaf_metadata(tmp_path: Path) -> None:
    twb = tmp_path / "namespaced_leaves.twb"
    twb.write_text(_NAMESPACED_LEAF_TWB_XML, encoding="utf-8")

    with warnings.catch_warnings():
        warnings.simplefilter("error", DeprecationWarning)
        ast_doc = import_tableau(twb)

    datasource = next(c for c in ast_doc.root.children if c.kind is NodeKind.DATASOURCE)
    calc = next(c for c in datasource.children if c.name == "[Ratio]")
    assert calc.kind is NodeKind.CALCULATION
    assert calc.attributes["formula"] == "[A] / [B]"

    worksheet = next(
        c
        for c in ast_doc.root.children
        if c.kind is NodeKind.PAGE and c.origin_tag == "worksheet"
    )
    marks = [c for c in worksheet.children if c.kind is NodeKind.VISUAL]
    assert [m.name for m in marks] == ["line"]
    assert worksheet.attributes["datasources"] == ["orders"]
    assert worksheet.attributes["encodings"] == {"color": ["A"]}


def test_empty_mark_leaf_keeps_declared_class(tmp_path: Path) -> None:
    twb = tmp_path / "mark_leaf.twb"
    twb.write_text(
        """<workbook><worksheets><worksheet name='Leaf Sheet'><table>
        <panes><pane><mark class='line' /></pane></panes>
        </table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    worksheet = next(
        node for node in import_tableau(twb).root.children if node.name == "Leaf Sheet"
    )
    mark = next(child for child in worksheet.children if child.kind is NodeKind.VISUAL)
    assert mark.name == "line"


def test_preserves_formatted_worksheet_title_and_expands_sheet_placeholder(
    tmp_path: Path,
) -> None:
    twb = tmp_path / "worksheet-title.twb"
    twb.write_text(
        """<workbook><worksheets><worksheet name='Source Sheet'>
        <layout-options><title><formatted-text>
        <run>&lt;Sheet Name&gt;</run><run> - Hide me!</run>
        </formatted-text></title></layout-options>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    worksheet = next(
        node for node in import_tableau(twb).root.children if node.name == "Source Sheet"
    )
    assert worksheet.attributes["title"] == "Source Sheet - Hide me!"


def test_normalizes_wildcard_filter_without_treating_it_as_all(tmp_path: Path) -> None:
    twb = tmp_path / "wildcard.twb"
    twb.write_text(
        """<workbook><worksheets><worksheet name='W'><filter column='[Product]'>
        <groupfilter function='filter' expression='NOT STARTSWITH([Product],&quot;test-&quot;)' />
        </filter></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )
    worksheet = next(node for node in import_tableau(twb).root.children if node.name == "W")
    wildcard = next(node for node in worksheet.children if node.kind == NodeKind.FILTER)
    assert wildcard.attributes["filter_kind"] == "wildcard"
    assert wildcard.attributes["operator"] == "not_starts_with"
    assert wildcard.attributes["values"] == ["test-"]


@pytest.mark.parametrize(
    ("expression", "expected_pattern"),
    [
        ('CONTAINS([Product], "red") OR CONTAINS([Product], "blue")', None),
        ('CONTAINS([Product], "red") AND ENDSWITH([Product], "blue")', None),
        ('CONTAINS([Product]), "red")', None),
        ('CONTAINS(STR([Product], "red")', None),
        ('(CONTAINS([Product], "red")', None),
        ('CONTAINS([Product], "red")', "red"),
        ('(CONTAINS(STR([Product]), "red"))', "red"),
        (r'CONTAINS([Product], "say \"red\"")', 'say "red"'),
        ("CONTAINS([Product], 'it\\'s red')", "it's red"),
        (r"CONTAINS([Product], 'C:\\Temp')", r"C:\Temp"),
        ('CONTAINS([Product], "&quot;")', "&quot;"),
    ],
)
def test_wildcard_normalization_preserves_literals_and_rejects_compound_expressions(
    tmp_path: Path, expression: str, expected_pattern: str | None
) -> None:
    twb = tmp_path / "wildcard-expression.twb"
    twb.write_text(
        f"""<workbook><worksheets><worksheet name='W'><filter column='[Product]'>
        <groupfilter function='filter' expression='{html.escape(expression, quote=True)}'/>
        </filter></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    source_ast = import_tableau(twb)
    wildcard = next(
        node for node in source_ast.root.children[0].children if node.kind is NodeKind.FILTER
    )
    capability = compile_source_ast(source_ast).capability_report.capabilities_for("filter")[0]
    assert wildcard.raw_payload is not None
    assert wildcard.raw_payload["children"][0]["attrib"]["expression"] == expression
    if expected_pattern is None:
        assert capability.status.value == "unsupported"
        assert "unparseable wildcard" in capability.reason
        assert "operator" not in wildcard.attributes
        assert "values" not in wildcard.attributes
    else:
        assert capability.status.value == "supported"
        assert wildcard.attributes["operator"] == "contains"
        assert wildcard.attributes["values"] == [expected_pattern]


def test_mixed_qualified_field_references_preserve_all_query_groups(tmp_path: Path) -> None:
    twb = tmp_path / "mixed-field-references.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='orders'>
        <column name='[Category]' datatype='string' role='dimension'/>
        <column name='[Region]' datatype='string' role='dimension'/>
        <column name='[Segment]' datatype='string' role='dimension'/>
        <column name='[Sales]' datatype='real' role='measure'/>
        </datasource></datasources><worksheets><worksheet name='W'><table>
        <view><datasource-dependencies datasource='orders'/></view>
        <cols>[Category] / [orders].[Region] / [Segment] / [orders].[Region]</cols>
        <rows>[orders].[Sales]</rows>
        <panes><pane mark-class='bar'><encodings>
        <label column='[Category] + [orders].[Region] + [Segment]'/>
        </encodings></pane></panes>
        </table></worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    source_ast = import_tableau(twb)
    worksheet = next(node for node in source_ast.root.children if node.name == "W")
    assert worksheet.attributes["columns"] == ["Category", "Region", "Segment"]
    assert worksheet.attributes["encodings"] == {"label": ["Category", "Region", "Segment"]}
    compilation = compile_source_ast(source_ast)
    visual = compilation.render_plan.body["visuals"][0]
    assert [group["name"] for group in visual["query"]["group_by"]] == [
        "Category",
        "Region",
        "Segment",
    ]
    records = [
        {"Category": "A", "Region": "North", "Segment": "Retail", "Sales": 10},
        {"Category": "B", "Region": "North", "Segment": "Retail", "Sales": 20},
        {"Category": "B", "Region": "North", "Segment": "Business", "Sales": 30},
    ]
    result = QueryExecutor(model=compilation.semantic_model).execute(
        QuerySpec.from_dict(visual["query"]), Dataset.from_records("orders", records)
    )
    assert list(result.rows) == records


def test_preserves_dashboards_zones_actions_and_formatting(ast_doc: SourceAST) -> None:
    dashboards = [
        c for c in ast_doc.root.children if c.kind == NodeKind.PAGE and c.origin_tag == "dashboard"
    ]
    assert len(dashboards) == 1
    db = dashboards[0]
    assert db.name == "Sales Dashboard"

    zones = [c for c in db.children if c.kind == NodeKind.LAYOUT_ZONE]
    assert len(zones) == 1
    root_zone = zones[0]
    assert root_zone.attributes["id"] == "1"
    assert len(root_zone.children) == 2
    assert root_zone.children[0].name == "Sales Sheet"
    assert db.attributes["controls"] == [
        {
            "field": "OrderID",
            "datasource": "federated.123",
            "title": "OrderID",
            "type": "filter",
            "layout": {
                "x": 500.0,
                "y": 0.0,
                "width": 200.0,
                "height": 100.0,
                "z_index": 0,
                "layout_mode": "tiled",
            },
        }
    ]

    actions = [c for c in db.children if c.origin_tag == "action"]
    assert len(actions) == 1
    assert actions[0].name == "FilterAction1"
    assert actions[0].attributes["source_worksheet"] == "Sales Sheet"

    global_actions = [c for c in ast_doc.root.children if c.origin_tag == "action"]
    assert [action.name for action in global_actions] == ["GlobalAction"]


def test_preserves_unknowns(ast_doc: SourceAST) -> None:
    unknowns = [c for c in ast_doc.root.children if c.kind == NodeKind.UNKNOWN]
    assert any(u.origin_tag == "preferences" for u in unknowns)
    pref_node = next(u for u in unknowns if u.origin_tag == "preferences")
    assert pref_node.raw_payload is not None
    assert pref_node.raw_payload["tag"] == "preferences"


def test_preserves_normalized_forecast_contract(ast_doc: SourceAST) -> None:
    worksheet = next(
        node
        for node in ast_doc.root.children
        if node.kind == NodeKind.PAGE and node.origin_tag == "worksheet"
    )
    forecast = next(node for node in worksheet.children if node.kind == NodeKind.FORECAST)

    assert forecast.attributes == {
        "enabled": True,
        "confidence_level": 95.0,
        "fill_missing": True,
        "ignore_last": 1,
        "model_family": "auto-season",
        "range": "auto",
        "prediction_intervals": True,
        "aggregate_before_fit": True,
        "period": "month",
    }
    assert forecast.raw_payload == {
        "tag": "forecast-specification",
        "attrib": {
            "auto-forecast-agg": "true",
            "band-confidence-level": "95.000000",
            "enabled": "true",
            "fill-type": "fill-missing",
            "ignore-last": "1",
            "model-type": "auto-season",
            "range-type": "auto",
            "show-prediction-bands": "true",
        },
    }


def test_ast_json_roundtrip(ast_doc: SourceAST) -> None:
    json_text = ast_doc.to_json()
    reconstructed = SourceAST.from_json(json_text)
    assert reconstructed == ast_doc

_PLACEHOLDER_SHELVES_TWB_XML = """<?xml version='1.0' encoding='utf-8' ?>
<workbook version='18.1' xmlns:user='http://www.tableausoftware.com/xml/user'>
  <datasources>
    <datasource caption='Sales Data' inline='true' name='federated.1' version='18.1'>
      <column datatype='string' name='[Category]' role='dimension' type='nominal' />
      <column datatype='real' name='[Sales]' role='measure' type='quantitative' />
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Placeholder Sheet'>
      <table>
        <view>
          <rows></rows>
          <cols></cols>
        </view>
        <rows>[federated.1].[Sales]</rows>
        <cols>[federated.1].[Category]</cols>
        <panes>
          <pane id='1' mark-class='bar'>
            <mark class='bar' />
            <encodings><color column='[federated.1].[Category]' /></encodings>
          </pane>
        </panes>
      </table>
    </worksheet>
  </worksheets>
</workbook>
"""


def test_resolves_real_shelf_when_empty_placeholder_present(tmp_path: Path) -> None:
    twb = tmp_path / "placeholder_shelves.twb"
    twb.write_text(_PLACEHOLDER_SHELVES_TWB_XML, encoding="utf-8")

    ast_doc = import_tableau(twb)
    ws = next(
        c for c in ast_doc.root.children if c.kind == NodeKind.PAGE and c.origin_tag == "worksheet"
    )

    assert ws.attributes["rows"] == ["Sales"]
    assert ws.attributes["columns"] == ["Category"]
    assert ws.attributes["encodings"] == {"color": ["Category"]}

_DASHBOARD_CONTROLS_TWB_XML = """<?xml version='1.0' encoding='utf-8' ?>
<workbook version='18.1' xmlns:user='http://www.tableausoftware.com/xml/user'>
  <datasources>
    <datasource name='Parameters' inline='true' version='18.1'>
      <column caption='Top N' datatype='integer' name='[Parameter 1]' param-domain-type='range' value='10' />
    </datasource>
    <datasource caption='Sales Data' inline='true' name='federated.1' version='18.1'>
      <column datatype='string' name='[Category]' role='dimension' type='nominal' />
    </datasource>
  </datasources>
  <worksheets>
    <worksheet name='Ctrl Sheet'>
      <table>
        <view><rows>[federated.1].[Category]</rows></view>
        <panes><pane id='1' mark-class='bar'><mark class='bar' /></pane></panes>
      </table>
    </worksheet>
  </worksheets>
  <dashboards>
    <dashboard name='Ctrl Dashboard'>
      <zones>
        <zone id='1' type='layout-basic' x='0' y='0' w='1000' h='800'>
          <zone id='2' name='Ctrl Sheet' type='worksheet' x='0' y='0' w='500' h='800' />
          <zone id='3' name='[Parameter 1]' param='[Parameter 1]' type='paramctrl' x='500' y='0' w='200' h='100' />
          <zone id='4' name='[federated.1].[Category]' field='[federated.1].[Category]' type='filter' x='500' y='100' w='200' h='100' />
        </zone>
      </zones>
    </dashboard>
  </dashboards>
</workbook>
"""


def test_classifies_dashboard_field_and_parameter_controls(tmp_path: Path) -> None:
    twb = tmp_path / "dashboard_controls.twb"
    twb.write_text(_DASHBOARD_CONTROLS_TWB_XML, encoding="utf-8")

    ast_doc = import_tableau(twb)
    db = next(
        c for c in ast_doc.root.children if c.kind == NodeKind.PAGE and c.origin_tag == "dashboard"
    )

    controls = db.attributes["controls"]
    assert len(controls) == 2

    param_control = next(c for c in controls if "parameter" in c)
    field_control = next(c for c in controls if "field" in c)

    assert param_control["parameter"] == "Parameter 1"
    assert param_control["type"] == "paramctrl"
    assert field_control["field"] == "Category"
    assert field_control["datasource"] == "federated.1"
    assert field_control["type"] == "filter"
    assert field_control["layout"]["width"] == 200.0


def test_normalizes_ranges_exclusions_and_preserves_advanced_filters(tmp_path: Path) -> None:
    twb = tmp_path / "advanced_filters.twb"
    twb.write_text(
        """<workbook xmlns:user='urn:user'><worksheets><worksheet name='W'>
        <filter class='quantitative' column='[Sales]'><range from='100' to='500' /></filter>
        <filter column='[Region]'>
          <groupfilter function='member' member='&quot;North&quot;' user:ui-enumeration='exclusive' />
        </filter>
        <filter class='relative-date' column='[Order Date]' first-period='-2'
                last-period='0' period-type-v2='month' />
        <filter column='[Customer]'>
          <groupfilter function='end' end='top' count='10' units='records'>
            <groupfilter function='order' direction='DESC' expression='SUM([Profit])' />
          </groupfilter>
        </filter>
        </worksheet></worksheets></workbook>""",
        encoding="utf-8",
    )

    filters = [
        child
        for child in import_tableau(twb).root.children[0].children
        if child.kind == NodeKind.FILTER
    ]
    by_name = {item.name: item.attributes for item in filters}

    assert by_name["[Sales]"]["operator"] == "between"
    assert by_name["[Sales]"]["values"] == [100, 500]
    assert by_name["[Region]"]["operator"] == "ne"
    assert by_name["[Region]"]["values"] == ["North"]
    assert by_name["[Order Date]"]["relative_date"] == {
        "first_period": "-2",
        "last_period": "0",
        "period": "month",
    }
    assert by_name["[Order Date]"]["manual_reason"] == "relative-date execution pending"
    assert by_name["[Customer]"]["top_n"] == {
        "end": "top",
        "count": 10,
        "units": "records",
        "direction": "desc",
        "expression": "SUM([Profit])",
    }
    assert by_name["[Customer]"]["manual_reason"] == "top_n execution pending"


def test_preserves_tableau_drill_paths(tmp_path: Path) -> None:
    twb = tmp_path / "drill-paths.twb"
    twb.write_text(
        """<workbook><datasources><datasource name='Orders'>
        <column name='[Category]' /><column name='[Sub-Category]' />
        <drill-paths><drill-path name='Product'>
          <field>[Category]</field><field>[Sub-Category]</field>
        </drill-path></drill-paths>
        </datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    datasource = next(node for node in import_tableau(twb).root.children if node.name == "Orders")
    assert datasource.attributes["drill_paths"] == [
        {"name": "Product", "levels": ["Category", "Sub-Category"]}
    ]


def test_preserves_hierarchy_navigator_extension_config(tmp_path: Path) -> None:
    twb = tmp_path / "hierarchy-extension.twb"
    config = {
        "type": "recursive",
        "parameters": {
            "childId": "Example 2 ID",
            "childIdEnabled": True,
            "childLabel": "Example 2 Name",
            "childLabelEnabled": True,
            "fields": [],
            "level": "Level Param",
        },
        "worksheet": {
            "name": "Hierarchy Source",
            "childId": "Employee Id",
            "childLabel": "Employee Name",
            "parentId": "Manager Id",
            "enableMarkSelection": True,
            "filter": "",
            "filterEnabled": False,
        },
    }
    encoded = html.escape(json.dumps(config), quote=True)
    twb.write_text(
        f"""<workbook><dashboards><dashboard name='Navigate'>
        <zones><zone id='1' type='dashboard-object' x='5000' y='10000' w='40000' h='60000'>
          <add-in add-in-id='com.tableau.extensions.hierarchynavigatorparameter'
                  extension-url='https://example.test/hierarchynavigator.html'
                  instance-id='ABC123'>
            <instance-settings><setting key='data' value='{encoded}' /></instance-settings>
          </add-in>
        </zone></zones>
        </dashboard></dashboards></workbook>""",
        encoding="utf-8",
    )

    dashboard = next(node for node in import_tableau(twb).root.children if node.name == "Navigate")
    assert dashboard.attributes["hierarchy_navigators"] == [
        {"instance_id": "ABC123", "config": config, "geometry": {"x": "5000", "y": "10000", "w": "40000", "h": "60000", "id": "1", "type": "dashboard-object"}}
    ]
