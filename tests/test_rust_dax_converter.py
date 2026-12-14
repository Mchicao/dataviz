from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any

import pytest

from core import dax_converter
from core import rust_dax_converter as bridge
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-dax-converter")
LOGGER = "core.rust_dax_converter"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-converter worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _call_oracle(fn_name: str, *args: Any, **kwargs: Any) -> Any:
    oracle = getattr(dax_converter, f"_{fn_name}_python")
    try:
        return ("ok", oracle(*args, **kwargs))
    except Exception as exc:
        return ("err", type(exc), str(exc))


def _assert_both(
    monkeypatch: pytest.MonkeyPatch,
    fn_name: str,
    *args: Any,
    **kwargs: Any,
) -> Any:
    expected = _call_oracle(fn_name, *args, **kwargs)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    try:
        if expected[0] == "err":
            with pytest.raises(expected[1]):
                getattr(dax_converter, fn_name)(*args, **kwargs)
            return expected
        dispatched = getattr(dax_converter, fn_name)(*args, **kwargs)
        assert bridge._same(dispatched, expected[1]), (dispatched, expected[1])
        return expected[1]
    finally:
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)


def test_contains_tableau_residual_syntax_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    samples = [
        "",
        "SUM('Orders'[Sales])",
        "Table.First([A])",
        "Foo.RUNNING_SUM(1)",
        '"ELSEIF THEN END CASE WHEN"',
        "[ELSEIF] + [THEN] + [FIXED]",
        "IF [A] THEN 1 END",
        "iif([A], 1, 0)",
        "datepart('day', [D])",
        "{fixed [A] : sum([B])}",
        "RUNNING_SUM(SUM([Sales]))",
        "Table.First(1) + LAST()",
    ]
    for sample in samples:
        _assert_both(monkeypatch, "contains_tableau_residual_syntax", sample)


def test_convert_tableau_to_dax_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    cases: list[tuple[str, str, set[str] | None, set[str] | None]] = [
        ("SUM([Sales])", "O'Brien", None, None),
        ("  -42.5  ", "Orders", None, None),
        ("[[NestedBracket]", "Orders", None, None),
        ("LOOKUP(MAX([EmployeeName]), 0)", "employees", None, None),
        ("RUNNING_SUM(SUM([Sales]))", "Orders", None, None),
        ("WINDOW_AVG(SUM([Sales]))", "Orders", None, None),
        ("DATETRUNC('month', [Date])", "Orders", None, None),
        ("{FIXED [Region], [Segment] : COUNTD([Customer])}", "Orders", None, None),
        ("{INCLUDE [Region] : AVG([Profit])}", "Orders", None, None),
        ("{EXCLUDE [Region], [Segment] : MEDIAN([Sales])}", "Orders", None, None),
        ("DATEPART('WEEKDAY', [Order Date])", "Orders", None, None),
        ("DATEPART('\u017fecond', [Order Date])", "Orders", None, None),
        ("IIF([Value] > 0, STR([Value]), 'none')", "Orders", None, None),
        ("SUM([Sales Total]) + SUM([Sales])", "Orders", {"Sales", "Sales Total"}, None),
        ("SPLIT(UPPER([Name]), ',', 2)", "Orders", None, None),
        (
            "CASE [Parameters].[Parameter 3] WHEN 1 THEN [Sales] WHEN 2 THEN [Profit] END",
            "Orders",
            {"Parameter 3"},
            {"Sales", "Profit"},
        ),
        (
            "IF [Code] = 1 THEN 'One' ELSEIF [Code] = 2 THEN 'Two' ELSE 'Other' END",
            "Orders",
            None,
            None,
        ),
        (
            "IF [A] = 1 AND [B] <> 2 OR [C] = 3 THEN [X] ELSE NULL END",
            "Orders",
            None,
            None,
        ),
        ("CONTAINS([Name], 'a') AND REPLACE([Name], 'a', 'b') <> ''", "Orders", None, None),
        ("DATEDIFF('day', [Start], TODAY())", "Orders", None, None),
        ("IFNULL([Sales], 0) + ZN([Profit])", "Orders", None, None),
        ("IF [Value] > 0 THEN 'positive' END trailing", "Orders", None, None),
    ]
    for formula, table, measures, cols in cases:
        _assert_both(
            monkeypatch,
            "convert_tableau_to_dax",
            formula,
            table_name=table,
            known_measures=measures,
            known_columns=cols,
        )
    for formula, table, measures, cols in cases[:6]:
        _assert_both(
            monkeypatch,
            "convert_tableau_to_dax_diagnostic",
            formula,
            table_name=table,
            known_measures=measures,
            known_columns=cols,
        )


def test_diagnose_filter_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    cases: list[tuple[str, str, list[str] | None, str | None, str | None, bool]] = [
        ("City", "categorical", None, None, None, True),
        ("Category", "categorical", ["A", "B"], None, None, False),
        (
            "Notes",
            "categorical",
            ["O'Brien", 'say "hi"', "both ' and \"", "a\nb\tc\\d\x07"],
            None,
            None,
            False,
        ),
        ("Category", "categorical", [], None, None, False),
        ("Sales", "range", None, "100", "500", False),
        ("Order Date", "date", None, "2023-01-01", None, False),
        ("Field", "", None, None, None, False),
    ]
    for field, kind, values, min_v, max_v, is_action in cases:
        _assert_both(
            monkeypatch,
            "diagnose_filter",
            field,
            kind,
            values=values,
            min_value=min_v,
            max_value=max_v,
            is_action=is_action,
        )


def test_suggest_dax_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    formulas = [
        "SUM([Sales])",
        "IF [A] = 1 AND [B] <> 2 OR [C] = 3 THEN 1 ELSE 0 END",
        "IF [A]=1 THEN 'A' ELSEIF [A]=2 THEN 'B' ELSEIF [A]=3 THEN 'C' ELSEIF [A]=4 THEN 'D' ELSEIF [A]=5 THEN 'E' ELSEIF [A]=6 THEN 'F' ELSE 'X' END",
        "{FIXED [Customer] : SUM([Sales])}",
        "RUNNING_SUM(SUM([Profit]))",
        "IFNULL([Sales], 0) + ZN([Profit])",
    ]
    for formula in formulas:
        _assert_both(monkeypatch, "suggest_dax", formula)


def test_generate_dax_report_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    long_formula = "SUM([Sales]) + " + ("X" * 90)
    calcs: list[dict[str, Any]] = [
        {
            "name": "C1",
            "original": "SUM([Sales])",
            "dax_suggestion": "SUM(Table[Sales])",
            "complexity": "easy",
            "extra_int": 10**40,
            "extra_float": float("nan"),
        },
        {
            "original": long_formula,
            "dax_suggestion": None,
            "complexity": "easy",
            "extra_map": {"nested": [1, -0.0, 1e25, float("inf"), True]},
        },
        {
            "name": None,
            "original": "MIN([A])",
            "dax_suggestion": "MIN(Table[A])",
            "complexity": "easy",
        },
        {
            "name": "C4",
            "original": "MAX([A])",
            "dax_suggestion": "MAX(Table[A])",
            "complexity": "easy",
        },
        {
            "name": "C5",
            "original": "COUNT([A])",
            "dax_suggestion": "COUNT(Table[A])",
            "complexity": "easy",
        },
        {"complexity": "easy", "unused_missing_original": True},
        {"complexity": "medium", "unused": [1, 2, 3]},
        {
            "name": "H1",
            "complexity": "hard",
            "notes": ["Note 1", 42],
            "guide": "Guide text",
        },
        {"name": "H2", "complexity": "hard", "notes": [], "guide": ""},
        {"complexity": "hard"},
        {"complexity": "hard", "notes": ["Ignored fourth hard"]},
        {"complexity": "expert", "notes": ["Ignored expert"]},
    ]
    _assert_both(monkeypatch, "generate_dax_report", [])
    _assert_both(monkeypatch, "generate_dax_report", calcs)
    _assert_both(monkeypatch, "generate_dax_report", [{"original": "x"}])
    _assert_both(monkeypatch, "generate_dax_report", [{"complexity": "easy"}])
    _assert_both(monkeypatch, "generate_dax_report", [{"complexity": "easy", "original": 123}])
    _assert_both(monkeypatch, "generate_dax_report", [{"complexity": "hard", "notes": 123}])
    _assert_both(monkeypatch, "generate_dax_report", [{"complexity": "hard", "guide": 123}])


def test_direct_worker_protocol_rejections() -> None:
    for payload, expected_reason in (
        (b"{bad", "json_unexpected_token"),
        (b'{"a":1,"a":1}', "json_duplicate_key"),
        (b'{"protocol":"bad","op":"suggest_dax"}', "protocol_mismatch"),
        (
            json.dumps(
                {"protocol": bridge.PROTOCOL, "op": "nope"},
                separators=(",", ":"),
            ).encode("utf-8"),
            "unsupported_op",
        ),
        (
            json.dumps(
                {
                    "protocol": bridge.PROTOCOL,
                    "op": "suggest_dax",
                    "tableau_formula": "SUM([A])",
                    "extra": 1,
                },
                separators=(",", ":"),
            ).encode("utf-8"),
            "bad_request_keys",
        ),
    ):
        completed = subprocess.run(
            [str(BINARY)],
            input=payload,
            capture_output=True,
            check=True,
        )
        response = json.loads(completed.stdout.decode("utf-8"))
        assert response["protocol"] == bridge.PROTOCOL
        assert response["status"] == "rejected"
        assert response["reason"] == expected_reason
