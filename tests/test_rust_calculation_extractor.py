from __future__ import annotations

import logging
import subprocess
import zipfile
from pathlib import Path
from typing import Any

import pytest

from core import calculation_extractor, rust_bridge
from core import rust_calculation_extractor as bridge
from core.calculation_extractor import (
    CalculatedField,
    CalculationType,
    ParameterInfo,
    WorkbookCalculations,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-calculation-extractor")
LOGGER = "core.rust_calculation_extractor"
DEMOS = ROOT / "Demos"
SUPERSTORE = DEMOS / "Sample Superstore Dashboard.twbx"

WORKBOOK_XML = (
    "﻿<?xml version='1.0' encoding='utf-8' ?>"
    "<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>"
    "<datasources>"
    "<datasource name='Parameters' caption='Parameters'>"
    "<column name='[Parameter 1]' datatype='integer' caption='Top N'>"
    "<calculation class='tableau' formula='10'/><range min='1' max='20'/></column>"
    "<column name='[Choice]' datatype='string'>"
    "<calculation class='tableau' formula='&quot;a&quot;'/>"
    "<members><member value='&quot;a&quot;'/><member value=''/><member value='\"b\"'/></members>"
    "</column>"
    "<column name='[Parameter 1]' datatype='real'/>"
    "<column name='[]' datatype='real'/>"
    "<column name='[NoCalc]'><calculation/></column>"
    "</datasource>"
    "<datasource name='ds1' caption='Sales'>"
    "<column name='[Calculation_1]' datatype='real' caption='Big'>"
    "<calculation class='tableau' formula='IF [Sales] &amp;gt; [Parameters].[Parameter 1]"
    "&#13;&#10;THEN &amp;apos;x&amp;apos; ELSE 0 END'/></column>"
    "<column name='[Calculation_2]' datatype='real'>"
    "<calculation class='tableau' formula='{ FIXED [Region] : SUM([Sales])}'/></column>"
    "<column name='[Calculation_2]' datatype='real'>"
    "<calculation class='tableau' formula='1'/></column>"
    "<column name='[Bin]' datatype='integer' caption=''>"
    "<calculation class='bin' formula='[Profit]' "
    "size-parameter='[Parameters].[Parameter 1],[Parameters].[Choice], x'/></column>"
    "<column name='[Hidden]' param-domain-type='list'>"
    "<calculation class='tableau' formula='2'/></column>"
    "<column name='[Empty]'><calculation class='tableau' formula=''/></column>"
    "<column name='[Plain]'/>"
    "<column name=''><calculation class='tableau' formula='3'/></column>"
    "<column name='[Win]'><calculation class='tableau' formula='WINDOW_SUM(SUM([Sales]))'/></column>"
    "<column name='[Str]' datatype='string'>"
    "<calculation class='tableau' formula='UPPER([Name]) + &quot;ß&quot;'/></column>"
    "<column name='[Dt]' datatype='date'><calculation formula='TODAY()'/></column>"
    "</datasource>"
    "<datasource name='ds2'>"
    "<column name='[Calculation_1]'><calculation formula='9'/></column>"
    "<column name='[Nested]'><calculation formula='MAX([a])'/></column>"
    "</datasource>"
    "</datasources>"
    "<worksheets>"
    "<worksheet name='Sheet 1'>"
    "<table><view>"
    "<datasource-dependencies datasource='ds1'>"
    "<column name='[Calculation_1]'/><column name='[none:Calculation_2:nk]'/>"
    "<column name='[Longitude (generated)]'/><column name=''/>"
    "</datasource-dependencies>"
    "<groupfilter function='member' member='[Parameters].[Parameter 1]'/>"
    "<groupfilter member='[Parameters].[Choice]' level='[Parameters].[Choice]'/>"
    "<groupfilter function='' member='[Parameters].[Choice]'/>"
    "</view></table>"
    "<note>[Calculation_9] <!-- c -->[Para<![CDATA[meter 1]]>] [ds1] [Sales]</note>"
    "<extra a='[Multiple' b='Values]' c='[ Calculation_7 ]' d='[Sales]'>tail [Win]</extra>"
    "</worksheet>"
    "<worksheet name='Dup'><view>[Calculation_1]</view></worksheet>"
    "<worksheet name='Sheet 2'><extra a='[Latitude (generated)]'/></worksheet>"
    "<worksheet name='Dup'><view>[Bin]</view></worksheet>"
    "<worksheet><view>[Win]</view></worksheet>"
    "</worksheets>"
    "<groupfilter function='top' member='[Parameters].[Parameter 1]'/>"
    "<ns:worksheet xmlns:ns='urn:x' name='Hidden'><ns:v>[Win]</ns:v></ns:worksheet>"
    "</workbook>"
)


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release calculation-extractor worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _force_rust(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")


def _assert_extract_parity(
    monkeypatch: pytest.MonkeyPatch, file_path: Path
) -> WorkbookCalculations:
    expected = calculation_extractor._extract_calculations_python(str(file_path))
    _force_rust(monkeypatch)
    dispatched = calculation_extractor.extract_calculations(str(file_path))
    assert rust_bridge._same(dispatched, expected, True), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_report_parity(monkeypatch: pytest.MonkeyPatch, analysis: WorkbookCalculations) -> str:
    expected = calculation_extractor._generate_calculation_report_python(analysis)
    _force_rust(monkeypatch)
    assert calculation_extractor.generate_calculation_report(analysis) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_mode_rejects_corrupt_analysis_payloads(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twb = tmp_path / "w.twb"
    twb.write_text(WORKBOOK_XML, encoding="utf-8")
    good = bridge._execute(
        {
            "protocol": bridge.PROTOCOL,
            "op": "extract_calculations",
            "file_path": str(twb),
            "xml": WORKBOOK_XML,
        }
    )["analysis"]
    assert bridge._reconstruct_analysis(good, str(twb)).total_calculations == 8

    def mutate(path: tuple[Any, ...], value: Any) -> dict[str, Any]:
        import copy

        payload = copy.deepcopy(good)
        target = payload
        for key in path[:-1]:
            target = target[key]
        target[path[-1]] = value
        return payload

    for payload in (
        mutate(("file_path",), "other"),
        mutate(("calculated_fields", 0, "calc_type"), "bogus"),
        mutate(("calculated_fields", 0, "complexity_score"), True),
        mutate(("calculated_fields", 0, "complexity_score"), 2**70),
        mutate(("calculated_fields", 0, "is_used"), 1),
        mutate(("calculated_fields", 0, "extra"), 1),
        mutate(("parameters", 0, "min_value"), 1),
        mutate(("worksheet_field_usage",), []),
        mutate(("worksheet_field_usage", "Sheet 1"), "x"),
        mutate(("unexpected",), 1),
    ):
        with pytest.raises(bridge.RustCalculationExtractorError):
            bridge._reconstruct_analysis(payload, str(twb))


def test_rust_mode_rejects_bad_inputs_and_budgets(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    _force_rust(monkeypatch)
    bad_text: Any = 123
    for call in (
        calculation_extractor.classify_calculation,
        calculation_extractor.extract_referenced_columns,
        calculation_extractor.extract_referenced_parameters,
        calculation_extractor.decode_formula,
    ):
        with pytest.raises(bridge.RustCalculationExtractorError):
            call(bad_text)
    bad_type: Any = "simple"
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.calculate_complexity("1", bad_type)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.classify_calculation("\ud800")
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.decode_formula(f"&#{'0' * 4300}65;")

    bad_path: Any = 123
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.extract_calculations(bad_path)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.extract_calculations("bad\x00path.twb")
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.extract_calculations(str(tmp_path / "missing.twb"))
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.extract_calculations(str(tmp_path))

    for name, content in (
        ("dtd.twb", b"<!DOCTYPE foo><workbook/>"),
        ("malformed.twb", b"<workbook><unclosed></workbook>"),
        ("bad_utf8.twb", b"\xff\xfe<workbook/>"),
        ("entity.twb", b"<workbook a='&nbsp;'/>"),
    ):
        path = tmp_path / name
        path.write_bytes(content)
        with pytest.raises(bridge.RustCalculationExtractorError):
            calculation_extractor.extract_calculations(str(path))

    bounded = tmp_path / "bounded.twb"
    bounded.write_text("<workbook><datasources/></workbook>", encoding="utf-8")
    monkeypatch.setattr(bridge, "MAX_XML_BYTES", 8)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.extract_calculations(str(bounded))
    monkeypatch.undo()

    _force_rust(monkeypatch)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.decode_formula("x" * 200)
    monkeypatch.setattr(bridge, "MAX_STRING", 4)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.classify_calculation("x" * 5)


def test_rust_mode_rejects_oversized_response(monkeypatch: pytest.MonkeyPatch) -> None:
    _force_rust(monkeypatch)
    monkeypatch.setattr(bridge, "MAX_RESPONSE_BYTES", 16)
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.decode_formula("x" * 64)


def test_rust_mode_rejects_report_payload_with_wrong_types(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _force_rust(monkeypatch)
    bad_calc: Any = "simple"
    analysis = WorkbookCalculations(
        file_path="x.twb",
        calculated_fields=[
            CalculatedField(
                name="a", caption="A", formula="1", datatype="integer", calc_type=bad_calc
            )
        ],
    )
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.generate_calculation_report(analysis)
    not_analysis: Any = object()
    with pytest.raises(bridge.RustCalculationExtractorError):
        bridge.generate_calculation_report_native(not_analysis)
    analysis.calculated_fields[0].calc_type = CalculationType.SIMPLE
    analysis.calculated_fields[0].complexity_score = True
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.generate_calculation_report(analysis)


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = (
        b'{"protocol":"dataviz.calculation_extractor.v1","op":"decode_formula",'
        b'"formula":"a","formula":"b"}'
    )
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }
    trailing = (
        b'{"protocol":"dataviz.calculation_extractor.v1","op":"decode_formula","formula":"a"}{}'
    )
    raw = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw)["reason"] == "json_trailing_data"
    deep = b'{"protocol":"dataviz.calculation_extractor.v1","op":"x","a":' + b"[" * 100 + b"]" * 100
    raw = bridge._invoke(deep + b"}", bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw)["reason"] == "json_depth_budget"
    huge = b'{"protocol":"dataviz.calculation_extractor.v1","op":"x","n":1e999}'
    raw = bridge._invoke(huge, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw)["reason"] == "json_bad_number"


def test_shadow_workbook_extraction_logs_one_line_and_matches(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        analysis = calculation_extractor.extract_calculations(str(SUPERSTORE))
        report = calculation_extractor.generate_calculation_report(analysis)
    assert analysis.total_calculations == 6
    assert report
    assert caplog.messages == [
        "rust_calculation_extractor status=match",
        "rust_calculation_extractor status=match",
    ]


def test_rust_workbook_extraction_spawns_one_worker_and_composes_dax_mode(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _force_rust(monkeypatch)
    monkeypatch.setenv("DATAVIZ_DAX_CONVERTER_MODE", "python")
    monkeypatch.setenv("DATAVIZ_TWBX_EXTRACTOR_MODE", "python")
    spawned: list[int] = []
    real_popen = subprocess.Popen

    def counting_popen(*args: Any, **kwargs: Any) -> Any:
        spawned.append(1)
        return real_popen(*args, **kwargs)

    monkeypatch.setattr(subprocess, "Popen", counting_popen)
    analysis = calculation_extractor.extract_calculations(str(SUPERSTORE))
    assert len(spawned) == 1
    calculations = {calc.name: calc for calc in analysis.calculated_fields}
    assert calculations["Profit (bin)"].dax_suggestion is None
    assert any(
        calc.dax_suggestion
        for calc in analysis.calculated_fields
        if calc.calc_type != CalculationType.BIN
    )


def test_parity_classification_edge_cases(monkeypatch: pytest.MonkeyPatch) -> None:
    cases = [
        "",
        "1 + 2",
        "{ \tFIXED [a] : SUM([b])}",
        "{\x1cINCLUDE [a] : AVG([b])}",
        "{FIXEDX [a]}",
        "RUNNING_SUM(IF [a] THEN 1 END)",
        "LOOKUP([a], -1)",
        "if [a] then 1 end",
        "CASE [a] WHEN 1 THEN 2 END",
        "SUM([a]) + LEFT([b], 1)",
        "DATEDIFF('day', [a], NOW())",
        "CONTAINS([a], 'x')",
        "ﬁxed { ﬁxed",
        "ıf [a]",
    ]
    _force_rust(monkeypatch)
    for formula in cases:
        expected = calculation_extractor._classify_calculation_python(formula)
        assert calculation_extractor.classify_calculation(formula) == expected, formula
        assert calculation_extractor.calculate_complexity(
            formula, expected
        ) == calculation_extractor._calculate_complexity_python(formula, expected)


def test_parity_columns_parameters_and_complexity(monkeypatch: pytest.MonkeyPatch) -> None:
    texts = [
        "",
        "[a] + [b] + [a]",
        "[Parameters].[p] + [Parameters].[q] + [Parameters].[p]",
        "[é] [日本] [😀]",
    ]
    _force_rust(monkeypatch)
    for text in texts:
        assert calculation_extractor.extract_referenced_columns(
            text
        ) == calculation_extractor._extract_referenced_columns_python(text)
        assert calculation_extractor.extract_referenced_parameters(
            text
        ) == calculation_extractor._extract_referenced_parameters_python(text)
    boundary_cases = [
        ("", CalculationType.SIMPLE),
        ("(" * 6 + "é" * 201, CalculationType.CONDITIONAL),
        ("(" * 11 + "é" * 501 + "ELSEIF" * 6, CalculationType.LOD),
        ("(" * 11 + "x" * 600 + "ELSEIF" * 6, CalculationType.TABLE_CALC),
    ]
    for formula, calc_type in boundary_cases:
        assert calculation_extractor.calculate_complexity(
            formula, calc_type
        ) == calculation_extractor._calculate_complexity_python(formula, calc_type)
    assert calculation_extractor.calculate_complexity(
        "(" * 11 + "x" * 600 + "ELSEIF" * 6, CalculationType.TABLE_CALC
    ) == 10


def test_parity_decode_formula(monkeypatch: pytest.MonkeyPatch) -> None:
    import html.entities

    names = sorted(html.entities.html5)
    cases = [
        "".join(f"&{name} " for name in names),
        "a &gt; 5 &amp;&amp; b &lt; 2 &quot;x&quot; &apos;y&apos; &nbsp;z",
        "&notit; &amp &bogus; &#; &#xZ; &AMP &amp;amp;",
        "&#65;&#x42;&#X43;&#128;&#0;&#xD800;&#x110000;&#xFFFE;",
        "&#" + "9" * 40 + ";&#" + "0" * 4298 + "65;",
        "l1\r\nl2\rl3&#13;l4&#13;&#10;l5\n\r",
        "",
    ]
    _force_rust(monkeypatch)
    for formula in cases:
        expected = calculation_extractor._decode_formula_python(formula)
        assert calculation_extractor.decode_formula(formula) == expected
    with pytest.raises(ValueError):
        calculation_extractor._decode_formula_python(f"&#{'0' * 4299}65;")
    with pytest.raises(bridge.RustCalculationExtractorError):
        calculation_extractor.decode_formula(f"&#{'0' * 4299}65;")
    numeric = "".join(f"&#{cp};&#x{cp:x};&#X{cp:X}" for cp in range(0x2100))
    assert calculation_extractor.decode_formula(
        numeric
    ) == calculation_extractor._decode_formula_python(numeric)


def test_parity_complex_workbook_xml_and_report(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twb = tmp_path / "complex.twb"
    twb.write_text(WORKBOOK_XML, encoding="utf-8")
    analysis = _assert_extract_parity(monkeypatch, twb)

    names = [calculation.name for calculation in analysis.calculated_fields]
    assert names[0] == "Win"
    assert names.count("Calculation_2") == 1
    assert "Hidden" not in names and "Empty" not in names and "Plain" not in names
    assert "" in names
    assert [parameter.name for parameter in analysis.parameters] == [
        "Parameter 1",
        "Choice",
        "NoCalc",
    ]
    assert analysis.parameters[0].min_value == "1"
    assert analysis.parameters[1].allowable_values == ["a", "b"]
    assert analysis.parameters[2].default_value == ""
    assert list(analysis.worksheet_field_usage) == ["Sheet 1", "Dup", "Sheet 2", ""]
    assert list(analysis.parameter_filter_usage) == ["Parameter 1", "Choice"]
    bins = {c.name: c for c in analysis.calculated_fields}["Bin"]
    assert bins.calc_type == CalculationType.BIN
    assert bins.caption == ""
    assert bins.referenced_parameters == ["Choice", "Parameter 1"]

    expected_items = calculation_extractor._extract_calculations_python(str(twb))
    native = bridge.extract_calculations_native(str(twb))
    for name in ("worksheet_field_usage", "unresolved_worksheet_fields", "parameter_filter_usage"):
        assert list(getattr(native, name).items()) == list(getattr(expected_items, name).items())

    report = _assert_report_parity(monkeypatch, analysis)
    assert "Top N" in report

    empty = tmp_path / "empty.twb"
    empty.write_text("<datasources><datasource name='a'/></datasources>", encoding="utf-8")
    empty_analysis = _assert_extract_parity(monkeypatch, empty)
    assert empty_analysis.calculated_fields == []
    _assert_report_parity(monkeypatch, empty_analysis)


def test_parity_stable_complexity_sort(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    columns = "".join(
        f"<column name='[c{index}]'><calculation formula='[x] + {index}'/></column>"
        for index in range(30)
    )
    twb = tmp_path / "ties.twb"
    twb.write_text(
        f"<workbook><datasources><datasource name='d'>{columns}</datasource></datasources></workbook>",
        encoding="utf-8",
    )
    analysis = _assert_extract_parity(monkeypatch, twb)
    assert [c.name for c in analysis.calculated_fields] == [f"c{i}" for i in range(30)]


def test_parity_twbx_package_and_manual_report(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twbx = tmp_path / "packaged.twbx"
    with zipfile.ZipFile(twbx, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("Data/Extracts/data.txt", "ignored")
        archive.writestr("workbook.twb", WORKBOOK_XML)
    analysis = _assert_extract_parity(monkeypatch, twbx)
    assert analysis.total_calculations == 8

    long_formula = "IF " + " OR ".join(f"[col{i}]='v{i}'" for i in range(40)) + " THEN 1 END"
    manual = WorkbookCalculations(
        file_path="manual.twb",
        calculated_fields=[
            CalculatedField(
                name=f"n{i}",
                caption=f"Calc {i}",
                formula=long_formula if i % 2 else f"[a{i}] + [b{i}]",
                datatype="real",
                calc_type=CalculationType.CONDITIONAL if i % 2 else CalculationType.SIMPLE,
                referenced_columns=[f"r{j}" for j in range(i % 8)],
                complexity_score=i % 11,
            )
            for i in range(14)
        ],
        parameters=[
            ParameterInfo(
                name="p1",
                caption="Países 🎛️",
                datatype="string",
                default_value="",
                allowable_values=["a", "b", "c", "d", "e", "f"],
            ),
            ParameterInfo(name="p2", caption="Range", datatype="integer", default_value="5"),
        ],
    )
    report = _assert_report_parity(monkeypatch, manual)
    assert report.count("📊") == 10
    assert "Valores: a, b, c, d, e..." in report
    assert "..." in report


@pytest.mark.parametrize(
    "workbook",
    [
        SUPERSTORE,
        DEMOS / "migration_showcase" / "RetailOperations.twb",
    ],
    ids=lambda path: path.name,
)
def test_parity_demo_workbooks(monkeypatch: pytest.MonkeyPatch, workbook: Path) -> None:
    if not workbook.is_file():
        pytest.skip("Demo workbook not present")
    analysis = _assert_extract_parity(monkeypatch, workbook)
    _assert_report_parity(monkeypatch, analysis)
