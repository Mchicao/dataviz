from __future__ import annotations

import json
import subprocess
from collections.abc import Callable
from pathlib import Path

import pytest

from apps.dataviz_service.runtime import query_planner as planner_module
from apps.dataviz_service.runtime import rust_query_planner
from apps.dataviz_service.runtime.query_planner import (
    PlannedQuery,
    PolicyViolationError,
    QueryPlanner,
    has_calculated_query_fields,
)
from apps.dataviz_service.runtime.rust_query_planner import (
    BINARY_ENV,
    MODE_ENV,
    PROTOCOL,
    RustServiceQueryPlannerError,
)
from core.contracts.query_ast import Predicate, QueryPolicy, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import Entity, Expression, Field, Metric, SemanticModel
from core.rust_binary import workspace_binary

REPO_ROOT = Path(__file__).resolve().parents[3]
RELEASE_BINARY = (
    workspace_binary("dataviz-service-query-planner")
)
MODES = ["python", "shadow", "rust"]


def _field(name: str, entity: str = "") -> Expression:
    return Expression(kind="field_ref", name=name, entity=entity)


def _measure(name: str) -> Expression:
    return Expression(kind="measure_ref", name=name)


def _sum(child: Expression) -> Expression:
    return Expression(kind="agg", name="sum", children=(child,))


def _model(metrics: dict[str, Expression]) -> SemanticModel:
    return SemanticModel(
        schema_version="2.0.0",
        name="m",
        entities=[
            Entity(
                name="Orders",
                fields=[
                    Field(name="Sales"),
                    Field(name="Profit", expression=_field("Sales")),
                ],
            )
        ],
        metrics=[Metric(name=name, expression=expr) for name, expr in metrics.items()],
    )


def _select(*expressions: Expression, alias: str = "") -> list[SelectItem]:
    return [SelectItem(expression=expression, alias=alias) for expression in expressions]


@pytest.fixture
def release_binary(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert RELEASE_BINARY.is_file(), f"Missing release binary at {RELEASE_BINARY}"
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    return RELEASE_BINARY


def _wide() -> Expression:
    leaf = _field("Sales")
    return Expression(kind="func", name="coalesce", children=(leaf,) * 4095)


CALCULATED_CASES: list[tuple[str, QuerySpec, SemanticModel | None, bool]] = [
    ("direct", QuerySpec("Orders", select=_select(_sum(_field("Profit")))), _model({}), True),
    (
        "other_entity",
        QuerySpec("Orders", select=_select(_field("Profit", "Returns"))),
        _model({}),
        False,
    ),
    (
        "transitive_measure",
        QuerySpec("Orders", filters=[Predicate("gt", _measure("A"), [1])]),
        _model({"A": _sum(_measure("B")), "B": _field("Profit", "Orders")}),
        True,
    ),
    (
        "measure_cycle",
        QuerySpec("Orders", group_by=[_measure("A")]),
        _model({"A": _measure("B"), "B": _measure("A")}),
        False,
    ),
    (
        "sort_alias_skipped",
        QuerySpec(
            "Orders",
            select=_select(_sum(_field("Sales")), alias="Profit"),
            sort_by=[SortKey(_field("Profit"))],
        ),
        _model({}),
        False,
    ),
    (
        "sort_qualified_not_alias",
        QuerySpec(
            "Orders",
            select=_select(_sum(_field("Sales")), alias="Profit"),
            sort_by=[SortKey(_field("Profit", "Orders"))],
        ),
        _model({}),
        True,
    ),
    ("no_model", QuerySpec("Orders", select=_select(_field("Profit"))), None, False),
    ("exactly_cap", QuerySpec("Orders", select=_select(_wide())), _model({}), False),
    (
        "over_cap",
        QuerySpec(
            "Orders", select=_select(_wide()), selections=[Predicate("is_null", _field("x"))]
        ),
        _model({}),
        True,
    ),
]


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize(
    ("query", "model", "expected"),
    [case[1:] for case in CALCULATED_CASES],
    ids=[case[0] for case in CALCULATED_CASES],
)
def test_has_calculated_query_fields_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    release_binary: Path,
    mode: str,
    query: QuerySpec,
    model: SemanticModel | None,
    expected: bool,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    assert planner_module._has_calculated_query_fields_python(query, model, "Orders") is expected
    assert has_calculated_query_fields(query, model, "Orders") is expected
    if mode == "rust":
        assert (
            rust_query_planner.has_calculated_query_fields_native(query, model, "Orders")
            is expected
        )


def _leaky_query() -> QuerySpec:
    item = SelectItem(expression=_field("Sales"))
    object.__setattr__(item, "python_code", "import os")
    object.__setattr__(item, "raw_sql", "SELECT 1")
    return QuerySpec("Orders", select=[item])


PLAN_CASES: list[tuple[str, QueryPolicy, Callable[[], QuerySpec], str | None]] = [
    (
        "raw_attr_leak",
        QueryPolicy(),
        _leaky_query,
        "raw expression attribute(s) ['raw_sql', 'python_code'] are forbidden in the query AST",
    ),
    ("raw_attr_disabled", QueryPolicy(reject_raw_expressions=False), _leaky_query, None),
    (
        "datasource_allowlist",
        QueryPolicy(allowed_datasources=frozenset({"Orders", "Returns"})),
        lambda: QuerySpec("Ven'tas​\U0001f600\\", select=_select(_field("a"))),
        'datasource "Ven\'tas\\u200b\U0001f600\\\\" not in policy allowlist (2 allowed)',
    ),
    (
        "denied_before_allowlist_order",
        QueryPolicy(allowed_fields=frozenset({"Sales"}), denied_fields=frozenset({"SSN"})),
        lambda: QuerySpec(
            "Orders",
            select=_select(_sum(_field("Sales"))),
            filters=[Predicate("eq", _field("Región\n"), ["x"])],
            selections=[Predicate("eq", _field("SSN"), ["y"])],
        ),
        "field 'Región\\n' not in field allowlist",
    ),
    (
        "denied_field_in_group_by",
        QueryPolicy(denied_fields=frozenset({"SSN"})),
        lambda: QuerySpec("Orders", select=_select(_field("a")), group_by=[_sum(_field("SSN"))]),
        "field 'SSN' is denied by policy",
    ),
    (
        "sort_alias_not_field_checked",
        QueryPolicy(allowed_fields=frozenset({"Sales"}), max_limit=5),
        lambda: QuerySpec(
            "Orders",
            select=_select(_sum(_field("Sales")), alias="Total"),
            sort_by=[SortKey(_field("Total"), "desc")],
            limit=5,
        ),
        None,
    ),
    (
        "empty_select",
        QueryPolicy(require_non_empty_select=True),
        lambda: QuerySpec("Orders"),
        "policy requires an explicit select list (SELECT * is not allowed)",
    ),
    (
        "default_limit",
        QueryPolicy(default_limit=50, max_limit=100),
        lambda: QuerySpec("Orders", select=_select(_field("a"))),
        None,
    ),
    (
        "max_limit_clamp",
        QueryPolicy(max_limit=1000),
        lambda: QuerySpec("Orders", select=_select(_field("a")), limit=5000),
        None,
    ),
    (
        "limit_zero_preserved",
        QueryPolicy(default_limit=50, max_limit=100),
        lambda: QuerySpec("Orders", select=_select(_field("a")), limit=0),
        None,
    ),
]


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize(
    ("policy", "build", "violation"),
    [case[1:] for case in PLAN_CASES],
    ids=[case[0] for case in PLAN_CASES],
)
def test_plan_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    release_binary: Path,
    mode: str,
    policy: QueryPolicy,
    build: Callable[[], QuerySpec],
    violation: str | None,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    query = build()
    if violation is not None:
        with pytest.raises(PolicyViolationError) as py_err:
            QueryPlanner._plan_python(policy, query)
        assert str(py_err.value) == violation
        with pytest.raises(PolicyViolationError) as err:
            QueryPlanner(policy).plan(query)
        assert str(err.value) == violation
        return
    expected = QueryPlanner._plan_python(policy, query)
    planned = QueryPlanner(policy).plan(query)
    assert isinstance(planned, PlannedQuery)
    assert planned == expected
    assert planned.policy is policy
    assert (planned.query is query) == (expected.query is query)
    if mode == "rust":
        native = rust_query_planner.plan_native(policy, query)
        assert native == expected and (native.query is query) == (expected.query is query)


def test_rust_repr_matches_cpython_for_every_code_point(
    monkeypatch: pytest.MonkeyPatch, release_binary: Path
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    points = [cp for cp in range(1, 0x110000) if not 0xD800 <= cp <= 0xDFFF and cp not in (34, 39)]
    policy = QueryPolicy(allowed_datasources=frozenset({"\x00"}))
    for start in range(0, len(points), 32768):
        name = "".join(chr(cp) for cp in points[start : start + 32768])
        variants = (name, name + "'", name + '"', name + "'\"") if start == 0 else (name,)
        for text in variants:
            query = QuerySpec(text, select=_select(_field("a")))
            with pytest.raises(PolicyViolationError) as err:
                rust_query_planner.plan_native(policy, query)
            assert str(err.value) == f"datasource {text!r} not in policy allowlist (1 allowed)"


def test_bridge_and_binary_enforce_json_and_budgets(
    monkeypatch: pytest.MonkeyPatch, release_binary: Path
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    with pytest.raises(RustServiceQueryPlannerError, match="rejected"):
        QueryPlanner().plan(QuerySpec("Orders", select=_select(_field("a")), limit=2**64))
    looped = Expression(kind="func", name="coalesce", children=(_field("a"),))
    object.__setattr__(looped, "children", (looped,))
    with pytest.raises(RustServiceQueryPlannerError, match="cycle"):
        QueryPlanner().plan(QuerySpec("Orders", select=_select(looped)))
    monkeypatch.setattr(rust_query_planner, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(RustServiceQueryPlannerError, match="request budget"):
        QueryPlanner().plan(QuerySpec("Orders", select=_select(_field("a" * 128))))

    prefix = b'{"protocol":"dataviz.service_query_planner.v1","op":"plan",'
    for bad_input, reason in [
        (prefix + b'"op":"plan"}', "json_duplicate_key"),
        (prefix + b'"nodes":[]}x', "json_trailing_data"),
        (prefix + b'"limit":NaN}', "json_unexpected_token"),
        (prefix + b'"limit":1e500}', "json_bad_number"),
        (prefix + b'"nodes":' + b"[" * 20 + b"]" * 20 + b"}", "json_depth_budget"),
        (prefix + b'"nodes":[]}', "bad_request_keys"),
    ]:
        proc = subprocess.run(
            [str(release_binary)], input=bad_input, capture_output=True, check=False, timeout=5
        )
        assert proc.returncode == 0
        assert json.loads(proc.stdout) == {
            "protocol": PROTOCOL,
            "status": "rejected",
            "reason": reason,
        }
