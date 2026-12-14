from __future__ import annotations

import json
import logging
import os
from collections.abc import Sequence
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.runtime.errors import OpaqueDAXExecutionUnavailableError
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.pbip.dax import expression_to_dax
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import DataType, Expression, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi import dax_engine
from core.importers.powerbi.ir_compiler import compile_powerbi_ast
from core.importers.powerbi.rust_engine import RustImportFailed
from core.rust_binary import workspace_binary

BINARY = (
    Path(os.environ["DATAVIZ_POWERBI_DAX_TEST_BINARY"])
    if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY")
    else workspace_binary("dataviz-dax-lowering")
)
AMOUNT = Expression(kind="field_ref", entity="Facts", name="Amount")
BLANK = Expression(kind="literal")


@pytest.fixture(params=["python", "rust"])
def engine(request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch) -> str:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, request.param)
    if request.param == "rust":
        if not BINARY.is_file():
            if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY"):
                pytest.fail("The explicitly configured DAX test binary does not exist")
            pytest.skip("Prebuilt DAX executable is required; tests never build or install it")
        monkeypatch.setenv(dax_engine.BINARY_ENV, str(BINARY))
    return request.param


def model_source(
    *,
    measures: Sequence[str] = (),
    calculated: dict[str, tuple[str, str]] | None = None,
) -> SourceAST:
    children = [
        SourceNode(
            node_id="amount",
            kind=NodeKind.FIELD,
            origin_tag="column",
            name="Amount",
            attributes={"tmdl_data_type": "double", "source_column": "Amount"},
        )
    ]
    children += [
        SourceNode(
            node_id=f"calc{index}",
            kind=NodeKind.CALCULATION,
            origin_tag="calculated_column",
            name=name,
            attributes={"expression": formula, "tmdl_data_type": data_type},
        )
        for index, (name, (formula, data_type)) in enumerate((calculated or {}).items())
    ]
    children += [
        SourceNode(
            node_id=f"measure{index}",
            kind=NodeKind.CALCULATION,
            origin_tag="measure",
            name=f"M{index}",
            attributes={"expression": formula},
        )
        for index, formula in enumerate(measures)
    ]
    table = SourceNode(
        node_id="facts",
        kind=NodeKind.DATASOURCE,
        origin_tag="table",
        name="Facts",
        children=tuple(children),
    )
    return SourceAST(
        origin_kind=OriginKind.POWER_BI,
        root=SourceNode(
            node_id="root", kind=NodeKind.DOCUMENT, name="Synthetic", children=(table,)
        ),
    )


def measure_value(model: SemanticModel, name: str, amounts: list[Any]) -> Any:
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(Expression(kind="measure_ref", name=name), alias="value")],
    )
    data = Dataset.from_records("Facts", [{"Amount": amount} for amount in amounts])
    return QueryExecutor(model=model).execute(query, data).rows[0]["value"]


def column_values(model: SemanticModel, name: str, amounts: list[Any]) -> list[Any]:
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(Expression(kind="field_ref", name=name), alias="value")],
    )
    data = Dataset.from_records("Facts", [{"Amount": amount} for amount in amounts])
    return [row["value"] for row in QueryExecutor(model=model).execute(query, data).rows]


UNPROVEN_MEASURES = [
    "COUNT([Amount])",
    "COUNTBLANK([Amount])",
    "COUNTBLANK([M0])",
    "COUNTBLANK(SUM(Facts[Amount]))",
    "COUNTBLANK(Facts[Amount], 1)",
    "DISTINCTCOUNT(Facts[Amount])",
    "COUNTROWS()",
    "COUNTROWS(Facts)",
    "SUM(Facts[Amount])+1",
    "SUM(Facts[Amount])-5",
    "1+SUM(Facts[Amount])",
    "-SUM(Facts[Amount])",
    "SUM(Facts[Amount])/2",
    "[M0]+1",
    "MIN(Facts[Amount])*2",
    '"x" & 1.5',
    '"x" & BLANK()',
    '"x" & SUM(Facts[Amount])',
    "TRUE+1",
    "1/0",
    "9007199254740993/1",
    "9223372036854775807",
    "9223372036854775806+1",
    "-9223372036854775806-2",
]


def test_unproven_measure_semantics_stay_opaque_with_source_text(engine: str) -> None:
    model = compile_powerbi_ast(model_source(measures=["SUM(Facts[Amount])", *UNPROVEN_MEASURES]))
    for metric, formula in zip(model.metrics[1:], UNPROVEN_MEASURES, strict=True):
        assert metric.expression.kind == "opaque", formula
        assert metric.expression.value == formula
    assert model.metrics[0].expression.kind == "agg"


def test_supported_measures_match_documented_dax_results(engine: str) -> None:
    cases = [
        ("SUM(Facts[Amount])", [None, None], None),
        ("SUM(Facts[Amount])", [1, None, 2], 3),
        ("COUNT(Facts[Amount])", [None, None], None),
        ("COUNT(Facts[Amount])", [None, 0, 3.5, 3.5], 3),
        ("COUNTBLANK(Facts[Amount])", [0, 1], None),
        ("COUNTBLANK(Facts[Amount])", [None, None], 2),
        ("countblank('facts'[Amount])", [None, 0, None, 2], 2),
        ("COUNTA(Facts[Amount])", [None, None], None),
        ("COUNTA([Amount])", [0, None, False, 2, 2], 4),
        ("SUM(Facts[Amount])*2", [None, None], None),
        ("SUM(Facts[Amount])*2", [1, None, 2], 6),
        ('"x" & 1 + 2', [1], "x3"),
        ("1 & 2", [1], "12"),
        ("7-2-1", [1], 4),
        ("9/3/2", [1], 1.5),
        ("9223372036854775805+1", [1], 9223372036854775806),
        ("9007199254740992/2", [1], 4503599627370496.0),
    ]
    model = compile_powerbi_ast(model_source(measures=[formula for formula, _, _ in cases]))
    for index, (formula, amounts, expected) in enumerate(cases):
        actual = measure_value(model, f"M{index}", amounts)
        assert actual == expected and type(actual) is type(expected), (formula, amounts)


@pytest.mark.parametrize(
    ("expression", "expected"),
    [
        (Expression(kind="binary", op="eq", children=(AMOUNT, BLANK)), "ISBLANK('Facts'[Amount])"),
        (Expression(kind="binary", op="eq", children=(BLANK, AMOUNT)), "ISBLANK('Facts'[Amount])"),
        (
            Expression(kind="binary", op="ne", children=(AMOUNT, BLANK)),
            "NOT ISBLANK('Facts'[Amount])",
        ),
        (
            Expression(
                kind="unary",
                op="not",
                children=(Expression(kind="binary", op="eq", children=(BLANK, AMOUNT)),),
            ),
            "NOT ISBLANK('Facts'[Amount])",
        ),
        (
            Expression(
                kind="binary", op="eq", children=(AMOUNT, Expression(kind="literal", value=0))
            ),
            "('Facts'[Amount] = 0)",
        ),
    ],
)
def test_blank_tests_export_as_isblank(expression: Expression, expected: str) -> None:
    assert expression_to_dax(expression)[0] == expected


def test_isblank_round_trip_keeps_null_safe_semantics(engine: str) -> None:
    model = compile_powerbi_ast(
        model_source(calculated={"Missing": ("ISBLANK([Amount])", "boolean")})
    )
    expression = model.entities[0].fields[1].expression
    assert expression is not None
    assert expression_to_dax(expression, default_entity="Facts")[0] == ("ISBLANK('Facts'[Amount])")
    assert column_values(model, "Missing", [None, 0, 0.0, ""]) == [True, False, False, False]


@pytest.mark.parametrize(
    "calculated",
    [
        {"A": ("[B]", "double"), "B": ("[A]", "double")},
        {"Self": ("[Self]", "double")},
        {"A": ("[B]", "double"), "B": ("[C]", "double"), "C": ("[a]", "double")},
    ],
)
def test_calculated_cycles_fail_at_compile(engine: str, calculated: dict[str, Any]) -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="calculated_column_cycle") as error:
        compile_powerbi_ast(model_source(calculated=calculated))
    assert not any(name in str(error.value) for name in ("Self", "[A]", "[B]"))


def test_acyclic_calculated_dependencies_still_compile(engine: str) -> None:
    model = compile_powerbi_ast(
        model_source(calculated={"A": ("[B]", "unknown"), "B": ("[Amount]", "double")})
    )
    assert [field.name for field in model.entities[0].fields] == ["Amount", "A", "B"]


@pytest.mark.parametrize(
    ("formula", "data_type"),
    [
        ("9223372036854775806+1", "int64"),
        ("9223372036854775807", "int64"),
        ("0.12345", "decimal"),
        ("1.5", "decimal"),
    ],
)
def test_calculated_numeric_ranges_and_fixed_decimal_fail_closed(
    engine: str, formula: str, data_type: str
) -> None:
    model = compile_powerbi_ast(model_source(calculated={"Value": (formula, data_type)}))
    expression = model.entities[0].fields[1].expression
    assert expression is not None and expression.kind == "opaque" and expression.value == formula
    with pytest.raises(OpaqueDAXExecutionUnavailableError):
        QueryExecutor(model).execute(
            QuerySpec("Facts", select=[SelectItem(Expression(kind="field_ref", name="Value"))]),
            Dataset.from_records("Facts", [{"Amount": 1, "Value": 100}]),
        )


def test_calculated_double_and_whole_number_boundaries_still_compile(engine: str) -> None:
    model = compile_powerbi_ast(
        model_source(
            calculated={
                "Real": ("0.12345", "double"),
                "Whole": ("9223372036854775806", "int64"),
            }
        )
    )
    assert column_values(model, "Real", [1]) == [0.12345]
    assert column_values(model, "Whole", [1]) == [9223372036854775806]


def test_default_capacity_handles_more_than_one_rust_request_worth(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.delenv(dax_engine.ENGINE_ENV, raising=False)
    model = compile_powerbi_ast(
        model_source(measures=["1"] * 300, calculated={"Status": ("1", "int64")})
    )
    assert len(model.metrics) == 300
    assert column_values(model, "Status", [5]) == [1]


def test_rust_compiles_a_large_model_in_one_spawn(
    engine: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = 0
    original = dax_engine.run_bounded

    def record(*args: Any, **kwargs: Any) -> bytes:
        nonlocal calls
        calls += 1
        return original(*args, **kwargs)

    monkeypatch.setattr(dax_engine, "run_bounded", record)
    model = compile_powerbi_ast(
        model_source(measures=["SUM(Facts[Amount])"] * 300, calculated={"Status": ("1", "int64")})
    )
    assert all(metric.expression.kind == "agg" for metric in model.metrics)
    assert calls == (1 if engine == "rust" else 0)


def test_rust_capacity_is_refused_before_spawn_and_shadow_stays_redacted(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    def forbidden(*args: Any, **kwargs: Any) -> bytes:
        raise AssertionError("over-capacity request must not launch")

    monkeypatch.setattr(dax_engine, "run_bounded", forbidden)
    texts = ['"SyntheticSensitiveValue"'] * (dax_engine.MAX_EXPRESSIONS + 1)
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    with pytest.raises(dax_engine.DaxEngineError, match="model_limit"):
        dax_engine.compile_batch(texts, {}, {}, lambda text: None)
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "shadow")
    with caplog.at_level(logging.INFO):
        assert dax_engine.compile_batch(texts, {}, {}, lambda text: None) == [None] * len(texts)
    assert "SyntheticSensitiveValue" not in caplog.text


@pytest.mark.parametrize("code", ["timeout", "exit_status", "output_limit"])
def test_cli_failure_is_never_reported_as_unsupported_content(
    monkeypatch: pytest.MonkeyPatch, code: str
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    monkeypatch.setenv(dax_engine.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(dax_engine, "configured_binary", lambda: BINARY)

    def fail(*args: Any, **kwargs: Any) -> bytes:
        raise RustImportFailed(code)

    monkeypatch.setattr(dax_engine, "run_bounded", fail)
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        compile_powerbi_ast(model_source(measures=["SUM(Facts[Amount])"]))


def node(
    kind: str,
    *,
    value: Any = None,
    data_type: str = "unknown",
    name: str = "",
    entity: str = "",
    op: str = "",
    distinct: bool = False,
    children: tuple[dict[str, Any], ...] = (),
) -> dict[str, Any]:
    return {
        "kind": kind,
        "value": value,
        "data_type": data_type,
        "name": name,
        "entity": entity,
        "op": op,
        "distinct": distinct,
        "children": list(children),
    }


ONE = node("literal", value=1, data_type="integer")
AMOUNT_NODE = node("field_ref", name="Amount", entity="Facts")
SUM_NODE = node("agg", name="sum", children=(AMOUNT_NODE,))
REFERENCES = {("facts", "amount"): AMOUNT}
MEASURES = {"total": "Total"}


def response(expression: dict[str, Any]) -> bytes:
    return json.dumps(
        {"protocol": dax_engine.PROTOCOL, "results": [{"status": "ok", "expression": expression}]}
    ).encode()


def decode(payload: bytes) -> list[Expression | None]:
    return dax_engine.parse_response(payload, 1, measures=MEASURES, references=REFERENCES)


def test_countblank_decoder_requires_the_exact_column_test() -> None:
    blank = node("literal")
    missing = node("binary", op="eq", children=(AMOUNT_NODE, blank))
    empty = node("literal", value="", data_type="string")
    match_empty = node("binary", op="eq", children=(AMOUNT_NODE, empty))
    text = node("binary", op="or", children=(missing, match_empty))

    def read(condition: dict[str, Any], data_type: DataType) -> Expression | None:
        indicator = node("conditional", children=(condition, ONE, blank))
        payload = response(node("agg", name="sum", children=(indicator,)))
        return dax_engine.parse_response(
            payload, 1, references=REFERENCES, column_types={("Facts", "Amount"): data_type}
        )[0]

    assert read(text, DataType.STRING) is not None
    assert read(missing, DataType.INTEGER) is not None
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        read(text, DataType.INTEGER)
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        read(missing, DataType.STRING)
    match_empty["children"][0] = node("field_ref", name="Other")
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        read(text, DataType.STRING)


@pytest.mark.parametrize(
    ("expression", "expected"),
    [
        (
            node("binary", op="mul", children=(SUM_NODE, ONE)),
            Expression(kind="agg", name="sum", children=(AMOUNT,)),
        ),
        (node("measure_ref", name="Total"), Expression(kind="measure_ref", name="Total")),
    ],
)
def test_emitted_grammar_is_accepted(expression: dict[str, Any], expected: Expression) -> None:
    decoded = decode(response(expression))[0]
    assert decoded is not None
    assert expected in (decoded, *decoded.children)


@pytest.mark.parametrize(
    "expression",
    [
        node("binary", op="or", children=(ONE, ONE)),
        node("binary", op="add", children=(ONE,)),
        node("binary", op="add", children=(SUM_NODE, ONE)),
        node("unary", op="neg", children=(SUM_NODE,)),
        node("agg", name="median", children=(AMOUNT_NODE,)),
        node("agg", name="count", children=(AMOUNT_NODE,)),
        node("agg", name="count_distinct", children=(AMOUNT_NODE,)),
        node("agg", name="sum", distinct=True, children=(AMOUNT_NODE,)),
        node("agg", name="sum", children=(ONE,)),
        node("conditional", children=(ONE, ONE)),
        node("literal", value="1", data_type="integer"),
        node("literal", value=1, data_type="string"),
        node("literal", value=True, data_type="integer"),
        node("literal", value=2**63 - 1, data_type="integer"),
        node("literal", value={"a": 1}, data_type="integer"),
        node("literal", value=1, data_type="integer", name="x"),
        node("field_ref", name="Amount", children=(ONE,)),
        node("field_ref", name="Amount", entity="Other"),
        node("field_ref", name="total"),
        node("field_ref", name="Amount", value=1),
        node("measure_ref", name="Unknown"),
        node("measure_ref", name="Total", entity="Facts"),
        node("binary", op="eq", children=(SUM_NODE, node("literal"))),
        node("binary", op="eq", children=(AMOUNT_NODE, ONE)),
        node(
            "binary",
            op="concat",
            children=(node("literal", value="x", data_type="string"), node("literal")),
        ),
        node("binary", op="div", children=(ONE, node("literal", value=0, data_type="integer"))),
        node("opaque", name="dax", value="1"),
    ],
)
def test_forged_or_non_emitted_nodes_are_rejected(expression: dict[str, Any]) -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        decode(response(expression))


@pytest.mark.parametrize(
    "payload",
    [
        b'{"protocol":"dataviz.dax_lowering.v2","protocol":"dataviz.dax_lowering.v2","results":[]}',
        response(ONE).replace(b'"value": 1', b'"value": 1, "value": 2'),
        response(ONE).replace(b'"value": 1', b'"value": NaN'),
        response(ONE).replace(b'"value": 1', b'"value": Infinity'),
        response(node("literal", value=1.5, data_type="decimal")).replace(b"1.5", b"1e400"),
        response(ONE).replace(b"dataviz.dax_lowering.v2", b"dataviz.dax_lowering.v1"),
        "﻿".encode() + response(ONE),
    ],
)
def test_malformed_json_is_rejected(payload: bytes) -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        decode(payload)


def test_wide_forged_payload_stops_at_the_model_visit_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def wide(depth: int) -> dict[str, Any]:
        if depth == 0:
            return ONE
        return node("binary", op="add", children=(wide(depth - 1), wide(depth - 1)))

    tree = wide(4)
    payload = json.dumps(
        {"protocol": dax_engine.PROTOCOL, "results": [{"status": "ok", "expression": tree}] * 3},
        separators=(",", ":"),
    ).encode()
    assert len(payload) < dax_engine.MAX_OUTPUT_BYTES
    monkeypatch.setattr(dax_engine, "MAX_MODEL_VISITS", 93)
    assert len(dax_engine.parse_response(payload, 3)) == 3
    monkeypatch.setattr(dax_engine, "MAX_MODEL_VISITS", 92)
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        dax_engine.parse_response(payload, 3)
