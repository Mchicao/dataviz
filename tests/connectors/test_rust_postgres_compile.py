from __future__ import annotations

import json
import logging
import random
from dataclasses import replace
from datetime import date
from decimal import Decimal

import pytest

from core.connectors import rust_postgres_compile as rust
from core.connectors.postgres import (
    _NEUTRAL_BY_PG_TYPE,
    PostgresConfig,
    PostgresConnector,
    PostgresUnsupportedQueryError,
    _neutral_type,
)
from core.contracts.connector import CredentialRef
from core.contracts.query_ast import ALLOWED_OPS, Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import Expression
from core.rust_binary import workspace_binary
from tests.connectors.test_postgres_connector import FakeConnection


@pytest.fixture
def binary(monkeypatch):
    path = workspace_binary("dataviz-query-compiler")
    if not path.is_file():
        pytest.skip("Build the locked query-compiler release binary.")
    monkeypatch.setenv(rust.BINARY_ENV, str(path))


@pytest.fixture
def connector():
    return PostgresConnector(PostgresConfig("synthetic.invalid", 5432, "synthetic", "reader", CredentialRef("test/ref")))


def field(name="amount", *, entity=""):
    return Expression(kind="field_ref", name=name, entity=entity)


def query(**changes):
    return QuerySpec(**{"from_datasource": "public.orders", "select": [SelectItem(field())], **changes})


def predicate(op, values, expression=None):
    result = Predicate(op="eq", expression=expression or field(), values=[None])
    object.__setattr__(result, "op", op)
    object.__setattr__(result, "values", values)
    return result


def assert_parity(connector, spec, row_cap=None):
    oracle = replace(spec, limit=row_cap) if row_cap is not None and (spec.limit is None or spec.limit > row_cap) else spec
    try:
        expected = connector._compile_python(oracle)
    except PostgresUnsupportedQueryError as error:
        with pytest.raises(type(error)) as observed:
            rust.compile_native(spec, row_cap)
        assert observed.type is type(error)
        assert str(observed.value) == str(error)
    else:
        actual = rust.compile_native(spec, row_cap)
        assert actual == expected


@pytest.mark.parametrize(("op", "count"), [
    ("is_null", 0),
    ("is_null", 1),
    ("eq", 1),
    ("eq", 2),
    ("contains", 1),
    ("between", 1),
    ("between", 2),
    ("in", 0),
    ("in", 2),
    ("not_in", 2),
    ("not-an-op'\n", 1),
])
def test_predicates_match_oracle_at_every_arity(binary, connector, op, count):
    values = [r"a\b%_", Decimal("11.20"), date(2026, 12, 10)][:count]
    assert_parity(connector, query(filters=[predicate(op, values)]))


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
@pytest.mark.parametrize("op", ["in", "not_in"])
def test_compile_rejects_membership_predicates_emptied_after_validation(binary, connector, monkeypatch, mode, op):
    condition = Predicate(op=op, expression=field(), values=[1])
    spec = query(filters=[condition])
    condition.values.clear()
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, mode)

    with pytest.raises(PostgresUnsupportedQueryError, match="set membership requires at least one value"):
        connector.compile(spec)


@pytest.mark.parametrize("alias", ['Sales "net" %', "a" * 64, "é" * 31 + "a", "\x00", "%%s"])
def test_aliases_match_oracle(binary, connector, alias):
    assert_parity(connector, query(select=[SelectItem(field(), alias)]))


@pytest.mark.parametrize("datasource", ["a.b.c", "a..b", "a'b"])
def test_table_names_match_oracle(binary, connector, datasource):
    assert_parity(connector, query(from_datasource=datasource))


@pytest.mark.parametrize("limit", [True, -1, (1 << 200) + 1])
def test_limits_match_oracle(binary, connector, limit):
    spec = query()
    object.__setattr__(spec, "limit", limit)
    assert_parity(connector, spec)


@pytest.mark.parametrize(("limit", "row_cap"), [
    (None, 0), (2, 1),
    pytest.param(1 << 20_000, 4, id="cap-before-decimal-encoding"),
    pytest.param(4, 1 << 20_000, id="ignore-unused-cap-before-decimal-encoding"),
])
def test_row_cap_matches_query_timeout_path(binary, connector, limit, row_cap):
    assert_parity(connector, query(limit=limit), row_cap)


def test_precedence_and_fail_closed_shapes(binary, connector):
    aggregate = Expression(kind="agg", name="sum", children=(field(),))
    literal = Expression(kind="literal", value=42)
    cases = [
        query(from_datasource="a..b", select=[]),
        query(select=[SelectItem(aggregate, "\0"), SelectItem(field(), "\0")]),
        query(select=[SelectItem(field("a.b"))]),
        query(filters=[predicate("eq", [1], literal)], group_by=[field()]),
        query(filters=[predicate("contains", [None])], group_by=[field()]),
        query(group_by=[field()], sort_by=[SortKey(literal)]),
    ]
    for spec in cases:
        assert_parity(connector, spec)


def test_seeded_filters_selections_aliases_and_order(binary, connector):
    rng = random.Random(13824)
    for _ in range(8):
        alias = "".join(rng.choices('Abz_é🧪123"%\x00', k=rng.randrange(36)))
        conditions = [predicate(rng.choice(sorted(ALLOWED_OPS)), rng.choices([None, 12, r"\%_"], k=rng.randrange(4)),
                                field(rng.choice(["id", "amount", "customer"]), entity="ignored"))
                      for _ in range(rng.randrange(5))]
        spec = query(select=[SelectItem(field(entity="ignored"), alias)], filters=conditions[::2],
                     selections=conditions[1::2], sort_by=[SortKey(field("id"), rng.choice(["asc", "desc"]))],
                     limit=rng.choice([None, 0, 1000]))
        assert_parity(connector, spec, row_cap=rng.choice([None, 100]))


def test_bound_objects_stay_in_python(binary, connector, monkeypatch):
    class Opaque:
        def __str__(self):
            pytest.fail("The adapter must not inspect a bound object")

    values = [Decimal("12345678901234.1500"), date(2026, 12, 10), True, "private-value-marker", Opaque()]
    spec = query(filters=[predicate("in", values[:3])], selections=[predicate("in", values[3:])])
    original = rust._invoke
    observed = []

    def inspect(payload):
        observed.append(json.loads(payload))
        assert b"private-value-marker" not in payload
        assert b"12345678901234.1500" not in payload
        assert b"2026-12-10" not in payload
        return original(payload)

    monkeypatch.setattr(rust, "_invoke", inspect)
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, "rust")
    sql, params = connector.compile(spec)
    assert sql == 'SELECT "amount" FROM "public"."orders" WHERE "amount" IN (%s, %s, %s) AND "amount" IN (%s, %s)'
    assert all(actual is expected for actual, expected in zip(params, values, strict=True))
    assert len(observed) == 1
    assert [pred["value_count"] for pred in observed[0]["args"]["predicates"]] == [3, 2]


def test_like_stringification_error_preserves_precedence(binary, connector):
    class BrokenText:
        def __str__(self):
            raise ValueError("unstringifiable")

    filters = [predicate("contains", [BrokenText()])]
    assert_parity(connector, query(from_datasource="a..b", filters=filters))
    with pytest.raises(ValueError, match="^unstringifiable$"):
        rust.compile_native(query(filters=filters, group_by=[field()]))


def test_neutral_types_match_every_oracle_key_in_one_batch(binary):
    sources = [variant for name in _NEUTRAL_BY_PG_TYPE
               for variant in [name, name.upper(), f"\x1c {name.swapcase()}\u0085"]]
    sources.extend(["", "user-defined", "tİmestamp", "int4", " BPCHAR "])
    assert rust.neutral_types_native(sources) == tuple(_neutral_type(source, None) for source in sources)


def test_discover_batches_the_whole_call_and_keeps_relation_source_type(binary, connector, monkeypatch):
    conn = FakeConnection(statement_results={
        "information_schema.schemata": [("public",), ("sales",)],
        "information_schema.tables": [(f"table_{i}",) for i in range(66)],
        "information_schema.columns": [
            (f"{name}_{i}", dtype, udt)
            for i in range(250)
            for name, dtype, udt in [("amount", None, "Numeric"), ("active", "BOOLEAN", "bool")]
        ],
    })
    connector._connection = conn
    monkeypatch.setenv(rust.NEUTRAL_TYPE_MODE_ENV, "rust")
    seen = []
    original = rust._invoke

    def classify(payload):
        request = json.loads(payload)
        assert request["op"] == "neutral_type"
        seen.append(request["args"]["sources"])
        return original(payload)

    monkeypatch.setattr(rust, "_invoke", classify)
    tables = connector.discover().tables
    assert len(tables) == 132
    assert all([(column.source_type, column.neutral_type) for column in table.columns]
               == [("Numeric", "decimal"), ("BOOLEAN", "boolean")] * 250 for table in tables)
    conn.statement_results["information_schema.columns"] = [("amount", None, "Numeric", "NO", 8, 2)]
    amount, = connector.discover_relation("public", "orders").columns
    assert (amount.source_type, amount.neutral_type, amount.nullable, amount.precision, amount.scale) == ("None", "decimal", False, 8, 2)
    assert seen == [["Numeric", "BOOLEAN"], ["Numeric"]]


def test_shadow_reports_native_match_for_values_and_errors(binary, connector, monkeypatch, caplog):
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=rust.__name__):
        assert connector.compile(query()) == ('SELECT "amount" FROM "public"."orders"', ())
        with pytest.raises(PostgresUnsupportedQueryError):
            connector.compile(query(select=[]))
    assert "op=compile status=match outcome=value" in caplog.text
    assert "op=compile status=match outcome=error" in caplog.text


def test_missing_binary_does_not_fall_back(connector, monkeypatch, tmp_path):
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, "rust")
    monkeypatch.setenv(rust.BINARY_ENV, str(tmp_path / "missing.exe"))
    monkeypatch.setattr(connector, "_compile_python", lambda _: pytest.fail("Python compiler ran"))
    with pytest.raises(rust.RustPostgresError, match="unavailable"):
        connector.compile(query())


@pytest.mark.parametrize("changes", [
    {"params": [{"pred": False, "value": 0}]},
    {"params": [{"pred": 0, "value": 5}]},
    {"params": []},
    {"output_names": ["hidden"]},
    {"sql": 'SELECT "amount" FROM "public"."other" WHERE "amount" = %s'},
    {"sql": 'SELECT "hidden" FROM "public"."orders" WHERE "amount" = %s'},
    {"sql": 'SELECT "amount" FROM "public"."orders" WHERE "amount" <> %s'},
    {"sql": 'SELECT "amount" FROM "public"."orders" WHERE "amount" = %s; SELECT 1'},
])
def test_tampered_compiler_replies_fail_closed(connector, monkeypatch, changes):
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, "rust")
    response = {"protocol": rust.PROTOCOL, "status": "ok", "result": {
        "sql": 'SELECT "amount" FROM "public"."orders" WHERE "amount" = %s',
        "params": [{"pred": 0, "value": 0}], "output_names": ["amount"], **changes,
    }}
    monkeypatch.setattr(rust, "_invoke", lambda _: json.dumps(response).encode())
    with pytest.raises(rust.RustPostgresError, match="unsupported response"):
        connector.compile(query(filters=[predicate("eq", ["masked"])]))
