from __future__ import annotations

import copy
import json
import logging
import os
import zipfile
from pathlib import Path
from typing import Any

import pytest

from core.validation import rust_visual_origin_oracle as bridge
from core.validation import visual_origin_oracle as oracle

ROOT = Path(__file__).resolve().parents[2]
DEMOS = ROOT / "Demos"
BINARY = bridge._default_binary()
LOGGER = "core.validation.rust_visual_origin_oracle"


def _workbook(*parts: str) -> str:
    return "".join(parts)


def _write(tmp_path: Path, xml: str, *, name: str = "case.twb", raw: bytes | None = None) -> Path:
    path = tmp_path / name
    if path.suffix == ".twbx":
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("nested/deeper/other.twb", "<workbook/>")
            archive.writestr("Book.twb", xml)
        return path
    path.write_bytes(raw if raw is not None else xml.encode("utf-8"))
    return path


def _statuses(caplog: pytest.LogCaptureFixture) -> list[str]:
    return [
        record.getMessage()
        for record in caplog.records
        if record.name == LOGGER and record.getMessage().startswith("rust_visual_origin_oracle")
    ]


@pytest.fixture
def native(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert BINARY.is_file(), "Build rust/visual-origin-oracle in release mode first"
    monkeypatch.delenv(bridge.BINARY_ENV, raising=False)
    return BINARY


def _assert_parity(path: Path, **kwargs: Any) -> dict[str, Any]:
    expected = oracle._extract_origin_oracle_python(path, **kwargs)
    actual = bridge.extract_origin_oracle_native(path, **kwargs)
    assert bridge._same_payload(actual, expected), json.dumps(
        {"python": expected["plan"], "rust": actual["plan"]}, ensure_ascii=False
    )
    assert json.dumps(actual["plan"], ensure_ascii=False) == json.dumps(
        expected["plan"], ensure_ascii=False
    )
    return expected


DASHBOARD_CASE = _workbook(
    "<?xml version='1.0' encoding='utf-8'?>",
    "<workbook xmlns:user='urn:x-tableau-user'>",
    "<datasources><datasource name='Parameters'>",
    "<column caption='Region Choice' name='[Parameter 1]' param-domain-type='list' value='&quot;East&quot;'/>",
    "<column caption='Metric' name='[Metric]' param-domain-type='list' value='1' alias='Sales'/>",
    "<column caption='Ambiguous' name='[Twice]' param-domain-type='list' alias='A'/>",
    "<column name='[Twice]' param-domain-type='list' alias='B'/>",
    "</datasource><datasource name='ds'>",
    "<column name='[Profit]' role='measure' type='quantitative' datatype='real'/>",
    "<column name='[Order Date]' role='dimension' type='ordinal' datatype='date'/>",
    "<column name='[Conflict]' role='measure'/><column name='[conflict]' role='dimension'/>",
    "<group name='[Top Set]' user:ui-builder='filter-group'/>",
    "<group name='[Group Set]'><groupfilter function='member'/></group>",
    "</datasource></datasources>",
    "<worksheets>",
    "<worksheet name='Bars'><layout-options><title><formatted-text>",
    "<run>&lt; [parameters].[Metric] &gt;  by\n &lt;Sheet Name&gt; &lt;[Parameters].[Missing]&gt;</run>",
    "</formatted-text></title></layout-options><table>",
    "<panes><pane><mark class='Bar'/><encodings><color column='[ds].[none:Region:nk]'/>",
    "<lod column='[ds].[none:Region:nk]'/><size field='[ds].[sum:Profit:qk]'/>",
    "<color column='[ds].[io:Top Set:nk]'/><text column='[ds].[:Measure_Values]'/>",
    "</encodings></pane></panes>",
    "<rows>[ds].[sum:Profit:qk] [ds].[none:Conflict:nk]</rows><rows>  </rows>",
    "<cols>[ds].[none:Region:nk] [ds].[none:Region:nk]</cols></table></worksheet>",
    "<worksheet name='Map'><table><rows>[ds].[avg:Latitude (generated):qk]</rows>",
    "<cols>[ds].[avg:Longitude (generated):qk]</cols></table></worksheet>",
    "<worksheet name='Forecast'><table><rows>[ds].[fVal:sum:Profit:qk]</rows>",
    "<cols>[ds].[mn:Order Date:ok]</cols></table></worksheet>",
    "<worksheet name='Scatter'><table><rows>[ds].[sum:Profit:qk]</rows>",
    "<cols>[ds].[avg:Discount:qk]</cols></table></worksheet>",
    "<worksheet name='Tree'><table><panes><pane><encodings><size column='[ds].[sum:Sales:qk]'/>",
    "</encodings></pane></panes></table></worksheet>",
    "<worksheet name='Kpi'><table><panes><pane><encodings><text column='[ds].[sum:Sales:qk]'/>",
    "</encodings></pane></panes></table></worksheet>",
    "<worksheet name='Words'><table><panes><pane><encodings><label column='[ds].[none:Note:nk]'/>",
    "</encodings></pane></panes></table></worksheet>",
    "<worksheet name='Grid'><table><rows>[ds].[none:Region:nk]</rows></table></worksheet>",
    "<worksheet name='Shapes'><table><panes><pane><encodings><geometry column='[ds].[none:Geo:nk]'/>",
    "</encodings></pane></panes></table></worksheet>",
    "<worksheet name='Layered'><table><panes><pane><mark class='Circle'/></pane>",
    "<pane><mark class='Area'/></pane></panes><rows>[ds].[sum:Profit:qk]</rows></table></worksheet>",
    "<worksheet name='Odd'><table><panes><pane><mark class='Gantt'/></pane></panes></table></worksheet>",
    "<worksheet name='NoTable'/>",
    "<worksheet name=' Bars '><table><rows>[ds].[usr:Calc:qk]</rows></table></worksheet>",
    "<worksheet name=''><table/></worksheet>",
    "</worksheets>",
    "<dashboards>",
    "<dashboard name='Exec'><zones><zone type-v2='layout-basic' id='1' x='0' y='0' w='100000' h='100000'>",
    "<zone name='Bars' id='2' x='0' y='0' w='50000' h='50000' z-order='3.9' floating='true'/>",
    "<zone name='Bars' id='3' x='50000' y='0' w='50000' h='50000' title='Custom'/>",
    "<zone name='Bars' x='0' y='50000' w='50000' h='0' show-title='FALSE'/>",
    "<zone type='worksheet' name='Ghost' id='9' x='1' y='1' w='1' h='1'/>",
    "<zone type-v2='paramctrl' param='[Parameters].[Parameter 1]' x='0' y='0' w='10' h='10'/>",
    "<zone type-v2='filter' param='[ds].[none:Region:nk]' title='Pick' x='0' y='0' w='a' h='10'/>",
    "<zone type-v2='quickfilter' x='0' y='0' w='10' h='10'/>",
    "<zone type-v2='text' id='11'/><zone type-v2='bitmap'/><zone type-v2='empty'/>",
    "</zone></zones></dashboard>",
    "<dashboard name='Tiny'><zones><zone name='Map' x=' 1_0 ' y='\u0662' w='5.5' h='1e1' z_order='nan'/>",
    "<zone name='Forecast' x='0' y='0' w='4' h='4' z-order=''/></zones></dashboard>",
    "<dashboard name=''><zones/></dashboard><dashboard name='Empty'/>",
    "</dashboards>",
    "<stories><story name='Narrative'/><story/></stories>",
    "<windows><window class=' WorkSheet ' name='Forecast'>",
    "<forecast-specification enabled='Yes'/></window></windows>",
    "</workbook>",
)

UNICODE_CASE = _workbook(
    "<workbook><datasources><datasource name='ds'>",
    "<column name='[STRAßE]' role='MEAſURE'/><column name='[\u13a0dim]' role='dimension'/>",
    "<column name='[\uab70dim]' datatype='DATE'/>",
    "</datasource></datasources><worksheets>",
    "<worksheet name='Fold'><table><panes><pane><mark class='STRAßE'/></pane>",
    "<pane><mark class='strasse'/></pane></panes>",
    "<rows>[ds].[ſum:strasse:qK]</rows><cols>[ds].[none:\uab70dim:nk] [ds].[mİn:X:qk]</cols>",
    "</table></worksheet>",
    "<worksheet name='Kelvin'><table><panes><pane><mark class='\u212aPI'/></pane></panes>",
    "<rows>[ds].[sum:A:q\u212a]</rows><cols>[ds].[none:\u03a3\u03a3:nk]</cols></table></worksheet>",
    "<worksheet name='Split'><table><rows>[ds].[sum:<!--x-->Sales:qk]<!-- y --></rows>",
    "<cols><![CDATA[[ds].[none:Re]]>gion:nk]<i/>[ds].[none:Late:nk]</cols></table></worksheet>",
    "</worksheets></workbook>",
)


def test_rust_mode_rejects_missing_directory_and_non_exe_binaries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = _write(tmp_path, DASHBOARD_CASE)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    script = tmp_path / "worker.cmd"
    script.write_text("echo {}", encoding="utf-8")
    for candidate in (tmp_path / "missing.exe", tmp_path, script):
        monkeypatch.setenv(bridge.BINARY_ENV, str(candidate))
        if os.name != "nt" and candidate == script:
            continue
        with pytest.raises(bridge.RustVisualOriginOracleError):
            oracle.extract_origin_oracle(source)


def test_parse_response_enforces_byte_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(bridge, "MAX_RESPONSE_BYTES", 8)
    with pytest.raises(bridge.RustVisualOriginOracleError):
        bridge.parse_response(b'{"protocol":"x"}')


def test_dashboard_case_has_exact_rust_parity(tmp_path: Path, native: Path) -> None:
    payload = _assert_parity(_write(tmp_path, DASHBOARD_CASE), case_id="synthetic")
    facts = {(item["fact"], item["scope"]) for item in payload["plan"]["metadata"]["not_evaluable"]}
    assert ("page.story", "story") in facts
    assert ("visual.worksheet_reference", "Exec::zone_9") in facts
    assert ("control.target", "Exec::control_2") in facts
    assert ("visual.zone", "Exec::zone_11") in facts
    visuals = {visual["name"]: visual for visual in payload["plan"]["visuals"]}
    assert visuals["Exec::Bars::3"]["title"] == "Custom"
    assert visuals["Exec::Bars::2"]["title"] == ""
    assert visuals["Tiny::Map"]["geometry"] == {}
    assert visuals["Tiny::Forecast"]["kind"] == "line"
    assert visuals["Exec::control_0"]["title"] == "Region Choice"


def test_unicode_casefold_ignorecase_and_comment_text_parity(tmp_path: Path, native: Path) -> None:
    payload = _assert_parity(_write(tmp_path, UNICODE_CASE))
    visuals = {visual["name"]: visual for visual in payload["plan"]["visuals"]}
    assert visuals["Split"]["data_roles"] == {"x_axis": "field:Region", "y_axis": "measure:Sales"}


def test_packaged_workbook_member_and_provenance_parity(tmp_path: Path, native: Path) -> None:
    source = _write(tmp_path, DASHBOARD_CASE, name="packed.twbx")
    payload = _assert_parity(source, workspace_root=tmp_path)
    assert payload["plan"]["metadata"]["workbook_member"] == "Book.twb"
    assert payload["source_artifact"] == "packed.twbx"


@pytest.mark.parametrize(
    "relative",
    [
        "Tableau Calculations.twbx",
        "Sample Superstore Dashboard.twbx",
        "tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx",
        "tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx",
        "tableau_document_api/filtering.twb",
    ],
)
def test_real_demo_workbooks_have_exact_parity(relative: str, native: Path) -> None:
    source = DEMOS / relative
    _assert_parity(source, case_id="demo")
    assert bridge._same(
        bridge.parameter_captions_native(source),
        oracle._parameter_captions_from_tableau_python(source),
    )


def test_shadow_mode_logs_match_and_returns_python_payload(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    native: Path,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    source = _write(tmp_path, DASHBOARD_CASE)
    caplog.set_level(logging.INFO, logger=LOGGER)
    payload = oracle.extract_origin_oracle(source, case_id="s")
    captions = oracle.parameter_captions_from_tableau(source)
    patched = oracle.patch_parameter_control_titles_from_source(
        {"plan": {"visuals": [{"data_roles": {"filter_target": "parameter:Parameter 1"}}]}},
        source,
    )
    assert payload["case_id"] == "s"
    assert captions["Metric"] == "Metric"
    assert patched["plan"]["visuals"][0]["title"] == "Region Choice"
    assert _statuses(caplog) == ["rust_visual_origin_oracle status=match"] * 3


def test_shadow_mode_logs_rejected_and_mismatch_without_changing_result(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    native: Path,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    infinite = _write(
        tmp_path,
        _workbook(
            "<workbook><worksheets><worksheet name='W'/></worksheets><dashboards>",
            "<dashboard name='D'><zones><zone name='W' x='inf' y='0' w='1' h='1'/></zones>",
            "</dashboard></dashboards></workbook>",
        ),
    )
    payload = oracle.extract_origin_oracle(infinite)
    assert payload["plan"]["visuals"][0]["geometry"]["x"] == float("inf")
    monkeypatch.setattr(
        bridge, "parameter_captions_native", lambda _source: {"Parameter 1": "Wrong"}
    )
    source = _write(tmp_path, DASHBOARD_CASE, name="other.twb")
    assert oracle.parameter_captions_from_tableau(source)["Parameter 1"] == "Region Choice"
    assert _statuses(caplog) == [
        "rust_visual_origin_oracle status=rejected",
        "rust_visual_origin_oracle status=mismatch",
    ]


def test_shadow_mode_logs_python_error_and_reraises(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    broken = _write(tmp_path, "<workbook>")
    with pytest.raises(ValueError, match="no parseable"):
        oracle.extract_origin_oracle(broken)
    assert _statuses(caplog) == ["rust_visual_origin_oracle status=python_error"]


@pytest.mark.parametrize(
    ("xml", "zone"),
    [
        ("", "x='inf' y='0' w='1' h='1'"),
        ("", "x='0' y='0' w='0' h='1' z-order='inf'"),
        ("", "x='0' y='0' w='1' h='1' z-order='1e300'"),
        ("<!DOCTYPE workbook>", "x='0' y='0' w='1' h='1'"),
    ],
)
def test_rust_mode_fails_closed_where_json_or_policy_cannot_match(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path, xml: str, zone: str
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    source = _write(
        tmp_path,
        _workbook(
            xml,
            "<workbook><worksheets><worksheet name='W'/></worksheets><dashboards>",
            f"<dashboard name='D'><zones><zone name='W' {zone}/></zones></dashboard>",
            "</dashboards></workbook>",
        ),
    )
    with pytest.raises(bridge.RustVisualOriginOracleError):
        oracle.extract_origin_oracle(source)


def test_rust_mode_rejects_depth_bombs_and_unsupported_encodings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    deep = "<workbook>" + "<a>" * 2000 + "</a>" * 2000 + "</workbook>"
    cases = [
        _write(tmp_path, deep, name="deep.twb"),
        _write(
            tmp_path,
            "",
            name="latin.twb",
            raw="<?xml version='1.0' encoding='ISO-8859-1'?><workbook name='\u00e9'/>".encode(
                "latin-1"
            ),
        ),
        _write(tmp_path, "", name="utf16.twb", raw="<workbook/>".encode("utf-16")),
        _write(tmp_path, "<workbook>\x01</workbook>", name="control.twb"),
    ]
    for source in cases:
        with pytest.raises(bridge.RustVisualOriginOracleError):
            oracle.extract_origin_oracle(source)
    ascii_latin = _write(
        tmp_path,
        "<?xml version='1.0' encoding='ISO-8859-1'?><workbook><worksheets>"
        "<worksheet name='W'/></worksheets></workbook>",
        name="ascii.twb",
    )
    _assert_parity(ascii_latin)


def test_rust_mode_enforces_xml_request_and_response_budgets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    source = _write(tmp_path, DASHBOARD_CASE)
    packed = _write(tmp_path, DASHBOARD_CASE, name="packed.twbx")
    for name, value in (
        ("MAX_XML_BYTES", 64),
        ("MAX_REQUEST_BYTES", 64),
        ("MAX_RESPONSE_BYTES", 64),
    ):
        with monkeypatch.context() as patch:
            patch.setattr(bridge, name, value)
            for candidate in (source, packed):
                with pytest.raises(bridge.RustVisualOriginOracleError):
                    oracle.extract_origin_oracle(candidate)


def test_rust_mode_preserves_file_and_archive_errors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(FileNotFoundError):
        oracle.extract_origin_oracle(tmp_path / "missing.twb")
    empty = tmp_path / "empty.twbx"
    with zipfile.ZipFile(empty, "w") as archive:
        archive.writestr("data.hyper", b"x")
    with pytest.raises(bridge.RustVisualOriginOracleError, match="TWBX sin workbook TWB"):
        oracle.extract_origin_oracle(empty)
    corrupt = _write(tmp_path, "", name="corrupt.twbx.bin", raw=b"not a zip")
    renamed = corrupt.rename(tmp_path / "corrupt.twbx")
    with pytest.raises(bridge.RustVisualOriginOracleError, match="no parseable"):
        oracle.extract_origin_oracle(renamed)
    with pytest.raises(bridge.RustVisualOriginOracleError, match="no parseable"):
        oracle.extract_origin_oracle(_write(tmp_path, "<workbook>", name="broken.twb"))


def test_patch_parity_preserves_python_copy_semantics(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    source = _write(tmp_path, DASHBOARD_CASE)
    shared = {"data_roles": {"filter_target": "parameter:Parameter 1"}, "title": "old"}
    payload: dict[Any, Any] = {
        "plan": {"visuals": [shared, shared, ("tuple",), {"data_roles": ["x"]}]},
        "alias": shared,
        1: (1, 2),
    }
    original = copy.deepcopy(payload)
    expected = oracle._patch_parameter_control_titles_from_source_python(payload, source)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    actual = oracle.patch_parameter_control_titles_from_source(payload, source)
    assert bridge._same(actual, expected)
    assert actual["alias"] is actual["plan"]["visuals"][0]
    assert actual["alias"]["title"] == "Region Choice"
    assert bridge._same(payload, original)
    with pytest.raises(AttributeError):
        oracle.patch_parameter_control_titles_from_source({"plan": ["x"]}, source)


def test_shadow_patch_with_cyclic_payload_returns_python_result(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    native: Path,
) -> None:
    source = _write(tmp_path, DASHBOARD_CASE)
    visual: dict[str, Any] = {"data_roles": {"filter_target": "parameter:Parameter 1"}}
    payload: dict[str, Any] = {"plan": {"visuals": [visual]}}
    payload["self"] = payload
    visual["owner"] = payload
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    patched = oracle.patch_parameter_control_titles_from_source(payload, source)
    assert patched["self"] is patched
    assert patched["plan"]["visuals"][0]["title"] == "Region Choice"
    assert "title" not in visual
    assert _statuses(caplog) == ["rust_visual_origin_oracle status=match"]


def test_whitespace_and_line_ending_normalization_parity(tmp_path: Path, native: Path) -> None:
    reference = "&" + chr(35) + "10;"
    xml = _workbook(
        "<workbook>\r\n<datasources><datasource name='Parameters'>",
        "<column caption='Cap\ttion\r\nNext\rLine' name='[P\t1]' param-domain-type='list'/>",
        f"<column caption='Ref{reference}Cap' name='[P2]' param-domain-type='list'/>",
        "</datasource></datasources><worksheets>",
        "<worksheet name='Tab\tName\r\nX'><layout-options><title><formatted-text>",
        f"<run>Line\r\none\rtwo{reference}\tthree</run></formatted-text></title></layout-options>",
        "<table><rows>[ds].[sum:Sales\r\nTotal:qk]\r</rows>",
        "<cols>[ds].[none:Re\rgion:nk]</cols></table></worksheet></worksheets>",
        "<dashboards><dashboard name='D\r\nash'><zones>",
        "<zone type-v2='paramctrl' param='[Parameters].[P\t1]' x='0' y='0' w='1' h='1'/>",
        f"<zone name='Tab\tName\r\nX' title='T{reference}x\ty' x='0' y='0' w='1' h='1'/>",
        "</zones></dashboard></dashboards></workbook>",
    )
    source = _write(tmp_path, xml)
    _assert_parity(source)
    assert bridge._same(
        bridge.parameter_captions_native(source),
        oracle._parameter_captions_from_tableau_python(source),
    )


def test_corpus_generation_matches_between_modes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, native: Path
) -> None:
    source = _write(tmp_path, DASHBOARD_CASE)
    inventory = tmp_path / "inventory.json"
    inventory.write_text(
        json.dumps(
            {
                "denominator": {
                    "demos": [
                        {"case_id": "ok", "status": "populated", "source_artifact": str(source)},
                        {"case_id": "skip", "status": "empty", "source_artifact": "none"},
                    ]
                }
            }
        ),
        encoding="utf-8",
    )
    summaries = {}
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        summaries[mode] = oracle.generate_corpus_visual_oracle(inventory, tmp_path / mode)
        summaries[mode]["details"]["ok"].pop("output_file")
        summaries[mode]["generated_at"] = ""
    assert bridge._same(summaries["python"], summaries["rust"])
    python_file = json.loads(
        (tmp_path / "python" / "ok" / "reference_payload.json").read_text("utf-8")
    )
    rust_file = json.loads((tmp_path / "rust" / "ok" / "reference_payload.json").read_text("utf-8"))
    assert bridge._same_payload(rust_file, python_file)
