from __future__ import annotations

import zipfile
from pathlib import Path

import pytest

from core import connection_analyzer, rust_bridge
from core import rust_connection_analyzer as bridge
from core.connection_analyzer import (
    ConnectionAnalysis,
    ConnectionType,
    CustomSQLIssue,
    WorkbookConnectionAnalysis,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-connection-analyzer")
LOGGER = "core.rust_connection_analyzer"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release connection-analyzer worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_custom_sql_parity(monkeypatch: pytest.MonkeyPatch, sql: str) -> list[CustomSQLIssue]:
    expected = connection_analyzer._analyze_custom_sql_python(sql)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = connection_analyzer.analyze_custom_sql(sql)
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_connections_parity(
    monkeypatch: pytest.MonkeyPatch, file_path: Path
) -> WorkbookConnectionAnalysis:
    expected = connection_analyzer._analyze_connections_python(str(file_path))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = connection_analyzer.analyze_connections(str(file_path))
    assert rust_bridge._same(dispatched, expected, False), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_report_parity(
    monkeypatch: pytest.MonkeyPatch, analysis: WorkbookConnectionAnalysis
) -> str:
    expected = connection_analyzer._generate_connection_report_python(analysis)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = connection_analyzer.generate_connection_report(analysis)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = b'{"protocol":"dataviz.connection_analyzer.v1","op":"evaluate_custom_sql","sql":"a","sql":"b"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed = bridge.parse_response(raw)
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.connection_analyzer.v1","op":"evaluate_custom_sql","sql":"a"}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed_trailing = bridge.parse_response(raw_trailing)
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_parity_custom_sql_edge_cases(monkeypatch: pytest.MonkeyPatch) -> None:
    cases = [
        "",
        "select * from users",
        "SELECT id, name FROM users",
        "SELECT id FROM users LIMIT 10",
        "SELECT * FROM (SELECT id FROM t) sub",
        "select ß, ı from t where a = 'select' and b = 'limit'",
    ]
    for sql in cases:
        _assert_custom_sql_parity(monkeypatch, sql)


def test_parity_twb_connections_and_report(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twb = tmp_path / "complex.twb"
    twb.write_text(
        "\ufeff"
        "<?xml version='1.0' encoding='utf-8'?>"
        "<workbook><datasources>"
        "<datasource name='Parameters' caption='Parameters'>"
        "<connection><relation type='table' table='[x].[y]' /></connection>"
        "</datasource>"
        "<datasource name='ds_native' caption='Native Sales'>"
        "<connection server='prod-sql' dbname='analytics'>"
        "<relation type='table' table='[sales].[orders]' />"
        "</connection>"
        "</datasource>"
        "<datasource name='ds_nested_conn' caption=''>"
        "<connection server='outer-srv' dbname='outer-db'>"
        "<named-connections><named-connection><connection server='inner-srv' dbname='inner-db'>"
        "<relation type='table' table='a.b.c' />"
        "</connection></named-connection></named-connections>"
        "<relation type='table' table='[[dbo]].[[fact_tx]]' />"
        "</connection>"
        "</datasource>"
        "<datasource name='ds_sql'>"
        "<connection server='sql-srv' dbname='dw'>"
        "<relation type='text'><!-- c -->SELECT * FROM <![CDATA[dbo.tbl]]> WHERE y = 1<ignored>SELECT 1</ignored>tail</relation>"
        "</connection>"
        "</datasource>"
        "<datasource name='ds_sql_long' caption='Long SQL'>"
        "<connection server='s' dbname='d'>"
        "<relation type='text'>SELECT col_one, col_two, col_three, col_four, col_five,\n"
        "col_six, col_seven, col_eight, col_nine, col_ten, col_eleven, áéíóú_extra FROM big_table</relation>"
        "</connection>"
        "</datasource>"
        "<datasource name='ds_join' caption='Joined'>"
        "<connection server='j' dbname='d'><relation type='join' /></connection>"
        "</datasource>"
        "<datasource name='ds_unknown' caption='Custom'>"
        "<connection server='u' dbname='d'><relation type='stored-proc' /></connection>"
        "</datasource>"
        "<datasource name='ds_extract' caption='Extract Only'>"
        "<connection server='e' dbname='d' />"
        "<extract />"
        "</datasource>"
        "<datasource name='ds_skip' caption='Skipped'>"
        "<connection server='k' dbname='d' />"
        "</datasource>"
        "</datasources></workbook>",
        encoding="utf-8",
    )

    analysis = _assert_connections_parity(monkeypatch, twb)
    assert len(analysis.datasources) == 7
    assert analysis.datasources[0].connection_type == ConnectionType.NATIVE_TABLE
    assert analysis.datasources[1].datasource_caption == ""
    assert analysis.datasources[1].schema_name == "dbo"
    assert analysis.datasources[1].table_name == "fact_tx"
    assert analysis.datasources[2].connection_type == ConnectionType.CUSTOM_SQL
    assert "ignored" not in (analysis.datasources[2].custom_sql or "")
    assert analysis.datasources[4].server is None
    assert analysis.datasources[5].connection_type == ConnectionType.UNKNOWN
    assert analysis.datasources[6].connection_type == ConnectionType.EXTRACT_ONLY

    _assert_report_parity(monkeypatch, analysis)

    root_datasources = tmp_path / "root_ds.twb"
    root_datasources.write_text(
        "<datasources><datasource name='a'><connection><relation type='table' table='t'/></connection></datasource></datasources>",
        encoding="utf-8",
    )
    empty_analysis = _assert_connections_parity(monkeypatch, root_datasources)
    assert empty_analysis.datasources == []
    _assert_report_parity(monkeypatch, empty_analysis)


def test_parity_twbx_package_and_manual_report(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twbx = tmp_path / "packaged.twbx"
    twb_xml = (
        "<workbook><datasources>"
        "<datasource name='ds_pkg' caption='Packaged'>"
        "<connection server='srv' dbname='db'>"
        "<relation type='text'>SELECT * FROM (SELECT id FROM items) q</relation>"
        "</connection>"
        "</datasource>"
        "</datasources></workbook>"
    )
    with zipfile.ZipFile(twbx, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("Data/Extracts/data.txt", "ignored")
        zf.writestr("workbook.twb", twb_xml)

    analysis = _assert_connections_parity(monkeypatch, twbx)
    assert len(analysis.datasources) == 1
    assert analysis.datasources[0].issues[0].issue_type == "select_star"
    report = _assert_report_parity(monkeypatch, analysis)
    assert "Packaged" in report
    assert "SELECT * detectado" in report

    manual = WorkbookConnectionAnalysis(
        file_path="manual.twb",
        datasources=[
            ConnectionAnalysis(
                datasource_name="n1",
                datasource_caption="Table Only",
                connection_type=ConnectionType.NATIVE_TABLE,
                table_name="events",
                schema_name="",
            ),
            ConnectionAnalysis(
                datasource_name="c1",
                datasource_caption="Clean SQL",
                connection_type=ConnectionType.CUSTOM_SQL,
                custom_sql="SELECT id FROM events WHERE day = '2026-01-01'",
                issues=[],
            ),
        ],
    )
    _assert_report_parity(monkeypatch, manual)
