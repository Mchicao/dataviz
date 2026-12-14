from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers import rust_tableau_formula as bridge
from core.compilers import tableau_formula as oracle
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import DataType, Expression
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-tableau-formula")


class _OracleDisabled:
    def __getattr__(self, name: str) -> object:
        raise AssertionError("The Lark oracle must not run in native mode")


@pytest.fixture
def native(monkeypatch):
    assert BINARY.is_file(), "Build the locked offline tableau-formula worker first"
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    monkeypatch.setattr(oracle, "_PARSER", _OracleDisabled())
    monkeypatch.setattr(oracle, "_ToExpression", _OracleDisabled)
    return oracle.parse_tableau_formula


@pytest.fixture
def shadow(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", "shadow")
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    return oracle.parse_tableau_formula


def lit(value, data_type=DataType.UNKNOWN):
    return Expression(kind="literal", value=value, data_type=data_type)


def binop(op, left, right):
    return Expression(kind="binary", op=op, children=(left, right))


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_tableau_string_and_nullable_condition_execution(mode, monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", mode)
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    formulas = {
        "prefix": r"REPLACE(LEFT([x],3),'.', '\\1')",
        "match": "IIF([x]='é..x','yes','no','unknown')",
        "fallback": "IIF([x]<>'é..x',1,2)",
        "missing": "IIF(ISNULL([x]),1,0)",
    }
    query = QuerySpec(
        from_datasource="data",
        select=[SelectItem(oracle.parse_tableau_formula(f), name) for name, f in formulas.items()],
    )
    records = Dataset.from_records("data", [{"x": "é..x"}, {"x": ""}, {"x": None}])
    assert QueryExecutor().execute(query, records).rows == (
        {"prefix": r"é\1\1", "match": "yes", "fallback": 2, "missing": 0},
        {"prefix": "", "match": "no", "fallback": 1, "missing": 0},
        {"prefix": None, "match": "unknown", "fallback": None, "missing": 1},
    )


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_tableau_integer_conversion(mode, monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", mode)
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    expression = oracle.parse_tableau_formula("INT([x])")
    assert expression == Expression(
        kind="func", name="to_integer", children=(Expression(kind="field_ref", name="x"),)
    )
    query = QuerySpec(from_datasource="data", select=[SelectItem(expression, "n")])
    for inputs, expected in [
        (["-42.9", "7.9", "bad", None], [-43, 8, None, None]),
        ([-42.9, 7.9, None], [-42, 7, None]),
    ]:
        records = Dataset.from_records("data", [{"x": x} for x in inputs])
        assert QueryExecutor().execute(query, records).rows == tuple({"n": n} for n in expected)
    for formula in ("INT()", "INT(1,2)"):
        with pytest.raises(ValueError):
            oracle.parse_tableau_formula(formula)


def test_tableau_lowering_parity(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    for formula in [
        "IIF([x]=[y],INT([x]),INT([y]),NULL)",
        "IIF([x]<>1,LEFT([s],2),'')",
        "IIF(ISNULL([x]),0,INT([x]))",
        r"REPLACE(LEFT([x],3),'.+', '\\1')",
        """REPLACE(REPLACE([x],',',';'), "(", "")""",
        "IF [x] >= 1 AND NOT [y] THEN 1.5e3 ELSEIF [x] <> 0 THEN -.5 ELSE null END",
        "CASE [Parameters].[P] WHEN 'a' THEN LOOKUP(SUM([x]),-1) WHEN 'b' THEN size() END",
        "{EXCLUDE [f]: {INCLUDE [c]: COUNTD([a])} / {FIXED [a],[b]: SUM([x])}}",
        "([Sales Amount] + 2.5) * (-3 - +4) / IFNULL([x], 1)",
        "(LEN(UPPER('it\\'s')) <= 5 OR [x] > -0.0) AND [y] < 1e3",
    ]:
        assert bridge.parse_native(formula) == oracle._parse_python(formula)
    for formula in ("IF [x] THEN ISNULL() ELSE 1 END", "{FIXED [x]: INT(1,2)}"):
        with pytest.raises(ValueError):
            oracle._parse_python(formula)
        with pytest.raises(ValueError):
            bridge.parse_native(formula)


def test_native_generated_literals(native):
    field = Expression(kind="field_ref", name="x")
    prefix = Expression(kind="func", name="substring", children=(field, lit(0), lit(3)))
    assert native(r"REPLACE(LEFT([x],3),'.+', '\\1')") == Expression(
        kind="func", name="regexp_replace", children=(prefix, lit(r"\.\+"), lit(r"\\1"))
    )
    assert native("IIF([x],1,2,3)") == Expression(
        kind="conditional",
        children=(
            binop("eq", field, lit(None)),
            lit(3),
            Expression(kind="conditional", children=(field, lit(1), lit(2))),
        ),
    )


def test_native_matches_hand_written_asts(native):
    integer = native("1")
    assert integer == lit(1) and type(integer.value) is int
    assert type(native("1.0").value) is float
    assert native("-5") == lit(-5)
    assert native("- 5") == Expression(kind="unary", op="neg", children=(lit(5),))
    assert native("-0.0") == lit(-0.0)
    assert native(".5") == lit(0.5)
    assert native("5.") == lit(5.0)
    assert native("1.5e3") == lit(1500.0)
    assert native("1e3") == lit(1000.0)
    assert native("1E+2") == lit(100.0)
    boolean = native("true")
    assert boolean == lit(True, DataType.BOOLEAN) and type(boolean.value) is bool
    assert native("FALSE") == lit(False, DataType.BOOLEAN)
    assert native("null") == lit(None)
    assert native("IsNull([x])") == binop("eq", Expression(kind="field_ref", name="x"), lit(None))
    assert native("[Sales Amount]") == Expression(kind="field_ref", name="Sales Amount")
    assert native("[ x ]") == Expression(kind="field_ref", name="x ")
    assert native("[Parameters].[P]") == Expression(kind="parameter_ref", name="P")
    assert native("1+2*3") == binop("add", lit(1), binop("mul", lit(2), lit(3)))
    assert native("1-2-3") == binop("sub", binop("sub", lit(1), lit(2)), lit(3))
    assert native("1--2") == binop("sub", lit(1), lit(-2))
    assert native("[a] OR [b] AND [c] = 1") == binop(
        "or",
        Expression(kind="field_ref", name="a"),
        binop(
            "and",
            Expression(kind="field_ref", name="b"),
            binop("eq", Expression(kind="field_ref", name="c"), lit(1)),
        ),
    )
    assert native("NOT 1 = 2") == binop(
        "eq", Expression(kind="unary", op="not", children=(lit(1),)), lit(2)
    )
    assert native("COUNTD([x])") == Expression(
        kind="agg",
        name="count_distinct",
        children=(Expression(kind="field_ref", name="x"),),
    )
    assert native("WINDOW_SUM([x],1)") == Expression(
        kind="window",
        name="sum",
        children=(Expression(kind="field_ref", name="x"), lit(1)),
    )
    assert native("size()") == Expression(kind="window", name="size")
    assert native("size(1)") == Expression(kind="window", name="size")
    assert native("LOOKUP([x],-1)") == Expression(
        kind="window",
        name="lookup",
        children=(Expression(kind="field_ref", name="x"), lit(-1)),
    )
    assert native("ifnull(1,2)") == Expression(
        kind="func", name="coalesce", children=(lit(1), lit(2))
    )
    assert native("{FIXED [a],[b]: SUM([x])}") == Expression(
        kind="lod",
        name="fixed",
        children=(
            Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="x"),)),
            Expression(kind="field_ref", name="a"),
            Expression(kind="field_ref", name="b"),
        ),
    )
    conditional = native("IF 1 THEN 2 ELSEIF 3 THEN 4 ELSE 5 END")
    assert conditional.kind == "conditional"
    assert conditional.children[2].kind == "conditional"
    assert conditional.children[2].children[2] == lit(5)
    case = native("CASE [x] WHEN 1 THEN 2 ELSE 3 END")
    assert case.children[0] == binop("eq", Expression(kind="field_ref", name="x"), lit(1))
    assert case.children[2] == lit(3)
    assert native("'it\\'s'") == lit("it's")
    assert native("'\\\\q'") == lit("\\q")
    assert native("1 // note") == lit(1)


def test_native_handles_brackets_inside_strings_comments_and_field_names(native):
    assert native("')'") == lit(")")
    assert native("'a]b'") == lit("a]b")
    assert native("1 // )") == lit(1)
    assert native("'[a[b]'") == lit("[a[b]")
    assert native("'" + "{" * 205 + "'") == lit("{" * 205)
    assert native("[a)b]") == Expression(kind="field_ref", name="a)b")
    assert native("[a[b]") == Expression(kind="field_ref", name="a[b")
    assert native("[Customer's Name]") == Expression(kind="field_ref", name="Customer's Name")
    assert native("IF [a] = ')' THEN 1 ELSE 2 END") == Expression(
        kind="conditional",
        children=(
            binop("eq", Expression(kind="field_ref", name="a"), lit(")")),
            lit(1),
            lit(2),
        ),
    )


@pytest.mark.parametrize(
    "formula",
    [
        "",
        "   ",
        "// only comment",
        "foo(1)",
        "ISNULL()",
        "ISNULL(1, 2)",
        "zn(1)",
        "abs()",
        "today()",
        "SUM()",
        "window_avg(1)",
        "SIZE",
        "foo",
        "NULL(1)",
        "if(1,2)",
        "1e999",
        "1<2<3",
        "1=2=3",
        "((1)",
        "1 +",
        "[P]]",
        "5.5.5",
        "1 .5",
        "[a].[b]",
        "[Parameters]",
        "[Parameters] + 1",
        "[Params].[X]",
        "[]",
        "[ ]",
        "'unclosed",
        "'a\\'",
        "'http://x'",
        "{}",
        "{FIXED}",
        "{FIXED [a]: 1",
        "CASE WHEN 1 THEN 2 END",
        "café(1)",
        "9" * 40,
        "1+" * 3000,
        "(" * 300,
    ],
)
def test_unsupported_and_malformed_input_fails_closed(native, formula):
    if not formula.strip() or not oracle._COMMENT_RE.sub("", formula).strip():
        with pytest.raises(ValueError, match="Tableau formula is empty"):
            native(formula)
        return
    with pytest.raises(ValueError):
        native(formula)


def test_preflight_rejects_before_the_process_runs(monkeypatch):
    def bomb(payload):
        raise AssertionError("preflight must reject before invoking the worker")

    monkeypatch.setattr(bridge, "_invoke", bomb)
    with pytest.raises(ValueError):
        bridge.parse_native("x" * 20000)
    with pytest.raises(ValueError):
        bridge.parse_native("(" * 300)
    with pytest.raises(ValueError):
        bridge.parse_native(123)  # type: ignore[arg-type]


def _node(**overrides):
    node = {
        "kind": "literal",
        "value": 1,
        "data_type": "unknown",
        "name": "",
        "entity": "",
        "op": "",
        "distinct": False,
        "children": [],
    }
    node.update(overrides)
    return node


def _envelope(expression):
    return json.dumps(
        {"protocol": bridge.PROTOCOL, "status": "ok", "expression": expression}
    ).encode()


@pytest.mark.parametrize(
    "expression",
    [
        _node(kind="mystery"),
        _node(kind="binary", value=None, op="concat", children=[_node(), _node()]),
        _node(kind="binary", value=None, op="xor", children=[_node(), _node()]),
        _node(kind="unary", value=None, op="neg", children=[]),
        _node(kind="conditional", value=None, children=[_node(), _node()]),
        _node(kind="func", value=None, name="evil", children=[_node()]),
        _node(kind="agg", value=None, name="stddev", children=[_node()]),
        _node(kind="window", value=None, name="rank", children=[_node()]),
        _node(kind="window", value=None, name="size", children=[_node()]),
        _node(kind="lod", value=None, name="apply", children=[_node()]),
        _node(kind="field_ref", value=None, name="phantom"),
        _node(kind="literal", value="phantom"),
        _node(kind="literal", value=2),
        _node(distinct=True),
        _node(entity="other"),
        _node(data_type="boolean"),
        _node(value=True, data_type="boolean", name="x"),
    ],
)
def test_forged_expressions_are_rejected(expression, monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    with pytest.raises(ValueError):
        bridge._response(_envelope(expression), "1")


def test_generated_literals_are_scoped_to_their_call():
    field = _node(kind="field_ref", value=None, name="x")
    for formula, name, first, second in [
        ("LEFT([x],3)", "substring", 3, 3),
        ("LEFT([x],3)+1", "substring", 0, 1),
        ("REPLACE([x],'.','a')", "regexp_replace", ".", "a"),
        ("REPLACE([x],'.','a')+REPLACE([x],'!','b')", "regexp_replace", r"\.", "b"),
    ]:
        forged = _node(
            kind="func", name=name, value=None, children=[field, _node(value=first), _node(value=second)]
        )
        with pytest.raises(ValueError):
            bridge._response(_envelope(forged), formula)
    for value, formula in [(0, "LEFT([x],3)"), (r"\.", "REPLACE([x],'.','a')")]:
        with pytest.raises(ValueError):
            bridge._response(_envelope(_node(value=value)), formula)


def test_forged_identity_and_lowering_fail(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    forged = _node(
        kind="agg",
        value=None,
        name="sum",
        children=[_node(kind="field_ref", value=None, name="x")],
    )
    with pytest.raises(ValueError):
        bridge._response(_envelope(forged), "COUNTD([x])")
    with pytest.raises(ValueError):
        bridge._response(_envelope(forged), "1")
    with pytest.raises(ValueError):
        bridge._response(_envelope(forged), "'sum([x])'")
    with pytest.raises(ValueError):
        bridge._response(
            _envelope(_node(kind="field_ref", value=None, name="phantom")),
            "'[phantom]' // [phantom]",
        )


def test_malformed_response_bytes_are_rejected(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    duplicated = (
        b'{"protocol":"dataviz.tableau_formula.v1","status":"ok","expression":'
        b'{"kind":"kind","kind":"kind"}}'
    )
    with pytest.raises(ValueError):
        bridge._response(duplicated, "1")
    with pytest.raises(ValueError):
        bridge._response(b"[]", "1")
    with pytest.raises(ValueError):
        bridge._response(b"", "1")


class _FakeProcess:
    def __init__(self, stdout=b"", returncode=0, hang=False, flood=False):
        self._final_code = returncode
        self._hang = hang
        self.stdin = _FakePipe()
        data = b"x" * (bridge.MAX_OUTPUT_BYTES + 1) if flood else stdout
        self.stdout = _FakeReader(data)

    def poll(self):
        return None if self._hang else self._final_code

    def wait(self, timeout=None):
        return self._final_code

    @property
    def returncode(self):
        return self._final_code

    def kill(self):
        self._final_code = -1
        self._hang = False


class _FakePipe:
    def write(self, data):
        return len(data)

    def close(self):
        pass


class _FakeReader:
    def __init__(self, data):
        self._data = data
        self._sent = 0

    def read(self, size):
        if self._sent >= len(self._data):
            return b""
        chunk = self._data[self._sent : self._sent + size]
        self._sent += size
        return chunk

    def close(self):
        pass


def _patch_process(monkeypatch, process):
    monkeypatch.setattr(bridge.subprocess, "Popen", lambda *a, **k: process)


def test_crashed_worker_fails_closed(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    _patch_process(monkeypatch, _FakeProcess(stdout=b"{}", returncode=1))
    with pytest.raises(ValueError):
        bridge._invoke(b"{}")


def test_empty_worker_output_fails_closed(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    _patch_process(monkeypatch, _FakeProcess(stdout=b"", returncode=0))
    with pytest.raises(ValueError):
        bridge._invoke(b"{}")


def test_output_flood_fails_closed(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", 0.5)
    _patch_process(monkeypatch, _FakeProcess(flood=True))
    with pytest.raises(ValueError):
        bridge._invoke(b"{}")


def test_worker_timeout_is_killed_and_reaped(monkeypatch):
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(BINARY))
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", 0.2)
    process = _FakeProcess(stdout=b"{}", hang=True)
    _patch_process(monkeypatch, process)
    with pytest.raises(ValueError):
        bridge._invoke(b"{}")
    assert process.poll() == -1


def test_shadow_returns_exact_python_result_and_preserves_exceptions(shadow, monkeypatch, caplog):
    saved_original = oracle._parse_python("IF [x] THEN 1 ELSE 2 END")

    def fake_python(formula):
        if formula == "IF [x] THEN 1 ELSE 2 END":
            return saved_original
        return real_python(formula)

    real_python = oracle._parse_python
    monkeypatch.setattr(oracle, "_parse_python", fake_python)
    with caplog.at_level("INFO", logger="core.compilers.rust_tableau_formula"):
        result = shadow("IF [x] THEN 1 ELSE 2 END")
        assert result is saved_original
        statuses = [r.message for r in caplog.records if "rust_tableau_formula" in r.message]
        assert statuses == ["rust_tableau_formula status=match"]
    with pytest.raises(Exception) as caught:
        shadow("foo(1)")
    python_error = None
    try:
        oracle._parse_python("foo(1)")
    except Exception as exc:
        python_error = exc
    assert type(caught.value) is type(python_error)
    with pytest.raises(ValueError, match="Tableau formula is empty"):
        shadow("")


def test_shadow_logs_rejection_for_rust_only_failures(shadow, caplog):
    with caplog.at_level("INFO", logger="core.compilers.rust_tableau_formula"):
        result = shadow("9" * 30 + " + 1")
        assert result == oracle._parse_python("9" * 30 + " + 1")
        statuses = [r.message for r in caplog.records if "rust_tableau_formula" in r.message]
        assert statuses == ["rust_tableau_formula status=rejected"]


def test_parallel_native_calls_share_the_bounded_gate(native):
    formulas = [f"[x] + {index}" for index in range(8)]
    with ThreadPoolExecutor(max_workers=8) as pool:
        results = list(pool.map(native, formulas))
    for index, expression in enumerate(results):
        assert expression == binop("add", Expression(kind="field_ref", name="x"), lit(index))
