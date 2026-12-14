from __future__ import annotations

import logging
from datetime import UTC, date, datetime
from decimal import Inexact, localcontext
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import dax_table_result_comparator as comparator
from core.validation import rust_dax_table_result_comparator as bridge

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-dax-table-result-comparator")
LOGGER = "core.validation.rust_dax_table_result_comparator"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_equal_exact(left: Any, right: Any) -> None:
    assert type(left) is type(right)
    if type(left) is float:
        assert left.hex() == right.hex()
    elif isinstance(left, dict):
        assert list(left.keys()) == list(right.keys())
        for key in left:
            _assert_equal_exact(left[key], right[key])
    elif isinstance(left, list):
        assert len(left) == len(right)
        for a, b in zip(left, right, strict=True):
            _assert_equal_exact(a, b)
    else:
        assert left == right


def _assert_parity(
    monkeypatch: pytest.MonkeyPatch,
    visual_id: str,
    measure: str,
    visual: dict[str, Any],
    expected_result: dict[str, Any],
    actual_rows: list[dict[str, Any]],
    **kwargs: Any,
) -> dict[str, Any]:
    expected = comparator._compare_visual_rows_python(
        visual_id,
        measure,
        visual,
        expected_result,
        actual_rows,
        **kwargs,
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = comparator.compare_visual_rows(
        visual_id,
        measure,
        visual,
        expected_result,
        actual_rows,
        **kwargs,
    )
    _assert_equal_exact(dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_shadow_mode_logs_match_mismatch_rejected_and_python_error(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "Region"}]}}
    expected = {"field:Region": ["East"], "measure:Sales": [10.0]}
    actual = [{"sales[Region]": "East", "[value]": 10.0}]
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)

    res = comparator.compare_visual_rows("v", "Sales", visual, expected, actual)
    assert res["status"] == "match"
    assert "rust_dax_table_result_comparator status=match" in caplog.text

    caplog.clear()
    fake_mismatch = dict(res)
    fake_mismatch["checked_values"] = 99
    monkeypatch.setattr(bridge, "compare_visual_rows_native", lambda *_a, **_kw: fake_mismatch)
    res2 = comparator.compare_visual_rows("v", "Sales", visual, expected, actual)
    assert res2 == res
    assert "rust_dax_table_result_comparator status=mismatch" in caplog.text

    caplog.clear()

    def raise_rejected(*_a: Any, **_kw: Any) -> dict[str, Any]:
        raise bridge.RustDaxTableResultComparatorError("rejected")

    monkeypatch.setattr(bridge, "compare_visual_rows_native", raise_rejected)
    res3 = comparator.compare_visual_rows("v", "Sales", visual, expected, actual)
    assert res3 == res
    assert "rust_dax_table_result_comparator status=rejected" in caplog.text

    caplog.clear()
    bad_visual: Any = {"query": "not_a_dict"}
    with pytest.raises(AttributeError):
        comparator.compare_visual_rows("v", "Sales", bad_visual, expected, actual)
    assert "rust_dax_table_result_comparator status=python_error" in caplog.text


def test_rejects_non_default_decimal_context_and_custom_objects(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    class Alias:
        __hash__ = object.__hash__

        def __eq__(self, other: object) -> bool:
            return isinstance(other, str) and other == "alias"

    alias = Alias()
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "Id"}]}}
    expected = {"field:Id": [alias], "measure:Sales": [1]}
    actual = [{"[Id]": "alias", "[value]": 1}]

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    res = comparator.compare_visual_rows("v", "Sales", visual, expected, actual)
    assert res["status"] == "match"
    assert "rust_dax_table_result_comparator status=rejected" in caplog.text

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustDaxTableResultComparatorError):
        comparator.compare_visual_rows("v", "Sales", visual, expected, actual)

    with localcontext() as ctx:
        ctx.prec = 3
        with pytest.raises(bridge.RustDaxTableResultComparatorError):
            comparator.compare_visual_rows(
                "v", "Sales", visual, {"field:Id": [12345], "measure:Sales": [1]}, [{"[Id]": "12346", "[value]": 1}]
            )

    with localcontext() as ctx:
        ctx.traps[Inexact] = True
        with pytest.raises(bridge.RustDaxTableResultComparatorError):
            comparator.compare_visual_rows(
                "v", "Sales", visual, {"field:Id": [12345], "measure:Sales": [1]}, [{"[Id]": "12346", "[value]": 1}]
            )


def test_parity_grouped_case_dates_and_python_date_objects(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "Order Date"}]}}
    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Order Date": ["2026-01-02", date(2026, 1, 3), datetime(2026, 1, 4, 0, 0, 0), datetime(2026, 1, 5, 12, 30, 0)], "measure:Sales": [4.0, 5.0, 6.0, 7.0]},
        [
            {"t[Order Date]": "2026-01-02 00:00:00", "[value]": 4.0},
            {"t[Order Date]": "03-01-2026 0:00:00", "[value]": 5.0},
            {"t[Order Date]": "2026-01-04T00:00:00", "[value]": 6.0},
            {"t[Order Date]": "2026-01-05T12:30:00", "[value]": 7.0},
        ],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Order Date": [datetime(2026, 1, 4, 0, 0, 0, tzinfo=UTC)], "measure:Sales": [1.0]},
        [{"t[Order Date]": "2026-01-04", "[value]": 1.0}],
    )

    for raw_date in (
        "1-1-1 0:0:0",
        "1-1-0001 0:0:0",
        "29-02-2019 0:0:0",
        "29-02-2020 0:0:0.000000",
        "01-11-2017 0:00:00.1",
        "xT00:00:00T00:00:00",
    ):
        _assert_parity(
            monkeypatch,
            "v",
            "Sales",
            visual,
            {"field:Order Date": [raw_date], "measure:Sales": [1]},
            [{"t[Order Date]": "0001-01-01", "[value]": 1}],
        )


def test_parity_not_evaluable_and_inconsistent_lengths(monkeypatch: pytest.MonkeyPatch) -> None:
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "A'B"}, {"kind": "field_ref", "name": "C"}]}}
    r1 = _assert_parity(monkeypatch, "v", "Sales", visual, {}, [{"[value]": 1.0}])
    assert r1["status"] == "not_evaluable"
    assert "field:A'B" in r1["cause"]

    r2 = _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:A'B": ["x", "y"], "field:C": ["z"], "measure:Sales": [1, 2]},
        [],
    )
    assert r2["status"] == "not_evaluable"
    assert r2["cause"] == "expected payload columns have inconsistent lengths"


def test_parity_types_bool_int_float_and_tolerances(monkeypatch: pytest.MonkeyPatch) -> None:
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "Id"}]}}

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [True, 0, 2, "2"], "measure:Sales": [10, 20.0, 30, 40]},
        [
            {"[Id]": 1, "[value]": 10.0},
            {"[Id]": False, "[value]": 20},
            {"[Id]": 2.0, "[value]": 30.000000001},
            {"[Id]": "2.0", "[value]": 41},
        ],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [1], "measure:Sales": [False]},
        [{"[Id]": True, "[value]": 1e-12}],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [1, 2], "measure:Sales": [1, 2]},
        [{"[Id]": True, "[value]": 9}],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [1], "measure:Sales": [10]},
        [{"[Id]": True, "[value]": 9}, {"[Id]": 2, "[value]": 1}],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [10**20, 10**20 + 1, 10**30], "measure:Sales": [1, 2, 3]},
        [
            {"[Id]": float(10**20), "[value]": 1},
            {"[Id]": float(10**20 + 1), "[value]": 2},
            {"[Id]": "1000000000000000000000000000001", "[value]": 3},
        ],
    )


def test_parity_ambiguity_coercions_duplicates_malformed_and_sorting(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    visual = {"query": {"group_by": [{"kind": "field_ref", "name": "Id"}, {"kind": "field_ref", "name": "Label"}]}}

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        visual,
        {"field:Id": [0, "0", None, "a'b", 'c"d', 1e16, 1e-5], "field:Label": ["A", "B", "C", "D", "E", "F", "G"], "measure:Sales": [1, 2, 3, 4, 5, 6, 7]},
        [
            {"b[Id]": "0.0", "a[Id]": "ignored", "[Label]": "A", "[value]": 1},
            {"[Id]": "0.0", "[Label]": "B", "[value]": 2},
            {"[Id]": False, "[Label]": "C", "[value]": 3},
            {"[Id]": "0.0", "[Label]": "B", "[value]": 99},
            {"[Id]": "extra", "[value]": 5},
            {"[Id]": "missing_val", "[Label]": "Z"},
        ],
        blank_false_group_fields={"Id"},
        blank_empty_string_group_fields={"Id"},
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        {"query": {"group_by": [{"kind": "field_ref", "name": "Maker"}]}},
        {"field:Maker": ["DAX", "Dax", "DAX"], "measure:Sales": [2.0, 3.0, 4.0]},
        [
            {"t[__bridge_case_maker]": "DAX", "[value]": 4.0},
            {"t[__bridge_case_maker]": "Dax\u200b", "[value]": 3.0},
            {"t[Maker]": "Fallback", "[value]": 1.0},
        ],
        case_surrogate_group_fields={"Maker": "__bridge_case_maker"},
    )


def test_parity_forecast_and_scalar_inputs(monkeypatch: pytest.MonkeyPatch) -> None:
    visual = {
        "query": {"group_by": [{"kind": "field_ref", "name": "Order Date"}]},
        "forecast": {"period": "month", "ignore_last": 1, "horizon": 2},
    }
    expected = {
        "field:Order Date": ["2018-10-01T00:00:00", "2018-11-01T00:00:00", "2018-12-01T00:00:00"],
        "field:Forecast Indicator": ["Actual", "Actual", "Estimate"],
        "measure:Sales": [10.0, 20.0, 30.0],
    }
    actual = [
        {"[Order Date]": "01-10-2018 0:00:00", "[value]": 10.0},
        {"[Order Date]": "01-11-2018 0:00:00", "[value]": 20.0},
    ]
    _assert_parity(monkeypatch, "v", "Sales", visual, expected, actual)

    _assert_parity(
        monkeypatch,
        "v",
        "Sales",
        {"query": {"group_by": [{"kind": "field_ref", "name": "Category"}]}},
        {"field:Category": "Furniture", "measure:Sales": 741999.7953},
        [{"t[Category]": "Furniture", "value": 741999.7953}],
    )

    _assert_parity(
        monkeypatch,
        "v",
        "Count",
        {"query": {"group_by": []}},
        {"measure:Count": 0},
        [{"[value]": 0}],
    )
