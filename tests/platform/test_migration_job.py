
import base64
import gzip
import hashlib
import json
import os
import re
import shutil
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

import pytest
from openpyxl import Workbook

from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.job_worker import VersionJobCompletion
from apps.dataviz_service.migration_job import (
    EmbeddedMDecoderFailed,
    InvalidMigrationInput,
    PBIXExtractionFailed,
    PBIXExtractionUnavailable,
    PowerBIMigrationHandler,
    SourceSecurityPolicyUnsupported,
    TableauMigrationHandler,
    _source_key,
    _tableau_relationship_strategy,
    _unmaterialized_powerbi_runtime,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.compilers.render_plan import RenderPlan, VisualSpec
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import Expression, Metric, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.materialize_powerbi import EmbeddedMDecoder
from core.rust_binary import workspace_binary


def _job() -> Job:
    return Job(
        id="job-a",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="TABLEAU_COMPILE",
        status=JobStatus.RUNNING,
        idempotency_key="request-a",
        created_at=datetime.now(UTC),
    )


def test_source_key_must_be_tenant_led() -> None:
    assert _source_key("tenant-a", "tenant-a/uploads/source.twbx").startswith("tenant-a/")


@pytest.mark.parametrize(
    "value",
    [None, "", "/tenant-a/source.twbx", "tenant-b/source.twbx", "tenant-a/../source.twbx"],
)
def test_source_key_rejects_cross_tenant_and_traversal(value: object) -> None:
    with pytest.raises(InvalidMigrationInput):
        _source_key(_job().tenant_id, value)


def test_tableau_relationship_strategy_requires_materialized_join() -> None:
    source_ast = SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(
            node_id="root-federation",
            kind=NodeKind.DOCUMENT,
            origin_kind=OriginKind.TABLEAU,
            children=(
                SourceNode(
                    node_id="joined-sales",
                    kind=NodeKind.DATASOURCE,
                    origin_kind=OriginKind.TABLEAU,
                    name="Sales",
                    attributes={
                        "federation": {
                            "kind": "join",
                            "join": "left",
                            "left": {"kind": "table", "name": "Orders"},
                            "right": {"kind": "table", "name": "Customers"},
                        }
                    },
                ),
            ),
        ),
    )
    dataset = Dataset.from_records("Sales", [{"id": 1}], columns=("id",))

    assert _tableau_relationship_strategy(source_ast, {}) == ""
    assert _tableau_relationship_strategy(source_ast, {"Sales": dataset}) == (
        "materialized_federation"
    )


def test_tableau_materialized_federation_is_declared_in_emitted_pbip(tmp_path: Path) -> None:
    workbook_path = tmp_path / "joined.xlsx"
    workbook = Workbook()
    orders = workbook.active
    orders.title = "Orders"
    orders.append(["CustomerId", "Amount"])
    orders.append([1, 10])
    orders.append([2, 20])
    customers = workbook.create_sheet("Customers")
    customers.append(["CustomerId", "Region"])
    customers.append([1, "West"])
    customers.append([2, "East"])
    workbook.save(workbook_path)

    twb = """<workbook><datasources>
      <datasource name='JoinedSales' caption='Joined Sales'>
        <connection class='excel-direct' filename='Data/joined.xlsx'>
          <relation type='join' join='left'>
            <relation type='table' name='Orders' table='[Orders$]'/>
            <relation type='table' name='Customers' table='[Customers$]'/>
            <clause type='join'><expression op='='>
              <expression op='[Orders].[CustomerId]'/>
              <expression op='[Customers].[CustomerId]'/>
            </expression></clause>
          </relation>
        </connection>
        <column name='[CustomerId]' datatype='integer' role='dimension'/>
        <column name='[Amount]' datatype='real' role='measure'/>
        <column name='[Region]' datatype='string' role='dimension'/>
      </datasource>
    </datasources></workbook>"""
    source_archive = tmp_path / "joined.twbx"
    with ZipFile(source_archive, "w", ZIP_DEFLATED) as archive:
        archive.writestr("joined.twb", twb)
        archive.write(workbook_path, "Data/joined.xlsx")

    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/joined.twbx"
    assert backend.put_if_absent(source_key, source_archive.read_bytes())
    completion = TableauMigrationHandler(backend)(
        _job(),
        {"source_key": source_key, "source_name": "joined.twbx"},
        lambda _checkpoint: None,
    )

    assert isinstance(completion, VersionJobCompletion)
    model_key = next(
        key for key in completion.result["artifact_keys"] if key.endswith("definition/model.tmdl")
    )
    model_tmdl = backend.get(model_key).decode("utf-8")
    assert "PBI_Bridge_NoRelationships = true" in model_tmdl
    assert (
        'PBI_Bridge_RelationshipStrategy = "materialized_federation"'
        in model_tmdl
    )
    assert not any(
        key.endswith("definition/relationships.tmdl")
        for key in completion.result["artifact_keys"]
    )
    dataset = completion.materialization["datasets"]["JoinedSales"]
    assert dataset.rows == (
        {"CustomerId": 1, "Amount": 10, "CustomerId (Customers)": 1, "Region": "West"},
        {"CustomerId": 2, "Amount": 20, "CustomerId (Customers)": 2, "Region": "East"},
    )


def test_tableau_nested_three_sheet_join_materializes_with_source_qualified_parent_key(
    tmp_path: Path,
) -> None:
    workbook_path = tmp_path / "nested.xlsx"
    workbook = Workbook()
    sheet_a = workbook.active
    sheet_a.title = "A"
    sheet_a.append(["id", "b_id", "a_value"])
    sheet_a.append([1, 10, "a1"])
    sheet_a.append([2, 20, "a2"])
    sheet_b = workbook.create_sheet("B")
    sheet_b.append(["id", "b_value"])
    sheet_b.append([10, "b10"])
    sheet_b.append([20, "b20"])
    sheet_c = workbook.create_sheet("C")
    sheet_c.append(["id", "c_value"])
    sheet_c.append([10, "c10"])
    sheet_c.append([999, "c999"])
    workbook.save(workbook_path)

    twb = """<workbook><datasources>
      <datasource name='Nested' caption='Nested'>
        <connection class='excel-direct' filename='Data/nested.xlsx'>
          <relation type='join' join='inner'>
            <relation type='join' join='inner'>
              <relation type='table' name='A' table='[A$]'/>
              <relation type='table' name='B' table='[B$]'/>
              <clause type='join'><expression op='='>
                <expression op='[A].[b_id]'/>
                <expression op='[B].[id]'/>
              </expression></clause>
            </relation>
            <relation type='table' name='C' table='[C$]'/>
            <clause type='join'><expression op='='>
              <expression op='[B].[id]'/>
              <expression op='[C].[id]'/>
            </expression></clause>
          </relation>
        </connection>
        <column name='[id]' datatype='integer' role='dimension'/>
        <column name='[b_id]' datatype='integer' role='dimension'/>
        <column name='[a_value]' datatype='string' role='dimension'/>
        <column name='[b_value]' datatype='string' role='dimension'/>
        <column name='[c_value]' datatype='string' role='dimension'/>
      </datasource>
    </datasources></workbook>"""
    source_archive = tmp_path / "nested.twbx"
    with ZipFile(source_archive, "w", ZIP_DEFLATED) as archive:
        archive.writestr("nested.twb", twb)
        archive.write(workbook_path, "Data/nested.xlsx")

    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/nested.twbx"
    assert backend.put_if_absent(source_key, source_archive.read_bytes())

    completion = TableauMigrationHandler(backend)(
        _job(),
        {"source_key": source_key, "source_name": "nested.twbx"},
        lambda _checkpoint: None,
    )

    assert isinstance(completion, VersionJobCompletion)
    dataset = completion.materialization["datasets"]["Nested"]
    assert dataset.rows == (
        {
            "id": 1,
            "b_id": 10,
            "a_value": "a1",
            "id (B)": 10,
            "b_value": "b10",
            "id (C)": 10,
            "c_value": "c10",
        },
    )
    assert completion.result["serving"]["mode"] == "extract"


def test_handler_publishes_neutral_pbip_and_executed_runtime_artifacts() -> None:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/hierarchy-v2.twbx"
    source = Path("Demos/tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx").read_bytes()
    assert backend.put_if_absent(source_key, source)
    checkpoints: list[dict[str, object]] = []
    completion = TableauMigrationHandler(backend)(
        _job(),
        {"source_key": source_key, "source_name": "hierarchy-v2.twbx"},
        checkpoints.append,
    )

    assert isinstance(completion, VersionJobCompletion)
    result = completion.result
    materialized = completion.materialization
    assert result["runtime_materialized"] is True
    assert any(key.endswith("neutral/source_ast.json") for key in result["artifact_keys"])
    assert any(key.endswith(".pbip") for key in result["artifact_keys"])
    assert any(key.endswith("neutral/semantic_model.json") for key in result["artifact_keys"])
    assert any(key.endswith("neutral/runtime_results.json") for key in result["artifact_keys"])
    runtime_results = materialized["runtime_results"]
    assert isinstance(runtime_results, dict)
    assert len(runtime_results["visuals"]) == 32
    members = runtime_results["visuals"]["Example 1a - Set::control_0"]
    assert members["field:employeeNumber"] and members["parameter:Employee Set"] == []
    assert runtime_results["visuals"]["Example 5 - Filter::control_0"]["field:EmployeeName"]
    hidden = next(v for v in materialized["render_plan"]["visuals"] if v["name"] == "Example 1a - Set::ClassicModels Hierarchy")
    assert hidden["geometry"]["visibility"] == "hidden" and hidden["query"]
    assert all(runtime_results["visuals"].values())
    assert "render_plan" in materialized
    assert materialized["datasets"]
    assert materialized["semantic_model"]
    assert materialized["presentation_ir"]
    assert materialized["interaction_ir"]
    interaction_ir = materialized["interaction_ir"]
    durable_drills = [
        drill.to_dict()
        for page in interaction_ir.pages
        for drill in page.drills
    ]
    assert durable_drills == [
        {
            "drill_id": (
                "9 - Dimensional/Flat Data:source-drill:"
                "9 - Dimensional/Flat Data::Superstore Source"
            ),
            "target_visual_id": "9 - Dimensional/Flat Data::Superstore Source",
            "hierarchy_levels": [
                "Category",
                "Sub-Category",
                "Product Name (group)",
                "Product Name",
            ],
            "current_level_index": 0,
            "allow_drill_down": True,
            "allow_drill_up": True,
            "drill_through_page_id": None,
        }
    ]
    interaction_key = next(
        key for key in result["artifact_keys"] if key.endswith("neutral/interaction_ir.json")
    )
    stored_interaction_ir = json.loads(backend.get(interaction_key).decode("utf-8"))
    stored_drills = [
        drill
        for page in stored_interaction_ir["pages"]
        for drill in page["drills"]
    ]
    assert stored_drills == durable_drills
    assert [item["step"] for item in checkpoints] == [
        "source_ast",
        "neutral_ir",
        "runtime_results",
        "staged",
    ]


def test_tableau_lod_dates_are_json_safe_in_staged_and_returned_results(tmp_path: Path) -> None:
    workbook = Workbook()
    sheet = workbook.active
    sheet.title = "Orders"
    sheet.append(["Buyer", "Placed", "Sales"])
    sheet.append(["A", datetime(2025, 3, 2), 10])
    sheet.append(["A", datetime(2025, 1, 4), 20])
    workbook.save(tmp_path / "orders.xlsx")
    source = tmp_path / "lod.twbx"
    with ZipFile(source, "w", ZIP_DEFLATED) as archive:
        archive.write(tmp_path / "orders.xlsx", "Data/orders.xlsx")
        archive.writestr("lod.twb", """<workbook><datasources><datasource name="Orders">
          <connection class="excel-direct" filename="Data/orders.xlsx">
            <relation type="table" name="Orders" table="[Orders$]"/>
          </connection>
          <column name="[Buyer]" datatype="string" role="dimension"/>
          <column name="[Placed]" datatype="date" role="dimension"/>
          <column name="[Sales]" datatype="real" role="measure"/>
          <column name="[First]" datatype="date" role="dimension">
            <calculation class="tableau" formula="{FIXED [Buyer] : MIN([Placed])}"/>
          </column>
        </datasource></datasources><worksheets><worksheet name="Cohorts"><table>
          <view><datasource-dependencies datasource="Orders"/></view>
          <cols>[Orders].[none:First:ok]</cols><rows>[Orders].[sum:Sales:qk]</rows>
        </table></worksheet></worksheets></workbook>""")

    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/lod.twbx"
    assert backend.put_if_absent(source_key, source.read_bytes())
    completion = TableauMigrationHandler(backend)(
        _job(), {"source_key": source_key, "source_name": source.name}, lambda _checkpoint: None
    )

    assert isinstance(completion, VersionJobCompletion)
    runtime_key = next(
        key for key in completion.result["artifact_keys"] if key.endswith("neutral/runtime_results.json")
    )
    stored = json.loads(backend.get(runtime_key))
    assert stored == completion.materialization["runtime_results"]
    assert stored["visuals"]["Cohorts"] == {
        "field:First": ["2025-01-04T00:00:00"],
        "measure:Sales": [30],
    }


def test_handler_executes_public_tableau_forecast_demo() -> None:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/tableau-dashboards.twbx"
    source = Path("Demos/Tableau Dashboards.twbx").read_bytes()
    assert backend.put_if_absent(source_key, source)
    completion = TableauMigrationHandler(backend)(
        _job(),
        {"source_key": source_key, "source_name": "Tableau Dashboards.twbx"},
        lambda _checkpoint: None,
    )

    assert isinstance(completion, VersionJobCompletion)
    result = completion.result
    materialized = completion.materialization
    assert result["runtime_materialized"] is True
    runtime_results = materialized["runtime_results"]
    assert isinstance(runtime_results, dict)
    assert len(runtime_results["visuals"]) == 3
    assert all(runtime_results["visuals"].values())
    assert set(runtime_results["forecast_models"]) == {
        "Sales Overview::Forecast",
    }
    assert all(
        model["fidelity"] == "approximate" for model in runtime_results["forecast_models"].values()
    )


def test_tableau_migration_blocks_identity_set_rls_before_materialization() -> None:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/rls.twb"
    source = b"""<workbook xmlns:user='http://www.tableausoftware.com/xml/user'>
    <datasources><datasource name='Sales'>
      <column name='[Region]' datatype='string' role='dimension'/>
      <group name='[RLS User Filter]' user:ui-builder='identity-set'>
        <groupfilter expression="USERNAME() = 'alice'" function='filter'>
          <groupfilter function='member' level='[Region]' member='&quot;West&quot;'/>
        </groupfilter>
      </group>
    </datasource></datasources></workbook>"""
    assert backend.put_if_absent(source_key, source)
    checkpoints: list[dict[str, object]] = []

    with pytest.raises(SourceSecurityPolicyUnsupported) as exc_info:
        TableauMigrationHandler(backend)(
            _job(),
            {"source_key": source_key, "source_name": "rls.twb"},
            checkpoints.append,
        )

    assert exc_info.value.error_code == "SOURCE_SECURITY_POLICY_UNSUPPORTED"
    assert checkpoints == []
    assert "USERNAME" not in str(exc_info.value)


def test_powerbi_migration_blocks_tmdl_role_before_materialization(tmp_path: Path) -> None:
    fixture = tmp_path / "RlsPowerBI"
    shutil.copytree(Path("tests/fixtures/pbi_import/synthetic_sales"), fixture)
    roles = fixture / "SyntheticSales.SemanticModel" / "definition" / "roles"
    roles.mkdir(parents=True)
    (roles / "West Readers.tmdl").write_text(
        "role 'West Readers'\n"
        "\tmodelPermission: read\n"
        "\ttablePermission Sales = [Region] = \"West\"\n",
        encoding="utf-8",
    )
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/rls.zip"
    assert backend.put_if_absent(source_key, _zip_fixture(fixture, tmp_path / "rls.zip"))
    checkpoints: list[dict[str, object]] = []

    with pytest.raises(SourceSecurityPolicyUnsupported) as exc_info:
        PowerBIMigrationHandler(backend)(
            _job(),
            {"source_key": source_key, "source_name": "rls.zip"},
            checkpoints.append,
        )

    assert exc_info.value.error_code == "SOURCE_SECURITY_POLICY_UNSUPPORTED"
    assert checkpoints == []
    assert "West" not in str(exc_info.value)


def test_native_pbix_rejects_invalid_archive_without_staging() -> None:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/native.pbix"
    assert backend.put_if_absent(source_key, b"synthetic-pbix")

    with pytest.raises(InvalidMigrationInput) as exc_info:
        PowerBIMigrationHandler(backend)(
            _job(),
            {"source_key": source_key, "source_name": "native.pbix"},
            lambda _checkpoint: None,
        )

    assert exc_info.value.error_code == "INVALID_MIGRATION_INPUT"
    assert backend.list("tenant-a/projects/") == []


def test_native_pbix_worker_missing_does_not_fall_back(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from core.rust_core_pbi_analyzers import BINARY_ENV

    monkeypatch.setenv(BINARY_ENV, str(tmp_path / "absent"))
    backend = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/native.pbix"
    backend.put_if_absent(key, Path("tests/fixtures/pbi_import/synthetic_layout.pbix").read_bytes())
    with pytest.raises(PBIXExtractionUnavailable):
        PowerBIMigrationHandler(backend)(_job(), {"source_key": key, "source_name": "native.pbix"}, lambda _: None)
    assert backend.list("tenant-a/projects/") == []


@pytest.mark.parametrize("case", ["duplicate_layout", "duplicate_model", "missing_layout", "duplicate_id", "count", "expanded", "empty"])
def test_native_pbix_rejects_ambiguous_or_over_budget_layout(tmp_path: Path, case: str) -> None:
    archive = tmp_path / "native.pbix"
    visual = {"config": {"name": "v", "singleVisual": {"visualType": "card"}}}
    containers = [] if case == "empty" else [visual] * (2 if case == "duplicate_id" else 1)
    layout = json.dumps({"sections": [{"visualContainers": containers}]})
    with ZipFile(archive, "w", ZIP_DEFLATED) as zf:
        if case != "missing_layout":
            zf.writestr("Report/Layout", layout)
        if case == "duplicate_layout":
            zf.writestr("report\\layout", layout)
        if case == "duplicate_model":
            zf.writestr("datamodel", b"other")
        zf.writestr("DataModel", b"x" * 1024)
    backend = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/native.pbix"
    backend.put_if_absent(key, archive.read_bytes())
    handler = PowerBIMigrationHandler(
        backend, max_archive_files=1 if case == "count" else 3,
        max_expanded_bytes=1024 if case == "expanded" else 4096,
    )
    with pytest.raises(InvalidMigrationInput):
        handler(_job(), {"source_key": key, "source_name": "native.pbix"}, lambda _: None)
    assert backend.list("tenant-a/projects/") == []


def test_native_pbix_layout_through_dispatcher(tmp_path: Path) -> None:
    from apps.dataviz_service.job_dispatch import (
        JOB_TYPE_POWER_BI_IMPORT,
        make_dispatcher,
        production_handlers,
    )

    archive = tmp_path / "native.pbix"
    visuals = [
        {"x": x, "y": 20, "width": 300, "height": 150, "z": index,
         "config": json.dumps({"name": name, "singleVisual": {"visualType": "card"}}),
         "dataTransforms": "private-cached-values"}
        for index, (name, x) in enumerate((("sales", 10), ("profit", 320)))
    ]
    visuals.append({"x": 640, "y": 20, "width": 240, "height": 150,
                    "config": {"name": "region", "singleVisual": {"visualType": "slicer"}}})
    page = {"name": "ReportSection1", "displayName": "Résumé", "width": 960, "height": 540,
            "visualContainers": visuals}
    with ZipFile(archive, "w", ZIP_DEFLATED) as zf:
        zf.writestr("Report/Layout", json.dumps({"sections": [page]}, ensure_ascii=False).encode("utf-16-le"))
    store = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/native.pbix"
    store.put_if_absent(key, archive.read_bytes())
    job = _job().model_copy(update={"job_type": JOB_TYPE_POWER_BI_IMPORT})
    outcome = make_dispatcher(production_handlers(store))(
        job, {"source_key": key, "source_name": "native.pbix"}, lambda _: None
    )
    assert isinstance(outcome, VersionJobCompletion)
    assert not outcome.result["runtime_materialized"]
    assert outcome.result["serving"]["mode"] == "layout_only"
    assert outcome.materialization["datasets"] == {}
    artifacts = {Path(k).name: store.get(k) for k in outcome.result["artifact_keys"]}
    assert all(b"private-" not in data for data in artifacts.values())
    saved = json.loads(artifacts["presentation_ir.json"])["pages"][0]
    assert (saved["display_name"], saved["width"], saved["height"]) == ("Résumé", 960, 540)
    render = json.loads(artifacts["render_plan.json"])
    assert render["metadata"]["page_titles"] == {"ReportSection1": "Résumé"}
    assert not render["interactions"]
    plan = render["visuals"]
    assert [v["geometry"]["x"] for v in plan] == [10, 320, 640]
    assert all(v["query"] is None for v in plan)
    states = json.loads(artifacts["runtime_results.json"])["visuals"]
    assert set(states) == {"ReportSection1::sales", "ReportSection1::profit", "ReportSection1::region"}
    assert all(v == {"status": "data_unavailable", "reason": "data_model_absent"} for v in states.values())


def test_native_pbix_corrupt_model_never_stages_a_layout_only_success(tmp_path: Path) -> None:
    archive = tmp_path / "native.pbix"
    with ZipFile("tests/fixtures/pbi_import/synthetic_layout.pbix") as fixture, ZipFile(archive, "w") as zf:
        zf.writestr("Report/Layout", fixture.read("Report/Layout"))
        zf.writestr("DataModel", b"private-model-content")
    store = InMemoryObjectBackend()
    key = "tenant-a/uploads/project-a/native.pbix"
    store.put_if_absent(key, archive.read_bytes())
    with pytest.raises(PBIXExtractionFailed) as exc:
        PowerBIMigrationHandler(store)(_job(), {"source_key": key, "source_name": "native.pbix"}, lambda _: None)
    assert "private" not in str(exc.value)
    assert store.list("tenant-a/projects/") == []


def _zip_fixture(root: Path, target: Path) -> bytes:
    with ZipFile(target, "w", ZIP_DEFLATED) as archive:
        for path in sorted(root.rglob("*")):
            if path.is_file():
                archive.write(path, path.relative_to(root).as_posix())
    return target.read_bytes()


def test_powerbi_pbip_zip_converges_to_three_ir_and_derived_runtime(tmp_path: Path) -> None:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/synthetic-sales.zip"
    fixture = Path("tests/fixtures/pbi_import/synthetic_sales")
    assert backend.put_if_absent(source_key, _zip_fixture(fixture, tmp_path / "source.zip"))
    checkpoints: list[dict[str, object]] = []

    completion = PowerBIMigrationHandler(backend)(
        _job(),
        {
            "source_key": source_key,
            "source_name": "SyntheticSales.pbip.zip",
            "display_name": "Synthetic Sales",
        },
        checkpoints.append,
    )

    assert isinstance(completion, VersionJobCompletion)
    result = completion.result
    materialized = completion.materialization
    semantic = materialized["semantic_model"]
    presentation = materialized["presentation_ir"]
    interaction = materialized["interaction_ir"]
    runtime = materialized["runtime_results"]

    assert semantic.entities
    assert presentation.pages
    assert interaction.doc_id == presentation.doc_id
    assert materialized["datasets"] == {}
    assert result["runtime_materialized"] is False
    assert runtime["visuals"]
    assert all(value["status"] == "data_unavailable" for value in runtime["visuals"].values())
    assert any(key.endswith("neutral/source_ast.json") for key in result["artifact_keys"])
    assert any(key.endswith("neutral/migration_diagnostics.json") for key in result["artifact_keys"])
    assert result["export_status"] == "not_generated_external_data"
    assert not any("/pbip/" in key for key in result["artifact_keys"])
    assert result["credential_scan"]["sanitized"] is True
    assert [item["step"] for item in checkpoints] == [
        "source_ast",
        "neutral_ir",
        "runtime_results",
        "staged",
    ]


def test_powerbi_pbip_zip_offers_its_model_cache_to_hydration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from core.importers.powerbi import pbip_cache

    project = tmp_path / "project"
    shutil.copytree(Path("tests/fixtures/pbi_import/synthetic_sales"), project)
    cache = project / "SyntheticSales.SemanticModel" / ".pbi" / "cache.abf"
    cache.parent.mkdir()
    cache.write_bytes(b"model-cache")
    offered: list[bytes | None] = []

    def hydrate(source_ast: SourceAST, path: Path | None, hydration: object, limits: object) -> object:
        offered.append(None if path is None else path.read_bytes())
        return hydration

    monkeypatch.setattr(pbip_cache, "hydrate_pbip_model_cache", hydrate)
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/cached.zip"
    assert backend.put_if_absent(source_key, _zip_fixture(project, tmp_path / "cached.zip"))
    PowerBIMigrationHandler(backend)(
        _job(), {"source_key": source_key, "source_name": "cached.zip"}, lambda _checkpoint: None
    )
    assert offered == [b"model-cache"]


def test_unmaterialized_powerbi_runtime_marks_opaque_dax_capability_without_body() -> None:
    model = SemanticModel(
        schema_version="2.0.0",
        name="powerbi",
        metrics=[
            Metric(
                name="Complex Sales",
                expression=Expression(
                    kind="opaque", name="dax", value="CALCULATE([Secret Body])"
                ),
            )
        ],
    )
    plan = RenderPlan(
        schema_version="2.1.0",
        visuals=[
            VisualSpec(name="card", kind="card", data_roles={"value": "measure:Complex Sales"})
        ],
    )

    runtime = _unmaterialized_powerbi_runtime(plan, model)

    assert runtime["visuals"]["card"]["status"] == "data_unavailable"
    assert runtime["visuals"]["card"]["required_capabilities"] == ["dax_execution"]
    opaque_diag = next(
        item
        for item in runtime["diagnostics"]
        if item["code"] == "OPAQUE_DAX_EXECUTION_UNAVAILABLE"
    )
    assert "CALCULATE" not in opaque_diag["message"]
    assert "Secret Body" not in str(runtime)


def test_powerbi_archive_rejects_path_traversal(tmp_path: Path) -> None:
    archive_path = tmp_path / "unsafe.zip"
    with ZipFile(archive_path, "w", ZIP_DEFLATED) as archive:
        archive.writestr("../escape.txt", "nope")
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/unsafe.zip"
    assert backend.put_if_absent(source_key, archive_path.read_bytes())

    with pytest.raises(InvalidMigrationInput, match="unsafe path"):
        PowerBIMigrationHandler(backend)(
            _job(),
            {"source_key": source_key, "source_name": "unsafe.zip"},
            lambda _checkpoint: None,
        )


def test_powerbi_multipage_import_is_deterministic(tmp_path: Path) -> None:
    fixture = Path("tests/fixtures/pbi_import/synthetic_sales")
    project = tmp_path / "project"
    shutil.copytree(fixture, project)
    pages_root = project / "SyntheticSales.Report" / "definition" / "pages"
    first_id = "00000000-0000-0000-0000-000000000001"
    second_id = "00000000-0000-0000-0000-000000000002"
    shutil.copytree(pages_root / first_id, pages_root / second_id)
    second_page = pages_root / second_id / "page.json"
    page_payload = json.loads(second_page.read_text(encoding="utf-8"))
    page_payload["displayName"] = "Detalle"
    second_page.write_text(json.dumps(page_payload), encoding="utf-8")
    (pages_root / "pages.json").write_text(
        json.dumps({"pageOrder": [first_id, second_id]}), encoding="utf-8"
    )

    archive_bytes = _zip_fixture(project, tmp_path / "multipage.zip")
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/multipage.zip"
    assert backend.put_if_absent(source_key, archive_bytes)
    handler = PowerBIMigrationHandler(backend)
    payload = {"source_key": source_key, "source_name": "multipage.zip"}

    first = handler(_job(), payload, lambda _checkpoint: None)
    second = handler(_job(), payload, lambda _checkpoint: None, {"step": "staged"})

    assert isinstance(first, VersionJobCompletion)
    assert isinstance(second, VersionJobCompletion)
    first_presentation = first.materialization["presentation_ir"]
    first_interaction = first.materialization["interaction_ir"]
    assert [page.display_name for page in first_presentation.pages] == ["Resumen", "Detalle"]
    assert [page.page_id for page in first_interaction.pages] == [first_id, second_id]
    assert first.materialization["semantic_model"] == second.materialization["semantic_model"]
    assert first.materialization["presentation_ir"] == second.materialization["presentation_ir"]
    assert first.materialization["interaction_ir"] == second.materialization["interaction_ir"]
    assert first.materialization["render_plan"] == second.materialization["render_plan"]


_SHOWCASE = Path("Demos/migration_showcase/powerbi")
_SHOWCASE_TABLES = _SHOWCASE / "RetailOperations.SemanticModel" / "definition" / "tables"


def _decoder() -> EmbeddedMDecoder:
    configured = os.environ.get("DATAVIZ_EMBEDDED_M_DECODER_TEST_BINARY", "").strip()
    binary = Path(configured) if configured else workspace_binary("embedded")
    if not binary.is_file():
        pytest.skip(
            "Rust embedded M decoder is not built: run cargo build --locked --offline "
            "--features embedded --bin embedded in rust/hyper-boundary or set "
            "DATAVIZ_EMBEDDED_M_DECODER_TEST_BINARY"
        )
    return EmbeddedMDecoder.from_path(binary.resolve())


def _showcase_source_rows() -> list[dict[str, object]]:
    tmdl = (_SHOWCASE_TABLES / "Orders.tmdl").read_text(encoding="utf-8")
    match = re.search(r'Binary\.FromText\("([A-Za-z0-9+/=]+)"', tmdl)
    assert match is not None
    return json.loads(gzip.decompress(base64.b64decode(match.group(1), validate=True)))


def _oracle(rows: list[dict[str, object]], region: str | None) -> dict[str, object]:
    selected = [row for row in rows if region is None or row["Region"] == region]
    revenue_by_category: dict[str, int] = {}
    profit_by_month: dict[str, int] = {}
    for row in selected:
        revenue_by_category[row["Category"]] = (
            revenue_by_category.get(row["Category"], 0) + row["Revenue"]
        )
        profit_by_month[row["Month"]] = (
            profit_by_month.get(row["Month"], 0) + row["Revenue"] - row["Cost"]
        )
    return {
        "measure:TotalRevenue": sum(row["Revenue"] for row in selected) if selected else None,
        "measure:GrossProfit": (
            sum(row["Revenue"] - row["Cost"] for row in selected) if selected else None
        ),
        "field:Category": revenue_by_category,
        "field:Month": profit_by_month,
    }


def _visual_values(roles: dict[str, str], values: dict[str, object]) -> tuple[str, object]:
    references = set(roles.values())
    if "field:Category" in references:
        return "field:Category", dict(
            zip(values["field:Category"], values["measure:TotalRevenue"], strict=True)
        )
    if "field:Month" in references:
        return "field:Month", dict(
            zip(values["field:Month"], values["measure:GrossProfit"], strict=True)
        )
    (reference,) = references
    value = values[reference]
    if isinstance(value, list):
        value = value[0] if len(value) == 1 else None
    return reference, value


def _run_powerbi(
    tmp_path: Path, project: Path, decoder: EmbeddedMDecoder | None
) -> VersionJobCompletion:
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/powerbi.zip"
    assert backend.put_if_absent(source_key, _zip_fixture(project, tmp_path / "powerbi.zip"))
    completion = PowerBIMigrationHandler(backend, embedded_m_decoder=decoder)(
        _job(), {"source_key": source_key, "source_name": "powerbi.zip"}, lambda _checkpoint: None
    )
    assert isinstance(completion, VersionJobCompletion)
    runtime_key = next(
        key for key in completion.result["artifact_keys"] if key.endswith("runtime_results.json")
    )
    stored = json.loads(backend.get(runtime_key))
    assert stored == json.loads(
        json.dumps(completion.materialization["runtime_results"], sort_keys=True)
    )
    return completion


def test_powerbi_missing_decoder_reports_unevaluated_partitions(tmp_path: Path) -> None:
    completion = _run_powerbi(tmp_path, _SHOWCASE, None)
    states = completion.materialization["runtime_results"]["visuals"]
    assert len(states) == 4
    assert {state["reason"] for state in states.values()} == {"decoder_not_configured"}
    assert not completion.result["runtime_materialized"]


def test_powerbi_showcase_hydrates_embedded_m_through_rust_decoder(tmp_path: Path) -> None:
    decoder = _decoder()
    source_rows = _showcase_source_rows()
    assert len(source_rows) == 12

    completion = _run_powerbi(tmp_path, _SHOWCASE, decoder)

    materialized = completion.materialization
    dataset = materialized["datasets"]["Orders"]
    assert set(materialized["datasets"]) == {"Orders"}
    assert [dict(row) for row in dataset.rows] == source_rows
    serving = completion.result["serving"]
    assert serving["decoder"]["sha256"] == hashlib.sha256(decoder.binary.read_bytes()).hexdigest()
    assert serving["sources"]["Orders"] == {
        "status": "materialized",
        "reason": None,
        "rows": 12,
        "partitions": 1,
    }
    assert serving["mode"] == "extract"
    assert completion.result["runtime_materialized"] is True
    assert str(decoder.binary) not in json.dumps(completion.result)

    plan = RenderPlan.from_dict(materialized["render_plan"])
    runtime = materialized["runtime_results"]["visuals"]
    north = _oracle(source_rows, "North")
    assert len(plan.visuals) == len(runtime) == 4
    for visual in plan.visuals:
        reference, actual = _visual_values(visual.data_roles, runtime[visual.name])
        assert actual == north[reference]

    model = materialized["semantic_model"]
    for region in (None, "South", "West", "Missing"):
        expected = _oracle(source_rows, region)
        for visual in plan.visuals:
            assert visual.query is not None and visual.query.from_datasource == "Orders"
            (region_filter,) = visual.query.filters
            filters = [] if region is None else [replace(region_filter, values=[region])]
            result = QueryExecutor(model).execute(replace(visual.query, filters=filters), dataset)
            values = {
                f"{'measure' if column in {'TotalRevenue', 'GrossProfit'} else 'field'}:{column}": [
                    row[column] for row in result.rows
                ]
                for column in result.columns
            }
            reference, actual = _visual_values(visual.data_roles, values)
            assert actual == expected[reference]


def _table_tmdl(name: str, columns: list[tuple[str, str, str]], partitions: list[str]) -> str:
    lines = [f"table '{name}'", ""]
    for column, data_type, source in columns:
        lines += [
            f"\tcolumn '{column}'",
            f"\t\tdataType: {data_type}",
            f"\t\tsourceColumn: {source}",
        ]
        if column.endswith("Key"):
            lines.append("\t\tisKey: true")
        lines.append("")
    for index, expression in enumerate(partitions):
        lines += [f"\tpartition '{name}-{index}' = m", "\t\tmode: import", "\t\tsource ="]
        lines += [f"\t\t\t{line}" for line in expression.splitlines()]
        lines.append("")
    return "\n".join(lines)


def _typed(source: str, types: str) -> str:
    return f"let\n\tSource = {source},\n\tTyped = Table.TransformColumnTypes(Source, {types})\nin\n\tTyped"


def test_powerbi_hydration_is_all_or_nothing_per_table_and_truthful(tmp_path: Path) -> None:
    decoder = _decoder()
    project = tmp_path / "project"
    shutil.copytree(_SHOWCASE, project)
    tables = project / "RetailOperations.SemanticModel" / "definition" / "tables"
    bomb = base64.b64encode(gzip.compress(b" " * (16 * 1024 * 1024 + 1))).decode("ascii")
    region_target = '{{"Territory", type text}, {"Target", Int64.Type}}'
    fixtures = {
        "Targets": (
            [("Territory", "string", "Territory"), ("Goal", "int64", "Target")],
            [
                _typed(
                    '#table({"Territory", "Target"}, {{"North", 500}, {"South", null}})',
                    region_target,
                ),
                _typed(
                    'Table.FromRows({{"West", 9007199254740992}}, {"Territory", "Target"})',
                    region_target,
                ),
            ],
        ),
        "Flags": (
            [("Flag", "boolean", "Flag")],
            [_typed('#table({"Flag"}, {})', '{{"Flag", type logical}}')],
        ),
        "Warehouse": (
            [("Amount", "int64", "Amount")],
            ['let\n\tSource = Sql.Database("synthetic.invalid", "Warehouse")\nin\n\tSource'],
        ),
        "Split": (
            [("A", "int64", "A")],
            [
                _typed('#table({"A"}, {{1}})', '{{"A", Int64.Type}}'),
                'let\n\tSource = #table({"A"}, {{2}}),\n\tKept = Table.SelectRows(Source, each [A] > 0)\nin\n\tKept',
            ],
        ),
        "Broken": ([("A", "int64", "A")], ['let\n\tSource = #table({"A"}, {{1}}\nin\n\tSource']),
        "Bomb": (
            [("A", "int64", "A")],
            [
                "let\n\tRows = Json.Document(Binary.Decompress(Binary.FromText("
                f'"{bomb}", BinaryEncoding.Base64), Compression.GZip)),\n'
                '\tSource = Table.FromRecords(Rows, {"A"}, MissingField.UseNull)\nin\n\tSource'
            ],
        ),
        "Dupes": (
            [("DupeKey", "int64", "DupeKey")],
            [_typed('#table({"DupeKey"}, {{1}, {1}})', '{{"DupeKey", Int64.Type}}')],
        ),
        "Secret": (
            [("Note", "string", "Note")],
            [_typed('#table({"Note"}, {{"password=hunter2"}})', '{{"Note", type text}}')],
        ),
    }
    for name, (columns, partitions) in fixtures.items():
        (tables / f"{name}.tmdl").write_text(
            _table_tmdl(name, columns, partitions), encoding="utf-8"
        )

    completion = _run_powerbi(tmp_path, project, decoder)

    serving = completion.result["serving"]
    reasons = {
        name: (state["status"], state["reason"]) for name, state in serving["sources"].items()
    }
    assert reasons == {
        "Bomb": ("data_unavailable", "m_budget"),
        "Broken": ("data_unavailable", "m_invalid"),
        "Dupes": ("data_unavailable", "key_violation"),
        "Flags": ("materialized", None),
        "Orders": ("materialized", None),
        "Secret": ("data_unavailable", "partition_expression_redacted"),
        "Split": ("data_unavailable", "m_unsupported"),
        "Targets": ("materialized", None),
        "Warehouse": ("data_unavailable", "m_unsupported"),
    }
    datasets = completion.materialization["datasets"]
    assert set(datasets) == {"Flags", "Orders", "Targets"}
    assert datasets["Flags"].columns == ("Flag",) and datasets["Flags"].rows == ()
    assert datasets["Targets"].columns == ("Territory", "Target", "Goal")
    assert [dict(row) for row in datasets["Targets"].rows] == [
        {"Territory": "North", "Target": 500, "Goal": 500},
        {"Territory": "South", "Target": None, "Goal": None},
        {"Territory": "West", "Target": 2**53, "Goal": 2**53},
    ]
    assert serving["sources"]["Targets"]["partitions"] == 2
    assert serving["mode"] == "partial"
    assert completion.result["runtime_materialized"] is False
    assert completion.result["export_status"] == "not_generated_external_data"
    runtime = completion.materialization["runtime_results"]
    assert all("status" not in state for state in runtime["visuals"].values())
    assert {item["code"] for item in runtime["diagnostics"]} == {"POWER_BI_SOURCE_UNAVAILABLE"}
    published = json.dumps([completion.result, runtime])
    assert "hunter2" not in published and "synthetic.invalid" not in published

    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "snap")
    for name, dataset in datasets.items():
        prepared = storage.prepare("tenant-a", name, dataset)
        loaded = storage.load(
            "tenant-a",
            prepared.manifest,
            dataset_name=prepared.dataset_name,
            manifest_sha256=prepared.manifest_sha256,
        )
        assert loaded.columns == dataset.columns
        assert [dict(row) for row in loaded.rows] == [dict(row) for row in dataset.rows]
    decoded = pg._deserialize_datasets(json.loads(json.dumps(pg._serialize_datasets(datasets))))
    assert decoded == datasets


def test_powerbi_unsupported_downstream_step_keeps_visuals_unavailable(tmp_path: Path) -> None:
    decoder = _decoder()
    project = tmp_path / "project"
    shutil.copytree(_SHOWCASE, project)
    orders = project / "RetailOperations.SemanticModel" / "definition" / "tables" / "Orders.tmdl"
    text = orders.read_text(encoding="utf-8")
    final_step = re.compile(r'"en-US"\)(\s+)in(\s+)Typed')
    assert len(final_step.findall(text)) == 1
    orders.write_text(
        final_step.sub(
            lambda match: (
                '"en-US"),' + match.group(1) + "\tKept = Table.SelectRows(Typed, "
                'each [Region] = "North")' + match.group(1) + "in" + match.group(2) + "Kept"
            ),
            text,
        ),
        encoding="utf-8",
    )

    completion = _run_powerbi(tmp_path, project, decoder)

    assert completion.materialization["datasets"] == {}
    assert completion.result["serving"]["sources"]["Orders"]["reason"] == "m_unsupported"
    assert completion.result["serving"]["mode"] == "external_data_required"
    runtime = completion.materialization["runtime_results"]
    assert runtime["visuals"]
    assert all(state["status"] == "data_unavailable" for state in runtime["visuals"].values())
    assert completion.result["runtime_materialized"] is False


def test_powerbi_broken_decoder_fails_job_without_staging(tmp_path: Path) -> None:
    impostor = tmp_path / "decoder-impostor.txt"
    impostor.write_text("not an executable", encoding="utf-8")
    backend = InMemoryObjectBackend()
    source_key = "tenant-a/uploads/project-a/powerbi.zip"
    assert backend.put_if_absent(source_key, _zip_fixture(_SHOWCASE, tmp_path / "powerbi.zip"))
    checkpoints: list[dict[str, object]] = []

    with pytest.raises(EmbeddedMDecoderFailed) as exc_info:
        PowerBIMigrationHandler(
            backend, embedded_m_decoder=EmbeddedMDecoder.from_path(impostor.resolve())
        )(_job(), {"source_key": source_key, "source_name": "powerbi.zip"}, checkpoints.append)

    assert exc_info.value.error_code == "EMBEDDED_M_DECODER_FAILED"
    assert "impostor" not in str(exc_info.value)
    assert [item["step"] for item in checkpoints] == ["source_ast", "neutral_ir"]
    assert backend.list("tenant-a/projects/") == []


def _rewrite_orders(project: Path, old: str, new: str) -> None:
    orders = project / "RetailOperations.SemanticModel" / "definition" / "tables" / "Orders.tmdl"
    text = orders.read_text(encoding="utf-8")
    assert text.count(old) == 1
    orders.write_text(text.replace(old, new), encoding="utf-8")


def test_powerbi_opaque_dax_is_unavailable_per_visual_on_hydrated_table(tmp_path: Path) -> None:
    decoder = _decoder()
    project = tmp_path / "project"
    shutil.copytree(_SHOWCASE, project)
    _rewrite_orders(
        project,
        "measure 'TotalRevenue' = SUM('Orders'[Revenue])",
        "measure 'TotalRevenue' = CALCULATE(SUM('Orders'[Revenue]), "
        "ALLEXCEPT('Orders', 'Orders'[Region]))",
    )

    completion = _run_powerbi(tmp_path, project, decoder)

    model = completion.materialization["semantic_model"]
    kinds = {metric.name: metric.expression.kind for metric in model.metrics}
    assert kinds["TotalRevenue"] == "opaque" and kinds["GrossProfit"] != "opaque"
    north = _oracle(_showcase_source_rows(), "North")
    runtime = completion.materialization["runtime_results"]
    plan = RenderPlan.from_dict(completion.materialization["render_plan"])
    outcomes: dict[str, object] = {}
    for visual in plan.visuals:
        state = runtime["visuals"][visual.name]
        if "measure:TotalRevenue" in visual.data_roles.values():
            assert state == {
                "status": "data_unavailable",
                "reason": "opaque_dax_execution_unavailable",
                "required_capabilities": ["dax_execution"],
            }
            outcomes[visual.name] = "unavailable"
        else:
            reference, actual = _visual_values(visual.data_roles, state)
            assert actual == north[reference]
            outcomes[visual.name] = "materialized"
    assert sorted(outcomes.values()) == ["materialized"] * 2 + ["unavailable"] * 2
    assert completion.result["serving"]["mode"] == "partial"
    assert completion.result["runtime_materialized"] is False
    codes = {item["code"] for item in runtime["diagnostics"]}
    assert codes == {"OPAQUE_DAX_EXECUTION_UNAVAILABLE"}
    assert "ALLEXCEPT" not in json.dumps(runtime)


def test_powerbi_filters_keep_table_identity_when_another_table_shares_the_field_name(
    tmp_path: Path,
) -> None:
    decoder = _decoder()
    project = tmp_path / "project"
    shutil.copytree(_SHOWCASE, project)
    tables = project / "RetailOperations.SemanticModel" / "definition" / "tables"
    (tables / "Regions.tmdl").write_text(
        _table_tmdl(
            "Regions",
            [("Region", "string", "Region")],
            [_typed('#table({"Region"}, {{"North"}})', '{{"Region", type text}}')],
        ),
        encoding="utf-8",
    )

    completion = _run_powerbi(tmp_path, project, decoder)

    assert set(completion.materialization["datasets"]) == {"Orders", "Regions"}
    runtime = completion.materialization["runtime_results"]["visuals"]
    plan = RenderPlan.from_dict(completion.materialization["render_plan"])
    north = _oracle(_showcase_source_rows(), "North")
    assert len(plan.visuals) == len(runtime) == 4
    for visual in plan.visuals:
        reference, actual = _visual_values(visual.data_roles, runtime[visual.name])
        assert actual == north[reference]
        assert visual.query is not None
        assert {f.expression.entity for f in visual.query.filters} == {"Orders"}
    assert completion.result["serving"]["mode"] == "extract"
    assert completion.result["runtime_materialized"] is True
