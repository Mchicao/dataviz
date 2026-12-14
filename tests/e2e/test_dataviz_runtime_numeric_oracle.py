from __future__ import annotations

from scripts.validate_dataviz_runtime_numeric import _validate_visual


def _visual(*, metric: str = "Sales", filters: list[dict[str, object]] | None = None):
    return {
        "name": "Sales by Category",
        "query": {
            "from_datasource": "demo",
            "filters": filters or [],
            "group_by": [{"kind": "field_ref", "name": "Category"}],
            "limit": None,
            "select": [
                {"alias": "Category", "expression": {"kind": "field_ref", "name": "Category"}},
                {"alias": metric, "expression": {"kind": "measure_ref", "name": metric}},
            ],
        },
    }


def _inputs():
    datasets = {
        "demo": {
            "rows": [
                {"Category": "A", "Sales": 10.0},
                {"Category": "A", "Sales": 5.5},
                {"Category": "B", "Sales": 3.0},
            ]
        }
    }
    metrics = {
        "Sales": {
            "name": "Sales",
            "expression": {
                "kind": "agg",
                "name": "sum",
                "children": [{"kind": "field_ref", "name": "Sales"}],
            },
        }
    }
    return datasets, metrics


def test_exclusion_filters_respect_table_ownership():
    datasets, metrics = _inputs()
    field = {"kind": "field_ref", "name": "Category", "entity": "demo"}
    actual = {"field:Category": ["A"], "measure:Sales": [15.5]}
    for op in ("ne", "not_in"):
        visual = _visual(filters=[{"expression": field, "op": op, "values": ["B"]}])
        assert _validate_visual(visual, actual, datasets, metrics)["status"] == "passed"
    field["entity"] = "other"
    assert _validate_visual(visual, actual, datasets, metrics)["status"] == "not_evaluable"


def test_group_alias_is_read_from_projection_but_arithmetic_uses_source_column():
    datasets, metrics = _inputs()
    visual = _visual()
    visual["query"]["select"][0]["alias"] = "demo.Category"
    actual = {"field:demo.Category": ["B", "A"], "measure:Sales": [3, 15.5]}
    assert _validate_visual(visual, actual, datasets, metrics)["checked_values"] == 2
    actual["measure:Sales"].reverse()
    assert _validate_visual(visual, actual, datasets, metrics)["status"] == "failed"


def test_counts_of_text_do_not_include_nulls_or_conflate_duplicates():
    datasets, metrics = _inputs()
    datasets["demo"]["rows"] = [
        {"Category": "A", "Sales": value} for value in ("same", "same", "", None)
    ]
    for operation, expected in (("count", 3), ("count_distinct", 2)):
        metrics["Sales"]["expression"]["name"] = operation
        actual = {"field:Category": ["A"], "measure:Sales": [expected]}
        result = _validate_visual(_visual(), actual, datasets, metrics)
        assert result["status"] == "passed" and result["checked_values"] == 1
        actual["measure:Sales"] = [4]
        assert _validate_visual(_visual(), actual, datasets, metrics)["status"] == "failed"


def test_independent_oracle_accepts_grouped_sum() -> None:
    datasets, metrics = _inputs()
    result = _validate_visual(
        _visual(),
        {"field:Category": ["A", "B"], "measure:Sales": [15.5, 3.0]},
        datasets,
        metrics,
    )
    assert result["status"] == "passed"
    assert result["checked_values"] == 2


def test_inline_aggregate_uses_source_column_and_output_alias() -> None:
    datasets, metrics = _inputs()
    visual = _visual(metric="Total")
    expression = metrics["Sales"]["expression"]
    visual["query"]["select"][1]["expression"] = expression
    actual = {"field:Category": ["A", "B"], "measure:Total": [15.5, 3.0]}
    assert _validate_visual(visual, actual, datasets, {})["checked_values"] == 2
    actual["measure:Total"] = [10.0, 3.0]
    assert _validate_visual(visual, actual, datasets, {})["status"] == "failed"
    expression["children"][0]["entity"] = "other"
    assert _validate_visual(visual, actual, datasets, {})["status"] == "not_evaluable"


def test_column_aggregate_is_read_from_its_field_role_reference() -> None:
    datasets, metrics = _inputs()
    visual = _visual(metric="Sales")
    visual["query"]["select"][1]["expression"] = metrics["Sales"]["expression"]
    visual["data_roles"] = {"x_axis": "field:Category", "y_axis": ["field:Sales"]}
    actual = {"field:Category": ["A", "B"], "field:Sales": [15.5, 3.0]}
    assert _validate_visual(visual, actual, datasets, {})["checked_values"] == 2
    actual["field:Sales"] = [15.5, 4.0]
    assert _validate_visual(visual, actual, datasets, {})["status"] == "failed"
    visual["data_roles"]["y_axis"] = ["measure:Sales"]
    actual = {"field:Category": ["A", "B"], "field:Sales": [15.5, 3.0]}
    assert _validate_visual(visual, actual, datasets, {})["status"] == "failed"


def test_independent_oracle_detects_numeric_difference() -> None:
    datasets, metrics = _inputs()
    result = _validate_visual(
        _visual(),
        {"field:Category": ["A", "B"], "measure:Sales": [15.0, 3.0]},
        datasets,
        metrics,
    )
    assert result["status"] == "failed"
    assert "actual=15.0 expected=15.5" in result["differences"][0]


def test_independent_oracle_applies_direct_equality_filter() -> None:
    datasets, metrics = _inputs()
    visual = _visual(
        filters=[
            {
                "expression": {"kind": "field_ref", "name": "Category"},
                "op": "eq",
                "values": ["A"],
            }
        ]
    )
    result = _validate_visual(
        visual,
        {"field:Category": ["A"], "measure:Sales": [15.5]},
        datasets,
        metrics,
    )
    assert result["status"] == "passed"


def test_independent_oracle_preserves_computed_group_as_not_evaluable() -> None:
    datasets, metrics = _inputs()
    visual = _visual()
    visual["query"]["group_by"] = [{"kind": "field_ref", "name": "Calculated Category"}]
    result = _validate_visual(visual, {}, datasets, metrics)
    assert result["status"] == "not_evaluable"
    assert "computed group_by" in result["blockers"]


def test_independent_oracle_normalizes_equivalent_midnight_dates() -> None:
    datasets = {"demo": {"rows": [{"Order Date": "2026-08-24 00:00:00", "Sales": 2.0}]}}
    metrics = {
        "Sales": {
            "name": "Sales",
            "expression": {
                "kind": "agg",
                "name": "sum",
                "children": [{"kind": "field_ref", "name": "Sales"}],
            },
        }
    }
    visual = _visual()
    visual["query"]["group_by"] = [{"kind": "field_ref", "name": "Order Date"}]
    visual["query"]["select"][0] = {
        "alias": "Order Date",
        "expression": {"kind": "field_ref", "name": "Order Date"},
    }
    result = _validate_visual(
        visual,
        {"field:Order Date": ["2026-08-24"], "measure:Sales": [2.0]},
        datasets,
        metrics,
    )
    assert result["status"] == "passed"


def test_independent_oracle_ignores_unrelated_ragged_metadata_columns() -> None:
    datasets, metrics = _inputs()
    result = _validate_visual(
        _visual(),
        {
            "field:Category": ["A", "B"],
            "measure:Sales": [15.5, 3.0],
            "metadata:warning": ["approximate"],
        },
        datasets,
        metrics,
    )
    assert result["status"] == "passed"


def test_forecast_validates_historical_months_but_not_estimates() -> None:
    visual = _visual()
    visual["forecast"] = {
        "period": "month",
        "time_field": "Category",
        "ignore_last": 1,
    }
    datasets = {
        "demo": {
            "rows": [
                {"Category": "2026-01-10T00:00:00", "Sales": 2.0},
                {"Category": "2026-01-20T00:00:00", "Sales": 3.0},
                {"Category": "2026-02-10T00:00:00", "Sales": 7.0},
            ]
        }
    }
    _, metrics = _inputs()
    actual = {
        "field:Category": ["2026-01-01T00:00:00", "2026-03-01T00:00:00"],
        "measure:Sales": [5.0, 9.0],
    }

    result = _validate_visual(visual, actual, datasets, metrics)

    assert result["status"] == "partial"
    assert result["checked_values"] == 1
    assert result["limitations"] == ["forecast estimates not independently evaluated"]
