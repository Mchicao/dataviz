from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, date, datetime
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.runtime.errors import UnknownFieldError
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.rust_executor import (
    RustQueryConfig,
    RustQueryResourceError,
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


def _native_executor(**overrides: Any) -> QueryExecutor:
    executor = QueryExecutor()
    executor._rust_config = _rust_config(**overrides)
    return executor


def _no_python(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        QueryExecutor,
        "_compute_python",
        lambda *a, **kw: (_ for _ in ()).throw(AssertionError("python compute must not run")),
    )


def _f(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)


def _lit(value: Any) -> Expression:
    return Expression(kind="literal", value=value)


def _agg(name: str, child: Expression) -> Expression:
    return Expression(kind="agg", name=name, children=(child,))


def _lod(name: str, body: Expression, *dims: Expression) -> Expression:
    return Expression(kind="lod", name=name, children=(body, *dims))


def _win(name: str, *children: Expression) -> Expression:
    return Expression(kind="window", name=name, children=tuple(children))


def _modify(body: Expression, *conditions: Expression) -> Expression:
    return Expression(kind="modify", children=(body, *conditions))


def _eq(left: Expression, right: Expression) -> Expression:
    return Expression(kind="binary", op="eq", children=(left, right))


def _gt(left: Expression, right: Expression) -> Expression:
    return Expression(kind="binary", op="gt", children=(left, right))


SALES_ROWS = [
    {"cat": "furn", "region": "east", "amt": 10},
    {"cat": "tech", "region": "west", "amt": 40},
    {"cat": "furn", "region": "west", "amt": 30},
    {"cat": "tech", "region": "east", "amt": 20},
    {"cat": "furn", "region": "east", "amt": 50},
]
SALES = Dataset.from_records("sales", SALES_ROWS, columns=("cat", "region", "amt"))


def test_lod_fixed_grouped_and_full_context(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    grouped = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("region")), alias="v"),
            ],
            group_by=[_f("cat")],
        ),
        SALES,
    )
    assert grouped.rows == ({"cat": "furn", "v": 80}, {"cat": "tech", "v": 70})

    by_region = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("cat")), alias="v"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert by_region.rows == ({"region": "east", "v": 90}, {"region": "west", "v": 60})

    ungrouped = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("cat")), alias="v")],
        ),
        SALES,
    )
    assert ungrouped.rows == ({"v": 90},)


def test_lod_exclude_retains_remaining_group_dimensions(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    result = _native_executor().execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("exclude", _agg("sum", _f("amt")), _f("region")), alias="v"),
            ],
            group_by=[_f("cat"), _f("region")],
        ),
        SALES,
    )
    assert result.rows == (
        {"cat": "furn", "region": "east", "v": 90},
        {"cat": "tech", "region": "west", "v": 60},
        {"cat": "furn", "region": "west", "v": 90},
        {"cat": "tech", "region": "east", "v": 60},
    )


def _wrapped_include(name: str) -> QuerySpec:
    return QuerySpec(
        from_datasource="sales",
        select=[
            SelectItem(_f("region"), alias="region"),
            SelectItem(_agg(name, _lod("include", _agg("sum", _f("amt")), _f("cat"))), alias="v"),
        ],
        group_by=[_f("region")],
    )


def test_lod_include_buckets_and_body_only_path(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    outer = ("max", "min", "avg", "count")
    oracle = {name: QueryExecutor().execute(_wrapped_include(name), SALES) for name in outer}
    _no_python(monkeypatch)
    executor = _native_executor()
    include = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("include", _agg("sum", _f("amt")), _f("cat")), alias="v"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert include.rows == ({"region": "east", "v": 80}, {"region": "west", "v": 70})

    no_dims = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("include", _agg("sum", _f("amt"))), alias="v"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert no_dims.rows == ({"region": "east", "v": 80}, {"region": "west", "v": 70})

    for name, expected in zip(outer, ((60, 40), (20, 30), (40.0, 35.0), (2, 2)), strict=True):
        native = executor.execute(_wrapped_include(name), SALES)
        assert [row["v"] for row in native.rows] == list(expected)
        assert datasets_match(oracle[name], native)


def test_lod_set_membership_dimension_equivalence(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="sales",
                fields=[
                    Field(name="cat", data_type=DataType.STRING),
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amt", data_type=DataType.INTEGER),
                    Field(
                        name="east_flag",
                        data_type=DataType.BOOLEAN,
                        expression=Expression(
                            kind="set_membership", name="pset", entity="region", value=("east",)
                        ),
                    ),
                ],
            )
        ],
        parameters=[
            Parameter(
                name="pset",
                data_type=DataType.STRING,
                is_set=True,
                default_value=("east",),
            )
        ],
    )
    dataset = Dataset.from_records("sales", SALES_ROWS, columns=("cat", "region", "amt"))
    executor = QueryExecutor(model=model)
    executor._rust_config = _rust_config()
    direct = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(
                    _lod(
                        "fixed",
                        _agg("sum", _f("amt")),
                        Expression(
                            kind="set_membership", name="pset", entity="region", value=("east",)
                        ),
                    ),
                    alias="v",
                ),
            ],
            group_by=[_f("region")],
        ),
        dataset,
    )
    assert direct.rows == ({"region": "east", "v": 80}, {"region": "west", "v": 70})

    via_calculated = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(
                    _lod("fixed", _agg("sum", _f("amt")), _f("east_flag")),
                    alias="v",
                ),
            ],
            group_by=[_f("region")],
        ),
        dataset,
    )
    assert datasets_match(direct, via_calculated)


def test_lod_entity_scoping_for_same_name_calculated_fields(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="alpha",
                fields=[
                    Field(name="amt", data_type=DataType.INTEGER),
                    Field(
                        name="tag",
                        data_type=DataType.STRING,
                        expression=_lit("A"),
                    ),
                ],
            ),
            Entity(
                name="beta",
                fields=[
                    Field(name="amt", data_type=DataType.INTEGER),
                    Field(
                        name="tag",
                        data_type=DataType.STRING,
                        expression=_lit("B"),
                    ),
                ],
            ),
        ],
    )
    executor = QueryExecutor(model=model)
    executor._rust_config = _rust_config()
    ds_alpha = Dataset.from_records("alpha", [{"amt": 5}], columns=("amt",))
    ds_beta = Dataset.from_records("beta", [{"amt": 1}, {"amt": 2}], columns=("amt",))
    out_alpha = executor.execute(
        QuerySpec(
            from_datasource="alpha",
            select=[SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("tag")), alias="v")],
        ),
        ds_alpha,
    )
    out_beta = executor.execute(
        QuerySpec(
            from_datasource="beta",
            select=[SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("tag")), alias="v")],
        ),
        ds_beta,
    )
    assert out_alpha.rows == ({"v": 5},)
    assert out_beta.rows == ({"v": 3},)


def test_lod_nested_fixed_and_metric_chain(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="sales",
                fields=[
                    Field(name="cat", data_type=DataType.STRING),
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amt", data_type=DataType.INTEGER),
                ],
            )
        ],
        metrics=[
            Metric(
                name="total",
                entity="sales",
                expression=_agg("sum", _f("amt")),
            )
        ],
    )
    executor = QueryExecutor(model=model)
    executor._rust_config = _rust_config()
    nested = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(
                    _lod("fixed", _lod("fixed", _agg("sum", _f("amt")), _f("region")), _f("cat")),
                    alias="v",
                ),
            ],
            group_by=[_f("cat")],
        ),
        SALES,
    )
    assert nested.rows == ({"cat": "furn", "v": 80}, {"cat": "tech", "v": 70})

    via_metric = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(
                    _lod("fixed", Expression(kind="measure_ref", name="total"), _f("region")),
                    alias="v",
                ),
            ],
            group_by=[_f("cat")],
        ),
        SALES,
    )
    assert datasets_match(nested, via_metric)


def test_window_min_max_sum_size_and_lookup_zero(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    windowed = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_win("sum", _agg("sum", _f("amt"))), alias="wsum"),
                SelectItem(_win("max", _agg("sum", _f("amt"))), alias="wmax"),
                SelectItem(_win("min", _agg("sum", _f("amt"))), alias="wmin"),
                SelectItem(_win("size"), alias="wsize"),
                SelectItem(_win("lookup", _agg("sum", _f("amt"))), alias="wlook"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert windowed.rows == (
        {"region": "east", "wsum": 150, "wmax": 80, "wmin": 70, "wsize": 2, "wlook": 80},
        {"region": "west", "wsum": 150, "wmax": 80, "wmin": 70, "wsize": 2, "wlook": 70},
    )

    ungrouped_size = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_win("size"), alias="v"),
            ],
        ),
        SALES,
    )
    assert ungrouped_size.rows == tuple({"cat": row["cat"], "v": 1} for row in SALES_ROWS)

    window_all = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_win("min", _agg("min", _f("amt"))), alias="v"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert [row["v"] for row in window_all.rows] == [10, 10]


def test_window_and_lod_respect_filter_subset_boundary(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    east_only = Predicate(op="eq", expression=_f("region"), values=["east"])
    windowed = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_win("sum", _agg("sum", _f("amt"))), alias="v"),
            ],
            filters=[east_only],
            group_by=[_f("cat")],
        ),
        SALES,
    )
    assert windowed.rows == ({"cat": "furn", "v": 80}, {"cat": "tech", "v": 80})

    fixed = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("region")), alias="v"),
            ],
            filters=[east_only],
            group_by=[_f("cat")],
        ),
        SALES,
    )
    assert fixed.rows == ({"cat": "furn", "v": 80}, {"cat": "tech", "v": 80})


def test_modify_condition_ordering_and_empty_subset(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    assert executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(
                    _modify(_agg("sum", _f("amt")), _eq(_f("region"), _lit("east"))),
                    alias="v",
                )
            ],
        ),
        SALES,
    ).rows == ({"v": 80},)

    assert executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(
                    _modify(
                        _agg("sum", _f("amt")),
                        _gt(_f("amt"), _lit(10)),
                        _eq(_f("region"), _lit("east")),
                    ),
                    alias="v",
                )
            ],
        ),
        SALES,
    ).rows == ({"v": 70},)

    assert executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(
                    _modify(
                        _agg("sum", _f("amt")),
                        _eq(_f("cat"), _lit("none")),
                    ),
                    alias="v",
                )
            ],
        ),
        SALES,
    ).rows == ({"v": None},)

    per_row = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("amt"), alias="amt"),
                SelectItem(
                    _modify(_f("amt"), _eq(_f("region"), _lit("east"))),
                    alias="v",
                ),
            ],
        ),
        SALES,
    )
    assert [row["v"] for row in per_row.rows] == [10, None, None, 20, 50]


def test_context_errors_fail_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    base = {"from_datasource": "sales", "group_by": [_f("region")]}
    with pytest.raises(UnknownFieldError):
        executor.execute(
            QuerySpec(
                **base,
                select=[
                    SelectItem(_f("region"), alias="region"),
                    SelectItem(_win("lookup", _agg("sum", _f("amt")), _lit(1)), alias="v"),
                ],
            ),
            SALES,
        )
    with pytest.raises(UnknownFieldError):
        executor.execute(
            QuerySpec(
                **base,
                select=[
                    SelectItem(_f("region"), alias="region"),
                    SelectItem(_win("sum"), alias="v"),
                ],
            ),
            SALES,
        )
    with pytest.raises(UnknownFieldError):
        executor.execute(
            QuerySpec(
                **base,
                select=[
                    SelectItem(_f("region"), alias="region"),
                    SelectItem(_lod("fixed", _agg("sum", _f("amt")), _lit("x")), alias="v"),
                ],
            ),
            SALES,
        )


def test_lod_cycle_in_dimension_fails_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="sales",
                fields=[
                    Field(name="amt", data_type=DataType.INTEGER),
                    Field(
                        name="self_dim",
                        data_type=DataType.INTEGER,
                        expression=_f("self_dim"),
                    ),
                ],
            )
        ],
    )
    executor = QueryExecutor(model=model)
    executor._rust_config = _rust_config()
    dataset = Dataset.from_records("sales", [{"amt": 1}], columns=("amt",))
    with pytest.raises(UnknownFieldError):
        executor.execute(
            QuerySpec(
                from_datasource="sales",
                select=[
                    SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("self_dim")), alias="v")
                ],
            ),
            dataset,
        )


def test_numeric_precision_bigint_decimal_dates_and_null_keys(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    executor = _native_executor()
    precision = Dataset.from_records(
        "prec",
        [
            {"id": 2**53 + 1, "k": "a", "amt": Decimal("10.50")},
            {"id": 2**53 + 1, "k": "a", "amt": Decimal("2.25")},
            {"id": 2**53 + 2, "k": "b", "amt": Decimal("1.00")},
        ],
        columns=("id", "k", "amt"),
    )
    included = executor.execute(
        QuerySpec(
            from_datasource="prec",
            select=[
                SelectItem(_f("k"), alias="k"),
                SelectItem(_lod("include", _agg("sum", _f("amt")), _f("id")), alias="v"),
            ],
            group_by=[_f("k")],
        ),
        precision,
    )
    assert [row["v"] for row in included.rows] == [Decimal("12.75"), Decimal("1.00")]
    assert all(type(row["v"]) is Decimal for row in included.rows)

    dated = Dataset.from_records(
        "dated",
        [
            {"cat": "a", "d": date(2026, 1, 1), "amt": 10},
            {"cat": "a", "d": date(2026, 1, 2), "amt": 20},
            {"cat": "b", "d": date(2026, 1, 1), "amt": 30},
        ],
        columns=("cat", "d", "amt"),
    )
    fixed_dates = executor.execute(
        QuerySpec(
            from_datasource="dated",
            select=[
                SelectItem(_f("cat"), alias="cat"),
                SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("d")), alias="v"),
            ],
            group_by=[_f("cat")],
        ),
        dated,
    )
    assert fixed_dates.rows == ({"cat": "a", "v": 40}, {"cat": "b", "v": 40})


def test_sort_and_limit_apply_after_context_inputs(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    result = _native_executor().execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("cat")), alias="v"),
            ],
            group_by=[_f("region")],
            sort_by=[SortKey(_f("v"), direction="desc")],
            limit=1,
        ),
        SALES,
    )
    assert result.rows == ({"region": "east", "v": 90},)


def test_rls_isolation_and_concurrent_reuse_with_lod(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sec",
        entities=[
            Entity(
                name="orders",
                fields=[
                    Field(name="tenant_id", data_type=DataType.STRING),
                    Field(name="cat", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.INTEGER),
                ],
            )
        ],
        rls_intents=[
            RLSIntent(
                name="tenant_iso",
                entity="orders",
                expression=_eq(_f("tenant_id"), Expression(kind="principal", name="tenant_id")),
            )
        ],
    )
    dataset = Dataset.from_records(
        "orders",
        [
            {"tenant_id": "t1", "cat": "x", "amount": 10},
            {"tenant_id": "t1", "cat": "y", "amount": 25},
            {"tenant_id": "t2", "cat": "x", "amount": 999},
        ],
        columns=("tenant_id", "cat", "amount"),
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(_f("cat"), alias="cat"),
            SelectItem(_lod("fixed", _agg("sum", _f("amount")), _f("tenant_id")), alias="v"),
        ],
        group_by=[_f("cat")],
    )
    principal_t1 = Principal(
        id="u1",
        tenant_id="t1",
        issuer="https://idp.example",
        audiences=frozenset({"dataviz"}),
        expires_at=datetime(2030, 1, 1, tzinfo=UTC),
    )
    principal_t2 = Principal(
        id="u2",
        tenant_id="t2",
        issuer="https://idp.example",
        audiences=frozenset({"dataviz"}),
        expires_at=datetime(2030, 1, 1, tzinfo=UTC),
    )
    executors = {
        "t1": QueryExecutor(model=model, principal=principal_t1),
        "t2": QueryExecutor(model=model, principal=principal_t2),
    }
    for executor in executors.values():
        executor._rust_config = _rust_config()

    def run(tenant: str) -> tuple[str, tuple[dict[str, Any], ...]]:
        return tenant, executors[tenant].execute(query, dataset).rows

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(run, ["t1", "t2"] * 6))
    expected = {
        "t1": ({"cat": "x", "v": 35}, {"cat": "y", "v": 35}),
        "t2": ({"cat": "x", "v": 999},),
    }
    assert all(rows == expected[tenant] for tenant, rows in results)


def test_indexed_fixed_respects_tight_work_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    rows = [{"g": f"g{i % 50}", "cat": f"c{i % 7}", "amt": i} for i in range(200)]
    dataset = Dataset.from_records("scan", rows, columns=("g", "cat", "amt"))
    query = QuerySpec(
        from_datasource="scan",
        select=[
            SelectItem(_f("g"), alias="g"),
            SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("cat")), alias="v"),
        ],
        group_by=[_f("g")],
    )
    assert _native_executor(max_work_units=2_000).execute(query, dataset).rows[0]["v"] == sum(
        row["amt"] for row in rows if row["cat"] == "c0"
    )
    with pytest.raises(RustQueryResourceError):
        _native_executor(max_work_units=800).execute(query, dataset)


def test_python_default_runtime_still_computes_contexts(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("DATAVIZ_QUERY_RUNTIME_MODE", raising=False)
    executor = QueryExecutor()
    result = executor.execute(
        QuerySpec(
            from_datasource="sales",
            select=[
                SelectItem(_f("region"), alias="region"),
                SelectItem(_lod("include", _agg("sum", _f("amt")), _f("cat")), alias="v"),
            ],
            group_by=[_f("region")],
        ),
        SALES,
    )
    assert result.rows == ({"region": "east", "v": 80}, {"region": "west", "v": 70})


def _python_result(executor: QueryExecutor, query: QuerySpec, dataset: Dataset) -> Dataset:
    previous = executor._rust_config
    executor._rust_config = RustQueryConfig(mode="python")
    try:
        return QueryExecutor.execute(executor, query, dataset)
    finally:
        executor._rust_config = previous


def _chain_model(depth: int) -> SemanticModel:
    fields = [Field(name="v", data_type=DataType.INTEGER)]
    fields.extend(
        Field(
            name=f"c{index}",
            data_type=DataType.INTEGER,
            expression=_f(f"c{index + 1}" if index + 1 < depth else "v"),
        )
        for index in range(depth)
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="chain",
        entities=[Entity(name="t", fields=fields)],
    )


def test_deep_reference_chains_fail_closed_with_bounded_resource_errors(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    dataset = Dataset.from_records("t", [{"v": 7}, {"v": None}], columns=("v",))
    query = QuerySpec(from_datasource="t", select=[SelectItem(_f("c0"), alias="x")])

    shallow = QueryExecutor(model=_chain_model(100))
    assert _python_result(shallow, query, dataset).rows == ({"x": 7}, {"x": None})
    _no_python(monkeypatch)
    shallow._rust_config = _rust_config()
    assert shallow.execute(query, dataset).rows == ({"x": 7}, {"x": None})

    deep = QueryExecutor(model=_chain_model(300))
    deep._rust_config = _rust_config()
    with pytest.raises(RustQueryResourceError):
        deep.execute(query, dataset)

    metrics = {
        f"m{index}": Metric(
            name=f"m{index}",
            entity="t",
            expression=(
                Expression(kind="measure_ref", name=f"m{index + 1}")
                if index + 1 < 600
                else _agg("sum", _f("v"))
            ),
        )
        for index in range(600)
    }
    with pytest.raises(RustQueryResourceError):
        execute_rust_query(
            query=QuerySpec(
                from_datasource="t",
                select=[SelectItem(Expression(kind="measure_ref", name="m0"), alias="x")],
            ),
            dataset=dataset,
            rows=dataset.rows,
            calculated_fields={},
            metrics=metrics,
            parameters={},
            config=_rust_config(),
        )


def test_intermediate_clones_are_charged_against_the_memory_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    wide = "w" * 200_000
    single = Dataset.from_records("t", [{"g": "a", "s": wide}], columns=("g", "s"))
    count_only = QuerySpec(
        from_datasource="t", select=[SelectItem(_agg("count", _f("g")), alias="n")]
    )
    fan_out = QuerySpec(
        from_datasource="t",
        select=[
            SelectItem(
                Expression(
                    kind="func",
                    name="length",
                    children=(
                        Expression(
                            kind="func",
                            name="coalesce",
                            children=tuple(_f("s") for _ in range(300)),
                        ),
                    ),
                ),
                alias="n",
            )
        ],
    )
    tight = _native_executor(max_memory_bytes=2_000_000)
    assert tight.execute(count_only, single).rows == ({"n": 1},)
    with pytest.raises(RustQueryResourceError):
        tight.execute(fan_out, single)
    assert _native_executor().execute(fan_out, single).rows == ({"n": 200_000},)

    rows = [{"g": "a", "s": f"{wide}{index}"} for index in range(40)]
    many = Dataset.from_records("t", rows, columns=("g", "s"))
    distinct = QuerySpec(
        from_datasource="t", select=[SelectItem(_agg("count_distinct", _f("s")), alias="n")]
    )
    bounded = _native_executor(max_memory_bytes=12_000_000, max_input_bytes=16_000_000)
    assert bounded.execute(count_only, many).rows == ({"n": 40},)
    with pytest.raises(RustQueryResourceError):
        bounded.execute(distinct, many)
    assert _native_executor().execute(distinct, many).rows == ({"n": 40},)


def test_group_and_bucket_keys_are_charged_against_the_memory_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    wide = "w" * 200_000
    rows = [{"g": "a", "s": f"{wide}{index}", "amt": index} for index in range(40)]
    many = Dataset.from_records("t", rows, columns=("g", "s", "amt"))
    control = QuerySpec(from_datasource="t", select=[SelectItem(_agg("count", _f("g")), alias="n")])
    grouped = QuerySpec(
        from_datasource="t",
        select=[SelectItem(_agg("count", _f("g")), alias="n")],
        group_by=[_f("s")],
    )
    bucketed = QuerySpec(
        from_datasource="t",
        select=[
            SelectItem(_f("g"), alias="g"),
            SelectItem(_win("size"), alias="size"),
            SelectItem(_lod("include", _agg("max", _f("amt")), _f("s")), alias="inc"),
        ],
        group_by=[_f("g")],
    )
    executor = QueryExecutor()
    expected_grouped = _python_result(executor, grouped, many)
    expected_bucketed = _python_result(executor, bucketed, many)
    assert expected_grouped.rows == tuple({"n": 1} for _ in rows)
    assert expected_bucketed.rows == ({"g": "a", "size": 1, "inc": 780},)
    _no_python(monkeypatch)
    bounded = _native_executor(max_memory_bytes=12_000_000, max_input_bytes=16_000_000)
    assert bounded.execute(control, many).rows == ({"n": 40},)
    with pytest.raises(RustQueryResourceError):
        bounded.execute(grouped, many)
    executor._rust_config = _rust_config()
    assert datasets_match(expected_grouped, executor.execute(grouped, many))
    assert datasets_match(expected_bucketed, executor.execute(bucketed, many))
    window_keys = QuerySpec(
        from_datasource="t",
        select=[SelectItem(_agg("count", _f("g")), alias="n"), SelectItem(_win("size"), alias="w")],
        group_by=[_f("s")],
    )
    keys_fit = _native_executor(max_memory_bytes=20_000_000, max_input_bytes=16_000_000)
    assert datasets_match(expected_grouped, keys_fit.execute(grouped, many))
    with pytest.raises(RustQueryResourceError):
        keys_fit.execute(window_keys, many)
    assert executor.execute(window_keys, many).rows == tuple({"n": 1, "w": 40} for _ in rows)


def test_group_independent_windows_are_computed_once_like_python(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rows = [{"k": index, "amt": index % 13} for index in range(3_000)]
    dataset = Dataset.from_records("w", rows, columns=("k", "amt"))
    query = QuerySpec(
        from_datasource="w",
        select=[
            SelectItem(_f("k"), alias="k"),
            SelectItem(_win("sum", _agg("sum", _f("amt"))), alias="total"),
            SelectItem(_win("max", _agg("max", _f("amt"))), alias="peak"),
            SelectItem(_win("size"), alias="groups"),
        ],
        group_by=[_f("k")],
    )
    executor = QueryExecutor()
    expected = _python_result(executor, query, dataset)
    total = sum(row["amt"] for row in rows)
    assert expected.rows[0] == {"k": 0, "total": total, "peak": 12, "groups": 3_000}
    _no_python(monkeypatch)
    executor._rust_config = _rust_config()
    assert datasets_match(expected, executor.execute(query, dataset))


def test_dimensionless_lod_and_window_share_relation_in_row_projection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    dataset = Dataset.from_records("t", [{"a": 1}, {"a": None}, {"a": 4}], columns=("a",))
    query = QuerySpec(
        from_datasource="t",
        select=[
            SelectItem(_lod("fixed", _f("a")), alias="lod"),
            SelectItem(_win("sum", _f("a")), alias="win"),
            SelectItem(_modify(_f("a")), alias="mod"),
        ],
    )
    expected = _python_result(QueryExecutor(), query, dataset)
    assert expected.rows == (
        {"lod": 1, "win": 1, "mod": 1},
        {"lod": 1, "win": 1, "mod": None},
        {"lod": 1, "win": 1, "mod": 4},
    )
    _no_python(monkeypatch)
    assert datasets_match(expected, _native_executor().execute(query, dataset))


def test_mixed_numeric_dimension_values_share_python_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rows = [
        {"g": "x", "k": 1, "amt": 1},
        {"g": "x", "k": 1.0, "amt": 2},
        {"g": "x", "k": True, "amt": 3},
        {"g": "x", "k": Decimal("1.0"), "amt": 4},
        {"g": "x", "k": None, "amt": 5},
        {"g": "x", "k": 2, "amt": 6},
    ]
    dataset = Dataset.from_records("mix", rows, columns=("g", "k", "amt"))
    include = QuerySpec(
        from_datasource="mix",
        select=[
            SelectItem(_f("g"), alias="g"),
            SelectItem(_lod("include", _agg("max", _f("amt")), _f("k")), alias="v"),
        ],
        group_by=[_f("g")],
    )
    by_key = QuerySpec(
        from_datasource="mix",
        select=[
            SelectItem(_f("k"), alias="k"),
            SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("k")), alias="fixed"),
            SelectItem(_win("size"), alias="size"),
            SelectItem(_win("min", _agg("sum", _f("amt"))), alias="wmin"),
        ],
        group_by=[_f("k")],
    )
    executor = QueryExecutor()
    expected_include = _python_result(executor, include, dataset)
    expected_by_key = _python_result(executor, by_key, dataset)
    _no_python(monkeypatch)
    executor._rust_config = _rust_config()
    actual_include = executor.execute(include, dataset)
    actual_by_key = executor.execute(by_key, dataset)
    assert actual_include.rows == ({"g": "x", "v": 15},)
    assert actual_by_key.rows == (
        {"k": 1, "fixed": 10, "size": 3, "wmin": 5},
        {"k": None, "fixed": 5, "size": 3, "wmin": 5},
        {"k": 2, "fixed": 6, "size": 3, "wmin": 5},
    )
    assert type(actual_by_key.rows[0]["k"]) is int
    assert datasets_match(expected_include, actual_include)
    assert datasets_match(expected_by_key, actual_by_key)


@pytest.mark.parametrize(
    ("offset", "accepted"),
    [
        (False, True),
        (0, True),
        (0.0, True),
        (-0.0, True),
        (Decimal("0"), True),
        (Decimal("-0E+3"), True),
        (Decimal("0.000"), True),
        (None, False),
        ("0", False),
        (1, False),
        (True, False),
        (Decimal("0.001"), False),
    ],
)
def test_lookup_offset_uses_python_equality_with_integer_zero(
    monkeypatch: pytest.MonkeyPatch, offset: Any, accepted: bool
) -> None:
    query = QuerySpec(
        from_datasource="sales",
        select=[
            SelectItem(_f("region"), alias="region"),
            SelectItem(
                _win(
                    "lookup",
                    _agg("sum", _f("amt")),
                    Expression(kind="parameter_ref", name="offset"),
                    _lit("ignored"),
                ),
                alias="v",
            ),
        ],
        group_by=[_f("region")],
    )
    executor = QueryExecutor(parameters={"offset": offset})
    if accepted:
        assert _python_result(executor, query, SALES).rows == (
            {"region": "east", "v": 80},
            {"region": "west", "v": 70},
        )
    else:
        with pytest.raises(UnknownFieldError):
            _python_result(executor, query, SALES)
    _no_python(monkeypatch)
    executor._rust_config = _rust_config()
    if accepted:
        assert executor.execute(query, SALES).rows == (
            {"region": "east", "v": 80},
            {"region": "west", "v": 70},
        )
    else:
        with pytest.raises(UnknownFieldError):
            executor.execute(query, SALES)


def test_window_arity_ignores_extra_children_like_python(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    query = QuerySpec(
        from_datasource="sales",
        select=[
            SelectItem(_f("cat"), alias="cat"),
            SelectItem(_win("size", _lit(1), _lit("x")), alias="size"),
            SelectItem(_win("sum", _agg("sum", _f("amt")), _lit("x")), alias="sum"),
            SelectItem(_win("min", _agg("min", _f("amt")), _f("region")), alias="min"),
        ],
        group_by=[_f("cat")],
    )
    executor = QueryExecutor()
    expected = _python_result(executor, query, SALES)
    _no_python(monkeypatch)
    executor._rust_config = _rust_config()
    actual = executor.execute(query, SALES)
    assert actual.rows == (
        {"cat": "furn", "size": 2, "sum": 150, "min": 10},
        {"cat": "tech", "size": 2, "sum": 150, "min": 10},
    )
    assert datasets_match(expected, actual)


def test_rls_scopes_include_window_and_modify_under_concurrency(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _no_python(monkeypatch)
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sec",
        entities=[
            Entity(
                name="orders",
                fields=[
                    Field(name="tenant_id", data_type=DataType.STRING),
                    Field(name="cat", data_type=DataType.STRING),
                    Field(name="sub", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.INTEGER),
                ],
            )
        ],
        rls_intents=[
            RLSIntent(
                name="tenant_iso",
                entity="orders",
                expression=_eq(_f("tenant_id"), Expression(kind="principal", name="tenant_id")),
            )
        ],
    )
    dataset = Dataset.from_records(
        "orders",
        [
            {"tenant_id": "t1", "cat": "x", "sub": "p", "amount": 10},
            {"tenant_id": "t1", "cat": "x", "sub": "q", "amount": 15},
            {"tenant_id": "t2", "cat": "x", "sub": "p", "amount": 900},
            {"tenant_id": "t1", "cat": "y", "sub": "p", "amount": 25},
            {"tenant_id": "t2", "cat": "z", "sub": "q", "amount": 700},
        ],
        columns=("tenant_id", "cat", "sub", "amount"),
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(_f("cat"), alias="cat"),
            SelectItem(_lod("include", _agg("max", _f("amount")), _f("sub")), alias="inc"),
            SelectItem(_win("sum", _agg("sum", _f("amount"))), alias="wsum"),
            SelectItem(_win("size"), alias="wsize"),
            SelectItem(
                _modify(_agg("sum", _f("amount")), _gt(_f("amount"), _lit(12))), alias="mod"
            ),
        ],
        group_by=[_f("cat")],
    )

    def principal(tenant: str) -> Principal:
        return Principal(
            id=f"user-{tenant}",
            tenant_id=tenant,
            issuer="https://idp.example",
            audiences=frozenset({"dataviz"}),
            expires_at=datetime(2030, 1, 1, tzinfo=UTC),
        )

    executors = {
        tenant: QueryExecutor(model=model, principal=principal(tenant)) for tenant in ("t1", "t2")
    }
    for executor in executors.values():
        executor._rust_config = _rust_config()
    expected = {
        "t1": (
            {"cat": "x", "inc": 25, "wsum": 50, "wsize": 2, "mod": 15},
            {"cat": "y", "inc": 25, "wsum": 50, "wsize": 2, "mod": 25},
        ),
        "t2": (
            {"cat": "x", "inc": 900, "wsum": 1600, "wsize": 2, "mod": 900},
            {"cat": "z", "inc": 700, "wsum": 1600, "wsize": 2, "mod": 700},
        ),
    }

    def run(tenant: str) -> tuple[str, tuple[dict[str, Any], ...]]:
        return tenant, executors[tenant].execute(query, dataset).rows

    with ThreadPoolExecutor(max_workers=4) as pool:
        results = list(pool.map(run, ["t1", "t2"] * 6))
    assert all(rows == expected[tenant] for tenant, rows in results)


def test_nested_fixed_through_calculated_dimension_respects_tight_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rows = [
        {"cat": f"c{index % 7}", "region": f"r{index % 5}", "amt": index} for index in range(200)
    ]
    dataset = Dataset.from_records("nest", rows, columns=("cat", "region", "amt"))
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="m",
        entities=[
            Entity(
                name="nest",
                fields=[
                    Field(name="cat", data_type=DataType.STRING),
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amt", data_type=DataType.INTEGER),
                    Field(
                        name="region_total",
                        data_type=DataType.INTEGER,
                        expression=_lod("fixed", _agg("sum", _f("amt")), _f("region")),
                    ),
                ],
            )
        ],
    )
    query = QuerySpec(
        from_datasource="nest",
        select=[
            SelectItem(_f("cat"), alias="cat"),
            SelectItem(_lod("fixed", _agg("sum", _f("amt")), _f("region_total")), alias="v"),
        ],
        group_by=[_f("cat")],
    )
    region_total = {
        region: sum(row["amt"] for row in rows if row["region"] == region)
        for region in {row["region"] for row in rows}
    }
    first_by_cat: dict[str, dict[str, Any]] = {}
    for row in rows:
        first_by_cat.setdefault(row["cat"], row)
    oracle = tuple(
        {
            "cat": cat,
            "v": sum(
                row["amt"]
                for row in rows
                if region_total[row["region"]] == region_total[first["region"]]
            ),
        }
        for cat, first in first_by_cat.items()
    )
    executor = QueryExecutor(model=model)
    assert _python_result(executor, query, dataset).rows == oracle
    _no_python(monkeypatch)
    executor._rust_config = _rust_config(max_work_units=4_000)
    assert executor.execute(query, dataset).rows == oracle
    executor._rust_config = _rust_config(max_work_units=1_500)
    with pytest.raises(RustQueryResourceError):
        executor.execute(query, dataset)
