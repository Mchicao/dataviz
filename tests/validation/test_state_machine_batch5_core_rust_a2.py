from __future__ import annotations

import json
import subprocess
import time
import zipfile
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pandas as pd
import pytest

from core import rust_semantic_oracle as semantic_oracle_bridge
from core import semantic_oracle
from core.authoring import rust_engine as authoring_bridge
from core.authoring.operations import (
    add_entity,
    add_relationship,
    materialize,
    remove_entity,
)
from core.authoring.versioning import apply_ops, init_document
from core.compilers import ast_render_plan
from core.compilers import rust_ast_render_plan as ast_render_plan_bridge
from core.contracts.capabilities import (
    SCHEMA_VERSION as CAP_SCHEMA_VERSION,
)
from core.contracts.capabilities import (
    CapabilityVerdict,
    DestinationProfile,
    EvidenceRef,
    SourceElementRef,
    SupportLevel,
)
from core.contracts.coherence import validate_cross_ir_coherence
from core.contracts.fidelity import FidelityReport
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    InteractionIR,
    PageInteractionSpec,
    SelectionContract,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Field,
    Relationship,
    SemanticModel,
    walk_expression,
)
from core.importers import tableau as tableau_importer
from core.importers import tableau_rust as tableau_bridge
from core.materialize_tableau import PackagedDataError, materialize_tableau_datasets
from core.rust_binary import workspace_binary
from core.validation import rust_fidelity_gate as fidelity_gate_bridge
from core.validation import rust_visual_origin_oracle as visual_origin_bridge
from core.validation import rust_web_numeric_oracle as web_numeric_bridge
from core.validation import visual_origin_oracle, web_numeric_oracle
from core.validation.fidelity_gate import (
    EvidenceEnvelope,
    GateStatus,
    LivenessPolicy,
    VisualLiveness,
    derive_fidelity_gate,
)
from core.validation.visual_similarity import (
    ComparisonStatus,
    RegionComparison,
    VisualComparison,
)

ROOT = Path(__file__).resolve().parent.parent.parent
AUTHORING_BIN = workspace_binary("dataviz-semantic-authoring")
TABLEAU_BIN = workspace_binary("tableau-importer")
AST_PLAN_BIN = workspace_binary("dataviz-ast-render-plan")
WEB_ORACLE_BIN = workspace_binary("dataviz-web-numeric-oracle")
FIDELITY_GATE_BIN = workspace_binary("dataviz-fidelity-gate")
VISUAL_ORIGIN_BIN = workspace_binary("dataviz-visual-origin-oracle")
SEMANTIC_ORACLE_BIN = workspace_binary("dataviz-semantic-oracle")

MODES = ("python", "shadow", "rust")
HASHES = {name: char * 64 for name, char in zip(("source", "dataset", "ir", "render_plan"), "abcd")}


def _configure_authoring(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert AUTHORING_BIN.is_file()
    monkeypatch.setenv(authoring_bridge.MODE_ENV, mode)
    monkeypatch.setenv(authoring_bridge.BINARY_ENV, str(AUTHORING_BIN))


def _configure_tableau(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert TABLEAU_BIN.is_file()
    monkeypatch.setenv(tableau_bridge.ENGINE_ENV, mode)
    monkeypatch.setenv(tableau_bridge.BINARY_ENV, str(TABLEAU_BIN))


def _configure_ast_plan(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert AST_PLAN_BIN.is_file()
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", str(AST_PLAN_BIN))


def _configure_web_oracle(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert WEB_ORACLE_BIN.is_file()
    monkeypatch.setenv(web_numeric_bridge.MODE_ENV, mode)
    monkeypatch.setenv(web_numeric_bridge.BINARY_ENV, str(WEB_ORACLE_BIN))


def _configure_fidelity_gate(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert FIDELITY_GATE_BIN.is_file()
    monkeypatch.setenv(fidelity_gate_bridge.MODE_ENV, mode)
    monkeypatch.setenv(fidelity_gate_bridge.BINARY_ENV, str(FIDELITY_GATE_BIN))


def _configure_visual_origin(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert VISUAL_ORIGIN_BIN.is_file()
    monkeypatch.setenv(visual_origin_bridge.MODE_ENV, mode)
    monkeypatch.setenv(visual_origin_bridge.BINARY_ENV, str(VISUAL_ORIGIN_BIN))


def _configure_semantic_oracle(monkeypatch: pytest.MonkeyPatch, mode: str) -> None:
    assert SEMANTIC_ORACLE_BIN.is_file()
    monkeypatch.setenv(semantic_oracle_bridge.MODE_ENV, mode)
    monkeypatch.setenv(semantic_oracle_bridge.BINARY_ENV, str(SEMANTIC_ORACLE_BIN))


@pytest.mark.parametrize("mode", MODES)
def test_core16_snapshot_and_operation_payloads_are_deep_copied(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_authoring(monkeypatch, mode)
    orders = Entity("Orders", [Field("Region", DataType.STRING), Field("Sales", DataType.DECIMAL)])
    base = SemanticModel(MODEL_SCHEMA_VERSION, "Demo", entities=[orders])
    doc = init_document(base, doc_id="demo-1", message="v1")

    customers = Entity("Customers", [Field("CustomerId", DataType.STRING)])
    op = add_entity(customers)
    customers.fields.append(Field("LeakedFromCaller", DataType.STRING))
    assert [f.name for f in op.payload.fields] == ["CustomerId"]

    doc2 = apply_ops(doc, [op], message="v2")
    doc2.head.model.entities[0].fields.append(Field("MutatedDraft", DataType.STRING))
    doc2.head.model.entities[1].fields.append(Field("MutatedCustomer", DataType.STRING))

    assert [f.name for f in doc.head.model.entities[0].fields] == ["Region", "Sales"]
    assert [f.name for f in doc2.version(1).model.entities[0].fields] == ["Region", "Sales"]
    assert [f.name for f in op.payload.fields] == ["CustomerId"]

    materialized = materialize(base, [op])
    materialized.entities[0].fields.append(Field("MutatedMat", DataType.STRING))
    assert [f.name for f in base.entities[0].fields] == ["Region", "Sales"]
    assert [f.name for f in op.payload.fields] == ["CustomerId"]


@pytest.mark.parametrize("mode", MODES)
def test_core17_removing_final_entity_fails_coherence_for_dangling_refs(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_authoring(monkeypatch, mode)
    orders = Entity("Orders", [Field("Region", DataType.STRING), Field("Sales", DataType.DECIMAL)])
    model = SemanticModel(MODEL_SCHEMA_VERSION, "Demo", entities=[orders])
    presentation = PresentationIR(
        doc_id="demo-1",
        pages=(
            PagePresentation(
                page_id="p1",
                name="Overview",
                visuals=(
                    VisualPresentation(
                        visual_id="v1",
                        intent=VisualIntentKind.BAR,
                        title="Sales",
                        bindings=(
                            DataBinding(binding_id="b1", role=FieldRole.X_AXIS, field_name="Region"),
                        ),
                    ),
                ),
            ),
        ),
    )
    interaction = InteractionIR(
        doc_id="demo-1",
        global_filters=(
            FilterCondition(
                filter_id="f1",
                name="Region",
                target_field="Region",
                operator=FilterOperator.EQUALS,
                values=("West",),
            ),
        ),
        pages=(
            PageInteractionSpec(
                page_id="p1",
                selections=(
                    SelectionContract(selection_id="s1", source_visual_id="v1", target_field="Region"),
                ),
            ),
        ),
    )
    doc = init_document(model, doc_id="demo-1", presentation=presentation, interaction=interaction, message="v1")

    with pytest.raises(ValueError, match="nonexistent semantic field"):
        apply_ops(doc, [remove_entity("Orders")], message="remove final entity")

    empty_model = SemanticModel(MODEL_SCHEMA_VERSION, "Empty")
    with pytest.raises(ValueError, match="Visual 'v1' references nonexistent semantic field or metric 'Region'"):
        validate_cross_ir_coherence(empty_model, presentation, None)

    empty_presentation = PresentationIR(
        doc_id="demo-1",
        pages=(
            PagePresentation(
                page_id="p1",
                name="Overview",
                visuals=(VisualPresentation(visual_id="v1", intent=VisualIntentKind.BAR, title="Note"),),
            ),
        ),
    )
    validate_cross_ir_coherence(empty_model, empty_presentation, InteractionIR(doc_id="demo-1"))


@pytest.mark.parametrize("mode", MODES)
def test_core18_relationship_endpoint_fields_validated_when_entity_declares_fields(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_authoring(monkeypatch, mode)
    orders = Entity("Orders", [Field("OrderId", DataType.STRING), Field("CustomerId", DataType.STRING)])
    customers = Entity("Customers", [Field("CustomerId", DataType.STRING)])
    base = SemanticModel(MODEL_SCHEMA_VERSION, "Demo", entities=[orders, customers])

    bad_from = Relationship("r_bad_from", "Orders", ["MissingKey"], "Customers", ["CustomerId"])
    with pytest.raises(ValueError, match="unknown from_field Orders.MissingKey"):
        SemanticModel(MODEL_SCHEMA_VERSION, "Demo", entities=[orders, customers], relationships=[bad_from])
    with pytest.raises(ValueError, match="unknown from_field Orders.MissingKey"):
        materialize(base, [add_relationship(bad_from)])

    bad_to = Relationship("r_bad_to", "Orders", ["CustomerId"], "Customers", ["NoSuchField"])
    with pytest.raises(ValueError, match="unknown to_field Customers.NoSuchField"):
        materialize(base, [add_relationship(bad_to)])

    good = Relationship("r_ok", "Orders", ["CustomerId"], "Customers", ["CustomerId"])
    updated = materialize(base, [add_relationship(good)])
    assert [rel.name for rel in updated.relationships] == ["r_ok"]

    stub_model = SemanticModel(
        MODEL_SCHEMA_VERSION,
        "Stub",
        entities=[Entity("A"), Entity("B")],
    )
    stub_rel = Relationship("r_stub", "A", ["Key"], "B", ["Key"])
    updated_stub = materialize(stub_model, [add_relationship(stub_rel)])
    assert [rel.name for rel in updated_stub.relationships] == ["r_stub"]


@pytest.mark.parametrize("mode", MODES)
def test_core23_non_equality_and_compound_joins_do_not_promote_child_table(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_tableau(monkeypatch, mode)
    non_eq_xml = (
        "<workbook><datasources><datasource name='ds_neq'>"
        "<connection class='federated'>"
        "<relation type='join' join='inner'>"
        "<clause type='join'><expression op='!='>"
        "<expression op='[Orders].[Id]'/><expression op='[Returns].[Id]'/>"
        "</expression></clause>"
        "<relation type='table' name='Orders' table='[Orders$]'/>"
        "<relation type='table' name='Returns' table='[Returns$]'/>"
        "</relation></connection></datasource>"
        "<datasource name='ds_compound'>"
        "<connection class='federated'>"
        "<relation type='join' join='left'>"
        "<clause type='join'><expression op='AND'>"
        "<expression op='='><expression op='[A].[K]'/><expression op='[B].[K]'/></expression>"
        "<expression op='='><expression op='[A].[M]'/><expression op='[B].[M]'/></expression>"
        "</expression></clause>"
        "<relation type='table' name='A' table='[A$]'/>"
        "<relation type='table' name='B' table='[B$]'/>"
        "</relation></connection></datasource>"
        "<datasource name='ds_absent'>"
        "<connection class='textscan' filename='Data/orders.csv'/>"
        "</datasource></datasources></workbook>"
    )
    twb_path = tmp_path / "joins.twb"
    twb_path.write_text(non_eq_xml, encoding="utf-8")

    ast = tableau_importer.import_tableau(twb_path)
    by_name = {node.name: node for node in ast.root.children if node.kind == "datasource"}
    assert by_name["ds_neq"].attributes["federation"] == {"kind": "unsupported"}
    assert by_name["ds_compound"].attributes["federation"] == {"kind": "unsupported"}
    assert by_name["ds_absent"].attributes.get("federation") is None

    twbx_path = tmp_path / "neq.twbx"
    with zipfile.ZipFile(twbx_path, "w") as archive:
        archive.writestr(
            "neq.twb",
            "<workbook><datasources><datasource name='ds_neq'>"
            "<connection class='federated'>"
            "<named-connection name='textscan.1'><connection class='textscan' filename='Data/orders.csv'/></named-connection>"
            "<relation type='join' join='inner'>"
            "<clause type='join'><expression op='&lt;'>"
            "<expression op='[Orders].[Id]'/><expression op='[Returns].[Id]'/>"
            "</expression></clause>"
            "<relation type='table' name='Orders' table='[orders.csv]' connection='textscan.1'/>"
            "<relation type='table' name='Returns' table='[returns.csv]' connection='textscan.1'/>"
            "</relation></connection></datasource></datasources></workbook>",
        )
        archive.writestr("Data/orders.csv", "Id,Amount\n1,10\n")
        archive.writestr("Data/returns.csv", "Id,Flag\n1,Y\n")

    with tableau_importer.open_tableau_package(twbx_path) as package:
        twbx_ast = tableau_importer.import_tableau(twbx_path)
        with pytest.raises(PackagedDataError, match="Unsupported federation node"):
            materialize_tableau_datasets(twbx_ast, package)


def test_core24_multi_datasource_metrics_preserve_distinct_identities_and_rust_json_perf(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    twb_xml = (
        "<workbook><datasources>"
        "<datasource name='SalesDS'>"
        "<column name='[Region]' datatype='string' role='dimension'/>"
        "<column name='[Revenue]' datatype='real' role='measure'/>"
        "<column name='[Cost]' datatype='real' role='measure'/>"
        "<column name='[Margin]' caption='Margin' datatype='real' role='measure'>"
        "<calculation formula='SUM([Revenue]) - SUM([Cost])'/></column>"
        "<column name='[DoubleMargin]' caption='DoubleMargin' datatype='real' role='measure'>"
        "<calculation formula='[Margin] * 2'/></column>"
        "</datasource>"
        "<datasource name='FinanceDS'>"
        "<column name='[Dept]' datatype='string' role='dimension'/>"
        "<column name='[Income]' datatype='real' role='measure'/>"
        "<column name='[Expense]' datatype='real' role='measure'/>"
        "<column name='[Margin]' caption='Margin' datatype='real' role='measure'>"
        "<calculation formula='SUM([Income]) - SUM([Expense])'/></column>"
        "<column name='[DoubleMargin]' caption='DoubleMargin' datatype='real' role='measure'>"
        "<calculation formula='[Margin] * 2'/></column>"
        "</datasource></datasources>"
        "<worksheets>"
        "<worksheet name='SalesSheet'><table>"
        "<view><datasource-dependencies datasource='SalesDS'/></view>"
        "<cols>[SalesDS].[none:Region:nk]</cols>"
        "<rows>[SalesDS].[usr:Margin:qk]</rows>"
        "<panes><pane><mark class='bar'/></pane></panes>"
        "</table></worksheet>"
        "<worksheet name='FinanceSheet'><table>"
        "<view><datasource-dependencies datasource='FinanceDS'/></view>"
        "<cols>[FinanceDS].[none:Dept:nk]</cols>"
        "<rows>[FinanceDS].[usr:Margin:qk]</rows>"
        "<panes><pane><mark class='bar'/></pane></panes>"
        "</table></worksheet>"
        "</worksheets></workbook>"
    )
    twb_path = tmp_path / "multi_ds.twb"
    twb_path.write_text(twb_xml, encoding="utf-8")
    source_ast = tableau_importer.import_tableau(twb_path)

    outputs: dict[str, dict[str, Any]] = {}
    for mode in MODES:
        _configure_ast_plan(monkeypatch, mode)
        compiled = ast_render_plan.compile_source_ast(source_ast)
        metric_names = [metric.name for metric in compiled.semantic_model.metrics]
        for expected_name in ("Margin", "DoubleMargin", "FinanceDS.Margin", "FinanceDS.DoubleMargin"):
            assert expected_name in metric_names
        metrics_by_name = {metric.name: metric for metric in compiled.semantic_model.metrics}
        double_refs = [
            node.name
            for node in walk_expression(metrics_by_name["DoubleMargin"].expression)
            if node.kind == "measure_ref"
        ]
        finance_double_refs = [
            node.name
            for node in walk_expression(metrics_by_name["FinanceDS.DoubleMargin"].expression)
            if node.kind == "measure_ref"
        ]
        assert double_refs == ["Margin"]
        assert finance_double_refs == ["FinanceDS.Margin"]
        visuals = {
            visual.title: {binding.role: binding.field_name for binding in visual.bindings}
            for page in compiled.presentation_ir.pages
            for visual in page.visuals
        }
        assert visuals["SalesSheet"][FieldRole.Y_AXIS] == "Margin"
        assert visuals["FinanceSheet"][FieldRole.Y_AXIS] == "FinanceDS.Margin"
        outputs[mode] = compiled.render_plan.to_dict()

    assert outputs["rust"] == outputs["python"]
    assert outputs["shadow"] == outputs["python"]

    nested = "[" * 48 + "1" + "]" * 48
    payload = json.dumps({"protocol": ast_render_plan_bridge.PROTOCOL, "extra": 1}).encode()
    res = subprocess.run([str(AST_PLAN_BIN)], input=payload, capture_output=True, check=False)
    assert res.returncode == 0
    assert json.loads(res.stdout)["status"] == "error"
    deep_payload = (
        f'{{"protocol":"{ast_render_plan_bridge.PROTOCOL}","x":{nested}}}'
    ).encode()
    res_deep = subprocess.run([str(AST_PLAN_BIN)], input=deep_payload, capture_output=True, check=False)
    assert res_deep.returncode == 0
    assert json.loads(res_deep.stdout)["status"] == "error"


@pytest.mark.parametrize("mode", MODES)
def test_core28_and_core35_boolean_matching_and_fixed_lod_partition_index(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_web_oracle(monkeypatch, mode)
    bool_context = {
        "datasets": {"Sales": {"rows": [{"Group": "A", "Val": 10}, {"Group": "B", "Val": 0}]}},
        "semantic_model": {
            "entities": [],
            "metrics": [
                {
                    "name": "IsPositive",
                    "expression": {
                        "kind": "binary",
                        "op": "gt",
                        "children": [
                            {"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Val"}]},
                            {"kind": "literal", "value": 5},
                        ],
                    },
                }
            ],
            "parameters": [],
        },
    }
    bool_visual = {
        "name": "BoolCheck",
        "page": "Overview",
        "kind": "table",
        "query": {
            "from_datasource": "Sales",
            "group_by": [{"kind": "field_ref", "name": "Group"}],
            "select": [{"alias": "IsPositive", "expression": {"kind": "measure_ref", "name": "IsPositive"}}],
            "filters": [],
        },
    }

    exact = web_numeric_oracle.evaluate_visual(
        bool_visual,
        {"field:Group": ["A", "B"], "measure:IsPositive": [True, False]},
        bool_context,
    )
    assert exact.status == "match"

    numeric_impostor = web_numeric_oracle.evaluate_visual(
        bool_visual,
        {"field:Group": ["A", "B"], "measure:IsPositive": [1, 0]},
        bool_context,
    )
    assert numeric_impostor.status == "mismatch"

    n_groups = 400
    lod_rows = [
        {"Group": f"G{i:03d}", "Val": float(i + 1)}
        for i in range(n_groups)
        for _ in range(2)
    ]
    lod_context = {
        "datasets": {"Sales": {"rows": lod_rows}},
        "semantic_model": {
            "entities": [
                {
                    "name": "Sales",
                    "fields": [
                        {
                            "name": "GroupTotal",
                            "expression": {
                                "kind": "lod",
                                "name": "fixed",
                                "children": [
                                    {"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Val"}]},
                                    {"kind": "field_ref", "name": "Group"},
                                ],
                            },
                        }
                    ],
                }
            ],
            "metrics": [
                {
                    "name": "MaxGroupTotal",
                    "expression": {
                        "kind": "agg",
                        "name": "max",
                        "children": [{"kind": "field_ref", "name": "GroupTotal"}],
                    },
                }
            ],
            "parameters": [],
        },
    }
    lod_visual = {
        "name": "LodPerf",
        "page": "Overview",
        "kind": "bar",
        "query": {
            "from_datasource": "Sales",
            "group_by": [{"kind": "field_ref", "name": "Group"}],
            "select": [{"alias": "MaxGroupTotal", "expression": {"kind": "measure_ref", "name": "MaxGroupTotal"}}],
            "filters": [],
        },
    }
    runtime = {
        "field:Group": [f"G{i:03d}" for i in range(n_groups)],
        "measure:MaxGroupTotal": [float((i + 1) * 2) for i in range(n_groups)],
    }
    started = time.perf_counter()
    lod_verdict = web_numeric_oracle.evaluate_visual(lod_visual, runtime, lod_context)
    elapsed = time.perf_counter() - started
    assert lod_verdict.status == "match"
    assert elapsed < 5.0


def _two_visual_report() -> FidelityReport:
    verdicts = (
        CapabilityVerdict(
            element=SourceElementRef("visual", "Sales", "v1"),
            destination="dataviz_web",
            support_level=SupportLevel.NATIVE,
            evidence=(EvidenceRef("screenshot", "evidence/v1.png"),),
        ),
        CapabilityVerdict(
            element=SourceElementRef("visual", "Profit", "v2"),
            destination="dataviz_web",
            support_level=SupportLevel.NATIVE,
            evidence=(EvidenceRef("screenshot", "evidence/v2.png"),),
        ),
        CapabilityVerdict(
            element=SourceElementRef("page", "Overview", "Overview"),
            destination="dataviz_web",
            support_level=SupportLevel.NATIVE,
            evidence=(EvidenceRef("screenshot", "evidence/overview.png"),),
        ),
        CapabilityVerdict(
            element=SourceElementRef("page", "Details", "Details"),
            destination="dataviz_web",
            support_level=SupportLevel.NATIVE,
            evidence=(EvidenceRef("screenshot", "evidence/details.png"),),
        ),
    )
    profile = DestinationProfile(
        schema_version=CAP_SCHEMA_VERSION,
        destination="dataviz_web",
        origin="tableau",
        verdicts=verdicts,
    )
    return FidelityReport.from_profile(profile, accepted=True)


def _fresh_evidence() -> EvidenceEnvelope:
    return EvidenceEnvelope(
        hashes=HASHES,
        frontend_build_id="web-1",
        captured_at="2026-08-09T20:00:00-04:00",
        viewport_width=1280,
        viewport_height=720,
        locale="es-CL",
        timezone="America/Santiago",
    )


def _page_comparison(page_id: str) -> VisualComparison:
    return VisualComparison(
        page_id=page_id,
        status=ComparisonStatus.PASSED,
        regions=(RegionComparison("chart", ComparisonStatus.PASSED, 0.0, 0.0, 0.0),),
    )


@pytest.mark.parametrize("mode", MODES)
def test_core29_requires_non_empty_expected_hashes_and_complete_coverage(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_fidelity_gate(monkeypatch, mode)
    report = _two_visual_report()
    now = datetime(2026, 8, 10, tzinfo=UTC)
    full_liveness = (
        VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 2, 2),
        VisualLiveness("v2", LivenessPolicy.REQUIRES_MARKS, 2, 2),
    )
    full_comparisons = (_page_comparison("Overview"), _page_comparison("Details"))

    empty_hashes = derive_fidelity_gate(
        report,
        evidence=_fresh_evidence(),
        expected_hashes={},
        liveness=full_liveness,
        comparisons=full_comparisons,
        now=now,
    )
    assert empty_hashes.status is GateStatus.BLOCKED
    assert empty_hashes.accepted is False
    assert "expected hashes are missing" in empty_hashes.blockers

    partial_hashes = derive_fidelity_gate(
        report,
        evidence=_fresh_evidence(),
        expected_hashes={"source": HASHES["source"]},
        liveness=full_liveness,
        comparisons=full_comparisons,
        now=now,
    )
    assert partial_hashes.status is GateStatus.BLOCKED
    assert partial_hashes.accepted is False
    assert "missing expected hash: dataset" in partial_hashes.blockers

    partial_visuals = derive_fidelity_gate(
        report,
        evidence=_fresh_evidence(),
        expected_hashes=HASHES,
        liveness=(VisualLiveness("v1", LivenessPolicy.REQUIRES_MARKS, 2, 2),),
        comparisons=full_comparisons,
        now=now,
    )
    assert partial_visuals.status is GateStatus.READY
    assert partial_visuals.accepted is False
    assert "v2: visual liveness capture pending" in partial_visuals.pending

    partial_pages = derive_fidelity_gate(
        report,
        evidence=_fresh_evidence(),
        expected_hashes=HASHES,
        liveness=full_liveness,
        comparisons=(_page_comparison("Overview"),),
        now=now,
    )
    assert partial_pages.status is GateStatus.READY
    assert partial_pages.accepted is False
    assert "Details: visual comparison pending" in partial_pages.pending

    complete = derive_fidelity_gate(
        report,
        evidence=_fresh_evidence(),
        expected_hashes=HASHES,
        liveness=full_liveness,
        comparisons=full_comparisons,
        now=now,
    )
    assert complete.status is GateStatus.ACCEPTED
    assert complete.accepted is True


def test_core29_rust_binary_enforces_expected_visual_and_page_ids_directly() -> None:
    request = {
        "protocol": fidelity_gate_bridge.PROTOCOL,
        "report": {"total": 4, "unsupported": 0, "manual_review": 0, "accepted": True},
        "evidence": {
            "hashes": HASHES,
            "expected_hashes": HASHES,
            "captured_at": "2026-08-09T20:00:00-04:00",
        },
        "liveness": [
            {
                "visual_id": "v1",
                "policy": "requires_marks",
                "row_count": 1,
                "mark_count": 1,
                "error": "",
            }
        ],
        "degradations": [],
        "comparisons": [{"page_id": "Overview", "status": "passed"}],
        "expected_visual_ids": ["v1", "v2"],
        "expected_page_ids": ["Overview", "Details"],
        "now": "2026-08-10T00:00:00+00:00",
        "max_evidence_age_micros": 86_400_000_000,
    }
    proc = subprocess.run(
        [str(FIDELITY_GATE_BIN)],
        input=json.dumps(request).encode("utf-8"),
        capture_output=True,
        check=False,
    )
    assert proc.returncode == 0
    envelope = json.loads(proc.stdout)
    assert envelope["status"] == "ok"
    decision = envelope["decision"]
    assert decision["status"] == "ready"
    assert decision["accepted"] is False
    assert "v2: visual liveness capture pending" in decision["pending"]
    assert "Details: visual comparison pending" in decision["pending"]


def test_core06_visual_origin_oracle_enforces_bounded_xml_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(visual_origin_oracle, "_MAX_XML_BYTES", 128)
    _configure_visual_origin(monkeypatch, "python")
    large_xml = "<workbook>" + ("a" * 256) + "</workbook>"

    twb = tmp_path / "oversized.twb"
    twb.write_text(large_xml, encoding="utf-8")
    with pytest.raises(ValueError, match="exceeds"):
        visual_origin_oracle._read_tableau_xml(twb)

    twbx = tmp_path / "oversized.twbx"
    with zipfile.ZipFile(twbx, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("oversized.twb", large_xml)
    with pytest.raises(ValueError, match="exceeds"):
        visual_origin_oracle._read_tableau_xml(twbx)


def _write_semantic_oracle_fixture(
    root: Path,
    *,
    measures_py: str,
    manifest: list[dict[str, Any]],
    measures_spec: list[dict[str, Any]],
) -> Path:
    data = root / "Demo.SemanticModel" / "Data"
    data.mkdir(parents=True)
    (data / "Orders.csv").write_text("Sales,Profit\n100,20\n50,10\n", encoding="utf-8")
    tables = root / "Demo.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "Orders.tmdl").write_text("table Orders\n", encoding="utf-8")
    measures_dir = root / "PythonMeasures"
    measures_dir.mkdir()
    (measures_dir / "measures.py").write_text(measures_py, encoding="utf-8")
    (measures_dir / "measures.manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    oracle_path = root / "oracle.json"
    oracle_path.write_text(
        json.dumps({"schemaVersion": 2, "measures": measures_spec}),
        encoding="utf-8",
    )
    return oracle_path


@pytest.mark.parametrize("mode", MODES)
def test_core36_semantic_oracle_caches_csv_reads_and_isolates_mutations(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    _configure_semantic_oracle(monkeypatch, mode)
    measures_py = (
        "from __future__ import annotations\n"
        "from typing import Any\n"
        "import pandas as pd\n"
        "DEFAULT_PARAMETERS = {'scale': 1}\n"
        "def m_mutate(df: pd.DataFrame, parameters: dict[str, Any] | None = None) -> Any:\n"
        "    parameters = {**DEFAULT_PARAMETERS, **(parameters or {})}\n"
        "    total = df['Sales'].sum()\n"
        "    df['Sales'] = 0\n"
        "    return total * parameters['scale']\n"
        "def m_read(df: pd.DataFrame, parameters: dict[str, Any] | None = None) -> Any:\n"
        "    return df['Sales'].sum() + df['Profit'].sum()\n"
    )
    manifest = [
        {"name": "Mutating", "table": "Orders", "function": "m_mutate", "status": "supported"},
        {"name": "Reading", "table": "Orders", "function": "m_read", "status": "supported"},
    ]
    measures_spec = [
        {"name": "Mutating", "csv": "Orders.csv", "expected": 150},
        {"name": "Reading", "csv": "Orders.csv", "expected": 180},
    ]
    oracle_path = _write_semantic_oracle_fixture(
        tmp_path, measures_py=measures_py, manifest=manifest, measures_spec=measures_spec
    )

    calls: list[Path] = []
    real_read_csv = pd.read_csv

    def counting_read_csv(path: Any, *args: Any, **kwargs: Any) -> pd.DataFrame:
        calls.append(Path(path).resolve())
        return real_read_csv(path, *args, **kwargs)

    monkeypatch.setattr(pd, "read_csv", counting_read_csv)
    report = semantic_oracle.validate_semantic_oracle(oracle_path, tmp_path)

    assert report["success"] is True
    assert report["measures"]["Mutating"]["actual"] == 150
    assert report["measures"]["Reading"]["actual"] == 180
    expected_reads = 2 if mode == "shadow" else 1
    assert len(calls) == expected_reads


@pytest.mark.parametrize(
    "malicious_source",
    [
        "import os\ndef f(df, parameters=None):\n    os.system('echo pwned')\n    return 1\n",
        "import subprocess\ndef f(df, parameters=None):\n    subprocess.run(['echo', 'pwned'])\n    return 1\n",
        "def f(df, parameters=None):\n    return eval('1+1')\n",
        "def f(df, parameters=None):\n    exec('x = 1')\n    return 1\n",
        "def f(df, parameters=None):\n    return open('marker.txt', 'w')\n",
        "def f(df, parameters=None):\n    return __import__('os').name\n",
        "def f(df, parameters=None):\n    return ().__class__.__bases__\n",
        "import pandas as pd\ndef f(df, parameters=None):\n    return pd.read_csv('Orders.csv')\n",
        "import pandas as pd\ndef f(df, parameters=None):\n    return 1\nRESULT = f(None)\n",
    ],
)
def test_core02_semantic_oracle_blocks_untrusted_measures_module(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, malicious_source: str
) -> None:
    _configure_semantic_oracle(monkeypatch, "python")
    marker = tmp_path / "pwned.txt"
    payload = malicious_source.replace("marker.txt", str(marker).replace("\\", "/"))
    oracle_path = _write_semantic_oracle_fixture(
        tmp_path,
        measures_py=payload,
        manifest=[{"name": "M", "table": "Orders", "function": "f", "status": "supported"}],
        measures_spec=[{"name": "M", "csv": "Orders.csv", "expected": 1}],
    )

    for mode in ("python", "rust"):
        _configure_semantic_oracle(monkeypatch, mode)
        with pytest.raises(ValueError, match="no permitid|no soportad|no permitido|no permitida"):
            semantic_oracle.validate_semantic_oracle(oracle_path, tmp_path)
    assert not marker.exists()
