from __future__ import annotations

import copy
import json
import logging
import stat
import sys
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core import rust_core_pbi_analyzers
from core.compilers.powerbi import compiler as pbi
from core.compilers.powerbi import rust_compiler as bridge
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler, compile_powerbi_render_plan
from core.compilers.render_plan import RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import SemanticModel
from core.contracts.source_ast import SourceAST, SourceNode
from core.importers.powerbi import import_powerbi
from core.rust_binary import workspace_binary
from tests.importers.test_powerbi_auto_date import auto_date_level, auto_date_project
from tests.importers.test_powerbi_source_ast import (
    _build_pbip_project,
    _pbip_page,
    _pbir_in_filter,
)

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-powerbi-compiler")
LOGGER = "core.compilers.powerbi.rust_compiler"
SLICER = "00000000-0000-0000-0000-000000000010"
BAR = "00000000-0000-0000-0000-000000000011"
OTHER = "00000000-0000-0000-0000-000000000012"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release powerbi-compiler worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _column(entity: str, name: str) -> dict[str, Any]:
    return {"Column": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}}


def _measure(entity: str, name: str) -> dict[str, Any]:
    return {"Measure": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}}


def _aggregation(entity: str, name: str, function: int) -> dict[str, Any]:
    return {"Aggregation": {"Expression": _column(entity, name), "Function": function}}


def _chart(
    visual_type: str = "clusteredBarChart",
    *,
    sort: Any = None,
    position: dict[str, Any] | None = None,
    state: dict[str, Any] | None = None,
) -> dict[str, Any]:
    query: dict[str, Any] = {
        "queryState": state
        if state is not None
        else {
            "Category": {"projections": [{"field": _column("Customer", "Region")}]},
            "Y": {"projections": [{"field": _measure("Sales", "TotalAmount")}]},
        }
    }
    if sort is not None:
        query["sortDefinition"] = sort
    payload: dict[str, Any] = {"visual": {"visualType": visual_type, "query": query}}
    if position is not None:
        payload["position"] = position
    return payload


def _single(visual_type: str = "clusteredBarChart", **kwargs: Any) -> dict[str, Any]:
    return _chart(
        visual_type,
        state={
            "Category": {"projections": [{"field": _column("Customer", "Region")}]},
        },
        **kwargs,
    )


def _ref(field: dict[str, Any], direction: str = "Ascending") -> dict[str, Any]:
    return {"field": field, "direction": direction}


def _project(
    tmp_path: Path,
    *,
    page: dict[str, Any] | None = None,
    visuals: dict[str, dict[str, Any]] | None = None,
    report: dict[str, Any] | None = None,
) -> SourceAST:
    root = _build_pbip_project(tmp_path)
    page_dir, _ = _pbip_page(root)
    if page is not None:
        path = page_dir / "page.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data.update(page)
        path.write_text(json.dumps(data), encoding="utf-8")
    for visual_id, payload in (visuals or {}).items():
        target = page_dir / "visuals" / visual_id
        target.mkdir(parents=True, exist_ok=True)
        (target / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    if report is not None:
        path = root / "Sales.Report" / "definition" / "report.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        data.update(report)
        path.write_text(json.dumps(data), encoding="utf-8")
    return import_powerbi(root)


def _oracle(ast: SourceAST) -> tuple[PowerBIRenderPlanCompiler, SemanticModel, list[str], Any]:
    compiler = PowerBIRenderPlanCompiler()
    model, notes = compiler._prepare(ast)
    try:
        expected: Any = compiler._python_compile(ast, model, list(notes))
    except Exception as exc:
        expected = exc
    return compiler, model, notes, expected


def _both(ast: SourceAST) -> Any:
    compiler, model, notes, expected = _oracle(ast)
    try:
        actual: Any = bridge.compile_native(compiler, ast, model, notes)
    except Exception as exc:
        actual = exc
    if isinstance(expected, Exception):
        assert type(actual) is type(expected), (expected, actual)
        assert str(actual) == str(expected)
    else:
        assert not isinstance(actual, Exception), repr(actual)
        assert bridge._equivalent(actual, expected)
    return expected


def test_pbix_physical_bindings_and_filters(tmp_path: Path) -> None:
    source = {"SourceRef": {"Source": "s"}}
    amount = {"Column": {"Expression": source, "Property": "Amount"}}
    key = {"Column": {"Expression": source, "Property": "CustomerKey"}}
    measure = {"Measure": {"Expression": source, "Property": "TotalAmount"}}
    query = {
        "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
        "Select": [
            {"Name": "private-label", **measure},
            {"Name": "Sum(Wrong.Amount)", "Aggregation": {"Expression": amount, "Function": 1}},
            {"Name": "private-count", "Aggregation": {"Expression": amount, "Function": 5}},
            {"Name": "Other.Key", **key},
        ],
    }
    predicate = {"In": {"Expressions": [key], "Values": [[{"Literal": {"Value": "17L"}}]]}}
    filtered = {**query, "Where": [{"Condition": {"Not": {"Expression": predicate}}}]}
    wrong = {**query, "From": [{"Name": "s", "Entity": "Customer"}]}
    visuals = []
    for name, native in (("chart", filtered), ("wrong", wrong), ("blocked", query)):
        single: dict[str, Any] = {
            "visualType": "columnChart",
            "projections": {
                "Category": [{"queryRef": "Other.Key"}],
                "Y": [
                    {"queryRef": "Sum(Wrong.Amount)"},
                    {"queryRef": "private-label"},
                    {"queryRef": "private-count"},
                ],
            },
            "objects": {"title": "private-caption"},
        }
        if name != "chart":
            single["prototypeQuery"] = native
        if name == "wrong":
            single["projections"] = {"Y": [{"queryRef": "private-label"}]}
        command = {"SemanticQueryDataShapeCommand": {"Query": native}}
        visuals.append(
            {
                "x": 37,
                "y": 42,
                "width": 240,
                "height": 120,
                "config": json.dumps({"name": name, "singleVisual": single}),
                "query": json.dumps({"Commands": [command]}),
                "filters": [
                    {"filter": {"Where": [{"Condition": {"Unsupported": "private-value"}}]}}
                ]
                if name == "blocked"
                else [],
                "dataTransforms": "private-cache",
            }
        )
    layout = {"sections": [{"name": "page", "visualContainers": visuals}]}
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    assert "private-" not in json.dumps(raw)
    root = SourceNode.from_dict(raw)
    source_ast = _project(tmp_path)
    layout_only = replace(source_ast, root=root)
    assert all(v["query"] is None for v in _both(layout_only).render_plan.body["visuals"])
    combined = replace(root, children=(*root.children, *source_ast.root.children))
    result = _both(replace(source_ast, root=combined))
    chart, mismatch, unsupported = result.render_plan.body["visuals"][:3]
    assert chart["name"] == "page::chart" and chart["geometry"]["x"] == 37
    assert mismatch["query"] is None and unsupported["query"] is None
    executed = chart["query"]
    assert executed["from_datasource"] == "Sales"
    key_expr, avg, total, count = [item["expression"] for item in executed["select"]]
    assert executed["group_by"] == [key_expr]
    assert (key_expr["entity"], key_expr["name"]) == ("Sales", "CustomerKey")
    assert (avg["kind"], avg["name"]) == ("agg", "avg")
    assert (avg["children"][0]["entity"], avg["children"][0]["name"]) == ("Sales", "Amount")
    assert (total["kind"], total["name"]) == ("measure_ref", "TotalAmount")
    assert (count["kind"], count["name"]) == ("agg", "count")
    assert chart["data_roles"]["y_axis_3"] == "field:" + executed["select"][3]["alias"]
    assert executed["filters"] == [{"op": "not_in", "expression": key_expr, "values": [17]}]
    assert result.presentation_ir.pages[0].visuals[0].bindings[1].aggregation == "avg"
    data = Dataset.from_records(
        "Sales",
        [
            {"CustomerKey": 17, "Amount": 100},
            {"CustomerKey": 19, "Amount": 3},
            {"CustomerKey": 19, "Amount": 7},
        ],
    )
    plan = RenderPlan.from_dict(result.render_plan.body).visuals[0].query
    assert plan is not None
    assert QueryExecutor(result.semantic_model).execute(plan, data).rows == (
        {"Sales.CustomerKey": 19, "Sales.Amount": 5, "TotalAmount": 10, "Sales.Amount__count": 2},
    )


def test_pbix_drill_and_order_by_use_executable_projections(tmp_path: Path) -> None:
    region = _column("Customer", "Region")
    key = _column("Customer", "CustomerKey")
    total = _measure("Sales", "TotalAmount")
    query = {
        "Select": [{"Name": "a", **key}, {"Name": "b", **total}, {"Name": "c", **region}],
        "OrderBy": [{"Direction": 2, "Expression": total}, {"Direction": 1, "Expression": region}],
    }
    single = {
        "visualType": "barChart",
        "projections": {
            "Category": [{"queryRef": "c", "active": True}, {"queryRef": "a"}],
            "Y": [{"queryRef": "b"}],
        },
        "prototypeQuery": {"Select": list(reversed(query["Select"]))},
    }
    visuals = []
    for name, indexes in (("command", [1, 2]), ("fallback", None), ("bad", [2, 9])):
        visual: dict[str, Any] = {"config": {"name": name, "singleVisual": single}}
        if indexes is not None:
            binding = {"Primary": {"Groupings": [{"Projections": indexes}]}}
            command = {"Query": query, "Binding": binding}
            visual["query"] = {"Commands": [{"SemanticQueryDataShapeCommand": command}]}
        visuals.append(visual)
    layout = {"sections": [{"name": "page", "visualContainers": visuals}]}
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    root = SourceNode.from_dict(raw)
    ast = _project(tmp_path)
    combined = replace(root, children=(*root.children, *ast.root.children))
    result = _both(replace(ast, root=combined))
    command_chart, fallback, bad = result.render_plan.body["visuals"][:3]
    for chart in (command_chart, fallback):
        assert chart["data_roles"] == {"y_axis": "field:Region", "x_axis": "measure:TotalAmount"}
        assert [e["name"] for e in chart["query"]["group_by"]] == ["Region"]
    assert [
        (k["expression"]["name"], k["direction"]) for k in command_chart["query"]["sort_by"]
    ] == [
        ("TotalAmount", "desc"),
        ("Region", "asc"),
    ]
    assert bad["query"] is None


def test_pbix_order_by_honors_hidden_sort_by_columns(tmp_path: Path) -> None:
    region = _column("Customer", "Region")
    key = _column("Customer", "CustomerKey")
    total = _measure("Sales", "TotalAmount")
    sources = [
        ("chart", [region, total], {"Category": ["r"], "Y": ["t"]}, region),
        ("table", [region], {"Values": ["r"]}, region),
        ("unsorted", [region, total], {"Category": ["r"], "Y": ["t"]}, key),
    ]
    visuals = []
    for name, fields, projections, order in sources:
        query = {
            "Select": [{"Name": ref, **field} for ref, field in zip("rt", fields)],
            "OrderBy": [{"Direction": 1, "Expression": order}],
        }
        single = {
            "visualType": "barChart" if name != "table" else "tableEx",
            "projections": {
                role: [{"queryRef": ref} for ref in refs] for role, refs in projections.items()
            },
            "prototypeQuery": query,
        }
        visuals.append({"config": {"name": name, "singleVisual": single}})
    layout = {"sections": [{"name": "page", "visualContainers": visuals}]}
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    root = SourceNode.from_dict(raw)
    ast = _project(tmp_path)
    tmdl = tmp_path / "Sales" / "Sales.SemanticModel" / "definition" / "tables" / "Customer.tmdl"
    tmdl.write_text(
        tmdl.read_text(encoding="utf-8") + "\t\tsortByColumn: CustomerKey\n", encoding="utf-8"
    )
    ast = import_powerbi(tmp_path / "Sales")
    combined = replace(root, children=(*root.children, *ast.root.children))
    result = _both(replace(ast, root=combined))
    chart, table, unsorted = result.render_plan.body["visuals"][:3]
    presentation = {v.visual_id: v for v in result.presentation_ir.pages[0].visuals}
    assert presentation["page::chart"].properties["sort_by_columns"] == {
        "page::chart::y_axis_0": "Customer.CustomerKey"
    }
    assert chart["data_roles"] == {"y_axis": "field:Region", "x_axis": "measure:TotalAmount"}
    selected = {item["alias"]: item["expression"] for item in chart["query"]["select"]}
    assert (selected["__sort_0"]["kind"], selected["__sort_0"]["name"]) == (
        "field_ref",
        "CustomerKey",
    )
    assert [k["expression"] for k in chart["query"]["sort_by"]] == [selected["__sort_0"]]
    assert [e["name"] for e in chart["query"]["group_by"]] == ["Region", "CustomerKey"]
    plain = {item["alias"]: item["expression"] for item in table["query"]["select"]}
    assert [e["name"] for e in table["query"]["group_by"]] == ["Region", "CustomerKey"]
    assert table["query"]["offset"] == 0 and plain["__sort_0"]["kind"] == "field_ref"
    assert [k["expression"] for k in table["query"]["sort_by"]] == [plain["__sort_0"]]
    assert unsorted["query"] is None
    assert "sort_by_columns" not in presentation["page::unsorted"].properties


def test_pbix_data_reduction_is_explicit_and_never_silent(tmp_path: Path) -> None:
    region = _column("Customer", "Region")
    total = _measure("Sales", "TotalAmount")
    query = {
        "Select": [{"Name": "r", **region}, {"Name": "t", **total}],
        "OrderBy": [{"Direction": 2, "Expression": total}],
    }
    cases = {
        "window": ("tableEx", {"Window": {"Count": 2}}, query, False),
        "default": ("treemap", None, query, False),
        "geographic": ("filledMap", None, query, False),
        "sample": ("columnChart", {"Sample": {}}, query, False),
        "series": ("columnChart", {"Top": {}}, query, True),
        "unsorted": ("barChart", None, {"Select": query["Select"]}, False),
        "ai": ("keyDriversVisual", None, query, False),
    }
    visuals = []
    for name, (visual_type, reduction, native, secondary) in cases.items():
        binding: dict[str, Any] = {"Primary": {"Groupings": [{"Projections": [0, 1]}]}}
        if reduction is not None:
            binding["DataReduction"] = {"DataVolume": 4, "Primary": reduction}
        if secondary:
            binding["Secondary"] = {"Groupings": [{"Projections": []}]}
        command = {"SemanticQueryDataShapeCommand": {"Query": native, "Binding": binding}}
        single = {
            "visualType": visual_type,
            "projections": {"Category": [{"queryRef": "r"}], "Y": [{"queryRef": "t"}]},
        }
        visuals.append(
            {
                "config": {"name": name, "singleVisual": single},
                "query": {"Commands": [command]},
            }
        )
    key = _column("Customer", "CustomerKey")
    nested = {**query, "Select": [*query["Select"], {"Name": "k", **key}]}
    reduction = {"DataReduction": {"Primary": {"Window": {"Count": 500}}}}
    binding = {"Primary": {"Groupings": [{"Projections": [0, 1, 2]}]}, **reduction}
    matrix = {
        "visualType": "pivotTable",
        "projections": {
            "Rows": [{"queryRef": "r"}, {"queryRef": "k"}],
            "Values": [{"queryRef": "t"}],
        },
    }
    command = {"SemanticQueryDataShapeCommand": {"Query": nested, "Binding": binding}}
    visuals.append(
        {"config": {"name": "matrix", "singleVisual": matrix}, "query": {"Commands": [command]}}
    )
    visuals.append({"config": {"name": "qna", "singleVisual": {"visualType": "qnaVisual"}}})
    layout = {"sections": [{"name": "page", "visualContainers": visuals}]}
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    root = SourceNode.from_dict(raw)
    ast = _project(tmp_path)
    result = _both(replace(ast, root=replace(root, children=(*root.children, *ast.root.children))))
    plans = {v["name"].split("::")[1]: v for v in result.render_plan.body["visuals"]}
    props = {
        v.visual_id.split("::")[1]: v.properties for v in result.presentation_ir.pages[0].visuals
    }
    assert props["window"]["data_reduction"] == {
        "algorithm": "window",
        "count": 2,
        "source": "saved",
        "applied": True,
        "paged": True,
    }
    assert plans["window"]["query"]["limit"] == 2
    assert props["default"]["data_reduction"] == {
        "algorithm": "top",
        "count": 500,
        "source": "documented_default",
        "applied": True,
        "paged": False,
    }
    assert plans["default"]["query"]["limit"] == 500
    assert plans["geographic"]["kind"] == "map"
    geo = next(
        v for v in result.presentation_ir.pages[0].visuals if v.visual_id == "page::geographic"
    )
    assert geo.intent.value == "map"
    assert plans["geographic"]["query"]["limit"] == 500
    reasons = {
        "sample": "data reduction algorithm has no exact query translation",
        "series": "data reduction over several grouping axes has no exact query translation",
        "unsorted": "data reduction without a source sort has no deterministic query translation",
        "matrix": "data reduction over a grouping hierarchy has no exact query translation",
    }
    for name, reason in reasons.items():
        assert props[name]["data_reduction"]["applied"] is False
        assert props[name]["data_reduction"]["reason"] == reason
        assert "query_limit" not in props[name] and plans[name]["query"]["limit"] is None
    assert plans["ai"]["query"] is None
    assert props["ai"]["query_unavailable_reason"] == (
        "Power BI AI visual has no reproducible query translation"
    )
    assert "data_reduction" not in props["ai"]
    assert props["qna"]["query_unavailable_reason"] == props["ai"]["query_unavailable_reason"]


def _filter(
    name: str,
    condition: dict[str, Any],
    field: str = "Region",
    target: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "name": name.replace(" ", "_"),
        "displayName": name,
        "field": target or _column("Customer", field),
        "type": "Advanced",
        "filter": {
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
            "Where": [{"Condition": condition}],
        },
    }


def _literal(value: Any) -> dict[str, Any]:
    return {"Literal": {"Value": value}}


def _source(name: str = "f") -> dict[str, Any]:
    return {"Column": {"Expression": {"SourceRef": {"Source": name}}, "Property": "Region"}}


def _page_filters(*filters: dict[str, Any]) -> dict[str, Any]:
    return {"filters": [], "filterConfig": {"filters": list(filters)}}


def _comparison(kind: Any, value: Any, left: Any = None) -> dict[str, Any]:
    return {
        "Comparison": {
            "ComparisonKind": kind,
            "Left": left or _source(),
            "Right": _literal(value),
        }
    }


def test_python_mode_is_the_default_and_never_starts_the_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    ast = _project(tmp_path, visuals={BAR: _single()})
    result = compile_powerbi_render_plan(ast)
    visual = next(v for v in result.render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["query"]["from_datasource"] == "Customer"


@pytest.mark.parametrize("mode", ["", "PYTHON", "native", "rust ", "off"])
def test_invalid_mode_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    with pytest.raises(bridge.RustPowerBICompilerError, match="python, shadow or rust"):
        compile_powerbi_render_plan(ast)


def test_rust_mode_runs_the_worker_and_matches_the_oracle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _project(
        tmp_path,
        page=_page_filters(_pbir_in_filter("Region selection", "Region", "West", "East")),
        visuals={BAR: _chart(sort={"sort": [_ref(_column("Customer", "Region"), "Descending")]})},
        report={"filterConfig": {"filters": [_pbir_in_filter("Global", "Region", "N")]}},
    )
    expected = _both(ast)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setattr(
        PowerBIRenderPlanCompiler,
        "_python_compile",
        lambda *args, **kwargs: pytest.fail("the Python body must not run in rust mode"),
    )
    actual = compile_powerbi_render_plan(ast)
    assert actual.semantic_model is not None
    assert bridge._equivalent(actual, expected)
    assert actual.interaction_ir.global_filters[0].values == ("N",)
    assert actual.render_plan.body["metadata"]["raw_filters_preserved"][0]["raw"] is not None


def test_unapplied_filter_cards_are_inert_and_targets_keep_their_table(tmp_path: Path) -> None:
    key = _column("Sales", "CustomerKey")
    aliased = {"Column": {"Expression": {"SourceRef": {"Source": "s"}}, "Property": "CustomerKey"}}
    applied = {
        "name": "applied",
        "field": key,
        "type": "Categorical",
        "filter": {
            "Version": 2,
            "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
            "Where": [
                {"Condition": {"In": {"Expressions": [aliased], "Values": [[_literal("17L")]]}}}
            ],
        },
    }
    unapplied = {"name": "card", "field": _column("Customer", "Region"), "type": "Categorical"}
    state = {
        "Category": {"projections": [{"field": key}]},
        "Y": {"projections": [{"field": _measure("Sales", "TotalAmount")}]},
    }
    visuals = {BAR: _chart(state=state)}
    ast = _project(tmp_path / "a", page=_page_filters(applied, unapplied), visuals=visuals)
    visual = next(v for v in _both(ast).render_plan.body["visuals"] if v["name"].endswith(BAR))
    [predicate] = visual["query"]["filters"]
    assert (predicate["op"], predicate["values"]) == ("in", [17])
    assert (predicate["expression"]["entity"], predicate["expression"]["name"]) == (
        "Sales",
        "CustomerKey",
    )
    empty = {**unapplied, "filter": {}}
    ast = _project(tmp_path / "b", page=_page_filters(applied, empty), visuals=visuals)
    visual = next(v for v in _both(ast).render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["query"] is None


def test_rust_mode_fails_closed_without_falling_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    with pytest.raises(bridge.RustPowerBICompilerError, match="absolute regular executable"):
        compile_powerbi_render_plan(ast)


def test_shadow_mode_returns_the_oracle_and_logs_only_the_status(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    _, _, _, expected = _oracle(ast)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    result = compile_powerbi_render_plan(ast)
    assert bridge._equivalent(result, expected)
    assert [record.getMessage() for record in caplog.records] == [
        "rust_powerbi_compiler status=match"
    ]


def test_shadow_mode_reports_rejection_and_keeps_the_oracle_result(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    caplog.set_level(logging.INFO, logger=LOGGER)
    result = compile_powerbi_render_plan(ast)
    assert result.render_plan.body["visuals"]
    assert [record.getMessage() for record in caplog.records] == [
        "rust_powerbi_compiler status=rejected"
    ]
    assert str(tmp_path) not in caplog.text


def test_shadow_mode_reports_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    real = bridge.compile_native

    def tampered(*args: Any):
        result = real(*args)
        return type(result)(
            semantic_model=result.semantic_model,
            presentation_ir=result.presentation_ir,
            interaction_ir=result.interaction_ir,
            render_plan=result.render_plan,
            notes=(*result.notes, "extra"),
        )

    monkeypatch.setattr(bridge, "compile_native", tampered)
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    compile_powerbi_render_plan(ast)
    assert [record.getMessage() for record in caplog.records] == [
        "rust_powerbi_compiler status=mismatch"
    ]


def test_shadow_mode_reraises_the_python_error_without_running_the_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})

    def boom(*args: Any, **kwargs: Any):
        raise KeyError("oracle")

    monkeypatch.setattr(PowerBIRenderPlanCompiler, "_python_compile", boom)
    monkeypatch.setattr(bridge, "compile_native", lambda *a: pytest.fail("worker must not run"))
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    caplog.set_level(logging.INFO, logger=LOGGER)
    with pytest.raises(KeyError, match="oracle"):
        compile_powerbi_render_plan(ast)
    assert [record.getMessage() for record in caplog.records] == [
        "rust_powerbi_compiler status=python_error"
    ]


CASES: dict[str, dict[str, Any]] = {
    "unicode_names": {
        "page": {
            "displayName": "Página ÁÉ",
            **_page_filters(
                _pbir_in_filter("Selección ñ", "Region", "Año", "İstanbul"),
            ),
        },
        "visuals": {BAR: _chart(), SLICER: {"visual": {"visualType": "slicer"}}},
    },
    "numeric_and_quoted_literals": {
        "page": _page_filters(
            _filter("gt long", _comparison(1, "1_000L")),
            _filter("lt double", _comparison(3, "1.5D")),
            _filter("eq quoted", _comparison(0, "'it''s'")),
            _filter("eq spaced", _comparison(0, "12 L")),
            _filter("eq money", _comparison(0, "2M")),
            _filter("eq token", _comparison(0, "plain")),
            _filter("eq bad", _comparison(0, "12XL")),
        ),
        "visuals": {BAR: _chart()},
    },
    "comparison_kinds": {
        "page": _page_filters(
            _filter("float kind", _comparison(1.0, "5L")),
            _filter("trunc kind", _comparison(3.9, "5L")),
            _filter("bool kind", _comparison(True, "5L")),
            _filter("text kind", _comparison("1", "5L")),
            _filter("inclusive", _comparison(2, "5L")),
            _filter("null right", _comparison(0, "null")),
            _filter("bad kind", _comparison("x", "5L")),
        ),
        "visuals": {BAR: _chart()},
    },
    "negations_and_text_predicates": {
        "page": _page_filters(
            _filter("not in", {"Not": {"Expression": {"In": {"Values": [[_literal("'a'")]]}}}}),
            _filter("not eq", {"Not": {"Expression": _comparison(0, "'a'")}}),
            _filter("not gt", {"Not": {"Expression": _comparison(1, "'a'")}}),
            _filter("contains", {"Contains": {"Right": _literal("'abc'")}}),
            _filter(
                "not starts", {"Not": {"Expression": {"StartsWith": {"Right": _literal("'a'")}}}}
            ),
            _filter(
                "between",
                {"Between": {"LowerBound": _literal("1L"), "UpperBound": _literal("9L")}},
            ),
            _filter(
                "not between",
                {
                    "Not": {
                        "Expression": {
                            "Between": {"LowerBound": _literal("1L"), "UpperBound": _literal("9L")}
                        }
                    }
                },
            ),
        ),
        "visuals": {BAR: _chart()},
    },
    "query_filters": {
        "page": _page_filters(
            _filter("in", {"In": {"Values": [[_literal("'West'")], [_literal("'East'")]]}}),
            _filter("starts", {"StartsWith": {"Right": _literal("'W'")}}),
            _filter(
                "between",
                {"Between": {"LowerBound": _literal("'A'"), "UpperBound": _literal("'Z'")}},
            ),
        ),
        "report": {
            "filterConfig": {
                "filters": [
                    _filter("global eq", _comparison(0, "'West'")),
                ]
            }
        },
        "visuals": {
            BAR: _single(sort={"sort": [_ref(_column("Customer", "Region"), "Descending")]}),
            OTHER: _single("tableEx"),
            SLICER: _chart(
                "card", state={"Y": {"projections": [{"field": _measure("Sales", "TotalAmount")}]}}
            ),
            "00000000-0000-0000-0000-000000000013": {
                **_single("slicer"),
                "filterConfig": {"filters": [_pbir_in_filter("Pick", "Region", "West")]},
            },
        },
    },
    "measure_filter": {
        "report": {
            "filterConfig": {
                "filters": [
                    _filter(
                        "global measure",
                        _comparison(1, "100D", _source()),
                        target=_measure("Sales", "TotalAmount"),
                    ),
                ]
            }
        },
        "visuals": {
            BAR: _chart(
                "card", state={"Y": {"projections": [{"field": _measure("Sales", "TotalAmount")}]}}
            ),
            OTHER: _single("tableEx"),
        },
    },
    "case_insensitive_keys": {
        "page": _page_filters(
            _filter("lower keys", {"in": {"values": [[{"literal": {"value": "'x'"}}]]}}),
            _filter("upper keys", {"IN": {"VALUES": [[{"LITERAL": {"VALUE": "'y'"}}]]}}),
        ),
        "visuals": {BAR: _chart()},
    },
    "legacy_filters": {
        "page": {
            "filters": [
                {
                    "name": "legacy gt",
                    "filterType": "Advanced",
                    "operator": "GT",
                    "field": _column("Customer", "Region"),
                    "where": [
                        {"condition": {"in": {"values": [{"expr": {"literal": {"value": "5L"}}}]}}}
                    ],
                },
                {
                    "name": "legacy topn",
                    "filterType": "TopN",
                    "field": _column("Customer", "Region"),
                    "where": [{"condition": {"in": {"values": ["'a'"]}}}],
                },
                {"name": "legacy empty", "field": _column("Customer", "Region")},
                {"name": "legacy unknown op", "filterType": "advanced", "operator": "zz"},
                {
                    "displayName": 7,
                    "from": "Customer.Region",
                    "where": [{"condition": {"in": {"values": ["'q'"]}}}],
                },
            ]
        },
        "visuals": {BAR: _chart()},
    },
    "filter_targets": {
        "page": {
            "filters": [
                {
                    "name": "from list",
                    "from": [{"name": "Region"}],
                    "where": [{"condition": {"in": {"values": ["'a'"]}}}],
                },
                {"name": "from expr", "from": [{"expr": {"source": {"ref": "Customer"}}}]},
                {"name": "from column", "from": [{"expr": {"column": " Region "}}]},
                {"name": "from text", "from": "Sum(Customer.Region)"},
                {"name": "from bracket", "from": "Customer[Region]"},
                {"name": "nothing"},
            ]
        },
        "visuals": {BAR: _chart()},
    },
    "visual_and_slicer_filters": {
        "visuals": {
            SLICER: {
                "visual": {
                    "visualType": "slicer",
                    "query": {
                        "queryState": {
                            "Values": {"projections": [{"field": _column("Customer", "Region")}]}
                        }
                    },
                },
                "filterConfig": {"filters": [_pbir_in_filter("Selection", "Region", "West")]},
            },
            BAR: {
                **_chart(),
                "filterConfig": {"filters": [_pbir_in_filter("Own", "Region", "East")]},
            },
            OTHER: _chart("tableEx"),
        },
    },
    "interaction_matrix": {
        "page": {
            "visualInteractions": [
                {"source": SLICER, "target": BAR, "type": "DataFilter"},
                {"source": SLICER, "target": OTHER, "type": "NOFILTER"},
                {"source": BAR, "target": OTHER, "type": "highlightFilter"},
                {"source": BAR, "target": OTHER, "type": "Default"},
                {"source": BAR, "target": OTHER, "type": "Weird"},
                {"source": "ghost", "target": OTHER, "type": "DataFilter"},
                {"source": BAR, "type": "DataFilter"},
                "not an object",
                {"source": 7, "target": 8, "type": 0},
            ]
        },
        "visuals": {
            SLICER: {"visual": {"visualType": "slicer"}},
            BAR: _chart(),
            OTHER: _chart("lineChart"),
        },
    },
    "default_slicer_cross_filtering": {
        "visuals": {
            SLICER: {
                "visual": {
                    "visualType": "slicer",
                    "query": {
                        "queryState": {
                            "Values": {"projections": [{"field": _column("Customer", "Region")}]}
                        }
                    },
                }
            },
            BAR: _chart(),
            OTHER: _chart("pieChart"),
        },
    },
    "sort_variants": {
        "visuals": {
            BAR: _chart(
                sort={
                    "sort": [
                        _ref(_measure("Sales", "TotalAmount"), "Descending"),
                        _ref(_column("Customer", "Region")),
                    ]
                }
            ),
            OTHER: _chart(
                "columnChart", sort={"sort": [_ref(_column("Customer", "Region"), "Sideways")]}
            ),
            SLICER: _chart(
                "lineChart",
                sort={
                    "sort": [
                        _ref(_column("Customer", "Region")),
                        _ref(_column("Customer", "Region"), "Descending"),
                    ]
                },
            ),
            "00000000-0000-0000-0000-000000000013": _chart("areaChart", sort={"sort": []}),
            "00000000-0000-0000-0000-000000000014": _chart("pieChart", sort="bad"),
            "00000000-0000-0000-0000-000000000015": _chart(
                "donutChart", sort={"sort": [_ref(_column("Customer", "CustomerKey"))]}
            ),
        },
    },
    "geometry_variants": {
        "visuals": {
            BAR: _chart(
                position={"x": "10", "y": "1_0.5", "width": True, "height": "  20e1 ", "z": "3.9"}
            ),
            OTHER: {
                **_chart("kpi"),
                "position": {"x": [1], "y": {}, "width": None, "height": 5, "tabOrder": -4},
            },
            SLICER: {
                **_chart("card"),
                "visual_container": {"position": {"width": 12.5, "zIndex": 7}},
            },
        },
    },
    "unknown_visual_kinds": {
        "visuals": {
            BAR: _chart("funnelChart"),
            OTHER: _chart(" card "),
            SLICER: {"visual": {"visualType": ""}},
            "00000000-0000-0000-0000-000000000013": _chart("treemap"),
            "00000000-0000-0000-0000-000000000014": _chart("map"),
        },
    },
    "projection_roles": {
        "visuals": {
            BAR: _chart(
                state={
                    "Category": {"projections": [{"field": _column("Customer", "Region")}]},
                    "Y": {"projections": [{"field": _measure("Sales", "TotalAmount")}]},
                    "Series": {"projections": [{"field": _column("Customer", "Region")}]},
                    "Odd Role": {"projections": [{"field": _measure("Sales", "TotalAmount")}]},
                }
            ),
            OTHER: _chart(
                "tableEx",
                state={
                    "Values": {
                        "projections": [
                            {"field": _column("Customer", "Region")},
                            {"field": _measure("Sales", "TotalAmount")},
                        ]
                    }
                },
            ),
        },
    },
    "pbir_aggregations": {
        "visuals": {
            BAR: _chart(
                state={
                    "Category": {"projections": [{"field": _column("Sales", "CustomerKey")}]},
                    "Y": {
                        "projections": [
                            {"field": _aggregation("Sales", "Amount", 1), "queryRef": "x"},
                            {
                                "field": _aggregation("Sales", "CustomerKey", 5),
                                "nativeQueryRef": "y",
                            },
                        ]
                    },
                },
                sort={"sort": [_ref(_aggregation("Sales", "Amount", 1), "Descending")]},
            ),
            OTHER: _chart(
                "tableEx",
                state={
                    "Values": {
                        "projections": [
                            {"field": _column("Sales", "CustomerKey")},
                            {"field": _aggregation("Sales", "CustomerKey", 5)},
                            {"field": _aggregation("Sales", "CustomerKey", 2)},
                            {"field": _aggregation("Sales", "OrderDate", 4)},
                        ]
                    }
                },
                sort={"sort": [_ref(_column("Sales", "CustomerKey"))]},
            ),
        },
    },
    "empty_projection_containers": {
        "visuals": {BAR: _chart(state={"Category": {"projections": []}}), OTHER: _chart(state={})},
    },
    "legacy_config_projections": {
        "visuals": {
            BAR: {
                "config": json.dumps(
                    {
                        "singleVisual": {
                            "projections": {
                                "Y": [{"queryRef": "Sum(Sales.TotalAmount)"}],
                                "Category": [
                                    {"queryRef": "Customer.Region"},
                                    {"ref": "Customer.Missing"},
                                    {"queryRef": 0, "ref": "Customer.Region"},
                                    "x",
                                ],
                                "Mystery": [{"queryRef": "Customer.Region"}],
                                "Bad": 3,
                            }
                        }
                    }
                ),
                "visual": {"visualType": "clusteredBarChart"},
            },
            OTHER: {
                "config": '{"singleVisual": {"projections": {"Y": [{"queryRef": "Sales.TotalAmount"}], "Y": [{"queryRef": "Customer.Region"}]}}}',
                "visual": {"visualType": "columnChart"},
            },
            SLICER: {"config": "not json", "visual": {"visualType": "card"}},
        },
    },
}


@pytest.mark.parametrize("name", sorted(CASES))
def test_native_compilation_matches_the_python_oracle(tmp_path: Path, name: str) -> None:
    ast = _project(tmp_path, **copy.deepcopy(CASES[name]))
    expected = _both(ast)
    assert not isinstance(expected, Exception)


def test_hierarchy_level_binds_the_declared_column_in_both_compilers(tmp_path: Path) -> None:
    root = _build_pbip_project(tmp_path)
    with (root / "Sales.SemanticModel/definition/tables/Customer.tmdl").open(
        "a", encoding="utf-8"
    ) as stream:
        stream.write("\thierarchy Geography\n\t\tlevel Area\n\t\t\tcolumn: Region\n")
    page_dir, _ = _pbip_page(root)
    source = {"Expression": {"SourceRef": {"Entity": "Customer"}}, "Hierarchy": "Geography"}
    level = {"HierarchyLevel": {"Expression": {"Hierarchy": source}, "Level": "Area"}}
    target = page_dir / "visuals" / BAR
    target.mkdir(parents=True, exist_ok=True)
    payload = _chart(
        state={
            "Category": {"projections": [{"field": level, "queryRef": "Customer.Geography.Area"}]},
            "Y": {"projections": [{"field": _column("Customer", "CustomerKey")}]},
        },
        sort={"sort": [_ref(level, "Descending")]},
    )
    (target / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    expected = _both(import_powerbi(root))
    assert not isinstance(expected, Exception)
    visual = next(v for v in expected.render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["data_roles"]["y_axis"] == "field:Region"
    assert visual["query"]["sort_by"][0]["direction"] == "desc"


@pytest.mark.parametrize("level", ["Quarter", "Month"])
def test_auto_date_level_compiles_identically_in_both_compilers(tmp_path: Path, level: str) -> None:
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level(level))
    expected = _both(import_powerbi(source))
    assert not isinstance(expected, Exception)
    query = expected.render_plan.body["visuals"][0]["query"]
    assert (query is None) is (level == "Month")


@pytest.mark.parametrize(
    "visual_type", ["lineClusteredColumnComboChart", "lineStackedColumnComboChart"]
)
def test_combo_line_values_bind_as_comparison_metric(tmp_path: Path, visual_type: str) -> None:
    payload = _chart(
        visual_type,
        state={
            "Category": {"projections": [{"field": _column("Customer", "Region")}]},
            "Y": {
                "projections": [
                    {"field": _measure("Sales", "TotalAmount")},
                    {"field": _aggregation("Customer", "CustomerKey", 2)},
                ]
            },
            "Y2": {"projections": [{"field": _aggregation("Sales", "Amount", 1)}]},
        },
    )
    expected = _both(_project(tmp_path, visuals={BAR: payload}))
    assert not isinstance(expected, Exception)
    visual = next(v for v in expected.render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["kind"] == "combo"
    assert visual["data_roles"] == {
        "x_axis": "field:Region",
        "y_axis": "measure:TotalAmount",
        "y_axis_2": "field:Customer.CustomerKey",
        "comparison_metric": "field:Sales.Amount",
    }
    assert len(visual["query"]["select"]) == 4
    presentation = expected.presentation_ir.pages[0].visuals
    bindings = next(v for v in presentation if v.visual_id.endswith(BAR)).bindings
    line = [b for b in bindings if b.role.value == "comparison_metric"]
    assert [(b.field_name, b.aggregation) for b in line] == [("Sales.Amount", "avg")]
    assert [b.field_name for b in bindings if b.role.value == "y_axis"] == [
        "TotalAmount",
        "Customer.CustomerKey",
    ]


def test_pbix_combo_line_values_bind_as_comparison_metric(tmp_path: Path) -> None:
    source = {"SourceRef": {"Source": "s"}}
    key = {"Column": {"Expression": source, "Property": "CustomerKey"}}
    total = {"Measure": {"Expression": source, "Property": "TotalAmount"}}
    amount = {"Column": {"Expression": source, "Property": "Amount"}}
    query = {
        "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
        "Select": [
            {"Name": "c", **key},
            {"Name": "y", **total},
            {"Name": "l", "Aggregation": {"Expression": amount, "Function": 1}},
        ],
    }
    single = {
        "visualType": "lineStackedColumnComboChart",
        "projections": {
            "Category": [{"queryRef": "c"}],
            "Y": [{"queryRef": "y"}],
            "Y2": [{"queryRef": "l"}],
        },
        "prototypeQuery": query,
    }
    visual = {"config": {"name": "combo", "singleVisual": single}}
    layout = {"sections": [{"name": "page", "visualContainers": [visual]}]}
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    root = SourceNode.from_dict(raw)
    ast = _project(tmp_path)
    result = _both(replace(ast, root=replace(root, children=(*root.children, *ast.root.children))))
    combo = result.render_plan.body["visuals"][0]
    assert combo["kind"] == "combo"
    assert combo["data_roles"] == {
        "x_axis": "field:Sales.CustomerKey",
        "y_axis": "measure:TotalAmount",
        "comparison_metric": "field:Sales.Amount",
    }
    data = Dataset.from_records(
        "Sales",
        [
            {"CustomerKey": 1, "Amount": 4},
            {"CustomerKey": 1, "Amount": 8},
            {"CustomerKey": 2, "Amount": 3},
        ],
    )
    plan = RenderPlan.from_dict(result.render_plan.body).visuals[0].query
    assert plan is not None
    rows = QueryExecutor(result.semantic_model).execute(plan, data).rows
    assert sorted(tuple(row.values()) for row in rows) == [(1, 12, 6), (2, 3, 3)]


@pytest.mark.parametrize(
    ("visual_type", "kind"),
    [("funnel", "funnel"), ("ribbonChart", "ribbon"), ("stackedAreaChart", "stacked_area")],
)
def test_native_visual_types_keep_their_neutral_kind(
    tmp_path: Path, visual_type: str, kind: str
) -> None:
    expected = _both(_project(tmp_path, visuals={BAR: _chart(visual_type)}))
    assert not isinstance(expected, Exception)
    visual = next(v for v in expected.render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["kind"] == kind
    assert visual["data_roles"] == {"x_axis": "field:Region", "y_axis": "measure:TotalAmount"}
    assert visual["query"] is not None
    presentation = expected.presentation_ir.pages[0].visuals
    assert next(v for v in presentation if v.visual_id.endswith(BAR)).intent.value == kind
    assert not any("no direct neutral kind" in note for note in expected.notes)


@pytest.mark.parametrize(
    ("visual_type", "role", "measures", "kind", "expected"),
    [
        ("clusteredBarChart", "Y", ["TotalAmount"], "bar", "#,##0.00"),
        ("clusteredColumnChart", "Y", ["ComplexMeasure"], "column", "$#,##0.00"),
        ("tableEx", "Values", ["TotalAmount"], "table", "#,##0.00"),
        ("clusteredBarChart", "Y", ["TotalAmount", "ComplexMeasure"], "bar", None),
        ("tableEx", "Values", ["TotalAmount", "ComplexMeasure"], "table", None),
    ],
)
@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_migrated_charts_emit_the_shared_measure_format(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    mode: str,
    visual_type: str,
    role: str,
    measures: list[str],
    kind: str,
    expected: str | None,
) -> None:
    state = {
        "Category": {"projections": [{"field": _column("Customer", "Region")}]},
        role: {"projections": [{"field": _measure("Sales", name)} for name in measures]},
    }
    ast = _project(tmp_path, visuals={BAR: _chart(visual_type, state=state)})
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    caplog.set_level(logging.INFO, logger=LOGGER)
    result = compile_powerbi_render_plan(ast)
    visual = next(v for v in result.render_plan.body["visuals"] if v["name"].endswith(BAR))
    assert visual["kind"] == kind
    assert visual.get("format_string") == expected
    if mode == "shadow":
        assert [record.getMessage() for record in caplog.records] == [
            "rust_powerbi_compiler status=match"
        ]


REGION = _column("Customer", "Region")
LEGACY_PAYLOADS: dict[str, dict[str, Any]] = {
    "advanced_gt": {
        "name": "a",
        "filterType": "Advanced",
        "operator": "GT",
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'m'", {"x": 1}]}}}],
    },
    "advanced_eq_two_values": {
        "name": "a",
        "filterType": "advanced",
        "operator": "eq",
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'a'", "'b'", {"x": 1}]}}}],
    },
    "top_n": {
        "name": "a",
        "filterType": "TopN",
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'a'", {"x": 1}]}}}],
    },
    "advanced_unknown_operator": {
        "name": "a",
        "filterType": "advanced",
        "operator": "zz",
        "field": REGION,
    },
    "integer_filter_type": {
        "name": "a",
        "filterType": 3,
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'a'", {"x": 1}]}}}],
    },
    "boolean_name": {
        "displayName": True,
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'a'", {"x": 1}]}}}],
    },
    "falsy_display_name": {
        "displayName": {},
        "name": "fallback",
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'a'", {"x": 1}]}}}],
    },
    "empty_values": {"name": "a", "field": REGION, "where": []},
    "no_name_at_all": {
        "field": REGION,
        "where": [{"condition": {"in": {"values": ["'z'", {"x": 1}]}}}],
    },
    "not_a_clause": {
        "name": "a",
        "field": REGION,
        "where": ["x", {"condition": 4}, {"condition": {"in": 3}}],
    },
    "unicode_filter_type": {
        "name": "a",
        "filterType": "ADVANCED",
        "operator": "ǦT",
        "field": REGION,
    },
}


@pytest.mark.parametrize("name", sorted(LEGACY_PAYLOADS))
def test_legacy_filter_payloads_match_the_python_oracle(tmp_path: Path, name: str) -> None:
    ast = _project(
        tmp_path,
        page=_page_filters(_pbir_in_filter("seed", "Region", "x")),
        visuals={BAR: _single()},
    )
    for node in bridge._walk_nodes(ast.root):
        if node.kind.value == "filter" and isinstance(node.raw_payload, dict):
            node.raw_payload.clear()
            node.raw_payload.update(copy.deepcopy(LEGACY_PAYLOADS[name]))
    expected = _both(ast)
    assert not isinstance(expected, Exception)


def test_missing_projections_key_reproduces_the_oracle_keyerror(tmp_path: Path) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    for node in bridge._walk_nodes(ast.root):
        if node.kind.value == "visual" and isinstance(node.raw_payload, dict):
            state = node.raw_payload.get("visual", {}).get("query", {}).get("queryState")
            if state:
                del state["Category"]["projections"]
    expected = _both(ast)
    assert isinstance(expected, KeyError)


def test_non_scalar_literal_preserves_raw_filter_with_parity(tmp_path: Path) -> None:
    ast = _project(
        tmp_path,
        page=_page_filters(
            _filter("dict value", {"In": {"Values": [[{"Literal": {"Value": {"a": 1}}}]]}})
        ),
        visuals={BAR: _chart()},
    )
    expected = _both(ast)
    assert not isinstance(expected, Exception)
    assert expected.render_plan.body["metadata"]["raw_filters_preserved"]
    assert any("raw predicate preserved" in note for note in expected.notes)


def test_non_object_raw_payloads_reach_the_worker_as_nulls(tmp_path: Path) -> None:
    ast = _project(
        tmp_path,
        page=_page_filters(
            _pbir_in_filter("Page", "Region", "West"), _pbir_in_filter("Page two", "Region", "East")
        ),
        visuals={
            BAR: {
                **_single(),
                "filterConfig": {"filters": [_pbir_in_filter("Own", "Region", "A")]},
            },
            SLICER: {
                "visual": {"visualType": "slicer"},
                "filterConfig": {"filters": [_pbir_in_filter("Slicer", "Region", "B")]},
            },
        },
        report={"filterConfig": {"filters": [_pbir_in_filter("Global", "Region", "N")]}},
    )
    strays = iter(["stray", 5, None, 1.5, ["list"], True])
    for node in bridge._walk_nodes(ast.root):
        if node.kind.value == "filter":
            object.__setattr__(node, "raw_payload", next(strays))
        elif node.kind.value == "page" and node.origin_tag == "page":
            object.__setattr__(node, "raw_payload", ["not", "a", "mapping"])
        elif node.kind.value == "visual":
            object.__setattr__(node, "raw_payload", "plain text")
    result = _both(ast)
    assert not isinstance(result, Exception)
    assert result.render_plan.body["metadata"]["raw_filters_preserved"] == []
    assert any(
        "raw predicate preserved; no exact InteractionIR operator" in note for note in result.notes
    )


@pytest.mark.parametrize("visual_type", ["select a from b", "password: hunter2"])
def test_property_scan_errors_reproduce_the_oracle_valueerror(
    tmp_path: Path, visual_type: str
) -> None:
    ast = _project(tmp_path, visuals={BAR: _single(visual_type)})
    expected = _both(ast)
    assert isinstance(expected, ValueError)
    assert "property value embeds" in str(expected)


def test_negative_geometry_reproduces_the_oracle_valueerror(tmp_path: Path) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart(position={"width": -5})})
    expected = _both(ast)
    assert isinstance(expected, ValueError)
    assert "width must be non-negative" in str(expected)


@pytest.mark.parametrize(
    "position",
    [{"width": "nan"}, {"x": "inf"}, {"height": 1e999}, {"z": "nan"}, {"width": "١٢"}],
)
def test_unsupported_numeric_forms_are_rejected_not_approximated(
    tmp_path: Path, position: dict[str, Any]
) -> None:
    ast = _project(tmp_path, visuals={BAR: {**_chart(), "position": position}})
    compiler, model, notes, _ = _oracle(ast)
    with pytest.raises(bridge.RustPowerBICompilerError):
        bridge.compile_native(compiler, ast, model, notes)


@pytest.mark.parametrize("value", ["nanD", "infM", "1٢L"])
def test_unsupported_literal_forms_are_rejected_not_approximated(
    tmp_path: Path, value: str
) -> None:
    ast = _project(
        tmp_path, page=_page_filters(_filter("odd", _comparison(0, value))), visuals={BAR: _chart()}
    )
    compiler, model, notes, _ = _oracle(ast)
    with pytest.raises(bridge.RustPowerBICompilerError):
        bridge.compile_native(compiler, ast, model, notes)


def test_float_valued_filter_names_are_rejected_not_formatted(tmp_path: Path) -> None:
    filter_payload = _filter("x", _comparison(0, "1L"))
    filter_payload["displayName"] = 1.5
    ast = _project(tmp_path, page=_page_filters(filter_payload), visuals={BAR: _chart()})
    compiler, model, notes, _ = _oracle(ast)
    with pytest.raises(bridge.RustPowerBICompilerError, match="float_repr_unsupported"):
        bridge.compile_native(compiler, ast, model, notes)


def _native(ast: SourceAST):
    compiler = PowerBIRenderPlanCompiler()
    model, notes = compiler._prepare(ast)
    return compiler, model, notes


def test_semantic_filters_are_outside_the_native_boundary(tmp_path: Path) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    compiler, model, notes = _native(ast)
    from dataclasses import replace

    from core.contracts.semantic_ir import Expression, Filter

    filtered = replace(
        model, filters=[Filter("f", Expression(kind="field_ref", name="Region"), "eq", ["a"])]
    )
    with pytest.raises(bridge.RustPowerBICompilerError, match="semantic filters"):
        bridge.compile_native(compiler, ast, filtered, notes)


def test_payload_with_non_json_values_is_refused_before_the_worker(tmp_path: Path) -> None:
    ast = _project(
        tmp_path, page=_page_filters(_filter("t", _comparison(0, "1L"))), visuals={BAR: _chart()}
    )
    for node in bridge._walk_nodes(ast.root):
        if node.kind.value == "filter" and isinstance(node.raw_payload, dict):
            node.raw_payload["tuple"] = (1, 2)
    compiler, model, notes = _native(ast)
    with pytest.raises(bridge.RustPowerBICompilerError, match="value type"):
        bridge.compile_native(compiler, ast, model, notes)


def _canned(monkeypatch: pytest.MonkeyPatch, raw: bytes) -> None:
    monkeypatch.setattr(bridge, "_invoke", lambda payload, deadline: raw)


def _run(ast: SourceAST) -> Any:
    compiler, model, notes = _native(ast)
    return bridge.compile_native(compiler, ast, model, notes)


@pytest.mark.parametrize(
    ("raw", "message"),
    [
        (b'{"protocol":"dataviz.powerbi_compiler.v1","protocol":"x"}', "duplicate JSON key"),
        (b'{"protocol":"dataviz.powerbi_compiler.v1","status":NaN}', "nonfinite"),
        (b'{"protocol":"other.v2","status":"ok"}', "protocol mismatch"),
        (b"[" * 200 + b"]" * 200, "structural"),
        (b'{"protocol":"dataviz.powerbi_compiler.v1"', "malformed"),
        (b"\xff\xfe", "invalid JSON"),
        (b'["not","an","object"]', "protocol mismatch"),
        (b'{"protocol":"dataviz.powerbi_compiler.v1","status":"ok"}', "shape"),
        (b'{"protocol":"dataviz.powerbi_compiler.v1","status":"mystery"}', "unsupported response"),
        (
            b'{"protocol":"dataviz.powerbi_compiler.v1","status":"rejected","reason":"Bad Reason"}',
            "unsupported response",
        ),
        (
            b'{"protocol":"dataviz.powerbi_compiler.v1","status":"rejected","reason":"work_budget"}',
            "rejected the request: work_budget",
        ),
        (
            b'{"protocol":"dataviz.powerbi_compiler.v1","status":"oracle_error","class":"SystemExit","message":"x"}',
            "unsupported response",
        ),
    ],
)
def test_hostile_worker_responses_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, raw: bytes, message: str
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    _canned(monkeypatch, raw)
    with pytest.raises(bridge.RustPowerBICompilerError, match=message):
        _run(ast)


@pytest.mark.parametrize("name", ["ValueError", "KeyError", "TypeError", "OverflowError"])
def test_worker_oracle_errors_reraise_the_matching_exception(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    raw = json.dumps(
        {"protocol": bridge.PROTOCOL, "status": "oracle_error", "class": name, "message": "m"}
    ).encode()
    _canned(monkeypatch, raw)
    errors = {
        "ValueError": ValueError,
        "KeyError": KeyError,
        "TypeError": TypeError,
        "OverflowError": OverflowError,
    }
    with pytest.raises(errors[name], match="m"):
        _run(ast)


def _valid_response(ast: SourceAST) -> dict[str, Any]:
    compiler, model, notes = _native(ast)
    payload = bridge._request(compiler, ast, model, list(notes), bridge._walk_nodes(ast.root))
    import subprocess

    done = subprocess.run([str(BINARY)], input=payload, capture_output=True, check=True, env={})
    return json.loads(done.stdout)


@pytest.mark.parametrize(
    "tamper",
    [
        lambda r: r["notes"].append("x"),
        lambda r: r["notes"].insert(0, "x"),
        lambda r: r["destination"].update(source_model="other"),
        lambda r: r["presentation"]["pages"][0].update(extra=1),
        lambda r: r["interaction"].update(schema_version="9.9.9"),
        lambda r: r["body"]["visuals"][0].update(name="renamed"),
        lambda r: r["body"]["metadata"]["diagnostics"].append("x"),
        lambda r: r["body"]["metadata"]["raw_filters_preserved"].append(
            {"page_id": "p", "raw_node": 0}
        ),
        lambda r: r["body"]["metadata"]["raw_filters_preserved"].append(
            {"page_id": "p", "raw_node": 10**6}
        ),
        lambda r: r.update(unexpected=True),
        lambda r: r["body"].update(schema_version="0"),
        lambda r: r["presentation"]["pages"][0]["visuals"][0].update(intent="nonsense"),
        lambda r: next(v for v in r["presentation"]["pages"][0]["visuals"] if v["bindings"])[
            "bindings"
        ][0].update(role="nonsense"),
        lambda r: r["interaction"]["pages"][0]["filters"][0].update(operator="nonsense"),
        lambda r: r["interaction"]["pages"][0]["filters"][0].update(scope="nonsense"),
        lambda r: r["interaction"]["pages"][0]["cross_filters"].append(
            {"rule_id": "r", "source_visual_id": "s", "behavior": "nonsense"}
        ),
        lambda r: r["presentation"]["pages"].append(r["presentation"]["pages"][0]),
        lambda r: r["presentation"]["pages"][0].update(width="wide"),
    ],
)
def test_tampered_worker_output_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, tamper: Any
) -> None:
    ast = _project(
        tmp_path,
        page=_page_filters(_pbir_in_filter("Selection", "Region", "West")),
        visuals={BAR: _chart()},
    )
    response = _valid_response(ast)
    tamper(response)
    _canned(monkeypatch, json.dumps(response).encode())
    with pytest.raises(bridge.RustPowerBICompilerError):
        _run(ast)


def test_untampered_worker_output_is_accepted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    _canned(monkeypatch, json.dumps(_valid_response(ast)).encode())
    assert _run(ast).render_plan.body["visuals"]


@pytest.mark.parametrize(
    "setup",
    ["relative", "directory", "symlink", "wrong_suffix"],
)
def test_binary_path_validation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, setup: str
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    if setup == "relative":
        monkeypatch.setenv(bridge.BINARY_ENV, "dataviz-powerbi-compiler.exe")
    elif setup == "directory":
        monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path))
    elif setup == "symlink":
        real_lstat = Path.lstat
        monkeypatch.setattr(
            Path,
            "lstat",
            lambda self: (
                SimpleNamespace(st_mode=stat.S_IFLNK) if self == BINARY else real_lstat(self)
            ),
        )
    else:
        monkeypatch.setenv(bridge.BINARY_ENV, str(ROOT / "pyproject.toml"))
    with pytest.raises(bridge.RustPowerBICompilerError, match="absolute regular executable"):
        _run(ast)


def test_process_failure_and_timeout_fail_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    monkeypatch.setenv(bridge.BINARY_ENV, sys.executable)
    with pytest.raises(bridge.RustPowerBICompilerError, match="PowerBI compiler"):
        _run(ast)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", -1.0)
    with pytest.raises(bridge.RustPowerBICompilerError, match="PowerBI compiler"):
        _run(ast)


def test_oversized_request_is_refused_before_the_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _project(tmp_path, visuals={BAR: _chart()})
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 1024)
    with pytest.raises(bridge.RustPowerBICompilerError, match="budget"):
        _run(ast)


def test_compiler_module_keeps_the_public_surface() -> None:
    assert pbi.__all__ == [
        "PowerBIRenderPlanCompilation",
        "PowerBIRenderPlanCompiler",
        "compile_powerbi_render_plan",
    ]
    assert pbi.PowerBIAstCompiler is not None


def _literal(value: str) -> dict[str, Any]:
    return {"expr": {"Literal": {"Value": value}}}


def _button(name: str, **link: str) -> dict[str, Any]:
    properties = {"show": _literal("true"), **{key: _literal(value) for key, value in link.items()}}
    single = {
        "visualType": "actionButton",
        "objects": {
            "text": [
                {"properties": {"show": _literal("true"), "text": _literal(f"'{name} label'")}}
            ]
        },
        "vcObjects": {"visualLink": [{"properties": properties}]},
    }
    return {
        "x": 0,
        "y": 0,
        "width": 80,
        "height": 30,
        "config": json.dumps({"name": name, "singleVisual": single}),
    }


def test_pbix_actions_lower_only_resolvable_internal_targets(tmp_path: Path) -> None:
    card = {
        "visualContainers": [
            {"config": json.dumps({"name": "c", "singleVisual": {"visualType": "card"}})}
        ]
    }
    hidden = {"singleVisual": {"visualType": "card", "display": {"mode": "hidden"}}}
    bookmarks = [
        {
            "name": "B1",
            "explorationState": {
                "activeSection": "detail",
                "objects": {"merge": {"outspacePane": []}},
                "sections": {
                    "detail": {
                        "visualContainers": {
                            "c": {"singleVisual": {"visualType": "card", "objects": {}}}
                        }
                    }
                },
            },
        },
        {
            "name": "B2",
            "explorationState": {
                "activeSection": "detail",
                "sections": {"detail": {"visualContainers": {"c": hidden}}},
            },
        },
        {"name": "B3", "explorationState": {"activeSection": "gone", "sections": {}}},
        {
            "name": "B4",
            "options": {"suppressDisplay": True},
            "explorationState": {
                "activeSection": "detail",
                "sections": {"detail": {"visualContainers": {"c": hidden}}},
            },
        },
    ]
    region = {"Column": {"Expression": {"SourceRef": {"Entity": "Customer"}}, "Property": "Region"}}
    layout = {
        "config": json.dumps({"bookmarks": bookmarks}),
        "sections": [
            {
                "name": "main",
                "visualContainers": [
                    _button("back", type="'Back'"),
                    _button("nav", type="'PageNavigation'", navigationSection="'detail'"),
                    _button("drill", type="'Drillthrough'", drillthroughSection="'detail'"),
                    _button("safe", type="'Bookmark'", bookmark="'B1'"),
                    _button("shown", type="'Bookmark'", bookmark="'B2'"),
                    _button("stale", type="'Bookmark'", bookmark="'B3'"),
                    _button("layout", type="'Bookmark'", bookmark="'B4'"),
                    _button("web", type="'WebUrl'", webUrl="'https://example.invalid/'"),
                    _button("tip", type="'PageNavigation'", navigationSection="'tooltip'"),
                    _button("nodrill", type="'Drillthrough'", drillthroughSection="'tooltip'"),
                ],
            },
            {
                "name": "detail",
                "config": json.dumps({"type": 2}),
                "filters": json.dumps(
                    [{"expression": region, "type": "Categorical", "howCreated": 5}]
                ),
                **card,
            },
            {"name": "tooltip", "config": json.dumps({"type": 1}), **card},
        ],
    }
    raw = rust_core_pbi_analyzers.execute(
        "pbix_report_layout", {"name": "Sample", "layout_json": json.dumps(layout)}
    )
    assert "example.invalid" not in json.dumps(raw)
    root = SourceNode.from_dict(raw)
    ast = _project(tmp_path)
    result = _both(replace(ast, root=replace(root, children=(*root.children, *ast.root.children))))
    page = next(p for p in result.interaction_ir.to_dict()["pages"] if p["page_id"] == "main")
    assert [
        (n["trigger_source_id"], n["kind"], n["target_page_id"]) for n in page["navigations"]
    ] == [
        ("main::back", "back", None),
        ("main::nav", "page_nav", "detail"),
        ("main::safe", "bookmark", "detail"),
        ("main::layout", "bookmark", "detail"),
    ]
    assert [
        (
            d["target_visual_id"],
            d["drill_through_page_id"],
            d["hierarchy_levels"],
            d["allow_drill_down"],
        )
        for d in page["drills"]
    ] == [("main::drill", "detail", ["Region"], False)]
    assert [
        (i["source"], i["target"])
        for i in result.render_plan.body["interactions"]
        if i["kind"] == "page_navigation"
    ] == [("main::nav", "detail")]
    for name, reason in (
        ("shown", "bookmark changes display state"),
        ("stale", "bookmark page is missing"),
        ("web", "external actions are not supported"),
        ("tip", "navigation page is missing"),
        ("nodrill", "drillthrough page has no drillthrough fields"),
    ):
        assert f"main::{name}: PBIX action not lowered: {reason}" in result.notes
    titles = {v.visual_id: v.title for p in result.presentation_ir.pages for v in p.visuals}
    assert titles["main::nav"] == "nav label"
