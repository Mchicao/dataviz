from __future__ import annotations

import json
import logging
import os
import subprocess
import sys
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.runtime.errors import (
    OpaqueDAXExecutionUnavailableError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from core.compilers.powerbi import compile_powerbi_render_plan
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, RLSIntent, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi import dax_engine, ir_compiler
from core.importers.powerbi.ir_compiler import (
    _DaxUnmapped,
    _parse_expression,
    compile_powerbi_ast,
)
from core.rust_binary import workspace_binary

BINARY = (
    Path(os.environ["DATAVIZ_POWERBI_DAX_TEST_BINARY"])
    if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY")
    else workspace_binary("dataviz-dax-lowering")
)
REFERENCES = {
    ("facts", "amount"): Expression(kind="field_ref", entity="Facts", name="Amount"),
    ("owner's targets", "value"): Expression(
        kind="field_ref", entity="Owner's Targets", name="Value"
    ),
    ("strasse", "mass"): Expression(kind="field_ref", entity="Straße", name="Maß"),
    ("a[b", "c[d"): Expression(kind="field_ref", entity="a[b", name="c[d"),
    ("facts", "total"): Expression(kind="measure_ref", name="Total"),
}
MEASURES = {"total": "Total", "mass": "Maß"}
PARITY_CORPUS = [
    "0",
    "0001",
    "42",
    "1.25",
    ".5",
    "-3",
    "--3",
    "٠١.٥",
    "०४२",
    "TRUE",
    "false",
    "BLANK",
    "NULL",
    '"hello"',
    '"a""b"',
    '""',
    "[Amount]",
    "[total]",
    "[Maß]",
    "Facts[Amount]",
    "facts[amount]",
    "'Owner''s Targets'[Value]",
    "'STRASSE'[MASS]",
    "'a[b'[c[d]",
    "Facts[Total]",
    "SUM(Facts[Amount])",
    "average(Facts[Amount])",
    "AVG([Amount])",
    "MIN([Amount])",
    "MAX([Amount])",
    "1+2*3",
    "(1+2)*3",
    "9/3/2",
    "7-2-1",
    '"a"&"b"',
    "\t ( 2 + 3 ) \r\n * 4 ",
]


@pytest.fixture(autouse=True)
def default_python(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "python")


@pytest.fixture
def rust(monkeypatch: pytest.MonkeyPatch) -> Path:
    if not BINARY.is_file():
        if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY"):
            pytest.fail("The explicitly configured DAX test binary does not exist")
        pytest.skip("Prebuilt DAX executable is required; tests never build or install it")
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    monkeypatch.setenv(dax_engine.BINARY_ENV, str(BINARY))
    return BINARY


def oracle(text: str) -> Expression | None:
    try:
        return _parse_expression(text, MEASURES, REFERENCES, extensions=True)
    except (_DaxUnmapped, ValueError):
        return None


def source(calculation: str, *, measures: list[str] | None = None, raw: bool = False) -> SourceAST:
    field = SourceNode(
        node_id="amount",
        kind=NodeKind.FIELD,
        origin_tag="column",
        name="Amount",
        attributes={"tmdl_data_type": "double"},
    )
    calculated = SourceNode(
        node_id="calculated",
        kind=NodeKind.CALCULATION,
        origin_tag="calculated_column",
        name="Status",
        attributes={} if raw else {"expression": calculation},
        raw_payload={"expression": calculation} if raw else None,
    )
    metrics = tuple(
        SourceNode(
            node_id=f"metric{index}",
            kind=NodeKind.CALCULATION,
            origin_tag="measure",
            name=f"Metric{index}",
            attributes={"expression": formula},
        )
        for index, formula in enumerate(measures or [])
    )
    table = SourceNode(
        node_id="facts",
        kind=NodeKind.DATASOURCE,
        origin_tag="table",
        name="Facts",
        children=(field, calculated, *metrics),
    )
    return SourceAST(
        origin_kind=OriginKind.POWER_BI,
        root=SourceNode(
            node_id="root", kind=NodeKind.DOCUMENT, name="Synthetic", children=(table,)
        ),
    )


def evaluate(ast: SourceAST, records: list[dict[str, Any]], name: str = "Status") -> list[Any]:
    model = compile_powerbi_ast(ast)
    assert SemanticModel.from_dict(model.to_dict()) == model
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="field_ref", name=name))],
    )
    result = QueryExecutor(model=model).execute(query, Dataset.from_records("Facts", records))
    return [row[name] for row in result.rows]


def assert_calculated_unavailable(ast: SourceAST) -> OpaqueDAXExecutionUnavailableError:
    model = compile_powerbi_ast(ast)
    field = model.entities[0].fields[1]
    assert field.expression is not None and field.expression.kind == "opaque"
    request = QuerySpec("Facts", select=[SelectItem(Expression(kind="field_ref", name="Status"))])
    with pytest.raises(OpaqueDAXExecutionUnavailableError) as error:
        QueryExecutor(model).execute(
            request, Dataset.from_records("Facts", [{"Amount": 0, "Status": "shadow"}])
        )
    return error.value


def test_exact_canonical_parity(rust: Path) -> None:
    results = dax_engine.compile_batch(PARITY_CORPUS, MEASURES, REFERENCES, oracle)
    for text, actual in zip(PARITY_CORPUS, results, strict=True):
        expected = _parse_expression(text, MEASURES, REFERENCES, extensions=True)
        assert actual is not None, text
        canonical = dax_engine.canonical_expression(expected)
        assert dax_engine.canonical_expression(actual) == canonical, text


@pytest.mark.parametrize("mode", ["python", "rust"])
@pytest.mark.parametrize(
    ("formula", "expected"),
    [
        ("ISBLANK(Facts[Amount])", [True, False, False, False, False]),
        (
            'SWITCH(TRUE(), ISBLANK(Facts[Amount]), "missing", "present")',
            ["missing", "present", "present", "present", "present"],
        ),
        ("SWITCH(TRUE, ISBLANK([Amount]), 1, TRUE, 2, TRUE, 3, 4)", [1, 2, 2, 2, 2]),
        ('SWITCH(TRUE, ISBLANK([Amount]), "missing")', ["missing", None, None, None, None]),
        ('SWITCH(TRUE, TRUE, "first", ISBLANK([Amount]), "second", "last")', ["first"] * 5),
    ],
)
def test_independent_blank_and_switch_results(
    rust: Path, monkeypatch: pytest.MonkeyPatch, mode: str, formula: str, expected: list[Any]
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, mode)
    records = [{"Amount": value} for value in (None, 0, "", False, 9)]
    assert evaluate(source(formula), records) == expected


def test_real_cli_model_runtime_and_one_spawn(rust: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[tuple[list[str], dict[str, Any]]] = []
    actual_runner = dax_engine.run_bounded

    def record(command: list[str], **kwargs: Any) -> bytes:
        calls.append((command, kwargs))
        return actual_runner(command, **kwargs)

    monkeypatch.setattr(dax_engine, "run_bounded", record)
    ast = source(
        'SWITCH(TRUE, ISBLANK([Amount]), "missing", "present")',
        measures=["SUM(Facts[Amount])", "SUM(Facts[Amount])*2", "7+2*3"],
    )
    model = compile_powerbi_ast(ast)
    assert len(calls) == 1
    assert calls[0][0] == [str(rust)]
    assert len(json.loads(calls[0][1]["input_bytes"])["expressions"]) == 4
    assert model.entities[0].fields[1].expression is not None
    data = Dataset.from_records("Facts", [{"Amount": None}, {"Amount": 0}, {"Amount": 7}])
    executor = QueryExecutor(model=model)
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="field_ref", name="Status"))],
    )
    assert [row["Status"] for row in executor.execute(query, data).rows] == [
        "missing",
        "present",
        "present",
    ]
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="measure_ref", name="Metric1"))],
    )
    assert executor.execute(query, data).rows[0]["Metric1"] == 14
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="measure_ref", name="Metric2"))],
    )
    assert executor.execute(query, data).rows[0]["Metric2"] == 13
    assert len(calls) == 1


def test_switch_does_not_evaluate_later_conditions(
    rust: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    model = compile_powerbi_ast(source('SWITCH(TRUE, TRUE, "first", ISBLANK([Amount]), "second")'))
    executor = QueryExecutor(model=model)
    calls: list[str] = []
    original = executor._field_value

    def record(name: str, *args: Any, **kwargs: Any) -> Any:
        calls.append(name)
        return original(name, *args, **kwargs)

    monkeypatch.setattr(executor, "_field_value", record)
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="field_ref", name="Status"))],
    )
    result = executor.execute(query, Dataset.from_records("Facts", [{"Amount": None}]))
    assert result.rows[0]["Status"] == "first"
    assert calls == ["Status"]


def test_service_render_compiler_uses_the_same_batched_seam(
    rust: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = 0
    original = dax_engine.run_bounded

    def record(*args: Any, **kwargs: Any) -> bytes:
        nonlocal calls
        calls += 1
        return original(*args, **kwargs)

    monkeypatch.setattr(dax_engine, "run_bounded", record)
    compilation = compile_powerbi_render_plan(
        source("ISBLANK([Amount])", measures=["SUM(Facts[Amount])"])
    )
    assert compilation.semantic_model.entities[0].fields[1].expression is not None
    assert compilation.semantic_model.metrics[0].expression.kind == "agg"
    assert calls == 1


def test_rust_mode_replaces_instead_of_calling_python_parser(
    rust: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def forbidden(*args: Any, **kwargs: Any) -> Expression:
        raise AssertionError("Rust mode must not call the Python oracle")

    monkeypatch.setattr(ir_compiler, "_parse_expression", forbidden)
    model = compile_powerbi_ast(source("ISBLANK([Amount])", measures=["SUM(Facts[Amount])"]))
    assert model.entities[0].fields[1].expression is not None
    assert model.metrics[0].expression.kind == "agg"


def test_unsupported_semantics_are_not_approximated(rust: Path) -> None:
    formulas = [
        'SWITCH([Amount], 0, "zero", "other")',
        'SWITCH(TRUE, [Amount] = 0, "zero", "other")',
        'SWITCH(TRUE, [Amount] == 0, "zero", "other")',
        'SWITCH(TRUE, [Amount] IN {0}, "zero", "other")',
        'SWITCH(TRUE, TRUE, "text", 1)',
        "SWITCH(TRUE, TRUE, [Amount], 1)",
        "ISBLANK([Amount]+1)",
        "ISBLANK(SUM(Facts[Amount]))",
        'SWITCH("a", "A", 1, 2)',
        "DIVIDE(1, 2)",
        "COUNTROWS(1, 2)",
        "IF(TRUE, 1, 2)",
    ]
    results = dax_engine.compile_batch(formulas, MEASURES, REFERENCES, oracle)
    for formula, actual in zip(formulas, results, strict=True):
        assert oracle(formula) is None, formula
        assert actual is None, formula


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_calculated_unsupported_preserves_ast_and_fails_explicitly(
    rust: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, mode)
    formula = 'SWITCH([Amount], 0, "zero", "other")'
    ast = source(formula)
    before = ast.to_dict()
    error = assert_calculated_unavailable(ast)
    assert ast.to_dict() == before
    assert formula not in str(error)
    assert "Amount" not in str(error)


@pytest.mark.parametrize(
    "formula",
    [
        "[Amount]+1",
        "SUM(Facts[Amount])",
        "1/0",
        "[Metric0]",
    ],
)
def test_calculated_context_or_blank_mismatches_fail_closed(formula: str) -> None:
    assert_calculated_unavailable(source(formula, measures=["1"]))


def test_raw_calculated_formula_is_recovered_from_retained_ast(rust: Path) -> None:
    assert evaluate(source("ISBLANK([Amount])", raw=True), [{"Amount": None}, {"Amount": 0}]) == [
        True,
        False,
    ]


def test_unsupported_measure_is_still_whole_opaque(rust: Path) -> None:
    formula = "UNSUPPORTED(Facts[Amount])"
    model = compile_powerbi_ast(source("1", measures=[formula]))
    assert model.metrics[0].expression.kind == "opaque"
    assert model.metrics[0].expression.value == formula


@pytest.mark.parametrize("shadow", [False, True])
def test_calculated_rls_reference_remains_forbidden(rust: Path, shadow: bool) -> None:
    model = compile_powerbi_ast(source("ISBLANK([Amount])"))
    policy = RLSIntent(
        name="synthetic",
        entity="Facts",
        expression=Expression(
            kind="binary",
            op="eq",
            children=(
                Expression(kind="field_ref", name="Status", entity="Facts"),
                Expression(kind="literal", value=True),
            ),
        ),
    )
    model = replace(model, rls_intents=[policy])
    principal = Principal(
        id="synthetic",
        tenant_id="tenant",
        issuer="test",
        audiences=frozenset({"test"}),
        expires_at=datetime(2030, 1, 1, tzinfo=UTC),
    )
    records = [{"Amount": 0, "Status": True}] if shadow else [{"Amount": 0}]
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        QueryExecutor(model=model, principal=principal).execute(
            QuerySpec(from_datasource="Facts"), Dataset.from_records("Facts", records)
        )


def test_python_is_default_and_does_not_launch(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv(dax_engine.ENGINE_ENV)

    def forbidden(*args: Any, **kwargs: Any) -> bytes:
        raise AssertionError("Python mode must not launch")

    monkeypatch.setattr(dax_engine, "run_bounded", forbidden)
    assert evaluate(source("1+2"), [{"Amount": 7}]) == [3]
    assert dax_engine.configured_engine() == "python"


def test_shadow_is_python_authoritative_and_redacted(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "shadow")
    monkeypatch.setenv(dax_engine.BINARY_ENV, sys.executable)
    payload = {
        "protocol": dax_engine.PROTOCOL,
        "results": [{"status": "unsupported", "code": "unrepresentable"}],
    }
    monkeypatch.setattr(
        dax_engine, "run_bounded", lambda *args, **kwargs: json.dumps(payload).encode()
    )
    with caplog.at_level(logging.INFO):
        assert evaluate(source('"SyntheticSensitiveValue"'), [{"Amount": 0}]) == [
            "SyntheticSensitiveValue"
        ]
    assert caplog.records[-1].__dict__["differences"] == 1
    assert "SyntheticSensitiveValue" not in caplog.text


def test_shadow_failure_keeps_python_result(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "shadow")
    monkeypatch.delenv(dax_engine.BINARY_ENV, raising=False)
    assert evaluate(source("1"), [{"Amount": 0}]) == [1]


@pytest.mark.parametrize("path", ["", "relative.exe", "C:/missing/dax.exe"])
def test_rust_requires_absolute_existing_prebuilt_path(
    monkeypatch: pytest.MonkeyPatch, path: str
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    monkeypatch.setenv(dax_engine.BINARY_ENV, path)
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        compile_powerbi_ast(source("1"))


def test_malformed_and_expression_resource_rejection(rust: Path) -> None:
    formulas = [
        "",
        "1+",
        "SUM(",
        "[missing",
        "1 = 1",
        "UNSUPPORTED()",
        "-" * 33 + "1",
        "(" * 33 + "1" + ")" * 33,
        "+".join(["1"] * 66),
        "+".join(["1"] * 1025),
        '"' + "x" * 4097 + '"',
    ]
    results = dax_engine.compile_batch(formulas, MEASURES, REFERENCES, oracle)
    for formula, actual in zip(formulas, results, strict=True):
        assert oracle(formula) is None, formula
        assert actual is None, formula


@pytest.mark.parametrize(
    "payload",
    [
        b"not json",
        b"{}",
        b"[]",
        b'{"protocol":"wrong","results":[]}',
        b'{"protocol":"dataviz.dax_lowering.v1","results":[null]}',
        b"[" * 1000,
    ],
)
def test_malformed_output_is_sanitized(payload: bytes) -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        dax_engine.parse_response(payload, 1)


def test_formula_batch_and_output_budgets(monkeypatch: pytest.MonkeyPatch) -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="formula_limit"):
        dax_engine.compile_batch(["1" * (dax_engine.MAX_FORMULA_BYTES + 1)], {}, {}, oracle)
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    with pytest.raises(dax_engine.DaxEngineError, match="model_limit"):
        dax_engine.compile_batch(["1"] * (dax_engine.MAX_EXPRESSIONS + 1), {}, {}, oracle)
    with pytest.raises(dax_engine.DaxEngineError, match="output_limit"):
        dax_engine.parse_response(b" " * (dax_engine.MAX_OUTPUT_BYTES + 1), 1)


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_oversized_measure_stays_opaque_without_blocking_supported_metrics(
    rust: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, mode)
    formula = '"' + "x" * dax_engine.MAX_FORMULA_BYTES + '"'
    ast = source('"ok"', measures=[formula, "SUM(Facts[Amount])"])
    original = ast.to_dict()
    model = compile_powerbi_ast(ast)
    assert model.metrics[0].expression.kind == "opaque"
    assert model.metrics[0].expression.value == formula
    query = QuerySpec(
        from_datasource="Facts",
        select=[SelectItem(expression=Expression(kind="measure_ref", name="Metric1"))],
    )
    result = QueryExecutor(model=model).execute(
        query, Dataset.from_records("Facts", [{"Amount": 5}, {"Amount": 11}])
    )
    assert result.rows[0]["Metric1"] == 16
    assert_calculated_unavailable(source(formula))
    assert ast.to_dict() == original


def test_python_model_visit_limit(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(dax_engine, "MAX_MODEL_VISITS", 6)
    assert len(dax_engine.compile_batch(["1+1"] * 2, {}, {}, oracle)) == 2
    with pytest.raises(dax_engine.DaxEngineError, match="model_limit"):
        dax_engine.compile_batch(["1+1"] * 3, {}, {}, oracle)


def test_rust_model_visit_limit(rust: Path) -> None:
    balanced = "1"
    for _ in range(8):
        balanced = f"({balanced}+{balanced})"
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        dax_engine.compile_batch([balanced] * 129, {}, {}, oracle)


def test_reference_and_scalar_budgets() -> None:
    with pytest.raises(dax_engine.DaxEngineError, match="model_limit"):
        dax_engine.compile_batch(
            ["1"], {str(index): str(index) for index in range(8193)}, {}, oracle
        )
    with pytest.raises(dax_engine.DaxEngineError, match="scalar_limit"):
        dax_engine.compile_batch(["1"], {"x": "x" * 4097}, {}, oracle)


def test_input_budget_prevents_spawn(rust: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(dax_engine, "MAX_INPUT_BYTES", 32)

    def forbidden(*args: Any, **kwargs: Any) -> bytes:
        raise AssertionError("Oversized request must not launch")

    monkeypatch.setattr(dax_engine, "run_bounded", forbidden)
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        compile_powerbi_ast(source("1"))


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_ambiguous_identity_fails_closed(
    rust: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, mode)
    ast = source("ISBLANK([Amount])")
    table = ast.root.children[0]
    duplicate = replace(table.children[0], node_id="duplicate", name="amount")
    table = replace(table, children=(*table.children, duplicate))
    ast = replace(ast, root=replace(ast.root, children=(table,)))
    with pytest.raises(dax_engine.DaxEngineError, match="ambiguous_reference"):
        compile_powerbi_ast(ast)


def test_calculated_declared_type_conversion_is_unavailable() -> None:
    ast = source('SWITCH(TRUE, TRUE, "text", "fallback")')
    table = ast.root.children[0]
    column = table.children[1]
    column = replace(column, attributes={**column.attributes, "tmdl_data_type": "int64"})
    table = replace(table, children=(table.children[0], column))
    ast = replace(ast, root=replace(ast.root, children=(table,)))
    assert_calculated_unavailable(ast)


def test_calculated_constant_result_is_also_scalar_bounded() -> None:
    huge = "9" * 200 + ".0"
    assert_calculated_unavailable(source(f"{huge}*{huge}"))


def test_cli_rejects_invalid_request_without_echoing(rust: Path) -> None:
    result = subprocess.run(
        [str(rust)],
        input=b'{"SyntheticSensitiveReference":"value"}',
        capture_output=True,
        timeout=5,
        check=False,
    )
    assert result.returncode == 1
    assert result.stdout == b""
    assert result.stderr.strip() == b"dax_lowering_unavailable"


def test_cli_enforces_its_own_stdin_limit(rust: Path) -> None:
    result = subprocess.run(
        [str(rust)],
        input=b" " * (dax_engine.MAX_INPUT_BYTES + 1),
        capture_output=True,
        timeout=5,
        check=False,
    )
    assert result.returncode == 1
    assert result.stdout == b""
    assert result.stderr.strip() == b"dax_lowering_unavailable"


def test_cli_bounds_expanded_reference_output(rust: Path) -> None:
    formula = "SUM(F[X])"
    for _ in range(8):
        formula = f"({formula}*{formula})"
    reference = Expression(kind="field_ref", entity="F", name="x" * 4000)
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        dax_engine.compile_batch([formula] * 9, {}, {("f", "x"): reference}, oracle)
