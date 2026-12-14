
import json
from pathlib import Path

import pytest

from core.compilers.powerbi import compile_powerbi_render_plan
from core.contracts.source_ast import NodeKind
from core.importers.powerbi import import_powerbi


def _walk(node):
    yield node
    for child in node.children:
        yield from _walk(child)


def _project(root: Path, *, field: dict | None = None) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    (root / "Retail.pbip").write_text('{"version":"1.0"}', encoding="utf-8")
    tables = root / "Retail.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "Orders.tmdl").write_text(
        "table 'Owner''s Orders'\n"
        "\tcolumn OrderId\n\t\tdataType: int64\n\t\tisKey\n"
        "\tcolumn Region\n\t\tdataType: string\n"
        "\tcolumn Amount\n\t\tdataType: double\n\t\tisHidden\n"
        "\tcolumn OrderedAt\n\t\tdataType: dateTime\n"
        "\tmeasure 'Net = Revenue' = SUM('Owner''s Orders'[Amount])\n",
        encoding="utf-8",
    )
    visual = root / "Retail.Report" / "definition" / "pages" / "overview" / "visuals" / "revenue"
    visual.mkdir(parents=True)
    projection = {
        "field": field
        or {
            "Measure": {
                "Expression": {"SourceRef": {"Entity": "Owner's Orders"}},
                "Property": "Net = Revenue",
            }
        },
        "queryRef": "presentation.alias",
        "nativeQueryRef": "Net = Revenue",
    }
    (visual / "visual.json").write_text(
        json.dumps(
            {
                "name": "revenue",
                "visual": {
                    "visualType": "card",
                    "query": {
                        "queryState": {
                            "Values": {"projections": [projection]},
                        }
                    },
                },
            }
        ),
        encoding="utf-8",
    )
    return root


def test_native_pbir_projection_compiles_using_physical_expression(tmp_path: Path) -> None:
    source = _project(tmp_path / "retail")
    doc = import_powerbi(source)
    result = compile_powerbi_render_plan(doc)
    visual = result.render_plan.body["visuals"][0]
    assert visual["data_roles"] == {"value": "measure:Net = Revenue"}
    assert visual["query"]["select"][0]["expression"]["name"] == "Net = Revenue"
    node = next(node for node in _walk(doc.root) if node.kind is NodeKind.VISUAL)
    assert node.raw_payload is not None
    assert (
        node.raw_payload["visual"]["query"]["queryState"]["Values"]["projections"][0]["queryRef"]
        == "presentation.alias"
    )


@pytest.mark.parametrize("kind", ["\t\tkind: parameter\n", ""])
def test_column_cannot_be_flattened_to_same_named_model_expression(tmp_path: Path, kind: str) -> None:
    source = _project(tmp_path / "collision", field={"Column": {
        "Expression": {"SourceRef": {"Entity": "Owner's Orders"}}, "Property": "Region",
    }})
    (source / "Retail.SemanticModel" / "definition" / "model.tmdl").write_text(
        'model Retail\n\texpression Region = "West"\n' + kind, encoding="utf-8",
    )
    with pytest.raises(ValueError, match="ambiguous or implicit measure column"):
        import_powerbi(source)


def test_tmdl_canonical_flags_identifiers_and_datetime(tmp_path: Path) -> None:
    doc = import_powerbi(_project(tmp_path / "retail"))
    model = compile_powerbi_render_plan(doc).semantic_model
    entity = model.entities[0]
    assert entity.name == "Owner's Orders"
    assert entity.grain is not None
    assert entity.grain.fields == ["OrderId"]
    assert next(field for field in entity.fields if field.name == "Amount").hidden
    metric = next(metric for metric in model.metrics if metric.name == "Net = Revenue")
    assert metric.expression.kind == "agg"
    ordered_at = next(node for node in _walk(doc.root) if node.name == "OrderedAt")
    assert ordered_at.attributes["data_type_hint"] == "datetime"


def test_native_pbir_unsupported_expression_fails_closed(tmp_path: Path) -> None:
    root = _project(
        tmp_path / "retail",
        field={
            "Aggregation": {
                "Expression": {"Column": {"Property": "Amount"}},
                "Function": 1,
            }
        },
    )
    with pytest.raises(ValueError, match="Unsupported PBIR projection"):
        import_powerbi(root)


@pytest.mark.parametrize("entity", ["Owner's Orders", "Missing"])
def test_native_pbir_qualified_duplicate_or_missing_column_identity(
    tmp_path: Path,
    entity: str,
) -> None:
    root = _project(
        tmp_path / "retail",
        field={
            "Column": {
                "Expression": {"SourceRef": {"Entity": entity}},
                "Property": "Region",
            }
        },
    )
    tables = root / "Retail.SemanticModel/definition/tables"
    if entity != "Missing":
        (tables / "Targets.tmdl").write_text(
            "table Targets\n\tcolumn Region\n\t\tdataType: string\n",
            encoding="utf-8",
        )
    if entity == "Missing":
        with pytest.raises(ValueError, match="Unsupported PBIR projection"):
            import_powerbi(root)
    else:
        result = compile_powerbi_render_plan(import_powerbi(root))
        binding = result.presentation_ir.pages[0].visuals[0].bindings[0]
        assert binding.field_name == "Owner's Orders.Region"
        query = result.render_plan.body["visuals"][0]["query"]
        assert query["from_datasource"] == entity
        expression = query["select"][0]["expression"]
        assert (expression["entity"], expression["name"]) == (entity, "Region")


def test_native_pbir_column_does_not_silently_become_an_implicit_measure(tmp_path: Path) -> None:
    root = _project(
        tmp_path / "retail",
        field={
            "Column": {
                "Expression": {"SourceRef": {"Entity": "Owner's Orders"}},
                "Property": "Amount",
            }
        },
    )
    table = root / "Retail.SemanticModel/definition/tables/Orders.tmdl"
    with table.open("a", encoding="utf-8") as stream:
        stream.write("\tcolumn Quantity\n\t\tdataType: int64\n\t\tsummarizeBy: sum\n")
    visual = next(root.rglob("visual.json"))
    payload = json.loads(visual.read_text(encoding="utf-8"))
    payload["visual"]["query"]["queryState"]["Values"]["projections"][0]["field"]["Column"][
        "Property"
    ] = "Quantity"
    visual.write_text(json.dumps(payload), encoding="utf-8")
    with pytest.raises(ValueError, match="implicit measure"):
        import_powerbi(root)
