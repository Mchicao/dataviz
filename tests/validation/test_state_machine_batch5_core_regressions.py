import hashlib
import io
import json
import logging
import os
import subprocess
import zipfile
from pathlib import Path
from types import SimpleNamespace

import psycopg2
import pytest
from openpyxl import Workbook
from streamlit.testing.v1 import AppTest

from apps.dataviz_service.runtime.connectors.local import ConnectorLimits
from core import hyper_extract, tom_engine
from core.bpa_validator import BPAValidator
from core.cicd import deploy_and_audit
from core.compilers.pbip.adapter import SCHEMA_VERSION, PBIPFile, PBIPProject
from core.connectors import excel
from core.connectors.postgres import (
    PostgresConfig,
    PostgresConnector,
    PostgresUnsupportedQueryError,
)
from core.contracts.connector import CredentialRef
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression
from core.importers.powerbi import pbix_partial
from core.interfaces.migration_types import MigrationMode, MigrationRequest
from core.migration_pipeline import SourceSecurityPolicyError, write_pbip_project
from core.pbip_manager import PBIPManager
from core.query_executor import validate_columns_sql
from core.sqlbi.dscmd_wrapper import DscmdWrapper
from core.tmdl_manager import TMDLManager
from core.vpax_reader import read_vpax


def _workbook(path: Path, body: str = "") -> Path:
    path.write_text(f"<workbook>{body}</workbook>", encoding="utf-8")
    return path


def _manager(source: Path, output: Path) -> PBIPManager:
    return PBIPManager(
        MigrationRequest(
            source_file=source,
            output_dir=output,
            project_name="Test",
            mode=MigrationMode.PBIRS,
        )
    )


def test_bpa_bundled_rules_can_read_model_fields(tmp_path):
    source = tmp_path / "model.bim"
    source.write_text(
        json.dumps(
            {
                "model": {
                    "tables": [
                        {
                            "name": "Orders",
                            "columns": [
                                {"name": "Order Date", "dataType": "dateTime"},
                                {"name": "Total", "dataType": "decimal"},
                            ],
                            "measures": [{"name": "Revenue"}],
                        }
                    ]
                }
            }
        ),
        encoding="utf-8",
    )
    validator = BPAValidator()
    results = {
        (issue.rule_id, issue.object_name) for issue in validator.validate_model(str(source))
    }
    assert results == {
        ("BPA001", "Orders[Order Date]"),
        ("BPA001", "Orders[Total]"),
        ("BPA002", "Orders[Total]"),
        ("BPA004", "Orders[Revenue]"),
        ("BPA005", "Orders"),
    }
    assert validator._evaluate_rule(
        {"label": "orders", "parts": [1, 2]},
        'object.label.upper() == "ORDERS" and 1 <= len(object["parts"]) < 3',
    )


@pytest.mark.parametrize("expression", ["False and object.keys()", "object._private", "x" * 4097])
def test_bpa_rejects_unsupported_rules_at_admission(tmp_path, expression):
    path = tmp_path / "custom.json"
    path.write_text(json.dumps([{"expression": expression}]), encoding="utf-8")
    with pytest.raises(ValueError, match="BPA rule expression"):
        BPAValidator(str(path))


def test_excel_companion_respects_the_allowed_root(tmp_path):
    root = tmp_path / "package"
    (root / "workbook").mkdir(parents=True)
    source = _workbook(root / "workbook" / "Book.twb")
    outside = tmp_path / "outside.xlsx"
    outside.touch()
    inside = root / "inside.xlsx"
    inside.touch()
    resolve = tom_engine._resolve_local_data_file
    assert resolve(source, str(outside), allowed_root=root) is None
    assert resolve(source, "../../outside.xlsx", allowed_root=root) is None
    assert resolve(source, "../inside.xlsx", allowed_root=root) == inside
    assert resolve(source, str(inside), allowed_root=root, allow_absolute=True) == inside


def test_excel_companion_does_not_follow_links_outside_the_root(tmp_path):
    root = tmp_path / "package"
    root.mkdir()
    source = _workbook(root / "Book.twb")
    external = tmp_path / "outside.xlsx"
    external.touch()
    try:
        (root / "Sales.xlsx").symlink_to(external)
    except OSError:
        pytest.skip("File symlinks are not available")
    assert tom_engine._resolve_local_data_file(source, "Sales.xlsx", allowed_root=root) is None
    assert tom_engine._resolve_local_data_file(source, "Sales .xlsx", allowed_root=root) is None


@pytest.mark.parametrize("extension", ["twb", "twbx"])
def test_legacy_migration_rejects_source_policy_before_staging_or_tom(
    tmp_path, monkeypatch, extension
):
    workbook = _workbook(
        tmp_path / "Book.twb",
        (
            "<datasources><datasource name='Orders'>"
            "<group xmlns:user='http://www.tableausoftware.com/xml/user' name='[Role]' user:ui-builder='identity-set'>"
            "<groupfilter expression=\"USERNAME() = 'sample'\" function='filter'/>"
            "</group></datasource></datasources>"
        ),
    )
    source = workbook
    if extension == "twbx":
        source = tmp_path / "Book.twbx"
        with zipfile.ZipFile(source, "w") as archive:
            archive.write(workbook, "nested/Book.twb")
    monkeypatch.setattr(
        tom_engine, "cargar_librerias_tom", lambda _: pytest.fail("TOM loaded before preflight")
    )
    manager = _manager(source, tmp_path / "out")
    with pytest.raises(SourceSecurityPolicyError):
        manager.create_structure()
    with pytest.raises(SourceSecurityPolicyError):
        tom_engine.ejecutar_migracion_tom(source, manager.semantic_model_folder)
    assert not Path(manager.output_dir).exists()


@pytest.mark.parametrize("count", [0, RuntimeError("serialization failed")])
def test_legacy_migration_cannot_generate_report_after_failed_tom(tmp_path, monkeypatch, count):
    manager = _manager(_workbook(tmp_path / "Book.twb"), tmp_path / "out")
    manager.create_structure()

    def migrate(*args, **kwargs):
        if isinstance(count, Exception):
            raise count
        return count

    monkeypatch.setattr(tom_engine, "ejecutar_migracion_tom", migrate)
    with pytest.raises(RuntimeError):
        manager.generate_semantic_model_with_tom(manager.config.source_file, "bin")
    with pytest.raises(RuntimeError, match="incompleto"):
        manager.generate_report_visuals(str(manager.config.source_file))
    assert not (Path(manager.report_folder) / "report.json").exists()


def test_pbip_rollback_retains_the_backup_if_restoration_fails(tmp_path, monkeypatch):
    manager = _manager(_workbook(tmp_path / "Book.twb"), tmp_path / "out")
    manager.create_structure()
    old_report = Path(manager.report_folder) / "original.json"
    old_report.write_text("original report", encoding="utf-8")
    old_semantic = Path(manager.semantic_model_folder) / "original.tmdl"
    old_semantic.write_text("original model", encoding="utf-8")
    replace = os.replace

    def fail_publish_and_report_restore(source, destination):
        source = Path(source)
        if source.name == "Test.SemanticModel" and Path(destination) == old_semantic.parent:
            raise OSError("publish failed")
        if source.name == "report" and source.parent.name == "__backup":
            raise PermissionError("restore failed")
        return replace(source, destination)

    monkeypatch.setattr(os, "replace", fail_publish_and_report_restore)
    with pytest.raises(RuntimeError, match="Retained backups at .*__backup.*restore failed"):
        manager.create_structure()
    (retained,) = Path(manager.output_dir).glob(".Test.staging-*/__backup/report/original.json")
    assert retained.read_text(encoding="utf-8") == "original report"
    assert old_semantic.read_text(encoding="utf-8") == "original model"


def test_pbip_writer_publishes_only_after_every_artifact_is_written(tmp_path, monkeypatch):
    project = PBIPProject(
        SCHEMA_VERSION,
        "Test",
        "tableau",
        "Test",
        (
            PBIPFile("Test.pbip", "{}", "pbip_entry"),
            PBIPFile("Test.SemanticModel/model.tmdl", "model Test", "tmdl"),
        ),
    )
    output = tmp_path / "out"
    write = Path.write_text

    def interrupted(path, *args, **kwargs):
        assert not output.exists()
        if path.suffix == ".tmdl":
            raise OSError("write failed")
        return write(path, *args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(Path, "write_text", interrupted)
        with pytest.raises(OSError, match="write failed"):
            write_pbip_project(project, output)
    assert list(tmp_path.iterdir()) == []
    assert write_pbip_project(project, output) == output
    assert (output / "Test.SemanticModel/model.tmdl").read_text(encoding="utf-8") == "model Test"
    with pytest.raises(FileExistsError):
        write_pbip_project(project, output)


@pytest.mark.parametrize(
    ("suffix", "member", "read"),
    [
        ("vpax", "DaxModel.json", read_vpax),
        ("pbix", "Report/Layout", pbix_partial.import_powerbi_pbix_partial),
    ],
)
def test_archive_limits_precede_json_expansion(tmp_path, monkeypatch, suffix, member, read):
    path = tmp_path / f"Book.{suffix}"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr(member, json.dumps({"name": "a" * 1000}))
        archive.writestr("extra", "content")
    with monkeypatch.context() as patch:
        patch.setattr(pbix_partial, "_MAX_PBIT_ARCHIVE_FILES", 1)
        with pytest.raises(ValueError, match="central directory|member count"):
            read(str(path))
    with monkeypatch.context() as patch:
        patch.setattr(pbix_partial, "_MAX_ARCHIVE_BYTES", 32)
        with pytest.raises(ValueError, match="file size budget"):
            read(str(path))
    with monkeypatch.context() as patch:
        patch.setattr(pbix_partial, "_MAX_PBIT_EXPANDED_BYTES", 128)
        with pytest.raises(ValueError, match="expanded size budget"):
            read(str(path))
    monkeypatch.setattr(pbix_partial, "_MAX_JSON_BYTES", 128)
    with pytest.raises(ValueError, match="JSON member exceeds size budget"):
        read(str(path))


def test_pbix_streams_provenance_and_sanitizes_layout(tmp_path, monkeypatch):
    path = tmp_path / "Book.pbix"
    config = json.dumps({"singleVisual": {"visualType": "card"}, "password": "synthetic-secret"})
    layout = {
        "sections": [
            {"displayName": "token=synthetic-token", "visualContainers": [{"config": config}]}
        ]
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("Report/Layout", json.dumps(layout))
    expected = hashlib.sha256(path.read_bytes()).hexdigest()
    monkeypatch.setattr(Path, "read_bytes", lambda _: pytest.fail("archive hash must be streamed"))
    document = pbix_partial.import_powerbi_pbix_partial(path, workspace_root=str(tmp_path))
    assert document.provenance.artifact_hash == expected
    assert "synthetic-secret" not in document.to_json()
    assert "synthetic-token" not in document.to_json()
    assert "card" in document.to_json()


def test_dscmd_logs_only_safe_failure_details(monkeypatch, caplog, tmp_path):
    monkeypatch.setattr("core.sqlbi.dscmd_wrapper.shutil.which", lambda path: path)
    connection = "Data Source=private-endpoint;Password=example-password"
    dax = 'EVALUATE ROW("private label", 1)'

    def fail(command, **kwargs):
        raise subprocess.CalledProcessError(17, command, output=connection, stderr=dax)

    monkeypatch.setattr("core.sqlbi.dscmd_wrapper.subprocess.run", fail)
    caplog.set_level(logging.DEBUG)
    wrapper = DscmdWrapper()
    assert not wrapper.generate_vpax(connection, str(tmp_path / "Report.vpax"))
    assert not wrapper.export_query_results(connection, dax, str(tmp_path / "Report.csv"))
    assert caplog.text.count("exit code 17") == 2
    for private in ("private-endpoint", "example-password", "private label"):
        assert private not in caplog.text
    assert list(tmp_path.iterdir()) == []


def test_column_validation_quotes_each_identifier_independently(monkeypatch):
    statements = []
    cursor = SimpleNamespace(
        execute=statements.append,
        description=[('a"b',)],
        fetchall=lambda: [(1,)],
        close=lambda: None,
    )
    connection = SimpleNamespace(cursor=lambda: cursor, close=lambda: None)
    monkeypatch.setattr(psycopg2, "connect", lambda **kwargs: connection)
    result = validate_columns_sql("north.sales", "Annual Orders", ['a"b'], {})
    assert result["data"] == [{'a"b': 1}]
    assert statements == [
        "SET TRANSACTION READ ONLY",
        'SELECT "a""b" FROM "north.sales"."Annual Orders" LIMIT 1',
    ]


@pytest.mark.parametrize("has_previous_csv", [False, True])
def test_hyper_manifest_failure_rolls_back_public_csv(tmp_path, monkeypatch, has_previous_csv):
    source, output = tmp_path / "source.hyper", tmp_path / "sales.csv"
    with source.open("wb") as stream:
        stream.truncate(128 * 1024 * 1024)
    pointer = output.with_suffix(".hyper-export.json")
    if has_previous_csv:
        output.write_text("id\n1\n", encoding="utf-8")
        pointer.write_text("previous manifest", encoding="utf-8")

    def run(command, **kwargs):
        Path(command[-3]).write_text("id\n2\n", encoding="utf-8")
        Path(command[-1]).write_text('{"column_types":{"id":"Int64.Type"}}', encoding="utf-8")
        return SimpleNamespace(returncode=0)

    replace = os.replace

    def interrupt(source, destination):
        if destination == pointer:
            raise PermissionError("manifest is in use")
        return replace(source, destination)

    monkeypatch.setattr(hyper_extract.subprocess, "run", run)
    monkeypatch.setattr(os, "replace", interrupt)
    monkeypatch.setattr(Path, "read_bytes", lambda _: pytest.fail("CSV hash must be streamed"))
    with pytest.raises(PermissionError, match="manifest is in use"):
        hyper_extract.export_hyper_table(source, output)
    if has_previous_csv:
        assert output.read_text(encoding="utf-8") == "id\n1\n"
        assert pointer.read_text(encoding="utf-8") == "previous manifest"
    else:
        assert not output.exists() and not pointer.exists()
    assert list((tmp_path / ".hyper-export-generations").iterdir()) == []


def test_tmdl_removes_only_alert_blocks_and_preserves_file_on_replace_failure(
    tmp_path, monkeypatch
):
    tables = tmp_path / "definition" / "tables"
    tables.mkdir(parents=True)
    file = tables / "Orders.tmdl"
    original = (
        b"table Orders\r\n\tmeasure 'Alerta_Empty' =\r\n\t\tVAR Empty = TRUE()\r\n\r\n"
        b"\t\tRETURN Empty\r\n\tmeasure Remaining = 1\r\n\tmeasure Alerta_Other = ```\r\n"
        b"VAR Alternate = 2\r\nRETURN Alternate\r\n\t\t```\r\n"
        b"\tcolumn Id\r\n\t\tdataType: int64\r\n\tpartition Orders = m\r\n"
    )
    file.write_bytes(original)

    def locked(*args):
        raise PermissionError("file locked")

    manager = TMDLManager(str(tmp_path))
    with monkeypatch.context() as patch:
        patch.setattr(os, "replace", locked)
        assert not manager.remove_measures("Orders")
    assert file.read_bytes() == original
    assert manager.remove_measures("Orders")
    assert file.read_bytes() == (
        b"table Orders\r\n\r\n\tmeasure Remaining = 1\r\n\tcolumn Id\r\n"
        b"\t\tdataType: int64\r\n\tpartition Orders = m\r\n"
    )
    assert list(tables.iterdir()) == [file]


@pytest.mark.parametrize(("lookahead", "late_value"), [(4, 9), (1, "9")])
def test_excel_keeps_values_after_an_initial_null_batch(
    tmp_path, monkeypatch, lookahead, late_value
):
    workbook = Workbook()
    sheet = workbook.active
    for row in [("id", "amount"), (1, None), (2, None), (3, 9)]:
        sheet.append(row)
    workbook.save(tmp_path / "data.xlsx")
    monkeypatch.setattr(excel, "_NULL_TYPE_LOOKAHEAD_ROWS", lookahead)
    result = excel.LocalExcelConnector(tmp_path, "data.xlsx", batch_size=1).materialize(name="test")
    assert result.rows_emitted == 3
    assert [row["amount"] for row in result.dataset.rows] == [None, None, late_value]
    assert len({batch.schema for batch in result.batches}) == 1


def test_postgres_quotes_aliases_and_rejects_duplicate_labels():
    connector = PostgresConnector(
        PostgresConfig("test.invalid", 5432, "db", "test", CredentialRef("test/pg"))
    )
    spec = QuerySpec(
        from_datasource="public.orders",
        select=[
            SelectItem(Expression(kind="field_ref", name="amount"), alias='Sales "net"'),
        ],
    )
    assert connector.compile(spec) == (
        'SELECT "amount" AS "Sales ""net""" FROM "public"."orders"',
        (),
    )
    spec.select.append(SelectItem(Expression(kind="field_ref", name="tax"), alias='Sales "net"'))
    with pytest.raises(PostgresUnsupportedQueryError, match="duplicate output"):
        connector.compile(spec)


def test_postgres_sets_statement_budget_and_checks_cancellation_before_execution():
    executed, fetched, rollbacks = [], [], []
    cursor = SimpleNamespace(
        execute=lambda sql, params: executed.append((sql, params)),
        description=[("amount",)],
        fetchmany=lambda size: fetched.append(size) or [(1,)] * size,
        close=lambda: None,
    )
    connection = SimpleNamespace(cursor=lambda: cursor, rollback=lambda: rollbacks.append(True))
    connector = PostgresConnector(
        PostgresConfig("test.invalid", 5432, "db", "test", CredentialRef("test/pg")),
        connection_factory=lambda config, secret: connection,
    ).connect(lambda _: "synthetic-value")
    spec = QuerySpec(
        from_datasource="public.orders",
        select=[SelectItem(Expression(kind="field_ref", name="amount"))],
    )
    assert connector.query(spec, cancel=lambda: True).stopped_reason == "cancelled"
    assert not executed
    result = connector.query(spec, limits=ConnectorLimits(max_rows=2, max_seconds=2, batch_size=40))
    assert executed[0][0] == "SET LOCAL statement_timeout = %s"
    assert 1 <= executed[0][1][0] <= 2000
    assert executed[1][0].endswith("LIMIT %s") and executed[1][1] == (2,)
    assert fetched == [2] and rollbacks == [True]
    assert result.stopped_reason == "row_limit" and result.rows_emitted == 2
    executed.clear()
    assert connector.query(spec, cancel=lambda: bool(executed)).stopped_reason == "cancelled"
    assert len(executed) == 1 and executed[0][0].startswith("SET LOCAL")


def test_deployment_aborts_on_conflict_unless_overwrite_is_explicit(tmp_path, monkeypatch):
    path = tmp_path / "report.pbix"
    path.touch()
    monkeypatch.setattr(
        deploy_and_audit.msal, "PublicClientApplication", lambda *args, **kwargs: None
    )
    deployer = deploy_and_audit.PowerBIDeployer()
    deployer.token = "synthetic-token"
    uploads = []

    def post(url, *, params, **kwargs):
        uploads.append((url, params))
        return SimpleNamespace(status_code=202, json=lambda: {"id": "test"})

    monkeypatch.setattr(deploy_and_audit.requests, "post", post)
    monkeypatch.setattr(deployer, "_wait_for_import", lambda workspace, import_id: True)
    label = "Order volume & mix"
    assert deployer.deploy_pbip(str(path), "workspace", label)
    assert deployer.deploy_pbip(str(path), "workspace", label, overwrite=True)
    endpoint = deployer.API_BASE + "/groups/workspace/imports"
    assert uploads == [
        (endpoint, {"datasetDisplayName": label, "nameConflict": "Abort"}),
        (endpoint, {"datasetDisplayName": label, "nameConflict": "CreateOrOverwrite"}),
    ]


@pytest.mark.parametrize(
    ("page", "key", "retry"),
    [
        ("analysis_page", "analysis", "Reintentar análisis"),
        ("twb_audit_page", "audit", "Reintentar auditoría"),
    ],
)
@pytest.mark.parametrize("packaged", [False, True])
def test_workbook_pages_produce_fresh_results_and_offer_retry(tmp_path, page, key, retry, packaged):
    app = AppTest.from_string(f"from views.{page} import render\nrender()")
    workbook = _workbook(
        tmp_path / "book.twb", "<worksheets><worksheet name='Sales'/></worksheets>"
    )
    if packaged:
        package = workbook.with_suffix(".twbx")
        with zipfile.ZipFile(package, "w") as archive:
            archive.write(workbook, "nested/book.twb")
        workbook = package
    app.session_state["shared_file_path"] = str(workbook)
    app.run()
    assert not app.exception
    assert app.session_state[f"{key}_results"] is not None
    previous_key = app.session_state[f"{key}_workbook_key"]

    workbook.write_text("not a workbook", encoding="utf-8")
    app.run()
    assert not app.exception and app.error
    assert f"{key}_results" not in app.session_state
    assert app.session_state[f"{key}_workbook_key"] != previous_key
    next(button for button in app.button if button.label == retry).click().run()
    assert not app.exception and app.error


def test_migration_view_reports_incomplete_on_zero_tables(tmp_path, monkeypatch):
    monkeypatch.setattr(PBIPManager, "generate_semantic_model_with_tom", lambda *args: 0)
    app = AppTest.from_string("from views.migration_page import render\nrender()")
    app.session_state["shared_file_path"] = str(_workbook(tmp_path / "source.twb"))
    app.run()
    app.text_input[1].set_value(str(tmp_path / "output"))
    app.button[0].click().run()
    assert not app.exception
    assert any("ninguna tabla" in error.value for error in app.error)
    assert not any("generado con éxito" in message.value for message in app.success)


def test_comparison_detects_changed_connections_with_the_same_caption():
    from views.comparison_page import _connection_changes, process_file

    def upload(endpoint, server, table, connector):
        data = (
            "<workbook><datasources><datasource name='ds' caption='Sales'>"
            "<connection class='federated'><named-connections><named-connection name='primary'>"
            f"<connection endpoint='{endpoint}' server='{server}' class='{connector}'/>"
            "</named-connection></named-connections>"
            f"<relation type='table' table='{table}'/></connection></datasource></datasources>"
            "<worksheets><worksheet name='Sales'><datasource-dependencies datasource='ds'/>"
            "</worksheet></worksheets></workbook>"
        )
        uploaded = io.BytesIO(data.encode())
        uploaded.name = "sales.twb"
        return process_file(uploaded)["datasources"]

    before = upload("endpoint-a", "db-a", "orders", "postgres")
    after = upload("endpoint-b", "db-b", "invoices", "sqlserver")
    assert {change["Campo"] for change in _connection_changes(before, after)} == {
        "Endpoint",
        "Servidor",
        "Tabla",
        "Conector",
    }
    after["Sales"]["connection_type"] = "Custom SQL"
    assert any(
        change["Campo"] == "Tipo de conexión" for change in _connection_changes(before, after)
    )


@pytest.mark.parametrize("packaged", [False, True])
def test_comparison_cleans_temp_workbooks_on_parser_error(monkeypatch, tmp_path, packaged):
    from views import comparison_page

    workbook = _workbook(tmp_path / "book.twb")
    if packaged:
        upload = io.BytesIO()
        with zipfile.ZipFile(upload, "w") as archive:
            archive.write(workbook, "nested/book.twb")
        upload.name = "book.TWBX"
    else:
        upload = io.BytesIO(workbook.read_bytes())
        upload.name = "book.twb"
    upload.seek(0)
    filenames = []

    def parser(path):
        filenames.append(Path(path))
        assert Path(path).exists()
        raise ValueError("parse failed")

    monkeypatch.setattr(comparison_page.mapping_tool, "parse_tableau_workbook", parser)
    with pytest.raises(ValueError, match="parse failed"):
        comparison_page.process_file(upload)
    assert len(filenames) == 1 and not filenames[0].exists()
    if packaged:
        assert not filenames[0].parent.parent.exists()


def test_alert_scan_replaces_previous_tables_even_when_results_are_empty(tmp_path, monkeypatch):
    from views.alert_system_page import alert_gen

    first = _workbook(tmp_path / "first.twb", "<relation type='table' table='[First]'/>")
    second = _workbook(tmp_path / "second.twb", "<relation type='table' table='[Second]'/>")
    monkeypatch.setattr(alert_gen, "find_active_pbi_instances", lambda: [])
    app = AppTest.from_string("from views.alert_system_page import render\nrender()")
    app.session_state["shared_file_path"] = str(first)
    app.run()
    app.button[1].click().run()
    assert app.multiselect[0].value == ["First"]
    app.session_state["shared_file_path"] = str(second)
    app.run()
    assert not app.multiselect and not app.session_state["alert_detected_tables"]
    app.button[1].click().run()
    assert app.multiselect[0].value == ["Second"]
    app.button[0].click().run()
    assert not app.exception
    assert not app.session_state["alert_detected_tables"]
    assert "alert_selected_tables" not in app.session_state
