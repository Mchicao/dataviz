import json
import sqlite3
from dataclasses import asdict, replace
from types import SimpleNamespace
from typing import Any
from unittest.mock import Mock, patch

import pytest

from apps.dataviz_service.knowledge.registry import KnowledgeRegistry
from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor, UnsupportedQueryError
from apps.dataviz_service.runtime.errors import (
    OpaqueDAXExecutionUnavailableError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.relationships import materialize_lookups, plan_lookups
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.runtime.rust_compiler import (
    RustCompilerConfig,
    RustCompilerUnsupported,
    compiler_request,
)
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.knowledge_sync import register_semantic_assets
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.authoring.operations import Operation, materialize
from core.compilers.pbip.adapter import PBIPAdapter
from core.compilers.pbip.dax import expression_to_dax
from core.compilers.pbip.tmdl import _column_block
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
)
from core.contracts.knowledge import MetricCertification
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Filter,
    Metric,
    Parameter,
    Relationship,
    RLSIntent,
    SemanticModel,
)
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode

RAW_DAX = "  UNSUPPORTEDCOLUMN('Facts'[Units], 0)  "


def reference(name: str) -> Expression:
    return Expression(kind="field_ref", entity="Facts", name=name)


def opaque_model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Synthetic opaque consumers",
        entities=[Entity("Facts", [
            Field("Key", DataType.INTEGER),
            Field("Units", DataType.INTEGER, source_column="Units"),
            Field("Opaque", DataType.INTEGER, description="Synthetic source calculation",
                  source_column="Opaque", expression=Expression(
                      kind="opaque", name="dax", value=RAW_DAX, data_type=DataType.INTEGER)),
            Field("Derived", DataType.INTEGER, expression=Expression(
                kind="binary", op="add", children=(reference("Opaque"), reference("Units")))),
        ])],
        metrics=[
            Metric("Unavailable", Expression(kind="agg", name="sum", children=(reference("Derived"),)), entity="Facts"),
            Metric("Total", Expression(kind="agg", name="sum", children=(reference("Units"),)), entity="Facts"),
        ],
    )


def shadow_data() -> Dataset:
    return Dataset.from_records("Facts", [
        {"Key": 1, "Units": 3, "Opaque": 100, "Derived": 101},
        {"Key": 2, "Units": 4, "Opaque": 200, "Derived": 201},
    ])


@pytest.fixture(scope="module")
def prepared_snapshot(
    tmp_path_factory: pytest.TempPathFactory,
) -> tuple[DatasetSnapshotStorage, dict[str, Any]]:
    storage = DatasetSnapshotStorage(
        InMemoryObjectBackend(),
        staging_directory=tmp_path_factory.mktemp("opaque_staging"),
    )
    prepared = storage.prepare("tenant", "Facts", shadow_data())
    return storage, asdict(prepared.manifest)


def dependency_query(dependency: str) -> QuerySpec:
    total = Expression(kind="measure_ref", name="Total")
    expression = Expression(kind="measure_ref", name="Unavailable") if dependency == "metric" else reference(
        "Derived" if dependency == "derived" else "Opaque")
    if dependency == "filter":
        return QuerySpec("Facts", select=[SelectItem(total, "result")],
                         filters=[Predicate("gt", expression, [0])])
    if dependency == "sort":
        return QuerySpec("Facts", select=[SelectItem(reference("Units"), "result")],
                         sort_by=[SortKey(expression)])
    if dependency == "group":
        return QuerySpec("Facts", select=[SelectItem(total, "result")], group_by=[expression])
    if dependency == "selection":
        return QuerySpec("Facts", select=[SelectItem(total, "result")], selections=[Predicate("gt", expression, [0])])
    return QuerySpec("Facts", select=[SelectItem(expression, "result")])


def presentation(*names: str) -> PresentationIR:
    return PresentationIR(doc_id="synthetic", pages=(PagePresentation(
        page_id="page", name="Synthetic page", visuals=tuple(
            VisualPresentation(
                visual_id=name, intent=VisualIntentKind.BAR, title=f"Chart {name}",
                geometry=VisualGeometry(x=11, y=12, width=300, height=150),
                bindings=(DataBinding(binding_id=name, field_name=name, role=FieldRole.VALUE,
                                      format_string="#,##0"),),
            ) for name in names
        ),
    ),))


def test_whole_field_opaque_roundtrip_preserves_formula_type_and_identity() -> None:
    model = opaque_model()
    restored = SemanticModel.from_json(model.to_json())
    assert restored == model
    field = restored.entities[0].fields[2]
    assert field.name == field.source_column == "Opaque"
    assert field.data_type == field.expression.data_type == DataType.INTEGER
    assert field.expression.value == RAW_DAX
    assert len(restored.entities[0].fields) == 4
    assert expression_to_dax(field.expression) == (RAW_DAX, [])


def test_nested_opaque_field_is_refused() -> None:
    model = opaque_model()
    opaque = model.entities[0].fields[2].expression
    nested = Expression(kind="binary", op="add", children=(opaque, Expression(kind="literal", value=1)))
    with pytest.raises(ValueError, match="whole metric or field expression"):
        replace(model, entities=[Entity("Facts", [Field("Nested", expression=nested)])], metrics=[])


@pytest.mark.parametrize("context", ["parameter", "rls", "filter"])
def test_non_formula_contexts_still_refuse_opaque(context: str) -> None:
    model = opaque_model()
    opaque = model.entities[0].fields[2].expression
    with pytest.raises(ValueError):
        if context == "parameter":
            replace(model, parameters=[Parameter("P", DataType.INTEGER, expression=opaque)])
        elif context == "rls":
            replace(model, rls_intents=[RLSIntent("Policy", "Facts", opaque)])
        else:
            Filter("F", opaque, "eq", [1])


@pytest.mark.parametrize("dependency", ["opaque", "derived", "metric", "filter", "sort", "group", "selection"])
def test_legacy_runtime_never_reads_opaque_physical_shadow(dependency: str) -> None:
    executor = QueryExecutor(opaque_model())
    with pytest.raises(OpaqueDAXExecutionUnavailableError):
        executor.execute(dependency_query(dependency), shadow_data())
    if dependency == "opaque":
        result = executor.execute(QuerySpec("Facts", select=[SelectItem(Expression(kind="measure_ref", name="Total"), "result")]), shadow_data())
        assert result.rows == ({"result": 7},)


@pytest.mark.parametrize("dependency", ["opaque", "derived", "metric", "filter", "sort", "group", "selection"])
def test_relationship_lowering_keeps_opaque_unavailable(dependency: str) -> None:
    model = opaque_model()
    model = replace(model, entities=[*model.entities, Entity("Lookup", [Field("Key"), Field("Label")])],
                    relationships=[Relationship("Lookup", "Facts", ["Key"], "Lookup", ["Key"])])
    query = dependency_query(dependency)
    query = replace(query, select=[*query.select, SelectItem(Expression(kind="field_ref", entity="Lookup", name="Label"), "label")])
    with pytest.raises((OpaqueDAXExecutionUnavailableError, UnknownFieldError), match="[Oo]paque"):
        plan = plan_lookups(model, query)
        assert plan is not None
        data = materialize_lookups(plan, {"Facts": shadow_data(), "Lookup": Dataset.from_records("Lookup", [{"Key": 1, "Label": "A"}, {"Key": 2, "Label": "B"}])})
        QueryExecutor().execute(plan.query, data)


def test_unrelated_relationship_sum_remains_exact() -> None:
    model = opaque_model()
    model = replace(model, entities=[*model.entities, Entity("Lookup", [Field("Key"), Field("Label")])],
                    relationships=[Relationship("Lookup", "Facts", ["Key"], "Lookup", ["Key"])])
    label = Expression(kind="field_ref", entity="Lookup", name="Label")
    query = QuerySpec("Facts", select=[SelectItem(label, "label"), SelectItem(Expression(kind="measure_ref", name="Total"), "result")], group_by=[label])
    plan = plan_lookups(model, query)
    assert plan is not None
    data = materialize_lookups(plan, {"Facts": shadow_data(), "Lookup": Dataset.from_records("Lookup", [{"Key": 1, "Label": "A"}, {"Key": 2, "Label": "B"}])})
    assert QueryExecutor().execute(plan.query, data).rows == ({"label": "A", "result": 3}, {"label": "B", "result": 4})


@pytest.mark.parametrize("name", ["Opaque", "Derived"])
def test_opaque_policy_dependencies_cannot_use_physical_shadows(name: str) -> None:
    model = replace(opaque_model(), rls_intents=[RLSIntent("Policy", "Facts", Expression(
        kind="binary", op="gt", children=(reference(name), Expression(kind="literal", value=0))))])
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        require_physical_rls_identity(model, "Facts")


@pytest.mark.parametrize(
    ("mode", "dependency", "include_shadow"),
    [
        ("python", "opaque", True),
        ("python", "derived", True),
        ("python", "metric", True),
        ("python", "filter", True),
        ("python", "sort", True),
        ("python", "group", True),
        ("python", "selection", True),
        ("shadow", "opaque", False),
        ("rust", "opaque", False),
    ],
    ids=[
        "opaque-python",
        "derived-python",
        "metric-python",
        "filter-python",
        "sort-python",
        "group-python",
        "selection-python",
        "opaque-shadow",
        "opaque-rust",
    ],
)
def test_snapshot_refuses_opaque_dependencies_before_object_download(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
    prepared_snapshot: tuple[DatasetSnapshotStorage, dict[str, Any]],
    mode: str,
    dependency: str,
    include_shadow: bool,
) -> None:
    storage, base_manifest = prepared_snapshot
    manifest = (
        base_manifest
        if include_shadow
        else {
            **base_manifest,
            "schema": [
                field for field in base_manifest["schema"] if field["name"] in {"Key", "Units"}
            ],
        }
    )
    download = Mock(side_effect=AssertionError("Opaque queries must not download objects"))
    monkeypatch.setattr(storage.backend, "download_to", download)
    executor = DuckDBQueryExecutor(compiler=RustCompilerConfig(mode=mode), work_dir=tmp_path / "worker")
    with pytest.raises(UnsupportedQueryError):
        executor.execute_snapshot(tenant_id="tenant", version_id="version", query=dependency_query(dependency),
                                  model=opaque_model(), principal=None, rls_roles=frozenset(), storage=storage,
                                  manifest=manifest, dataset_name="Facts")
    download.assert_not_called()


@pytest.mark.parametrize("dependency", ["opaque", "derived", "metric", "filter", "sort", "group", "selection"])
def test_rust_request_refuses_opaque_dependencies(dependency: str) -> None:
    fields = {name: SimpleNamespace(physical_type="int64") for name in shadow_data().columns}
    with pytest.raises(RustCompilerUnsupported):
        compiler_request(dependency_query(dependency), opaque_model(), fields, "Facts")


@pytest.mark.parametrize("boundary", ["legacy", "rust_request", "snapshot"])
def test_qualified_opaque_sort_cannot_hide_behind_an_output_alias(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
    prepared_snapshot: tuple[DatasetSnapshotStorage, dict[str, Any]],
    boundary: str,
) -> None:
    model = opaque_model()
    query = QuerySpec("Facts", select=[SelectItem(reference("Units"), "Opaque")],
                      sort_by=[SortKey(reference("Opaque"))])
    if boundary == "legacy":
        with pytest.raises(OpaqueDAXExecutionUnavailableError):
            QueryExecutor(model).execute(query, shadow_data())
    elif boundary == "rust_request":
        fields = {name: SimpleNamespace(physical_type="int64") for name in shadow_data().columns}
        with pytest.raises(RustCompilerUnsupported):
            compiler_request(query, model, fields, "Facts")
    else:
        storage, manifest = prepared_snapshot
        download = Mock(side_effect=AssertionError("Qualified opaque sort must be refused before download"))
        monkeypatch.setattr(storage.backend, "download_to", download)
        with pytest.raises(UnsupportedQueryError):
            DuckDBQueryExecutor(work_dir=tmp_path / "worker").execute_snapshot(
                tenant_id="tenant", version_id="version", query=query, model=model, principal=None,
                rls_roles=frozenset(), storage=storage, manifest=manifest, dataset_name="Facts")
        download.assert_not_called()


def test_snapshot_unrelated_sum_remains_exact(
    tmp_path,
    prepared_snapshot: tuple[DatasetSnapshotStorage, dict[str, Any]],
) -> None:
    storage, manifest = prepared_snapshot
    query = QuerySpec("Facts", select=[SelectItem(Expression(kind="measure_ref", name="Total"), "result")])
    result = DuckDBQueryExecutor(work_dir=tmp_path / "worker").execute_snapshot(
        tenant_id="tenant", version_id="version", query=query, model=opaque_model(), principal=None,
        rls_roles=frozenset(), storage=storage, manifest=manifest, dataset_name="Facts")
    assert result.rows == ({"result": 7},)
    fields = {name: SimpleNamespace(physical_type="int64") for name in shadow_data().columns}
    assert compiler_request(query, opaque_model(), fields, "Facts")


def test_durable_compile_retains_layout_and_bindings_but_blocks_dependent_queries() -> None:
    authored = presentation("Opaque", "Derived", "Unavailable", "Total")
    compiled = DataVIZRenderPlanCompiler(origin="power_bi").compile(opaque_model(), authored).body
    for original, visual in zip(authored.pages[0].visuals, compiled["visuals"], strict=True):
        assert visual["kind"] == "bar"
        assert visual["title"] == original.title
        assert visual["geometry"]["x"] == 11
        assert visual["geometry"]["width"] == 300
        assert list(visual["data_roles"].values()) == [f"{'measure' if original.visual_id in {'Unavailable', 'Total'} else 'field'}:{original.visual_id}"]
        assert (visual["query"] is None) == (original.visual_id != "Total")
    diagnostics = compiled["metadata"]["diagnostics"]
    assert len(diagnostics) == 3
    assert all("opaque" in diagnostic["reason"] for diagnostic in diagnostics)


@pytest.mark.parametrize(
    ("native", "dependency"),
    [
        (False, "none"),
        (True, "none"),
        (True, "filter"),
        (True, "sort"),
        (True, "untranslated_filter"),
    ],
)
def test_direct_powerbi_consumer_of_prepared_ir_blocks_opaque_dependencies(native: bool, dependency: str) -> None:
    model = opaque_model()
    declarations = tuple(SourceNode(
        node_id=f"declaration-{field.name}", name=field.name, kind=NodeKind.FIELD,
        origin_tag="calculated_column" if field.expression is not None else "column",
        attributes={"format_string": "#,##0"},
    ) for field in model.entities[0].fields) + tuple(SourceNode(
        node_id=f"declaration-{metric.name}", name=metric.name, kind=NodeKind.CALCULATION,
        origin_tag="measure",
    ) for metric in model.metrics)
    visuals = []
    for name in ("Opaque", "Derived", "Unavailable", "Total"):
        raw = {
            "x": 11, "y": 12, "width": 300, "height": 150,
            "config": {"singleVisual": {"projections": {"Values": [{"queryRef": f"Facts.{name}"}]}}},
        }
        if native:
            raw["visual"] = {"query": {"queryState": {"Values": {"projections": [{"field": {
                "Measure" if name in {"Unavailable", "Total"} else "Column": {
                    "Expression": {"SourceRef": {"Entity": "Facts"}}, "Property": name,
                },
            }}]}}}}
        if dependency == "sort":
            raw.setdefault("visual", {}).setdefault("query", {})["sortDefinition"] = {"sort": [{
                "field": {"Column": {"Expression": {"SourceRef": {"Entity": "Facts"}}, "Property": "Opaque"}},
                "direction": "Ascending",
            }]}
        visuals.append(SourceNode(
            node_id=f"visual-{name}", kind=NodeKind.VISUAL, name=f"Chart {name}",
            attributes={"visual_id": name, "visual_type": "barChart"}, raw_payload=raw,
        ))
    filters = (SourceNode(
        node_id="filter", kind=NodeKind.FILTER, origin_tag="filter", name="Derived",
        raw_payload=({"name": "Derived", "filterType": "advanced", "operator": "unavailable"}
                     if dependency == "untranslated_filter" else
                     {"name": "Derived", "from": "Derived", "where": [{"condition": {"in": {"values": [1]}}}]}),
    ),) if dependency in {"filter", "untranslated_filter"} else ()
    ast = SourceAST(origin_kind=OriginKind.POWER_BI, root=SourceNode(
        node_id="root", name="Synthetic", kind=NodeKind.DOCUMENT, children=(
            SourceNode(node_id="table", name="Facts", kind=NodeKind.DATASOURCE, origin_tag="table", children=declarations),
            SourceNode(node_id="page", name="page", kind=NodeKind.PAGE, origin_tag="page", children=(*visuals, *filters)),
        ),
    ))
    compiler = PowerBIRenderPlanCompiler()
    with patch.object(compiler._semantic_compiler, "compile_with_notes", return_value=(model, [])):
        result = compiler.compile(ast)
    assert result.semantic_model == model
    for visual in result.render_plan.body["visuals"]:
        name = visual["name"].split("::")[1]
        assert visual["kind"] == "bar"
        assert visual["title"] == f"Chart {name}"
        assert visual["geometry"]["x"] == 11
        assert visual["data_roles"]
        assert (visual["query"] is None) == (dependency != "none" or name != "Total")
    assert any("unavailable" in note for note in result.notes)
    assert all(visual.bindings[0].format_string == "#,##0"
               for visual in result.presentation_ir.pages[0].visuals[:2])


@pytest.mark.parametrize("context", ["semantic_filter", "interaction_filter", "sort"])
def test_durable_compile_blocks_opaque_filter_and_sort_dependencies(context: str) -> None:
    model = opaque_model()
    authored = presentation("Total")
    interaction = None
    if context == "semantic_filter":
        model = replace(model, filters=[Filter("F", reference("Derived"), "gt", [0])])
    elif context == "interaction_filter":
        interaction = InteractionIR(doc_id="synthetic", global_filters=(FilterCondition(
            filter_id="F", name="Synthetic filter", target_field="Derived", operator=FilterOperator.GREATER_THAN,
            values=(0,), scope=FilterScope.WORKBOOK),))
    else:
        visual = authored.pages[0].visuals[0]
        authored = replace(authored, pages=(replace(authored.pages[0], visuals=(replace(visual, bindings=(
            *visual.bindings, DataBinding(binding_id="sort", field_name="Derived", role=FieldRole.TOOLTIP, sort_order="asc"),
        )),)),))
    compiled = DataVIZRenderPlanCompiler().compile(model, authored, interaction).body
    assert compiled["visuals"][0]["query"] is None
    assert "opaque" in compiled["metadata"]["diagnostics"][0]["reason"]


@pytest.mark.parametrize("raw", [RAW_DAX, "VAR X = UNSUPPORTEDCOLUMN('Facts'[Units])\nRETURN X  "])
def test_tmdl_exports_original_opaque_dax_as_calculated_column(raw: str) -> None:
    field = replace(opaque_model().entities[0].fields[2], expression=Expression(kind="opaque", name="dax", value=raw))
    lines, notes = _column_block(field, "Facts")
    text = "\n".join(lines)
    assert "column 'Opaque' = " in text
    assert "sourceColumn:" not in text
    assert "dataType: int64" in text
    if "\n" in raw:
        assert text.split("```", 2)[1].removeprefix("\n").removesuffix("\n\t\t") == "\n".join(f"\t\t{line}" for line in raw.split("\n"))
    else:
        assert f"column 'Opaque' = {raw}\n" in text
    assert notes == []


def test_pbip_export_never_replaces_opaque_or_derived_fields() -> None:
    model = opaque_model()
    fields = [replace(field, data_type=DataType.STRING) if field.expression is not None else field
              for field in model.entities[0].fields]
    model = replace(model, entities=[replace(model.entities[0], fields=fields)])
    data = Dataset.from_records("Facts", [{"Key": 1, "Units": 3, "Opaque": "a", "Derived": "a"}, {"Key": 2, "Units": 4, "Opaque": "A", "Derived": "A"}])
    adapter = PBIPAdapter(datasets={"Facts": data}, presentation=presentation("Opaque", "Derived"))
    project = adapter.build_project(model)
    tmdl_text = "\n".join(file.content for file in project.files if file.kind == "tmdl")
    assert RAW_DAX in tmdl_text
    assert not any(note["category"] == "case_sensitive_surrogate" for note in project.approximations)
    visual_files = [file for file in project.files if file.relative_path.endswith("/visual.json")]
    bound_properties = set()
    for visual_file in visual_files:
        payload = json.loads(visual_file.content)
        for bucket in payload["visual"]["query"]["queryState"].values():
            for projection in bucket.get("projections", []):
                column = projection.get("field", {}).get("Column")
                if column is not None:
                    bound_properties.add(column["Property"])
    assert bound_properties == {"Opaque", "Derived"}


@pytest.mark.parametrize("kind", ["add", "update"])
def test_authoring_cannot_inject_raw_opaque_field(kind: str) -> None:
    opaque = opaque_model()
    base = replace(opaque, entities=[Entity("Facts", [Field("Key"), Field("Units"), Field("Opaque"), Field("Derived")])])
    if kind == "add":
        base = replace(base, entities=[], metrics=[])
    with pytest.raises(ValueError, match="cannot introduce or modify opaque DAX field bodies"):
        materialize(base, [Operation(kind, "entity", "Facts", opaque.entities[0])])


def test_authoring_keeps_imported_opaque_on_unrelated_edit_and_refuses_body_change() -> None:
    model = opaque_model()
    entity = replace(model.entities[0], description="Edited title")
    changed = materialize(model, [Operation("update", "entity", "Facts", entity)])
    assert changed.entities[0].fields == model.entities[0].fields
    fields = list(entity.fields)
    fields[2] = replace(fields[2], expression=Expression(kind="opaque", name="dax", value="OTHERFUNCTION()"))
    with pytest.raises(ValueError, match="opaque DAX field bodies"):
        materialize(model, [Operation("update", "entity", "Facts", replace(entity, fields=fields))])


def test_knowledge_projection_references_unsupported_formula_without_executed_claims() -> None:
    connection = sqlite3.connect(":memory:")
    try:
        registry = KnowledgeRegistry(connection)
        projected = register_semantic_assets(
            registry,
            tenant_id="tenant",
            origin_kind=OriginKind.POWER_BI,
            created_by="synthetic-test",
            semantic_model=opaque_model(),
        )
        column = next(column for column in projected.columns if column.display_name == "Opaque")
        assert column.description == "Opaque DAX calculated column; neutral execution unavailable. Synthetic source calculation"
        assert "entities/Facts/fields/Opaque/expression" in projected.formula_node_paths
        assert "entities/Facts/fields/Opaque" not in projected.dimension_node_paths
        assert all(entry.certification == MetricCertification.NONE for entry in projected.metric_entries)
        assert connection.execute("SELECT COUNT(*) FROM knowledge_lineage_edges").fetchone()[0] == 0
    finally:
        connection.close()
