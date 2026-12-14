from __future__ import annotations

import zipfile
from pathlib import Path

import pytest

from core import rust_twb_column_auditor as bridge
from core import twb_column_auditor
from core.rust_binary import workspace_binary
from core.twb_column_auditor import ColumnInfo, DatasourceAudit, WorkbookAudit

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-twb-column-auditor")
LOGGER = "core.rust_twb_column_auditor"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release twb-column-auditor worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_twb_parity(monkeypatch: pytest.MonkeyPatch, twb_path: Path) -> WorkbookAudit:
    expected = twb_column_auditor._audit_twb_python(str(twb_path))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched_auto = twb_column_auditor.audit_tableau_file(str(twb_path))
    assert bridge._same(dispatched_auto, expected), (dispatched_auto, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_twbx_parity(monkeypatch: pytest.MonkeyPatch, twbx_path: Path) -> WorkbookAudit:
    expected = twb_column_auditor._audit_twbx_python(str(twbx_path))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched_auto = twb_column_auditor.audit_tableau_file(str(twbx_path))
    assert bridge._same_twbx_audit(dispatched_auto, expected), (dispatched_auto, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def _assert_report_parity(monkeypatch: pytest.MonkeyPatch, audit: WorkbookAudit) -> str:
    expected = twb_column_auditor._generate_audit_report_python(audit)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = twb_column_auditor.generate_audit_report(audit)
    assert dispatched == expected
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = b'{"protocol":"dataviz.twb_column_auditor.v1","op":"audit_twb","file_path":"a.twb","xml":"<workbook/>","xml":"<workbook/>"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed = bridge.parse_response(raw)
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.twb_column_auditor.v1","op":"audit_twb","file_path":"a.twb","xml":"<workbook/>"}{}'
    raw_trailing = bridge._invoke(trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed_trailing = bridge.parse_response(raw_trailing)
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_parity_twb_auditing_edge_cases(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twb = tmp_path / "complex_audit.twb"
    twb.write_text(
        "\ufeff"
        "<?xml version='1.0' encoding='utf-8'?>"
        "<workbook>"
        "<datasources>"
        "<datasource name='Parameters' caption='Parameters'>"
        "<column name='[Param1]' datatype='string'/>"
        "</datasource>"
        "<datasource name='ds1' caption='Primary Sales'>"
        "<connection class='federated' server='sql.prod' dbname='Analytics' schema='dbo'>"
        "<named-connections><named-connection><connection class='sqlserver'/></named-connection></named-connections>"
        "<relation type='table' table='[dbo].[orders]'/>"
        "</connection>"
        "<metadata-record class='column'>"
        "<remote-name>OrderID</remote-name>"
        "<local-name>[OrderID]</local-name>"
        "<local-type>integer</local-type>"
        "<width>4</width>"
        "<aggregation>Sum</aggregation>"
        "</metadata-record>"
        "<metadata-record class='column'>"
        "<remote-name>CustomerNote</remote-name>"
        "<local-name>[CustomerNote]</local-name>"
        "<local-type>string</local-type>"
        "<width>120</width>"
        "</metadata-record>"
        "<metadata-record class='column'>"
        "<remote-name>EmptyTypeCol</remote-name>"
        "<local-name>[EmptyTypeCol]</local-name>"
        "<local-type/>"
        "<width/>"
        "<aggregation/>"
        "</metadata-record>"
        "<metadata-record class='column'>"
        "<remote-name>HiddenMeta</remote-name>"
        "<local-name>[HiddenMeta]</local-name>"
        "<local-type>string</local-type>"
        "<width>60</width>"
        "</metadata-record>"
        "<metadata-record class='column'>"
        "<remote-name/>"
        "<local-name>[Ignored]</local-name>"
        "</metadata-record>"
        "<column name='[HiddenMeta]' datatype='string' hidden='true'/>"
        "<column name='[OrderID]' datatype='integer'/>"
        "<column name='[CalcFromMeta]' datatype='real'/>"
        "<column name='[CalcMargin]' datatype='real'><calculation formula='[OrderID] * 2'/></column>"
        "<column name='[EntityUsed]' datatype='date'/>"
        "<column name='[CdataUsed]' datatype='datetime'/>"
        "<column name='[CommentOnly]' datatype='string'/>"
        "<column name='[ParamRef]' datatype='string'/>"
        "<column name='[RemoteMatch]' datatype='string'/>"
        "<metadata-record class='column'>"
        "<remote-name>RemoteAlias</remote-name>"
        "<local-name>[RemoteLocal]</local-name>"
        "<local-type>string</local-type>"
        "</metadata-record>"
        "</datasource>"
        "<datasource name='ds_direct'>"
        "<connection class='postgres' server='pg-srv' dbname='warehouse'>"
        "<relation type='table' table='simple_tbl'/>"
        "</connection>"
        "<column name='[ColA]' datatype='boolean'/>"
        "</datasource>"
        "<datasource name='ds_fed_only'>"
        "<connection class='federated'/>"
        "</datasource>"
        "</datasources>"
        "<worksheets>"
        "<worksheet name='Overview'>"
        "<!-- [CommentOnly] -->"
        "<datasource-dependencies datasource='ds1'>"
        "<column name='[OrderID]'/>"
        "</datasource-dependencies>"
        "<datasource-dependencies datasource='ds1'>"
        "<column name='[CalcMargin]'/>"
        "</datasource-dependencies>"
        "<encoding column='[RemoteAlias]'/>"
        "<filter column='[ds1].[IgnoredQualified]'/>"
        "<text>&#91;EntityUsed&#93; <![CDATA[[CdataUsed]]]></text>"
        "<formula>[Parameters].[ParamRef]</formula>"
        "</worksheet>"
        "<worksheet name='Detail'>"
        "<datasource-dependencies datasource='ds1'>"
        "<column name='[OrderID]'/>"
        "</datasource-dependencies>"
        "</worksheet>"
        "<worksheet name='NoDeps'>"
        "<encoding column='[ColA]'/>"
        "</worksheet>"
        "</worksheets>"
        "<dashboards><dashboard name='D1'/><dashboard name='D2'/></dashboards>"
        "</workbook>",
        encoding="utf-8",
    )

    audit = _assert_twb_parity(monkeypatch, twb)
    assert audit.worksheets_count == 3
    assert audit.dashboards_count == 2
    assert len(audit.datasources) == 3

    ds1 = audit.datasources[0]
    assert ds1.connection_class == "sqlserver"
    assert ds1.table == "[orders"
    order_col = next(c for c in ds1.columns if c.local_name == "OrderID")
    assert order_col.is_used is True
    assert order_col.used_in_worksheets == ["Overview", "Overview", "Detail"]

    comment_col = next(c for c in ds1.columns if c.local_name == "CommentOnly")
    assert comment_col.is_used is False

    entity_col = next(c for c in ds1.columns if c.local_name == "EntityUsed")
    assert entity_col.is_used is True

    cdata_col = next(c for c in ds1.columns if c.local_name == "CdataUsed")
    assert cdata_col.is_used is True

    remote_col = next(c for c in ds1.columns if c.local_name == "RemoteLocal")
    assert remote_col.is_used is True
    assert remote_col.used_in_worksheets == []

    assert audit.datasources[1].connection_class == "postgres"
    assert audit.datasources[2].connection_class is None

    _assert_report_parity(monkeypatch, audit)


def test_parity_twbx_and_report_formatting(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twbx = tmp_path / "pkg_audit.twbx"
    cols_xml = "".join(
        f"<metadata-record class='column'><remote-name>col_{i}_id</remote-name>"
        f"<local-name>[col_{i}_id]</local-name><local-type>string</local-type>"
        f"<width>{40 + i}</width></metadata-record>"
        for i in range(15)
    )
    twb_xml = (
        "<workbook><datasources><datasource name='ds_pkg' caption='Wide Pkg'>"
        "<connection server='srv' dbname='db'><relation type='table' table='fact'/></connection>"
        f"{cols_xml}"
        "<column name='[col_0_id]' hidden='true'/>"
        "</datasource></datasources>"
        "<worksheets><worksheet name='S1'><datasource-dependencies datasource='ds_pkg'>"
        "<column name='[col_1_id]'/>"
        "</datasource-dependencies></worksheet></worksheets>"
        "</workbook>"
    )
    with zipfile.ZipFile(twbx, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("Data/Extracts/data.txt", "ignored")
        zf.writestr("inner_wb.twb", twb_xml)

    twbx_audit = _assert_twbx_parity(monkeypatch, twbx)
    assert twbx_audit.workbook_name == "inner_wb"
    report = _assert_report_parity(monkeypatch, twbx_audit)
    assert "... y 4 más" in report

    with pytest.raises(ValueError):
        twb_column_auditor.audit_tableau_file(str(tmp_path / "bad.xlsx"))

    manual_empty = WorkbookAudit(file_path="empty.twb", workbook_name="Empty")
    _assert_report_parity(monkeypatch, manual_empty)

    manual_rich = WorkbookAudit(
        file_path="rich.twb",
        workbook_name="Rich",
        worksheets_count=2,
        dashboards_count=1,
        total_columns=55,
        total_used=50,
        total_unused=5,
        datasources=[
            DatasourceAudit(
                name="ds_opt",
                caption="Optimized DS",
                table=None,
                schema="",
                server=None,
                database=None,
                total_columns=55,
                used_columns=50,
                unused_columns=5,
                hidden_columns=5,
                columns=[
                    ColumnInfo(
                        name=f"c_{i}",
                        local_name=f"c_{i}",
                        data_type="integer",
                        width=0 if i == 0 else None,
                        is_used=(i < 50),
                        is_hidden=(i >= 50),
                    )
                    for i in range(55)
                ],
            )
        ],
    )
    rich_report = _assert_report_parity(monkeypatch, manual_rich)
    assert "Workbook ya está completamente optimizado" in rich_report
    assert "Tabla Ancha (55 cols)" in rich_report
    assert "Tabla: None" in rich_report
    assert "Servidor: None" in rich_report
