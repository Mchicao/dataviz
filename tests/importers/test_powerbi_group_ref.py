import copy
import json
from dataclasses import replace
from decimal import Decimal
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.powerbi import compiler as powerbi_compiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import DataType, Expression
from core.contracts.source_ast import NodeKind, SourceAST
from core.importers.powerbi import import_powerbi
from core.importers.powerbi.dax_engine import DaxEngineError

REPRESENTABLE = 'SWITCH(TRUE(), ISBLANK(Sales[Category]), "Missing", "Present")'
UNSUPPORTED = 'SWITCH(TRUE(), Sales[Category] = "A", "Core", "Other")'
RECORDS = [("A", "1"), (None, "2"), ("B", "4"), (None, "8"), ("C", "16")]
EXPECTED = [("Missing", Decimal("10")), ("Present", Decimal("21"))]


def _group(entity: str = "Sales", target: str = "Segment", grouped=("Category",)) -> dict:
    return {
        "GroupRef": {
            "Expression": {"SourceRef": {"Entity": entity}},
            "Property": target,
            "GroupedColumns": [
                {"Column": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}}
                for name in grouped
            ],
        }
    }


def _total() -> dict:
    return {"Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"}}


def _segment_column(formula: str) -> str:
    return f"\tcolumn Segment = {formula}\n\t\tdataType: string\n\t\tsummarizeBy: none\n"


def _project(
    root: Path,
    *,
    field: dict | None = None,
    segment: str | None = None,
    extra_tables: dict[str, str] | None = None,
    model: str | None = None,
) -> tuple[Path, dict]:
    root.mkdir(parents=True)
    (root / "Retail.pbip").write_text('{"version":"1.0"}', encoding="utf-8")
    definition = root / "Retail.SemanticModel" / "definition"
    tables = definition / "tables"
    tables.mkdir(parents=True)
    (tables / "Sales.tmdl").write_text(
        "table Sales\n"
        "\tcolumn Category\n\t\tdataType: string\n"
        "\tcolumn Amount\n\t\tdataType: decimal\n"
        + (segment if segment is not None else _segment_column(REPRESENTABLE))
        + "\tmeasure Total = SUM(Sales[Amount])\n",
        encoding="utf-8",
    )
    for name, text in (extra_tables or {}).items():
        (tables / f"{name}.tmdl").write_text(text, encoding="utf-8")
    if model is not None:
        (definition / "model.tmdl").write_text(model, encoding="utf-8")
    group = field or _group()
    payload = {
        "name": "grouped",
        "visual": {
            "visualType": "clusteredColumnChart",
            "query": {
                "queryState": {
                    "Category": {
                        "projections": [
                            {
                                "field": group,
                                "queryRef": "Sales.Segment",
                                "nativeQueryRef": "Segment",
                            }
                        ]
                    },
                    "Y": {
                        "projections": [
                            {
                                "field": _total(),
                                "queryRef": "Sales.Total",
                                "nativeQueryRef": "Total",
                            }
                        ]
                    },
                },
                "sortDefinition": {"sort": [{"field": group, "direction": "Ascending"}]},
            },
        },
    }
    visual = root / "Retail.Report" / "definition" / "pages" / "overview" / "visuals" / "grouped"
    visual.mkdir(parents=True)
    (visual / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    return root, payload


def _visual(doc):
    pending = [doc.root]
    while pending:
        node = pending.pop()
        if node.kind is NodeKind.VISUAL:
            return node
        pending.extend(node.children)
    raise AssertionError("visual missing")


def _dataset() -> Dataset:
    return Dataset.from_records(
        "Sales", [{"Category": category, "Amount": Decimal(amount)} for category, amount in RECORDS]
    )


@pytest.fixture(scope="module")
def grouped_project(tmp_path_factory: pytest.TempPathFactory) -> tuple[SourceAST, dict]:
    source, payload = _project(tmp_path_factory.mktemp("grouped") / "retail")
    return import_powerbi(source), payload


def test_group_ref_import_preserves_payload_and_synthesizes_grouping_identity(
    grouped_project: tuple[SourceAST, dict],
) -> None:
    doc, payload = grouped_project
    node = _visual(doc)
    assert node.raw_payload is not None
    assert node.raw_payload["visual"] == payload["visual"]
    assert node.raw_payload["config"] == {
        "singleVisual": {
            "visualType": "clusteredColumnChart",
            "projections": {
                "Category": [{"queryRef": "'Sales'[Segment]"}],
                "Y": [{"queryRef": "'Sales'[Total]"}],
            },
        }
    }


def test_group_ref_canonical_three_ir_route_returns_independent_grouped_totals(
    grouped_project: tuple[SourceAST, dict],
) -> None:
    doc, _payload = grouped_project
    result = compile_powerbi_render_plan(doc)
    model = result.semantic_model
    segment = next(f for e in model.entities for f in e.fields if f.name == "Segment")
    assert segment.expression is not None
    bindings = result.presentation_ir.pages[0].visuals[0].bindings
    assert [(b.field_name, b.sort_order) for b in bindings] == [("Segment", "asc"), ("Total", None)]
    canonical = DataVIZRenderPlanCompiler(origin="power_bi").compile(
        model, result.presentation_ir, result.interaction_ir
    )
    executor = QueryExecutor(model)
    for body in (canonical.body, result.render_plan.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None
        rows = executor.execute(query, _dataset()).rows
        assert [(row["Segment"], row["Total"]) for row in rows] == EXPECTED


def _mutated(path: list, value) -> dict:
    group = _group()
    target = group["GroupRef"]
    for key in path[:-1]:
        target = target[key]
    if value is KeyError:
        del target[path[-1]]
    else:
        target[path[-1]] = value
    return group


SHAPES = {
    "missing_grouped": _mutated(["GroupedColumns"], KeyError),
    "extra_key": _mutated(["Hierarchy"], "Segment"),
    "empty_grouped": _mutated(["GroupedColumns"], []),
    "object_grouped": _mutated(["GroupedColumns"], {}),
    "transform_source": _mutated(["Expression"], {"TransformTableRef": {"Source": "t"}}),
    "variation_source": _mutated(["Expression"], {"PropertyVariationSource": {}}),
    "alias_source": _mutated(["Expression"], {"SourceRef": {"Source": "s"}}),
    "extended_source": _mutated(["Expression", "SourceRef", "Schema"], "extension"),
    "empty_target": _mutated(["Property"], ""),
    "numeric_target": _mutated(["Property"], 5),
    "measure_dependency": _mutated(["GroupedColumns", 0], _total()),
    "extra_dependency_key": _mutated(["GroupedColumns", 0, "Aggregation"], {}),
    "foreign_dependency": _mutated(
        ["GroupedColumns", 0, "Column", "Expression", "SourceRef", "Entity"], "Other"
    ),
    "self_dependency": _group(grouped=("Segment",)),
    "duplicate_dependency": _group(grouped=("Category", "Category")),
    "empty_dependency": _group(grouped=("",)),
}


@pytest.mark.parametrize("name", sorted(SHAPES))
def test_group_ref_malformed_shapes_fail_closed(tmp_path: Path, name: str) -> None:
    source, _payload = _project(tmp_path / name, field=copy.deepcopy(SHAPES[name]))
    with pytest.raises(ValueError, match="Unsupported PBIR projection"):
        import_powerbi(source)


IDENTITIES = {
    "missing_target": {"field": _group(target="Missing")},
    "physical_target": {"field": _group(target="Category", grouped=("Amount",))},
    "foreign_owner": {
        "field": _group(entity="Other"),
        "extra_tables": {"Other": "table Other\n\tcolumn Category\n\t\tdataType: string\n"},
    },
    "measure_shadow": {
        "extra_tables": {"Other": "table Other\n\tmeasure Segment = SUM(Sales[Amount])\n"}
    },
    "parameter_shadow": {"model": 'model Retail\n\texpression Segment = "x"\n'},
    "missing_dependency": {"field": _group(grouped=("Missing",))},
    "summarized_namesake_dependency": {
        "extra_tables": {
            "Other": "table Other\n\tcolumn Category\n\t\tdataType: decimal\n\t\tsummarizeBy: sum\n"
        }
    },
    "summarized_target": {
        "segment": f"\tcolumn Segment = {REPRESENTABLE}\n\t\tdataType: string\n\t\tsummarizeBy: count\n"
    },
}


@pytest.mark.parametrize("name", sorted(IDENTITIES))
def test_group_ref_undeclared_or_shadowed_identities_fail_closed(tmp_path: Path, name: str) -> None:
    source, _payload = _project(tmp_path / name, **IDENTITIES[name])
    with pytest.raises(ValueError, match="Unsupported PBIR projection"):
        import_powerbi(source)


NAMESAKES = {
    "physical": "\tcolumn Segment\n\t\tdataType: string\n\t\tsummarizeBy: none\n",
    "calculated": _segment_column(REPRESENTABLE.replace("Sales[", "Other[")),
}


@pytest.mark.parametrize("segment", sorted(NAMESAKES))
def test_group_ref_resolves_owner_scoped_identity_beside_namesake_columns(
    tmp_path: Path, segment: str
) -> None:
    namesakes = "table Other\n\tcolumn Category\n\t\tdataType: string\n" + NAMESAKES[segment]
    source, _payload = _project(tmp_path / "retail", extra_tables={"Other": namesakes})
    result = compile_powerbi_render_plan(import_powerbi(source))
    bindings = result.presentation_ir.pages[0].visuals[0].bindings
    assert [(b.field_name, b.sort_order) for b in bindings] == [
        ("Sales.Segment", "asc"),
        ("Total", None),
    ]
    query = RenderPlan.from_dict(result.render_plan.body).visuals[0].query
    assert query is not None
    rows = QueryExecutor(result.semantic_model).execute(query, _dataset()).rows
    assert [(row["Sales.Segment"], row["Total"]) for row in rows] == EXPECTED


REALISTIC = (
    "\tcolumn Segment =\n"
    "\t\t\tSWITCH(\n"
    "\t\t\t\tTRUE(),\n"
    "\t\t\t\tISBLANK('Sales'[Category]), \"Missing\",\n"
    '\t\t\t\t"Present"\n'
    "\t\t\t)\n"
    "\t\tlineageTag: 00000000-0000-0000-0000-000000000001\n"
    "\t\tsummarizeBy: none\n"
    "\n"
    "\t\textendedProperty GroupingMetadata =\n"
    "\t\t\t\t{\n"
    '\t\t\t\t  "version": 0,\n'
    '\t\t\t\t  "groupedColumns": [\n'
    '\t\t\t\t    {"Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Category"}}\n'
    "\t\t\t\t  ]\n"
    "\t\t\t\t}\n"
    "\n"
    "\t\tannotation SummarizationSetBy = Automatic\n"
    "\n"
)


def test_group_ref_without_executable_grouping_expression_stays_unavailable(
    tmp_path: Path,
) -> None:
    source, _payload = _project(tmp_path / "retail", segment=_segment_column(UNSUPPORTED))
    doc = import_powerbi(source)
    visual_node = _visual(doc)
    assert visual_node.raw_payload is not None
    assert visual_node.raw_payload["config"]["singleVisual"]["projections"]["Category"] == [
        {"queryRef": "'Sales'[Segment]"}
    ]
    try:
        result = compile_powerbi_render_plan(doc)
    except DaxEngineError:
        return
    visual = result.render_plan.body["visuals"][0]
    assert visual["data_roles"] == {}
    assert visual["query"] is None


def test_group_ref_multiline_formula_remains_executable_with_grouping_metadata(
    tmp_path: Path,
) -> None:
    source, _payload = _project(tmp_path / "retail", segment=REALISTIC)
    result = compile_powerbi_render_plan(import_powerbi(source))
    query = RenderPlan.from_dict(result.render_plan.body).visuals[0].query
    assert query is not None
    rows = QueryExecutor(result.semantic_model).execute(query, _dataset()).rows
    assert [(row["Segment"], row["Total"]) for row in rows] == EXPECTED


OPAQUE = Expression(kind="opaque", name="dax", value="x", data_type=DataType.VARIANT)


@pytest.mark.parametrize(
    "replacement",
    [
        None,
        OPAQUE,
        Expression(
            kind="conditional",
            children=(Expression(kind="literal", value=True), OPAQUE, Expression(kind="literal")),
        ),
    ],
    ids=["dropped", "opaque", "nested_opaque"],
)
def test_unexecutable_grouping_expression_is_not_bound_as_a_physical_column(
    grouped_project: tuple[SourceAST, dict],
    monkeypatch: pytest.MonkeyPatch,
    replacement: Expression | None,
) -> None:
    doc, _payload = grouped_project
    original = powerbi_compiler.PowerBIAstCompiler.compile_with_notes

    def dropped(self, ast):
        model, notes = original(self, ast)
        for entity in model.entities:
            for index, field in enumerate(entity.fields):
                if field.name == "Segment":
                    entity.fields[index] = replace(field, expression=replacement)
        return model, notes

    monkeypatch.setattr(powerbi_compiler.PowerBIAstCompiler, "compile_with_notes", dropped)
    result = compile_powerbi_render_plan(doc)
    visual = result.render_plan.body["visuals"][0]
    assert visual["data_roles"] == {}
    assert visual["query"] is None
    assert result.presentation_ir.pages[0].visuals[0].bindings == ()
    assert any("GroupRef target has no executable grouping expression" in n for n in result.notes)
