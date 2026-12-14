import hashlib
import html
import json
import os
import sys
import time
import xml.etree.ElementTree as ET
from datetime import UTC, datetime
from pathlib import Path
from zipfile import ZipFile

import pytest

from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.migration_job import TableauMigrationHandler
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from core.importers.tableau import (
    TableauImporter,
    _tableau_literal,
    _worksheet_title,
    import_tableau,
    open_tableau_package,
)
from core.importers.tableau_rust import (
    BINARY_ENV,
    ENGINE_ENV,
    PROTOCOL,
    RustImportFailed,
    difference_count,
    parse_envelope,
    run_bounded,
)
from core.materialize_tableau import materialize_tableau_datasets
from tests.importers.test_tableau_source_ast import (
    _DASHBOARD_CONTROLS_TWB_XML,
    _NAMESPACED_LEAF_TWB_XML,
    _PLACEHOLDER_SHELVES_TWB_XML,
    _SAMPLE_TWB_XML,
)

_PACKAGED_XML = """<workbook><datasources><datasource name='Sales'>
<connection class='textscan' filename='Data/sales.csv'/>
<column name='[Region]' datatype='string' role='dimension'/>
<column name='[Amount]' datatype='real' role='measure'/>
</datasource></datasources><worksheets><worksheet name='Totals'><table>
<view><datasource-dependencies datasource='Sales'/></view>
<cols>[Sales].[Region]</cols><rows>[Sales].[sum:Amount:qk]</rows>
<panes><pane><mark class='bar'/></pane></panes>
</table></worksheet></worksheets></workbook>"""


@pytest.mark.parametrize("name", ["x" * 65_536, "é" * 32_768], ids=["ascii", "utf8"])
def test_title_expansion_is_bounded_before_replacement(name: str) -> None:
    element = ET.fromstring(
        "<worksheet><title><![CDATA[" + "<Sheet Name>" * 16 + "]]></title></worksheet>"
    )
    assert _worksheet_title(element, name) == name * 16
    title = element.find("title")
    assert title is not None and title.text is not None
    title.text += "<Sheet Name>"
    with pytest.raises(ValueError, match="Worksheet title exceeds scalar limit"):
        _worksheet_title(element, name)


def test_boolean_members_preserve_unicode_text() -> None:
    assert _tableau_literal("TRUE") is True
    assert _tableau_literal("False") is False
    assert _tableau_literal("falſe") == "falſe"
    assert _tableau_literal("España") == "España"


@pytest.fixture
def binary(monkeypatch: pytest.MonkeyPatch) -> Path:
    raw = os.environ.get(BINARY_ENV)
    if not raw:
        pytest.skip("Configure the absolute prebuilt Tableau Rust CLI to exercise the engine")
    path = Path(raw)
    if not path.is_absolute() or not path.is_file():
        pytest.fail("The configured Tableau Rust CLI must be an existing absolute file")
    monkeypatch.setenv(BINARY_ENV, str(path))
    return path


def _source(tmp_path: Path, xml: str = _SAMPLE_TWB_XML) -> Path:
    path = tmp_path / "synthetic.twb"
    path.write_text(xml, encoding="utf-8")
    return path


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_real_import_rejects_expanded_title(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, engine: str
) -> None:
    monkeypatch.setenv(ENGINE_ENV, engine)
    name = "W" * 65_536
    xml = (
        f"<workbook><worksheets><worksheet name='{name}'><title><![CDATA["
        + "<Sheet Name>" * 17
        + "]]></title></worksheet></worksheets></workbook>"
    )
    with pytest.raises((ValueError, RustImportFailed)) as error:
        import_tableau(_source(tmp_path, xml))
    assert name not in str(error.value)
    if isinstance(error.value, RustImportFailed):
        assert error.value.code == "scalar_limit"
    else:
        assert str(error.value) == "Worksheet title exceeds scalar limit"


def _archive(tmp_path: Path) -> Path:
    path = tmp_path / "synthetic.twbx"
    with ZipFile(path, "w") as archive:
        archive.writestr("different-workbook-name.twb", _PACKAGED_XML)
        archive.writestr("Data/sales.csv", "Region,Amount\nWest,10\nEast,20\nWest,5\n")
    return path


def test_python_default_and_cheap_shadow_skip(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.delenv(ENGINE_ENV, raising=False)
    monkeypatch.delenv(BINARY_ENV, raising=False)
    importer = TableauImporter(_source(tmp_path))
    expected = importer.import_ast()
    assert importer.last_import_outcome.as_log() == {
        "mode": "python",
        "engine": "python",
        "status": "selected",
        "reason": None,
        "differences": 0,
    }
    monkeypatch.setenv(ENGINE_ENV, "shadow")
    monkeypatch.setattr(
        "core.importers.tableau_rust.import_with_rust",
        lambda *_: pytest.fail("No process should run"),
    )
    assert importer.import_ast() == expected
    assert importer.last_import_outcome.status == "skipped"
    assert importer.last_import_outcome.reason == "binary_not_configured"


@pytest.mark.parametrize(
    "configuration,code",
    [
        (None, "binary_not_configured"),
        ("relative.exe", "binary_path_not_absolute"),
        ("missing", "binary_missing"),
        ("script.cmd", "binary_not_executable"),
    ],
)
def test_rust_configuration_fails_closed(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, configuration: str | None, code: str
) -> None:
    monkeypatch.setenv(ENGINE_ENV, "rust")
    if configuration is None:
        monkeypatch.delenv(BINARY_ENV, raising=False)
    else:
        monkeypatch.setenv(
            BINARY_ENV,
            configuration
            if code == "binary_path_not_absolute"
            else str((tmp_path / configuration).resolve()),
        )
    with pytest.raises(RustImportFailed) as error:
        import_tableau(_source(tmp_path))
    assert error.value.code == code


def test_invalid_mode_is_not_silently_selected(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(ENGINE_ENV, "other")
    with pytest.raises(ValueError, match="must be python, shadow or rust"):
        import_tableau(_source(tmp_path))


@pytest.mark.parametrize(
    "xml",
    [
        _SAMPLE_TWB_XML,
        _NAMESPACED_LEAF_TWB_XML,
        _PLACEHOLDER_SHELVES_TWB_XML,
        _DASHBOARD_CONTROLS_TWB_XML,
    ],
)
def test_exact_ast_through_import_package_and_direct_api(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, xml: str
) -> None:
    path = _source(tmp_path, xml)
    importer = TableauImporter(path, workspace_root=tmp_path)
    with open_tableau_package(path) as package:
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = importer.import_package(package).to_dict()
        monkeypatch.setenv(ENGINE_ENV, "shadow")
        assert importer.import_package(package).to_dict() == expected
        assert importer.last_import_outcome.status == "match"
        monkeypatch.setenv(ENGINE_ENV, "rust")
        monkeypatch.setattr(
            importer,
            "_import_package_python",
            lambda _: pytest.fail("Rust mode must not invoke Python XML parsing"),
        )
        assert importer.import_package(package).to_dict() == expected
        assert importer.last_import_outcome.engine == "rust"
    monkeypatch.setattr(
        TableauImporter,
        "_import_package_python",
        lambda *_: pytest.fail("Direct API must use Rust"),
    )
    assert import_tableau(path, workspace_root=tmp_path).to_dict() == expected


def test_archive_provenance_and_real_materializer(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    path = _archive(tmp_path)
    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setattr(
        TableauImporter, "_import_package_python", lambda *_: pytest.fail("Rust import required")
    )
    with open_tableau_package(path) as package:
        ast = TableauImporter(path, workspace_root=tmp_path).import_package(package)
        assert ast.provenance.artifact_hash == hashlib.sha256(path.read_bytes()).hexdigest()
        assert (
            ast.provenance.artifact_hash
            != hashlib.sha256(package.workbook_path.read_bytes()).hexdigest()
        )
        assert ast.provenance.artifact_path == "synthetic.twbx"
        assert ast.root.name == "synthetic"
        assert ast.metadata == {"source_name": "synthetic.twbx"}
        data = materialize_tableau_datasets(ast, package)["Sales"]
    assert len(data.rows) == 3
    assert sum(row["Amount"] for row in data.rows) == 35.0
    assert sum(row["Amount"] for row in data.rows if row["Region"] == "West") == 15.0


def test_actual_service_caller_uses_configured_cli(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    source = _archive(tmp_path).read_bytes()
    backend = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/synthetic.twbx"
    backend.put_if_absent(key, source)
    job = Job(
        id="job-a",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="TABLEAU_COMPILE",
        status=JobStatus.RUNNING,
        idempotency_key="request-a",
        created_at=datetime.now(UTC),
    )
    monkeypatch.setenv(ENGINE_ENV, "rust")
    monkeypatch.setattr(
        TableauImporter,
        "_import_package_python",
        lambda *_: pytest.fail("Service caller must use Rust"),
    )
    checkpoints = []
    result = TableauMigrationHandler(backend)(
        job, {"source_key": key, "source_name": "synthetic.twbx"}, checkpoints.append
    )
    ast_key = next(
        k for k in result.result["artifact_keys"] if k.endswith("neutral/source_ast.json")
    )
    ast = json.loads(backend.get(ast_key))
    assert ast["provenance"]["artifact_hash"] == hashlib.sha256(source).hexdigest()
    assert result.materialization["datasets"]["Sales"].rows == (
        {"Region": "West", "Amount": 10.0},
        {"Region": "East", "Amount": 20.0},
        {"Region": "West", "Amount": 5.0},
    )
    assert [c["step"] for c in checkpoints][:2] == ["source_ast", "neutral_ir"]
    assert result.result["runtime_materialized"] is True


def test_shadow_is_exact_redacted_and_python_authoritative(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    importer = TableauImporter(_source(tmp_path))
    monkeypatch.setenv(ENGINE_ENV, "python")
    expected = importer.import_ast()
    payload = expected.to_dict()
    payload["root"]["attributes"]["Sensitive key"] = "private-value"
    from core.contracts.source_ast import SourceAST

    candidate = SourceAST.from_dict(payload)
    monkeypatch.setenv(ENGINE_ENV, "shadow")
    monkeypatch.setattr("core.importers.tableau_rust.import_with_rust", lambda *_: candidate)
    with caplog.at_level("INFO", logger="core.importers.tableau_rust"):
        assert importer.import_ast() == expected
    assert importer.last_import_outcome.status == "mismatch"
    assert importer.last_import_outcome.differences == 1
    rendered = json.dumps(importer.last_import_outcome.as_log()) + caplog.text
    assert "private-value" not in rendered
    assert "Sensitive key" not in rendered
    assert str(tmp_path) not in rendered
    assert difference_count({"a": True}, {"a": 1}) == 1
    assert difference_count({"a": None}, {}) == 1
    assert difference_count([1, 2], [2, 1]) == 2


@pytest.mark.parametrize(
    "xml,code",
    [
        ("<!DOCTYPE workbook><workbook/>", "unsafe_xml"),
        (
            "<!DOCTYPE workbook [<!ENTITY ext SYSTEM 'http://example.invalid/secret'>]><workbook>&ext;</workbook>",
            "unsafe_xml",
        ),
        ("<workbook>" + "<x>" * 65 + "</x>" * 65 + "</workbook>", "depth_limit"),
        ("<workbook><x value='" + "x" * (1024 * 1024 + 1) + "'/></workbook>", "scalar_limit"),
        ("<workbook><x></workbook>", "invalid_xml"),
    ],
    ids=["empty-dtd", "external-entity", "depth", "scalar", "malformed"],
)
def test_rust_rejects_unsafe_or_unbounded_xml(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, xml: str, code: str
) -> None:
    monkeypatch.setenv(ENGINE_ENV, "rust")
    with pytest.raises(RustImportFailed) as error:
        import_tableau(_source(tmp_path, xml))
    assert error.value.code == code


def test_shadow_rejection_is_explicit_and_keeps_oracle(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    path = _source(tmp_path, "<!DOCTYPE workbook><workbook/>")
    monkeypatch.setenv(ENGINE_ENV, "shadow")
    importer = TableauImporter(path)
    assert importer.import_ast().root.origin_tag == "workbook"
    assert importer.last_import_outcome.reason == "unsafe_xml"
    assert importer.last_import_outcome.status == "rejected"
    assert importer.last_import_outcome.engine == "python"


def test_non_utf8_declaration_and_unknown_compact_content_are_explicit(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    importer = TableauImporter(_source(tmp_path))
    for xml, reason in [
        ("<?xml version='1.0' encoding='ISO-8859-1'?><workbook/>", "unsupported_encoding"),
        (
            "<workbook><datasources><datasource name='D'><column name='[A]'><future/></column></datasource></datasources></workbook>",
            "unsupported_structure",
        ),
    ]:
        importer.source_path.write_text(xml, encoding="utf-8")
        monkeypatch.setenv(ENGINE_ENV, "rust")
        with pytest.raises(RustImportFailed) as error:
            importer.import_ast()
        assert error.value.code == reason
        monkeypatch.setenv(ENGINE_ENV, "shadow")
        assert importer.import_ast().root.kind.value == "document"
        assert importer.last_import_outcome.reason == reason


def test_packaged_path_suffix_and_empty_geometry_keep_oracle_behavior(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    xml = """<workbook><datasources><datasource name='D'>
    <connection filename='Data/.csv'/><connection filename='Data/a.csv/.'/>
    </datasource></datasources><dashboards><dashboard name='Dashboard'><zones>
    <zone type='filter' field='[D].[Field]' w='' width='20'/>
    </zones></dashboard></dashboards></workbook>"""
    importer = TableauImporter(_source(tmp_path, xml))
    with open_tableau_package(importer.source_path) as package:
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = importer.import_package(package).to_dict()
        monkeypatch.setenv(ENGINE_ENV, "rust")
        assert difference_count(expected, importer.import_package(package).to_dict()) == 0
    assert expected["root"]["children"][0]["attributes"]["packaged_files"] == ["Data/a.csv/."]
    assert expected["root"]["children"][1]["attributes"]["controls"][0]["layout"]["width"] == 0.0


def test_categorical_numeric_mapping_keys_keep_python_literal_identity(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    values = [
        "1e-6",
        "1e-5",
        "1e16",
        "1e20",
        "-0.0",
        "true",
        "'quoted'",
        "1__2",
        "-99999999999999999999999999999",
    ]
    bins = "".join(f"<value>{html.escape(value)}</value>" for value in values)
    xml = f"""<workbook><datasources><datasource name='D'><column name='[Group]'>
    <calculation class='categorical-bin' column='[Source]'><bin value='&quot;target&quot;'>{bins}</bin></calculation>
    </column></datasource></datasources></workbook>"""
    importer = TableauImporter(_source(tmp_path, xml))
    with open_tableau_package(importer.source_path) as package:
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = importer.import_package(package).to_dict()
        monkeypatch.setenv(ENGINE_ENV, "rust")
        assert difference_count(expected, importer.import_package(package).to_dict()) == 0


def test_runner_bounds_time_output_exit_and_stdin() -> None:
    started = time.monotonic()
    with pytest.raises(RustImportFailed) as timeout:
        run_bounded(
            [sys.executable, "-c", "import time;time.sleep(30)"],
            b"x" * 1_000_000,
            timeout_seconds=0.2,
        )
    assert timeout.value.code == "timeout"
    assert time.monotonic() - started < 10
    with pytest.raises(RustImportFailed) as overflow:
        run_bounded(
            [sys.executable, "-c", "import sys;sys.stdout.write('x'*1_000_000)"],
            b"",
            max_output_bytes=1024,
        )
    assert overflow.value.code == "output_limit"
    with pytest.raises(RustImportFailed) as failed:
        run_bounded(
            [sys.executable, "-c", "import sys;sys.stderr.write('secret');sys.exit(3)"], b""
        )
    assert failed.value.code == "exit_status"
    assert "secret" not in str(failed.value)
    assert (
        run_bounded(
            [sys.executable, "-c", "import sys;sys.stdout.buffer.write(sys.stdin.buffer.read())"],
            b"ok",
        )
        == b"ok"
    )


@pytest.mark.parametrize(
    "payload,code",
    [
        (b"not json", "malformed_output"),
        (json.dumps({"protocol": "other"}).encode(), "protocol"),
        (
            json.dumps(
                {"protocol": PROTOCOL, "status": "rejected", "code": "private-path"}
            ).encode(),
            "protocol",
        ),
        (
            json.dumps({"protocol": PROTOCOL, "status": "ok", "source_ast": {}}).encode(),
            "invalid_source_ast",
        ),
    ],
)
def test_invalid_envelopes_are_sanitized(payload: bytes, code: str) -> None:
    with pytest.raises(RustImportFailed) as error:
        parse_envelope(payload)
    assert error.value.code == code


@pytest.mark.parametrize(
    "literal", ['"say \\"red\\""', "'it\\'s red'", r"'C:\\Temp'", "True", "1", "-12", "1.25", "1e3"]
)
def test_literals_unknowns_dependencies_and_source_qualifiers(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path, literal: str
) -> None:
    member = html.escape(literal, quote=True)
    xml = f"""<workbook xmlns:user='urn:user'><future user:key='kept'>before<nested/>tail</future>
    <datasources><datasource name='Orders'><column name='[Region]'/>
    <extract><connection dbname='Data/source.hyper'><cols><map key='[Region]' value='[Physical_42].[Region]'/></cols></connection></extract>
    <group name='[Security]' user:ui-builder='identity-set'><groupfilter function='filter' expression="USERNAME() = 'user'"><groupfilter function='member' level='[Region]' member='{member}'/></groupfilter></group>
    </datasource></datasources><worksheets><worksheet name='W'><table><view><datasource-dependencies datasource='Orders'>
    <column name='[Unsupported]' datatype='real'><calculation formula='UNKNOWN([Region])'/></column>
    </datasource-dependencies><filter column='[Unsupported]'><groupfilter function='member' member='{member}'/></filter></view></table></worksheet></worksheets></workbook>"""
    importer = TableauImporter(_source(tmp_path, xml))
    with open_tableau_package(importer.source_path) as package:
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = importer.import_package(package).to_dict()
        monkeypatch.setenv(ENGINE_ENV, "rust")
        actual = importer.import_package(package).to_dict()
    assert difference_count(expected, actual) == 0
    datasource = next(n for n in actual["root"]["children"] if n["kind"] == "datasource")
    assert datasource["attributes"]["extract_column_bindings"] == {
        "Data/source.hyper": {"Region": "[Physical_42].[Region]"}
    }
    assert datasource["children"][-1]["attributes"]["formula"] == "UNKNOWN([Region])"


def test_worksheet_table_calcs_and_sorts_python_rust_parity(
    binary: Path, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    xml = """<workbook><datasources><datasource name='Orders'>
    <column name='[Region]' datatype='string' role='dimension'/>
    <column name='[Sales]' datatype='real' role='measure'/>
    <column name='[Idx]' datatype='integer' role='measure'>
      <calculation formula='INDEX()'>
        <table-calc ordering-type='Field' ordering-field='[Orders].[none:Region:nk]'/>
      </calculation>
    </column>
    </datasource></datasources><worksheets><worksheet name='Ranked'><table><view>
    <datasource-dependencies datasource='Orders'>
      <column-instance column='[Idx]' derivation='User' name='[usr:Idx:4]' type='quantitative'>
        <table-calc ordering-type='Field' ordering-field='[Orders].[none:Region:nk]'>
          <addressing><field>[Orders].[none:Region:nk]</field></addressing>
        </table-calc>
      </column-instance>
    </datasource-dependencies>
    <computed-sort column='[Orders].[none:Region:nk]' direction='DESC' using='[Orders].[sum:Sales:qk]'/>
    <shelf-sorts><shelf-sort-v2 dimension-to-sort='[Orders].[none:Region:nk]' direction='DESC' measure-to-sort-by='[Orders].[sum:Sales:qk]' shelf='rows'/></shelf-sorts>
    <alphabetic-sort column='[Orders].[none:Region:nk]' direction='ASC'/>
    <filter class='quantitative' column='[Orders].[usr:Idx:4]' included-values='in-range'><min>1</min><max>5</max></filter>
    </view><rows>[Orders].[none:Region:nk]</rows><cols>[Orders].[sum:Sales:qk]</cols></table></worksheet></worksheets></workbook>"""
    importer = TableauImporter(_source(tmp_path, xml))
    with open_tableau_package(importer.source_path) as package:
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = importer.import_package(package).to_dict()
        monkeypatch.setenv(ENGINE_ENV, "rust")
        actual = importer.import_package(package).to_dict()
    assert difference_count(expected, actual) == 0
    ws = next(n for n in actual["root"]["children"] if n["origin_tag"] == "worksheet")
    assert len(ws["attributes"]["table_calcs"]) == 1
    assert ws["attributes"]["table_calcs"][0]["instance"] == "[usr:Idx:4]"
    assert ws["attributes"]["table_calcs"][0]["table_calcs"][0]["addressing_fields"] == [
        "[Orders].[none:Region:nk]"
    ]
    assert [s["kind"] for s in ws["attributes"]["sorts"]] == ["computed", "shelf", "alphabetic"]
    ds = next(n for n in actual["root"]["children"] if n["kind"] == "datasource")
    idx_col = next(c for c in ds["children"] if c["name"] == "[Idx]")
    assert idx_col["attributes"]["table_calc"] == {"ordering_type": "Field", "order_fields": []}
    assert idx_col["attributes"]["table_calc_spec"]["ordering_field"] == "[Orders].[none:Region:nk]"
