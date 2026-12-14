from __future__ import annotations

import copy
import itertools
import json
import logging
import math
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from typing import Any

import pytest

from core.compilers import ast_render_plan as source
from core.compilers import rust_source_semantic as native
from core.contracts.semantic_ir import DataType, Expression
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.rust_binary import workspace_binary

BINARY = workspace_binary("dataviz-source-semantic").resolve()
_ids = itertools.count()


def _node(kind: NodeKind, name: str, **attributes: Any) -> SourceNode:
    return SourceNode(str(next(_ids)), kind, name=name, attributes=attributes)


def _ds(name: str, *children: SourceNode) -> SourceNode:
    return replace(_node(NodeKind.DATASOURCE, name), children=children)


def _ast(*datasources: SourceNode) -> SourceAST:
    return SourceAST(root=replace(_node(NodeKind.DOCUMENT, "分析 Á"), children=datasources))


def _set(name: str, target: str = "c", members: Any = (), raw: Any = None) -> SourceNode:
    return replace(
        _node(NodeKind.PARAMETER, name, set_target=target, default_members=members),
        origin_tag="set",
        raw_payload=raw,
    )


def _sample() -> SourceAST:
    return _ast(
        _ds(
            "[数据]",
            _node(NodeKind.FIELD, "[x]", datatype="integer", role="measure"),
            _node(NodeKind.FIELD, "[c]", datatype="string"),
            _node(NodeKind.CALCULATION, "D", formula="[c]", role="dimension", datatype="string"),
            _node(NodeKind.CALCULATION, "M", formula="[x] + 1", datatype="real"),
            _node(NodeKind.CALCULATION, "R", formula="SUM([M])", datatype="real"),
        )
    )


@pytest.fixture
def rust(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline source-semantic worker first"
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_BINARY", str(BINARY))


def _no_oracle(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError("native mode called the Python semantic oracle")


def test_public_compile_performs_native_semantics(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    result = source.compile_source_ast(_sample()).semantic_model
    assert result.name == "分析 Á"
    assert result.schema_version == "2.0.0"
    assert result.description == "Compiled directly from Tableau SourceAST."
    assert [entity.name for entity in result.entities] == ["数据"]
    assert [item.name for item in result.entities[0].fields] == ["x", "c", "D"]
    assert result.entities[0].fields[0].source_column == "x"
    assert result.entities[0].fields[2].source_column == ""
    assert result.entities[0].fields[2].expression == Expression(
        kind="field_ref", name="c", data_type=DataType.STRING
    )
    assert [(metric.name, metric.entity) for metric in result.metrics] == [
        ("x", "数据"),
        ("M", "数据"),
        ("R", "数据"),
    ]
    assert result.metrics[0].expression.children[0].kind == "field_ref"
    arithmetic = result.metrics[1].expression.children[0]
    assert arithmetic.kind == "binary" and arithmetic.data_type is DataType.UNKNOWN
    assert arithmetic.children[0] == Expression(
        kind="measure_ref", name="x", data_type=DataType.INTEGER
    )
    assert arithmetic.children[1] == Expression(kind="literal", value=1, data_type=DataType.INTEGER)
    assert result.metrics[2].expression.children[0] == Expression(
        kind="measure_ref", name="M", data_type=DataType.DECIMAL
    )


def test_type_aliases(rust: None) -> None:
    cases = [
        ("bool", "boolean"),
        ("BOOLEAN", "boolean"),
        ("date", "date"),
        ("datetime", "datetime"),
        ("int", "integer"),
        ("integer", "integer"),
        ("real", "decimal"),
        ("float", "decimal"),
        ("double", "decimal"),
        ("number", "decimal"),
        ("string", "string"),
        ("variant", "unknown"),
    ]
    fields = [_node(NodeKind.FIELD, raw, datatype=raw) for raw, _ in cases]
    model = source.compile_source_ast(_ast(_ds("e", *fields))).semantic_model
    assert [(field.name, field.data_type.value) for field in model.entities[0].fields] == cases


def test_default_aggregate(rust: None) -> None:
    cases = [
        (" average ", "avg"),
        ("AVG", "avg"),
        ("count", "count"),
        ("countd", "count_distinct"),
        ("count distinct", "count_distinct"),
        ("median", "median"),
        ("minimum", "min"),
        ("maximum", "max"),
        ("bogus", "sum"),
        (None, "sum"),
    ]
    fields = [
        _node(NodeKind.FIELD, f"field{i}", role="measure", aggregation=raw)
        for i, (raw, _) in enumerate(cases)
    ]
    model = source.compile_source_ast(_ast(_ds("e", *fields))).semantic_model
    assert [metric.expression.name for metric in model.metrics] == [name for _, name in cases]


def test_parameter_defaults(rust: None) -> None:
    cases = [
        (None, None),
        (False, None),
        (0, None),
        (0.0, None),
        ("", None),
        ("  ", None),
        ("0", 0),
        ("FALSE", False),
        ("1.0", 1.0),
        ("'文字'", "文字"),
        ("[missing]", "[missing]"),
        ("INVALID(", "INVALID("),
        ("-0.0", -0.0),
        (str(10**120), 10**120),
    ]
    parameters = [
        _node(NodeKind.PARAMETER, f"p{i}", datatype="real", value=value)
        for i, (value, _) in enumerate(cases)
    ]
    model = source.compile_source_ast(_ast(_ds("p", *parameters))).semantic_model
    for parameter, (_, expected) in zip(model.parameters, cases, strict=True):
        actual = parameter.default_value
        assert type(actual) is type(expected) and actual == expected
        if isinstance(actual, float) and isinstance(expected, float):
            assert actual.hex() == expected.hex()


def test_group_window_and_exact_values(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    mapping = {10**120: "large", -0.0: False, "雪": 1.0, "minus": -0.0}
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "c", datatype="string"),
            _node(
                NodeKind.CALCULATION, "G", role="dimension", group_source="c", group_mapping=mapping
            ),
            _node(
                NodeKind.CALCULATION,
                "W",
                formula="WINDOW_SUM(SUM([c]))",
                table_calc={"order_fields": ["c"], "ordering_type": "Rows"},
            ),
        )
    )
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    model = source.compile_source_ast(ast).semantic_model
    grouped = model.entities[0].fields[1].expression
    assert grouped is not None and grouped.kind == "lookup_map"
    assert native._same(grouped.value, mapping)
    assert model.metrics[0].expression.value == {"order_fields": ["c"], "ordering_type": "Rows"}


@pytest.mark.parametrize(
    "raw,dynamic",
    [
        (None, False),
        ({"attrib": {"function": "union"}, "children": []}, False),
        ({"attrib": {}, "children": [{"attrib": {"function": "EnD"}}]}, True),
    ],
)
def test_fixed_empty_dynamic_sets(
    rust: None, raw: Any, dynamic: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "c", datatype="string"),
            _set("S", raw=raw),
            _node(NodeKind.CALCULATION, "D", formula="[S]", role="dimension", datatype="bool"),
        )
    )
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    model = source.compile_source_ast(ast).semantic_model
    assert model.parameters[0].is_set and model.parameters[0].data_type is DataType.STRING
    assert (
        model.parameters[0].default_value is None
        if dynamic
        else model.parameters[0].default_value == ()
    )
    expression = model.entities[0].fields[1].expression
    assert expression is not None and expression.kind == "set_membership"
    assert expression.entity == "c" and expression.data_type is DataType.BOOLEAN
    assert expression.value is None if dynamic else expression.value == ()


def test_set_members_preserve_scalar_identities(rust: None) -> None:
    members = (10**120, True, 1, 1.0, -0.0, "雪", None)
    model = source.compile_source_ast(
        _ast(_ds("e", _node(NodeKind.FIELD, "c"), _set("S", members=members)))
    ).semantic_model
    actual = model.parameters[0].default_value
    assert native._same(actual, members)
    assert isinstance(actual, tuple) and isinstance(actual[4], float)
    assert math.copysign(1, actual[4]) == -1


def test_collisions_order_technical_unsupported_security(rust: None) -> None:
    ast = _ast(
        _ds(
            "[a]",
            _node(NodeKind.FIELD, "x", datatype="int", role="measure"),
            _node(NodeKind.FIELD, "__tableau_internal_object_id__T", role="measure"),
            _node(NodeKind.CALCULATION, "skip", formula="SCRIPT_REAL('x')"),
            _node(NodeKind.PARAMETER, "P", value="1"),
            _node(NodeKind.PARAMETER, "secret", security_policy=True, value=object()),
        ),
        _ds(
            "b",
            _node(NodeKind.FIELD, "x", datatype="string", role="measure"),
            _node(NodeKind.CALCULATION, "x", formula=""),
            _node(NodeKind.PARAMETER, "P", value="2"),
        ),
        _ds("unsupported", _node(NodeKind.CALCULATION, "bad", formula="RAWSQL_REAL('x')")),
    )
    model = source.compile_source_ast(ast).semantic_model
    assert [item.name for item in model.entities] == ["a", "b", "unsupported"]
    assert [item.name for item in model.metrics] == ["x"]
    assert model.metrics[0].entity == "a"
    assert model.metrics[0].expression.children[0].data_type is DataType.UNKNOWN
    assert [(item.name, item.default_value) for item in model.parameters] == [("P", 1)]
    assert model.entities[2].fields == []


def test_repeated_dimension_is_not_marked_seen(rust: None) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x"),
            _node(NodeKind.CALCULATION, "D", formula="[x]", role="dimension"),
            _node(NodeKind.CALCULATION, "D", formula="[x]", role="dimension"),
        )
    )
    with pytest.raises(ValueError, match="duplicate field"):
        source.compile_source_ast(ast)


def test_repeated_datasource_names_preserve_canonical_error(rust: None) -> None:
    ast = _ast(_ds("e", _node(NodeKind.FIELD, "a")), _ds("[e]", _node(NodeKind.FIELD, "b")))
    with pytest.raises(ValueError, match="duplicate entity"):
        source.compile_source_ast(ast)


def test_supported_empty_calculation_preserves_failure(rust: None) -> None:
    with pytest.raises(RuntimeError, match="calculation 'C' is supported but failed to compile"):
        source.compile_source_ast(_ast(_ds("e", _node(NodeKind.CALCULATION, "C", formula=""))))


def test_sets_resolve_last_definition_but_parameters_keep_first_order(rust: None) -> None:
    ast = _ast(
        _ds(
            "a",
            _node(NodeKind.FIELD, "a", datatype="int"),
            _set("S", "a", (1,)),
            _node(NodeKind.CALCULATION, "D", formula="[S]", role="dimension"),
        ),
        _ds(
            "b",
            _node(NodeKind.FIELD, "b", datatype="string"),
            _set("S", "b", ("雪",)),
            _node(NodeKind.PARAMETER, "P", value="2"),
        ),
    )
    model = source.compile_source_ast(ast).semantic_model
    assert [item.name for item in model.parameters] == ["S", "P"]
    assert model.parameters[0].default_value == ("雪",)
    assert model.parameters[0].data_type is DataType.STRING
    expression = model.entities[0].fields[1].expression
    assert expression is not None and expression.entity == "b" and expression.value == ("雪",)


def test_invalid_group_formula_stays_unsupported(rust: None) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x"),
            _node(
                NodeKind.CALCULATION,
                "G",
                formula="SCRIPT_REAL('x')",
                group_source="x",
                group_mapping={"a": "b"},
            ),
        )
    )
    assert source.compile_source_ast(ast).semantic_model.metrics == []


def test_unknown_only_annotation_and_entity_context(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    parse = source.parse_tableau_formula
    proofs = {
        "QUALIFIED": Expression(kind="field_ref", name="x", entity="a"),
        "KNOWN": Expression(kind="literal", value=1, data_type=DataType.DECIMAL),
        "BOOL": Expression(kind="literal", value=True),
        "PREF": Expression(kind="parameter_ref", name="P"),
    }
    monkeypatch.setattr(
        source,
        "parse_tableau_formula",
        lambda formula: proofs[formula] if formula in proofs else parse(formula),
    )
    ast = _ast(
        _ds(
            "a",
            _node(NodeKind.FIELD, "x", datatype="int"),
            *(_node(NodeKind.CALCULATION, name, formula=name, role="dimension") for name in proofs),
            _node(NodeKind.PARAMETER, "P", datatype="bool", value="TRUE"),
        ),
        _ds("b", _node(NodeKind.FIELD, "x", datatype="string")),
    )
    fields = source.compile_source_ast(ast).semantic_model.entities[0].fields
    assert [item.expression.data_type for item in fields[1:] if item.expression] == [
        DataType.INTEGER,
        DataType.DECIMAL,
        DataType.BOOLEAN,
        DataType.BOOLEAN,
    ]


def test_single_semantic_rpc_and_native_formula_composition(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    formula_binary = workspace_binary("dataviz-tableau-formula").resolve()
    if not formula_binary.is_file():
        pytest.skip("Native formula composition awaits the independently built parser")
    from core.compilers import tableau_formula

    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(formula_binary))
    monkeypatch.setattr(tableau_formula, "_parse_python", _no_oracle)
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    invoke = native._invoke
    calls = []

    def counted(payload: bytes, deadline: float) -> bytes:
        calls.append(payload)
        return invoke(payload, deadline)

    monkeypatch.setattr(native, "_invoke", counted)
    assert [item.name for item in source.compile_source_ast(_sample()).semantic_model.metrics] == [
        "x",
        "M",
        "R",
    ]
    assert len(calls) == 1


def test_forged_zero_sign_and_mapping_key_type_are_rejected(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x"),
            _node(
                NodeKind.CALCULATION,
                "G",
                group_source="x",
                group_mapping={-0.0: -0.0},
                role="dimension",
            ),
        )
    )
    request, _ = native._request(source._build_view(ast), ast, time.monotonic() + 5)
    response = json.loads(native._invoke(json.dumps(request).encode(), time.monotonic() + 5))
    entry = response["model"]["entities"][0]["fields"][1]["expression"]["value"][1][0]
    for index, forged in [(0, ["integer", "0"]), (1, ["decimal", "0.0"])]:
        modified = copy.deepcopy(response)
        modified["model"]["entities"][0]["fields"][1]["expression"]["value"][1][0][index] = forged
        monkeypatch.setattr(
            native, "_invoke", lambda *_, output=modified: json.dumps(output).encode()
        )
        with pytest.raises(native.RustSourceSemanticError, match="disagrees"):
            source.compile_source_ast(ast)
    assert entry == [["decimal", "-0.0"], ["decimal", "-0.0"]]


def test_forged_unselected_error_is_rejected(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x", role="measure"),
            _node(NodeKind.CALCULATION, "x", formula=""),
        )
    )
    monkeypatch.setattr(
        native,
        "_invoke",
        lambda *_: json.dumps(
            {"protocol": native.PROTOCOL, "status": "calculation_error", "index": 2}
        ).encode(),
    )
    with pytest.raises(native.RustSourceSemanticError, match="rejected|disagrees"):
        source.compile_source_ast(ast)


def test_parsed_big_integer_admission_precedes_wire_encoding(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _ast(_ds("e", _node(NodeKind.PARAMETER, "P", value="1" + "0" * 1100)))
    monkeypatch.setattr(native.json, "dumps", _no_oracle)
    monkeypatch.setattr(native.subprocess, "Popen", _no_oracle)
    with pytest.raises(native.RustSourceSemanticError, match="integer budget"):
        native.compile_native(source._build_view(ast), ast)


def test_dependency_depth_admission(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x"),
            *(
                _node(
                    NodeKind.CALCULATION,
                    f"M{index}",
                    formula=f"[M{index + 1}]" if index < 26 else "[x]",
                )
                for index in range(27)
            ),
        )
    )
    monkeypatch.setattr(native.json, "dumps", _no_oracle)
    monkeypatch.setattr(native.subprocess, "Popen", _no_oracle)
    monkeypatch.setattr(native, "_expression", _no_oracle)
    with pytest.raises(native.RustSourceSemanticError, match="dependency"):
        native.compile_native(source._build_view(ast), ast)


def test_first_resolution_failure_precedes_later_parser_failure(rust: None) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(NodeKind.FIELD, "x"),
            _set("S", ""),
            _node(NodeKind.CALCULATION, "First", formula="[S]", role="dimension"),
            _node(NodeKind.CALCULATION, "Later", formula=""),
        )
    )
    with pytest.raises(
        RuntimeError, match="calculation 'First' is supported but failed to compile"
    ):
        source.compile_source_ast(ast)


def test_native_matches_oracle_and_concurrent_calls(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _sample()
    oracle = source._build_semantic_model_python(source._build_view(ast), ast)
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(lambda _: source.compile_source_ast(ast).semantic_model, range(8)))
    assert all(native._same(item.to_dict(), oracle.to_dict()) for item in results)


@pytest.mark.parametrize(
    "mutation",
    [
        "model_name",
        "entity",
        "field",
        "metric",
        "type",
        "literal",
        "ref",
        "number",
        "omitted",
        "extra",
        "unknown",
        "bool",
        "signedzero",
    ],
)
def test_forged_output_is_rejected(
    rust: None, monkeypatch: pytest.MonkeyPatch, mutation: str
) -> None:
    ast = _sample()
    request, _ = native._request(source._build_view(ast), ast, time.monotonic() + 5)
    response = json.loads(native._invoke(json.dumps(request).encode(), time.monotonic() + 5))
    model = response["model"]
    if mutation == "model_name":
        model["name"] = "forged"
    elif mutation == "entity":
        model["entities"][0]["name"] = "forged"
    elif mutation == "field":
        model["entities"][0]["fields"][0]["source_column"] = "forged"
    elif mutation == "metric":
        model["metrics"][0]["name"] = "forged"
    elif mutation == "type":
        model["metrics"][0]["data_type"] = "string"
    elif mutation == "literal":
        model["metrics"][1]["expression"]["children"][0]["children"][1]["value"] = ["integer", "9"]
    elif mutation == "ref":
        model["metrics"][2]["expression"]["children"][0]["name"] = "x"
    elif mutation == "number":
        model["metrics"][1]["expression"]["children"][0]["children"][1]["value"] = [
            "decimal",
            "1.0",
        ]
    elif mutation == "omitted":
        model["metrics"].pop()
    elif mutation == "extra":
        model["metrics"].append(copy.deepcopy(model["metrics"][0]))
    elif mutation == "unknown":
        model["query"] = "forged"
    elif mutation == "bool":
        model["entities"][0]["hidden"] = 0
    elif mutation == "signedzero":
        model["metrics"][1]["expression"]["children"][0]["children"][1]["value"] = [
            "decimal",
            "-0.0",
        ]
    monkeypatch.setattr(native, "_invoke", lambda *_: json.dumps(response).encode())
    with pytest.raises(native.RustSourceSemanticError, match="disagrees"):
        source.compile_source_ast(ast)


@pytest.mark.parametrize(
    "raw",
    [
        b"{}",
        b"[]",
        b"{",
        b"null",
        b'{"protocol":"bad"}',
        b'{"protocol":"dataviz.source_semantic.v1","protocol":"dataviz.source_semantic.v1"}',
        b'{"protocol":"dataviz.source_semantic.v1","status":"ok","model":NaN}',
        b'{"protocol":"dataviz.source_semantic.v1","status":"ok","model":true}',
    ],
)
def test_malformed_output_fails_closed(
    rust: None, monkeypatch: pytest.MonkeyPatch, raw: bytes
) -> None:
    monkeypatch.setattr(native, "_invoke", lambda *_: raw)
    with pytest.raises(native.RustSourceSemanticError):
        source.compile_source_ast(_sample())


@pytest.mark.parametrize(
    "issue",
    ["cycle", "depth", "nodes", "key", "mapping", "number", "nonfinite", "expansion", "deadline"],
)
def test_admission_precedes_encoding_and_spawn(
    rust: None, monkeypatch: pytest.MonkeyPatch, issue: str
) -> None:
    ast = _sample()
    attributes: dict[str, Any] = {}
    if issue == "cycle":
        attributes["group_mapping"] = attributes
    elif issue == "depth":
        nested: Any = "x"
        for _ in range(native.MAX_DEPTH + 1):
            nested = [nested]
        attributes["table_calc"] = nested
    elif issue == "nodes":
        monkeypatch.setattr(native, "MAX_NODES", 3)
    elif issue == "key":
        attributes["group_mapping"] = {"x" * (native.MAX_STRING + 1): "a"}
    elif issue == "mapping":
        attributes["group_mapping"] = {str(index): "a" for index in range(native.MAX_ITEMS + 1)}
    elif issue == "number":
        attributes["value"] = 1 << 4000
    elif issue == "nonfinite":
        attributes["value"] = math.inf
    elif issue == "expansion":
        monkeypatch.setattr(native, "MAX_WORK", 1)
    elif issue == "deadline":
        monkeypatch.setattr(native, "TIMEOUT_SECONDS", -1)
    if attributes:
        ast = _ast(_ds("e", _node(NodeKind.CALCULATION, "C", **attributes)))
    monkeypatch.setattr(native.json, "dumps", _no_oracle)
    monkeypatch.setattr(native.subprocess, "Popen", _no_oracle)
    with pytest.raises(native.RustSourceSemanticError):
        native.compile_native(source._build_view(ast), ast)


def test_forged_view_rejected_before_parsing(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    ast = _sample()
    view = source._build_view(ast)
    view.datasources.append(_ds("extra", _node(NodeKind.CALCULATION, "C", formula="1")))
    monkeypatch.setattr(source, "parse_tableau_formula", _no_oracle)
    with pytest.raises(native.RustSourceSemanticError, match="extra datasource"):
        native.compile_native(view, ast)


def test_set_payload_is_whitelisted(rust: None) -> None:
    raw = {
        "attrib": {"function": "union", "connection": object()},
        "secret": object(),
        "children": [{"attrib": {"function": "end"}, "ignored": object()}],
    }
    ast = _ast(_ds("e", _node(NodeKind.FIELD, "c"), _set("S", raw=raw)))
    request, _ = native._request(source._build_view(ast), ast, time.monotonic() + 5)
    encoded = json.dumps(request)
    assert "connection" not in encoded and "secret" not in encoded and "ignored" not in encoded
    assert request["datasources"][0]["children"][1]["raw_set"]["children"][0]["function"] == "end"


def test_window_payload_rejects_unknown_metadata_before_parsing(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _ast(
        _ds(
            "e",
            _node(
                NodeKind.CALCULATION,
                "C",
                formula="WINDOW_SUM(1)",
                table_calc={"connection": object()},
            ),
        )
    )
    monkeypatch.setattr(source, "parse_tableau_formula", _no_oracle)
    monkeypatch.setattr(native, "_invoke", _no_oracle)
    with pytest.raises(native.RustSourceSemanticError, match="window metadata"):
        native.compile_native(source._build_view(ast), ast)


def test_shadow_keeps_result_and_exact_exception(
    rust: None, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_MODE", "shadow")
    ast = _sample()
    expected = source._build_semantic_model_python(source._build_view(ast), ast)
    monkeypatch.setattr(source, "_build_semantic_model_python", lambda *_: expected)
    monkeypatch.setattr(native, "_invoke", lambda *_: b"bad")
    with caplog.at_level(logging.INFO, logger=native.__name__):
        assert source._build_semantic_model(source._build_view(ast), ast) is expected
    assert [item.message for item in caplog.records if item.name == native.__name__] == [
        "rust_source_semantic status=rejected"
    ]
    failure = RuntimeError("synthetic original")

    def fail(*args: Any) -> Any:
        raise failure

    monkeypatch.setattr(source, "_build_semantic_model_python", fail)
    with pytest.raises(RuntimeError) as caught:
        source.compile_source_ast(ast)
    assert caught.value is failure


def test_shadow_propagates_cancellation(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_MODE", "shadow")

    def cancel(*args: Any) -> Any:
        raise KeyboardInterrupt

    monkeypatch.setattr(native, "compile_native", cancel)
    with pytest.raises(KeyboardInterrupt):
        source.compile_source_ast(_sample())


@pytest.mark.parametrize("binary", ["", "relative.exe", "C:/missing-source-semantic.exe"])
def test_binary_configuration_is_required(
    rust: None, monkeypatch: pytest.MonkeyPatch, binary: str
) -> None:
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_BINARY", binary)
    with pytest.raises(native.RustSourceSemanticError, match="absolute server-owned"):
        source.compile_source_ast(_sample())


def test_symlink_binary_is_rejected(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(native.Path, "is_symlink", lambda self: self == BINARY)
    with pytest.raises(native.RustSourceSemanticError, match="absolute server-owned"):
        source.compile_source_ast(_sample())


@pytest.mark.parametrize(
    "script",
    [
        "import sys; sys.exit(9)",
        "import time; time.sleep(20)",
        "import sys; sys.stdout.buffer.write(b'x' * 3000000)",
    ],
)
def test_process_failure_timeout_flood_cleanup(
    rust: None, monkeypatch: pytest.MonkeyPatch, script: str
) -> None:
    original = subprocess.Popen
    processes: list[subprocess.Popen[Any]] = []

    def launch(args: Any, **kwargs: Any) -> subprocess.Popen[Any]:
        process: subprocess.Popen[Any] = original([sys.executable, "-c", script], **kwargs)
        processes.append(process)
        return process

    monkeypatch.setattr(native.subprocess, "Popen", launch)
    with pytest.raises(native.RustSourceSemanticError):
        native._invoke(b"{}", time.monotonic() + 0.3)
    assert processes and all(process.poll() is not None for process in processes)
