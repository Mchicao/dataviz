from __future__ import annotations

import copy
import json
import logging
import math
import os
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import rust_web_numeric_oracle as bridge
from core.validation import web_numeric_oracle as oracle

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-web-numeric-oracle")
LOGGER = "core.validation.rust_web_numeric_oracle"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setenv(bridge.MODE_ENV, "rust")


def E(kind: str, name: Any = "", op: str = "", value: Any = None, entity: str = "", children: Any = ()) -> dict:
    return {"kind": kind, "name": name, "op": op, "value": value, "entity": entity, "children": list(children)}


def F(name: str) -> dict:
    return E("field_ref", name=name)


def L(value: Any) -> dict:
    return E("literal", value=value)


def AGG(name: str, child: dict) -> dict:
    return E("agg", name=name, children=[child])


ROWS = [
    {"region": "A", "amount": 10.0, "qty": 1, "day": "2024-01-15 00:00:00", "label": " Alpha,Beta ", "code": "x12"},
    {"region": "B", "amount": 20.0, "qty": 2, "day": "2024-01-20T00:00:00", "label": "ßeta", "code": "y7"},
    {"region": "B", "amount": 30.5, "qty": 3, "day": "2024-02-03", "label": "ΑΣ", "code": None},
    {"region": "C", "amount": None, "qty": 4, "day": "2024-02-28 00:00:00", "label": "İx", "code": "z"},
]


def context(rows: list[dict] | None = None, calc: dict[str, dict] | None = None, metrics: list[dict] | None = None) -> dict:
    return {
        "datasets": {"ds": {"rows": copy.deepcopy(ROWS if rows is None else rows)}},
        "semantic_model": {
            "metrics": metrics
            if metrics is not None
            else [{"name": "total", "expression": AGG("sum", F("amount"))}, {"name": "one", "expression": L(1)}],
            "parameters": [
                {"name": "rate", "default_value": 2.5},
                {"name": "S", "default_value": ["A", "C"]},
                {"name": "scalar_set", "default_value": 3},
            ],
            "entities": [
                {"name": "ds", "fields": [{"name": key, "expression": expr} for key, expr in (calc or {}).items()]}
            ],
        },
    }


def visual(select: list[dict], group_by: list[dict] | None = None, **query: Any) -> dict:
    return {
        "name": "v1",
        "page": "p1",
        "kind": "bar",
        "forecast": query.pop("forecast", None),
        "query": {
            "from_datasource": "ds",
            "filters": query.pop("filters", []),
            "group_by": [F("region")] if group_by is None else group_by,
            "select": select,
            "limit": None,
            **query,
        },
    }


def runtime(groups: list[Any], **measures: list[Any]) -> dict:
    result: dict[str, list[Any]] = {"field:region": groups}
    result.update({f"measure:{alias}": values for alias, values in measures.items()})
    return result


def assert_parity_or_shared_failure(item: dict, result: dict | None, ctx: dict) -> None:
    try:
        expected = oracle._evaluate_visual_python(item, result, ctx)
    except (TypeError, ValueError, IndexError, KeyError, AttributeError):
        with pytest.raises(bridge.RustWebNumericOracleError, match="python_"):
            oracle.evaluate_visual(item, result, ctx)
        return
    assert bridge._same(oracle.evaluate_visual(item, result, ctx), expected)


def assert_parity(item: dict, result: dict | None, ctx: dict) -> oracle.VisualVerdict:
    expected = oracle._evaluate_visual_python(item, result, ctx)
    native = oracle.evaluate_visual(item, result, ctx)
    assert type(native) is oracle.VisualVerdict
    assert bridge._same(native, expected), (native, expected)
    assert native.detail == expected.detail
    return expected


ROW_EXPRESSIONS = {
    "literal_number": L(5),
    "literal_text": L("x"),
    "field_ref": F("amount"),
    "field_ref_missing": F("nope"),
    "field_ref_unnamed": E("field_ref", name=""),
    "parameter_ref": E("parameter_ref", name="rate"),
    "parameter_ref_missing": E("parameter_ref", name="ghost"),
    "measure_ref_row": E("measure_ref", name="total"),
    "measure_ref_literal": E("measure_ref", name="one"),
    "measure_ref_missing": E("measure_ref", name="ghost"),
    "set_membership": E("set_membership", name="S", entity="region"),
    "set_membership_calc": E("set_membership", name="S", entity="calc_region"),
    "set_membership_scalar": E("set_membership", name="scalar_set", entity="region"),
    "set_membership_missing": E("set_membership", name="ghost", entity="region"),
    "lod_fixed_sum": E("lod", name="fixed", children=[AGG("sum", F("qty")), F("region")]),
    "lod_fixed_median": E("lod", name="fixed", children=[AGG("median", F("qty"))]),
    "lod_fixed_min_date": E("lod", name="fixed", children=[AGG("min", F("day")), F("region")]),
    "lod_fixed_count_distinct": E("lod", name="fixed", children=[AGG("count_distinct", F("day"))]),
    "lod_include": E("lod", name="include", children=[AGG("sum", F("qty"))]),
    "lod_not_agg": E("lod", name="fixed", children=[F("qty")]),
    "unary_neg": E("unary", op="neg", children=[F("qty")]),
    "unary_pos": E("unary", op="pos", children=[F("qty")]),
    "binary_add": E("binary", op="add", children=[F("qty"), F("amount")]),
    "binary_concat": E("binary", op="add", children=[F("region"), L("!")]),
    "binary_sub_text": E("binary", op="sub", children=[F("region"), L(1)]),
    "binary_div_zero": E("binary", op="div", children=[F("qty"), L(0)]),
    "binary_div": E("binary", op="div", children=[F("qty"), L(3)]),
    "binary_mul": E("binary", op="mul", children=[F("qty"), E("parameter_ref", name="rate")]),
    "binary_lt_text": E("binary", op="lt", children=[F("region"), L("B")]),
    "binary_and": E("binary", op="and", children=[F("qty"), L("")]),
    "binary_unknown": E("binary", op="pow", children=[F("qty"), L(2)]),
    "binary_one_child": E("binary", op="add", children=[F("qty")]),
    "conditional": E("conditional", children=[E("binary", op="gt", children=[F("qty"), L(2)]), L(1.5), L(-1)]),
    "conditional_non_bool": E("conditional", children=[F("qty"), L(1), L(2)]),
    "func_coalesce": E("func", name="coalesce", children=[F("code"), L("none")]),
    "func_contains": E("func", name="contains", children=[F("label"), L("BETA")]),
    "func_length": E("func", name="length", children=[F("label")]),
    "func_lower": E("func", name="lower", children=[F("label")]),
    "func_upper": E("func", name="upper", children=[F("label")]),
    "func_trim": E("func", name="trim", children=[F("label")]),
    "func_abs": E("func", name="abs", children=[E("unary", op="neg", children=[F("amount")])]),
    "func_to_string": E("func", name="to_string", children=[F("amount")]),
    "func_split": E("func", name="split", children=[F("label"), L(","), L("2")]),
    "func_replace": E("func", name="replace", children=[F("region"), L("B"), L("b")]),
    "func_regexp_extract": E("func", name="regexp_extract", children=[F("code"), L("[0-9]+")]),
    "func_regexp_replace": E("func", name="regexp_replace", children=[F("region"), L("(B)"), L("<\\1>")]),
    "func_unknown": E("func", name="soundex", children=[F("region")]),
    "lookup_map": E("lookup_map", name="day", value={"2024-01-15": "mid", "2024-02-03": "feb"}),
    "lookup_map_invalid": E("lookup_map", name="day", value=["x"]),
    "self_recursive": F("loop"),
    "unknown_kind": E("window", name="size"),
}


@pytest.mark.parametrize("name", sorted(ROW_EXPRESSIONS))
def test_row_expression_kinds_match_python(name: str) -> None:
    calc = {"value": ROW_EXPRESSIONS[name], "calc_region": F("region"), "loop": F("loop")}
    select = [
        {"alias": "distinct", "expression": AGG("count_distinct", F("value"))},
        {"alias": "total", "expression": AGG("sum", F("value"))},
    ]
    result = runtime(["A", "B", "C"], distinct=[1.0, 1.0, 1.0], total=[0.0, 0.0, 0.0])
    assert_parity_or_shared_failure(visual(select), result, context(calc=calc))


def test_group_keys_merge_numeric_equivalents_but_count_distinct_keeps_reprs() -> None:
    rows = [{"key": 1, "v": 1.0}, {"key": 1.0, "v": 2.0}, {"key": True, "v": 3.0}, {"key": "1", "v": 4.0}]
    select = [
        {"alias": "sum", "expression": AGG("sum", F("v"))},
        {"alias": "distinct", "expression": AGG("count_distinct", F("key"))},
    ]
    result = {"field:key": [1.0, "1", 2], "measure:sum": [6.0, 4.0, 0.0], "measure:distinct": [3.0, 1.0, 0.0]}
    verdict = assert_parity(visual(select, [F("key")]), result, context(rows=rows))
    assert verdict.groups == 2
    assert verdict.differences == ("extra group: (2,)",)


def test_binary_eq_with_null_operand_fails_like_python(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    calc = {"flag": E("binary", op="eq", children=[F("code"), L("z")])}
    item = visual([{"alias": "n", "expression": AGG("count", F("flag"))}])
    ctx = context(calc=calc)
    with pytest.raises(TypeError):
        oracle._evaluate_visual_python(item, None, ctx)
    with pytest.raises(bridge.RustWebNumericOracleError, match="python_type_error"):
        oracle.evaluate_visual(item, None, ctx)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER), pytest.raises(TypeError):
        oracle.evaluate_visual(item, None, ctx)
    assert "rust_web_numeric_oracle status=python_error" in caplog.text


def test_filters_dates_and_forecast_grouping_match_python() -> None:
    filters = [
        {"op": "between", "expression": F("day"), "values": ["2024-01-15", "2024-02-28"]},
        {"op": "not_contains", "expression": F("code"), "values": ["q"]},
        {"op": "in", "expression": F("qty"), "values": [1, 2.0, 4]},
    ]
    forecast = {"period": "month", "time_field": "day", "ignore_last": 1}
    item = visual(
        [{"alias": "total", "expression": E("measure_ref", name="total")}],
        [F("day")],
        filters=filters,
        forecast=forecast,
    )
    result = {"field:day": ["2024-01-01", "2024-03-01"], "measure:total": [30.0, 99.0]}
    verdict = assert_parity(item, result, context())
    assert verdict.status == "match"
    assert "forecast_not_evaluated" in verdict.limitations


@pytest.mark.parametrize(
    ("op", "values"),
    [
        ("eq", ["A"]),
        ("neq", "A"),
        ("not_in", ["A", "C"]),
        ("lt", [25]),
        ("gte", ["B"]),
        ("starts_with", ["İ"]),
        ("ends_with", ["a"]),
        ("is_null", None),
        ("is_not_null", []),
        ("lt", [True]),
        ("between", [1]),
        ("regex", ["x"]),
    ],
)
def test_filter_operators_match_python(op: str, values: Any) -> None:
    field = "amount" if op in {"lt", "between"} else "region" if op in {"eq", "neq", "not_in", "gte"} else "label"
    filters = [{"op": op, "expression": F(field), "values": values}]
    item = visual([{"alias": "total", "expression": E("measure_ref", name="total")}], filters=filters)
    assert_parity(item, runtime(["A"], total=[10.0]), context())


def test_nan_tolerance_and_float_repr_ties_match_python() -> None:
    rows = [{"region": "A", "v": 1.0}, {"region": "B", "v": 2.0}, {"region": "C", "v": None}]
    select = [{"alias": "total", "expression": AGG("sum", F("v"))}]
    within = 1.0 * (1 + 5e-10)
    result = runtime(["A", "B", "C"], total=[within, 662100177658617.2, None])
    verdict = assert_parity(visual(select), result, context(rows=rows))
    assert verdict.differences == ("measure:total ('B',): actual=662100177658617.2 expected=2.0",)
    clean = assert_parity(visual(select), runtime(["A", "B", "C"], total=[1.0, 2.0 + 1e-9, None]), context(rows=rows))
    assert clean.status == "match" and clean.checked_values == 3


@pytest.mark.parametrize(
    ("select", "group_by"),
    [
        ([{"alias": "size", "expression": E("window", name="size", value={"order_fields": ["region"]})}], None),
        ([{"alias": "bad", "expression": E("measure_ref", name="ghost")}], None),
        ([{"alias": "cycle", "expression": E("measure_ref", name="cycle")}], None),
        ([{"alias": "nothing", "expression": F("amount")}], None),
        ([{"alias": "cond", "expression": E("conditional", children=[L(True), L(1), L(2)])}], []),
    ],
)
def test_group_level_blockers_match_python(select: list[dict], group_by: list[dict] | None) -> None:
    metrics = [{"name": "cycle", "expression": E("measure_ref", name="cycle")}]
    assert_parity(visual(select, group_by), {"measure:size": [3.0, 3.0, 3.0]}, context(metrics=metrics))


def test_early_verdicts_match_python() -> None:
    select = [{"alias": "total", "expression": E("measure_ref", name="total")}]
    assert_parity({"name": 3, "query": None}, None, context())
    assert_parity(visual(select, limit=10), None, context())
    assert_parity(visual(select), None, context(rows=[]))
    assert_parity(visual(select), None, {"datasets": {}})
    assert_parity(visual(select), {"field:region": ["A"]}, context())
    assert_parity(visual(select), {"field:region": ["A"], "measure:total": [1.0, 2.0]}, context())


def write_case(directory: Path, rows: list[dict], values: list[Any], source: str | None = None) -> Path:
    directory.mkdir(parents=True)
    plan = [visual([{"alias": "total", "expression": E("measure_ref", name="total")}]), {"name": "textbox", "query": None}, 7]
    payload = {"plan": {"visuals": plan}, "results": {"visuals": {"v1": runtime(["A", "B", "C"], total=values)}}}
    (directory / "payload.json").write_text(json.dumps(payload), encoding="utf-8")
    (directory / "query_context.json").write_text(json.dumps(context(rows=rows)), encoding="utf-8")
    if source is not None:
        (directory / "summary.json").write_text(json.dumps({"source": source}), encoding="utf-8")
    return directory


def test_evaluate_case_and_corpus_match_python(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    artifact = tmp_path / "artifact.twbx"
    artifact.write_bytes(b"workbook")
    good = write_case(tmp_path / "good", ROWS, [10.0, 50.5, None], str(artifact))
    bad = write_case(tmp_path / "bad", ROWS, [11.0, 50.5, None])
    (tmp_path / "bad" / "summary.json").write_text("{not json", encoding="utf-8")
    empty = tmp_path / "empty"
    empty.mkdir()
    for case_dir in (good, bad, empty):
        expected = oracle._evaluate_case_python(case_dir)
        assert bridge._same(oracle.evaluate_case(case_dir), expected)
    assert oracle._evaluate_case_python(good)["source_sha256"] is not None
    paths = {"good": good, "bad": bad, "empty": empty}
    expected_report = oracle._evaluate_corpus_python(paths)
    native_report = oracle.evaluate_corpus(paths)
    assert native_report["generated_at"] and bridge._same_report(native_report, expected_report)
    assert native_report["totals"] == {
        "demos": 3, "visuals": 4, "match": 1, "mismatch": 1, "not_evaluable": 2, "checked_values": 6,
    }
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        report = oracle.evaluate_corpus(paths)
    assert bridge._same_report(report, expected_report)
    assert caplog.text.count("rust_web_numeric_oracle status=match") == 1


def junction(link: Path, target: Path) -> None:
    if os.name != "nt":
        pytest.skip("junctions are Windows-only")
    import _winapi

    _winapi.CreateJunction(str(target), str(link))


def test_junctioned_case_and_binary_fail_closed_in_rust_mode(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    real = write_case(tmp_path / "real", ROWS, [10.0, 50.5, None])
    junction(tmp_path / "linked_case", real)
    junction(tmp_path / "linked_release", BINARY.parent)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustWebNumericOracleError, match="symlinked"):
        oracle.evaluate_case(tmp_path / "linked_case")
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "linked_release" / BINARY.name))
    with pytest.raises(bridge.RustWebNumericOracleError, match="non-symlink"):
        oracle.evaluate_visual(visual([]), None, context())


def test_shadow_logs_match_and_rejected(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    item = visual([{"alias": "total", "expression": E("measure_ref", name="total")}])
    result = runtime(["A", "B", "C"], total=[10.0, 50.5, None])
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        first = oracle.evaluate_visual(item, result, context())
        monkeypatch.setenv(bridge.BINARY_ENV, str(ROOT / "missing-worker.exe"))
        second = oracle.evaluate_visual(item, result, context())
    assert first == second and first.status == "match"
    assert "status=match" in caplog.text and "status=rejected" in caplog.text


def deep(levels: int) -> dict:
    value: list = []
    for _ in range(levels):
        value = [value]
    return {"nested": value}


@pytest.mark.parametrize(
    "ctx",
    [
        {"datasets": {"ds": {"rows": (ROWS[0],)}}},
        {"datasets": {1: {}}},
        {"datasets": {"ds": {"rows": [{"amount": 2**64}]}}},
        {"datasets": {"ds": {"rows": [{"amount": math.nan}]}}},
        deep(150),
    ],
)
def test_non_json_or_unbounded_requests_fail_closed(ctx: dict) -> None:
    with pytest.raises(bridge.RustWebNumericOracleError):
        bridge.evaluate_visual_native(visual([]), None, ctx)


def test_oversized_request_and_unknown_operation_fail_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    with pytest.raises(bridge.RustWebNumericOracleError, match="unknown_op"):
        bridge._execute({"protocol": bridge.PROTOCOL, "op": "drop_tables"})
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 1024)
    with pytest.raises(bridge.RustWebNumericOracleError, match="budget"):
        bridge.evaluate_visual_native(visual([]), None, context())
