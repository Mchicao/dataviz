from __future__ import annotations

import logging
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

from core import rust_tableau_parser as bridge
from core.rust_binary import workspace_binary
from core.tableau_parser import TableauReader
from core.twbx_extractor import cleanup_temp_dir, extract_twb_from_twbx

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-tableau-parser")
LOGGER = "core.rust_tableau_parser"

DATASOURCES = (
    "<datasources>"
    '<datasource name="Parameters" hasconnection="false">'
    '<column name="[Parameter 1]" caption="Top N" datatype="integer" value="10" '
    'param-domain-type="list" role="measure">'
    '<aliases><alias key="10" value="Ten" /><alias key="20" value="Twenty" /></aliases>'
    "</column></datasource>"
    '<datasource name="ds" caption="Orders">'
    '<connection class="sqlserver" server="srv" dbname="sales" schema="">'
    '<relation type="table" name="Orders" table="[dbo].[Orders$]" /></connection>'
    '<column name="[:Measure Names]" role="dimension" datatype="string">'
    '<aliases><alias key="[ds].[sum:Sales:qk]" value="Revenue" /></aliases></column>'
    "</datasource>"
    '<datasource name="sql" caption="SQL Source">'
    '<connection class="federated"><relation type="text" name="Custom SQL Query">'
    "SELECT 1&#13;&#10;FROM t</relation></connection></datasource>"
    '<datasource xmlns:user="urn:user" user:caption="Wrong" name="sales_table" />'
    "</datasources>"
)

SALES = (
    '<worksheet name="Sales"><layout-options><title><formatted-text>'
    "<run>&lt;Sheet Name&gt; for </run><run>&lt;[Parameters].[Parameter 1]&gt;</run>"
    "<run>Æ </run><run>&lt;[ds].[none:Region:nk]&gt;</run>"
    "</formatted-text></title></layout-options>"
    '<style><style-rule element="quick-filter">'
    '<format attr="title" field="[ds].[yr:Order Date:ok]" value="Year of Order:" />'
    "</style-rule></style>"
    '<table><view><datasources><datasource caption="Orders" name="ds" /></datasources>'
    '<datasource-dependencies datasource="ds">'
    '<column name="[Category]" caption="Product Category" role="dimension" datatype="string" />'
    '<column name="[Sales]" role="measure" datatype="real" />'
    '<column name="[Profit]" role="measure" datatype="real" />'
    '<column name="[Order Date]" role="dimension" datatype="date" />'
    "</datasource-dependencies>"
    '<datasource-dependencies datasource="Parameters">'
    '<column name="[Parameter 1]" param-domain-type="list" value="10" datatype="integer">'
    '<aliases><alias key="10" value="Ten" /></aliases></column>'
    "</datasource-dependencies>"
    '<filter class="categorical" column="[ds].[none:Category:nk]">'
    '<groupfilter function="except"><groupfilter function="member" member="&quot;Tech&quot;" />'
    "</groupfilter></filter>"
    '<filter class="categorical" column="[ds].[none:Region:nk]">'
    '<groupfilter function="member" member="&quot;West&quot;" /></filter>'
    '<filter class="quantitative" column="[ds].[none:Order Date:qk]" context="true">'
    '<range from="#2024-01-01#" to="#2024-12-31#" /></filter>'
    '<filter class="quantitative" column="[ds].[sum:Sales:qk]"><range from="0" to="100" />'
    "</filter>"
    '<shelf-sorts><shelf-sort direction="desc" measure-to-sort-by="[ds].[sum:Sales:qk]" />'
    "</shelf-sorts></view>"
    '<panes><pane><mark class="Bar" /><encodings>'
    '<color column="[ds].[none:Category:nk]" /><text column="[ds].[sum:Sales:qk]" />'
    '<tooltip column="[ds].[sum:Profit:qk]" /><size columns="" />'
    "</encodings></pane></panes>"
    "<rows>[ds].[none:Category:nk]</rows><cols>[ds].[sum:Sales:qk]</cols>"
    "</table></worksheet>"
)

MEASURE_TABLE = (
    '<worksheet name="Measure Table"><table><view>'
    '<datasource-dependencies datasource="ds">'
    '<column name="[Label]" role="dimension" datatype="string" />'
    '<column name="[A]" role="measure" datatype="real" />'
    '<column name="[B]" role="measure" datatype="real" />'
    '<column-instance column="[Label]" derivation="None" name="[none:Label:nk]" />'
    '<column-instance column="[A]" derivation="Sum" name="[sum:A:qk]" />'
    '<column-instance column="[B]" derivation="Sum" name="[sum:B:qk]" />'
    "</datasource-dependencies>"
    '<manual-sort column="[ds].[:Measure Names]"><dictionary>'
    "<bucket>&quot;[ds].[sum:B:qk]&quot;</bucket><bucket>&quot;[ds].[sum:A:qk]&quot;</bucket>"
    "</dictionary></manual-sort></view>"
    '<panes><pane><mark class="Automatic" /><encodings>'
    '<text column="[ds].[Multiple Values]" /></encodings></pane></panes>'
    "<rows>[ds].[none:Label:nk]</rows><cols>[ds].[:Measure Names]</cols>"
    "</table></worksheet>"
)

TREND = (
    '<worksheet name="Trend"><table><view><datasource-dependencies datasource="ds">'
    '<column name="[Order Date]" role="dimension" datatype="date" />'
    '<column name="[Sales]" role="measure" datatype="real" />'
    "</datasource-dependencies></view>"
    '<panes><pane><mark class="Line" /></pane></panes>'
    "<rows>[ds].[sum:Sales:qk]</rows>"
    "<cols>([ds].[yr:Order Date:ok] / [ds].[mn:Order Date:ok])</cols>"
    "</table></worksheet>"
)

OTHER_SHEETS = (
    '<worksheet name="Note"><layout-options><title><formatted-text><run>Read me</run>'
    "</formatted-text></title></layout-options>"
    '<table><panes><pane><mark class="Automatic" /></pane></panes></table></worksheet>'
    '<worksheet name="Tooltip Sales"><table><panes><pane><mark class="Bar" /></pane>'
    "</panes></table></worksheet>"
    '<worksheet name="Hidden" hidden="true"><table><panes><pane><mark class="Bar" /></pane>'
    "</panes></table></worksheet>"
    '<worksheet name="Loose"><table><panes><pane><mark class="Circle" /></pane></panes>'
    "<rows>[ds].[none:Category:nk]</rows></table></worksheet>"
)

DASHBOARDS = (
    "<dashboards>"
    '<dashboard name="Main"><layout-options><title><formatted-text>'
    "<run>&lt;Sheet Name&gt;</run><run>Æ </run><run>* Source</run>"
    "</formatted-text></title></layout-options><zones>"
    '<zone type-v2="layout-basic" x="0" y="0" w="1000" h="800">'
    '<zone name="Sales" x="10.7" y="20" w="400" h="300" z-order="5" floating="TRUE" />'
    '<zone name="Measure Table" x="0" y="0" w="0" h="100" show-title="false" />'
    '<zone name="Sales" type-v2="legend" x="1" y="1" w="1" h="1" />'
    '<zone name="Sales" type-v2="filter" param="[ds].[none:ship_mode:nk]" '
    'x="5" y="5" w="100" h="30" />'
    '<zone name="Sales" type-v2="filter" param="[ds].[yr:Order Date:ok]" '
    'x="5" y="40" w="100" h="30" />'
    '<zone type-v2="paramctrl" param="[Parameters].[Parameter 1]" x="5" y="80" w="100" '
    'h="30"><formatted-text><run>Pick <bold>N</bold> now</run></formatted-text></zone>'
    '<zone type-v2="web" param=" https://example.com/x " x="600" y="0" w="200" h="200" />'
    '<zone type-v2="title" x="0" y="0" w="1000" h="40" />'
    "</zone></zones></dashboard>"
    '<dashboard name="Second"><zones><zone name="Trend" x="0" y="0" w="10" h="10" z="2" />'
    "</zones></dashboard>"
    "</dashboards>"
)

WORKBOOK = (
    "<?xml version='1.0' encoding='utf-8' ?>"
    '<workbook xmlns:user="urn:user">'
    + DATASOURCES
    + "<worksheets>"
    + SALES
    + MEASURE_TABLE
    + TREND
    + OTHER_SHEETS
    + "</worksheets>"
    + DASHBOARDS
    + '<shared-views><shared-view name="ds">'
    + '<filter column="[ds].[yr:Order Date:ok]"><groupfilter function="member" member="2024" />'
    + "</filter></shared-view></shared-views>"
    + '<windows><window class="dashboard" name="Second" /><window class="worksheet" name="Sales" />'
    + '<window class="dashboard" name="Main" /></windows>'
    + "</workbook>"
)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release tableau-parser worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _workbook(tmp_path: Path, xml: str = WORKBOOK) -> Path:
    path = tmp_path / "book.twb"
    path.write_text(xml, encoding="utf-8")
    return path


def _operations(reader: TableauReader) -> dict[str, tuple[Callable[[], Any], Callable[[], Any]]]:
    root = reader.root
    return {
        "datasources": (reader._get_datasources_python, reader.get_datasources),
        "detailed": (reader._get_detailed_datasources_python, reader.get_detailed_datasources),
        "structure": (reader._get_dashboards_structure_python, reader.get_dashboards_structure),
        "ir": (reader._get_workbook_ir_python, reader.get_workbook_ir),
        "typed": (reader._get_typed_workbook_ir_python, reader.get_typed_workbook_ir),
        "native_typed": (
            reader._get_typed_workbook_ir_python,
            lambda: bridge.workbook_ir_native(root, typed=True),
        ),
    }


def _comparator(name: str) -> Callable[[Any, Any], bool]:
    return {"datasources": bridge._same_set, "structure": bridge._same_structure}.get(
        name, bridge._same
    )


def _assert_rust_parity(monkeypatch: pytest.MonkeyPatch, reader: TableauReader) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for name, (oracle, dispatched) in _operations(reader).items():
        expected = oracle()
        actual = dispatched()
        assert _comparator(name)(actual, expected), (name, actual, expected)


def test_synthetic_workbook_matches_python_oracle_for_every_operation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    reader = TableauReader(str(_workbook(tmp_path)))
    _assert_rust_parity(monkeypatch, reader)

    ir = reader.get_typed_workbook_ir()
    assert [dashboard.name for dashboard in ir.dashboards] == ["Second", "Main"]
    main = ir.dashboards[1]
    sales_zone = main.zones[0]
    assert (sales_zone.x, sales_zone.z_order, sales_zone.floating) == (10, 5, True)
    assert main.zones[1].layout() is None and main.zones[1].show_title is False
    assert ir.dashboards[0].zones[0].z_order == 2
    assert [control["Tipo"] for control in main.controls] == [
        "categorical_filter",
        "year_filter",
        "parameter",
    ]
    categorical, year, parameter = main.controls
    assert categorical["Titulo"] == "Ship Mode"
    assert (year["Valor"], year["Titulo"]) == (2024, "Year of Order")
    assert parameter["Titulo"] == "Pick N now"
    assert parameter["Opciones"][0] == {"value": "10", "label": "Ten"}
    assert main.objects == [
        {"Tipo": "web", "Url": "https://example.com/x", "Layout": main.objects[0]["Layout"]}
    ]
    assert main.title is not None and main.title["Texto"] == "Main\n* Source"

    sales = sales_zone.worksheet
    assert sales is not None
    assert sales.title_text == "Sales for Ten\nWest"
    assert sales.sort_contract == {"Campo": "Sales", "Direccion": "Descending"}
    assert sales.measures == ["Sales", "Profit"]
    assert sales.encodings == {"color": ["Category"], "text": ["Sales"], "tooltip": ["Profit"]}
    assert sales.field_labels["Sales"] == "Revenue"
    assert [(f["field"], f["kind"], f["operator"]) for f in sales.filters] == [
        ("Category", "categorical", "exclude"),
        ("Region", "categorical", "include"),
        ("Order Date", "date", "include"),
        ("Sales", "range", "include"),
    ]
    measure_table = main.zones[1].worksheet
    assert measure_table is not None
    assert (measure_table.measures, measure_table.visual_type) == (["B", "A"], "text")
    trend = ir.dashboards[0].zones[0].worksheet
    assert trend is not None and trend.columns == ["Order Date Month"]
    assert [sheet["Nombre_Hoja"] for sheet in ir.standalone_worksheets] == ["Note", "Loose"]
    assert ir.standalone_worksheets[0]["Tipo_Visual"] == "textbox"

    connections = reader.get_detailed_datasources()
    orders, sql = connections[0], connections[1]
    assert sql["Query_SQL_Completa"] == "SELECT 1\r\nFROM t"
    assert (orders["Nombre_Tabla_Redshift"], orders["Schema"]) == ("dbo.Orders", "dbo")
    assert connections[-1]["Fuente_Datos_Tableau"] == "Orders"
    assert connections[-1]["Nombre_Tabla_Redshift"] is None
    assert sorted(reader.get_datasources()) == ["Orders", "SQL Source", "sales_table"]


def test_typed_ir_reconstruction_preserves_shared_detail_objects(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    shared_sheet = (
        "<workbook><worksheets>"
        '<worksheet name="S"><table><panes><pane><mark class="Bar" /></pane></panes>'
        "<rows>[ds].[none:Region:nk]</rows></table></worksheet>"
        "</worksheets><dashboards>"
        '<dashboard name="A"><zones><zone name="S" x="0" y="0" w="5" h="5" /></zones></dashboard>'
        '<dashboard name="B"><zones><zone name="S" x="1" y="1" w="5" h="5" /></zones></dashboard>'
        "</dashboards></workbook>"
    )
    reader = TableauReader(str(_workbook(tmp_path, shared_sheet)))
    oracle = reader._get_typed_workbook_ir_python()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    native = reader.get_typed_workbook_ir()
    assert bridge._same(native, oracle)
    for ir in (oracle, native):
        first, second = (dashboard.zones[0].worksheet for dashboard in ir.dashboards)
        assert first is not None and second is not None and first is not second
        assert first.rows == ["Region"]
        assert first.rows is second.rows


def test_twbx_extraction_yields_the_same_ir_as_the_plain_twb(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    twb = _workbook(tmp_path)
    twbx = tmp_path / "book.twbx"
    with zipfile.ZipFile(twbx, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.write(twb, "book.twb")
    with twbx.open("rb") as stream:
        extracted, temp_dir = extract_twb_from_twbx(stream)
    try:
        packaged = TableauReader(extracted)
        plain = TableauReader(str(twb))
        _assert_rust_parity(monkeypatch, packaged)
        assert bridge._same(packaged.get_typed_workbook_ir(), plain.get_typed_workbook_ir())
        assert bridge._same(packaged.get_detailed_worksheets(), plain.get_detailed_worksheets())
    finally:
        cleanup_temp_dir(temp_dir)


def test_direct_worksheet_info_uses_workbook_level_measure_aliases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    reader = TableauReader(str(_workbook(tmp_path)))
    worksheet = reader.root.find(".//worksheet[@name='Sales']")
    mapa = {"ds": "Orders", "Parameters": "Parameters"}
    expected = reader._extract_worksheet_info_python(worksheet, mapa)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    actual = reader._extract_worksheet_info(worksheet, mapa)
    assert bridge._same(actual, expected)
    assert actual is not None and actual["Etiquetas_Campos"]["Sales"] == "Revenue"


@pytest.mark.parametrize(
    ("fragment", "python_error", "reason"),
    [
        (
            '<worksheet name="W"><table><view><datasource-dependencies datasource="o\'brien">'
            '<column name="[X]" role="measure" /></datasource-dependencies></view>'
            '<panes><pane><mark class="Bar" /></pane></panes></table></worksheet>',
            SyntaxError,
            "python_xpath_syntax",
        ),
        (
            '<worksheet name="W"><table><panes><pane><mark class="Bar" /></pane></panes>'
            '</table></worksheet></worksheets><dashboards><dashboard name="D"><zones>'
            '<zone name="W" x="inf" y="0" w="5" h="5" /></zones></dashboard></dashboards>'
            "<worksheets>",
            OverflowError,
            "python_overflow",
        ),
    ],
)
def test_python_crash_paths_fail_closed_in_every_mode(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    fragment: str,
    python_error: type[Exception],
    reason: str,
) -> None:
    xml = f"<workbook><worksheets>{fragment}</worksheets></workbook>"
    reader = TableauReader(str(_workbook(tmp_path, xml)))
    with pytest.raises(python_error):
        reader.get_typed_workbook_ir()
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with pytest.raises(python_error):
        reader.get_typed_workbook_ir()
    assert "rust_tableau_parser status=python_error" in caplog.text
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustTableauParserError, match=reason):
        reader.get_typed_workbook_ir()


def test_modes_with_unavailable_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    reader = TableauReader(str(_workbook(tmp_path)))
    expected = reader._get_typed_workbook_ir_python()
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    assert bridge._same(reader.get_typed_workbook_ir(), expected)
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert bridge._same(reader.get_typed_workbook_ir(), expected)
    assert "rust_tableau_parser status=rejected" in caplog.text
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustTableauParserError, match="does not exist"):
        reader.get_typed_workbook_ir()
    monkeypatch.setenv(bridge.MODE_ENV, "native")
    with pytest.raises(bridge.RustTableauParserError, match="mode must be"):
        reader.get_datasources()


def test_shadow_reports_match_and_mismatch_but_returns_oracle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    reader = TableauReader(str(_workbook(tmp_path)))
    caplog.set_level(logging.INFO, logger=LOGGER)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    reader.get_dashboards_structure()
    assert "rust_tableau_parser status=match" in caplog.text
    caplog.clear()
    monkeypatch.setattr(bridge, "datasources_native", lambda _root: ["Bogus"])
    assert sorted(reader.get_datasources()) == ["Orders", "SQL Source", "sales_table"]
    assert "rust_tableau_parser status=mismatch" in caplog.text


@pytest.mark.parametrize(
    "binary",
    ["", "relative/dataviz-tableau-parser.exe", str(ROOT / "rust" / "tableau-parser")],
)
def test_binary_path_must_be_an_absolute_regular_executable(
    monkeypatch: pytest.MonkeyPatch, binary: str
) -> None:
    monkeypatch.setenv(bridge.BINARY_ENV, binary)
    with pytest.raises(bridge.RustTableauParserError):
        bridge.configured_binary()


@pytest.mark.parametrize(
    ("xml", "reason"),
    [
        ("<workbook><worksheets></workbook>", "malformed_xml"),
        ('<!DOCTYPE w [<!ENTITY x "y">]><workbook>&x;</workbook>', "xml_dtd_forbidden"),
    ],
)
def test_worker_rejects_malformed_and_dtd_documents(xml: str, reason: str) -> None:
    with pytest.raises(bridge.RustTableauParserError, match=reason):
        bridge._execute({"protocol": bridge.PROTOCOL, "op": "datasources", "xml": xml})


def test_worker_rejects_duplicate_request_keys() -> None:
    payload = (
        b'{"protocol":"dataviz.tableau_parser.v1","op":"datasources","xml":"<a/>","xml":"<b/>"}'
    )
    response = bridge.parse_response(bridge._invoke(payload, float("inf")))
    assert response == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }


def test_xml_and_request_budgets_fail_closed_before_spawning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    reader = TableauReader(str(_workbook(tmp_path)))
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    monkeypatch.setattr(bridge, "MAX_XML_BYTES", 1024)
    with pytest.raises(bridge.RustTableauParserError, match="XML exceeds byte budget"):
        bridge.datasources_native(reader.root)
    monkeypatch.setattr(bridge, "MAX_XML_BYTES", 16 * 1024 * 1024)
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 1024)
    with pytest.raises(bridge.RustTableauParserError, match="request budget exceeded"):
        bridge.datasources_native(reader.root)
