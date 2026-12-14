from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import rust_validate_pbip_output as bridge
from core.validation import validate_pbip_output

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-validate-pbip-output")
LOGGER = "core.validation.rust_validate_pbip_output"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release validate-pbip-output worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _write_project(
    root: Path,
    *,
    tables: dict[str, str] | None = None,
    pages: dict[str, dict[str, Any]] | None = None,
    pbip_content: str | None = None,
    write_pages_json: bool = True,
    report_name: str = "report.Report",
    semantic_name: str = "model.SemanticModel",
) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    if report_name:
        pages_dir = root / report_name / "definition" / "pages"
        pages_dir.mkdir(parents=True, exist_ok=True)
        if write_pages_json:
            (pages_dir / "pages.json").write_text(
                json.dumps({"pageOrder": list((pages or {}).keys())}), encoding="utf-8"
            )
        for page_folder, spec in (pages or {}).items():
            pdir = pages_dir / page_folder
            pdir.mkdir(parents=True, exist_ok=True)
            if "page_json" in spec:
                if spec["page_json"] is not None:
                    (pdir / "page.json").write_text(spec["page_json"], encoding="utf-8")
            elif "display_name" in spec:
                (pdir / "page.json").write_text(
                    json.dumps({"displayName": spec["display_name"]}), encoding="utf-8"
                )
            visuals = spec.get("visuals")
            if visuals is not None:
                vroot = pdir / "visuals"
                vroot.mkdir(parents=True, exist_ok=True)
                for vname, vcontent in visuals.items():
                    vdir = vroot / vname
                    vdir.mkdir(parents=True, exist_ok=True)
                    if vcontent is not None:
                        (vdir / "visual.json").write_text(vcontent, encoding="utf-8")

    if semantic_name:
        tables_dir = root / semantic_name / "definition" / "tables"
        tables_dir.mkdir(parents=True, exist_ok=True)
        for fname, content in (tables or {}).items():
            (tables_dir / fname).write_text(content, encoding="utf-8")

    if pbip_content is not None:
        (root / "project.pbip").write_text(pbip_content, encoding="utf-8")
    elif report_name:
        (root / "project.pbip").write_text(
            json.dumps({"artifacts": [{"report": {"path": report_name}}]}),
            encoding="utf-8",
        )
    return root


def _assert_project_parity(
    monkeypatch: pytest.MonkeyPatch,
    ruta_proyecto: str,
    expected_pages: list[str] | None = None,
    expected_empty_pages: list[str] | None = None,
) -> dict[str, Any]:
    expected = validate_pbip_output._validar_proyecto_python(
        ruta_proyecto, expected_pages=expected_pages, expected_empty_pages=expected_empty_pages
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    dispatched = validate_pbip_output.validar_proyecto(
        ruta_proyecto, expected_pages=expected_pages, expected_empty_pages=expected_empty_pages
    )
    assert bridge._equal(dispatched, expected), (dispatched, expected)
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_rust_mode_rejects_report_path_escape_and_symlink_or_junction(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    escape_dir = tmp_path / "escape"
    _write_project(
        escape_dir,
        tables={"orders.tmdl": "table orders\n\tcolumn Category\n"},
        pages={
            "p1": {"display_name": "Page", "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'}}
        },
        pbip_content='{"artifacts":[{"report":{"path":"../outside.Report"}}]}',
    )
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(bridge.RustValidatePbipOutputError):
        validate_pbip_output.validar_proyecto(str(escape_dir))

    sym_dir = tmp_path / "sym"
    _write_project(
        sym_dir,
        tables={"orders.tmdl": "table orders\n\tcolumn Category\n"},
        pages={
            "p1": {"display_name": "Page", "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'}}
        },
    )
    outside = tmp_path / "outside.tmdl"
    outside.write_text("table Outside\n\tcolumn Secret\n", encoding="utf-8")
    link_path = sym_dir / "model.SemanticModel" / "definition" / "tables" / "Link.tmdl"
    try:
        os.symlink(outside, link_path)
    except OSError:
        outside_dir = tmp_path / "outside_dir"
        outside_dir.mkdir()
        (outside_dir / "Evil.tmdl").write_text("table Evil\n\tcolumn X\n", encoding="utf-8")
        junction_path = sym_dir / "model.SemanticModel" / "definition" / "tables"
        if os.name == "nt":
            import _winapi

            for f in junction_path.iterdir():
                f.unlink()
            junction_path.rmdir()
            _winapi.CreateJunction(str(outside_dir), str(junction_path))
        else:
            pytest.skip("symlinks unavailable in this environment")
    with pytest.raises(bridge.RustValidatePbipOutputError):
        validate_pbip_output.validar_proyecto(str(sym_dir))


def test_parity_tmdl_residual_syntax(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    missing = tmp_path / "missing_tables"
    assert validate_pbip_output._check_tmdl_residual_syntax_python(str(missing)) == []
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert validate_pbip_output.check_tmdl_residual_syntax(str(missing)) == []
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)

    tables_dir = tmp_path / "tables"
    tables_dir.mkdir()
    (tables_dir / "ignore.txt").write_text("IF x THEN 1 END\n", encoding="utf-8")
    (tables_dir / "b.tmdl").write_text(
        'table b\n\tmeasure ok = "THEN" + [END] + Foo.LOOKUP(1)\n\tmeasure bad = IIF([a], 1, 0)\n',
        encoding="utf-8",
    )
    (tables_dir / "a.tmdl").write_text(
        "table a\r\n\t/// IF [x] THEN 1 END\r\n\t/* block\r\n\tELSEIF\r\n\t*/ RUNNING_SUM(1)\r\n\tmeasure clean = 1 // CASE WHEN\r\n",
        encoding="utf-8",
        newline="\n",
    )
    expected = validate_pbip_output._check_tmdl_residual_syntax_python(str(tables_dir))
    assert expected == ["a.tmdl:5", "b.tmdl:3"]
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert validate_pbip_output.check_tmdl_residual_syntax(str(tables_dir)) == expected


def test_parity_semantic_bindings_and_unicode_normalization(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    tables_dir = tmp_path / "tables"
    tables_dir.mkdir()
    (tables_dir / "Sales.tmdl").write_text(
        "table 'Sales Data'\n\tcolumn 'Order Date'\n\tcolumn \"Region\"\n\tmeasure 'Total Sales' = 1\n\tmeasure Margin=0.5\n",
        encoding="utf-8",
    )
    pages_dir = tmp_path / "pages"
    p1 = pages_dir / "p1"
    (p1 / "visuals" / "v_ok").mkdir(parents=True)
    (p1 / "visuals" / "v_broken").mkdir(parents=True)
    (p1 / "visuals" / "v_bad_json").mkdir(parents=True)
    (p1 / "visuals" / "v_empty").mkdir(parents=True)
    (p1 / "page.json").write_text(
        json.dumps({"displayName": "Ejecución de Garantía"}), encoding="utf-8"
    )
    (p1 / "visuals" / "v_ok" / "visual.json").write_text(
        json.dumps(
            {
                "visual": {
                    "visualType": "lineChart",
                    "query": {
                        "queryState": {
                            "Category": {
                                "projections": [
                                    {
                                        "field": {
                                            "Column": {
                                                "Expression": {
                                                    "SourceRef": {"Entity": "Sales Data"}
                                                },
                                                "Property": "order date",
                                            }
                                        }
                                    }
                                ]
                            },
                            "Y": {
                                "projections": [
                                    {
                                        "field": {
                                            "Measure": {
                                                "Expression": {
                                                    "SourceRef": {"Entity": "Sales Data"}
                                                },
                                                "Property": "Total Sales",
                                            }
                                        }
                                    },
                                    {
                                        "field": {
                                            "Measure": {
                                                "Expression": {
                                                    "SourceRef": {"Entity": "Sales Data"}
                                                },
                                                "Property": "margin",
                                            }
                                        }
                                    },
                                ]
                            },
                            "Series": {
                                "projections": [
                                    {
                                        "field": {
                                            "Column": {
                                                "Expression": {
                                                    "SourceRef": {"Entity": "Sales Data"}
                                                },
                                                "Property": "REGION",
                                            }
                                        }
                                    }
                                ]
                            },
                        }
                    },
                }
            }
        ),
        encoding="utf-8",
    )
    (p1 / "visuals" / "v_broken" / "visual.json").write_text(
        json.dumps(
            {
                "visual": {
                    "visualType": "columnChart",
                    "query": {
                        "queryState": {
                            "Series": {
                                "projections": [
                                    {
                                        "field": {
                                            "Aggregation": {
                                                "Expression": {
                                                    "Column": {
                                                        "Expression": {
                                                            "SourceRef": {"Entity": "Sales Data"}
                                                        },
                                                        "Property": "NoSuchCol",
                                                    }
                                                }
                                            }
                                        }
                                    }
                                ]
                            }
                        }
                    },
                }
            }
        ),
        encoding="utf-8",
    )
    (p1 / "visuals" / "v_bad_json" / "visual.json").write_text("{broken", encoding="utf-8")
    (p1 / "visuals" / "v_empty" / "visual.json").write_text(
        json.dumps({"visual": {"visualType": "card", "query": {"queryState": {}}}}),
        encoding="utf-8",
    )

    expected = validate_pbip_output._check_semantic_bindings_python(
        str(pages_dir), str(tables_dir), {"ejecuciondegarantia"}
    )
    assert expected == (["BINDING_ROTO_1", "ROL_INVALIDO_SERIES_1"], ["Ejecución de Garantía"])
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    actual = validate_pbip_output.check_semantic_bindings(
        str(pages_dir), str(tables_dir), {"ejecuciondegarantia"}
    )
    assert actual == expected


def test_parity_project_error_branches_and_contracts(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    _assert_project_parity(monkeypatch, str(tmp_path / "does_not_exist"))

    no_pbip = tmp_path / "no_pbip"
    no_pbip.mkdir()
    _assert_project_parity(monkeypatch, str(no_pbip))

    no_report = tmp_path / "no_report"
    no_report.mkdir()
    (no_report / "a.pbip").write_text("{}", encoding="utf-8")
    _assert_project_parity(monkeypatch, str(no_report))

    no_semantic = tmp_path / "no_semantic"
    (no_semantic / "r.Report").mkdir(parents=True)
    (no_semantic / "a.pbip").write_text("{bad", encoding="utf-8")
    _assert_project_parity(monkeypatch, str(no_semantic))

    no_pages_dir = tmp_path / "no_pages_dir"
    (no_pages_dir / "r.Report").mkdir(parents=True)
    (no_pages_dir / "m.SemanticModel").mkdir(parents=True)
    (no_pages_dir / "a.pbip").write_text("{}", encoding="utf-8")
    _assert_project_parity(monkeypatch, str(no_pages_dir))

    pocas_paginas = _write_project(tmp_path / "pocas_paginas", pages={})
    _assert_project_parity(monkeypatch, str(pocas_paginas))

    pocos_visuales = _write_project(
        tmp_path / "pocos_visuales",
        pages={"p1": {"display_name": "P1", "visuals": {"v1": "{bad"}}},
    )
    _assert_project_parity(monkeypatch, str(pocos_visuales))

    warn_only = _write_project(
        tmp_path / "warn_only",
        tables={"t.tmdl": "table t\n\tcolumn c\n"},
        pages={
            "p1": {"display_name": "P1", "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'}},
            "p2": {"page_json": None, "visuals": {}},
        },
        write_pages_json=False,
    )
    r_warn = _assert_project_parity(monkeypatch, str(warn_only))
    assert r_warn["exito"] is True
    assert "SIN_PAGES_JSON" in r_warn["errores"]

    contract = _write_project(
        tmp_path / "contract",
        tables={"t.tmdl": "table t\n\tcolumn c\n"},
        pages={
            "p1": {
                "display_name": "1.0 AR | Resumen",
                "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'},
            },
            "p2": {
                "display_name": "Extra Sheet",
                "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'},
            },
        },
    )
    r_contract = _assert_project_parity(
        monkeypatch,
        str(contract / "project.pbip"),
        expected_pages=["1.0 AR | Resumen", "2. Missing"],
        expected_empty_pages=["1.0 AR | Resumen"],
    )
    assert r_contract["exito"] is False
    assert r_contract["faltantes"] == ["2. Missing"]
    assert r_contract["extras"] == ["Extra Sheet"]

    bim_only = _write_project(
        tmp_path / "bim_only",
        tables={},
        pages={
            "p1": {"display_name": "P1", "visuals": {"v1": '{"visual":{"visualType":"textbox"}}'}}
        },
    )
    tables_dir = bim_only / "model.SemanticModel" / "definition" / "tables"
    tables_dir.rmdir()
    (bim_only / "model.SemanticModel" / "model.bim").write_text("{}", encoding="utf-8")
    r_bim = _assert_project_parity(monkeypatch, str(bim_only), expected_pages=[])
    assert r_bim["exito"] is True
    assert r_bim["extras"] == ["P1"]
