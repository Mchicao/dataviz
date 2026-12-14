from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import DataType, Expression, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi import import_powerbi
from core.importers.powerbi import ir_compiler as ir
from core.importers.powerbi import rust_ir_compiler as bridge
from core.importers.powerbi.dax_engine import DaxEngineError
from core.importers.powerbi.ir_compiler import PowerBIAstCompiler, compile_powerbi_ast
from core.rust_binary import workspace_binary
from tests.importers.test_powerbi_source_ast import _build_pbip_project

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-powerbi-ir-compiler")
SYNTHETIC_SALES = ROOT / "tests/fixtures/pbi_import/synthetic_sales"
LOGGER = "core.importers.powerbi.rust_ir_compiler"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release powerbi-ir-compiler worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _col(name: str, data_type: str = "double", **attrs: Any) -> SourceNode:
    return SourceNode(
        node_id=f"col_{name}",
        kind=NodeKind.FIELD,
        origin_tag="column",
        name=name,
        attributes={"tmdl_data_type": data_type, "source_column": name, **attrs},
    )


def _calc_col(
    name: str,
    formula: str | None,
    data_type: str = "double",
    *,
    raw_payload: Any = None,
    node_kind: NodeKind = NodeKind.CALCULATION,
    **attrs: Any,
) -> SourceNode:
    node_attrs: dict[str, Any] = {"tmdl_data_type": data_type, **attrs}
    if formula is not None:
        node_attrs["expression"] = formula
    return SourceNode(
        node_id=f"cc_{name}",
        kind=node_kind,
        origin_tag="calculated_column",
        name=name,
        attributes=node_attrs,
        raw_payload=raw_payload,
    )


def _measure(name: str, formula: str, **attrs: Any) -> SourceNode:
    return SourceNode(
        node_id=f"m_{name}",
        kind=NodeKind.CALCULATION,
        origin_tag="measure",
        name=name,
        attributes={"expression": formula, **attrs},
    )


def _table(name: str, *children: SourceNode, **attrs: Any) -> SourceNode:
    return SourceNode(
        node_id=f"tbl_{name}",
        kind=NodeKind.DATASOURCE,
        origin_tag="table",
        name=name,
        attributes=attrs,
        children=children,
    )


def _rel(
    name: str,
    from_table: str,
    to_table: str,
    from_columns: Any,
    to_columns: Any,
    **attrs: Any,
) -> SourceNode:
    return SourceNode(
        node_id=f"rel_{name}",
        kind=NodeKind.RELATIONSHIP,
        origin_tag="relationship",
        name=name,
        attributes={
            "from_table": from_table,
            "to_table": to_table,
            "from_columns": from_columns,
            "to_columns": to_columns,
            **attrs,
        },
    )


def _ast(*children: SourceNode, name: str = "SyntheticModel") -> SourceAST:
    return SourceAST(
        origin_kind=OriginKind.POWER_BI,
        root=SourceNode(
            node_id="root",
            kind=NodeKind.DOCUMENT,
            name=name,
            children=children,
        ),
    )


def _both(ast: SourceAST, monkeypatch: pytest.MonkeyPatch) -> Any:
    monkeypatch.setenv(bridge.MODE_ENV, "python")
    try:
        expected = PowerBIAstCompiler().compile_with_notes(ast)
    except ValueError as error:
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(type(error)) as raised:
            compile_powerbi_ast(ast)
        assert raised.type is type(error)
        assert str(raised.value) == str(error)
        if isinstance(error, DaxEngineError):
            assert isinstance(raised.value, DaxEngineError)
            assert raised.value.code == error.code
        return raised.value
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    actual = PowerBIAstCompiler().compile_with_notes(ast)
    assert bridge._equivalent(actual, expected)
    return actual


def test_rust_mode_does_not_call_python_compiler_or_silently_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ast = _ast(_table("Sales", _col("Amount")))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    def forbidden(*args: Any, **kwargs: Any) -> tuple[SemanticModel, list[str]]:
        raise AssertionError("_compile_python must never be called in rust mode")

    monkeypatch.setattr(PowerBIAstCompiler, "_compile_python", forbidden)
    model = compile_powerbi_ast(ast)
    assert model.entities[0].name == "Sales"

    monkeypatch.setenv(bridge.BINARY_ENV, str(ROOT / "missing-worker.exe"))
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match="absolute regular executable"):
        compile_powerbi_ast(ast)


def test_synthetic_sales_pbip_fixture_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    assert SYNTHETIC_SALES.is_dir()
    ast = import_powerbi(SYNTHETIC_SALES)
    model, _notes = _both(ast, monkeypatch)
    assert model.entities
    assert model.relationships


def test_built_pbip_project_parity(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _build_pbip_project(tmp_path)
    ast = import_powerbi(root)
    model, _notes = _both(ast, monkeypatch)
    assert [e.name for e in model.entities]


def test_columns_grain_summarize_by_and_metrics_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _ast(
        _table(
            "Facts",
            _col("Id", "int64", is_key=True, is_hidden=True, source_column="FactId"),
            _col("Amount", "double", summarize_by="sum"),
            _col("Qty", "int64", summarize_by="AVERAGE"),
            _col("Items", "string", summarize_by="distinctcount"),
            _col("SkipNone", "double", summarize_by="none"),
            _col("SkipDoNot", "double", summarize_by="DoNotSummarize"),
            _col("Shadowed", "double", summarize_by="sum"),
            _measure("EmptyMeasure", "", description="empty"),
            description="Fact table",
        ),
        _measure("Shadowed", "MAX(Facts[Amount])", format_string="#,##0", is_hidden=True),
        _table("ParamHidden", _col("Val", "int64"), neutral_parameter_table=True),
        _measure("NeutralParamMeasure", "1", neutral_parameter_measure=True),
        _measure("Standalone", "SUM(Facts[Amount])"),
        name="",
    )
    model, _notes = _both(ast, monkeypatch)
    assert model.name == "powerbi_model"
    assert [e.name for e in model.entities] == ["Facts"]
    assert model.entities[0].grain is not None
    assert model.entities[0].grain.fields == ["Id"]
    metric_names = [m.name for m in model.metrics]
    assert metric_names == [
        "Amount",
        "Qty",
        "Items",
        "EmptyMeasure",
        "Shadowed",
        "Standalone",
    ]


def test_calculated_columns_binding_folding_types_cycles_and_opaque_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    long_opaque = "CALCULATE(SUM(Facts[Amount]), ALL(Facts))" + " " * 4200
    ast = _ast(
        _table(
            "Facts",
            _col("Amount", "double"),
            _col("Count", "int64"),
            _calc_col("FoldedInt", "1 + 2", "int64"),
            _calc_col("NestedUnfolded", "1 + 2 * 3 - 4", "int64"),
            _calc_col("Negative", "-3", "int64"),
            _calc_col("Chained", "[FoldedInt] + [Count]", "int64"),
            _calc_col("Switched", 'SWITCH(TRUE, ISBLANK(Facts[Amount]), "zero", "ok")', "string"),
            _calc_col("Quoted", "'Facts'[Amount] * 2", "double"),
            _calc_col("DecimalForcedOpaque", "1 + 2", "decimal"),
            _calc_col("TypeMismatchOpaque", '"text"', "int64"),
            _calc_col("LongOpaque", long_opaque, "double"),
            _calc_col(
                "RawPayloadList",
                None,
                "string",
                raw_payload={"expression": ["CONCATENATE(", '"a", "b")']},
            ),
            _calc_col("CycleA", "[CycleB] + 1", "int64"),
            _calc_col("CycleB", "[CycleA] + 1", "int64"),
        )
    )
    model, notes = _both(ast, monkeypatch)
    fields = {f.name: f for f in model.entities[0].fields}
    assert fields["FoldedInt"].expression is not None
    assert fields["FoldedInt"].expression.kind == "binary"
    assert fields["NestedUnfolded"].expression is not None
    assert fields["NestedUnfolded"].expression.kind == "opaque"
    assert fields["Negative"].expression is not None
    assert fields["Negative"].expression.kind == "unary"
    assert fields["Switched"].expression is not None
    assert fields["Switched"].expression.kind == "conditional"
    assert fields["DecimalForcedOpaque"].expression is not None
    assert fields["DecimalForcedOpaque"].expression.kind == "opaque"
    assert fields["LongOpaque"].expression is not None
    assert fields["LongOpaque"].expression.kind == "opaque"
    assert fields["CycleA"].expression is not None
    assert fields["CycleA"].expression.kind == "opaque"
    assert any("DAX is preserved as opaque" in n for n in notes)


def test_empty_calculated_column_raises_exact_dax_engine_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ast = _ast(_table("Facts", _calc_col("EmptyCalc", "   ", "double")))
    err = _both(ast, monkeypatch)
    assert isinstance(err, DaxEngineError)
    assert err.code == "calculated_column_unrepresentable"


def test_blank_arithmetic_and_cost_gating_measures_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    balanced = "SUM(Facts[Amount])"
    for _ in range(8):
        balanced = f"({balanced} + {balanced})"
    ast = _ast(
        _table(
            "Facts",
            _col("Amount", "int64"),
            _col("Other", "int64"),
            _col("Label", "string"),
            _col("Flag", "boolean"),
            _measure("Values", "COUNT(Facts[Amount])"),
            _measure("Missing", "COUNTBLANK(Facts[Amount])"),
            _measure("MissingText", "COUNTBLANK(Facts[Label])"),
            _measure("Invalid", "COUNT(Facts[Flag])"),
            _measure("PairBlank", "SUM(Facts[Amount]) + SUM(Facts[Other])"),
            _measure("AddBlank", "SUM(Facts[Amount]) + 1"),
            _measure("TooLargeBlank", f"{balanced} + 1"),
            _measure("OpaqueMeasure", "CALCULATE(SUM(Facts[Amount]))"),
        )
    )
    model, notes = _both(ast, monkeypatch)
    metrics = {m.name: m for m in model.metrics}
    assert metrics["Values"].expression.kind == "agg"
    assert metrics["Missing"].expression.kind == "agg"
    assert metrics["MissingText"].expression.children[0].children[0].op == "or"
    assert metrics["Invalid"].expression.kind == "opaque"
    assert metrics["PairBlank"].expression.kind == "conditional"
    assert metrics["AddBlank"].expression.kind == "binary"
    assert metrics["AddBlank"].expression.children[0].kind == "conditional"
    assert metrics["TooLargeBlank"].expression.kind == "opaque"
    assert metrics["OpaqueMeasure"].expression.kind == "opaque"
    assert any("OpaqueMeasure" in n for n in notes)


def test_calculated_table_field_type_inference_and_unicode_repr_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    partition = SourceNode(
        node_id="part",
        kind=NodeKind.FIELD,
        origin_tag="partition",
        name="Partition",
        attributes={
            "source_kind": "calculated",
            "source_expression": (
                "SUMMARIZE('Straße', \"TotalAmt\", SUM('Straße'[Amount]), "
                '"Label", "hi", "CountRows", COUNTROWS(\'Straße\'), '
                '"Missing", COUNTBLANK(\'Straße\'[Maß]), '
                '"When", DATE(2025, 1, 1), "Flag", TRUE)'
            ),
        },
    )
    ast = _ast(
        _table(
            "Straße",
            _col("Maß", "string"),
            _col("Amount", "double"),
        ),
        _table(
            "CalcSummary",
            _col("Maß", "unknown", source_column="'Straße'[Maß]"),
            _col("TotalAmt", "unknown", source_column=""),
            _col("Label", "variant", source_column=""),
            _col("CountRows", "unknown", source_column=""),
            _col("Missing", "unknown", source_column=""),
            _col("When", "unknown", source_column=""),
            _col("Flag", "unknown", source_column=""),
            _col("StillUnknown", "unknown", source_column=""),
            partition,
        ),
        _table(
            "ChainedSummary",
            _col("Copied", "unknown", source_column="CalcSummary[TotalAmt]"),
        ),
    )
    model, notes = _both(ast, monkeypatch)
    by_name = {e.name: {f.name: f.data_type for f in e.fields} for e in model.entities}
    assert by_name["CalcSummary"]["Maß"] == DataType.STRING
    assert by_name["CalcSummary"]["TotalAmt"] == DataType.DECIMAL
    assert by_name["CalcSummary"]["Label"] == DataType.STRING
    assert by_name["CalcSummary"]["CountRows"] == DataType.INTEGER
    assert by_name["CalcSummary"]["Missing"] == DataType.INTEGER
    assert by_name["CalcSummary"]["When"] == DataType.DATE
    assert by_name["CalcSummary"]["Flag"] == DataType.BOOLEAN
    assert by_name["CalcSummary"]["StillUnknown"] == DataType.UNKNOWN
    assert by_name["ChainedSummary"]["Copied"] == DataType.DECIMAL
    assert any("calculated table 'CalcSummary' field 'Maß'" in n for n in notes)


def test_unicode_casefold_non_ascii_digits_and_control_repr_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ast = _ast(
        _table(
            "Straße\tOne",
            _col("Maß", "double"),
            _calc_col("DigitFold", "٠١.٥ + ١", "double"),
            _calc_col("RefFold", "SUM('STRASSE\tONE'[MASS])", "double"),
            _measure("MeasureStrasse", "'strasse\tone'[maß]"),
        )
    )
    _both(ast, monkeypatch)


def test_relationships_and_parameters_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _ast(
        _table("A", _col("Id", "int64")),
        _table("B", _col("AId", "int64")),
        _rel(
            "R1", "B", "A", "AId", ["Id"], cardinality="", cross_filter="BothWays", is_active=False
        ),
        _rel("R2", "B", "A", ["AId"], ["Id"], cardinality="One_To_Many", cross_filter="single"),
        _rel("SkipMissing", "B", "Missing", ["AId"], ["Id"]),
        _rel("SkipCard", "B", "A", ["AId"], ["Id"], cardinality="weird"),
        SourceNode(
            node_id="p1",
            kind=NodeKind.PARAMETER,
            origin_tag="neutral_parameter",
            name="TopN",
            attributes={
                "kind": "parameter",
                "data_type": "int64",
                "is_set": False,
                "default_value": 10,
                "allowed_values": [5, 10, 20],
                "description": "top",
            },
        ),
        SourceNode(
            node_id="p2",
            kind=NodeKind.PARAMETER,
            origin_tag="neutral_parameter",
            name="Selected",
            attributes={
                "kind": "parameter",
                "data_type": "string",
                "is_set": True,
                "default_value": ("West", "East"),
                "allowed_values": ["West", "East"],
            },
        ),
        SourceNode(
            node_id="p3",
            kind=NodeKind.PARAMETER,
            origin_tag="raw_parameter",
            name="Legacy",
            attributes={"expression": "42"},
        ),
        SourceNode(
            node_id="p4",
            kind=NodeKind.PARAMETER,
            origin_tag="neutral_parameter",
            name="NotAParam",
            attributes={"kind": "constant", "data_type": "string"},
        ),
    )
    model, notes = _both(ast, monkeypatch)
    assert [r.name for r in model.relationships] == ["R1", "R2"]
    assert model.relationships[0].active is False
    assert [p.name for p in model.parameters] == ["TopN", "Selected", "Legacy"]
    assert model.parameters[1].default_value == ("West", "East")
    assert any("SkipMissing" in n for n in notes)
    assert any("SkipCard" in n for n in notes)
    assert any("NotAParam" in n for n in notes)


@pytest.mark.parametrize(
    "case",
    [
        "ambiguous_measure",
        "ambiguous_calculated_column",
        "ambiguous_reference",
        "duplicate_entity",
        "rel_length_mismatch",
        "empty_entity",
        "invalid_set_param",
    ],
)
def test_error_parity(monkeypatch: pytest.MonkeyPatch, case: str) -> None:
    if case == "ambiguous_measure":
        ast = _ast(_table("Facts", _measure("Total", "1"), _measure("total", "2")))
    elif case == "ambiguous_calculated_column":
        ast = _ast(
            _table("Facts", _calc_col("Calc", "1", "int64"), _calc_col("calc", "2", "int64"))
        )
    elif case == "ambiguous_reference":
        ast = _ast(_table("Facts", _col("Amount", "double"), _col("amount", "double")))
    elif case == "duplicate_entity":
        ast = _ast(_table("Facts", _col("A")), _table("Facts", _col("B")))
    elif case == "rel_length_mismatch":
        ast = _ast(
            _table("A", _col("Id")),
            _table("B", _col("Id")),
            _rel("BadRel", "B", "A", ["Id", "Other"], ["Id"]),
        )
    elif case == "empty_entity":
        ast = _ast(_table("", _col("A")))
    else:
        ast = _ast(
            SourceNode(
                node_id="badp",
                kind=NodeKind.PARAMETER,
                origin_tag="neutral_parameter",
                name="BadSet",
                attributes={"data_type": "string", "is_set": True, "default_value": "scalar"},
            )
        )
    err = _both(ast, monkeypatch)
    assert isinstance(err, ValueError)


def test_namesake_calculated_columns_bind_to_their_owning_tables(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def owned(table: str, node: SourceNode) -> SourceNode:
        return SourceNode(
            node_id=f"{table}_{node.node_id}",
            kind=node.kind,
            origin_tag=node.origin_tag,
            name=node.name,
            attributes=node.attributes,
        )

    ast = _ast(
        *(
            _table(
                table,
                owned(table, _col("Category", "string")),
                owned(table, _calc_col("Segment", formula, "string")),
            )
            for table, formula in (("Sales", "Sales[Category]"), ("Other", "[Category]"))
        )
    )
    model, _notes = _both(ast, monkeypatch)
    assert {
        (entity.name, field.name): field.expression
        for entity in model.entities
        for field in entity.fields
        if field.name == "Segment"
    } == {
        (table, "Segment"): Expression(kind="field_ref", entity=table, name="Category")
        for table in ("Sales", "Other")
    }


def test_non_powerbi_ast_fails_at_entrypoint(monkeypatch: pytest.MonkeyPatch) -> None:
    ast = SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=SourceNode(node_id="root", kind=NodeKind.DOCUMENT, name="TableauDoc"),
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(ValueError, match="expects a power_bi SourceAST"):
        compile_powerbi_ast(ast)


def test_process_failure_timeout_and_flood_reap_child_process(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ast = _ast(_table("Sales", _col("Amount")))
    processes: list[subprocess.Popen[Any]] = []
    original_popen = subprocess.Popen

    def capture(*args: Any, **kwargs: Any) -> subprocess.Popen[Any]:
        proc = original_popen(*args, **kwargs)
        processes.append(proc)
        return proc

    monkeypatch.setattr(subprocess, "Popen", capture)
    monkeypatch.setenv(bridge.BINARY_ENV, sys.executable)
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match="PowerBI IR compiler"):
        bridge.compile_native(PowerBIAstCompiler(), ast)
    assert len(processes) == 1 and processes[0].poll() is not None

    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", -1.0)
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match="PowerBI IR compiler"):
        bridge.compile_native(PowerBIAstCompiler(), ast)
    assert len(processes) == 2 and processes[1].poll() is not None

    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", 12.0)
    monkeypatch.setattr(bridge, "MAX_RESPONSE_BYTES", 8)
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match="budget"):
        bridge.compile_native(PowerBIAstCompiler(), ast)
    assert len(processes) == 3 and processes[2].poll() is not None


def test_oversized_request_refused_before_spawn(monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _ast(_table("Sales", _col("Amount")))
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 64)

    def forbidden(*args: Any, **kwargs: Any) -> bytes:
        raise AssertionError("Oversized request must not spawn worker")

    monkeypatch.setattr(bridge, "_invoke", forbidden)
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match="budget"):
        bridge.compile_native(PowerBIAstCompiler(), ast)


@pytest.mark.parametrize(
    ("raw", "message"),
    [
        (b'{"protocol":"dataviz.powerbi_ir_compiler.v1","protocol":"x"}', "duplicate JSON key"),
        (b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":NaN}', "nonfinite"),
        (b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":Infinity}', "nonfinite"),
        (b'{"protocol":"other.v2","status":"ok"}', "protocol mismatch"),
        (b"[" * 200 + b"]" * 200, "structural"),
        (b'{"protocol":"dataviz.powerbi_ir_compiler.v1"', "malformed"),
        (b"\xff\xfe", "invalid JSON"),
        (b'["not","an","object"]', "protocol mismatch"),
        (b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":"ok"}', "shape"),
        (
            b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":"mystery"}',
            "unsupported response",
        ),
        (
            b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":"rejected","reason":"Bad Reason"}',
            "unsupported response",
        ),
        (
            b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":"rejected","reason":"work_budget"}',
            "rejected the request: work_budget",
        ),
        (
            b'{"protocol":"dataviz.powerbi_ir_compiler.v1","status":"oracle_error","class":"SystemExit","message":"x"}',
            "unsupported response",
        ),
    ],
)
def test_hostile_responses_fail_closed(
    monkeypatch: pytest.MonkeyPatch, raw: bytes, message: str
) -> None:
    ast = _ast(_table("Sales", _col("Amount")))
    monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline: raw)
    with pytest.raises(bridge.RustPowerBIIRCompilerError, match=message):
        bridge.compile_native(PowerBIAstCompiler(), ast)


@pytest.fixture(scope="module")
def valid_worker_response() -> tuple[SourceAST, bytes]:
    ast = _ast(
        _table(
            "Sales",
            _col("Id", "int64"),
            _col("Amount", "double"),
            _measure("Total", "SUM(Sales[Amount])"),
        ),
        _table("Dim", _col("Id", "int64")),
        _rel("R1", "Sales", "Dim", ["Id"], ["Id"]),
        SourceNode(
            node_id="p1",
            kind=NodeKind.PARAMETER,
            origin_tag="neutral_parameter",
            name="P1",
            attributes={"data_type": "int64", "default_value": 1},
        ),
    )
    text = bridge._Text({}, {}, {}, {})
    nodes = bridge._admit_nodes(ast.root, text)
    payload = bridge._request(ast, nodes, text)
    done = subprocess.run([str(BINARY)], input=payload, capture_output=True, check=True, env={})
    return ast, done.stdout


@pytest.mark.parametrize(
    "tamper",
    [
        lambda r: r["notes"].append("forged"),
        lambda r: r["model"].update(schema_version="9.9.9"),
        lambda r: r["model"].update(name="ForgedModel"),
        lambda r: r["model"].update(filters=[{"field": "x"}]),
        lambda r: r["model"]["entities"].append({"name": "ForgedEntity", "fields": []}),
        lambda r: r["model"]["entities"][0]["fields"].append(
            {"name": "ForgedField", "data_type": "string"}
        ),
        lambda r: r["model"]["metrics"].append(
            {
                "name": "ForgedMetric",
                "expression": {"kind": "literal", "value": 1, "data_type": "integer"},
            }
        ),
        lambda r: r["model"]["metrics"][0].update(
            expression={"kind": "opaque", "name": "not_dax", "value": "x", "data_type": "variant"}
        ),
        lambda r: r["model"]["relationships"].append(
            {
                "name": "ForgedRel",
                "from_entity": "Sales",
                "from_fields": ["Id"],
                "to_entity": "Dim",
                "to_fields": ["Id"],
            }
        ),
        lambda r: r["model"]["parameters"].append({"name": "ForgedParam", "data_type": "string"}),
        lambda r: r.update(extra=True),
    ],
)
def test_tampered_worker_output_rejected_by_invariants(
    monkeypatch: pytest.MonkeyPatch, tamper: Any, valid_worker_response: tuple[SourceAST, bytes]
) -> None:
    ast, raw = valid_worker_response
    response = json.loads(raw)
    tamper(response)
    monkeypatch.setattr(bridge, "_invoke", lambda _p, _d: json.dumps(response).encode())
    with pytest.raises(bridge.RustPowerBIIRCompilerError):
        bridge.compile_native(PowerBIAstCompiler(), ast)


def test_worker_cli_rejects_malformed_and_oversized_stdin_cleanly() -> None:
    mismatch = subprocess.run(
        [str(BINARY)],
        input=b'{"SecretPayload":"should_not_echo"}',
        capture_output=True,
        timeout=5,
        check=False,
        env={},
    )
    assert mismatch.returncode == 0
    assert b"SecretPayload" not in mismatch.stdout
    assert b"should_not_echo" not in mismatch.stdout
    assert b"SecretPayload" not in mismatch.stderr
    assert json.loads(mismatch.stdout)["reason"] == "protocol_mismatch"

    malformed = subprocess.run(
        [str(BINARY)],
        input=b'{"SecretPayload":"should_not_echo"',
        capture_output=True,
        timeout=5,
        check=False,
        env={},
    )
    assert malformed.returncode == 0
    assert b"SecretPayload" not in malformed.stdout
    assert b"SecretPayload" not in malformed.stderr
    assert json.loads(malformed.stdout)["reason"] == "json_truncated"

    dup = subprocess.run(
        [str(BINARY)],
        input=b'{"protocol":"dataviz.powerbi_ir_compiler.v1","protocol":"x"}',
        capture_output=True,
        timeout=5,
        check=False,
        env={},
    )
    assert dup.returncode == 0
    assert json.loads(dup.stdout)["reason"] == "json_duplicate_key"

    huge = subprocess.run(
        [str(BINARY)],
        input=b" " * (bridge.MAX_REQUEST_BYTES + 1),
        capture_output=True,
        timeout=5,
        check=False,
        env={},
    )
    assert huge.returncode == 0
    assert json.loads(huge.stdout)["reason"] == "input_budget"


def test_public_surface_preserved() -> None:
    assert ir.__all__ == ["PowerBIAstCompiler", "compile_powerbi_ast"]
    assert bridge.__all__ == [
        "BINARY_ENV",
        "MODE_ENV",
        "PROTOCOL",
        "RustPowerBIIRCompilerError",
        "compile_native",
        "dispatch",
    ]
