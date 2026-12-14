
import ast
import json
import zipfile
from pathlib import Path

import pytest

from core.compilers.pbip import PBIPAdapter
from core.compilers.pbip.dax import expression_to_dax
from core.compilers.powerbi import compile_powerbi_render_plan
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Field,
    Parameter,
    SemanticModel,
)
from core.contracts.source_ast import SCHEMA_VERSION, NodeKind, SourceAST
from core.importers.powerbi import compile_powerbi_ast, import_powerbi

_MODEL_TMDL = (
    "model SalesModel\n"
    "\tlineageTag: 11111111-1111-1111-1111-111111111111\n"
    "\n"
    "\trelationship 'Customer'[CustomerKey] to 'Sales'[CustomerKey]\n"
    "\t\tcardinality: manyToOne\n"
    "\t\tcrossFilteringBehavior: single\n"
    "\t\tisActive: true\n"
    "\n"
    "\texpression MinThreshold = 100\n"
    "\t\tkind: parameter\n"
)

_SALES_TMDL = (
    "table Sales\n"
    "\tlineageTag: 22222222-2222-2222-2222-222222222222\n"
    "\tcolumn Amount\n"
    "\t\tdataType: double\n"
    "\t\tsummarizeBy: sum\n"
    "\t\tsourceColumn: Amount\n"
    "\tcolumn OrderDate\n"
    "\t\tdataType: dateTime\n"
    "\t\tisHidden: true\n"
    "\tcolumn CustomerKey\n"
    "\t\tdataType: int64\n"
    "\t\tsourceColumn: CustomerKey\n"
    "\tmeasure TotalAmount = SUM(Sales[Amount])\n"
    "\t\tformatString: #,##0.00\n"
    '\tmeasure ComplexMeasure = CALCULATE(SUM(Sales[Amount]), FILTER(Sales, Sales[Region] = "West"))\n'
    "\t\tformatString: $#,##0.00\n"
    "\tpartition Sales = m\n"
    "\t\tmode: import\n"
    "\t\tsource =\n"
    "\t\t\tlet\n"
    "\t\t\t\tSource = #table(type table [Amount], {{}})\n"
    "\t\t\tin\n"
    "\t\t\t\tSource\n"
)

_CUSTOMER_TMDL = (
    "table Customer\n"
    "\tlineageTag: 33333333-3333-3333-3333-333333333333\n"
    "\tcolumn CustomerKey\n"
    "\t\tdataType: int64\n"
    "\t\tisKey: true\n"
    "\t\tsourceColumn: CustomerKey\n"
    "\tcolumn Region\n"
    "\t\tdataType: string\n"
)


def _build_pbip_project(parent: Path, name: str = "Sales") -> Path:
    root = parent / name
    root.mkdir(parents=True, exist_ok=True)
    pbip_entry = root / f"{name}.pbip"
    pbip_entry.write_text(json.dumps({"artifactType": "PBIP", "version": "1.0"}), encoding="utf-8")

    sem = root / f"{name}.SemanticModel"
    (sem / "definition" / "tables").mkdir(parents=True)
    (sem / ".platform").write_text("{}", encoding="utf-8")
    (sem / "definition" / "model.tmdl").write_text(_MODEL_TMDL, encoding="utf-8")
    (sem / "definition" / "tables" / "Sales.tmdl").write_text(_SALES_TMDL, encoding="utf-8")
    (sem / "definition" / "tables" / "Customer.tmdl").write_text(_CUSTOMER_TMDL, encoding="utf-8")

    report = root / f"{name}.Report"
    pages = report / "definition" / "pages"
    (
        pages
        / "00000000-0000-0000-0000-000000000001"
        / "visuals"
        / "00000000-0000-0000-0000-000000000010"
    ).mkdir(parents=True)
    (report / ".platform").write_text("{}", encoding="utf-8")
    (report / "definition" / "report.json").write_text(
        json.dumps({"themeCollection": {}}), encoding="utf-8"
    )
    (pages / "pages.json").write_text(
        json.dumps({"pageOrder": ["00000000-0000-0000-0000-000000000001"]}), encoding="utf-8"
    )
    page_dir = pages / "00000000-0000-0000-0000-000000000001"
    (page_dir / "page.json").write_text(
        json.dumps({"displayName": "Overview", "width": 1280, "height": 720, "filters": []}),
        encoding="utf-8",
    )
    (page_dir / "visuals" / "00000000-0000-0000-0000-000000000010" / "visual.json").write_text(
        json.dumps({"visual": {"visualType": "clusteredBarChart"}, "filters": []}),
        encoding="utf-8",
    )
    return root


def _build_pbit(path: Path) -> Path:
    schema = {
        "model": {
            "tables": [
                {
                    "name": "Sales",
                    "columns": [
                        {"name": "Amount", "dataType": "double", "summarizeBy": "sum"},
                        {"name": "OrderDate", "dataType": "dateTime", "isHidden": True},
                        {"name": "CustomerKey", "dataType": "int64"},
                    ],
                    "measures": [
                        {
                            "name": "TotalAmount",
                            "expression": "SUM(Sales[Amount])",
                            "formatString": "#,##0.00",
                        },
                    ],
                },
                {
                    "name": "Customer",
                    "columns": [
                        {"name": "CustomerKey", "dataType": "int64", "isKey": True},
                        {"name": "Region", "dataType": "string"},
                    ],
                },
            ],
            "relationships": [
                {
                    "name": "Cust_Sales",
                    "fromTable": "Customer",
                    "fromColumn": "CustomerKey",
                    "toTable": "Sales",
                    "toColumn": "CustomerKey",
                    "cardinality": "manyToOne",
                    "crossFilteringBehavior": "single",
                    "isActive": True,
                }
            ],
            "expressions": [{"name": "MinThreshold", "kind": "parameter", "expression": "100"}],
        }
    }
    layout = {
        "sections": [
            {
                "displayName": "Overview",
                "visualContainers": [
                    {"config": json.dumps({"singleVisual": {"visualType": "card"}})}
                ],
            }
        ]
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("DataModelSchema", json.dumps(schema))
        zf.writestr("Report/Layout", json.dumps(layout))
    return path


def _build_pbixproj(parent: Path, name: str = "Sales") -> Path:
    root = parent / name
    model_tables = root / "Model" / "tables"
    section_visuals = root / "Report" / "sections" / "Overview" / "visualContainers" / "00000_bar"
    model_tables.mkdir(parents=True, exist_ok=True)
    section_visuals.mkdir(parents=True, exist_ok=True)
    (root / ".pbixproj.json").write_text(
        json.dumps({"settings": {"modelSerialization": "Tmdl"}}), encoding="utf-8"
    )
    (root / "Model" / "model.tmdl").write_text(_MODEL_TMDL, encoding="utf-8")
    (model_tables / "Sales.tmdl").write_text(_SALES_TMDL, encoding="utf-8")
    (model_tables / "Customer.tmdl").write_text(_CUSTOMER_TMDL, encoding="utf-8")
    report = root / "Report"
    (report / "report.json").write_text(json.dumps({"sections": ["Overview"]}), encoding="utf-8")
    section = report / "sections" / "Overview"
    (section / "section.json").write_text(
        json.dumps({"displayName": "Overview", "width": 1280, "height": 720}),
        encoding="utf-8",
    )
    (section_visuals / "config.json").write_text(
        json.dumps(
            {
                "singleVisual": {
                    "visualType": "clusteredBarChart",
                    "projections": {"Values": [{"queryRef": "Sum(Sales.Amount)"}]},
                }
            }
        ),
        encoding="utf-8",
    )
    (section_visuals / "query.json").write_text(
        json.dumps({"Commands": [{"SemanticQueryDataShapeCommand": {}}]}), encoding="utf-8"
    )
    (section_visuals / "dataTransforms.json").write_text(
        json.dumps({"objects": {"categoryLabels": {}}}), encoding="utf-8"
    )
    (section_visuals / "filters.json").write_text(json.dumps([]), encoding="utf-8")
    (section_visuals / "visualContainer.json").write_text(
        json.dumps({"x": 10, "y": 20, "width": 500, "height": 300}), encoding="utf-8"
    )
    return root


def _build_raw_pbixproj(parent: Path, name: str = "RawSales") -> Path:
    root = parent / name
    model_dir = root / "Model"
    visual_dir = root / "Report" / "sections" / "Overview" / "visualContainers" / "00000_card"
    model_dir.mkdir(parents=True)
    visual_dir.mkdir(parents=True)
    (root / ".pbixproj.json").write_text(
        json.dumps({"settings": {"modelSerialization": "Raw"}}), encoding="utf-8"
    )
    (model_dir / "database.json").write_text(
        json.dumps(
            {
                "model": {
                    "tables": [
                        {
                            "name": "Sales",
                            "columns": [{"name": "Amount", "dataType": "double"}],
                            "measures": [
                                {"name": "TotalAmount", "expression": "SUM(Sales[Amount])"}
                            ],
                        }
                    ],
                    "relationships": [],
                    "expressions": [],
                }
            }
        ),
        encoding="utf-8",
    )
    report_dir = root / "Report"
    (report_dir / "report.json").write_text(
        json.dumps({"sections": ["Overview"]}), encoding="utf-8"
    )
    section_dir = report_dir / "sections" / "Overview"
    (section_dir / "section.json").write_text(
        json.dumps({"displayName": "Overview", "width": 1280, "height": 720}),
        encoding="utf-8",
    )
    (visual_dir / "config.json").write_text(
        json.dumps({"singleVisual": {"visualType": "card"}}), encoding="utf-8"
    )
    return root


def test_import_pbip_basic(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    assert isinstance(doc, SourceAST)
    assert doc.schema_version == SCHEMA_VERSION
    assert doc.origin_kind is OriginKind.POWER_BI
    assert doc.provenance is not None
    assert doc.provenance.origin == OriginKind.POWER_BI.value
    assert doc.root.kind is NodeKind.DOCUMENT
    assert doc.root.origin_tag == "pbip"
    doc.validate()


def test_import_pbip_from_entry_file(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    entry = root / "Sales.pbip"
    doc = import_powerbi(entry)
    assert doc.root.kind is NodeKind.DOCUMENT


def test_import_pbip_preserves_tables_columns_measures(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    tables = [
        n for n in _walk(doc.root) if n.kind is NodeKind.DATASOURCE and n.origin_tag == "table"
    ]
    table_names = {t.name for t in tables}
    assert {"Sales", "Customer"} <= table_names

    sales = next(t for t in tables if t.name == "Sales")
    columns = [c for c in sales.children if c.origin_tag == "column"]
    assert any(c.name == "Amount" for c in columns)
    amount = next(c for c in columns if c.name == "Amount")
    assert amount.attributes["tmdl_data_type"] == "double"
    assert amount.attributes["data_type_hint"] == "decimal"

    hidden = next(c for c in columns if c.name == "OrderDate")
    assert hidden.attributes["is_hidden"] is True

    measures = [c for c in sales.children if c.origin_tag == "measure"]
    assert any(m.name == "TotalAmount" for m in measures)
    total = next(m for m in measures if m.name == "TotalAmount")
    assert total.attributes["expression"] == "SUM(Sales[Amount])"
    assert total.attributes["format_string"] == "#,##0.00"


def test_import_pbip_preserves_relationships(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    rels = [
        n
        for n in _walk(doc.root)
        if n.kind is NodeKind.RELATIONSHIP and n.origin_tag == "relationship"
    ]
    assert len(rels) == 1
    rel = rels[0]
    assert rel.attributes["from_table"] == "Customer"
    assert rel.attributes["to_table"] == "Sales"
    assert rel.attributes["cardinality"] == "manyToOne"
    assert rel.attributes["is_active"] is True


def test_import_pbip_preserves_parameter(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    params = [n for n in _walk(doc.root) if n.kind is NodeKind.PARAMETER]
    assert len(params) == 1
    assert params[0].name == "MinThreshold"
    assert params[0].attributes["kind"] == "parameter"


def test_import_pbip_preserves_report_pages_visuals(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert len(pages) == 1
    assert pages[0].name == "Overview"
    visuals = [n for n in pages[0].children if n.kind is NodeKind.VISUAL]
    assert len(visuals) == 1
    assert visuals[0].attributes["visual_type"] == "clusteredBarChart"


def test_import_pbip_preserves_unknowns(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    (root / "mystery.txt").write_text("hello", encoding="utf-8")
    doc = import_powerbi(root)
    unknowns = [n for n in doc.root.children if n.kind is NodeKind.UNKNOWN]
    assert any(u.name == "mystery.txt" for u in unknowns)


def test_import_pbip_provenance_no_absolute_path(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root, workspace_root=tmp_path)
    assert doc.provenance is not None
    assert ":" not in doc.provenance.artifact_path
    assert "\\" not in doc.provenance.artifact_path


def test_import_pbip_deterministic(tmp_path: Path) -> None:
    root1 = _build_pbip_project(tmp_path / "a")
    root2 = _build_pbip_project(tmp_path / "b")
    doc1 = import_powerbi(root1, workspace_root=tmp_path / "a")
    doc2 = import_powerbi(root2, workspace_root=tmp_path / "b")
    assert doc1.to_json() == doc2.to_json()


def test_import_pbip_json_roundtrip(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    reconstructed = SourceAST.from_json(doc.to_json())
    assert reconstructed == doc


def test_import_pbixproj_preserves_model_and_report(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path)
    doc = import_powerbi(root)

    assert doc.root.origin_tag == "pbixproj"
    tables = [n for n in _walk(doc.root) if n.origin_tag == "table"]
    assert {table.name for table in tables} == {"Sales", "Customer"}
    total = next(
        n for n in _walk(doc.root) if n.origin_tag == "measure" and n.name == "TotalAmount"
    )
    assert total.attributes["expression"] == "SUM(Sales[Amount])"

    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert [page.name for page in pages] == ["Overview"]
    visual = next(n for n in _walk(doc.root) if n.kind is NodeKind.VISUAL)
    assert visual.attributes["visual_type"] == "clusteredBarChart"
    assert visual.raw_payload is not None
    assert "query" in visual.raw_payload
    assert "data_transforms" in visual.raw_payload


def test_import_pbixproj_reads_raw_tom_database(tmp_path: Path) -> None:
    root = _build_raw_pbixproj(tmp_path)
    doc = import_powerbi(root)

    semantic_model = next(n for n in _walk(doc.root) if n.origin_tag == "semantic_model")
    assert semantic_model.attributes["format"] == "tom"
    table = next(n for n in _walk(doc.root) if n.origin_tag == "table")
    assert table.name == "Sales"
    measure = next(n for n in _walk(doc.root) if n.origin_tag == "measure")
    assert measure.name == "TotalAmount"

    model = compile_powerbi_ast(doc)
    assert [entity.name for entity in model.entities] == ["Sales"]
    assert [metric.name for metric in model.metrics] == ["TotalAmount"]


def test_import_pbixproj_preserves_native_report_files(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path)
    extra = root / "Report" / "sections" / "Overview" / "filters.json"
    extra.write_text(json.dumps({"filter": "native"}), encoding="utf-8")

    doc = import_powerbi(root)
    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert pages[0].raw_payload is not None
    assert pages[0].raw_payload["filters"] == {"filter": "native"}


def test_import_pbixproj_current_relationships_tmdl_shape(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path, "ModernRelationships")
    (root / "Model" / "model.tmdl").write_text(
        "model SalesModel\n\tlineageTag: 11111111-1111-1111-1111-111111111111\n",
        encoding="utf-8",
    )
    (root / "Model" / "relationships.tmdl").write_text(
        "relationship 4f81913b-9717-434b-944d-0fe871897062\n"
        "\tcrossFilteringBehavior: bothDirections\n"
        "\tfromColumn: Sales.CustomerKey\n"
        "\ttoColumn: Customer.CustomerKey\n",
        encoding="utf-8",
    )

    doc = import_powerbi(root)
    relationships = [
        node
        for node in _walk(doc.root)
        if node.kind is NodeKind.RELATIONSHIP and node.origin_tag == "relationship"
    ]
    assert len(relationships) == 1
    assert relationships[0].name == "4f81913b-9717-434b-944d-0fe871897062"
    assert relationships[0].attributes["from_table"] == "Sales"
    assert relationships[0].attributes["from_columns"] == ["CustomerKey"]
    assert relationships[0].attributes["to_table"] == "Customer"
    assert relationships[0].attributes["to_columns"] == ["CustomerKey"]
    assert relationships[0].attributes["cross_filter"] == "bothDirections"

    model = compile_powerbi_ast(doc)
    assert len(model.relationships) == 1
    assert model.relationships[0].cross_filter == "both"


def test_compile_pbixproj_legacy_card_visual_preserves_measure_binding(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path, "LegacyCard")
    config_path = next((root / "Report" / "sections").rglob("config.json"))
    config_path.write_text(
        json.dumps(
            {
                "singleVisual": {
                    "visualType": "cardVisual",
                    "projections": {
                        "Data": [{"queryRef": "Sales.TotalAmount"}],
                    },
                }
            }
        ),
        encoding="utf-8",
    )

    result = compile_powerbi_render_plan(import_powerbi(root))
    visual = result.render_plan.body["visuals"][0]

    assert visual["kind"] == "card"
    assert visual["data_roles"] == {"value": "measure:TotalAmount"}
    assert result.presentation_ir.pages[0].visuals[0].intent.value == "kpi_card"
    assert not any("cardVisual" in note and "unsupported" in note for note in result.notes)


def test_pbixproj_legacy_card_roundtrips_to_native_pbir_card(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path, "LegacyCardRoundtrip")
    config_path = next((root / "Report" / "sections").rglob("config.json"))
    config_path.write_text(
        json.dumps(
            {
                "singleVisual": {
                    "visualType": "cardVisual",
                    "projections": {"Data": [{"queryRef": "Sales.TotalAmount"}]},
                }
            }
        ),
        encoding="utf-8",
    )
    compiled = compile_powerbi_render_plan(import_powerbi(root))
    datasets = {
        entity.name: Dataset.from_records(
            entity.name, [], columns=tuple(field.name for field in entity.fields)
        )
        for entity in compiled.semantic_model.entities
    }
    project = PBIPAdapter(
        datasets=datasets,
        origin="power_bi",
        presentation=compiled.presentation_ir,
        interaction=compiled.interaction_ir,
        display_name="Legacy Card Roundtrip",
    ).build_project(compiled.semantic_model)
    visual_file = next(
        artifact
        for artifact in project.files
        if artifact.relative_path.endswith("/visual.json")
    )
    visual = json.loads(visual_file.content)

    assert visual["visual"]["visualType"] == "card"
    projections = visual["visual"]["query"]["queryState"]["Values"]["projections"]
    assert len(projections) == 1
    assert projections[0]["field"]["Measure"]["Property"] == "TotalAmount"


def test_compile_pbixproj_reads_visual_container_geometry(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path)
    result = compile_powerbi_render_plan(import_powerbi(root))
    visual = result.render_plan.body["visuals"][0]

    assert visual["geometry"] == {
        "x": 10.0,
        "y": 20.0,
        "width": 500.0,
        "height": 300.0,
        "z_index": 0,
        "layout_mode": "tiled",
    }
    assert visual["data_roles"] == {"value": "measure:Amount"}
    source = result.render_plan.body["metadata"]["source"]
    assert result.presentation_ir.metadata["source"] == source
    assert result.interaction_ir.metadata["source"] == source


def test_import_pbip_preserves_tmdl_security_role_without_lowering_as_report_filter(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    roles = root / "Sales.SemanticModel" / "definition" / "roles"
    roles.mkdir(parents=True)
    (roles / "West Readers.tmdl").write_text(
        "role 'West Readers'\n"
        "\tmodelPermission: read\n"
        "\ttablePermission Sales = [Region] = \"West\"\n",
        encoding="utf-8",
    )

    doc = import_powerbi(root)
    security_roles = [node for node in _walk(doc.root) if node.origin_tag == "security_role"]
    assert len(security_roles) == 1
    role = security_roles[0]
    assert role.kind is NodeKind.FILTER
    assert role.name == "West Readers"
    assert role.attributes["model_permission"] == "read"
    assert role.attributes["table_permissions"] == [
        {"table": "Sales", "filter_expression": '[Region] = "West"'}
    ]
    assert role.attributes["requires_manual_review"] is True

    compiled = compile_powerbi_render_plan(doc)
    assert compiled.semantic_model.rls_intents == []
    assert compiled.interaction_ir.global_filters == ()
    assert any(
        "source security role 'West Readers' requires explicit RLS translation review" in note
        for note in compiled.notes
    )
    assert all('[Region] = "West"' not in note for note in compiled.notes)


def test_import_pbit_preserves_tom_security_role(tmp_path: Path) -> None:
    path = tmp_path / "Rls.pbit"
    schema = {
        "model": {
            "tables": [{"name": "Sales", "columns": [{"name": "Region", "dataType": "string"}]}],
            "roles": [
                {
                    "name": "West Readers",
                    "modelPermission": "read",
                    "tablePermissions": [
                        {"name": "Sales", "filterExpression": '[Region] = "West"'}
                    ],
                }
            ],
        }
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("DataModelSchema", json.dumps(schema))

    doc = import_powerbi(path)
    role = next(node for node in _walk(doc.root) if node.origin_tag == "security_role")
    assert role.name == "West Readers"
    assert role.attributes["table_permissions"] == [
        {"table": "Sales", "filter_expression": '[Region] = "West"'}
    ]
    assert role.attributes["requires_manual_review"] is True


def test_import_pbit_basic(tmp_path: Path) -> None:
    pbit = _build_pbit(tmp_path / "Sales.pbit")
    doc = import_powerbi(pbit)
    assert isinstance(doc, SourceAST)
    assert doc.origin_kind is OriginKind.POWER_BI
    assert doc.root.origin_tag == "pbit"
    assert doc.provenance is not None
    doc.validate()


def test_import_pbit_preserves_schema(tmp_path: Path) -> None:
    pbit = _build_pbit(tmp_path / "Sales.pbit")
    doc = import_powerbi(pbit)
    tables = [
        n for n in _walk(doc.root) if n.origin_tag == "table" and n.kind is NodeKind.DATASOURCE
    ]
    assert any(t.name == "Sales" for t in tables)
    sales = next(t for t in tables if t.name == "Sales")
    measures = [c for c in sales.children if c.origin_tag == "measure"]
    assert any(m.name == "TotalAmount" for m in measures)
    rels = [n for n in _walk(doc.root) if n.origin_tag == "relationship"]
    assert len(rels) == 1
    assert rels[0].attributes["cardinality"] == "many_to_one"


def test_import_pbit_preserves_layout(tmp_path: Path) -> None:
    pbit = _build_pbit(tmp_path / "Sales.pbit")
    doc = import_powerbi(pbit)
    pages = [n for n in _walk(doc.root) if n.kind is NodeKind.PAGE]
    assert len(pages) == 1
    assert pages[0].name == "Overview"
    visuals = [n for n in pages[0].children if n.kind is NodeKind.VISUAL]
    assert len(visuals) == 1


def test_import_pbit_json_roundtrip(tmp_path: Path) -> None:
    pbit = _build_pbit(tmp_path / "Sales.pbit")
    doc = import_powerbi(pbit)
    assert SourceAST.from_json(doc.to_json()) == doc


def test_import_pbix_rejected(tmp_path: Path) -> None:
    pbix = tmp_path / "demo.pbix"
    pbix.write_bytes(b"PK\x03\x04 fake")
    with pytest.raises(ValueError, match="PBIX"):
        import_powerbi(pbix)


def test_import_missing_file() -> None:
    with pytest.raises(FileNotFoundError):
        import_powerbi("does_not_exist.pbit")


def test_import_unsupported_extension(tmp_path: Path) -> None:
    other = tmp_path / "demo.csv"
    other.write_text("a,b\n1,2", encoding="utf-8")
    with pytest.raises(ValueError):
        import_powerbi(other)


def test_import_non_pbip_directory(tmp_path: Path) -> None:
    (tmp_path / "random.txt").write_text("x", encoding="utf-8")
    with pytest.raises(ValueError, match="PBIP"):
        import_powerbi(tmp_path)


def test_compile_pbip_to_semantic_model(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    doc = import_powerbi(root)
    model = compile_powerbi_ast(doc)
    assert isinstance(model, SemanticModel)
    assert model.schema_version == MODEL_SCHEMA_VERSION
    assert model.name == "Sales"
    entity_names = {e.name for e in model.entities}
    assert {"Sales", "Customer"} <= entity_names


def test_compile_preserves_fields_and_types(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model = compile_powerbi_ast(import_powerbi(root))
    sales = next(e for e in model.entities if e.name == "Sales")
    amount = next(f for f in sales.fields if f.name == "Amount")
    assert amount.data_type is DataType.DECIMAL
    customer = next(e for e in model.entities if e.name == "Customer")
    key = next(f for f in customer.fields if f.name == "CustomerKey")
    assert key.is_key is True
    assert key.data_type is DataType.INTEGER
    assert customer.grain is not None
    assert "CustomerKey" in customer.grain.fields


def test_compile_maps_simple_measure_expression(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model = compile_powerbi_ast(import_powerbi(root))
    total = next(m for m in model.metrics if m.name == "TotalAmount")
    assert total.expression.kind == "agg"
    assert total.expression.name == "sum"
    assert total.format_string == "#,##0.00"


@pytest.mark.parametrize(
    ("dax", "kind", "entity", "name", "expected_dax"),
    [
        ("SUM(Targets[Amount])", "field_ref", "Targets", "Amount", "SUM('Targets'[Amount])"),
        ("SUM(targets[amount])", "field_ref", "Targets", "Amount", "SUM('Targets'[Amount])"),
        (
            "SUM('Owner''s Targets'[Amount])", "field_ref", "Owner's Targets", "Amount",
            "SUM('Owner''s Targets'[Amount])",
        ),
        ("Sales[TotalAmount]", "measure_ref", "", "TotalAmount", "[TotalAmount]"),
        ("[totalamount]", "measure_ref", "", "TotalAmount", "[TotalAmount]"),
        (
            "SUM(Targets[TotalAmount])", "field_ref", "Targets", "TotalAmount",
            "SUM('Targets'[TotalAmount])",
        ),
    ],
)
def test_compile_resolves_dax_reference_identity(
    tmp_path: Path, dax: str, kind: str, entity: str, name: str, expected_dax: str
) -> None:
    root = _build_raw_pbixproj(tmp_path)
    model_path = root / "Model" / "database.json"
    schema = json.loads(model_path.read_text(encoding="utf-8"))
    schema["model"]["tables"].extend(
        {
            "name": table,
            "columns": [
                {"name": "Amount", "dataType": "double"},
                {"name": "TotalAmount", "dataType": "double"},
            ],
        }
        for table in ("Targets", "Owner's Targets")
    )
    schema["model"]["tables"][0]["measures"].append({"name": "Derived", "expression": dax})
    model_path.write_text(json.dumps(schema), encoding="utf-8")

    model = compile_powerbi_ast(import_powerbi(root))
    expression = next(metric.expression for metric in model.metrics if metric.name == "Derived")
    reference = expression.children[0] if expression.kind == "agg" else expression

    assert reference.kind == kind
    assert reference.entity == entity
    assert reference.name == name
    assert expression_to_dax(expression, default_entity="Sales") == (expected_dax, [])


@pytest.mark.parametrize("dax", [
    "SUM(Missing[Amount])", "SUM(Sales[Missing])", "SUM(Sales[TotalAmount])",
    "AVERAGE([TotalAmount])", "MIN([TotalAmount]+1)", "MAX(1)",
])
def test_compile_unresolved_qualified_dax_reference_stays_opaque(tmp_path: Path, dax: str) -> None:
    root = _build_pbip_project(tmp_path)
    table_path = root / "Sales.SemanticModel" / "definition" / "tables" / "Sales.tmdl"
    with table_path.open("a", encoding="utf-8") as stream:
        stream.write(f"\tmeasure MissingSource = {dax}\n")

    model, notes = _compile_with_notes(import_powerbi(root))
    expression = next(metric.expression for metric in model.metrics if metric.name == "MissingSource")

    assert expression.kind == "opaque"
    assert expression.value == dax
    assert any("MissingSource" in note and "opaque DAX" in note for note in notes)


def test_compile_preserves_complex_measure_raw_dax(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model, notes = _compile_with_notes(import_powerbi(root))
    complex_m = next(m for m in model.metrics if m.name == "ComplexMeasure")
    assert complex_m.expression.kind == "opaque"
    assert complex_m.expression.name == "dax"
    assert complex_m.expression.value == 'CALCULATE(SUM(Sales[Amount]), FILTER(Sales, Sales[Region] = "West"))'
    assert "CALCULATE" not in complex_m.description
    assert sum("ComplexMeasure" in n and "opaque DAX" in n for n in notes) == 1


def test_compile_infers_calculated_table_column_types_from_tmdl_evidence(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path, "CalculatedTypes")
    tables = root / "Model" / "tables"
    (tables / "CalcDirect.tmdl").write_text(
        "table CalcDirect\n"
        "\tcolumn AmountCopy\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: Sales[Amount]\n"
        "\tpartition MainPartition = calculated\n"
        "\t\tmode: import\n"
        "\t\tsource = VALUES('Sales'[Amount])\n",
        encoding="utf-8",
    )
    (tables / "CalcSelect.tmdl").write_text(
        "table CalcSelect\n"
        "\tcolumn RenamedAmount\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: [RenamedAmount]\n"
        "\tcolumn Label\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: [Label]\n"
        "\tpartition MainPartition = calculated\n"
        "\t\tmode: import\n"
        "\t\tsource = SELECTCOLUMNS('Sales', \"RenamedAmount\", 'Sales'[Amount], \"Label\", \"ok\")\n",
        encoding="utf-8",
    )
    (tables / "CalcSummary.tmdl").write_text(
        "table CalcSummary\n"
        "\tcolumn TotalAmount\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: [TotalAmount]\n"
        "\tpartition MainPartition = calculated\n"
        "\t\tmode: import\n"
        "\t\tsource = SUMMARIZE('Sales', \"TotalAmount\", SUM('Sales'[Amount]))\n",
        encoding="utf-8",
    )
    (tables / "CalcConstructor.tmdl").write_text(
        "table CalcConstructor\n"
        "\tcolumn ID\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: [ID]\n"
        "\tpartition MainPartition = calculated\n"
        "\t\tmode: import\n"
        "\t\tsource = SELECTCOLUMNS({1}, \"ID\", [Value])\n",
        encoding="utf-8",
    )
    (tables / "CalcUnknown.tmdl").write_text(
        "table CalcUnknown\n"
        "\tcolumn Mystery\n"
        "\t\tisNameInferred\n"
        "\t\tsourceColumn: [Mystery]\n"
        "\tpartition MainPartition = calculated\n"
        "\t\tmode: import\n"
        "\t\tsource = SELECTCOLUMNS('Sales', \"Mystery\", UNSUPPORTEDTYPE())\n",
        encoding="utf-8",
    )

    model = compile_powerbi_ast(import_powerbi(root))
    fields = {
        (entity.name, field.name): field.data_type
        for entity in model.entities
        for field in entity.fields
    }

    assert fields[("CalcDirect", "AmountCopy")] is DataType.DECIMAL
    assert fields[("CalcSelect", "RenamedAmount")] is DataType.DECIMAL
    assert fields[("CalcSelect", "Label")] is DataType.STRING
    assert fields[("CalcSummary", "TotalAmount")] is DataType.DECIMAL
    assert fields[("CalcConstructor", "ID")] is DataType.INTEGER
    assert fields[("CalcUnknown", "Mystery")] is DataType.UNKNOWN


def test_compile_maps_relationships(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model = compile_powerbi_ast(import_powerbi(root))
    assert len(model.relationships) == 1
    rel = model.relationships[0]
    assert rel.from_entity == "Customer"
    assert rel.to_entity == "Sales"
    assert rel.cardinality == "many_to_one"
    assert rel.cross_filter == "single"


@pytest.mark.parametrize("source_format", ["tmdl", "tom"])
@pytest.mark.parametrize("cardinality_shape", ["legacy", "endpoints"])
@pytest.mark.parametrize(
    ("cardinality", "expected"),
    [
        ("oneToOne", "one_to_one"),
        ("oneToMany", "one_to_many"),
        ("manyToOne", "many_to_one"),
        ("manyToMany", "many_to_many"),
    ],
)
def test_compile_preserves_relationship_cardinality_across_formats(
    tmp_path: Path, source_format: str, cardinality_shape: str, cardinality: str, expected: str
) -> None:
    properties = {"cardinality": cardinality}
    if cardinality_shape == "endpoints":
        from_end, to_end = expected.split("_to_")
        properties = {}
        if from_end != "many":
            properties["fromCardinality"] = from_end
        if to_end != "one":
            properties["toCardinality"] = to_end
    if source_format == "tmdl":
        root = _build_pbip_project(tmp_path)
        (root / "Sales.SemanticModel" / "definition" / "model.tmdl").write_text(
            _MODEL_TMDL.replace(
                "\t\tcardinality: manyToOne\n",
                "".join(f"\t\t{key}: {value}\n" for key, value in properties.items()),
            ),
            encoding="utf-8",
        )
    else:
        root = _build_raw_pbixproj(tmp_path)
        model_path = root / "Model" / "database.json"
        schema = json.loads(model_path.read_text(encoding="utf-8"))
        schema["model"]["tables"].append(
            {"name": "Targets", "columns": [{"name": "Amount", "dataType": "double"}]}
        )
        schema["model"]["relationships"] = [
            {
                "name": "Sales_Targets",
                "fromTable": "Sales",
                "fromColumn": "Amount",
                "toTable": "Targets",
                "toColumn": "Amount",
                **properties,
            }
        ]
        model_path.write_text(json.dumps(schema), encoding="utf-8")

    model = compile_powerbi_ast(import_powerbi(root))

    assert len(model.relationships) == 1
    assert model.relationships[0].cardinality == expected


@pytest.mark.parametrize(
    "property_text", ["cardinality: unsupported", "fromCardinality: none", "toCardinality: none"]
)
def test_compile_unknown_relationship_cardinality_is_not_assumed_many_to_one(
    tmp_path: Path, property_text: str
) -> None:
    root = _build_pbip_project(tmp_path)
    (root / "Sales.SemanticModel" / "definition" / "model.tmdl").write_text(
        _MODEL_TMDL.replace("cardinality: manyToOne", property_text), encoding="utf-8"
    )

    model, notes = _compile_with_notes(import_powerbi(root))

    assert model.relationships == []
    assert any("cardinality" in note and "skipped" in note for note in notes)


def test_compile_maps_parameter(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model = compile_powerbi_ast(import_powerbi(root))
    params = [p for p in model.parameters if p.name == "MinThreshold"]
    assert len(params) == 1


def test_compile_pbit_to_semantic_model(tmp_path: Path) -> None:
    pbit = _build_pbit(tmp_path / "Sales.pbit")
    model = compile_powerbi_ast(import_powerbi(pbit))
    assert {e.name for e in model.entities} == {"Sales", "Customer"}
    assert any(m.name == "TotalAmount" for m in model.metrics)
    assert len(model.relationships) == 1


def test_compile_rejects_wrong_origin(tmp_path: Path) -> None:
    fake = SourceAST(root=doc_root_unknown())
    with pytest.raises(ValueError, match="power_bi"):
        compile_powerbi_ast(fake)


def test_semantic_model_roundtrips_json(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    model = compile_powerbi_ast(import_powerbi(root))
    rebuilt = SemanticModel.from_json(model.to_json())
    assert rebuilt.to_json() == model.to_json()


def test_pbip_adapter_roundtrip_restores_parameter_without_inventing_metric(
    tmp_path: Path,
) -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Roundtrip",
        entities=[Entity(name="Sales", fields=[Field("Amount", DataType.DECIMAL)])],
        parameters=[
            Parameter(
                name="Threshold",
                data_type=DataType.DECIMAL,
                default_value=10,
                allowed_values=[10, 20],
                description="Neutral threshold",
            )
        ],
    )
    dataset = Dataset.from_records("Sales", [{"Amount": 10}], columns=("Amount",))
    project = PBIPAdapter(datasets={"Sales": dataset}).build_project(model)
    root = tmp_path / "Roundtrip"
    for artifact in project.files:
        target = root / artifact.relative_path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(artifact.content, encoding="utf-8")

    restored = compile_powerbi_ast(import_powerbi(root))

    assert {entity.name for entity in restored.entities} == {"Sales"}
    assert [parameter.name for parameter in restored.parameters] == ["Threshold"]
    assert restored.parameters[0].data_type is DataType.DECIMAL
    assert restored.parameters[0].default_value == 10
    assert restored.parameters[0].allowed_values == [10, 20]
    assert restored.metrics == []


def _pbir_in_filter(display_name: str, field: str, *values: str) -> dict:
    return {
        "name": f"Filter_{display_name.replace(' ', '_')}",
        "displayName": display_name,
        "field": {
            "Column": {
                "Expression": {"SourceRef": {"Entity": "Customer"}},
                "Property": field,
            }
        },
        "type": "Categorical",
        "filter": {
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
            "Where": [
                {
                    "Condition": {
                        "In": {
                            "Expressions": [
                                {
                                    "Column": {
                                        "Expression": {"SourceRef": {"Source": "f"}},
                                        "Property": field,
                                    }
                                }
                            ],
                            "Values": [
                                [{"Literal": {"Value": "'" + value.replace("'", "''") + "'"}}]
                                for value in values
                            ],
                        }
                    }
                }
            ],
        },
        "howCreated": "User",
    }


def _pbip_page(root: Path) -> tuple[Path, str]:
    page_id = "00000000-0000-0000-0000-000000000001"
    return root / "Sales.Report" / "definition" / "pages" / page_id, page_id


def test_current_pbir_page_filterconfig_lowers_to_page_interaction(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    page_dir, _page_id = _pbip_page(root)
    page_json = json.loads((page_dir / "page.json").read_text(encoding="utf-8"))
    page_json.pop("filters", None)
    page_json["filterConfig"] = {
        "filters": [_pbir_in_filter("Region filter", "Region", "West", "East")]
    }
    (page_dir / "page.json").write_text(json.dumps(page_json), encoding="utf-8")

    ast_doc = import_powerbi(root)
    page_node = next(node for node in _walk(ast_doc.root) if node.kind is NodeKind.PAGE)
    filter_nodes = [child for child in page_node.children if child.kind is NodeKind.FILTER]
    assert [node.name for node in filter_nodes] == ["Region filter"]

    result = compile_powerbi_render_plan(ast_doc)
    condition = result.interaction_ir.pages[0].filters[0]
    assert condition.target_field == "Customer.Region"
    assert condition.operator.value == "in"
    assert condition.values == ("West", "East")
    assert condition.scope.value == "page"


def test_current_pbir_report_filterconfig_lowers_to_global_filter(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    report_json_path = root / "Sales.Report" / "definition" / "report.json"
    report_json = json.loads(report_json_path.read_text(encoding="utf-8"))
    report_json["filterConfig"] = {
        "filters": [_pbir_in_filter("Global region", "Region", "North")]
    }
    report_json_path.write_text(json.dumps(report_json), encoding="utf-8")

    result = compile_powerbi_render_plan(import_powerbi(root))
    assert len(result.interaction_ir.global_filters) == 1
    condition = result.interaction_ir.global_filters[0]
    assert condition.name == "Global region"
    assert condition.target_field == "Customer.Region"
    assert condition.operator.value == "in"
    assert condition.values == ("North",)
    assert condition.scope.value == "workbook"


def test_current_pbir_visual_interactions_override_slicer_default_and_restore_selection(
    tmp_path: Path,
) -> None:
    root = _build_pbip_project(tmp_path)
    page_dir, page_id = _pbip_page(root)
    visuals_dir = page_dir / "visuals"
    slicer_id = "00000000-0000-0000-0000-000000000010"
    bar1_id = "00000000-0000-0000-0000-000000000011"
    bar2_id = "00000000-0000-0000-0000-000000000012"

    slicer_json_path = visuals_dir / slicer_id / "visual.json"
    slicer_json = {
        "visual": {"visualType": "slicer"},
        "filterConfig": {
            "filters": [_pbir_in_filter("Region selection", "Region", "West")]
        },
    }
    slicer_json_path.write_text(json.dumps(slicer_json), encoding="utf-8")
    for visual_id in (bar1_id, bar2_id):
        visual_dir = visuals_dir / visual_id
        visual_dir.mkdir(parents=True, exist_ok=True)
        (visual_dir / "visual.json").write_text(
            json.dumps({"visual": {"visualType": "clusteredBarChart"}}),
            encoding="utf-8",
        )

    page_json_path = page_dir / "page.json"
    page_json = json.loads(page_json_path.read_text(encoding="utf-8"))
    page_json["visualInteractions"] = [
        {"source": slicer_id, "target": bar1_id, "type": "DataFilter"},
        {"source": slicer_id, "target": bar2_id, "type": "NoFilter"},
        {"source": bar1_id, "target": bar2_id, "type": "HighlightFilter"},
    ]
    page_json_path.write_text(json.dumps(page_json), encoding="utf-8")

    result = compile_powerbi_render_plan(import_powerbi(root))
    page = result.interaction_ir.pages[0]
    prefix = f"{page_id}::"
    rules = {
        (rule.source_visual_id, rule.target_visual_ids[0]): rule.behavior.value
        for rule in page.cross_filters
    }
    assert rules[(prefix + slicer_id, prefix + bar1_id)] == "filter"
    assert rules[(prefix + slicer_id, prefix + bar2_id)] == "none"
    assert rules[(prefix + bar1_id, prefix + bar2_id)] == "highlight"

    selection = next(condition for condition in page.filters if condition.is_interactive_slicer)
    assert selection.filter_id == prefix + slicer_id
    assert selection.target_field == "Customer.Region"
    assert selection.values == ("West",)
    assert selection.target_visual_ids == (prefix + bar1_id,)

    render_edges = {
        (edge["source"], edge["target"], edge["kind"])
        for edge in result.render_plan.body["interactions"]
    }
    assert (prefix + slicer_id, prefix + bar1_id, "filter") in render_edges
    assert (prefix + bar1_id, prefix + bar2_id, "highlight") in render_edges
    assert (prefix + slicer_id, prefix + bar2_id, "filter") not in render_edges


def test_inclusive_pbir_comparison_is_preserved_raw_not_degraded_to_greater_than(
    tmp_path: Path,
) -> None:
    root = _build_pbip_project(tmp_path)
    page_dir, _page_id = _pbip_page(root)
    page_json_path = page_dir / "page.json"
    page_json = json.loads(page_json_path.read_text(encoding="utf-8"))
    page_json.pop("filters", None)
    page_json["filterConfig"] = {
        "filters": [
            {
                "name": "FilterInclusive",
                "displayName": "Inclusive threshold",
                "field": {
                    "Column": {
                        "Expression": {"SourceRef": {"Entity": "Sales"}},
                        "Property": "Amount",
                    }
                },
                "type": "Advanced",
                "filter": {
                    "Version": 2,
                    "From": [{"Name": "f", "Entity": "Sales", "Type": 0}],
                    "Where": [
                        {
                            "Condition": {
                                "Comparison": {
                                    "ComparisonKind": 2,
                                    "Left": {
                                        "Column": {
                                            "Expression": {"SourceRef": {"Source": "f"}},
                                            "Property": "Amount",
                                        }
                                    },
                                    "Right": {"Literal": {"Value": "100D"}},
                                }
                            }
                        }
                    ],
                },
            }
        ]
    }
    page_json_path.write_text(json.dumps(page_json), encoding="utf-8")

    result = compile_powerbi_render_plan(import_powerbi(root))
    assert result.interaction_ir.pages[0].filters == ()
    assert any(
        "Inclusive threshold" in note and "no exact InteractionIR operator" in note
        for note in result.notes
    )
    assert result.interaction_ir.metadata["raw_filters_preserved"] >= 1

_IMPORTER_DIR = Path(__file__).resolve().parent.parent.parent / "core" / "importers" / "powerbi"

_FORBIDDEN_FRAGMENTS = {
    "core.compilers",
    "core.pbir",
    "core.pbip_manager",
    "core.pbip_visual_injector",
    "core.tom_engine",
    "core.tmdl_generator",
    "core.tmdl_manager",
    "core.report_json_generator",
    "core.dax_converter",
    "core.visual_creator",
    "core.tableau_parser",
    "core.calculation_extractor",
}


@pytest.mark.parametrize("module_name", ["__init__", "importer", "ir_compiler", "tmdl_reader"])
def test_no_destination_runtime_imports(module_name: str) -> None:
    module_path = _IMPORTER_DIR / f"{module_name}.py"
    tree = ast.parse(module_path.read_text(encoding="utf-8"), filename=str(module_path))
    imported: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imported.extend(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module:
            imported.append(node.module)
    for mod in imported:
        for forbidden in _FORBIDDEN_FRAGMENTS:
            assert not mod.startswith(forbidden), (
                f"Forbidden import {forbidden!r} found in {module_name}.py: {mod}"
            )


def _walk(node):
    yield node
    for child in node.children:
        yield from _walk(child)


def _compile_with_notes(doc: SourceAST):
    from core.importers.powerbi.ir_compiler import PowerBIAstCompiler

    return PowerBIAstCompiler().compile_with_notes(doc)


def doc_root_unknown():
    from core.contracts.provenance import OriginKind
    from core.contracts.source_ast import NodeKind, SourceNode, stable_node_id

    return SourceNode(
        node_id=stable_node_id(OriginKind.UNKNOWN, "fake"),
        kind=NodeKind.DOCUMENT,
    )


def test_pbixproj_unknown_scalar_json_file_preserves_source_ast_payload_contract(tmp_path: Path) -> None:
    root = _build_pbixproj(tmp_path)
    (root / "Version.txt").write_text("1.28", encoding="utf-8")

    doc = import_powerbi(root)
    nodes = list(_walk(doc.root))
    version = next(node for node in nodes if node.name == "Version.txt")

    assert version.raw_payload == {"value": 1.28}
    assert version.to_dict()["raw_payload"] == {"value": 1.28}
