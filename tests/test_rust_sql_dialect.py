from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from core import rust_sql_dialect as bridge
from core import sql_dialect
from core.rust_binary import workspace_binary
from core.sql_dialect import (
    DEFAULT_DIALECT,
    DIALECTS,
    SQLDialect,
    UnsupportedDialectError,
    format_sql_select,
    get_dialect,
)

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-sql-dialect")
LOGGER = "core.rust_sql_dialect"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release sql-dialect worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def test_rust_mode_rejects_corrupt_oversized_and_bad_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dialect = DIALECTS["postgres"]

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.sql_dialect.v1","status":"ok","result":"a","result":"b"}',
        b'{"protocol":"dataviz.sql_dialect.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","result":"a"}',
        b'{"protocol":"dataviz.sql_dialect.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.sql_dialect.v1","status":"rejected","reason":"bad_request"}',
        b'{"protocol":"dataviz.sql_dialect.v1","status":"oracle_error","code":"unknown","message":"x"}',
        b'{"protocol":"dataviz.sql_dialect.v1","status":"oracle_error","code":"empty_identifier","message":"wrong"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustSqlDialectError):
            dialect.quote_identifier("col")

    bad_dialect_resp = (
        b'{"protocol":"dataviz.sql_dialect.v1","status":"ok","dialect":'
        b'{"name":"Tampered","code":"postgres","open_quote":"\\x22",'
        b'"close_quote":"\\x22","supports_ilike":true,"date_format":"YYYY-MM-DD"}}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline: bad_dialect_resp
    )
    with pytest.raises(bridge.RustSqlDialectError):
        get_dialect("postgres")

    oversized_response = (
        b'{"protocol":"dataviz.sql_dialect.v1","status":"ok","result":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline: oversized_response
    )
    with pytest.raises(bridge.RustSqlDialectError):
        dialect.quote_identifier("col")

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    bad_strict: Any = "yes"
    with pytest.raises(bridge.RustSqlDialectError):
        get_dialect("postgres", strict=bad_strict)

    bad_cols: Any = "not_a_list"
    with pytest.raises(bridge.RustSqlDialectError):
        dialect.format_column_list(bad_cols)

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 16)
    with pytest.raises(bridge.RustSqlDialectError):
        dialect.quote_identifier("col")


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = (
        b'{"protocol":"dataviz.sql_dialect.v1","op":"get_dialect",'
        b'"connection_class":"postgres","strict":true,"strict":false}'
    )
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    parsed = bridge.parse_response(raw)
    assert parsed == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = (
        b'{"protocol":"dataviz.sql_dialect.v1","op":"get_dialect",'
        b'"connection_class":"postgres","strict":true}{}'
    )
    raw_trailing = bridge._invoke(
        trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS
    )
    parsed_trailing = bridge.parse_response(raw_trailing)
    assert parsed_trailing == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_get_dialect_parity_strict_fallback_aliases_and_case(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    inputs: list[tuple[str | None, bool]] = [
        (None, True),
        ("  Amazon Redshift \n", True),
        ("PostgreSQL", True),
        ("SQL Server", True),
        ("mysql", True),
        ("Google BigQuery", True),
        ("unknown_db", False),
    ]
    for conn_class, strict in inputs:
        expected = sql_dialect._get_dialect_python(conn_class, strict=strict)
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        dispatched = get_dialect(conn_class, strict=strict)
        assert dispatched is expected

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert get_dialect("PostgreSQL", strict=True) is DIALECTS["postgres"]

    for bad_conn in ("unknown_db", "   "):
        with pytest.raises(UnsupportedDialectError) as py_exc:
            sql_dialect._get_dialect_python(bad_conn, strict=True)
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(UnsupportedDialectError) as mode_exc:
            get_dialect(bad_conn, strict=True)
        assert str(mode_exc.value) == str(py_exc.value)


def test_quote_identifier_parity_keywords_quotes_unicode_and_errors(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    samples = [
        "id",
        "  trimmed_col  ",
        "select",
        "Order_ID",
        "my column",
        "123",
        'odd"name',
        "col]bracket",
        "col`tick",
        "año_1",
        "\u01c5_title",
        "a\u0300_combining",
    ]
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for dialect in (DIALECTS["postgres"], DIALECTS["sqlserver"], DIALECTS["mysql"]):
        for sample in samples:
            expected = dialect._quote_identifier_python(sample)
            assert dialect.quote_identifier(sample) == expected, (dialect.code, sample)

    custom = SQLDialect(name="Custom", code="custom", open_quote="[", close_quote="]")
    assert custom.quote_identifier("a]b") == "[a]]b]"

    for invalid_ident in ("", "col\x00name"):
        with pytest.raises(ValueError) as py_exc:
            DIALECTS["postgres"]._quote_identifier_python(invalid_ident)
        with pytest.raises(ValueError) as mode_exc:
            DIALECTS["postgres"].quote_identifier(invalid_ident)
        assert str(mode_exc.value) == str(py_exc.value)


def test_quote_qualified_name_and_format_sql_select_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    part_cases: list[tuple[str, ...]] = [
        ("public", "users"),
        ("[sales]", 'odd"name'),
        ("", "  ", "dbo", "[Orders]"),
    ]
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    for dialect in (DIALECTS["postgres"], DIALECTS["sqlserver"], DIALECTS["mysql"]):
        for parts in part_cases:
            assert dialect.quote_qualified_name(*parts) == dialect._quote_qualified_name_python(*parts)
        cols = ["a", "b", "c"]
        assert dialect.format_column_list(cols, indent="    ") == dialect._format_column_list_python(
            cols, indent="    "
        )

    for bad_parts in ((), ("public", "a\x00b")):
        with pytest.raises(ValueError) as py_exc:
            DIALECTS["postgres"]._quote_qualified_name_python(*bad_parts)
        with pytest.raises(ValueError) as mode_exc:
            DIALECTS["postgres"].quote_qualified_name(*bad_parts)
        assert str(mode_exc.value) == str(py_exc.value)

    select_cases: list[dict[str, Any]] = [
        {
            "columns": ["id", "name", "select"],
            "schema": "public",
            "table": "users",
            "where_clause": None,
            "dialect": None,
            "comment_header": None,
        },
        {
            "columns": ["Order ID", "Sales]Amount"],
            "schema": "[dbo]",
            "table": "[Fact Sales]",
            "where_clause": "[Sales]]Amount] > 100",
            "dialect": DIALECTS["sqlserver"],
            "comment_header": "Filtered query",
        },
    ]
    for case in select_cases:
        expected_sql = sql_dialect._format_sql_select_python(**case)
        assert format_sql_select(**case) == expected_sql

    for bad_select in (
        {"columns": [], "schema": "public", "table": "users"},
        {"columns": ["id\x00"], "schema": "public", "table": "users"},
    ):
        with pytest.raises(ValueError) as py_exc:
            sql_dialect._format_sql_select_python(**bad_select)
        with pytest.raises(ValueError) as mode_exc:
            format_sql_select(**bad_select)
        assert str(mode_exc.value) == str(py_exc.value)
        assert DEFAULT_DIALECT == DIALECTS["redshift"]
