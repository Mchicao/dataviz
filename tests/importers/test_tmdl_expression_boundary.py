from __future__ import annotations

import hashlib
import json
import os
from decimal import Decimal
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.errors import OpaqueDAXExecutionUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import Expression
from core.importers.powerbi import compile_powerbi_ast
from core.importers.powerbi.importer import PowerBIImporter
from core.importers.powerbi.rust_engine import canonical_json, import_with_rust
from core.importers.powerbi.tmdl_reader import parse_tmdl
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
DAX_BINARY = (
    Path(os.environ["DATAVIZ_POWERBI_DAX_TEST_BINARY"])
    if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY")
    else workspace_binary("dataviz-dax-lowering")
)
FORMULA = 'SWITCH(TRUE(), ISBLANK(Facts[Category]), "Missing", "Present")'
DEPENDENCY = {"Column": {"Expression": {"SourceRef": {"Entity": "Facts"}}, "Property": "Category"}}
GROUPING = json.dumps({"version": 0, "groupedColumns": [DEPENDENCY]})
METADATA = (
    "\t\tdataType: string\n"
    "\t\tsummarizeBy: none\n"
    '\t\tfutureProperty: "annotation Trap = SWITCH(TRUE(), 1, 2)"\n'
    "\t\textendedProperty GroupingMetadata =\n"
    f"\t\t\t\t{GROUPING}\n"
    "\t\tannotation Retained = source = let x = 1 in x\n"
)
MULTILINE = (
    "\tcolumn Segment =\n"
    "\t\t\tSWITCH(\n"
    "\t\t\t\tTRUE(),\n"
    '\t\t\t\tISBLANK(Facts[Category]), "Missing",\n'
    '\t\t\t\t"Present"\n'
    "\t\t\t)\n"
    "\n" + METADATA
)
EXPECTED_MULTILINE = 'SWITCH(\n\tTRUE(),\n\tISBLANK(Facts[Category]), "Missing",\n\t"Present"\n)'


def project(root: Path, segment: str = MULTILINE) -> Path:
    tables = root / "Boundary.SemanticModel/definition/tables"
    tables.mkdir(parents=True)
    (root / "Boundary.pbip").write_text('{"version":"1.0"}', encoding="utf-8")
    (tables / "Facts.tmdl").write_text(
        "table Facts\n"
        "\tcolumn Category\n\t\tdataType: string\n"
        "\tcolumn Amount\n\t\tdataType: decimal\n"
        + segment
        + "\tmeasure Total = SUM(Facts[Amount])\n",
        encoding="utf-8",
    )
    return root


def hashes(root: Path) -> dict[str, str]:
    return {
        p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in root.rglob("*")
        if p.is_file()
    }


def test_multiline_expression_ends_before_owned_metadata() -> None:
    table = parse_tmdl("table Facts\n" + MULTILINE)[0]
    column = table.children[0]
    assert column.expression == EXPECTED_MULTILINE
    assert column.properties == {
        "dataType": "string",
        "summarizeBy": "none",
        "futureProperty": '"annotation Trap = SWITCH(TRUE(), 1, 2)"',
    }
    assert [(c.keyword, c.name, c.expression) for c in column.children] == [
        ("extendedProperty", "GroupingMetadata", GROUPING),
        ("annotation", "Retained", "source = let x = 1 in x"),
    ]
    assert column.raw_text == MULTILINE.rstrip("\n")
    assert not table.properties


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_import_compile_runtime_groups_with_original_dependencies(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv("DATAVIZ_POWERBI_DAX_ENGINE", mode)
    if mode == "rust":
        binary = DAX_BINARY
        if not binary.is_file():
            if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY"):
                pytest.fail("Configured Rust DAX binary is unavailable")
            pytest.skip("Prebuilt Rust DAX binary is unavailable")
        monkeypatch.setenv("DATAVIZ_POWERBI_DAX_RUST_PATH", str(binary))
    root = project(tmp_path / "grouping")
    group = {
        "GroupRef": {
            "Expression": {"SourceRef": {"Entity": "Facts"}},
            "Property": "Segment",
            "GroupedColumns": [DEPENDENCY],
        }
    }
    visual = {
        "name": "grouped",
        "visual": {
            "visualType": "clusteredColumnChart",
            "query": {"queryState": {"Category": {"projections": [{"field": group}]}}},
        },
    }
    visual_dir = root / "Boundary.Report/definition/pages/overview/visuals/grouped"
    visual_dir.mkdir(parents=True)
    (visual_dir / "visual.json").write_text(json.dumps(visual), encoding="utf-8")
    before = hashes(root)
    ast = PowerBIImporter(root, workspace_root=tmp_path).import_ast()
    table = ast.root.children[0].children[0]
    column = next(c for c in table.children if c.name == "Segment")
    assert column.origin_tag == "calculated_column"
    assert column.attributes["expression"] == EXPECTED_MULTILINE
    assert column.attributes["tmdl_data_type"] == "string"
    payload = column.raw_payload
    assert payload is not None
    assert json.loads(payload["children"][0]["expression"])["groupedColumns"] == [DEPENDENCY]
    assert payload["children"][1]["name"] == "Retained"
    imported_visual = ast.root.children[1].children[0].children[0]
    assert imported_visual.raw_payload is not None
    assert imported_visual.raw_payload["visual"] == visual["visual"]
    assert imported_visual.raw_payload["config"]["singleVisual"]["projections"] == {
        "Category": [{"queryRef": "'Facts'[Segment]"}]
    }
    model = compile_powerbi_ast(ast)
    field = next(f for e in model.entities for f in e.fields if f.name == "Segment")
    assert field.expression is not None and field.expression.kind == "conditional"
    grouping = Expression(kind="field_ref", entity="Facts", name="Segment")
    query = QuerySpec(
        from_datasource="Facts",
        select=[
            SelectItem(expression=grouping),
            SelectItem(expression=Expression(kind="measure_ref", name="Total")),
        ],
        group_by=[grouping],
        sort_by=[SortKey(expression=grouping)],
    )
    dataset = Dataset.from_records(
        "Facts",
        [
            {"Category": category, "Amount": Decimal(amount)}
            for category, amount in [(None, "2"), ("A", "3"), (None, "5"), ("B", "11")]
        ],
    )
    rows = QueryExecutor(model).execute(query, dataset).rows
    assert [(r["Segment"], r["Total"]) for r in rows] == [
        ("Missing", Decimal("7")),
        ("Present", Decimal("14")),
    ]
    assert hashes(root) == before


@pytest.mark.parametrize("name", ["synthetic_sales", "showcase"])
def test_public_source_ast_exact_parity(name: str) -> None:
    if not os.environ.get("DATAVIZ_POWERBI_RUST_IMPORTER_PATH"):
        pytest.skip("Prebuilt Rust importer is not configured")
    root = (
        ROOT
        / {
            "synthetic_sales": "tests/fixtures/pbi_import/synthetic_sales",
            "showcase": "Demos/migration_showcase/powerbi",
        }[name]
    )
    before = hashes(root)
    python = PowerBIImporter(root, workspace_root=ROOT).import_ast()
    rust = import_with_rust(Path(os.environ["DATAVIZ_POWERBI_RUST_IMPORTER_PATH"]), root, ROOT)
    assert rust.document is not None, rust.rejection
    assert canonical_json(rust.document) == canonical_json(python)
    assert hashes(root) == before


CASES = {
    "multiline": (MULTILINE, EXPECTED_MULTILINE),
    "inline": (f"\tcolumn Segment = {FORMULA}\n" + METADATA, FORMULA),
    "spaces": (MULTILINE.replace("\t", "    "), EXPECTED_MULTILINE.replace("\t", "    ")),
    "mixed_indent": (
        MULTILINE.replace("\t\t", "\t    ", 1),
        EXPECTED_MULTILINE,
    ),
    "mixed_metadata": (
        MULTILINE[: -len(METADATA)] + METADATA.replace("\t\t", "\t    "),
        EXPECTED_MULTILINE,
    ),
    "fenced": (
        f"\tcolumn Segment = ```\n\t\t\t{FORMULA}  \n\t\t\t\n\t\t\t```\n" + METADATA,
        FORMULA + "  \n",
    ),
    "fenced_relative": (
        "\tcolumn Segment = ```\n"
        '\t\t\t\t"first\n'
        "\t\t\t\tdataType: not metadata\n"
        '\t\t\t\tannotation Fake = 1"  \n'
        "\t\t\t  \n"
        "\t\t\t```\n" + METADATA,
        '\t"first\n\tdataType: not metadata\n\tannotation Fake = 1"  \n  ',
    ),
    "strings": (
        "\tcolumn Segment =\n"
        '\t\t\t"first\n'
        "\t\t\tdataType: not metadata\n"
        '\t\t\tannotation Trap = ""quoted""\n'
        '\t\t\tlast"\n' + METADATA,
        '"first\ndataType: not metadata\nannotation Trap = ""quoted""\nlast"',
    ),
    "blank_lines": (
        "\tcolumn Segment =\n\n\t\t\t1 +\n\t\t\t  \n\t\t\t2  \n\n" + METADATA,
        "\n1 +\n\n2",
    ),
    "expression_tokens": (
        "\tcolumn Segment =\n"
        "\t\t\tVAR annotation = 1\n"
        "\t\t\tVAR dataType = 2\n"
        "\t\t\tRETURN annotation = dataType\n" + METADATA,
        "VAR annotation = 1\nVAR dataType = 2\nRETURN annotation = dataType",
    ),
    "quoted_name": (
        f"\tcolumn 'It''s = Group' = {FORMULA}\n" + METADATA,
        FORMULA,
    ),
    "quoted_expression_identity": (
        "\tcolumn Segment =\n\t\t\t'O''Brien = Model'[annotation = value]]name]\n" + METADATA,
        "'O''Brien = Model'[annotation = value]]name]",
    ),
    "unknown_nested": (
        MULTILINE
        + "\t\tfutureContainer\n"
        + '\t\t\tfutureProperty: "column Segment = 1"\n'
        + "\t\t\tannotation Nested = source = let in x\n",
        EXPECTED_MULTILINE,
    ),
    "m_nested": (
        "\tpartition P = m\n"
        "\t\tmode: import\n"
        "\t\tsource =\n"
        "\t\t\tlet\n"
        "\t\t\t\tInner = let\n"
        '\t\t\t\t\t#"annotation = ""Quoted""" = "dataType: string",\n'
        '\t\t\t\t\tValue = "first\n'
        "\t\t\t\t\tannotation Trap = 1\n"
        '\t\t\t\t\tlast"\n'
        '\t\t\t\t\tin #"annotation = ""Quoted"""\n'
        "\n"
        "\t\t\tin Inner\n"
        "\t\tannotation Retained = x = y\n",
        'let\n\tInner = let\n\t\t#"annotation = ""Quoted""" = "dataType: string",\n'
        '\t\tValue = "first\n\t\tannotation Trap = 1\n\t\tlast"\n'
        '\t\tin #"annotation = ""Quoted"""\n\nin Inner',
    ),
    "m_fenced": (
        "\tpartition P = m\n"
        "\t\tmode: import\n"
        "\t\tsource = ```\n"
        "\t\t\tlet\n"
        '\t\t\t\t#"annotation = ""Quoted""" = "dataType: string"\n'
        '\t\t\tin #"annotation = ""Quoted"""  \n'
        "\n"
        "\t\t\t```\n"
        "\t\tannotation Retained = x = y\n",
        'let\n\t#"annotation = ""Quoted""" = "dataType: string"\nin #"annotation = ""Quoted"""  \n',
    ),
}


@pytest.mark.parametrize("name", sorted(CASES))
def test_declared_expression_corpus(name: str, tmp_path: Path) -> None:
    segment, expected = CASES[name]
    blocks = parse_tmdl("table Facts\n" + segment)
    column = blocks[0].children[0]
    body = column.child("source") if name.startswith("m_") else column
    assert body is not None
    assert body.expression == expected
    if name.startswith("m_"):
        assert [c.name for c in column.children] == ["", "Retained"]
        assert column.children[1].expression == "x = y"
    else:
        assert column.properties["dataType"] == "string"
        assert column.children[0].name == "GroupingMetadata"
        assert json.loads(column.children[0].expression)["groupedColumns"] == [DEPENDENCY]
        assert column.children[1].expression == "source = let x = 1 in x"
        if name == "unknown_nested":
            container = column.children[2]
            assert container.keyword == "futureContainer"
            assert container.properties == {"futureProperty": '"column Segment = 1"'}
            assert container.children[0].expression == "source = let in x"
            assert container.raw_text in column.raw_text
    root = project(tmp_path / name, segment)
    before = hashes(root)
    python = PowerBIImporter(root, workspace_root=tmp_path).import_ast()
    if os.environ.get("DATAVIZ_POWERBI_RUST_IMPORTER_PATH"):
        rust = import_with_rust(
            Path(os.environ["DATAVIZ_POWERBI_RUST_IMPORTER_PATH"]), root, tmp_path
        )
        assert rust.document is not None, rust.rejection
        assert canonical_json(rust.document) == canonical_json(python)
    assert hashes(root) == before


MALFORMED = {
    "empty_fence": "\tcolumn Segment = ```\n\t\t\t```\n" + METADATA,
    "inline_continuation": f"\tcolumn Segment = {FORMULA}\n\t\t\t+ 1\n" + METADATA,
    "dedented_operator": f"\tcolumn Segment =\n\t\t\t{FORMULA}\n\t\t+ 1\n" + METADATA,
    "dedented_var": f"\tcolumn Segment =\n\t\t\t{FORMULA}\n\t\tvar x = 1\n" + METADATA,
    "missing_body": "\tcolumn Segment =\n" + METADATA,
    "underindented_body": f"\tcolumn Segment =\n\t\t{FORMULA}\n" + METADATA,
    "missing_fence": f"\tcolumn Segment = ```\n\t\t\t{FORMULA}\n" + METADATA,
    "fence_suffix": f"\tcolumn Segment = ``` invalid\n\t\t\t{FORMULA}\n" + METADATA,
    "closing_suffix": (f"\tcolumn Segment = ```\n\t\t\t{FORMULA}\n\t\t\t``` invalid\n" + METADATA),
    "closing_boundary": (f"\tcolumn Segment = ```\n\t\t\t{FORMULA}\n\t\t\t\t```\n" + METADATA),
    "deep_metadata": f"\tcolumn Segment =\n\t\t\t{FORMULA}\n\t\t\tdataType: string\n",
    "unsupported_formula": (
        '\tcolumn Segment =\n\t\t\tSWITCH(TRUE(), Facts[Category] = "A", "Core", "Other")\n'
        + METADATA
    ),
}


@pytest.mark.parametrize("name", sorted(MALFORMED))
@pytest.mark.parametrize("mode", ["python", "rust"])
def test_malformed_or_unsupported_bodies_never_execute(
    name: str, mode: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("DATAVIZ_POWERBI_DAX_ENGINE", mode)
    if mode == "rust":
        binary = DAX_BINARY
        if not binary.is_file():
            if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY"):
                pytest.fail("Configured Rust DAX binary is unavailable")
            pytest.skip("Prebuilt Rust DAX binary is unavailable")
        monkeypatch.setenv("DATAVIZ_POWERBI_DAX_RUST_PATH", str(binary))
    root = project(tmp_path / name, MALFORMED[name])
    before = hashes(root)
    if name in {"missing_fence", "closing_suffix"}:
        with pytest.raises(ValueError, match="Unterminated fenced TMDL expression"):
            PowerBIImporter(root, workspace_root=tmp_path).import_ast()
        assert hashes(root) == before
        return
    python = PowerBIImporter(root, workspace_root=tmp_path).import_ast()
    column = next(c for c in python.root.children[0].children[0].children if c.name == "Segment")
    assert column.origin_tag == "calculated_column"
    model = compile_powerbi_ast(python)
    expression = next(
        field.expression for field in model.entities[0].fields if field.name == "Segment"
    )
    assert expression is not None and expression.kind == "opaque"
    assert expression.value == column.attributes["expression"]
    with pytest.raises(OpaqueDAXExecutionUnavailableError):
        QueryExecutor(model).execute(
            QuerySpec("Facts", select=[SelectItem(Expression(kind="field_ref", name="Segment"))]),
            Dataset.from_records("Facts", [{"Category": "A", "Amount": 1, "Segment": "shadow"}]),
        )
    if os.environ.get("DATAVIZ_POWERBI_RUST_IMPORTER_PATH"):
        rust = import_with_rust(
            Path(os.environ["DATAVIZ_POWERBI_RUST_IMPORTER_PATH"]), root, tmp_path
        )
        assert rust.document is not None, rust.rejection
        assert canonical_json(rust.document) == canonical_json(python)
    assert hashes(root) == before


def test_security_role_reader_behavior_is_unchanged() -> None:
    text = (
        "role Readers\n"
        "\tmodelPermission: read\n"
        "\ttablePermission Facts =\n"
        '\t\t[Category] = "A"\n'
        "\n"
        '\t\t\t&& [Other] = "B"\n'
        "\tannotation Note = preserved\n"
    )
    role = parse_tmdl(text)[0]
    assert role.properties == {"modelPermission": "read"}
    assert role.raw_text == "role Readers\n\tmodelPermission: read"
    permission = role.children[0]
    assert permission.name == "Facts"
    assert permission.expression == '[Category] = "A"\n&& [Other] = "B"'
    assert permission.raw_text == (
        '\ttablePermission Facts =\n\t\t[Category] = "A"\n\t\t\t&& [Other] = "B"'
    )
    assert role.children[1].expression == "preserved"
