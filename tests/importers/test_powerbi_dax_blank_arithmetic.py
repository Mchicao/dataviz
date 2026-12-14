from __future__ import annotations

import json
import logging
import os
from collections.abc import Callable, Sequence
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.rust_executor import RustQueryConfig
from core.compilers.pbip.dax import expression_to_dax
from core.contracts.dataset import Dataset
from core.contracts.provenance import OriginKind
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.powerbi import dax_engine
from core.importers.powerbi.ir_compiler import _DaxUnmapped, _parse_expression, compile_powerbi_ast
from core.rust_binary import workspace_binary

BINARY = (
    Path(os.environ["DATAVIZ_POWERBI_DAX_TEST_BINARY"])
    if os.environ.get("DATAVIZ_POWERBI_DAX_TEST_BINARY")
    else workspace_binary("dataviz-dax-lowering")
)
COLUMNS = {
    "Region": "string",
    "Revenue": "int64",
    "Cost": "int64",
    "Score": "double",
    "Price": "decimal",
    "Label": "string",
    "Active": "boolean",
    "Untyped": "unknown",
}
REFERENCES = {
    ("orders", name.casefold()): Expression(kind="field_ref", entity="Orders", name=name)
    for name in COLUMNS
}
GROSS_PROFIT = "(SUM('Orders'[Revenue]) - SUM('Orders'[Cost]))"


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


@pytest.fixture
def rust(monkeypatch: pytest.MonkeyPatch) -> Path:
    if not BINARY.is_file():
        pytest.skip("Prebuilt DAX executable is required; tests never build or install it")
    monkeypatch.setenv(dax_engine.BINARY_ENV, str(BINARY))
    return BINARY


def source(measures: dict[str, str]) -> SourceAST:
    columns = [
        SourceNode(
            node_id=f"column-{name}",
            kind=NodeKind.FIELD,
            origin_tag="column",
            name=name,
            attributes={"tmdl_data_type": data_type, "source_column": name},
        )
        for name, data_type in COLUMNS.items()
    ]
    calculations = [
        SourceNode(
            node_id=f"measure-{name}",
            kind=NodeKind.CALCULATION,
            origin_tag="measure",
            name=name,
            attributes={"expression": formula},
        )
        for name, formula in measures.items()
    ]
    table = SourceNode(
        node_id="orders",
        kind=NodeKind.DATASOURCE,
        origin_tag="table",
        name="Orders",
        children=(*columns, *calculations),
    )
    root = SourceNode(node_id="root", kind=NodeKind.DOCUMENT, name="Synthetic", children=(table,))
    return SourceAST(origin_kind=OriginKind.POWER_BI, root=root)


def metric(model: SemanticModel, name: str) -> Expression:
    return next(item.expression for item in model.metrics if item.name == name)


REGION = Expression(kind="field_ref", entity="Orders", name="Region")
EXCLUDED = {"Region": "Excluded", "Revenue": 999, "Cost": 999}


def value(
    model: SemanticModel, name: str, rows: Sequence[dict[str, Any]], region: str = "North"
) -> Any:
    query = QuerySpec(
        from_datasource="Orders",
        select=[SelectItem(Expression(kind="measure_ref", name=name), alias="value")],
        filters=[Predicate("eq", REGION, [region])],
    )
    data = Dataset.from_records("Orders", [*rows, EXCLUDED])
    return QueryExecutor(model=model).execute(query, data).rows[0]["value"]


def rows(*pairs: tuple[Any, Any]) -> list[dict[str, Any]]:
    return [{"Region": "North", "Revenue": revenue, "Cost": cost} for revenue, cost in pairs]


MATRIX = [
    (GROSS_PROFIT, [], None),
    (GROSS_PROFIT, rows((None, None)), None),
    (GROSS_PROFIT, rows((5, None)), 5),
    (GROSS_PROFIT, rows((None, 7)), -7),
    (GROSS_PROFIT, rows((5, 7)), -2),
    (GROSS_PROFIT, rows((0, 0)), 0),
    (GROSS_PROFIT, rows((0, None)), 0),
    (GROSS_PROFIT, rows((None, 0)), 0),
    (GROSS_PROFIT, rows((-3, None), (None, -4)), 1),
    ("SUM(Orders[Revenue]) + SUM(Orders[Cost])", [], None),
    ("SUM(Orders[Revenue]) + SUM(Orders[Cost])", rows((None, 7)), 7),
    ("SUM(Orders[Revenue]) + SUM(Orders[Cost])", rows((-2, 2)), 0),
    ("SUM(Orders[Revenue]) + 1", [], 1),
    ("SUM(Orders[Revenue]) + 1", rows((4, None)), 5),
    ("SUM(Orders[Revenue]) + 1", rows((Decimal("2.5"), None)), Decimal("3.5")),
    ("SUM(Orders[Revenue]) - SUM(Orders[Cost])", rows((Decimal("2.5"), 1)), Decimal("1.5")),
    ("1 - SUM(Orders[Cost])", [], 1),
    ("1 - SUM(Orders[Cost])", rows((None, 4)), -3),
    ("BLANK() - SUM(Orders[Cost])", [], None),
    ("BLANK() - SUM(Orders[Cost])", rows((None, 4)), -4),
    ("BLANK() - SUM(Orders[Cost])", rows((None, 0)), 0),
    ("SUM(Orders[Revenue]) - BLANK()", [], None),
    ("SUM(Orders[Revenue]) - BLANK()", rows((3, None)), 3),
    ("BLANK() - 4", rows((1, 1)), -4),
    ("BLANK() + BLANK()", rows((1, 1)), None),
    ("BLANK() - BLANK()", rows((1, 1)), None),
    ("SUM(Orders[Revenue]) - SUM(Orders[Cost]) - SUM(Orders[Revenue])", [], None),
    ("SUM(Orders[Revenue]) - SUM(Orders[Cost]) - SUM(Orders[Revenue])", rows((None, 2)), -2),
    ("SUM(Orders[Revenue]) - (SUM(Orders[Cost]) - SUM(Orders[Revenue]))", rows((3, None)), 6),
    ("(SUM(Orders[Revenue]) - SUM(Orders[Cost])) * 2", [], None),
    ("(SUM(Orders[Revenue]) - SUM(Orders[Cost])) * 2", rows((5, None)), 10),
]


FORMULAS = {formula: f"M{index}" for index, (formula, _, _) in enumerate(MATRIX)}


def test_documented_blank_arithmetic_results(engine: str) -> None:
    model = compile_powerbi_ast(source({name: formula for formula, name in FORMULAS.items()}))
    for formula, data, expected in MATRIX:
        actual = value(model, FORMULAS[formula], data)
        assert actual == expected and type(actual) is type(expected), (formula, data)


def test_filtered_aggregates_keep_exact_blank_and_zero_states(engine: str) -> None:
    model = compile_powerbi_ast(source({"GrossProfit": GROSS_PROFIT}))
    data = [
        {"Region": "North", "Revenue": None, "Cost": 3},
        {"Region": "South", "Revenue": 10, "Cost": None},
        {"Region": "East", "Revenue": 4, "Cost": 4},
        {"Region": "West", "Revenue": None, "Cost": None},
    ]
    expected = {"North": -3, "South": 10, "East": 0, "West": None, "Missing": None}
    for name, result in expected.items():
        actual = value(model, "GrossProfit", data, name)
        assert actual == result and type(actual) is type(result)


def test_decimal_zero_is_a_value_not_blank(engine: str) -> None:
    model = compile_powerbi_ast(source({"GrossProfit": GROSS_PROFIT}))
    actual = value(model, "GrossProfit", rows((Decimal("0"), None)))
    assert actual == 0 and type(actual) is Decimal


COUNTS = {
    "Sales": "COUNT(Orders[Revenue])",
    "MissingSales": "COUNTBLANK(Orders[Revenue])",
    "Labels": "COUNT(Orders[Label])",
    "MissingLabels": "countblank('orders'[LABEL])",
    "MissingFlags": "COUNTBLANK(Orders[Active])",
    "Flags": "COUNTA(Orders[Active])",
}
UNSUPPORTED_COUNTS = {
    "Boolean": "COUNT(Orders[Active])",
    "Unknown": "COUNT(Orders[Untyped])",
    "MissingUnknown": "COUNTBLANK(Orders[Untyped])",
    "Measure": "COUNTBLANK([Sales])",
}


def test_count_lowering_parity(
    rust: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    ast = source(COUNTS | UNSUPPORTED_COUNTS)
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "python")
    expected = compile_powerbi_ast(ast)
    for name in COUNTS:
        assert metric(expected, name).kind == "agg"
    for name in UNSUPPORTED_COUNTS:
        assert metric(expected, name).kind == "opaque"
    for mode in ("shadow", "rust"):
        monkeypatch.setenv(dax_engine.ENGINE_ENV, mode)
        with caplog.at_level(logging.INFO, logger=dax_engine.__name__):
            actual = compile_powerbi_ast(ast)
        assert actual.to_dict() == expected.to_dict()
    shadow = [r for r in caplog.records if r.msg == "powerbi_dax_shadow"]
    assert [vars(r)["differences"] for r in shadow] == [0]


@pytest.mark.parametrize("runtime", ["python", "duckdb", "rust"])
def test_count_values_across_runtimes(
    runtime: str, monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "python")
    model = compile_powerbi_ast(source(COUNTS | UNSUPPORTED_COUNTS))
    for name, formula in UNSUPPORTED_COUNTS.items():
        assert metric(model, name).kind == "opaque" and metric(model, name).value == formula
    data = Dataset.from_records(
        "Orders",
        [
            {"Region": "Mixed", "Revenue": 0, "Label": "", "Active": False},
            {"Region": "Mixed", "Revenue": -2, "Label": " ", "Active": True},
            {"Region": "Mixed", "Revenue": None, "Label": None, "Active": None},
            {"Region": "Present", "Revenue": 0, "Label": "A", "Active": False},
            {"Region": "Blank", "Revenue": None, "Label": None, "Active": None},
        ],
    )
    executor = QueryExecutor(model=model)
    db = None
    if runtime == "duckdb":
        from apps.dataviz_service.runtime.duckdb_executor import DuckDBQueryExecutor
        from apps.dataviz_service.storage.backend import InMemoryObjectBackend
        from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage

        storage = DatasetSnapshotStorage(
            InMemoryObjectBackend(), staging_directory=tmp_path / "staging"
        )
        snapshot = storage.prepare("synthetic", "Orders", data)
        db = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    elif runtime == "rust":
        binary = workspace_binary("dataviz-query-runtime")
        if not binary.is_file():
            pytest.skip("Prebuilt dataviz-query-runtime is required")
        executor._rust_config = RustQueryConfig(mode="rust", binary=binary)
    else:
        executor._rust_config = RustQueryConfig(mode="python")
    expected = {
        "Mixed": (2, 1, 2, 2, 1, 2),
        "Present": (1, None, 1, None, None, 1),
        "Blank": (None, 1, None, 1, 1, None),
        "Empty": (None,) * len(COUNTS),
    }
    select = [SelectItem(Expression(kind="measure_ref", name=k), alias=k) for k in COUNTS]
    try:
        for region, values in expected.items():
            query = QuerySpec(
                from_datasource="Orders",
                select=select,
                filters=[Predicate("eq", REGION, [region])],
            )
            result = (
                executor.execute(query, data)
                if db is None
                else db.execute_snapshot(
                    tenant_id="synthetic",
                    version_id="v1",
                    query=query,
                    model=model,
                    principal=None,
                    rls_roles=frozenset(),
                    storage=storage,
                    manifest=snapshot.manifest,
                    dataset_name="Orders",
                )
            )
            assert result.rows == (dict(zip(COUNTS, values, strict=True)),), region
            assert all(v is None or type(v) is int for v in result.rows[0].values())
    finally:
        if db is not None:
            db.close()


def test_nested_measure_references_are_verified_transitively(engine: str) -> None:
    model = compile_powerbi_ast(
        source(
            {
                "Revenue Total": "SUM(Orders[Revenue])",
                "Cost Total": "SUM(Orders[Cost])",
                "Profit": "[Revenue Total] - [Cost Total]",
                "Profit Plus": "[Profit] + 1",
                "Alias": "[Profit]",
                "Via Alias": "[Alias] - [Cost Total]",
            }
        )
    )
    for name in ("Profit", "Profit Plus", "Via Alias"):
        assert metric(model, name).kind != "opaque"
    assert value(model, "Profit", []) is None
    assert value(model, "Profit Plus", []) == 1
    assert value(model, "Profit", rows((None, 4))) == -4
    assert value(model, "Via Alias", rows((None, 4))) == -8


@pytest.mark.parametrize(
    "measures",
    [
        {"M": "SUM(Orders[Score]) - SUM(Orders[Cost])"},
        {"M": "SUM(Orders[Price]) + 1"},
        {"M": "SUM(Orders[Label]) - 1"},
        {"M": "MIN(Orders[Revenue]) - 1"},
        {"M": "SUM(Orders[Revenue]) + 1.5"},
        {"M": "AVERAGE(Orders[Revenue]) - SUM(Orders[Cost])"},
        {"Scaled": "SUM(Orders[Revenue])*1.5", "M": "[Scaled] - SUM(Orders[Cost])"},
        {"Mean": "AVERAGE(Orders[Revenue])", "M": "[Mean] + 1"},
        {"Text": '"x"', "M": "[Text] - SUM(Orders[Cost])"},
        {"Max": "MAX(Orders[Revenue])", "M": "[Max] + 1"},
        {"Unsupported": "CALCULATE(SUM(Orders[Revenue]))", "M": "[Unsupported] - 1"},
        {"Double": "SUM(Orders[Score])*2", "M": "[Double] - SUM(Orders[Cost])"},
        {"A": "[M] + 1", "M": "[A] - 1"},
        {"M": "[M] + 1"},
    ],
)
def test_non_numeric_or_unverified_operands_stay_opaque(
    engine: str, measures: dict[str, str]
) -> None:
    ast = source(measures)
    original = ast.to_dict()
    model = compile_powerbi_ast(ast)
    expression = metric(model, "M")
    assert expression.kind == "opaque"
    assert expression.value == measures["M"]
    assert ast.to_dict() == original


def test_other_unproven_shapes_remain_opaque(engine: str) -> None:
    formulas = [
        "-SUM(Orders[Revenue])",
        "(SUM(Orders[Revenue]) + 1) * 2",
        "SUM(Orders[Revenue]) / 2",
        '"x" & SUM(Orders[Revenue])',
        "TRUE + SUM(Orders[Revenue])",
        "[Revenue] + 1",
    ]
    model = compile_powerbi_ast(source({f"M{i}": formula for i, formula in enumerate(formulas)}))
    for i, formula in enumerate(formulas):
        expression = metric(model, f"M{i}")
        assert expression.kind == "opaque", formula
        assert expression.value == formula


def test_reexported_dax_is_the_equivalent_isblank_form() -> None:
    model = compile_powerbi_ast(source({"GrossProfit": GROSS_PROFIT}))
    assert expression_to_dax(metric(model, "GrossProfit"))[0] == (
        "IF(ISBLANK(SUM('Orders'[Revenue])), "
        "IF(ISBLANK(SUM('Orders'[Cost])), BLANK(), (0 - SUM('Orders'[Cost]))), "
        "(SUM('Orders'[Revenue]) - IF(ISBLANK(SUM('Orders'[Cost])), 0, SUM('Orders'[Cost]))))"
    )


def chain(terms: int) -> str:
    return " - ".join(["SUM(Orders[Revenue])"] * terms)


def oracle(text: str) -> Expression | None:
    try:
        return _parse_expression(text, {"m": "M"}, REFERENCES, extensions=True)
    except _DaxUnmapped:
        return None


PARITY = [
    *FORMULAS,
    "[M] - SUM(Orders[Cost])",
    "SUM(Orders[Revenue]) + 1.5",
    "AVERAGE(Orders[Revenue]) - SUM(Orders[Cost])",
    "1 - [M]",
    "BLANK() + [M]",
    chain(9),
    chain(10),
    "-SUM(Orders[Revenue])",
    "(SUM(Orders[Revenue]) + 1) * 2",
]


def test_python_and_rust_emit_identical_trees(rust: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    expected = [oracle(text) for text in PARITY]
    actual = dax_engine.compile_batch(PARITY, {"m": "M"}, REFERENCES, oracle)
    assert actual == expected
    assert [None if item is None else dax_engine.canonical_expression(item) for item in actual] == [
        None if item is None else dax_engine.canonical_expression(item) for item in expected
    ]
    assert expected[PARITY.index(chain(9))] is not None
    assert expected[PARITY.index(chain(10))] is None


def test_amplified_output_is_a_resource_failure_not_unsupported(
    rust: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    long = "x" * dax_engine.MAX_SCALAR_BYTES
    references = {("orders", "revenue"): Expression(kind="field_ref", entity=long, name=long)}
    monkeypatch.setenv(dax_engine.ENGINE_ENV, "rust")
    with pytest.raises(dax_engine.DaxEngineError, match="rust_unavailable"):
        dax_engine.compile_batch([chain(9)], {}, references, lambda text: None)


def test_cross_measure_expansion_is_budgeted(engine: str) -> None:
    measures = {"M0": "SUM(Orders[Revenue]) - SUM(Orders[Cost])"}
    for index in range(1, 6):
        measures[f"M{index}"] = f"[M{index - 1}] - [M{index - 1}]"
    model = compile_powerbi_ast(source(measures))
    kinds = [metric(model, f"M{index}").kind for index in range(6)]
    assert kinds == ["conditional"] * 4 + ["opaque"] * 2
    assert value(model, "M3", rows((5, 2))) == 0


def emitted() -> dict[str, Any]:
    expression = _parse_expression(GROSS_PROFIT, {}, REFERENCES, extensions=True)
    return json.loads(dax_engine.canonical_expression(expression))


def zero_as(value: Any, data_type: str) -> Callable[[dict[str, Any]], None]:
    def mutate(tree: dict[str, Any]) -> None:
        tree["children"][2]["children"][1]["children"][1].update(value=value, data_type=data_type)

    return mutate


def swap(tree: dict[str, Any]) -> None:
    tree["children"][1], tree["children"][2] = tree["children"][2], tree["children"][1]


def set_at(path: Sequence[int], key: str, replacement: Any) -> Callable[[dict[str, Any]], None]:
    def mutate(tree: dict[str, Any]) -> None:
        target = tree
        for index in path:
            target = target["children"][index]
        target[key] = replacement

    return mutate


def replace_at(path: Sequence[int], node: dict[str, Any]) -> Callable[[dict[str, Any]], None]:
    def mutate(tree: dict[str, Any]) -> None:
        target = tree
        for index in path[:-1]:
            target = target["children"][index]
        target["children"][path[-1]] = node

    return mutate


MEASURE_NODE = {
    "kind": "measure_ref",
    "value": None,
    "data_type": "unknown",
    "name": "M",
    "entity": "",
    "op": "",
    "distinct": False,
    "children": [],
}
ZERO_NODE = {**MEASURE_NODE, "kind": "literal", "value": 0, "data_type": "integer", "name": ""}


@pytest.mark.parametrize(
    "mutate",
    [
        zero_as(0.0, "decimal"),
        zero_as(False, "boolean"),
        zero_as(1, "integer"),
        swap,
        set_at([2], "op", "add"),
        set_at([2, 0], "name", "avg"),
        set_at([1, 2, 1], "name", "avg"),
        replace_at([1, 1], ZERO_NODE),
        replace_at([2, 1], MEASURE_NODE),
        replace_at([0, 0], MEASURE_NODE),
    ],
)
def test_forged_template_variants_fail_the_strict_decoder(
    mutate: Callable[[dict[str, Any]], None],
) -> None:
    tree = emitted()
    mutate(tree)
    payload = json.dumps(
        {"protocol": dax_engine.PROTOCOL, "results": [{"status": "ok", "expression": tree}]}
    ).encode()
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        dax_engine.parse_response(payload, 1, measures={"m": "M"}, references=REFERENCES)


def test_emitted_template_and_duplicate_keys_through_the_decoder() -> None:
    payload = json.dumps(
        {"protocol": dax_engine.PROTOCOL, "results": [{"status": "ok", "expression": emitted()}]}
    ).encode()
    decoded = dax_engine.parse_response(payload, 1, references=REFERENCES)[0]
    assert decoded is not None and dax_engine.classify_lowered(decoded) == "numeric_or_blank"
    duplicated = payload.replace(b'"op": "sub"', b'"op": "sub", "op": "sub"', 1)
    assert duplicated != payload
    with pytest.raises(dax_engine.DaxEngineError, match="invalid_output"):
        dax_engine.parse_response(duplicated, 1, references=REFERENCES)
