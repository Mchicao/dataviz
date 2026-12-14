from __future__ import annotations

import logging
from pathlib import Path
from typing import Any

import pytest

from core import rust_visual_creator as bridge
from core import visual_creator
from core.rust_binary import workspace_binary
from core.visual_creator import VisualMapper

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-visual-creator")
LOGGER = "core.rust_visual_creator"
MODES = ("python", "shadow", "rust")
COLS = {
    "category": "Category",
    "sub-category": "Sub-Category",
    "region": "Region",
    "state": "State",
    "sales": "Sales",
    "profit": "Profit",
    "order date": "Order Date",
    "straße": "Straße",
}
KIND_COLS = {
    "Category": "Category",
    "Region": "Region",
    "Sales": "Sales",
    "Profit Ratio": "Profit Ratio",
    "Flag": "Flag",
    "__kind__:category": "column",
    "__kind__:region": "column",
    "__kind__:sales": "column",
    "__kind__:profit ratio": "measure",
    "__kind__:flag": "calculatedcolumn",
}

CORPUS: list[tuple[dict[str, Any], dict[str, str], dict[str, str] | None, str | None]] = [
    (
        {
            "Tipo_Visual": "automatic",
            "Campos_Filas": ["Latitude (generated)"],
            "Campos_Columnas": ["Longitude (generated)"],
            "Campos_Medidas": ["Sales"],
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "automatic",
            "Campos_Filas": ["Order Date", "Region"],
            "Campos_Medidas": ["Sales"],
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {"Tipo_Visual": "text", "Campos_Medidas": ["Sales"], "Texto_Titulo": "Total"},
        COLS,
        None,
        "Orders",
    ),
    (
        {"Tipo_Visual": "text", "Texto_Titulo": "Header only", "Campos_Medidas": []},
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "text-table",
            "Campos_Filas": ["Region", "State"],
            "Campos_Columnas": ["Category"],
            "Campos_Medidas": ["Sales", "Profit"],
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "pie",
            "Campos_Columnas": ["Region"],
            "Campos_Medidas": ["Sales", "Profit"],
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "scatter",
            "Campos_Medidas": ["Sales", "Profit"],
            "Campos_Filas": ["Category"],
            "Encodings": {
                "size": ["Profit"],
                "color": ["Region"],
                "detail": ["State"],
                "tooltip": ["Sales"],
            },
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "polygon",
            "Campos_Filas": ["State"],
            "Campos_Medidas": ["Sales"],
            "Encodings": {"color": ["Region", "Sales"], "tooltip": ["Profit"]},
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "bar",
            "Campos_Filas": ["[federated.0abc].[none:Category:nk]"],
            "Campos_Medidas": ["[federated.0abc].[sum:Sales:qk]"],
            "Etiquetas_Campos": {"federated.0abc.none:Category:nk": "Product Line", "Sales": ""},
        },
        COLS,
        None,
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "area",
            "Campos_Filas": ["Category"],
            "Campos_Medidas": ["Profit Ratio", "Sales"],
            "Filtros": [
                {
                    "kind": "categorical",
                    "field": "Region",
                    "operator": "exclude",
                    "values": ["East", "%NULL%", "O'Hara", 3, 2.5, None, True],
                },
                {"kind": "categorical", "field": "Profit Ratio", "values": ["x"]},
                {"kind": "categorical", "field": "Flag", "values": ["y"]},
                {"kind": "range", "field": "Sales", "values": ["1"]},
            ],
            "Orden": {"Campo": "PROFIT RATIO", "Direccion": "Descending"},
        },
        KIND_COLS,
        {"Profit Ratio": "Profit Ratio", "Calc": "Calc"},
        "Orders",
    ),
    (
        {
            "Tipo_Visual": "bar",
            "Campos_Filas": ["Straße"],
            "Campos_Medidas": ["Sales"],
            "Orden": {"Campo": "STRASSE"},
        },
        {**COLS, "strasse": "STRASSE"},
        None,
        "Orders",
    ),
    (
        {"Tipo_Visual": "bar", "Campos_Filas": ["꟎", "ΣΣ"], "Campos_Medidas": ["Sales"]},
        {"꟏": "Pinned", "σς": "Sigma", "sales": "Sales"},
        None,
        "Orders",
    ),
]


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release visual-creator worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    monkeypatch.setattr(bridge, "filter_name_pool", lambda size: [f"n{i:02d}" for i in range(size)])


def _snapshot(
    case: tuple[dict[str, Any], dict[str, str], dict[str, str] | None, str | None],
) -> tuple[Any, ...]:
    sheet, columns, measures, table = case
    mapper = VisualMapper("vid", sheet, table, columns, measures_map=measures)
    fractional_height: Any = 200.5
    visual = mapper.get_visual_json(10, 20, 300, fractional_height, 3)
    return mapper.pbi_type, visual, mapper.all_filters, mapper.dropped_fields


def _in_mode(monkeypatch: pytest.MonkeyPatch, mode: str, call: Any) -> Any:
    monkeypatch.setenv(bridge.MODE_ENV, mode)
    try:
        return call()
    finally:
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)


@pytest.mark.parametrize("case", CORPUS, ids=[f"case{i}" for i in range(len(CORPUS))])
def test_corpus_is_identical_in_all_three_modes(
    monkeypatch: pytest.MonkeyPatch, case: Any
) -> None:
    expected = _in_mode(monkeypatch, "python", lambda: _snapshot(case))
    native = _in_mode(monkeypatch, "rust", lambda: _snapshot(case))
    assert bridge._same(native, expected), (native, expected)


def test_chart_type_mapping_and_automatic_heuristics(monkeypatch: pytest.MonkeyPatch) -> None:
    cases = [
        ({"Campos_Filas": ["Category"]}, "pivotTable"),
        (
            {
                "Tipo_Visual": "automatic",
                "Campos_Filas": ["Category"],
                "Campos_Medidas": ["Sales"],
                "Campos_Medidas_Filas": ["Sales"],
            },
            "columnChart",
        ),
        ({"Tipo_Visual": "circle", "Campos_Filas": ["Order Date"], "Campos_Medidas": ["Sales"]}, "lineChart"),
        ({"Tipo_Visual": "multipolygon"}, "filledMap"),
        ({"Tipo_Visual": None}, "pivotTable"),
    ]
    for sheet, expected in cases:
        for mode in ("python", "rust"):
            mapper = _in_mode(monkeypatch, mode, lambda s=sheet: VisualMapper("v", s, "Orders", COLS))
            assert mapper.pbi_type == expected


def test_role_bindings_filters_sort_and_title_contract(monkeypatch: pytest.MonkeyPatch) -> None:
    sheet = {
        "Tipo_Visual": "bar",
        "Nombre_Hoja": "Sales by Category",
        "Campos_Filas": ["Category"],
        "Campos_Columnas": ["Region"],
        "Campos_Medidas": ["Sales"],
        "Campos_Medidas_Columnas": ["Sales"],
        "Encodings": {"tooltip": ["Profit"]},
        "Filtros": [
            {
                "kind": "categorical",
                "field": "Region",
                "operator": "exclude",
                "values": ["East", "%null%"],
            }
        ],
        "Orden": {"Campo": "sales", "Direccion": "Descending"},
    }
    _, visual, filters, _ = _in_mode(
        monkeypatch, "rust", lambda: _snapshot((sheet, COLS, None, "Orders"))
    )
    query = visual["visual"]["query"]
    roles = {
        role: [p["queryRef"] for p in value["projections"]]
        for role, value in query["queryState"].items()
    }
    assert roles == {
        "Category": ["Orders.Category"],
        "Y": ["Sum(Orders.Sales)"],
        "Series": [],
        "SmallMultiples": ["Orders.Region"],
        "Tooltips": ["Orders.Profit"],
    }
    assert query["sortDefinition"]["sort"][0]["direction"] == "Descending"
    assert (
        query["sortDefinition"]["sort"][0]["field"]["Aggregation"]["Expression"]["Column"][
            "Property"
        ]
        == "Sales"
    )
    assert [f["name"] for f in filters] == ["n00", "n01", "n02", "n03", "n04", "n05"]
    exclusion = filters[4]["filter"]["Where"][0]["Condition"]["Not"]["Expression"]["In"]
    assert [v[0]["Literal"]["Value"] for v in exclusion["Values"]] == ["'East'", "null", "''"]
    assert visual["filterConfig"]["filters"] is filters
    title = visual["visual"]["visualContainerObjects"]["title"][0]["properties"]
    assert title["text"]["expr"]["Literal"]["Value"] == "'Sales by Category'"
    assert "title" not in visual["visual"]["objects"]
    assert list(visual["visual"]) == [
        "visualType",
        "query",
        "drillFilterOtherVisuals",
        "objects",
        "visualContainerObjects",
    ]


def test_dropped_fields_accumulate_across_calls_and_keep_list_identity(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sheet = {
        "Tipo_Visual": "bar",
        "Fuente_Datos": "Warehouse",
        "Campos_Filas": ["Measure Names", "Category"],
        "Campos_Medidas": ["Ghost"],
    }
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    mapper = VisualMapper("v", sheet, "Orders", {**COLS, "__kind__:sales": "measure"})
    dropped = mapper.dropped_fields
    assert mapper._get_pbi_field_name("[Warehouse]") is None
    assert mapper._get_pbi_field_name("[federated.x].[none:Sales:nk]") == "Sales"
    mapper.get_visual_json(0, 0, 1, 1)
    mapper.get_visual_json(0, 0, 1, 1)
    assert mapper.dropped_fields is dropped
    assert dropped == ["[Warehouse]", "Measure Names", "Ghost", "Measure Names", "Ghost"]
    assert [f["name"] for f in mapper.all_filters] == ["n00"]


def test_textbox_and_slicer_builders_match_python(monkeypatch: pytest.MonkeyPatch) -> None:
    calls = [
        lambda: visual_creator._build_textbox_json("t", "Title", 1, 2, 3, 4, 5),
        lambda: visual_creator._build_textbox_json(
            "t", "https://x", 1, 2, 3, 4, 5, font_size="18pt", background="#dfedeb", show=False
        ),
        *(
            (
                lambda value=value: visual_creator._build_slicer_json(
                    "s", "Orders", "Year", "Year", value, 0, 0, 10, 10, 2
                )
            )
            for value in (None, "", 2024, True, 2.5, "O'Hara", 0)
        ),
    ]
    for call in calls:
        expected = _in_mode(monkeypatch, "python", call)
        assert bridge._same(_in_mode(monkeypatch, "rust", call), expected), expected


def test_rust_mode_fails_closed_on_bad_binaries(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "invalid")
    with pytest.raises(bridge.RustVisualCreatorError):
        VisualMapper("v", {}, "Orders", COLS)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    wrong_ext = tmp_path / "worker.bat"
    wrong_ext.write_text("@echo off\n", encoding="ascii")
    for raw in (
        "",
        "relative/dataviz-visual-creator.exe",
        str(tmp_path / "missing.exe"),
        str(wrong_ext),
    ):
        monkeypatch.setenv(bridge.BINARY_ENV, raw)
        with pytest.raises(bridge.RustVisualCreatorError):
            VisualMapper("v", {"Tipo_Visual": "bar"}, "Orders", COLS)


@pytest.mark.parametrize(
    "raw",
    [
        b'{"protocol":"dataviz.visual_creator.v1","status":"ok","status":"ok"}',
        b'{"protocol":"dataviz.visual_creator.v1","status":"ok","x":NaN}',
        b'{"protocol":"dataviz.visual_creator.v1","status":"ok","x":1e999}',
        b'{"protocol":"dataviz.visual_creator.v1","status":"ok"} {}',
        b'{"protocol":"other","status":"ok"}',
        b'{"protocol":"dataviz.visual_creator.v1","x":' + b"[" * 80 + b"]" * 80 + b"}",
    ],
)
def test_response_parser_rejects_unsafe_json(raw: bytes) -> None:
    with pytest.raises(bridge.RustVisualCreatorError):
        bridge.parse_response(raw)


@pytest.mark.parametrize(
    "sheet",
    [
        {"Tipo_Visual": ("bar",)},
        {"Tipo_Visual": "bar", "Etiquetas_Campos": {1: "x"}},
        {"Tipo_Visual": "bar", "Orden": {"Campo": 2**70}},
        {"Tipo_Visual": "bar", "Filtros": [{"values": [float("nan")]}]},
        {
            "Tipo_Visual": "bar",
            "Encodings": {
                "color": [
                    {
                        "deep": [
                            [
                                [
                                    [
                                        [
                                            [
                                                [
                                                    [
                                                        [
                                                            [
                                                                [
                                                                    [
                                                                        [
                                                                            [
                                                                                [
                                                                                    [
                                                                                        [
                                                                                            [
                                                                                                [
                                                                                                    [
                                                                                                        [
                                                                                                            [
                                                                                                                [
                                                                                                                    [
                                                                                                                        [
                                                                                                                            [
                                                                                                                                [
                                                                                                                                    [
                                                                                                                                        [
                                                                                                                                            [
                                                                                                                                                [
                                                                                                                                                    [
                                                                                                                                                        [
                                                                                                                                                            [
                                                                                                                                                                [
                                                                                                                                                                    [
                                                                                                                                                                        [
                                                                                                                                                                            [
                                                                                                                                                                                [
                                                                                                                                                                                    [
                                                                                                                                                                                        [
                                                                                                                                                                                            [
                                                                                                                                                                                                [
                                                                                                                                                                                                    [
                                                                                                                                                                                                        [
                                                                                                                                                                                                            [
                                                                                                                                                                                                                [
                                                                                                                                                                                                                    [
                                                                                                                                                                                                                        [
                                                                                                                                                                                                                            [
                                                                                                                                                                                                                                1
                                                                                                                                                                                                                            ]
                                                                                                                                                                                                                        ]
                                                                                                                                                                                                                    ]
                                                                                                                                                                                                                ]
                                                                                                                                                                                                            ]
                                                                                                                                                                                                        ]
                                                                                                                                                                                                    ]
                                                                                                                                                                                                ]
                                                                                                                                                                                            ]
                                                                                                                                                                                        ]
                                                                                                                                                                                    ]
                                                                                                                                                                                ]
                                                                                                                                                                            ]
                                                                                                                                                                        ]
                                                                                                                                                                    ]
                                                                                                                                                                ]
                                                                                                                                                            ]
                                                                                                                                                        ]
                                                                                                                                                    ]
                                                                                                                                                ]
                                                                                                                                            ]
                                                                                                                                        ]
                                                                                                                                    ]
                                                                                                                                ]
                                                                                                                            ]
                                                                                                                        ]
                                                                                                                    ]
                                                                                                                ]
                                                                                                            ]
                                                                                                        ]
                                                                                                    ]
                                                                                                ]
                                                                                            ]
                                                                                        ]
                                                                                    ]
                                                                                ]
                                                                            ]
                                                                        ]
                                                                    ]
                                                                ]
                                                            ]
                                                        ]
                                                    ]
                                                ]
                                            ]
                                        ]
                                    ]
                                ]
                            ]
                        ]
                    }
                ]
            },
        },
    ],
)
def test_rust_mode_rejects_non_json_safe_requests(
    monkeypatch: pytest.MonkeyPatch, sheet: dict[str, Any]
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustVisualCreatorError):
        VisualMapper("v", sheet, "Orders", COLS)


def test_worker_rejections_and_size_budget_surface_as_errors(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    mapper = VisualMapper(
        "v",
        {"Tipo_Visual": "bar", "Campos_Filas": ["Category"], "Campos_Medidas": ["Sales"]},
        "Orders",
        COLS,
    )
    monkeypatch.setattr(bridge, "filter_name_pool", lambda size: ["only-one"])
    with pytest.raises(bridge.RustVisualCreatorError, match="filter_name_pool_exhausted"):
        mapper.get_visual_json(0, 0, 1, 1)
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(bridge.RustVisualCreatorError, match="budget"):
        mapper.get_visual_json(0, 0, 1, 1)


def test_shadow_logs_status_only_and_returns_python_result(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, tmp_path: Path
) -> None:
    caplog.set_level(logging.INFO, logger=LOGGER)
    sheet = {"Tipo_Visual": "bar", "Campos_Filas": ["Secret Category"], "Campos_Medidas": ["Sales"]}
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    mapper = VisualMapper("v", sheet, "Orders", {**COLS, "secret category": "Secret Category"})
    original_execute = bridge._execute

    def tampered(payload: bytes, keys: frozenset[str]) -> dict[str, Any]:
        response = original_execute(payload, keys)
        response["visual"]["visual"]["visualType"] = "lineChart"
        return response

    monkeypatch.setattr(bridge, "_execute", tampered)
    assert mapper.get_visual_json(0, 0, 1, 1)["visual"]["visualType"] == "clusteredBarChart"
    monkeypatch.setattr(bridge, "_execute", original_execute)
    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / "missing.exe"))
    assert mapper.get_visual_json(0, 0, 1, 1)["visual"]["visualType"] == "clusteredBarChart"

    def broken(*_args: Any, **_kwargs: Any) -> Any:
        raise KeyError("oracle failure")

    monkeypatch.setattr(mapper, "_get_visual_json_python", broken)
    with pytest.raises(KeyError):
        mapper.get_visual_json(0, 0, 1, 1)
    messages = [r.getMessage() for r in caplog.records if r.name == LOGGER]
    assert messages == [
        "rust_visual_creator status=match",
        "rust_visual_creator status=mismatch",
        "rust_visual_creator status=rejected",
        "rust_visual_creator status=python_error",
    ]
    assert all("Secret" not in message for message in messages)
