import hashlib
import json
import os
from decimal import Decimal
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.errors import OpaqueDAXExecutionUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.pbip.tmdl import _column_block
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from core.importers.powerbi import import_powerbi
from tests.importers.test_powerbi_group_ref import _project


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_imported_opaque_fields_preserve_identity_and_block_only_dependencies(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, engine: str
) -> None:
    if engine == "rust" and not os.environ.get("DATAVIZ_POWERBI_RUST_IMPORTER_PATH"):
        pytest.skip("A real prebuilt Rust importer is required")
    monkeypatch.setenv("DATAVIZ_POWERBI_IMPORT_ENGINE", engine)
    formula = "IF(Sales[Amount] > 0, 1, 0)"
    source, _ = _project(
        tmp_path / "opaque",
        segment=f"\tcolumn Segment = {formula}\n\t\tdataType: int64\n\t\tsummarizeBy: none\n",
    )
    table = source / "Retail.SemanticModel/definition/tables/Sales.tmdl"
    with table.open("a", encoding="utf-8") as output:
        output.write("\tcolumn Derived = [Segment]\n\t\tdataType: int64\n\t\tsummarizeBy: none\n")
        output.write("\tmeasure Unavailable = SUM(Sales[Derived])\n")
    for name, kind in [("Derived", "Column"), ("Unavailable", "Measure"), ("Total", "Measure")]:
        destination = source / f"Retail.Report/definition/pages/overview/visuals/{name}"
        destination.mkdir()
        field = {kind: {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": name}}
        (destination / "visual.json").write_text(
            json.dumps(
                {
                    "name": name,
                    "visual": {
                        "visualType": "card",
                        "query": {"queryState": {"Values": {"projections": [{"field": field}]}}},
                    },
                }
            ),
            encoding="utf-8",
        )
    before = {
        path: hashlib.sha256(path.read_bytes()).hexdigest()
        for path in source.rglob("*")
        if path.is_file()
    }
    ast = import_powerbi(source)
    original_ast = ast.to_dict()
    result = compile_powerbi_render_plan(ast)
    model = SemanticModel.from_dict(result.semantic_model.to_dict())
    assert model.to_dict() == result.semantic_model.to_dict()
    fields = {field.name: field for field in model.entities[0].fields}
    assert fields["Segment"].expression == Expression(
        kind="opaque", name="dax", value=formula, data_type=fields["Segment"].data_type
    )
    derived = fields["Derived"].expression
    assert derived is not None and derived.kind == "field_ref"
    lines, _ = _column_block(fields["Segment"], "Sales")
    assert lines[0] == f"\tcolumn 'Segment' = {formula}"
    dataset = Dataset.from_records(
        "Sales",
        [
            {"Category": "A", "Amount": Decimal(7), "Segment": 100, "Derived": 200},
            {"Category": None, "Amount": Decimal(13), "Segment": 300, "Derived": 400},
        ],
    )
    executor = QueryExecutor(model)
    for name in ("Segment", "Derived"):
        request = QuerySpec(
            "Sales", select=[SelectItem(Expression(kind="field_ref", entity="Sales", name=name))]
        )
        with pytest.raises(OpaqueDAXExecutionUnavailableError):
            executor.execute(request, dataset)
    durable = DataVIZRenderPlanCompiler(origin="power_bi").compile(
        model, result.presentation_ir, result.interaction_ir
    )
    for body in (result.render_plan.body, durable.body):
        visuals = RenderPlan.from_dict(body).visuals
        assert len(visuals) == 4
        available = [visual for visual in visuals if visual.query is not None]
        assert len(available) == 1
        query = available[0].query
        assert query is not None
        assert executor.execute(query, dataset).rows[0]["Total"] == Decimal(20)
    assert ast.to_dict() == original_ast
    assert {path: hashlib.sha256(path.read_bytes()).hexdigest() for path in before} == before
