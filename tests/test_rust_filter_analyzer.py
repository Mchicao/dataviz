from __future__ import annotations

import zipfile
from pathlib import Path

import pytest

from core import filter_analyzer, rust_bridge
from core import rust_filter_analyzer as bridge
from core.filter_analyzer import FilterAnalysis, FilterInfo
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-filter-analyzer")
DEMO_TWBX = ROOT / "Demos/Sample Superstore Dashboard.twbx"
LOGGER = "core.rust_filter_analyzer"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release filter-analyzer worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_filters_parity(
    monkeypatch: pytest.MonkeyPatch, file_path: Path
) -> list[FilterAnalysis]:
    expected = filter_analyzer._analyze_filters_python(str(file_path))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = filter_analyzer.analyze_filters(str(file_path))
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_common_date_parity(
    monkeypatch: pytest.MonkeyPatch, analyses: list[FilterAnalysis]
) -> dict[str, set[str]]:
    expected = filter_analyzer._get_common_date_filters_python(analyses)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = filter_analyzer.get_common_date_filters(analyses)
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = b'{"protocol":"dataviz.filter_analyzer.v1","op":"analyze_twb_xml","xml":"<w/>","xml":"<w/>"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed = bridge.parse_response(raw)
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.filter_analyzer.v1","op":"analyze_twb_xml","xml":"<w/>"}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed_trailing = bridge.parse_response(raw_trailing)
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_parity_calculated_categorical_dates_ranges_and_measure_names(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    many_members = "".join(f"<groupfilter member='&quot;V{i}&quot;'/>" for i in range(13))
    twb = tmp_path / "comprehensive.twb"
    twb.write_text(
        "<workbook>"
        "<datasources>"
        "<datasource name='ds_calc' caption='Calc DS'>"
        "<column name='[col_region]' caption='Region Name'/>"
        "<column name='[col_status]' caption='Status Label'/>"
        "<column name='[calc_include]' caption='Considerar Filtro'>"
        "<calculation formula=\"IF [col_region] = 'North' THEN 'Considerar' "
        "ELSEIF [col_region] = 'South' THEN 'Si Considerar' "
        "ELSEIF [col_region] = 'West' THEN 'No considerar' "
        "ELSEIF [col_status] = 'Active' THEN 'CONSIDERAR' END\"/>"
        "</column>"
        "<column name='[calc_ignored]' caption='Solo No'>"
        "<calculation formula=\"IF [col_region] = 'East' THEN 'No considerar' END\"/>"
        "</column>"
        "<column name='[calc_ws]' caption='WS Calc Filter'>"
        "<calculation formula=\"IF [col_status] = 'Open' THEN 'Considerar' END\"/>"
        "</column>"
        "</datasource>"
        "<datasource caption='FallbackCaptionDS'/>"
        "</datasources>"
        "<worksheets>"
        "<worksheet name='SheetA'>"
        "<filter column='[ds_cat].[Measure Names]' datasource='ds_cat'>"
        "<groupfilter><groupfilter member='&quot;[ds_cat].[Sales]&quot;'/></groupfilter>"
        "</filter>"
        "<filter column='[ds_cat].[Nombres de medidas]' datasource='ds_cat'/>"
        "<filter column='[ds_cat].[Category]' datasource='ds_cat'>"
        f"<groupfilter>{many_members}"
        "<groupfilter member='&quot;%Excluded%&quot;'/>"
        "<groupfilter member='&quot;%PrefixOnly&quot;'/>"
        "<groupfilter member='&quot;SuffixOnly%&quot;'/>"
        "</groupfilter>"
        "</filter>"
        "<filter column='[ds_cat].[none:Segment:nk]' datasource='ds_cat'>"
        "<groupfilter><groupfilter member='&quot;Consumer&quot;'/></groupfilter>"
        "</filter>"
        "<filter column='[ds_cat].[sum:col_region:qk]' datasource='ds_cat'>"
        "<range from='10' to='99'/>"
        "</filter>"
        "<filter column='[ds_calc].[calc_ws]' datasource='ds_calc'/>"
        "</worksheet>"
        "<worksheet name='SheetB'>"
        "<filter column='[ds_cat].[Category]' datasource='ds_cat'>"
        "<groupfilter>"
        "<groupfilter member='&quot;V0&quot;'/>"
        "<groupfilter member='&quot;V13&quot;'/>"
        "</groupfilter>"
        "</filter>"
        "<filter column='[ds_dates].[Order Date]'>"
        "<range from='2025-01-01' to='2025-12-31'/>"
        "</filter>"
        "<filter column='[ds_dates].[Fecha Inicio]'>"
        "<range from='2025-03-01'/>"
        "</filter>"
        "<filter column='[ds_dates].[Fecha Fin]'>"
        "<range to='2025-09-30'/>"
        "</filter>"
        "<filter column='PlainCol'>"
        "<range from='5'/>"
        "</filter>"
        "</worksheet>"
        "<worksheet name='SheetC'>"
        "<filter column='[ds_dates].[Order Date]'>"
        "<range from='2026-01-01' to='2026-06-01'/>"
        "</filter>"
        "</worksheet>"
        "</worksheets>"
        "</workbook>",
        encoding="utf-8",
    )

    analyses = _assert_filters_parity(monkeypatch, twb)
    by_ds = {a.datasource_name: a for a in analyses}
    assert set(by_ds) == {"ds_calc", "ds_cat", "ds_dates", "unknown"}

    assert "-- +4 más" in by_ds["ds_cat"].suggested_where
    assert "Measure Names" not in by_ds["ds_cat"].suggested_where
    assert "Nombres de medidas" not in by_ds["ds_cat"].suggested_where
    assert "SUM(Region Name) BETWEEN 10 AND 99" in by_ds["ds_cat"].suggested_where
    assert by_ds["ds_cat"].potential_reduction == "🟡 MEDIO - Múltiples filtros detectados."

    assert by_ds["ds_dates"].potential_reduction == "🔴 ALTO - Filtros de fecha detectados."
    assert "Order Date BETWEEN '2025-01-01' AND '2025-12-31'" in by_ds["ds_dates"].suggested_where
    assert "Fecha Inicio >= '2025-03-01'" in by_ds["ds_dates"].suggested_where
    assert "Fecha Fin <= '2025-09-30'" in by_ds["ds_dates"].suggested_where

    assert by_ds["unknown"].potential_reduction == "🟢 BAJO - Pocos filtros."
    assert by_ds["unknown"].suggested_where == "PlainCol BETWEEN 5 AND "

    assert "Region Name IN ('North', 'South') AND Status Label = 'Active'" in by_ds["ds_calc"].suggested_where
    assert "Status Label = 'Open'" in by_ds["ds_calc"].suggested_where

    common = _assert_common_date_parity(monkeypatch, analyses)
    assert common == {
        "Order Date": {"min:2025-01-01", "max:2025-12-31"},
        "Fecha Inicio": {"min:2025-03-01"},
        "Fecha Fin": {"max:2025-09-30"},
    }


def test_parity_empty_where_and_twbx_package(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twbx = tmp_path / "packaged.twbx"
    twb_xml = (
        "<workbook>"
        "<datasources><datasource name='ds_only_measures'/></datasources>"
        "<worksheets><worksheet name='S1'>"
        "<filter column='[ds_only_measures].[Measure Names]' datasource='ds_only_measures'/>"
        "</worksheet></worksheets>"
        "</workbook>"
    )
    with zipfile.ZipFile(twbx, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("Data/data.txt", "ignored")
        zf.writestr("workbook.twb", twb_xml)

    analyses = _assert_filters_parity(monkeypatch, twbx)
    assert len(analyses) == 1
    assert analyses[0].suggested_where == "-- No se detectaron filtros específicos"
    assert analyses[0].potential_reduction == "🟢 BAJO - Pocos filtros."
    common = _assert_common_date_parity(monkeypatch, analyses)
    assert common == {}

    manual = [
        FilterAnalysis(
            datasource_name="ds_manual",
            filters=[
                FilterInfo(
                    column="Event Date",
                    filter_type="date",
                    min_value="2024-01-01",
                    max_value="2024-12-31",
                    sheets_using=["S1"],
                ),
                FilterInfo(
                    column="Event Date",
                    filter_type="date",
                    min_value="2025-01-01",
                    max_value="",
                    sheets_using=["S2"],
                ),
            ],
            suggested_where="",
            potential_reduction="",
        )
    ]
    assert _assert_common_date_parity(monkeypatch, manual) == {
        "Event Date": {"min:2024-01-01", "max:2024-12-31", "min:2025-01-01"}
    }


def test_parity_demo_superstore_twbx(monkeypatch: pytest.MonkeyPatch) -> None:
    if not DEMO_TWBX.is_file():
        pytest.skip("Demo TWBX not present")
    analyses = _assert_filters_parity(monkeypatch, DEMO_TWBX)
    _assert_common_date_parity(monkeypatch, analyses)
