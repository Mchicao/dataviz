from __future__ import annotations

import json
import logging
import math
import tracemalloc
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, date, datetime, time, timedelta, tzinfo
from decimal import ROUND_DOWN, Decimal, Inexact, localcontext
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.runtime.errors import (
    DataVizRuntimeError,
    OpaqueDAXExecutionUnavailableError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.rust_executor import (
    RustQueryConfig,
    RustQueryError,
    RustQueryEvaluationError,
    RustQueryProtocolError,
    RustQueryResourceError,
    RustQueryUnsupported,
    build_execute_request,
    datasets_match,
    execute_rust_query,
)
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    RLSIntent,
    SemanticModel,
)
from core.rust_binary import workspace_binary


def _runtime_binary() -> Path:
    binary = workspace_binary("dataviz-query-runtime")
    if not binary.is_file():
        pytest.skip("Build the release dataviz-query-runtime binary first.")
    return binary


def _rust_config(**overrides: Any) -> RustQueryConfig:
    params: dict[str, Any] = {"mode": "rust", "binary": _runtime_binary()}
    params.update(overrides)
    return RustQueryConfig(**params)


def _python_executor(model: SemanticModel | None = None) -> QueryExecutor:
    executor = QueryExecutor(model=model)
    executor._rust_config = RustQueryConfig(mode="python")
    return executor


def test_default_config_is_python(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("DATAVIZ_QUERY_RUNTIME_MODE", raising=False)
    monkeypatch.delenv("DATAVIZ_QUERY_RUNTIME_BINARY", raising=False)
    cfg = RustQueryConfig.from_environment()
    assert cfg.mode == "python"
    assert cfg.binary is None


@pytest.mark.parametrize("setting", ["precision", "rounding", "traps"])
def test_native_rejects_nondefault_decimal_context(setting: str) -> None:
    dataset = Dataset.from_records("t", [{"v": Decimal("1.234567890123456789012345678901")}])
    query = QuerySpec(from_datasource="t", select=[SelectItem(
        Expression(kind="binary", op="add", children=(
            Expression(kind="field_ref", name="v"), Expression(kind="literal", value=1),
        )), alias="r",
    )])
    executor = QueryExecutor()
    executor._rust_config = _rust_config()
    python = _python_executor()
    with localcontext() as context:
        if setting == "precision":
            context.prec = 12
        elif setting == "rounding":
            context.rounding = ROUND_DOWN
        else:
            context.traps[Inexact] = True
        if setting == "traps":
            with pytest.raises(Inexact):
                python.execute(query, dataset)
        else:
            expected = Decimal("2.23456789012") if setting == "precision" else Decimal("2.234567890123456789012345678")
            assert python.execute(query, dataset).rows[0]["r"] == expected
        with pytest.raises(RustQueryUnsupported):
            executor.execute(query, dataset)


def test_bigint_decimal_neg_zero_and_exact_type_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    cfg = _rust_config()
    ds = Dataset.from_records(
        "ledger",
        [
            {
                "id": 9007199254740993,
                "amt": Decimal("10.50"),
                "flt": -0.0,
                "rnd": 2.675,
                "flag": True,
            },
            {
                "id": 9007199254740994,
                "amt": Decimal("20.50"),
                "flt": 0.0,
                "rnd": 2.5,
                "flag": False,
            },
        ],
        columns=("id", "amt", "flt", "rnd", "flag"),
    )
    query = QuerySpec(
        from_datasource="ledger",
        select=[
            SelectItem(Expression(kind="field_ref", name="id"), alias="id"),
            SelectItem(Expression(kind="field_ref", name="amt"), alias="amt"),
            SelectItem(Expression(kind="field_ref", name="flt"), alias="flt"),
            SelectItem(
                Expression(
                    kind="func",
                    name="round",
                    children=(
                        Expression(kind="field_ref", name="rnd"),
                        Expression(kind="literal", value=2),
                    ),
                ),
                alias="rounded_f",
            ),
            SelectItem(
                Expression(
                    kind="func",
                    name="round",
                    children=(Expression(kind="field_ref", name="amt"),),
                ),
                alias="rounded_d",
            ),
            SelectItem(
                Expression(
                    kind="binary",
                    op="add",
                    children=(
                        Expression(kind="field_ref", name="amt"),
                        Expression(kind="field_ref", name="flag"),
                    ),
                ),
                alias="dec_plus_bool",
            ),
            SelectItem(
                Expression(
                    kind="binary",
                    op="add",
                    children=(
                        Expression(kind="field_ref", name="amt"),
                        Expression(kind="field_ref", name="rnd"),
                    ),
                ),
                alias="dec_plus_float",
            ),
        ],
        sort_by=[SortKey(Expression(kind="field_ref", name="id"), direction="desc")],
    )
    py_res = _python_executor().execute(query, ds)
    ex_rust = QueryExecutor()
    ex_rust._rust_config = cfg
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )
    rs_res = ex_rust.execute(query, ds)
    assert datasets_match(py_res, rs_res)
    assert rs_res.rows[0]["id"] == 9007199254740994
    assert rs_res.rows[1]["id"] == 9007199254740993
    assert type(rs_res.rows[0]["amt"]) is Decimal
    assert rs_res.rows[0]["amt"].as_tuple() == Decimal("20.50").as_tuple()
    assert math.copysign(1.0, rs_res.rows[1]["flt"]) == -1.0
    assert rs_res.rows[1]["rounded_f"] == 2.67
    assert rs_res.rows[0]["rounded_d"].as_tuple() == Decimal("20").as_tuple()
    assert rs_res.rows[0]["dec_plus_bool"].as_tuple() == Decimal("20.50").as_tuple()
    assert rs_res.rows[1]["dec_plus_bool"].as_tuple() == Decimal("11.50").as_tuple()
    assert rs_res.rows[0]["dec_plus_float"] is None


def test_predicates_grouping_median_sort_and_limit_parity() -> None:
    cfg = _rust_config()
    ds = Dataset.from_records(
        "items",
        [
            {"k": "b", "v": 10, "s": "Straße", "n": 1, "dt": date(2026, 1, 1)},
            {"k": None, "v": 20, "s": "other", "n": True, "dt": date(2026, 1, 2)},
            {"k": "a", "v": 10, "s": "strasse", "n": 1, "dt": date(2026, 1, 3)},
            {"k": "a", "v": 30, "s": "STRASSE", "n": 2, "dt": None},
        ],
        columns=("k", "v", "s", "n", "dt"),
    )
    query = QuerySpec(
        from_datasource="items",
        select=[
            SelectItem(Expression(kind="field_ref", name="k"), alias="k"),
            SelectItem(
                Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="v"),),
                ),
                alias="total",
            ),
            SelectItem(
                Expression(
                    kind="agg",
                    name="avg",
                    children=(Expression(kind="field_ref", name="v"),),
                ),
                alias="avg_v",
            ),
            SelectItem(
                Expression(
                    kind="agg",
                    name="median",
                    children=(Expression(kind="field_ref", name="v"),),
                ),
                alias="med_v",
            ),
            SelectItem(
                Expression(
                    kind="agg",
                    name="count_distinct",
                    children=(Expression(kind="field_ref", name="n"),),
                ),
                alias="cd",
            ),
        ],
        filters=[
            Predicate(
                op="ne",
                expression=Expression(kind="field_ref", name="n"),
                values=[True],
            ),
            Predicate(
                op="contains",
                expression=Expression(kind="field_ref", name="s"),
                values=["STRASSE"],
            ),
        ],
        group_by=[Expression(kind="field_ref", name="k")],
        sort_by=[
            SortKey(Expression(kind="field_ref", name="total"), direction="asc"),
            SortKey(Expression(kind="field_ref", name="k"), direction="desc"),
        ],
        limit=2,
    )
    py_res = _python_executor().execute(query, ds)
    ex_rust = QueryExecutor()
    ex_rust._rust_config = cfg
    rs_res = ex_rust.execute(query, ds)
    assert datasets_match(py_res, rs_res)
    assert [row["k"] for row in rs_res.rows] == ["b", "a"]


def _average_elapsed_days() -> QuerySpec:
    elapsed = Expression(
        kind="func",
        name="date_diff",
        children=(Expression(kind="field_ref", name="start"), Expression(kind="field_ref", name="end")),
    )
    return QuerySpec(
        from_datasource="events",
        select=[SelectItem(Expression(kind="agg", name="avg", children=(elapsed,)), alias="days")],
    )


def test_date_diff_average_iso_and_typed_values() -> None:
    dataset = Dataset.from_records(
        "events",
        [
            {"start": "2020-01-01T00:00:00", "end": "2020-02-09T00:00:00"},
            {"start": "2024-02-28", "end": "2024-03-01 00:00:00"},
            {"start": "2024-01-02T00:00:00.000001", "end": "2024-01-02T00:00:00"},
            {"start": "2024-01-01T23:00:00Z", "end": "2024-01-02T23:30:00+02:00"},
            {"start": date(2024, 1, 1), "end": date(2024, 1, 4)},
            {"start": None, "end": "2024-03-01"},
            {"start": "2024-01-01", "end": None},
        ],
    )
    query = _average_elapsed_days()
    expected = _python_executor().execute(query, dataset)
    assert expected.rows[0]["days"] == (39 + 2 - 1 + 0 + 3) / 5
    native = QueryExecutor()
    native._rust_config = _rust_config()
    assert datasets_match(expected, native.execute(query, dataset))


@pytest.mark.parametrize("end", ["", "2024-02-30", "2024-01-02T00:00:00Z"])
def test_date_diff_rejects_incompatible_iso_strings(end: str) -> None:
    dataset = Dataset.from_records("events", [{"start": "2024-01-01", "end": end}])
    query = _average_elapsed_days()
    with pytest.raises(UnknownFieldError):
        _python_executor().execute(query, dataset)
    native = QueryExecutor()
    native._rust_config = _rust_config()
    with pytest.raises(RustQueryEvaluationError):
        native.execute(query, dataset)


def test_dates_datetimes_strings_and_empty_groups_parity() -> None:
    cfg = _rust_config()
    dt_start = datetime(2026, 3, 1, 12, 0, 0, tzinfo=UTC)
    dt_end = datetime(2026, 3, 1, 11, 59, 59, tzinfo=UTC)
    ds = Dataset.from_records(
        "events",
        [
            {
                "d": date(2026, 1, 1),
                "ts1": dt_start,
                "ts2": dt_end,
                "t": time(9, 30, 15, 123456),
                "txt": "  héllo-world  ",
            }
        ],
        columns=("d", "ts1", "ts2", "t", "txt"),
    )
    query = QuerySpec(
        from_datasource="events",
        select=[
            SelectItem(
                Expression(
                    kind="func",
                    name="date_add",
                    children=(
                        Expression(kind="field_ref", name="d"),
                        Expression(kind="literal", value="days"),
                        Expression(kind="literal", value=7),
                    ),
                ),
                alias="d_plus",
            ),
            SelectItem(
                Expression(
                    kind="func",
                    name="date_diff",
                    children=(
                        Expression(kind="field_ref", name="ts1"),
                        Expression(kind="field_ref", name="ts2"),
                    ),
                ),
                alias="diff_neg",
            ),
            SelectItem(
                Expression(
                    kind="func",
                    name="substring",
                    children=(
                        Expression(
                            kind="func",
                            name="trim",
                            children=(Expression(kind="field_ref", name="txt"),),
                        ),
                        Expression(kind="literal", value=1),
                        Expression(kind="literal", value=4),
                    ),
                ),
                alias="sub",
            ),
            SelectItem(
                Expression(
                    kind="func",
                    name="split",
                    children=(
                        Expression(
                            kind="func",
                            name="trim",
                            children=(Expression(kind="field_ref", name="txt"),),
                        ),
                        Expression(kind="literal", value="-"),
                        Expression(kind="literal", value=2),
                    ),
                ),
                alias="part2",
            ),
            SelectItem(Expression(kind="field_ref", name="t"), alias="tm"),
        ],
        filters=[
            Predicate(
                op="eq",
                expression=Expression(kind="field_ref", name="d"),
                values=["2026-W01-4"],
            )
        ],
    )
    py_res = _python_executor().execute(query, ds)
    ex_rust = QueryExecutor()
    ex_rust._rust_config = cfg
    rs_res = ex_rust.execute(query, ds)
    assert datasets_match(py_res, rs_res)
    assert rs_res.rows[0]["diff_neg"] == -1
    assert rs_res.rows[0]["sub"] == "éllo"
    assert rs_res.rows[0]["part2"] == "world"

    empty_ds = Dataset(name="empty", columns=("a",), rows=())
    agg_empty = QuerySpec(
        from_datasource="empty",
        select=[
            SelectItem(
                Expression(
                    kind="agg",
                    name="count",
                    children=(Expression(kind="field_ref", name="a"),),
                ),
                alias="c",
            ),
            SelectItem(
                Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="a"),),
                ),
                alias="s",
            ),
        ],
    )
    ex_py = _python_executor()
    assert datasets_match(ex_py.execute(agg_empty, empty_ds), ex_rust.execute(agg_empty, empty_ds))


def test_calculated_fields_entity_scoping_cycles_lookup_and_parameters() -> None:
    cfg = _rust_config()
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="alpha",
                fields=[
                    Field(name="val", data_type=DataType.INTEGER),
                    Field(
                        name="shadow",
                        data_type=DataType.INTEGER,
                        expression=Expression(
                            kind="binary",
                            op="add",
                            children=(
                                Expression(kind="literal", value=100),
                                Expression(kind="parameter_ref", name="p"),
                            ),
                        ),
                    ),
                    Field(
                        name="cyc",
                        data_type=DataType.INTEGER,
                        expression=Expression(kind="field_ref", name="cyc"),
                    ),
                ],
            ),
            Entity(
                name="beta",
                fields=[
                    Field(name="val", data_type=DataType.INTEGER),
                    Field(
                        name="shadow",
                        data_type=DataType.INTEGER,
                        expression=Expression(kind="literal", value=200),
                    ),
                ],
            ),
        ],
        metrics=[
            Metric(
                name="cyc",
                entity="alpha",
                expression=Expression(kind="field_ref", name="shadow"),
            ),
            Metric(
                name="tot",
                entity="alpha",
                expression=Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="shadow"),),
                ),
            ),
        ],
        parameters=[
            Parameter(name="p", data_type=DataType.INTEGER, default_value=5),
            Parameter(
                name="wanted",
                data_type=DataType.STRING,
                is_set=True,
                default_value=(1,),
            ),
        ],
    )
    ds_alpha = Dataset.from_records("alpha", [{"val": 1, "shadow": -999}], columns=("val", "shadow"))
    ds_beta = Dataset.from_records("beta", [{"val": 1, "shadow": -999}], columns=("val", "shadow"))

    q_alpha = QuerySpec(
        from_datasource="alpha",
        select=[
            SelectItem(Expression(kind="field_ref", name="shadow"), alias="calc"),
            SelectItem(Expression(kind="measure_ref", name="cyc"), alias="m_same_name"),
            SelectItem(
                Expression(
                    kind="conditional",
                    children=(
                        Expression(kind="literal", value=True),
                        Expression(kind="literal", value=7),
                        Expression(kind="field_ref", name="cyc"),
                    ),
                ),
                alias="lazy_ok",
            ),
            SelectItem(
                Expression(kind="lookup_map", name="val", value={"1": "one"}),
                alias="lk",
            ),
            SelectItem(
                Expression(kind="set_membership", name="wanted", entity="val", value=(1,)),
                alias="in_set",
            ),
        ],
        parameters={"p": 10},
        selections=[Predicate(op="eq", expression=Expression(kind="field_ref", name="val"), values=[1])],
    )
    q_beta = QuerySpec(
        from_datasource="beta",
        select=[SelectItem(Expression(kind="field_ref", name="shadow"), alias="calc")],
    )

    ex_py = _python_executor(model=model)
    ex_rs = QueryExecutor(model=model)
    ex_rs._rust_config = cfg

    assert datasets_match(ex_py.execute(q_alpha, ds_alpha), ex_rs.execute(q_alpha, ds_alpha))
    assert ex_rs.execute(q_alpha, ds_alpha).rows[0]["calc"] == 110
    assert ex_rs.execute(q_alpha, ds_alpha).rows[0]["m_same_name"] == 110
    assert ex_rs.execute(q_alpha, ds_alpha).rows[0]["lk"] == "one"
    assert ex_rs.execute(q_alpha, ds_alpha).rows[0]["in_set"] is True
    assert ex_rs.execute(q_beta, ds_beta).rows[0]["calc"] == 200

    q_cycle_hit = QuerySpec(
        from_datasource="alpha",
        select=[SelectItem(Expression(kind="field_ref", name="cyc"), alias="bad")],
    )
    with pytest.raises(UnknownFieldError):
        ex_rs.execute(q_cycle_hit, ds_alpha)


def test_rls_still_enforced_in_python_before_rust_and_concurrent_isolation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cfg = _rust_config()
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sec",
        entities=[
            Entity(
                name="orders",
                fields=[
                    Field(name="tenant_id", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.INTEGER),
                ],
            )
        ],
        rls_intents=[
            RLSIntent(
                name="tenant_iso",
                entity="orders",
                expression=Expression(
                    kind="binary",
                    op="eq",
                    children=(
                        Expression(kind="field_ref", name="tenant_id"),
                        Expression(kind="principal", name="tenant_id"),
                    ),
                ),
            )
        ],
    )
    ds = Dataset.from_records(
        "orders",
        [
            {"tenant_id": "t1", "amount": 10},
            {"tenant_id": "t2", "amount": 999},
            {"tenant_id": "t1", "amount": 25},
        ],
        columns=("tenant_id", "amount"),
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(
                Expression(
                    kind="agg",
                    name="sum",
                    children=(Expression(kind="field_ref", name="amount"),),
                ),
                alias="total",
            )
        ],
    )
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )
    captured_payloads: list[dict[str, Any]] = []
    orig_build = build_execute_request

    def spy_build(**kwargs: Any) -> bytes:
        raw = orig_build(**kwargs)
        captured_payloads.append(json.loads(raw))
        return raw

    monkeypatch.setattr("apps.dataviz_service.runtime.rust_executor.build_execute_request", spy_build)

    principal_t1 = Principal(
        id="u1",
        tenant_id="t1",
        issuer="https://idp.example",
        audiences=frozenset({"dataviz"}),
        expires_at=datetime(2030, 1, 1, tzinfo=UTC),
    )
    ex_t1 = QueryExecutor(model=model, principal=principal_t1)
    ex_t1._rust_config = cfg
    res_t1 = ex_t1.execute(query, ds)
    assert res_t1.rows == ({"total": 35},)
    assert len(captured_payloads) == 1
    assert len(captured_payloads[0]["rows"]) == 2

    ex_anon = QueryExecutor(model=model, principal=None)
    ex_anon._rust_config = cfg
    with pytest.raises(SemanticRLSUnavailableError):
        ex_anon.execute(query, ds)

    monkeypatch.undo()
    shared_exec = QueryExecutor(
        model=SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION,
            name="multi",
            entities=[
                Entity(
                    name="e1",
                    fields=[
                        Field(name="k", data_type=DataType.INTEGER),
                        Field(
                            name="v",
                            data_type=DataType.INTEGER,
                            expression=Expression(
                                kind="binary",
                                op="add",
                                children=(
                                    Expression(kind="field_ref", name="k"),
                                    Expression(kind="parameter_ref", name="p"),
                                ),
                            ),
                        ),
                    ],
                ),
                Entity(
                    name="e2",
                    fields=[
                        Field(name="k", data_type=DataType.INTEGER),
                        Field(
                            name="v",
                            data_type=DataType.INTEGER,
                            expression=Expression(
                                kind="binary",
                                op="mul",
                                children=(
                                    Expression(kind="field_ref", name="k"),
                                    Expression(kind="parameter_ref", name="p"),
                                ),
                            ),
                        ),
                    ],
                ),
            ],
            parameters=[Parameter(name="p", data_type=DataType.INTEGER, default_value=1)],
        )
    )
    shared_exec._rust_config = cfg
    ds1 = Dataset.from_records("e1", [{"k": 3}], columns=("k",))
    ds2 = Dataset.from_records("e2", [{"k": 3}], columns=("k",))

    def worker(i: int) -> tuple[int, int]:
        if i % 2 == 0:
            q = QuerySpec(
                from_datasource="e1",
                select=[SelectItem(Expression(kind="field_ref", name="v"), alias="v")],
                parameters={"p": i},
            )
            return i, shared_exec.execute(q, ds1).rows[0]["v"]
        q = QuerySpec(
            from_datasource="e2",
            select=[SelectItem(Expression(kind="field_ref", name="v"), alias="v")],
            parameters={"p": i},
        )
        return i, shared_exec.execute(q, ds2).rows[0]["v"]

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(worker, range(12)))
    for i, val in results:
        assert val == (3 + i if i % 2 == 0 else 3 * i)


def test_unsupported_and_opaque_fail_closed_without_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cfg = _rust_config()
    ds = Dataset.from_records("t", [{"a": 1}], columns=("a",))
    ex = QueryExecutor()
    ex._rust_config = cfg
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python fallback forbidden")),
    )
    for bad_expr in (
        Expression(kind="principal", name="id"),
        Expression(kind="func", name="today"),
        Expression(kind="func", name="now"),
        Expression(
            kind="func",
            name="regexp_extract",
            children=(
                Expression(kind="field_ref", name="a"),
                Expression(kind="literal", value="1"),
                Expression(kind="literal", value=0),
            ),
        ),
        Expression(
            kind="func",
            name="regexp_replace",
            children=(
                Expression(kind="field_ref", name="a"),
                Expression(kind="literal", value="1"),
                Expression(kind="literal", value="2"),
            ),
        ),
    ):
        q = QuerySpec(from_datasource="t", select=[SelectItem(bad_expr, alias="x")])
        with pytest.raises(RustQueryUnsupported) as exc_info:
            ex.execute(q, ds)
        assert isinstance(exc_info.value, DataVizRuntimeError)

    q_opaque = QuerySpec(
        from_datasource="t",
        select=[SelectItem(Expression(kind="opaque", name="dax", value="SUM(t[a])"), alias="x")],
    )
    with pytest.raises(OpaqueDAXExecutionUnavailableError):
        ex.execute(q_opaque, ds)


def test_shadow_mode_logs_bounded_status_only(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cfg = _rust_config(mode="shadow")
    ds = Dataset.from_records("t", [{"secret_val": "SENSITIVE_TOKEN_123"}], columns=("secret_val",))
    ex = QueryExecutor()
    ex._rust_config = cfg

    with caplog.at_level(logging.WARNING):
        res_ok = ex.execute(
            QuerySpec(
                from_datasource="t",
                select=[SelectItem(Expression(kind="field_ref", name="secret_val"), alias="s")],
            ),
            ds,
        )
    assert res_ok.rows == ({"s": "SENSITIVE_TOKEN_123"},)
    assert "dataviz_query_runtime_shadow status=match" in caplog.text
    assert "SENSITIVE_TOKEN_123" not in caplog.text

    caplog.clear()
    with caplog.at_level(logging.WARNING):
        res_unsup = ex.execute(
            QuerySpec(
                from_datasource="t",
                select=[SelectItem(Expression(kind="func", name="today"), alias="d")],
            ),
            ds,
        )
    assert len(res_unsup.rows) == 1
    assert "dataviz_query_runtime_shadow status=unsupported" in caplog.text

    caplog.clear()
    monkeypatch.setattr(
        "apps.dataviz_service.runtime.rust_executor._invoke",
        lambda *a, **kw: b'{"protocol":1,"status":"ok","columns":["s"],"rows":[[{"type":"string","value":"WRONG"}]]}',
    )
    with caplog.at_level(logging.WARNING):
        res_mis = ex.execute(
            QuerySpec(
                from_datasource="t",
                select=[SelectItem(Expression(kind="field_ref", name="secret_val"), alias="s")],
            ),
            ds,
        )
    assert res_mis.rows == ({"s": "SENSITIVE_TOKEN_123"},)
    assert "dataviz_query_runtime_shadow status=mismatch" in caplog.text
    assert "SENSITIVE_TOKEN_123" not in caplog.text


def test_decimal_128_budget_and_validation_rejections() -> None:
    cfg = _rust_config()
    ex = QueryExecutor()
    ex._rust_config = cfg

    ds_big = Dataset.from_records(
        "d",
        [{"v": Decimal("1e80")}, {"v": Decimal("1e-60")}],
        columns=("v",),
    )
    q_big = QuerySpec(
        from_datasource="d",
        select=[
            SelectItem(
                Expression(kind="agg", name="sum", children=(Expression(kind="field_ref", name="v"),)),
                alias="s",
            )
        ],
    )
    with pytest.raises(UnknownFieldError):
        ex.execute(q_big, ds_big)

    q_bad_alias_sort = QuerySpec(
        from_datasource="d",
        select=[SelectItem(Expression(kind="field_ref", name="v"), alias="aliased")],
        sort_by=[SortKey(Expression(kind="field_ref", name="missing"), direction="asc")],
    )
    with pytest.raises(UnknownFieldError):
        ex.execute(q_bad_alias_sort, ds_big)


def test_rejects_forged_corrupt_oversized_and_failing_worker_outputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cfg = _rust_config()
    ds = Dataset.from_records("t", [{"a": 1}, {"a": 2}], columns=("a",))
    query = QuerySpec(
        from_datasource="t",
        select=[SelectItem(Expression(kind="field_ref", name="a"), alias="a")],
        limit=1,
    )

    forged_payloads = [
        b"not json",
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"int","value":"1"}]],"rows":[]}',
        b'{"protocol":2,"status":"ok","columns":["a"],"rows":[]}',
        b'{"protocol":1,"status":"weird","columns":["a"],"rows":[]}',
        b'{"protocol":1,"status":"ok","columns":["wrong"],"rows":[[{"type":"int","value":"1"}]]}',
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"int","value":"1"}],[{"type":"int","value":"2"}]]}',
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"int","value":"1"},{"type":"int","value":"2"}]]}',
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"float","value":"NaN"}]]}',
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"int","value":"01"}]]}',
        b'{"protocol":1,"status":"ok","columns":["a"],"rows":[[{"type":"list","value":[]}]]}',
    ]
    for forged in forged_payloads:
        monkeypatch.setattr(
            "apps.dataviz_service.runtime.rust_executor._invoke",
            lambda *a, data=forged, **kw: data,
        )
        with pytest.raises(RustQueryProtocolError):
            execute_rust_query(
                query=query,
                dataset=ds,
                rows=ds.rows,
                calculated_fields={},
                metrics={},
                parameters={},
                config=cfg,
            )

    monkeypatch.undo()
    cfg_missing = RustQueryConfig(mode="rust", binary=_runtime_binary().with_name("missing.exe"))
    with pytest.raises(RustQueryError):
        execute_rust_query(
            query=query,
            dataset=ds,
            rows=ds.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg_missing,
        )

    cfg_small_in = _rust_config(max_input_bytes=256)
    with pytest.raises(RustQueryResourceError):
        execute_rust_query(
            query=query,
            dataset=ds,
            rows=ds.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg_small_in,
        )

    cfg_small_out = _rust_config(max_output_bytes=256)
    ds_wide = Dataset.from_records("t", [{"a": "x" * 200}], columns=("a",))
    q_all = QuerySpec(
        from_datasource="t",
        select=[SelectItem(Expression(kind="field_ref", name="a"), alias="a")],
    )
    with pytest.raises(RustQueryResourceError):
        execute_rust_query(
            query=q_all,
            dataset=ds_wide,
            rows=ds_wide.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg_small_out,
        )

    cfg_tiny_work = _rust_config(max_work_units=1)
    with pytest.raises(RustQueryResourceError):
        execute_rust_query(
            query=q_all,
            dataset=ds,
            rows=ds.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg_tiny_work,
        )


def test_worker_timeout_and_abnormal_exit_fail_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    import io
    import subprocess

    cfg = _rust_config(timeout_seconds=0.1)
    ds = Dataset.from_records("t", [{"a": 1}], columns=("a",))
    query = QuerySpec(
        from_datasource="t",
        select=[SelectItem(Expression(kind="field_ref", name="a"), alias="a")],
    )

    class HangingProcess:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            self.stdin = io.BytesIO()
            self.stdout = io.BytesIO(b"")
            self.returncode = -1
            self.killed = False
            self._polls = 0

        def poll(self) -> int | None:
            return -1 if self.killed else None

        def wait(self, timeout: float | None = None) -> int:
            if timeout is not None and not self.killed:
                raise subprocess.TimeoutExpired(cmd="worker", timeout=timeout)
            return self.returncode

        def kill(self) -> None:
            self.killed = True

    monkeypatch.setattr(subprocess, "Popen", HangingProcess)
    with pytest.raises(RustQueryResourceError):
        execute_rust_query(
            query=query,
            dataset=ds,
            rows=ds.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg,
        )

    class CrashingProcess(HangingProcess):
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            super().__init__(*args, **kwargs)
            self.returncode = 2

        def poll(self) -> int | None:
            return 2

        def wait(self, timeout: float | None = None) -> int:
            return 2

    monkeypatch.setattr(subprocess, "Popen", CrashingProcess)
    with pytest.raises(RustQueryError):
        execute_rust_query(
            query=query,
            dataset=ds,
            rows=ds.rows,
            calculated_fields={},
            metrics={},
            parameters={},
            config=cfg,
        )


def _f(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)


def _lit(value: Any) -> Expression:
    return Expression(kind="literal", value=value)


def _agg(name: str, child: Expression) -> Expression:
    return Expression(kind="agg", name=name, children=(child,))


def _fn(name: str, *children: Expression) -> Expression:
    return Expression(kind="func", name=name, children=children)


def _bin(op: str, left: Expression, right: Expression) -> Expression:
    return Expression(kind="binary", op=op, children=(left, right))


def _strict_rows(rows: Any, columns: tuple[str, ...]) -> list[tuple[tuple[str, str], ...]]:
    return [
        tuple((type(row[col]).__name__, repr(row[col])) for col in columns)
        for row in rows
    ]


class _ConstantOffset(tzinfo):
    def utcoffset(self, dt: datetime | None) -> timedelta:
        return timedelta(hours=1)

    def dst(self, dt: datetime | None) -> timedelta:
        return timedelta(0)

    def tzname(self, dt: datetime | None) -> str:
        return "X"


_V = ("v",)
_PARITY_CASES: list[tuple[Any, ...]] = [
    ("float_sum_compensated", [{"v": 0.1}, {"v": 0.2}, {"v": 0.3}], _V,
     [SelectItem(_agg("sum", _f("v")), alias="r")], [], [], [(0.6,)], [(0.6,)]),
    ("float_avg_compensated", [{"v": 0.1}, {"v": 0.2}, {"v": 0.3}], _V,
     [SelectItem(_agg("avg", _f("v")), alias="r")], [], [],
     [(0.19999999999999998,)], [(0.19999999999999998,)]),
    ("int_overflow_switches_to_plain_float_sum",
     [{"v": 2**62}, {"v": 2**62}, {"v": -(2**62)}, {"v": -(2**62)}, {"v": 0.1}, {"v": 0.2}, {"v": 0.3}],
     _V, [SelectItem(_agg("sum", _f("v")), alias="r")], [], [],
     [(0.6000000000000001,)], [(0.6000000000000001,)]),
    ("neg_decimal_zero_is_positive", [{"v": Decimal("0.00")}], _V,
     [SelectItem(Expression(kind="unary", op="neg", children=(_f("v"),)), alias="r")], [], [],
     [(Decimal("0.00"),)], [(Decimal("0.00"),)]),
    ("neg_decimal_rounds_to_context", [{"v": Decimal("1234567890123456789012345678901")}], _V,
     [SelectItem(Expression(kind="unary", op="neg", children=(_f("v"),)), alias="r")], [], [],
     [(Decimal("-1.234567890123456789012345679E+30"),)],
     [(Decimal("-1.234567890123456789012345679E+30"),)]),
    ("abs_decimal_rounds_to_context", [{"v": Decimal("-1234567890123456789012345678901")}], _V,
     [SelectItem(_fn("abs", _f("v")), alias="r")], [], [],
     [(Decimal("1.234567890123456789012345679E+30"),)],
     [(Decimal("1.234567890123456789012345679E+30"),)]),
    ("round_decimal_beyond_context_raises", [{"v": Decimal("123456789012345678901234567890")}], _V,
     [SelectItem(_fn("round", _f("v"), _lit(2)), alias="r")], [], [], Exception, RustQueryError),
    ("round_bool_negative_digits", [{"v": True}], _V,
     [SelectItem(_fn("round", _f("v"), _lit(-1)), alias="r")], [], [], [(0,)], [(0,)]),
    ("date_add_negative_hours_floors_days", [{"v": date(2020, 1, 5)}], _V,
     [SelectItem(_fn("date_add", _f("v"), _lit("hours"), _lit(-1)), alias="r")], [], [],
     [(date(2020, 1, 4),)], [(date(2020, 1, 4),)]),
    ("string_repetition", [{"v": "ab"}], _V,
     [SelectItem(_bin("mul", _f("v"), _lit(3)), alias="r"),
      SelectItem(_bin("mul", _lit(True), _f("v")), alias="b")],
     [], [], [("ababab", "ab")], [("ababab", "ab")]),
    ("date_minus_date_is_unsupported", [{"v": date(2020, 1, 5)}], _V,
     [SelectItem(_bin("sub", _f("v"), _f("v")), alias="r")], [], [],
     [(timedelta(0),)], RustQueryUnsupported),
    ("float_plus_huge_int_overflow_raises", [{"a": 0.5, "b": 10**400}], ("a", "b"),
     [SelectItem(_bin("add", _f("a"), _f("b")), alias="r")], [], [], OverflowError, RustQueryError),
    ("casefold_long_s", [{"v": "\u017f"}, {"v": "x"}, {"v": "\u00b5"}], _V,
     [SelectItem(_f("v"), alias="r")],
     [Predicate(op="ends_with", expression=_f("v"), values=["S"])], [],
     [("\u017f",)], [("\u017f",)]),
    ("casefold_final_sigma", [{"v": "\u03c2"}, {"v": "x"}], _V,
     [SelectItem(_f("v"), alias="r")],
     [Predicate(op="contains", expression=_f("v"), values=["\u03a3"])], [],
     [("\u03c2",)], [("\u03c2",)]),
    ("casefold_outside_supported_blocks_is_unsupported", [{"v": "\ufb01x"}], _V,
     [SelectItem(_f("v"), alias="r")],
     [Predicate(op="starts_with", expression=_f("v"), values=["fi"])], [],
     [("\ufb01x",)], RustQueryUnsupported),
    ("trim_python_whitespace", [{"v": "\x1fa\x1c "}], _V,
     [SelectItem(_fn("trim", _f("v")), alias="r")], [], [], [("a",)], [("a",)]),
    ("date_operand_iso_week", [{"v": date(2019, 12, 30)}], _V,
     [SelectItem(_f("v"), alias="r")],
     [Predicate(op="eq", expression=_f("v"), values=["2020-W01"])], [],
     [(date(2019, 12, 30),)], [(date(2019, 12, 30),)]),
    ("date_operand_lenient_text_is_mismatch", [{"v": date(2020, 1, 5)}], _V,
     [SelectItem(_f("v"), alias="r")],
     [Predicate(op="ne", expression=_f("v"), values=["2020-1-5"])], [],
     [(date(2020, 1, 5),)], [(date(2020, 1, 5),)]),
    ("grouped_projection_uses_full_expression_identity", [{"k": 1, "v": 2}], ("k", "v"),
     [SelectItem(Expression(kind="field_ref", name="k", data_type=DataType.STRING), alias="r"),
      SelectItem(_agg("sum", _f("v")), alias="s")], [], [_f("k")],
     UnknownFieldError, UnknownFieldError),
    ("non_fixed_timezone_is_unsupported",
     [{"v": datetime(2026, 1, 1, tzinfo=_ConstantOffset())}], _V,
     [SelectItem(_fn("year", _f("v")), alias="r")], [], [], [(2026,)], RustQueryUnsupported),
    ("python_str_formatting",
     [{"v": 1e16}, {"v": 1e-05}, {"v": 5e-324}, {"v": 1e15}, {"v": -0.0},
      {"v": Decimal("0E-7")}, {"v": Decimal("1E+2")}, {"v": Decimal("-0")}, {"v": Decimal("1.23E-8")}],
     _V, [SelectItem(_fn("to_string", _f("v")), alias="r")], [], [],
     [("1e+16",), ("1e-05",), ("5e-324",), ("1000000000000000.0",), ("-0.0",),
      ("0E-7",), ("1E+2",), ("-0",), ("1.23E-8",)],
     [("1e+16",), ("1e-05",), ("5e-324",), ("1000000000000000.0",), ("-0.0",),
      ("0E-7",), ("1E+2",), ("-0",), ("1.23E-8",)]),
]


@pytest.mark.parametrize(
    ("rows", "columns", "select", "filters", "group_by", "py_expected", "rs_expected"),
    [case[1:] for case in _PARITY_CASES],
    ids=[case[0] for case in _PARITY_CASES],
)
def test_hand_computed_parity_regressions(
    monkeypatch: pytest.MonkeyPatch,
    rows: list[dict[str, Any]],
    columns: tuple[str, ...],
    select: list[SelectItem],
    filters: list[Predicate],
    group_by: list[Expression],
    py_expected: Any,
    rs_expected: Any,
) -> None:
    dataset = Dataset.from_records("t", rows, columns=columns)
    query = QuerySpec(from_datasource="t", select=select, filters=filters, group_by=group_by)
    aliases = tuple(item.alias for item in select)
    expected_rows = {
        "py": py_expected,
        "rs": rs_expected,
    }
    python = _python_executor()
    if isinstance(py_expected, type):
        with pytest.raises(py_expected):
            python.execute(query, dataset)
    else:
        actual = python.execute(query, dataset)
        assert _strict_rows(actual.rows, aliases) == _strict_rows(
            [dict(zip(aliases, values, strict=True)) for values in expected_rows["py"]], aliases)
    native = QueryExecutor()
    native._rust_config = _rust_config()
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )
    if isinstance(rs_expected, type):
        with pytest.raises(rs_expected):
            native.execute(query, dataset)
        return
    actual_native = native.execute(query, dataset)
    assert _strict_rows(actual_native.rows, aliases) == _strict_rows(
        [dict(zip(aliases, values, strict=True)) for values in expected_rows["rs"]], aliases)


def test_casing_matches_python_for_every_supported_code_point(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    chars = [chr(code) for code in range(0x530)]
    words = ["\u0391\u03a3", "\u0391\u03a3 \u0392", "\u03a3.", "\u0391.\u03a3", "\u0391\u03a3\u0345",
             "\u0130stanbul", "Stra\u00dfe","\u0149X", "\u01c5a"]
    values = chars + words
    dataset = Dataset.from_records("t", [{"v": value} for value in values], columns=("v",))
    native = QueryExecutor()
    native._rust_config = _rust_config()
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )
    cased = native.execute(
        QuerySpec(
            from_datasource="t",
            select=[
                SelectItem(_fn("lower", _f("v")), alias="lo"),
                SelectItem(_fn("upper", _f("v")), alias="up"),
            ],
        ),
        dataset,
    )
    assert [(row["lo"], row["up"]) for row in cased.rows] == [(v.lower(), v.upper()) for v in values]

    def folded_matches(value: str) -> list[str] | str:
        single = Dataset.from_records("t", [{"v": value, "f": value.casefold()}], columns=("v", "f"))
        try:
            kept = native.execute(
                QuerySpec(
                    from_datasource="t",
                    select=[SelectItem(_f("v"), alias="v")],
                    filters=[
                        Predicate(op=op, expression=_f(column), values=[pattern])
                        for op in ("starts_with", "ends_with", "contains")
                        for column, pattern in (("v", value.casefold()), ("f", value))
                    ],
                ),
                single,
            )
        except RustQueryUnsupported:
            return "unsupported"
        return [row["v"] for row in kept.rows]

    folded = sorted({*chars[::7], *(char for char in chars if char.casefold() != char.lower()
                                    or max(map(ord, char.casefold())) > 0x52F)}) + words
    with ThreadPoolExecutor(max_workers=8) as pool:
        matched = list(pool.map(folded_matches, folded))
    assert matched == [
        "unsupported" if max(map(ord, value.casefold())) > 0x52F else [value] for value in folded
    ]
    assert matched.count("unsupported") == 2
    for unsupported in ("\u10d0", "\u1f00", "a\u0530"):
        with pytest.raises(RustQueryUnsupported):
            native.execute(
                QuerySpec(
                    from_datasource="t",
                    select=[SelectItem(_fn("upper", _lit(unsupported)), alias="u")],
                ),
                dataset,
            )


def test_native_error_envelopes_are_validated_and_never_echoed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ds = Dataset.from_records("t", [{"a": 1}], columns=("a",))
    query = QuerySpec(from_datasource="t", select=[SelectItem(_f("a"), alias="a")])
    secret = "SECRET_ROW_VALUE_42"
    replies = [
        (b'{"protocol":1,"status":"error","error_kind":"unknown_field","message":"' + secret.encode()
         + b'"}', UnknownFieldError),
        (b'{"protocol":1,"status":"error","error_kind":"evaluation_error","message":"' + secret.encode()
         + b'"}', RustQueryError),
        (b'{"protocol":1,"status":"error","error_kind":"surprise","message":"x"}', RustQueryProtocolError),
        (b'{"protocol":1,"status":"error","error_kind":"unsupported","message":7}', RustQueryProtocolError),
        (b'{"protocol":1,"status":"error","error_kind":"unsupported","message":"'
         + b"x" * 5000 + b'"}', RustQueryProtocolError),
        (b'{"protocol":1,"status":"error","error_kind":"unsupported","message":"x","extra":1}',
         RustQueryProtocolError),
    ]
    for reply, expected in replies:
        monkeypatch.setattr(
            "apps.dataviz_service.runtime.rust_executor._invoke", lambda *a, data=reply, **kw: data
        )
        with pytest.raises(expected) as exc_info:
            execute_rust_query(
                query=query, dataset=ds, rows=ds.rows, calculated_fields={}, metrics={},
                parameters={}, config=_rust_config(),
            )
        assert secret not in str(exc_info.value)


def test_shadow_mode_isolates_unexpected_bridge_failures(
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ds = Dataset.from_records("t", [{"a": "PRIVATE"}], columns=("a",))
    ex = QueryExecutor()
    ex._rust_config = _rust_config(mode="shadow")

    def broken(**kwargs: Any) -> Dataset:
        raise KeyError("PRIVATE")

    monkeypatch.setattr("apps.dataviz_service.runtime.executor.execute_rust_query", broken)
    with caplog.at_level(logging.WARNING):
        result = ex.execute(QuerySpec(from_datasource="t", select=[SelectItem(_f("a"), alias="a")]), ds)
    assert result.rows == ({"a": "PRIVATE"},)
    assert "dataviz_query_runtime_shadow status=error" in caplog.text
    assert "PRIVATE" not in caplog.text
    ex._rust_config = _rust_config(mode="rust")
    with pytest.raises(KeyError):
        ex.execute(QuerySpec(from_datasource="t", select=[SelectItem(_f("a"), alias="a")]), ds)


def test_only_reachable_parameters_are_sent(monkeypatch: pytest.MonkeyPatch) -> None:
    captured: list[dict[str, Any]] = []
    original = build_execute_request

    def spy(**kwargs: Any) -> bytes:
        raw = original(**kwargs)
        captured.append(json.loads(raw))
        return raw

    monkeypatch.setattr("apps.dataviz_service.runtime.rust_executor.build_execute_request", spy)
    ds = Dataset.from_records("t", [{"a": 1}], columns=("a",))
    ex = QueryExecutor(parameters={"used": 5, "unused_secret": {"token": "abc"}})
    ex._rust_config = _rust_config()
    result = ex.execute(
        QuerySpec(
            from_datasource="t",
            select=[SelectItem(_bin("add", _f("a"), Expression(kind="parameter_ref", name="used")), alias="s")],
        ),
        ds,
    )
    assert result.rows == ({"s": 6},)
    assert captured[0]["parameters"] == {"used": {"type": "int", "value": "5"}}


def test_request_encoding_stops_at_the_byte_budget_without_materializing_rows() -> None:
    columns = tuple(f"c{i}" for i in range(5))
    ds = Dataset.from_records("t", [dict.fromkeys(columns, i) for i in range(100_000)], columns=columns)
    query = QuerySpec(from_datasource="t", select=[SelectItem(_f("c0"), alias="c0")])
    tracemalloc.start()
    try:
        with pytest.raises(RustQueryResourceError):
            build_execute_request(
                query=query, dataset=ds, rows=ds.rows, calculated_fields={}, metrics={},
                parameters={}, config=_rust_config(max_input_bytes=65_536),
            )
        _, peak = tracemalloc.get_traced_memory()
    finally:
        tracemalloc.stop()
    assert peak < 1_000_000


def test_concurrent_principals_only_see_their_secured_rows(monkeypatch: pytest.MonkeyPatch) -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sec",
        entities=[
            Entity(
                name="orders",
                fields=[
                    Field(name="tenant_id", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.INTEGER),
                ],
            )
        ],
        rls_intents=[
            RLSIntent(
                name="tenant_iso",
                entity="orders",
                expression=_bin("eq", _f("tenant_id"), Expression(kind="principal", name="tenant_id")),
            )
        ],
    )
    ds = Dataset.from_records(
        "orders",
        [{"tenant_id": f"t{i % 3}", "amount": 10**i} for i in range(9)],
        columns=("tenant_id", "amount"),
    )
    query = QuerySpec(from_datasource="orders", select=[SelectItem(_agg("sum", _f("amount")), alias="total")])
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )
    executors = {}
    for tenant in ("t0", "t1", "t2"):
        principal = Principal(
            id=f"u-{tenant}",
            tenant_id=tenant,
            issuer="https://idp.example",
            audiences=frozenset({"dataviz"}),
            expires_at=datetime(2030, 1, 1, tzinfo=UTC),
        )
        executors[tenant] = QueryExecutor(model=model, principal=principal)
        executors[tenant]._rust_config = _rust_config()
    expected = {"t0": 1_001_001, "t1": 10_010_010, "t2": 100_100_100}

    def run(index: int) -> tuple[str, Any]:
        tenant = f"t{index % 3}"
        return tenant, executors[tenant].execute(query, ds).rows

    with ThreadPoolExecutor(max_workers=6) as pool:
        results = list(pool.map(run, range(24)))
    assert all(rows == ({"total": expected[tenant]},) for tenant, rows in results)
