from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import dax_result_comparator as comparator
from core.validation import rust_dax_result_comparator as bridge

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-dax-result-comparator")
LOGGER = "core.validation.rust_dax_result_comparator"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release dax-result-comparator worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def test_compare_visual_three_mode_parity_and_edge_cases(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture,
) -> None:
    cases: list[tuple[str, str, Any, Any, Any, str, str]] = [
        ("v_exact", "SUM(Sales)", 10.0, 0.001, 10.0, "match", ""),
        ("v_rel_ok", "AVG(X)", 200.0, 0.01, 202.0, "match", ""),
        ("v_rel_fail", "AVG(X)", 200.0, 0.01, 202.5, "mismatch", "expected=200.0 dax=202.5"),
        ("v_floor_ok", "Ratio", 0.2, 0.01, 0.209, "match", ""),
        ("v_floor_fail", "Ratio", 0.2, 0.01, 0.211, "mismatch", "expected=0.2 dax=0.211"),
        ("v_neg_zero", "M", -0.0, 0.0, 1.0, "mismatch", "expected=-0.0 dax=1.0"),
        ("v_sci", "M", 1e-05, 0.0, 1e16, "mismatch", "expected=1e-05 dax=1e+16"),
        ("v_int_mismatch", "COUNT(Y)", 5, 0.001, 6, "mismatch", "expected=5 dax=6"),
        (
            "v_large_int_diff",
            "ID",
            9007199254740992,
            0.0,
            9007199254740993,
            "mismatch",
            "expected=9007199254740992 dax=9007199254740993",
        ),
        ("v_bool_true_match", "Flag", True, 0.001, 1.0, "match", ""),
        ("v_bool_false_match", "Flag", False, 0.001, 0, "match", ""),
        ("v_bool_mismatch", "Flag", True, 0.001, False, "mismatch", "expected=True dax=False"),
        ("v_exp_none", "M", None, 0.001, 3.0, "not_evaluable", "missing expected_value"),
        ("v_dax_none", "M", 3.0, 0.001, None, "not_evaluable", "missing dax_value"),
        ("v_both_none", "M", None, 0.001, None, "not_evaluable", "missing expected_value"),
    ]
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        for vid, measure, exp_val, tol, dax_val, exp_status, exp_detail in cases:
            expected = comparator.ComparisonResult(vid, measure, exp_status, exp_detail)
            assert comparator.compare_visual(vid, measure, exp_val, tol, dax_val) == expected

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level("INFO", logger=LOGGER):
        result = comparator.compare_visual("v", "M", 10.0, 0.001, 10.0)
    assert result == comparator.ComparisonResult("v", "M", "match", "")
    assert "rust_dax_result_comparator status=match" in caplog.text


def test_compare_corpus_three_mode_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    oracles: list[dict[str, Any]] = [
        {"visual_id": "v1", "measure": "M_oracle", "expected_value": 100.0},
        {"visual_id": "v2", "measure": "", "expected_value": 50.0, "tolerance": 0.1},
        {"visual_id": "v3", "measure": None, "expected_value": 10.0, "tolerance": 0.001},
        {"visual_id": "v4", "expected_value": None},
        {"visual_id": "v5", "measure": "M5", "expected_value": 25.0},
        {"visual_id": "v1", "measure": "M_dup", "expected_value": 102.0, "tolerance": 0.001},
    ]
    queries: list[dict[str, Any]] = [
        {"visual_id": "v1", "measure": "M_query_ignored"},
        {"visual_id": "v2", "measure": "M_old"},
        {"visual_id": "v2", "measure": "M_new"},
        {"visual_id": "v3"},
    ]
    results: dict[str, float | None] = {
        "v1": 100.05,
        "v2": 54.0,
        "v3": 12.0,
        "v4": 1.0,
        "v5": None,
    }

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    py_out = comparator.compare_corpus(oracles, queries, results)
    assert py_out == [
        comparator.ComparisonResult("v1", "M_oracle", "match", ""),
        comparator.ComparisonResult("v2", "M_new", "match", ""),
        comparator.ComparisonResult("v3", "", "mismatch", "expected=10.0 dax=12.0"),
        comparator.ComparisonResult("v4", "", "not_evaluable", "missing expected_value"),
        comparator.ComparisonResult("v5", "M5", "not_evaluable", "missing dax_value"),
        comparator.ComparisonResult("v1", "M_dup", "mismatch", "expected=102.0 dax=100.05"),
    ]

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert comparator.compare_corpus(oracles, queries, results) == py_out

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert comparator.compare_corpus(oracles, queries, results) == py_out


def test_rust_mode_rejects_malformed_json_nonfinite_and_budgets(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    for nonfinite in (float("nan"), float("inf"), float("-inf")):
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_visual("v", "m", nonfinite, 0.001, 1.0)
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_visual("v", "m", 1.0, nonfinite, 1.0)
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_visual("v", "m", 1.0, 0.001, nonfinite)
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_corpus(
                [{"visual_id": "v", "expected_value": nonfinite}],
                [],
                {"v": 1.0},
            )
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_corpus(
                [{"visual_id": "v", "expected_value": 1.0}],
                [],
                {"v": nonfinite},
            )

    with pytest.raises(bridge.RustDaxResultComparatorError):
        comparator.compare_visual("v", "m", 2**64, 0.001, 1.0)
    bad_val: Any = "bad"
    with pytest.raises(bridge.RustDaxResultComparatorError):
        comparator.compare_visual("v", "m", bad_val, 0.001, 1.0)
    with pytest.raises(bridge.RustDaxResultComparatorError):
        comparator.compare_corpus(
            [{"visual_id": "v", "extra_key": 1}],
            [],
            {},
        )
    with pytest.raises(bridge.RustDaxResultComparatorError):
        comparator.compare_corpus(
            [{"visual_id": "v", "expected_value": 1.0, "tolerance": None}],
            [],
            {"v": 1.0},
        )

    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{},"result":{}}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{"visual_id":"v","measure":"m","status":"match","detail":"","extra":NaN}}',
        b'{"protocol":"wrong","status":"ok","result":{"visual_id":"v","measure":"m","status":"match","detail":""}}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"rejected","reason":"invalid_op"}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{"visual_id":"other","measure":"m","status":"match","detail":""}}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{"visual_id":"v","measure":"m","status":"match","detail":"nonempty"}}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{"visual_id":"v","measure":"m","status":"mismatch","detail":"bad"}}',
        b'{"protocol":"dataviz.dax_result_comparator.v1","status":"ok","result":{"visual_id":"v","measure":"m","status":"not_evaluable","detail":"bad"}}',
        b"[" * 40 + b"]" * 40,
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda _payload, _deadline, r=bad_raw: r)
        with pytest.raises(bridge.RustDaxResultComparatorError):
            comparator.compare_visual("v", "m", 1.0, 0.001, 1.0)

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 16)
    with pytest.raises(bridge.RustDaxResultComparatorError):
        comparator.compare_visual("v", "m", 1.0, 0.001, 1.0)
