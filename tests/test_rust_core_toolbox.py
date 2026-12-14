from __future__ import annotations

import itertools
import json
import logging
import os
import secrets
import shutil
import uuid
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

from core import config_manager
from core import rust_core_toolbox as toolbox
from core.alert_dax_templates import AlertDaxGenerator
from core.blending_detector import detect_blending
from core.calculation_extractor import CalculatedField, CalculationType, WorkbookCalculations
from core.db_ui_state import driver_form_fields, resolve_driver_preference
from core.lineage_tracer import generate_mermaid_lineage
from core.materialization_advisor import analyze_materialization_opportunities
from core.pbip_visual_injector import PBIPVisualInjector
from core.report_json_generator import generate_legacy_report
from core.rust_binary import workspace_binary
from core.tmdl_generator import crear_tabla_tmdl, generar_medida_tmdl, generar_uuid
from core.twb_column_auditor import ColumnInfo, DatasourceAudit, WorkbookAudit
from core.twb_modifier import generate_optimized_twb_content
from core.validation.corpus_reconciliation import (
    check_acceptance_evidence,
    count_visual_ids,
    load_manifest,
    reconcile_classification,
)
from core.validation.pbip_case_surrogates import _identifier, discover_case_surrogates
from core.visual_mapper import generar_visual_pbi_basico, mapear_tipo_visual_tableau_a_pbi

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-core-toolbox")
LOGGER = "core.rust_core_toolbox"
TRACKED_DEMOS = [
    "Demos/Sample Superstore Dashboard.twbx",
    "Demos/migration_showcase/RetailOperations.twb",
]


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release core-toolbox worker first"
    monkeypatch.delenv(toolbox.MODE_ENV, raising=False)
    monkeypatch.setenv(toolbox.BINARY_ENV, str(BINARY))


def _deterministic(monkeypatch: pytest.MonkeyPatch) -> None:
    counter = itertools.count()

    def fake_urandom(size: int) -> bytes:
        seed = next(counter).to_bytes(8, "big")
        return (seed * (size // 8 + 1))[:size]

    monkeypatch.setattr(os, "urandom", fake_urandom)
    monkeypatch.setattr(secrets, "token_hex", lambda size=32: fake_urandom(size).hex())


def _run(monkeypatch: pytest.MonkeyPatch, mode: str, call: Callable[[], Any]) -> Any:
    monkeypatch.setenv(toolbox.MODE_ENV, mode)
    _deterministic(monkeypatch)
    try:
        return ("value", call())
    except Exception as error:
        return ("error", type(error), str(error))
    finally:
        monkeypatch.delenv(toolbox.MODE_ENV, raising=False)


def _statuses(caplog: pytest.LogCaptureFixture) -> list[str]:
    return [record.getMessage() for record in caplog.records if record.name == LOGGER]


def _parity(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    call: Callable[[], Any],
    shadow_status: str | None = None,
) -> Any:
    if shadow_status is not None:
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=LOGGER):
            _run(monkeypatch, "shadow", call)
        statuses = _statuses(caplog)
        assert statuses, "shadow mode must report a comparison"
        assert all(f"status={shadow_status} " in status for status in statuses), statuses
    expected = _run(monkeypatch, "python", call)
    native = _run(monkeypatch, "rust", call)
    assert native[0] == expected[0], (native, expected)
    if expected[0] == "value":
        assert toolbox.same(native[1], expected[1]), (native[1], expected[1])
    else:
        assert native[1:] == expected[1:], (native, expected)
    return expected


def _calc(name: str, formula: str, score: Any = 1, caption: str | None = None) -> CalculatedField:
    return CalculatedField(
        name=name,
        caption=caption if caption is not None else name,
        formula=formula,
        datatype="string",
        calc_type=CalculationType.SIMPLE,
        complexity_score=score,
    )


def _write(tmp_path: Path, name: str, content: str | bytes) -> str:
    path = tmp_path / name
    if isinstance(content, bytes):
        path.write_bytes(content)
    else:
        path.write_text(content, encoding="utf-8", newline="")
    return str(path)


def _demo_twbs(tmp_path: Path) -> list[Path]:
    workbooks = []
    for relative in TRACKED_DEMOS:
        source = ROOT / relative
        if source.suffix == ".twb":
            workbooks.append(source)
            continue
        with zipfile.ZipFile(source) as archive:
            member = next(name for name in archive.namelist() if name.endswith(".twb"))
            target = tmp_path / f"{source.stem}.twb"
            target.write_bytes(archive.read(member))
            workbooks.append(target)
    return workbooks


def test_bridge_enforces_request_response_and_time_budgets(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    for bad in (("tuple",), {1, 2}, 2**70, float("nan"), {1: "x"}, object()):
        with pytest.raises(toolbox.RustCoreToolboxError):
            generar_visual_pbi_basico("table", [bad], [], [])
    deep: Any = []
    for _ in range(toolbox.MAX_REQUEST_DEPTH + 2):
        deep = [deep]
    with pytest.raises(toolbox.RustCoreToolboxError):
        generar_visual_pbi_basico("table", [deep], [], [])
    monkeypatch.setattr(toolbox, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(toolbox.RustCoreToolboxError):
        generar_visual_pbi_basico("table", ["x" * 100], [], [])
    monkeypatch.undo()
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    monkeypatch.setenv(toolbox.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(toolbox, "MAX_RESPONSE_BYTES", 128)
    with pytest.raises(toolbox.RustCoreToolboxError):
        generar_visual_pbi_basico("table", ["x" * 200], [], [])
    monkeypatch.setattr(toolbox, "MAX_RESPONSE_BYTES", 64 * 1024 * 1024)
    monkeypatch.setattr(toolbox, "TIMEOUT_SECONDS", -1.0)
    big = _write(tmp_path, "big.twb", "<workbook>" + "<a/>" * 400_000 + "</workbook>")
    with pytest.raises(toolbox.RustCoreToolboxError):
        generate_optimized_twb_content(big, {})


def test_worker_rejects_malformed_protocol_requests() -> None:
    def call(payload: bytes) -> dict[str, Any]:
        return toolbox.parse_response(
            toolbox._invoke(payload, toolbox.time.monotonic() + toolbox.TIMEOUT_SECONDS)
        )

    header = '{"protocol":"' + toolbox.PROTOCOL + '",'
    cases = {
        header + '"op":"db_ui_state","args":{},"op":"x"}': "json_duplicate_key",
        header + '"op":"db_ui_state","args":{}}{}': "json_trailing_data",
        header + '"op":"nope","args":{}}': "unsupported_op",
        header + '"op":"db_ui_state","args":[]}': "bad_args",
        header + '"op":"db_ui_state"}': "bad_argument_keys",
        '{"protocol":"other","op":"db_ui_state","args":{}}': "protocol_mismatch",
        header + '"op":"tmdl_generar_uuid","args":{"random_bytes":"zz"}}': "bad_hex_argument",
        header + '"op":"tmdl_crear_tabla","args":{"nombre_tabla":"t","columnas":["a"],'
        '"conexion_info":{},"dev_mode":false,"lineage_tags":["x"]}}': "bad_lineage_tags",
    }
    for payload, reason in cases.items():
        assert call(payload.encode()) == {
            "protocol": toolbox.PROTOCOL,
            "status": "rejected",
            "reason": reason,
        }


def test_shadow_reports_mismatch_and_rejection_without_changing_results(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(toolbox.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert toolbox.dispatch("probe", lambda: 1, lambda: 2) == 1
        assert toolbox.dispatch("probe", lambda: 1.0, lambda: 1) == 1.0
        assert toolbox.dispatch("probe", lambda: {"a": 1, "b": 2}, lambda: {"b": 2, "a": 1}) == {
            "a": 1,
            "b": 2,
        }

        def rejected() -> int:
            raise toolbox.RustCoreToolboxError("no")

        assert toolbox.dispatch("probe", lambda: 3, rejected) == 3
    assert _statuses(caplog) == [
        "rust_core_toolbox op=probe status=mismatch outcome=value",
        "rust_core_toolbox op=probe status=mismatch outcome=value",
        "rust_core_toolbox op=probe status=mismatch outcome=value",
        "rust_core_toolbox op=probe status=rejected outcome=value",
    ]


def test_db_ui_state_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    _parity(monkeypatch, caplog, lambda: resolve_driver_preference(None, "postgresql"), "match")
    for prev, selected in [
        ("oracle", "redshift"),
        ("sqlserver", "x"),
        ("nope", None),
        (3, 7),
    ]:
        _parity(monkeypatch, caplog, lambda p=prev, s=selected: resolve_driver_preference(p, s))
    for driver in ["oracle", "postgresql", "sqlserver", "mysql", None]:
        _parity(monkeypatch, caplog, lambda d=driver: driver_form_fields(d))


def test_alert_dax_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    rules = [
        {"expression": "SUM('T'[x])", "operator": ">", "threshold": 10, "message": "Alto"},
        {"expression": "[y]", "threshold": 1e-05},
        {"message": None, "threshold": True},
    ]
    for case in [
        {},
        {"check_outdated": True, "date_column": "Fecha", "days_tolerance": 3},
        {"check_empty": False, "check_maintenance": False, "custom_message": "Mensaje ñ"},
        {"kpi_rules": rules, "check_outdated": True, "date_column": "F"},
    ]:
        _parity(
            monkeypatch,
            caplog,
            lambda c=case: AlertDaxGenerator.generate_message_measure("Tabla 'X'", **c),
        )
    for measure in ["Mensaje", 'Alerta "x"']:
        _parity(
            monkeypatch,
            caplog,
            lambda m=measure: AlertDaxGenerator.generate_color_text_measure("T", m),
        )
        _parity(
            monkeypatch,
            caplog,
            lambda m=measure: AlertDaxGenerator.generate_color_bg_measure("T", m),
        )


def test_visual_mapper_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    for kind in ["bar", "Line", "text", "map", "automatic", "", None, "ſquare", "unknown"]:
        _parity(monkeypatch, caplog, lambda k=kind: mapear_tipo_visual_tableau_a_pbi(k))
    rows, cols, measures = ["Region", "Segment"], ["Year"], ["Sales", 3, None, 2.5]
    for kind, colors, use_rows in [
        ("columnChart", ["Category", "Other"], True),
        ("lineChart", None, True),
        ("scatterChart", [], True),
        ("tableEx", None, False),
        ("pieChart", None, True),
        ("card", None, True),
        (5, None, False),
    ]:
        _parity(
            monkeypatch,
            caplog,
            lambda k=kind, c=colors, r=use_rows: generar_visual_pbi_basico(
                k, rows if r else [], cols if r else [], measures if r else [], c
            ),
        )


def test_tmdl_parity(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    _parity(monkeypatch, caplog, generar_uuid, "match")
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    produced = generar_uuid()
    assert uuid.UUID(produced).version == 4 and str(uuid.UUID(produced)) == produced
    monkeypatch.delenv(toolbox.MODE_ENV)
    columns = ["Monto Total", "FECHA_ALTA", "Nombre", "İmporte", "count_x", "date", "Días"]
    table_cases = [
        (True, "Ventas Mensuales", {"Server": "srv", "Database": "db", "Schema": "dw", "Query_SQL_Completa": ' SELECT "a"\r\nFROM t ; '}),
        (False, "2024 datos", {"Query_SQL_Completa": "select * from t limit 5;"}),
        (True, "²dato", {"Query_SQL_Completa": "CUSTOM SQL", "Nombre_Tabla_Redshift": "sch.tabla"}),
        (False, 'x"y', {"Nombre_Tabla_Redshift": "tabla", "Schema": "", "Server": 0, "Database": 12}),
        (True, "", {"Query_SQL_Completa": "　SELECT 1\x1f; "}),
        (False, "Ventas", {}),
    ]
    for dev_mode, name, info in table_cases:
        monkeypatch.setattr(config_manager, "DEV_MODE", dev_mode)
        _parity(monkeypatch, caplog, lambda n=name, i=info: crear_tabla_tmdl(n, columns, i))
    for name, formula in [
        ("Total", "SUM(Ventas[Monto])"),
        ("Longer", "á" * 81),
        ("Multi", "VAR a = 1\nRETURN a"),
        (5, "1"),
    ]:
        _parity(monkeypatch, caplog, lambda n=name, f=formula: generar_medida_tmdl(n, f))


def test_materialization_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    formulas = [
        "CASE [x] WHEN 1 THEN 'a' WHEN 2 THEN 'b' WHEN 3 THEN 'c' WHEN 4 THEN 'd' END",
        "case [x] when 1 then 2 end",
        "IF a THEN 1 ELSEIF b THEN 2 ELSEIF c THEN 3 ELSEIF d THEN 4 END",
        "ELSEIF a ELSEIF b ELSEIF c ELSEIF d",
        "IIF(a,1,IIF(b,2,IIF (c,3,IIF　(d,4,5))))",
        "_IF IF_ 1IF IFx xIF IF",
        "éIF a IF b IF c IF d",
        "ⒶIF IF IF IF",
        "ſtraße if if if if",
        "ıf if if if",
        "IF٠ IF IF IF IF",
        "",
    ]
    calcs = [_calc(f"c{index}", formula) for index, formula in enumerate(formulas)]
    for threshold in (4, 1, 0, 2.5, True, 10**12):
        _parity(
            monkeypatch,
            caplog,
            lambda t=threshold: analyze_materialization_opportunities(calcs, t),
        )


def test_lineage_parity(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    def ds(name: Any, caption: str, columns: list[ColumnInfo]) -> DatasourceAudit:
        return DatasourceAudit(
            name=name,
            caption=caption,
            table=None,
            schema=None,
            server=None,
            database=None,
            total_columns=len(columns),
            used_columns=0,
            unused_columns=0,
            columns=columns,
        )

    def col(name: Any, local: str, used: Any) -> ColumnInfo:
        return ColumnInfo(name=name, local_name=local, data_type="string", is_used=used)

    audit = WorkbookAudit(
        file_path="x.twb",
        workbook_name="x",
        datasources=[
            ds(
                "federated.123",
                'Ventas "Principal" con un nombre muy largo',
                [
                    col(f"[c{i}]", f"Columna número {i} con nombre largo", i % 2 == 0)
                    for i in range(14)
                ],
            ),
            ds(
                "9lives", "Ñandú", [col("ds_9lives", "x", True), col("", "y", 1), col(None, "z", 0)]
            ),
            ds("", "e" * 25, []),
            ds("___", "é" * 26, [col("[c0]", "dup", True)]),
        ],
    )
    calcs = WorkbookCalculations(
        file_path="x.twb",
        calculated_fields=[
            _calc("Calc_1", "x", 3, 'Cálculo "uno" con un caption larguísimo'),
            _calc("c0", "x", 5),
            _calc("low", "x", 2),
            _calc("float", "x", 2.5),
            _calc("bool", "x", True),
            *[_calc(f"many{i}", "x", 10) for i in range(6)],
        ],
    )
    for calc_analysis in (calcs, None, WorkbookCalculations(file_path="x")):
        _parity(monkeypatch, caplog, lambda c=calc_analysis: generate_mermaid_lineage(audit, c))


BLENDING_TWB = """<?xml version='1.0' encoding='utf-8' ?>
<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>
  <worksheets>
    <worksheet name='Blend'>
      <table><view>
        <datasource-dependencies datasource='Primary' />
        <datasource-dependencies datasource='Parameters' />
        <datasource-dependencies datasource='Secondary' />
        <datasource-dependencies datasource='Primary' />
        <nested><datasource-dependencies datasource='Third' /></nested>
      </view></table>
    </worksheet>
    <worksheet name='Single'><datasource-dependencies datasource='Primary' /></worksheet>
    <worksheet><datasource-dependencies datasource='A' /><datasource-dependencies datasource='B' /></worksheet>
    <user:worksheet name='Namespaced'><datasource-dependencies datasource='A' /><datasource-dependencies datasource='B' /></user:worksheet>
    <worksheet name=''><datasource-dependencies datasource='A' /><datasource-dependencies datasource='B' /></worksheet>
  </worksheets>
  <worksheets><worksheet name='Second'><datasource-dependencies datasource='Z' /><datasource-dependencies datasource='Y' /></worksheet></worksheets>
</workbook>
"""


def test_blending_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    paths = [
        _write(tmp_path, "blend.twb", BLENDING_TWB),
        _write(tmp_path, "bom.twb", b"\xef\xbb\xbf" + BLENDING_TWB.encode()),
        _write(tmp_path, "broken.twb", "<workbook><worksheets>"),
        str(tmp_path / "missing.twb"),
        *[str(path) for path in _demo_twbs(tmp_path)],
    ]
    for path in paths:
        result = _parity(monkeypatch, caplog, lambda p=path: detect_blending(p))
        assert result[0] == "value"
    blended = _run(monkeypatch, "rust", lambda: detect_blending(paths[0]))[1]
    assert [(b.worksheet_name, b.all_datasources) for b in blended] == [
        ("Blend", ["Primary", "Secondary", "Third"]),
        ("Second", ["Z", "Y"]),
    ]
    latin = _write(tmp_path, "latin.twb", b"<?xml version='1.0' encoding='latin-1'?><w/>")
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    with pytest.raises(toolbox.RustCoreToolboxError):
        detect_blending(latin)


TWB_EDGE_CASES = {
    "namespaces": (
        "<?xml version='1.0'?>\n<!-- lead -->\n<workbook xmlns:user='urn:user' xmlns:unused='urn:x'"
        " xmlns:xsi='http://www.w3.org/2001/XMLSchema-instance' user:a='1' xml:lang='es'>"
        "<datasources><datasource name='federated.1' caption='Ventas'>"
        "<column name='[A]' datatype='string' hidden='false' user:hidden='x'/>"
        "<column name='[B]'>t<!--c-->u<?pi data?>v</column>"
        "<column name='[C]' hidden='true'/><user:column name='[A]'/>"
        "<column caption='no name'/></datasource>"
        "<datasource name='other'><column name=' [D] '/></datasource></datasources>"
        "<other xsi:type='t' user:k='v'><x:y xmlns:x='urn:late'/></other></workbook>\n<!-- tail -->"
    ),
    "default_namespace": (
        "<workbook xmlns='urn:default'><datasources><datasource name='d'>"
        "<column name='[A]'/></datasource></datasources></workbook>"
    ),
    "escapes": (
        "<workbook a='x&#10;y&#9;z&#13;w' b=\"q'&quot;&lt;&gt;&amp;\" c='tab\tnl\nsp'>"
        "<![CDATA[<raw> & ]]>&lt;&gt;&amp;&apos;&quot;\r\n<e></e><f><![CDATA[]]></f>"
        "<datasources><datasource name='d'><column name='[A]'/></datasource></datasources></workbook>"
    ),
    "doctype": (
        "<?xml version='1.0'?><!DOCTYPE workbook [<!ENTITY co 'Contoso &amp; Co'>]>"
        "<workbook name='&co;'><datasources><datasource name='&co;'><column name='[A]'/>"
        "</datasource></datasources></workbook>"
    ),
    "unicode": (
        "<workbook ñ='á'><datasources><datasource name='Año' caption=''>"
        "<column name='[Día]'/><column name='[Mes]'/></datasource></datasources>"
        "<t>\U0001f600   &#x1F4A9;</t></workbook>"
    ),
}


def test_twb_modifier_parity_on_edge_cases(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    for name, unused in [
        ("namespaces", {"Ventas": ["A", "[B]", " C "], "other": ["D"]}),
        ("default_namespace", {"d": ["A"]}),
        ("escapes", {}),
        ("doctype", {"Contoso & Co": ["A"]}),
        ("unicode", {"": ["Día"], "Año": ["Mes"]}),
    ]:
        path = _write(tmp_path, f"{name}.twb", TWB_EDGE_CASES[name])
        result = _parity(
            monkeypatch, caplog, lambda p=path, u=unused: generate_optimized_twb_content(p, u)
        )
        assert result[0] == "value"
    broken = _write(tmp_path, "broken.twb", "<workbook><datasources>")
    for mode in ("python", "rust"):
        monkeypatch.setenv(toolbox.MODE_ENV, mode)
        with pytest.raises(ValueError, match="Error parseando TWB"):
            generate_optimized_twb_content(broken, {})
        with pytest.raises(FileNotFoundError):
            generate_optimized_twb_content(str(tmp_path / "missing.twb"), {})
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    bad_values = _write(tmp_path, "values.twb", TWB_EDGE_CASES["escapes"])
    with pytest.raises(toolbox.RustCoreToolboxError):
        generate_optimized_twb_content(bad_values, {"d": "A"})
    for index, subset in enumerate(
        [
            "<!ATTLIST column hidden CDATA 'false' role CDATA 'dimension'>",
            "<!ENTITY % decl '<!ATTLIST column hidden CDATA \"false\">'>",
        ]
    ):
        defaulted = _write(
            tmp_path,
            f"defaulted{index}.twb",
            f"<!DOCTYPE workbook [{subset}]><workbook><datasources><datasource name='d'>"
            "<column name='[A]'/></datasource></datasources></workbook>",
        )
        with pytest.raises(toolbox.RustCoreToolboxError):
            generate_optimized_twb_content(defaulted, {"d": ["A"]})
        monkeypatch.setenv(toolbox.MODE_ENV, "shadow")
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=toolbox.__name__):
            shadowed = generate_optimized_twb_content(defaulted, {"d": ["A"]})
        assert 'hidden="true"' in shadowed
        assert "status=rejected" in caplog.text
        monkeypatch.setenv(toolbox.MODE_ENV, "rust")


def test_twb_modifier_parity_on_demo_corpus(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    import xml.etree.ElementTree as ET

    for path in _demo_twbs(tmp_path):
        unused: dict[str, list[str]] = {}
        for index, datasource in enumerate(ET.parse(path).getroot().iter("datasource")):
            names = [column.get("name") or "" for column in datasource.findall("column")]
            key = datasource.get("caption") if index % 2 else datasource.get("name")
            if key:
                unused[key] = names[::2]
        result = _parity(
            monkeypatch, caplog, lambda p=str(path), u=unused: generate_optimized_twb_content(p, u)
        )
        assert result[0] == "value"


REPORT_TWB = """<?xml version='1.0' encoding='utf-8' ?>
<workbook>
  <datasources><datasource name='Parameters'/></datasources>
  <worksheets>
    <worksheet name='Ventas'>
      <table>
        <view><datasources><datasource name='federated.1' caption='[Sales.Data]'/></datasources></view>
        <style><graph type='line'/></style>
        <rows>[federated.1].[none:Region:nk] [federated.1].[sum:Sales:qk]</rows>
        <cols>[federated.1].[yr:Order Date:ok]</cols>
        <encodings><encoding><column name='[federated.1].[sum:Profit:qk]'/></encoding>
        <encoding><column name='[Measure Names]'/></encoding></encodings>
      </table>
    </worksheet>
    <worksheet name='Tabla'>
      <table><view><datasources><datasource name='Parameters' caption='P'/></datasources></view>
      <panes><pane><mark class='Text'/></pane></panes>
      <rows>[a]<!--x-->[b]<inner/>[ignored]</rows><rows>[c.d]</rows></table>
    </worksheet>
    <worksheet name='Mapa'><table><style><graph type=''/></style><mark class='Map'/>
      <rows>[none:nk]</rows><encoding><column name='qk:Lat'/></encoding></table></worksheet>
    <worksheet name='Card'><table><mark class='shape'/><encoding><column name='[x].[Amount]'/></encoding></table></worksheet>
    <worksheet name='Gantt'><table><mark class='gantt'/><rows>[only]</rows></table></worksheet>
    <worksheet name='Pie'><table><mark class='Pie'/><rows>[Seg]</rows><encoding><column name='[V]'/></encoding></table></worksheet>
    <worksheet name='Vacia'/>
    <worksheet name='tooltip hidden'><table/></worksheet>
    <worksheet name='Bars'><table><style><graph type='bar'/></style><rows>[Ventas]</rows></table></worksheet>
    <worksheet name='Ventas'><table><mark class='pie'/></table></worksheet>
  </worksheets>
  <dashboards>
    <dashboard name='Panel'>
      <zones>
        <zone name='Ventas' x='1250' y='300.5' w='9000' h='7000'/>
        <zone name='Tabla' x=' 1_000 ' y='١٢' w='10000' h='8000'><zone name='Mapa'/></zone>
        <zone name='Vacia' x='1' y='1' w='1' h='1'/>
        <zone name='NoExiste'/>
        <zone x='5' y='5'/>
        <zone name='Card' x='1e5' y='0.001' w='10000.0' h='7999'/>
      </zones>
    </dashboard>
    <dashboard><zones><zone name='Gantt' w='1' h='1'/></zones></dashboard>
  </dashboards>
</workbook>
"""


def _report_parity(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    tmp_path: Path,
    source: str,
    shadow_status: str | None = None,
) -> Any:
    folders = {mode: tmp_path / f"report_{mode}" for mode in ("shadow", "python", "rust")}

    def call() -> Any:
        mode = os.environ[toolbox.MODE_ENV]
        shutil.rmtree(folders[mode], ignore_errors=True)
        folders[mode].mkdir()
        output = generate_legacy_report(str(folders[mode]), source, "Model")
        return Path(output).read_bytes() if output else output

    return _parity(monkeypatch, caplog, call, shadow_status)


def test_report_json_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    source = _write(tmp_path, "report.twb", REPORT_TWB)
    result = _report_parity(monkeypatch, caplog, tmp_path, source)
    report = json.loads(result[1])
    assert [section["displayName"] for section in report["sections"]] == [
        "Panel",
        "Dashboard",
        "Pie",
        "Bars",
    ]
    for workbook in _demo_twbs(tmp_path):
        assert _report_parity(monkeypatch, caplog, tmp_path, str(workbook))[0] == "value"
    assert _report_parity(monkeypatch, caplog, tmp_path, str(tmp_path / "missing.twb"))[1] == ""
    broken = _write(tmp_path, "broken.twb", "<workbook>")
    assert _report_parity(monkeypatch, caplog, tmp_path, broken)[1] == ""


def test_report_json_error_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    def workbook(zone: str) -> str:
        return (
            '<workbook><worksheets><worksheet name="W"><table/></worksheet></worksheets>'
            f"<dashboards><dashboard name='D'><zones>{zone}</zones></dashboard></dashboards></workbook>"
        )

    for index, zone in enumerate(
        [
            "<zone name='W' x='abc'/>",
            "<zone name='W' x='1__0'/>",
            "<zone name='W' x=''/>",
            "<zone name='W' x='1_'/>",
            "<zone name='W' x='&#x3000;5' w='&#x661;' h='-'/>",
            '<zone name="a\'b"/>',
            '<zone name="x\']"/>',
            '<zone name="\'"/>',
        ]
    ):
        source = _write(tmp_path, f"error{index}.twb", workbook(zone))
        result = _report_parity(monkeypatch, caplog, tmp_path, source)
        assert result[0] == "error"
    injected = _write(tmp_path, "inject.twb", workbook("<zone name=\"a'][@x='1\"/>"))
    caplog.clear()
    with caplog.at_level(logging.INFO, logger=LOGGER):
        _run(monkeypatch, "shadow", lambda: generate_legacy_report(str(tmp_path), injected, "M"))
    assert _statuses(caplog) == [
        "rust_core_toolbox op=report_json_generate_legacy status=rejected outcome=value"
    ]
    infinite = _write(tmp_path, "inf.twb", workbook("<zone name='W' x='inf'/>"))
    monkeypatch.setenv(toolbox.MODE_ENV, "rust")
    with pytest.raises(toolbox.RustCoreToolboxError):
        generate_legacy_report(str(tmp_path), infinite, "M")


def test_visual_injector_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    template = {
        "visual": {
            "query": [
                {"Entity": "MB5B_Mensuales", "Property": "Mensaje Alerta"},
                {"Entity": "Otra", "Property": "Color Alerta Texto"},
                {"Property": "Color Alerta Fondo", "nested": {"Property": "Texto libre"}},
                {"Property": {"inner": "Alerta"}, "Entity": ["MB5B_Mensuales"]},
                {"Property": {"Mensaje": 1}},
                {"Property": ["x", {"y": "Texto"}]},
                {"Property": 5, "other": None},
                {"Property": "Ventas", "list": [{"Entity": "MB5B_Mensuales"}]},
            ]
        },
        "Property": "Alerta raíz",
        "value": 1.5,
    }
    template_path = tmp_path / "template.json"
    template_path.write_text(json.dumps(template), encoding="utf-8")
    page = tmp_path / "page"

    def inject() -> Any:
        injector = PBIPVisualInjector(str(template_path))
        visual_id = injector.inject_visual(str(page), "Tabla", "Msg", "ColorTexto", "ColorFondo")
        return (page / "visuals" / visual_id / "visual.json").read_text(encoding="utf-8")

    _parity(monkeypatch, caplog, inject)
    template_path.write_text("[1, 2]", encoding="utf-8")
    assert _parity(monkeypatch, caplog, inject)[1] is TypeError


def test_corpus_reconciliation_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    real = dict(load_manifest(ROOT))
    visuals = [
        {"id": "v1", "classification": "oracle_owned", "classification_cause": "ok", "oracle": "o"},
        {"id": "v1", "classification": "bad"},
        {"id": 3, "classification": None, "classification_cause": " ", "oracle": "　"},
        {"id": "v4", "classification": "unsupported", "classification_cause": 1, "oracle": 2},
        "not a visual",
    ]
    manifests: list[Any] = [
        real,
        {"demos": [{"id": "d", "visuals": visuals}, "x", {"id": None, "visuals": "abc"}]},
        {"demos": "nope"},
        {},
        {"demos": [{"id": [1, "a"], "visuals": None}]},
    ]
    for manifest in manifests:
        for function in (count_visual_ids, reconcile_classification):
            _parity(monkeypatch, caplog, lambda f=function, m=manifest: f(m))
    for acceptance, reconciliation in [
        ("accepted", {"capture_evidence": [{"sha256": "h", "visual_id": "v"}, {"sha256": 1}, "x"]}),
        ("accepted", {"capture_evidence": []}),
        ("blocked", None),
        ("not_evaluated", {}),
        ("other", {"capture_evidence": "x"}),
        (1, []),
    ]:
        manifest = {"acceptance": acceptance, "reconciliation": reconciliation}
        _parity(monkeypatch, caplog, lambda m=manifest: check_acceptance_evidence(m))
    _parity(monkeypatch, caplog, lambda: check_acceptance_evidence({}))


def test_case_surrogate_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    for token in ["'a''b'", "  'x'  ", "'", "''", "plain", "　'q'\x1f", "'unterminated", ""]:
        _parity(monkeypatch, caplog, lambda t=token: _identifier(t))

    def project(files: dict[str, str]) -> Path:
        root = tmp_path / f"p{len(list(tmp_path.iterdir()))}"
        for relative, content in files.items():
            target = root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8", newline="")
        return root

    ok = project(
        {
            "b/tables/sales.tmdl": (
                "table 'sales'' table'\n\tcolumn '__s1' = expr\n\t\tannotation PBI_Bridge_CaseOriginal = \"Maker\"\r\n"
                '\tcolumn plain\x1f\n\t\tannotation  PBI_Bridge_CaseOriginal="Ma\\u00f1ana"  \n'
                "\tcolumn '__s1' \t\tannotation PBI_Bridge_CaseOriginal = \"Maker\"\n"
                'table other\x0c\tcolumn c\n\t\tannotation PBI_Bridge_CaseOriginal = "z"\n'
            ),
            "a/tables/first.tmdl": '\tcolumn orphan\n\t\tannotation PBI_Bridge_CaseOriginal = "x"\ntable t\n',
        }
    )
    result = _parity(monkeypatch, caplog, lambda: discover_case_surrogates(ok))
    assert result[1] == {
        ("sales' table", "Maker"): "__s1",
        ("sales' table", "Mañana"): "plain",
        ("other", "z"): "c",
    }
    for content in [
        "table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = 5\n",
        'table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = ""\n',
        "table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = NaN\n",
        "table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = not json\n",
        'table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = "x" trailing\n',
        'table t\n\tcolumn a\n\t\tannotation PBI_Bridge_CaseOriginal = "x"\n'
        '\tcolumn b\n\t\tannotation PBI_Bridge_CaseOriginal = "x"\n',
    ]:
        root = project({"m.tmdl": content})
        assert (
            _parity(monkeypatch, caplog, lambda r=root: discover_case_surrogates(r))[0] == "error"
        )
