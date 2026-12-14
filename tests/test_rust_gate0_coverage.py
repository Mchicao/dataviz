from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from core import gate0_coverage
from core import rust_gate0_coverage as bridge
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-gate0-coverage")
LOGGER = "core.rust_gate0_coverage"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release gate0-coverage worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _write_twb(
    path: Path,
    *,
    worksheets: list[str],
    dashboards: list[tuple[str, list[str]]],
    calculations: list[tuple[str, str]],
    parameters: list[str],
) -> None:
    calc_xml = "\n".join(
        f'<column name="[{name}]" caption="{name}" datatype="real"><calculation formula="{formula}" /></column>'
        for name, formula in calculations
    )
    param_xml = "\n".join(
        f'<column name="[{name}]" caption="{name}" datatype="integer"><calculation formula="1" /></column>'
        for name in parameters
    )
    ws_xml = "\n".join(
        f"""<worksheet name="{name}">
            <table>
              <view><datasource-dependencies datasource="sales" /></view>
              <rows>[sales].[none:Category:nk]</rows>
              <cols>[sales].[sum:Sales:qk]</cols>
              <filter column="[sales].[none:Category:nk]">
                <groupfilter function="member" member="Furniture" />
              </filter>
              <panes><pane><mark class="bar" /></pane></panes>
            </table>
          </worksheet>"""
        for name in worksheets
    )
    db_xml = "\n".join(
        f'<dashboard name="{db_name}"><zones>'
        + "".join(f'<zone name="{z}" />' for z in zones)
        + "</zones></dashboard>"
        for db_name, zones in dashboards
    )
    path.write_text(
        f"""<workbook>
        <datasources>
          <datasource name="Parameters">{param_xml}</datasource>
          <datasource name="sales" caption="Sales">{calc_xml}</datasource>
        </datasources>
        <worksheets>{ws_xml}</worksheets>
        <dashboards>{db_xml}</dashboards>
        </workbook>""",
        encoding="utf-8",
    )


def _assert_case_parity(
    monkeypatch: pytest.MonkeyPatch,
    source_path: Path,
    migration_root: Path,
) -> dict[str, Any]:
    expected = gate0_coverage._analyze_gate0_case_python(source_path, migration_root)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched_rust = gate0_coverage.analyze_gate0_case(source_path, migration_root)
    assert bridge._same(dispatched_rust, expected), (dispatched_rust, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_markdown_parity(
    monkeypatch: pytest.MonkeyPatch,
    cases: list[dict[str, Any]],
) -> str:
    expected = gate0_coverage._render_gate0_markdown_python(cases)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert gate0_coverage.render_gate0_markdown(cases) == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _make_minimal_case(tmp_path: Path) -> tuple[Path, Path]:
    source = tmp_path / "demo.twb"
    migration = tmp_path / "migration"
    report = migration / "Demo.Report"
    page = report / "definition" / "pages" / "page-1"
    visual = page / "visuals" / "visual-1"
    visual.mkdir(parents=True)
    _write_twb(
        source,
        worksheets=["Sales Sheet"],
        dashboards=[("Overview", ["Sales Sheet"])],
        calculations=[("Profit Ratio", "SUM([Profit]) / SUM([Sales])")],
        parameters=["Threshold"],
    )
    (migration / "Demo.pbip").write_text(
        json.dumps({"artifacts": [{"report": {"path": "Demo.Report"}}]}),
        encoding="utf-8",
    )
    (page / "page.json").write_text(json.dumps({"displayName": "Overview"}), encoding="utf-8")
    (visual / "visual.json").write_text(
        json.dumps(
            {
                "visual": {"visualType": "clusteredBarChart"},
                "filterConfig": {"filters": [{"type": "Categorical"}]},
            }
        ),
        encoding="utf-8",
    )
    return source, migration


def test_rust_worker_protocol_and_corrupt_response_guards(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    source, migration = _make_minimal_case(tmp_path)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.gate0_coverage.v1","status":"ok","markdown":"x","markdown":"y"}',
        b'{"protocol":"dataviz.gate0_coverage.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","markdown":"x"}',
        b'{"protocol":"dataviz.gate0_coverage.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.gate0_coverage.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustGate0CoverageError):
            gate0_coverage.render_gate0_markdown([])

    oversized_response = (
        b'{"protocol":"dataviz.gate0_coverage.v1","status":"ok","markdown":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r)
    with pytest.raises(bridge.RustGate0CoverageError):
        gate0_coverage.render_gate0_markdown([])

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    dup = b'{"protocol":"dataviz.gate0_coverage.v1","op":"render_gate0_markdown","cases":[],"op":"render_gate0_markdown"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.gate0_coverage.v1","op":"render_gate0_markdown","cases":[]}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustGate0CoverageError):
        gate0_coverage.analyze_gate0_case(source, migration)


def test_parity_matching_missing_extra_and_empty_visual_pages_with_accents(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    source = tmp_path / "spanish_accented.twb"
    migration = tmp_path / "run_fallback"
    report_dir = migration / "Fallback.Report"
    pages_dir = report_dir / "definition" / "pages"

    p1 = pages_dir / "page-a"
    (p1 / "visuals" / "v1").mkdir(parents=True)
    (p1 / "page.json").write_text(
        json.dumps({"displayName": "10 AR | Resumen Gestion"}), encoding="utf-8"
    )
    (p1 / "visuals" / "v1" / "visual.json").write_text(
        json.dumps({"visual": {"visualType": "card"}}), encoding="utf-8"
    )

    p2 = pages_dir / "page-b"
    p2.mkdir(parents=True)
    (p2 / "page.json").write_text(
        json.dumps({"displayName": "3 Hoja Vacia"}), encoding="utf-8"
    )

    p3 = pages_dir / "ExtraFolder"
    (p3 / "visuals" / "v1").mkdir(parents=True)
    (p3 / "page.json").write_text(json.dumps({}), encoding="utf-8")
    (p3 / "visuals" / "v1" / "visual.json").write_text(
        json.dumps({"visual": {"visualType": "slicer"}}), encoding="utf-8"
    )

    p4 = pages_dir / "corrupt-page"
    p4.mkdir(parents=True)
    (p4 / "page.json").write_text("{not valid json", encoding="utf-8")

    _write_twb(
        source,
        worksheets=["1.0 AR | Resumen Gestión", "2. Pendiente Regularización", "3. Hoja Vacía"],
        dashboards=[],
        calculations=[],
        parameters=[],
    )

    report = _assert_case_parity(monkeypatch, source, migration)
    assert report["comparison"]["matchedExpectedPages"] == [
        "1.0 AR | Resumen Gestión",
        "3. Hoja Vacía",
    ]
    assert report["comparison"]["missingExpectedPages"] == ["2. Pendiente Regularización"]
    assert report["comparison"]["extraTargetPages"] == ["ExtraFolder"]
    assert report["target"]["pagesWithoutVisuals"] == ["3 Hoja Vacia"]
    assert report["target"]["slicerCount"] == 1
    assert [item["category"] for item in report["omissions"]] == ["page", "page_content"]
    _assert_markdown_parity(monkeypatch, [report])


def test_parity_calculations_tmdl_manifest_and_markdown_escaping(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    source = tmp_path / "calc_case.twb"
    migration = tmp_path / "migration_calc"
    report_dir = migration / "Calc.Report"
    page = report_dir / "definition" / "pages" / "p1"
    (page / "visuals" / "v1").mkdir(parents=True)
    (page / "visuals" / "v2").mkdir(parents=True)
    (migration / "Calc.pbip").write_text(
        json.dumps({"artifacts": [{"report": {"path": "Calc.Report"}}]}),
        encoding="utf-8",
    )
    (page / "page.json").write_text(json.dumps({"displayName": "Main"}), encoding="utf-8")
    (page / "visuals" / "v1" / "visual.json").write_text(
        json.dumps(
            {
                "visual": {"visualType": "slicer"},
                "filterConfig": {"filters": [{"a": 1}, {"a": 2}]},
            }
        ),
        encoding="utf-8",
    )
    (page / "visuals" / "v2" / "visual.json").write_text(
        json.dumps({"visual": {"visualType": ""}}), encoding="utf-8"
    )

    tables_dir = migration / "Calc.SemanticModel" / "definition" / "tables"
    tables_dir.mkdir(parents=True)
    (tables_dir / "Sales.tmdl").write_text(
        "table Sales\n"
        "  measure 'TMDL Only' = SUM(Sales[Amount])\n"
        '  column "Quoted Col" = 1\n'
        "  measure UnquotedMeasure = 42\n",
        encoding="utf-8",
    )

    manifest_path = migration / "PythonMeasures" / "measures.manifest.json"
    manifest_path.parent.mkdir()
    manifest_path.write_text(
        json.dumps(
            [
                {"name": "Manifest Supported", "status": "supported", "reason": ""},
                {
                    "name": "Unsupported With Pipe",
                    "status": "unsupported",
                    "reason": "bad|pipe\nbreak",
                },
                {"name": "Unsupported Empty Reason", "status": "unsupported", "reason": ""},
                {"name": "TMDL Only", "status": "unsupported", "reason": "Blocked override"},
                {"name": "ParamTracked", "status": "supported"},
            ]
        ),
        encoding="utf-8",
    )

    _write_twb(
        source,
        worksheets=["Main"],
        dashboards=[],
        calculations=[
            ("Manifest Supported", "1 + 1"),
            ("Quoted Col", "2 + 2"),
            ("UnquotedMeasure", "3 + 3"),
            ("TMDL Only", "4 + 4"),
            ("Unsupported With Pipe", "5 + 5"),
            ("Unsupported Empty Reason", "6 + 6"),
            ("Missing Calc", "7 + 7"),
        ],
        parameters=["ParamTracked", "ParamUntracked"],
    )

    report = _assert_case_parity(monkeypatch, source, migration)
    assert report["comparison"]["representedCalculations"] == [
        "Manifest Supported",
        "Quoted Col",
        "UnquotedMeasure",
    ]
    assert report["comparison"]["unsupportedCalculations"] == [
        "TMDL Only",
        "Unsupported Empty Reason",
        "Unsupported With Pipe",
    ]
    assert report["comparison"]["unrepresentedCalculations"] == ["Missing Calc"]
    assert report["comparison"]["parameterStatusTraceable"] == ["ParamTracked"]
    assert report["target"]["slicerCount"] == 1
    assert report["target"]["filterContractEntryCount"] == 2

    markdown = _assert_markdown_parity(
        monkeypatch, [{**report, "sourceFile": "calc|name\n1.twb"}]
    )
    assert "calc\\|name 1.twb" in markdown
    assert "bad\\|pipe break" in markdown
    assert "Marcado unsupported" in markdown
