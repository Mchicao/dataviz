from __future__ import annotations

import json
import subprocess
from pathlib import Path
from types import MappingProxyType
from typing import Any

import pytest

from core.compilers.pbip import dax
from core.compilers.pbip import rust_dax as bridge
from core.contracts.semantic_ir import DataType, Expression
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-pbip-dax")
LOGGER = "core.compilers.pbip.rust_dax"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release pbip-dax worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _both(
    expr: Expression,
    monkeypatch: pytest.MonkeyPatch,
    *,
    default_entity: str = "",
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    try:
        expected = dax._expression_to_dax_python(expr, default_entity=default_entity)
    except (ValueError, IndexError, AssertionError) as exc:
        with pytest.raises(type(exc)) as raised:
            dax.expression_to_dax(expr, default_entity=default_entity)
        assert type(raised.value) is type(exc)
        assert str(raised.value) == str(exc)
    else:
        assert dax.expression_to_dax(expr, default_entity=default_entity) == expected


def _raw_expr(**overrides: Any) -> Expression:
    expr = Expression(kind="literal", value=1)
    for key, val in overrides.items():
        object.__setattr__(expr, key, val)
    return expr


def test_literals_floats_arbitrary_ints_and_escaping_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    huge_pos = 10**120 + 9876543210123456789
    huge_neg = -(2**200) - 42
    samples = [
        None,
        True,
        False,
        0,
        42,
        -99,
        huge_pos,
        huge_neg,
        0.0,
        -0.0,
        5.0,
        -12.0,
        0.1,
        1234.5,
        0.0001,
        0.00001,
        1e15,
        1e16,
        1e25,
        -1.2345e-7,
        2.0 / 3.0,
        float("nan"),
        float("inf"),
        float("-inf"),
        "",
        "plain",
        "say \"hi\" 'yo'",
        "line1\nline2\t\\end\u00e9",
    ]
    literals = tuple(Expression(kind="literal", value=sample) for sample in samples)
    _both(Expression(kind="func", name="coalesce", children=literals), monkeypatch)


def test_refs_opaque_principal_unary_conditional_and_quotting_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cases = [
        (Expression(kind="opaque", name="dax", value="SUM(Sales[Amount])"), ""),
        (Expression(kind="field_ref", entity="O'Brien", name="[a]b]"), ""),
        (Expression(kind="field_ref", name="Amount"), "Sales"),
        (Expression(kind="field_ref", entity="", name="["), ""),
        (Expression(kind="field_ref", entity="", name="]"), ""),
        (Expression(kind="field_ref", entity="", name="[]"), ""),
        (Expression(kind="parameter_ref", name="Target]"), "Sales"),
        (Expression(kind="measure_ref", name="[Gross Margin]"), "Sales"),
        (Expression(kind="principal"), "Sales"),
        (
            Expression(
                kind="unary",
                op="neg",
                children=(Expression(kind="field_ref", name="Amount"),),
            ),
            "Sales",
        ),
        (
            Expression(
                kind="unary",
                op="not",
                children=(Expression(kind="field_ref", entity="Sales", name="Active"),),
            ),
            "",
        ),
        (
            Expression(
                kind="conditional",
                children=(
                    Expression(kind="literal", value=True),
                    Expression(
                        kind="func", name="round", children=(Expression(kind="literal", value=1.5),)
                    ),
                    Expression(
                        kind="func", name="cast", children=(Expression(kind="literal", value="1"),)
                    ),
                ),
            ),
            "",
        ),
    ]
    for expr, default_entity in cases:
        _both(expr, monkeypatch, default_entity=default_entity)


def test_binary_operators_blanks_and_numeric_string_coercion_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    num_int = Expression(kind="field_ref", entity="Sales", name="Id", data_type=DataType.INTEGER)
    num_dec = Expression(kind="field_ref", entity="Sales", name="Amt", data_type=DataType.DECIMAL)
    str_col = Expression(kind="field_ref", entity="Sales", name="Code", data_type=DataType.STRING)
    blank = Expression(kind="literal", value=None)

    for operands, operators in (
        ((num_int, blank), ("eq", "ne", "lt")),
        ((blank, str_col), ("eq", "ne")),
        ((num_int, str_col), ("eq", "ne", "lt", "le", "gt", "ge", "concat")),
        ((str_col, num_dec), ("eq", "gt")),
        ((num_dec, num_int), ("add", "sub", "mul", "div", "eq", "and", "or")),
    ):
        expressions = tuple(Expression(kind="binary", op=op, children=operands) for op in operators)
        _both(Expression(kind="func", name="coalesce", children=expressions), monkeypatch)


def test_scalar_functions_and_unknown_func_repr_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    arg1 = Expression(kind="field_ref", entity="T", name="X")
    arg2 = Expression(kind="literal", value=",")
    arg3 = Expression(kind="literal", value=2)

    functions = (
        "abs",
        "coalesce",
        "is_blank",
        "lower",
        "upper",
        "substring",
        "length",
        "trim",
        "year",
        "month",
        "day",
        "quarter",
        "date_add",
        "date_diff",
        "contains",
    )
    calls = tuple(Expression(kind="func", name=fn, children=(arg1, arg2)) for fn in functions)
    _both(Expression(kind="func", name="coalesce", children=calls), monkeypatch)

    _both(Expression(kind="func", name="today"), monkeypatch)
    _both(Expression(kind="func", name="now"), monkeypatch)
    _both(Expression(kind="func", name="round", children=(arg1,)), monkeypatch)
    _both(Expression(kind="func", name="round", children=(arg1, arg3)), monkeypatch)
    _both(Expression(kind="func", name="floor", children=(arg1,)), monkeypatch)
    _both(Expression(kind="func", name="ceil", children=(arg1,)), monkeypatch)
    _both(Expression(kind="func", name="floor", children=(arg1, arg3)), monkeypatch)
    _both(Expression(kind="func", name="to_string", children=(arg1,)), monkeypatch)
    _both(Expression(kind="func", name="split", children=(arg1, arg2, arg3)), monkeypatch)
    _both(Expression(kind="func", name="split", children=(arg1, arg2)), monkeypatch)
    _both(Expression(kind="func", name="regexp_extract", children=(arg1, arg2)), monkeypatch)
    _both(Expression(kind="func", name="regexp_replace", children=(arg1, arg2, arg3)), monkeypatch)
    _both(Expression(kind="func", name="cast", children=(arg1,)), monkeypatch)
    _both(_raw_expr(kind="func", name="weird'\n\u200b\"fn", children=(arg1,)), monkeypatch)


def test_lookup_map_set_membership_window_and_lod_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    lookup = Expression(
        kind="lookup_map",
        name="Status]Code",
        value={1: "One", "1": "OneStr", 2: None, 3: -0.0, 2.5: 1e16},
    )
    _both(lookup, monkeypatch)
    _both(
        Expression(kind="lookup_map", name="Flag", value={False: "No", True: "Yes"}),
        monkeypatch,
    )

    for expr in (
        Expression(
            kind="set_membership", name="S'1\"\n\x07\u200b", entity="Region]", value=["East", 1]
        ),
        Expression(kind="set_membership", name="EmptySet", entity="Region", value=[]),
        Expression(kind="set_membership", name="Dyn'\"Set", entity="Region", value=None),
    ):
        _both(expr, monkeypatch)

    _both(Expression(kind="window", name="size"), monkeypatch, default_entity="Sales")
    _both(Expression(kind="window", name="size"), monkeypatch)
    _both(
        Expression(
            kind="window",
            name="size",
            entity="Sales",
            value={"order_fields": ["Region", "Sub]Col"]},
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="window",
            name="size",
            entity="Sales",
            value=MappingProxyType({"order_fields": ["Region"]}),
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="window",
            name="size",
            entity="Sales",
            value={"order_fields": []},
        ),
        monkeypatch,
    )
    for zero in (0, 0.0, -0.0, False):
        _both(
            Expression(
                kind="window",
                name="lookup",
                children=(
                    Expression(kind="field_ref", entity="Sales", name="Amt"),
                    Expression(kind="literal", value=zero),
                ),
            ),
            monkeypatch,
        )
    _both(
        Expression(
            kind="window",
            name="lookup",
            children=(
                Expression(kind="field_ref", entity="Sales", name="Amt"),
                Expression(kind="literal", value=1),
            ),
        ),
        monkeypatch,
    )
    for win_name in ("min", "max", "sum"):
        _both(
            Expression(
                kind="window",
                name=win_name,
                children=(Expression(kind="field_ref", entity="Sales", name="Amt"),),
            ),
            monkeypatch,
        )
        _both(
            Expression(
                kind="window",
                name=win_name,
                children=(Expression(kind="measure_ref", name="Total"),),
            ),
            monkeypatch,
        )

    body = Expression(
        kind="func",
        name="round",
        children=(Expression(kind="field_ref", entity="Sales", name="Amt"),),
    )
    d1 = Expression(kind="field_ref", entity="Sales", name="Region")
    d2 = Expression(kind="field_ref", entity="Dim", name="Cat")
    _both(Expression(kind="lod", name="fixed", children=(body,)), monkeypatch)
    _both(Expression(kind="lod", name="fixed", children=(body, d1)), monkeypatch)
    _both(Expression(kind="lod", name="fixed", children=(body, d1, d2)), monkeypatch)
    _both(Expression(kind="lod", name="exclude", children=(body, d1, d2)), monkeypatch)
    _both(Expression(kind="lod", name="include", children=(body, d1)), monkeypatch)
    _both(Expression(kind="lod", name="include", children=(body,)), monkeypatch)
    _both(
        Expression(
            kind="lod", name="fixed", children=(body, Expression(kind="literal", value="bad"))
        ),
        monkeypatch,
    )


def test_agg_modify_and_oracle_error_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    amt = Expression(kind="field_ref", entity="Sales", name="Amt")
    cat = Expression(kind="field_ref", entity="Dim", name="Cat")
    cond = Expression(kind="binary", op="gt", children=(amt, Expression(kind="literal", value=0)))
    aggregates = tuple(
        Expression(kind="agg", name=name, children=(amt,))
        for name in ("sum", "avg", "count", "count_distinct", "min", "max", "median")
    )
    _both(Expression(kind="func", name="coalesce", children=aggregates), monkeypatch)
    _both(Expression(kind="agg", name="sum", children=(amt, cond)), monkeypatch)

    _both(
        Expression(kind="agg", name="sum", children=(Expression(kind="measure_ref", name="M"),)),
        monkeypatch,
    )
    _both(
        Expression(
            kind="agg",
            name="count",
            entity="Sales",
            children=(Expression(kind="set_membership", name="S", entity="Region", value=["E"]),),
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="agg",
            name="count",
            entity="Sales",
            children=(Expression(kind="set_membership", name="S", entity="Region", value=[]),),
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="agg",
            name="count",
            entity="Sales",
            children=(Expression(kind="set_membership", name="S", entity="Region", value=None),),
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="agg",
            name="count",
            children=(Expression(kind="set_membership", name="S", entity="Region", value=None),),
        ),
        monkeypatch,
    )

    nested_agg = Expression(kind="agg", name="sum", children=(cat,))
    complex_same_grain = Expression(kind="binary", op="add", children=(amt, nested_agg))
    _both(Expression(kind="agg", name="sum", children=(complex_same_grain,)), monkeypatch)

    _both(
        Expression(kind="agg", name="sum", children=(Expression(kind="literal", value=1),)),
        monkeypatch,
        default_entity="Sales",
    )
    _both(
        Expression(
            kind="agg",
            name="sum",
            children=(Expression(kind="binary", op="add", children=(amt, cat)),),
        ),
        monkeypatch,
    )
    _both(
        Expression(
            kind="agg",
            name="count_distinct",
            children=(Expression(kind="binary", op="add", children=(amt, amt)),),
        ),
        monkeypatch,
    )

    _both(Expression(kind="modify", children=(amt,)), monkeypatch)
    _both(Expression(kind="modify", children=(amt, cond)), monkeypatch)
    _both(_raw_expr(kind="modify", children=()), monkeypatch)
    _both(_raw_expr(kind="unknown'\n\u200b\"kind"), monkeypatch)


def test_python_bridge_bounds_and_hostile_responses(monkeypatch: pytest.MonkeyPatch) -> None:
    expr_ok = Expression(kind="literal", value=1)
    for _ in range(bridge.MAX_EXPR_DEPTH - 1):
        expr_ok = Expression(kind="unary", op="neg", children=(expr_ok,))
    _both(expr_ok, monkeypatch)

    expr_too_deep = Expression(kind="unary", op="neg", children=(expr_ok,))
    with pytest.raises(bridge.RustPbipDaxError, match="expression budget"):
        bridge.translate_native(expr_too_deep)

    with pytest.raises(bridge.RustPbipDaxError, match="integer budget"):
        bridge.translate_native(Expression(kind="literal", value=10**4305))

    cyclic: list[Any] = []
    cyclic.append(cyclic)
    with pytest.raises(bridge.RustPbipDaxError, match="cycle"):
        bridge.translate_native(
            _raw_expr(kind="set_membership", name="S", entity="E", value=cyclic)
        )

    for bad_payload in (
        b"not json",
        b'{"protocol":"dataviz.pbip_dax.v1","status":"ok","dax":"1","notes":[],"dax":"2"}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"ok","dax":NaN,"notes":[]}',
        b'{"protocol":"wrong","status":"ok","dax":"1","notes":[]}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"ok","dax":123,"notes":[]}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"ok","dax":"1","notes":[1]}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"ok","dax":"1","notes":[],"extra":1}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"rejected","reason":"Bad Reason!"}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"oracle_error","class":"RuntimeError","message":"x"}',
        b'{"protocol":"dataviz.pbip_dax.v1","status":"mystery"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda *_args, raw=bad_payload: raw)
        with pytest.raises(bridge.RustPbipDaxError):
            bridge.translate_native(Expression(kind="literal", value=1))


def test_worker_binary_direct_cli_contracts() -> None:
    valid_req = json.dumps(
        {
            "protocol": bridge.PROTOCOL,
            "default_entity": "Sales",
            "escapes": {},
            "expr": {
                "kind": "field_ref",
                "value": ["null", None],
                "data_type": "decimal",
                "name": "Amount",
                "entity": "",
                "op": "",
                "distinct": False,
                "children": [],
            },
        }
    ).encode("utf-8")
    res = subprocess.run([str(BINARY)], input=valid_req, capture_output=True, check=False)
    assert res.returncode == 0
    assert json.loads(res.stdout) == {
        "protocol": bridge.PROTOCOL,
        "status": "ok",
        "dax": "'Sales'[Amount]",
        "notes": [],
    }

    for payload, expected_reason in (
        (b'{"a":1,"a":2}', "json_duplicate_key"),
        (b'{"a":1} trailing', "json_trailing_data"),
        (b'{"a":"\\ud800"}', "json_lone_surrogate"),
        (
            b'{"protocol":"wrong","default_entity":"","escapes":{},"expr":{}}',
            "protocol_mismatch",
        ),
    ):
        rejected = subprocess.run([str(BINARY)], input=payload, capture_output=True, check=False)
        assert rejected.returncode == 0
        body = json.loads(rejected.stdout)
        assert body["protocol"] == bridge.PROTOCOL
        assert body["status"] == "rejected"
        assert body["reason"] == expected_reason
