from collections import Counter
from dataclasses import replace
from datetime import datetime, timedelta
from decimal import Decimal

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    RLSIntent,
    SemanticModel,
)
from core.query_executor import execute_ast_query, execute_query
from core.result_parser import parse_query_result


def _field(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)


def test_unified_query_applies_filters_selections_and_parameters() -> None:
    dataset = Dataset.from_records(
        "orders",
        [
            {"Region": "North", "Category": "A", "Sales": 100},
            {"Region": "North", "Category": "B", "Sales": 50},
            {"Region": "South", "Category": "A", "Sales": 200},
        ],
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(_field("Category")), SelectItem(_field("Sales"))],
        filters=[Predicate("gte", _field("Sales"), [100])],
        selections=[Predicate("in", _field("Region"), ["North"])],
        parameters={"unused": 7},
    )

    result = execute_ast_query(query, dataset)

    assert result["status"] == "success"
    assert result["data"] == [{"Category": "A", "Sales": 100}]
    assert result["diagnostics"] == []


def test_unified_query_preserves_parameter_values() -> None:
    dataset = Dataset.from_records("orders", [{"Sales": 100}])
    query = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(Expression(kind="parameter_ref", name="bonus"), alias="bonus")],
        parameters={"bonus": 5},
    )

    result = execute_ast_query(query, dataset)

    assert result["data"] == [{"bonus": 5}]


def test_unified_query_allows_runtime_parameter_override() -> None:
    dataset = Dataset.from_records("orders", [{"Sales": 100}])
    query = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(Expression(kind="parameter_ref", name="bonus"), alias="bonus")],
        parameters={"bonus": 5},
    )

    result = execute_ast_query(query, dataset, parameters={"bonus": 7})

    assert result["data"] == [{"bonus": 7}]


def test_query_spec_round_trip_preserves_selection_and_parameters() -> None:
    query = QuerySpec(
        from_datasource="orders",
        selections=[Predicate("in", _field("Region"), ["North", "South"])],
        parameters={"bonus": 5},
    )

    restored = QuerySpec.from_dict(query.to_dict())

    assert restored == query


def test_execute_query_honors_cancellation_before_dataset_resolution() -> None:
    result = execute_query(QuerySpec(from_datasource="orders"), {}, cancel=lambda: True)

    assert result["status"] == "cancelled"
    assert result["diagnostics"] == [
        {"code": "query_cancelled", "message": "La consulta fue cancelada."}
    ]


def test_result_parser_preserves_runtime_diagnostics() -> None:
    result = {"status": "error", "error": "bad_query", "diagnostics": [{"code": "E1"}]}

    assert parse_query_result(result) == result


def test_unified_query_returns_diagnostic_for_error_and_cancellation() -> None:
    dataset = Dataset.from_records("orders", [{"Sales": 100}])
    invalid = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(_field("Missing"))],
    )

    error = execute_ast_query(invalid, dataset)
    cancelled = execute_ast_query(invalid, dataset, cancel=lambda: True)

    assert error["status"] == "error"
    assert error["diagnostics"][0]["code"] == "UnknownFieldError"
    assert cancelled["status"] == "cancelled"
    assert cancelled["diagnostics"][0]["code"] == "query_cancelled"


@pytest.mark.parametrize(
    ("operation", "via_metric"),
    [("min", False), ("max", False), ("sum", False), ("sum", True), ("size", False)],
)
def test_grouped_window_reads_each_input_once(
    operation: str, via_metric: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    records = [
        {
            "group": index % 8 if index % 8 else None,
            "amount": None if index % 7 == 0 else Decimal(index % 101 - 50) / 100,
            "keep": index % 3 != 0,
        }
        for index in range(128)
    ]
    dataset = Dataset.from_records("orders", records)
    totals = {}
    for record in records:
        if record["keep"]:
            totals.setdefault(record["group"], Decimal(0))
            if record["amount"] is not None:
                totals[record["group"]] += record["amount"]
    expected = (
        len(totals)
        if operation == "size"
        else {"min": min, "max": max, "sum": sum}[operation](totals.values())
    )
    window = Expression(
        kind="window",
        name=operation,
        children=() if operation == "size" else (
            Expression(kind="agg", name="sum", children=(_field("amount"),)),
        ),
    )
    model = SemanticModel(
        schema_version="2.0.0", name="synthetic",
        entities=[Entity(name="orders", fields=[Field(name="amount")])],
        metrics=[Metric(name="window", expression=window)],
    )
    query = QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(_field("group")),
            SelectItem(
                Expression(kind="measure_ref", name="window") if via_metric else window,
                alias="window",
            ),
        ],
        filters=[Predicate("eq", _field("keep"), [True])],
        group_by=[_field("group")],
    )
    executor = QueryExecutor(model)
    reads: Counter[str] = Counter()
    original = executor._field_value

    def counted_field(name, *args, **kwargs):
        reads[name] += 1
        return original(name, *args, **kwargs)

    monkeypatch.setattr(executor, "_field_value", counted_field)
    output = executor.execute(query, dataset)

    assert output.rows == tuple({"group": key, "window": expected} for key in totals)
    filtered_count = sum(record["keep"] for record in records)
    assert reads["amount"] == (0 if operation == "size" else filtered_count)
    assert reads["group"] == 2 * filtered_count + len(totals)


@pytest.mark.parametrize("operation", ["min", "max", "sum", "size"])
def test_window_preserves_null_and_empty_groups(operation: str) -> None:
    dataset = Dataset.from_records("orders", [
        {"group": "a", "amount": None}, {"group": "b", "amount": None},
    ])
    window = Expression(kind="window", name=operation, children=() if operation == "size" else (
        Expression(kind="agg", name="sum", children=(_field("amount"),)),
    ))
    query = QuerySpec(
        from_datasource="orders",
        select=[SelectItem(_field("group")), SelectItem(window, alias="window")],
        group_by=[_field("group")],
    )
    executor = QueryExecutor()

    assert executor.execute(query, dataset).rows == (
        {"group": "a", "window": 2 if operation == "size" else None},
        {"group": "b", "window": 2 if operation == "size" else None},
    )
    empty = replace(dataset, rows=())
    assert executor.execute(query, empty).rows == ()
    global_query = replace(query, group_by=[], select=[
        SelectItem(window, alias="window"),
        SelectItem(Expression(kind="agg", name="count", children=(_field("amount"),)), alias="n"),
    ])
    assert executor.execute(global_query, empty).rows == (
        {"window": 0 if operation == "size" else None, "n": 0},
    )


def test_window_cache_is_scoped_after_rls_selections_and_parameters() -> None:
    dataset = Dataset.from_records("orders", [
        {"owner": "alice", "group": "a", "amount": 10, "keep": True},
        {"owner": "alice", "group": "b", "amount": 20, "keep": True},
        {"owner": "alice", "group": "c", "amount": None, "keep": True},
        {"owner": "alice", "group": "a", "amount": 50, "keep": False},
        {"owner": "bob", "group": "a", "amount": 900, "keep": True},
    ])
    adjusted = Expression(kind="binary", op="mul", children=(
        _field("amount"), Expression(kind="parameter_ref", name="factor"),
    ))
    model = SemanticModel(
        schema_version="2.0.0", name="synthetic",
        entities=[Entity(name="orders", fields=[
            Field(name=name) for name in dataset.columns
        ] + [Field(name="adjusted", expression=adjusted)])],
        parameters=[Parameter(name="factor", data_type=DataType.INTEGER, default_value=1)],
        rls_intents=[RLSIntent(name="owner", entity="orders", expression=Expression(
            kind="binary", op="eq", children=(_field("owner"), Expression(kind="principal")),
        ))],
    )
    principal = Principal(
        id="alice", tenant_id="synthetic", issuer="https://synthetic.invalid",
        audiences=frozenset({"synthetic"}), expires_at=datetime(2100, 1, 1),
    )
    window = Expression(kind="window", name="sum", children=(Expression(
        kind="agg", name="sum", children=(
            _field("adjusted"),
            Expression(kind="binary", op="gt", children=(
                _field("amount"), Expression(kind="literal", value=0),
            )),
        ),
    ),))
    query = QuerySpec(
        from_datasource="orders", group_by=[_field("group")],
        select=[SelectItem(_field("group")), SelectItem(window, alias="window")],
        selections=[Predicate("eq", _field("keep"), [True])], parameters={"factor": 2},
    )
    executor = QueryExecutor(model, principal=principal)

    assert executor.execute(query, dataset).rows == tuple(
        {"group": group, "window": 60} for group in ("a", "b", "c")
    )
    query = replace(query, parameters={"factor": 3})
    assert executor.execute(query, dataset).rows == tuple(
        {"group": group, "window": 90} for group in ("a", "b", "c")
    )
    assert executor.execute(replace(query, selections=[
        Predicate("eq", _field("keep"), [False]),
    ]), dataset).rows == ({"group": "a", "window": 150},)
    smaller = Dataset.from_records("orders", [
        {"owner": "alice", "group": "b", "amount": 4, "keep": True},
    ])
    assert executor.execute(query, smaller).rows == ({"group": "b", "window": 12},)
    bob = QueryExecutor(model, principal=principal.model_copy(update={"id": "bob"}))
    assert bob.execute(query, dataset).rows == ({"group": "a", "window": 2700},)


@pytest.mark.parametrize(
    ("clock", "source"),
    [
        ("now", "direct"),
        ("now", "measure"),
        ("now", "calculated"),
        ("now", "lookup"),
        ("now", "membership"),
        ("today", "direct"),
    ],
)
def test_volatile_window_dependencies_are_not_reused(
    clock: str, source: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    value = Expression(kind="func", name=clock)
    model = SemanticModel(
        schema_version="2.0.0", name="synthetic",
        entities=[Entity(name="orders", fields=[
            Field(name="group"), Field(name="clock", expression=value),
        ])],
        metrics=[Metric(name="clock", expression=value)],
    )
    operand = {
        "direct": value,
        "measure": Expression(kind="measure_ref", name="clock"),
        "calculated": _field("clock"),
        "lookup": Expression(kind="lookup_map", name="clock", value={}),
        "membership": Expression(kind="set_membership", name="selected", entity="clock"),
    }[source]
    query = QuerySpec(
        from_datasource="orders", group_by=[_field("group")],
        select=[SelectItem(Expression(kind="window", name="max", children=(
            Expression(kind="agg", name="max", children=(operand,)),
        )), alias="window")],
    )
    executor = QueryExecutor(model)
    calls = 0

    def advancing_clock(name, values):
        nonlocal calls
        assert name == clock
        calls += 1
        return datetime(2020, 1, 1) + timedelta(days=calls)

    monkeypatch.setattr(executor, "_function", advancing_clock)
    output = executor.execute(query, Dataset.from_records("orders", [
        {"group": "a"}, {"group": "a"}, {"group": "b"},
    ]))

    assert calls == 6
    assert output.rows == tuple({
        "window": None if source == "membership" else datetime(2020, 1, day),
    } for day in (4, 7))


def test_volatile_window_grouping_is_not_reused(monkeypatch: pytest.MonkeyPatch) -> None:
    executor = QueryExecutor()
    calls = 0

    def advancing_clock(name, values):
        nonlocal calls
        assert name == "now"
        calls += 1
        return datetime(2020, 1, 1) + timedelta(seconds=calls)

    monkeypatch.setattr(executor, "_function", advancing_clock)
    query = QuerySpec(
        from_datasource="orders", group_by=[Expression(kind="func", name="now")],
        select=[SelectItem(Expression(kind="window", name="max", children=(
            Expression(kind="agg", name="sum", children=(_field("amount"),)),
        )), alias="window")],
    )
    output = executor.execute(query, Dataset.from_records("orders", [
        {"amount": 10}, {"amount": 20}, {"amount": None},
    ]))

    assert output.rows == ({"window": 20},) * 3
    assert calls == 12


def test_window_lookup_and_duplicate_aliases_remain_group_specific() -> None:
    total = Expression(kind="agg", name="sum", children=(_field("amount"),))
    query = QuerySpec(
        from_datasource="orders", group_by=[_field("group")],
        select=[
            SelectItem(Expression(kind="window", name="sum", children=(total,)), alias="x"),
            SelectItem(Expression(kind="window", name="max", children=(total,)), alias="x"),
            SelectItem(Expression(kind="window", name="lookup", children=(total,)), alias="x"),
        ],
    )
    output = QueryExecutor().execute(query, Dataset.from_records("orders", [
        {"group": "a", "amount": 10}, {"group": "b", "amount": 20},
    ]))

    assert output.rows == (
        {"x": 30, "x_1": 20, "x_2": 10}, {"x": 30, "x_1": 20, "x_2": 20},
    )
