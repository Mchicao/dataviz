from __future__ import annotations

import itertools
import json
import logging
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

from core.compilers import ast_render_plan as source
from core.compilers import rust_ast_render_plan as native
from core.compilers.render_plan import RenderPlan
from core.contracts.provenance import OriginKind, ProvenanceRecord
from core.contracts.source_ast import NodeKind, SourceAST, SourceNode
from core.importers.tableau import import_tableau
from core.rust_binary import workspace_binary

BINARY = workspace_binary("dataviz-ast-render-plan").resolve()
SEMANTIC_BINARY = workspace_binary("dataviz-source-semantic").resolve()
DEMOS = (
    "Demos/Sample Superstore Dashboard.twbx",
    "Demos/Tableau Calculations.twbx",
    "Demos/tableau_document_api/sample-superstore.twb",
    "Demos/migration_showcase/RetailOperations.twb",
    "Demos/tableau_hierarchy_navigator/hierarchy-navigator-v2.twbx",
    "Demos/tableau_hierarchy_navigator/dimensional-flat-v2018.2.twbx",
)
OUTPUTS = (
    "semantic_model",
    "capability_report",
    "presentation_ir",
    "interaction_ir",
    "render_plan",
)
_ids = itertools.count()


def _node(
    kind: NodeKind, name: str, *children: SourceNode, tag: str = "", **attributes: Any
) -> SourceNode:
    return SourceNode(
        node_id=f"n{next(_ids)}",
        kind=kind,
        origin_kind=OriginKind.TABLEAU,
        origin_tag=tag or kind.value,
        name=name,
        attributes=attributes,
        children=children,
    )


def _zone(name: str, **attributes: Any) -> SourceNode:
    return _node(NodeKind.LAYOUT_ZONE, name, tag="zone", **attributes)


def _worksheet(name: str, *children: SourceNode, **attributes: Any) -> SourceNode:
    return _node(NodeKind.PAGE, name, *children, tag="worksheet", **attributes)


def _filter(name: str, **attributes: Any) -> SourceNode:
    return _node(NodeKind.FILTER, name, **attributes)


def _synthetic(**zone_overrides: Any) -> SourceAST:
    orders = _node(
        NodeKind.DATASOURCE,
        "orders",
        _node(NodeKind.FIELD, "[Region]", datatype="string", caption="Área 地区"),
        _node(NodeKind.FIELD, "[Order Date]", datatype="date"),
        _node(NodeKind.FIELD, "[Sales]", datatype="real", role="measure"),
        _node(
            NodeKind.FIELD,
            "[Profit]",
            datatype="real",
            role="measure",
            caption="SUM(Profit)",
            **{"{urn:x}unnamed": "Benefit"},
        ),
        _node(NodeKind.FIELD, "[Category]", datatype="string"),
        _node(NodeKind.FIELD, "[Sub-Category]", datatype="string"),
        _node(NodeKind.CALCULATION, "[Margin]", formula="SUM([Profit]) / SUM([Sales])"),
        _node(NodeKind.CALCULATION, "[Broken]", formula="FOO(((", datatype="real"),
        caption="Orders DS",
        drill_paths=[
            {"name": "Product", "levels": ["Category", "[Sub-Category]"]},
            "skip",
            {"name": "Chars", "levels": "ab"},
        ],
    )
    parameters = _node(
        NodeKind.DATASOURCE,
        "Parameters",
        _node(NodeKind.PARAMETER, "[Top N]", caption="Top Count", value="5", datatype="integer"),
        _node(NodeKind.PARAMETER, "[User]", security_policy={"kind": "user"}),
    )
    region_filters = (
        _filter("[orders].[none:Region:nk]", operator="in", values=["East", 3, 2.5, True]),
        _filter(
            "[orders].[Order Date]",
            filter_kind="relative_date",
            relative_date={"period": "Quarter", "first_period": "-2", "last_period": 0},
        ),
        _filter(
            "[orders].[none:Region:nk]",
            filter_kind="top_n",
            top_n={"count": "3", "expression": "SUM([Sales])", "direction": "desc"},
        ),
        _filter("[orders].[Category]", **{"class": "categorical-ACTION"}),
        _filter("[orders].[Sub-Category]", manual_reason="  Needs review  "),
        _filter("[:Measure Values]", operator="in", values=["x"]),
    )
    worksheets = (
        _worksheet(
            "Sales by Region",
            _node(NodeKind.VISUAL, "Bar"),
            *region_filters,
            rows=["[orders].[none:Region:nk]"],
            columns=["[orders].[sum:Sales:qk]"],
            datasources=["orders"],
            title="<[Parameters].[Top N]> regions by <[orders].[sum:Sales:qk]>",
        ),
        _worksheet(
            "Trend",
            _node(
                NodeKind.FORECAST,
                "forecast",
                enabled=True,
                period="quarter",
                confidence_level="90",
                ignore_last=1,
                model_family="AUTO-SEASON",
            ),
            columns=["[orders].[tqr:Order Date:ok]"],
            rows=["[orders].[sum:Sales:qk]"],
            encodings={"color": ["[orders].[none:Region:nk]"]},
        ),
        _worksheet(
            "KPI",
            _node(NodeKind.VISUAL, "Text"),
            encodings={"text": ["[orders].[sum:Profit:qk]"], "color": []},
        ),
        _worksheet(
            "Measures",
            _filter(
                "[:Measure Names]",
                operator="in",
                values=["[orders].[sum:Sales:qk]", "[orders].[sum:Profit:qk]"],
            ),
            encodings={"text": ["[:Measure Names]"], "color": ["[orders].[none:Category:nk]"]},
        ),
        _worksheet(
            "Hierarchy",
            rows=["[orders].[none:Category:nk]", "[orders].[none:Sub-Category:nk]"],
            columns=["[orders].[sum:Sales:qk]"],
        ),
        _worksheet(
            "Map",
            rows=["[orders].[Latitude (generated)]"],
            columns=["[orders].[Longitude (generated)]"],
        ),
        _worksheet(
            "Unplaced", encodings={"size": ["[orders].[sum:Sales:qk]"]}, mark_type="Automatic"
        ),
        _worksheet(
            "Counts",
            columns=["cnt:Category:qk", "cntd:Category:qk"],
            rows=["none:Region:nk"],
            sorts=[{"kind": "alphabetic", "column": "[orders].[none:Region:nk]", "direction": "ASC"}],
        ),
    )
    container = _node(
        NodeKind.LAYOUT_ZONE,
        "container",
        _zone("Sales by Region", **{"x": 0, "y": 0, "w": 50000, "h": 50000, **zone_overrides}),
        _zone(
            "Sales by Region", x=50000, y=0, w="50_000", h=50000, id=7, floating=True, z_order="3"
        ),
        *(_zone(name, type="worksheet", x=0, y=50000, w=10000, h=600) for name in ("Trend", "KPI")),
        *(_zone(name, x=1, y=2, w=3, h=4) for name in ("Measures", "Hierarchy", "Map")),
        _zone("title", type="text", x=" 12.5 ", y=None),
        tag="zone",
        type="layout-basic",
    )
    overview = _node(
        NodeKind.PAGE,
        "Overview",
        container,
        tag="dashboard",
        controls=[
            {
                "field": "[Region]",
                "datasource": "Orders DS",
                "values": ["(All)"],
                "title": "",
                "layout": {"x": 1000, "y": 2000, "w": 3000, "h": 400},
            },
            {"parameter": "Top N", "values": [5, None, 10]},
            {"parameter": "[Parameters].[Top N]", "title": "Custom", "values": ["x", "y"]},
            {"field": "Category", "values": ["Tech"], "type": "Dropdown"},
            "not a mapping",
        ],
        hierarchy_navigators=[
            {
                "instance_id": "nav-1",
                "geometry": {"x": 100, "y": 100, "w": 200, "h": 300},
                "config": {
                    "type": "recursive",
                    "separator": "/",
                    "parameters": {
                        "fields": ["[Parameters].[Top N]", ""],
                        "childIdEnabled": True,
                        "childId": "Top Count",
                        "level": "Top Count",
                    },
                    "worksheet": {
                        "name": "Hierarchy",
                        "childId": "[Orders DS].[Category]",
                        "childLabel": "Sub-Category",
                        "parentId": "Category",
                        "fields": ["Category", "Sub-Category"],
                        "enableMarkSelection": 1,
                        "filterEnabled": "yes",
                        "filter": "Category",
                    },
                    "options": {"searchEnabled": True},
                },
            },
            {"instance_id": "nav-1", "config": {}},
            {"instance_id": "nav-2", "config": {"type": "other"}},
        ],
    )
    second = _node(
        NodeKind.PAGE,
        "Second",
        _zone("Ghost", **{"type-v2": "WORKSHEET"}),
        tag="dashboard",
        controls=({"field": "Region"},),
    )
    actions = (
        _node(
            NodeKind.UNKNOWN,
            "Filter action",
            tag="action",
            source_dashboard="Overview",
            source_worksheet="Sales by Region",
            command="tsc:tsl-filter",
        ),
        _node(
            NodeKind.UNKNOWN, "Highlight", tag="action", type="Highlight", source_worksheet="Trend"
        ),
        _node(
            NodeKind.UNKNOWN,
            "Link",
            tag="action",
            target_url="https://example.invalid",
            source_worksheet="KPI",
        ),
        _node(NodeKind.UNKNOWN, "Mystery", tag="action"),
    )
    root = _node(
        NodeKind.DOCUMENT,
        "Synthetic 分析",
        orders,
        parameters,
        *worksheets,
        overview,
        second,
        *actions,
        tag="workbook",
    )
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=root,
        provenance=ProvenanceRecord(
            artifact_path="demo\\nested/synthetic.twb", artifact_hash="a" * 64
        ),
    )


def _formatted() -> SourceAST:
    currency = 'c"$"#,##0.00;("$"#,##0.00)'
    measures = (
        ("[Sales]", {"default-format": currency}),
        ("[Cost]", {"default-format": currency}),
        ("[Discount]", {"default-format": "p0.0%", "aggregation": "Avg"}),
        ("[Quantity]", {"default-format": "n#,##0"}),
        ("[Profit]", {"default-format": "n#,##0.00;-#,##0.00"}),
        ("[Rows]", {"default-format": "n#,##0", "aggregation": "Count"}),
        ("[Zip]", {"default-format": "*00000"}),
        ("[Rate]", {"default-format": "C1033%"}),
        ("[Plain]", {}),
    )
    orders = _node(
        NodeKind.DATASOURCE,
        "orders",
        _node(NodeKind.FIELD, "[Region]", datatype="string", role="dimension"),
        _node(
            NodeKind.FIELD,
            "[Order Date]",
            datatype="date",
            role="dimension",
            **{"default-format": "*yyyy-mm-dd"},
        ),
        *(
            _node(NodeKind.FIELD, name, datatype="real", role="measure", **attributes)
            for name, attributes in measures
        ),
        _node(
            NodeKind.CALCULATION,
            "[Margin]",
            formula="SUM([Profit]) / SUM([Sales])",
            role="measure",
            **{"default-format": "p0%"},
        ),
    )
    sheets = {
        "Currency": ("Bar", ["sum:Sales"]),
        "Shared": ("Bar", ["sum:Sales", "sum:Cost"]),
        "Grouping": ("Bar", ["sum:Quantity"]),
        "Calculated": ("Line", ["sum:Margin"]),
        "Conflict": ("Bar", ["sum:Sales", "avg:Discount"]),
        "Partial": ("Bar", ["sum:Sales", "sum:Plain"]),
        "Counted": ("Bar", ["cnt:Sales"]),
        "Default count": ("Bar", ["sum:Rows"]),
        "Custom": ("Bar", ["sum:Zip"]),
        "Standard": ("Bar", ["sum:Rate"]),
        "Map": ("Map", ["sum:Sales"]),
    }
    worksheets = [
        _worksheet(
            name,
            _node(NodeKind.VISUAL, mark),
            rows=["[orders].[none:Region:nk]"],
            columns=[f"[orders].[{pill}:qk]" for pill in pills],
            datasources=["orders"],
        )
        for name, (mark, pills) in sheets.items()
    ]
    worksheets += [
        _worksheet(
            "Percent",
            _node(NodeKind.VISUAL, "Text"),
            encodings={"text": ["[orders].[avg:Discount:qk]"]},
            datasources=["orders"],
        ),
        _worksheet(
            "Decimal",
            _node(NodeKind.VISUAL, "Text"),
            rows=["[orders].[none:Region:nk]"],
            encodings={"text": ["[orders].[sum:Profit:qk]"]},
            datasources=["orders"],
        ),
        _worksheet(
            "Dates",
            _node(NodeKind.VISUAL, "Bar"),
            rows=["[orders].[yr:Order Date:ok]"],
            columns=["[orders].[sum:Quantity:qk]"],
            datasources=["orders"],
        ),
    ]
    return SourceAST(
        origin_kind=OriginKind.TABLEAU,
        root=_node(NodeKind.DOCUMENT, "Formats", orders, *worksheets, tag="workbook"),
    )


FORMATTED = {
    "Currency": '"$"#,##0.00;("$"#,##0.00)',
    "Shared": '"$"#,##0.00;("$"#,##0.00)',
    "Grouping": "#,##0",
    "Calculated": "0%",
    "Conflict": None,
    "Partial": None,
    "Counted": None,
    "Default count": None,
    "Custom": None,
    "Standard": None,
    "Map": None,
    "Percent": "0.0%",
    "Decimal": "#,##0.00;-#,##0.00",
    "Dates": "#,##0",
}


def _formats(result: Any) -> dict[str, str | None]:
    return {
        visual["name"]: visual.get("format_string")
        for visual in result.render_plan.body["visuals"]
    }


@pytest.mark.parametrize(
    "raw,expected",
    [
        ('c"$"#,##0', '"$"#,##0'),
        ('c"$"#,##0;("$"#,##0)', '"$"#,##0;("$"#,##0)'),
        ("c$#,##0.00", "$#,##0.00"),
        ('c"€"#,##0.00;-"€"#,##0.00;"€"0', '"€"#,##0.00;-"€"#,##0.00;"€"0'),
        ("c€ #,##0", "€ #,##0"),
        ("p0%", "0%"),
        ("p0.0%", "0.0%"),
        ("p0.00%;-0.00%", "0.00%;-0.00%"),
        ("n#,##0", "#,##0"),
        ("n#,##0.00;-#,##0.00", "#,##0.00;-#,##0.00"),
        ("n0", "0"),
        ("n0.###", "0.###"),
        ('n#,##0.0,,"M"', '#,##0.0,,"M"'),
        ('n#,##0,"K"', '#,##0,"K"'),
        *(
            (raw, None)
            for raw in (
                None,
                7,
                "",
                "n",
                "c",
                "p",
                "*00000",
                "C1033%",
                "N",
                "$#,##0.00",
                "#,##0",
                "*yyyy-mm-dd",
                "*mmmm d, yyyy",
                "Ddddd",
                "n0.00E+00",
                "n0.0e-0",
                "n# ?/?",
                "n#,##0.",
                "n#,##0;;",
                "n0;0;0;@",
                'n"#"0',
                'n"0"0',
                'n"a"0"',
                "n[Red]0",
                "n0_)",
                "n\\$0",
                "n*0",
                "n0 kg",
                "n0%",
                "c0%",
                "p0",
                'p0.0"%"',
                "p0%;-0",
                "n,##0",
                "n0.0.0",
            )
        ),
    ],
)
def test_tableau_default_format_translation_is_fail_closed(raw: Any, expected: str | None) -> None:
    assert source._tableau_format_string(raw) == expected


def test_visual_format_strings_follow_the_unambiguous_measure_rule(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assert _formats(_python(_formatted(), monkeypatch)) == FORMATTED


def test_native_visual_format_strings_match_python(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _formatted()
    expected = _python(ast, monkeypatch)
    result = _native(ast, monkeypatch)
    _assert_identical(result, expected)
    assert _formats(result) == FORMATTED


def _strict(left: Any, right: Any, path: str) -> None:
    assert type(left) is type(right), path
    if isinstance(left, dict):
        assert list(left) == list(right), path
        for key in left:
            _strict(left[key], right[key], f"{path}.{key}")
    elif isinstance(left, (list, tuple)):
        assert len(left) == len(right), path
        for index, (a, b) in enumerate(zip(left, right, strict=True)):
            _strict(a, b, f"{path}[{index}]")
    elif isinstance(left, float):
        assert left.hex() == right.hex(), path
    else:
        assert left == right, path


def _assert_identical(native_result: Any, python_result: Any) -> None:
    for name in OUTPUTS:
        _strict(
            getattr(native_result, name).to_dict(), getattr(python_result, name).to_dict(), name
        )


def _python(ast: SourceAST, monkeypatch: pytest.MonkeyPatch) -> Any:
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "python")
    return source.compile_source_ast(ast)


def _no_oracle(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError("native mode called the Python post-semantic oracle")


def _no_spawn(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError("the native worker was spawned")


@pytest.fixture
def rust(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline ast-render-plan worker first"
    monkeypatch.delenv("DATAVIZ_SOURCE_SEMANTIC_MODE", raising=False)
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", str(BINARY))


def _native(ast: SourceAST, monkeypatch: pytest.MonkeyPatch) -> Any:
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "rust")
    with monkeypatch.context() as patch:
        patch.setattr(source, "_compile_post_semantic_python", _no_oracle)
        return source.compile_source_ast(ast)


@pytest.mark.parametrize("demo", DEMOS)
def test_native_render_plan_matches_python_on_public_demos(
    rust: None, monkeypatch: pytest.MonkeyPatch, demo: str, caplog: pytest.LogCaptureFixture
) -> None:
    ast = import_tableau(Path(demo))
    expected = _python(ast, monkeypatch)
    _assert_identical(_native(ast, monkeypatch), expected)
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "shadow")
    with caplog.at_level(logging.INFO, logger=native.__name__):
        _assert_identical(source.compile_source_ast(ast), expected)
    assert "rust_ast_render_plan status=match" in caplog.messages


def test_native_render_plan_matches_python_on_synthetic_edge_cases(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    ast = _synthetic()
    expected = _python(ast, monkeypatch)
    result = _native(ast, monkeypatch)
    _assert_identical(result, expected)
    plan = RenderPlan.from_dict(result.render_plan.body)
    visuals = {visual.name: visual for visual in plan.visuals}
    region = visuals["Overview::Sales by Region"]
    assert region.query is not None and region.query.limit == 3
    assert [item.op for item in region.query.filters] == ["in", "between"]
    assert region.query.sort_by[0].expression.kind == "measure_ref"
    assert visuals["Overview::Sales by Region::7"].geometry["layout_mode"] == "floating"
    assert visuals["Overview::Trend"].forecast is not None
    assert visuals["Overview::KPI"].kind == "kpi"
    assert visuals["Overview::Map"].kind == "map"
    assert visuals["Unplaced"].kind == "treemap"
    counts = visuals["Counts"].query
    assert counts is not None
    assert [item.expression.name for item in counts.select] == ["count", "count_distinct", "Region"]
    assert [(key.expression.name, key.direction) for key in counts.sort_by] == [("Region", "asc")]
    assert visuals["Second::Ghost"].query is None
    assert visuals["Overview::control_1"].title == "Top Count"
    assert any(page.drills for page in result.interaction_ir.pages)
    assert {item.kind for item in plan.interactions} == {
        "filter",
        "highlight",
        "drill",
    }
    contracts = plan.metadata["navigation_contracts"]
    assert [contract["navigation_id"] for contract in contracts] == ["nav-1"]
    assert {item.status.value for item in result.capability_report.capabilities} == {
        "supported",
        "manual",
        "unsupported",
    }


def test_composed_native_source_semantic_and_render_plan(
    rust: None, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert SEMANTIC_BINARY.is_file(), "Build the locked offline source-semantic worker first"
    ast = import_tableau(Path(DEMOS[0]))
    expected = _python(ast, monkeypatch)
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_SOURCE_SEMANTIC_BINARY", str(SEMANTIC_BINARY))
    monkeypatch.setattr(source, "_build_semantic_model_python", _no_oracle)
    _assert_identical(_native(ast, monkeypatch), expected)


def test_shadow_returns_the_python_result_and_logs_status_only(
    rust: None, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    returned: list[Any] = []
    oracle = source._compile_post_semantic_python

    def recording(*args: Any, **kwargs: Any) -> Any:
        returned.append(oracle(*args, **kwargs))
        return returned[-1]

    monkeypatch.setattr(source, "_compile_post_semantic_python", recording)
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "shadow")
    with caplog.at_level(logging.INFO, logger=native.__name__):
        result = source.compile_source_ast(_synthetic())
    assert result is returned[0]
    assert [record.getMessage() for record in caplog.records] == [
        "rust_ast_render_plan status=match"
    ]


def test_shadow_reraises_python_errors(
    rust: None, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    def failing(*args: Any, **kwargs: Any) -> Any:
        raise LookupError("oracle failure")

    monkeypatch.setattr(source, "_compile_post_semantic_python", failing)
    monkeypatch.setattr(native, "_invoke", _no_spawn)
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_MODE", "shadow")
    with (
        caplog.at_level(logging.INFO, logger=native.__name__),
        pytest.raises(LookupError, match="oracle failure"),
    ):
        source.compile_source_ast(_synthetic())
    assert caplog.records[-1].getMessage() == "rust_ast_render_plan status=python_error"


@pytest.mark.parametrize(
    "binary",
    [
        "",
        "relative/worker.exe",
        str(Path("missing-worker.exe").resolve()),
        str(Path(__file__).resolve()),
    ],
)
def test_rust_mode_requires_server_owned_binary_without_fallback(
    monkeypatch: pytest.MonkeyPatch, binary: str
) -> None:
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", binary)
    with pytest.raises(native.RustAstRenderPlanError, match="binary requires"):
        _native(_synthetic(), monkeypatch)


def _cyclic() -> list[Any]:
    loop: list[Any] = []
    loop.append(loop)
    return loop


def _deep() -> list[Any]:
    value: list[Any] = []
    for _ in range(20):
        value = [value]
    return value


@pytest.mark.parametrize(
    "override",
    [
        {"x": float("inf")},
        {"x": 10.0, "id": _cyclic()},
        {"x": 10.0, "id": _deep()},
        {"x": 10.0, "id": "x" * 70_000},
        {"x": 10.0, "id": "\ud800"},
        {"x": 10.0, "id": 1 << 5000},
        {"x": 10.0, "id": {1, 2}},
    ],
    ids=["nonfinite", "cycle", "depth", "string", "surrogate", "integer", "type"],
)
def test_admission_rejects_before_spawning(
    rust: None, monkeypatch: pytest.MonkeyPatch, override: dict[str, Any]
) -> None:
    monkeypatch.setattr(native, "_invoke", _no_spawn)
    with pytest.raises(native.RustAstRenderPlanError):
        _native(_synthetic(**override), monkeypatch)


def test_admission_enforces_the_deadline(rust: None, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(native, "_invoke", _no_spawn)
    monkeypatch.setattr(native, "TIMEOUT_SECONDS", -1.0)
    with pytest.raises(native.RustAstRenderPlanError, match="budget"):
        _native(_synthetic(), monkeypatch)


def _tamper(response: dict[str, Any], case: str) -> bytes:
    if case == "capability":
        response["capabilities"][0]["name"] = "Forged"
    elif case == "visual":
        response["visuals"][0]["name"] = "Elsewhere::Forged"
    elif case == "filter":
        response["filters"].append(response["filters"][0])
    elif case == "safe_metadata":
        response["safe_metadata"]["origin"] = "powerbi"
    elif case == "interaction":
        response["interactions"][0]["target"] = "Unknown"
    elif case == "status":
        return json.dumps({"protocol": native.PROTOCOL, "status": "error"}).encode()
    elif case == "duplicate":
        return json.dumps(response).replace('{"protocol"', '{"protocol":1,"protocol"', 1).encode()
    elif case == "nonfinite":
        return json.dumps(response).replace('"z_index": 0', '"z_index": NaN', 1).encode()
    elif case == "protocol":
        response["protocol"] = "other"
    elif case == "type":
        response["visuals"][0]["geometry"]["x"] = 0
    elif case == "format":
        response["visuals"][0]["format_string"] = "0.00%"
    return json.dumps(response).encode()


@pytest.mark.parametrize(
    "case",
    [
        "capability",
        "visual",
        "filter",
        "safe_metadata",
        "interaction",
        "status",
        "duplicate",
        "nonfinite",
        "protocol",
        "type",
        "format",
    ],
)
def test_tampered_worker_responses_fail_closed(
    rust: None, monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    invoke = native._invoke

    def tampered(payload: bytes, deadline: float) -> bytes:
        return _tamper(json.loads(invoke(payload, deadline)), case)

    monkeypatch.setattr(native, "_invoke", tampered)
    with pytest.raises(native.RustAstRenderPlanError):
        _native(_synthetic(), monkeypatch)


@pytest.mark.parametrize(
    "payload",
    [
        b"",
        b'{"protocol":"dataviz.ast_render_plan.v4","protocol":"x"}',
        b"[" * 80 + b"]" * 80,
        b'{"protocol":"dataviz.ast_render_plan.v4"} trailing',
        b'"\xff"',
        b'{"protocol":"dataviz.ast_render_plan.v4","today":1.5}',
    ],
)
def test_worker_rejects_malformed_requests(rust: None, payload: bytes) -> None:
    completed = subprocess.run(
        [str(BINARY)], input=payload, capture_output=True, timeout=30, check=True
    )
    assert json.loads(completed.stdout) == {"protocol": native.PROTOCOL, "status": "error"}


INTERPRETER = Path(getattr(sys, "_base_executable", sys.executable)).resolve()


@pytest.mark.skipif(os.name != "nt", reason="Windows executable policy")
def test_failed_worker_process_fails_closed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", str(INTERPRETER))
    with pytest.raises(native.RustAstRenderPlanError, match="process failed"):
        _native(_synthetic(), monkeypatch)


@pytest.mark.skipif(os.name != "nt", reason="Windows executable policy")
@pytest.mark.parametrize(
    "script,budget",
    [
        (b"import time\ntime.sleep(30)\n", 0.5),
        (b"import sys\nsys.stdout.buffer.write(b'x' * (8 * 1024 * 1024))\n", 20.0),
    ],
    ids=["timeout", "flood"],
)
def test_runaway_worker_is_killed_and_reaped(
    monkeypatch: pytest.MonkeyPatch, script: bytes, budget: float
) -> None:
    monkeypatch.setenv("DATAVIZ_AST_RENDER_PLAN_BINARY", str(INTERPRETER))
    started = time.monotonic()
    with pytest.raises(native.RustAstRenderPlanError, match="exceeded its budget"):
        native._invoke(script, started + budget)
    assert time.monotonic() - started < 10.0
