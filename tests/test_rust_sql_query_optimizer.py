from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core import rust_sql_query_optimizer as bridge
from core.rust_binary import workspace_binary
from core.sql_dialect import UnsupportedDialectError
from core.sql_query_optimizer import (
    OptimizedQuery,
    generate_create_view_sql,
    generate_optimized_queries,
    generate_optimized_queries_with_filters,
    rewrite_select_star,
)

ROOT = Path(__file__).resolve().parent.parent
BINARY = (
    workspace_binary("dataviz-sql-query-optimizer")
)
LOGGER = "core.rust_sql_query_optimizer"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release sql-query-optimizer worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _make_audit(datasources: list[Any]) -> Any:
    return SimpleNamespace(datasources=datasources)


def _sample_datasource(
    name: str = "orders",
    caption: str = "Orders DS",
    table: str | None = "[orders]",
    schema: str | None = "[public]",
    connection_class: str | None = "postgres",
    used_columns: int = 2,
    total_columns: int = 4,
    usage_percent: float = 50.0,
    columns: list[Any] | None = None,
) -> Any:
    if columns is None:
        columns = [
            SimpleNamespace(name="[none:select:nk]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[amount]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[calc]", is_used=True, is_calculated=True),
        ]
    return SimpleNamespace(
        name=name,
        caption=caption,
        table=table,
        schema=schema,
        connection_class=connection_class,
        used_columns=used_columns,
        total_columns=total_columns,
        usage_percent=usage_percent,
        columns=columns,
    )


def test_rust_mode_rejects_corrupt_oversized_and_bad_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    ds = _sample_datasource()
    monkeypatch.setattr(
        "core.sql_query_optimizer.audit_tableau_file",
        lambda _path: _make_audit([ds]),
    )

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","queries":[],"queries":[]}',
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","num":NaN}',
        b'{"protocol":"wrong","status":"ok","queries":[]}',
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","unexpected":1}',
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","queries":[]}',
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","queries":[{"source_index":99,"datasource_name":"x","schema":"s","table":"t","original_columns":1,"used_columns":1,"columns":["a"],"sql":"s","savings_percent":0.0,"datasource_id":"d","db_type":null}]}',
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"rejected","reason":"bad"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustSqlQueryOptimizerError):
            generate_optimized_queries_with_filters("fixture.twb")

    oversized_response = (
        b'{"protocol":"dataviz.sql_query_optimizer.v1","status":"ok","sql":"'
        + b"a" * (bridge.MAX_RESPONSE_BYTES + 1)
        + b'"}'
    )
    monkeypatch.setattr(
        bridge, "_invoke", lambda _payload, _deadline, r=oversized_response: r
    )
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        rewrite_select_star("SELECT * FROM t", ["a"])

    monkeypatch.undo()
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))

    monkeypatch.setattr(
        "core.sql_query_optimizer.audit_tableau_file",
        lambda _path: "not an audit",
    )
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        generate_optimized_queries_with_filters("fixture.twb")

    bad_query: Any = "not a query"
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        generate_create_view_sql(bad_query)

    bad_cols: Any = "not_a_list"
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        rewrite_select_star("SELECT * FROM t", bad_cols)

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 32)
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        rewrite_select_star("SELECT * FROM some_long_table_name", ["col_a", "col_b"])


def test_rust_worker_rejects_duplicate_json_keys_and_trailing_data() -> None:
    dup = b'{"protocol":"dataviz.sql_query_optimizer.v1","op":"rewrite_select_star","sql_query":"SELECT * FROM t","used_columns":["a"],"op":"rewrite_select_star"}'
    raw = bridge._invoke(dup, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS)
    assert bridge.parse_response(raw) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_duplicate_key",
    }

    trailing = b'{"protocol":"dataviz.sql_query_optimizer.v1","op":"rewrite_select_star","sql_query":"SELECT * FROM t","used_columns":["a"]}{}'
    raw_trailing = bridge._invoke(
        trailing, bridge.time.monotonic() + bridge.TIMEOUT_SECONDS
    )
    assert bridge.parse_response(raw_trailing) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "json_trailing_data",
    }


def test_parameterized_filter_validation_and_3_mode_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sentinel_obj = object()
    ds_low = _sample_datasource(
        name="ds_low",
        caption="Low Caption",
        table="[low_tbl]",
        schema="[public]",
        connection_class="postgres",
        used_columns=3,
        total_columns=4,
        usage_percent=75.0,
        columns=[
            SimpleNamespace(name="[id]", is_used=True, is_calculated=False),
        ],
    )
    ds_high = _sample_datasource(
        name="ds_high",
        caption="High Caption",
        table="[high_tbl]",
        schema=None,
        connection_class=None,
        used_columns=1,
        total_columns=10,
        usage_percent=10.0,
        columns=[
            SimpleNamespace(name="[none:order:nk]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[ignored_calc]", is_used=True, is_calculated=True),
        ],
    )
    skipped_dup = _sample_datasource(
        name="ds_low",
        caption="Dup",
        table="[bad]",
        connection_class="unsupported_backend",
    )
    skipped_zero = _sample_datasource(
        name="ds_zero",
        caption="Zero",
        table="[bad]",
        connection_class="unsupported_backend",
        used_columns=0,
    )
    skipped_calc_only = _sample_datasource(
        name="ds_calc",
        caption="CalcOnly",
        table="[bad]",
        connection_class="unsupported_backend",
        used_columns=1,
        columns=[SimpleNamespace(name="[c]", is_used=True, is_calculated=True)],
    )
    skipped_empty_table = _sample_datasource(
        name="ds_empty_tbl",
        caption="EmptyTbl",
        table="[]",
        connection_class="unsupported_backend",
        used_columns=1,
        columns=[SimpleNamespace(name="[c]", is_used=True, is_calculated=False)],
    )
    audit = _make_audit(
        [
            ds_low,
            skipped_dup,
            skipped_zero,
            skipped_calc_only,
            skipped_empty_table,
            ds_high,
        ]
    )
    monkeypatch.setattr("core.sql_query_optimizer.audit_tableau_file", lambda _path: audit)

    filters = {
        "ds_low": {"sql": "id = %s AND tag = %s", "params": [42, sentinel_obj]},
        "High Caption": ("region = %s", ["EMEA"]),
    }

    results_by_mode: dict[str, list[OptimizedQuery]] = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        out = generate_optimized_queries_with_filters("workbook.twb", filters)
        results_by_mode[mode] = out
        assert [q.datasource_id for q in out] == ["ds_high", "ds_low"]
        assert out[0].parameters == ("EMEA",)
        assert out[1].parameters == (42, sentinel_obj)
        assert "WHERE region = %s" in out[0].sql
        assert "No detectada (usando sintaxis Redshift)" in out[0].sql
        assert "WHERE id = %s AND tag = %s" in out[1].sql

    assert bridge._same(results_by_mode["rust"], results_by_mode["python"])
    assert bridge._same(results_by_mode["shadow"], results_by_mode["python"])

    bad_filters: list[tuple[dict[str, Any], type[Exception]]] = [
        ({"ds_low": "unsafe"}, TypeError),
        ({"ds_low": ("x = %s",)}, TypeError),
        ({"ds_low": {"sql": "   ", "params": ()}}, ValueError),
        ({"ds_low": ("", ())}, ValueError),
        ({"ds_low": {"sql": "x = %s", "params": "abc"}}, TypeError),
        ({"ds_low": ("x = %s", b"bytes")}, TypeError),
    ]
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for bad_filter, exc_type in bad_filters:
            with pytest.raises(exc_type):
                generate_optimized_queries_with_filters("workbook.twb", bad_filter)

        falsy_out = generate_optimized_queries_with_filters(
            "workbook.twb", {"ds_low": "", "High Caption": ()}
        )
        assert falsy_out[0].parameters == ()
        assert "-- WHERE [agregar filtros según análisis de filtros]" in falsy_out[0].sql

    bad_dialect_audit = _make_audit([_sample_datasource(connection_class="made_up_db")])
    monkeypatch.setattr(
        "core.sql_query_optimizer.audit_tableau_file", lambda _path: bad_dialect_audit
    )
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with pytest.raises(UnsupportedDialectError):
            generate_optimized_queries_with_filters("workbook.twb")


def test_dialect_identifier_quoting_and_create_view_3_mode_parity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ds_pg = _sample_datasource(
        name="pg_ds",
        caption="PG",
        table='[odd"table]',
        schema="[sales]",
        connection_class="postgres",
        used_columns=4,
        total_columns=8,
        usage_percent=50.0,
        columns=[
            SimpleNamespace(name="[none:select:nk]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[sum:table:qk]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[amount]", is_used=True, is_calculated=False),
            SimpleNamespace(name='[odd"col]', is_used=True, is_calculated=False),
        ],
    )
    ds_mssql = _sample_datasource(
        name="ms_ds",
        caption="MSSQL",
        table="[FactSales]",
        schema="[dbo]",
        connection_class="sqlserver",
        used_columns=2,
        total_columns=10,
        usage_percent=20.0,
        columns=[
            SimpleNamespace(name="[col]one]", is_used=True, is_calculated=False),
            SimpleNamespace(name="[user]", is_used=True, is_calculated=False),
        ],
    )
    ds_mysql = _sample_datasource(
        name="my_ds",
        caption="MySQL",
        table="[events]",
        schema="",
        connection_class="mysql",
        used_columns=1,
        total_columns=5,
        usage_percent=20.0,
        columns=[
            SimpleNamespace(name="[col`one]", is_used=True, is_calculated=False),
        ],
    )
    monkeypatch.setattr(
        "core.sql_query_optimizer.audit_tableau_file",
        lambda _path: _make_audit([ds_pg, ds_mssql, ds_mysql]),
    )

    by_mode: dict[str, list[OptimizedQuery]] = {}
    views_by_mode: dict[str, list[str]] = {}
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        queries = generate_optimized_queries("wb.twb")
        by_mode[mode] = queries
        views_by_mode[mode] = [
            generate_create_view_sql(q, view_suffix="_v2") for q in queries
        ]

    assert bridge._same(by_mode["rust"], by_mode["python"])
    assert views_by_mode["rust"] == views_by_mode["python"]

    pg_query = next(q for q in by_mode["rust"] if q.datasource_id == "pg_ds")
    assert 'FROM sales."odd""table"' in pg_query.sql
    assert '"select",\n    "table",\n    amount,\n    "odd""col"' in pg_query.sql

    ms_query = next(q for q in by_mode["rust"] if q.datasource_id == "ms_ds")
    assert "FROM [dbo].[FactSales]" in ms_query.sql
    assert "[col]]one],\n    [user]" in ms_query.sql

    my_query = next(q for q in by_mode["rust"] if q.datasource_id == "my_ds")
    assert "FROM `events`" in my_query.sql
    assert "`col``one`" in my_query.sql

    ms_view = views_by_mode["rust"][0]
    assert "CREATE OR ALTER VIEW [dbo].[FactSales_v2] AS" in ms_view
    pg_view = views_by_mode["rust"][2]
    assert 'CREATE OR REPLACE VIEW sales."odd""table_v2" AS' in pg_view

    bad_ident_query = OptimizedQuery(
        datasource_name="Bad",
        schema="",
        table="   ",
        original_columns=1,
        used_columns=1,
        columns=["a"],
        sql="",
        savings_percent=0.0,
        datasource_id="bad",
        db_type="postgres",
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustSqlQueryOptimizerError):
        generate_create_view_sql(bad_ident_query)


def test_rewrite_select_star_3_mode_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    cases = [
        ("SELECT * FROM orders", ["id", "amount"]),
        ("select\n  *\nfrom sales where year = 2025", ["region", "price$usd"]),
        ("WITH cte AS (SELECT * , 1 FROM a) SELECT * FROM cte", ["c1", "c2"]),
        ("SELECT * FROM t", []),
        ("SELECT id, name FROM users", ["id"]),
    ]
    outputs: dict[str, list[str]] = {}
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        outputs[mode] = [rewrite_select_star(sql, cols) for sql, cols in cases]

    assert outputs["rust"] == outputs["python"]
    assert outputs["rust"][0] == "SELECT id, amount FROM orders"
    assert outputs["rust"][1] == "SELECT region, price$usd from sales where year = 2025"
    assert outputs["rust"][2] == "WITH cte AS (SELECT c1, c2 , 1 FROM a) SELECT * FROM cte"
    assert outputs["rust"][3] == "SELECT  FROM t"
    assert outputs["rust"][4] == "SELECT id, name FROM users"
