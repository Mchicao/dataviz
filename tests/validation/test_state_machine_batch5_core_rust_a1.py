from __future__ import annotations

import io
import json
import logging
import os
import subprocess
import time
import zipfile
from pathlib import Path
from typing import Any

import pytest

from core import rust_dax_converter as dax_bridge
from core import rust_twbx_extractor as twbx_bridge
from core.compilers import tableau_formula
from core.compilers.pbip import rust_tmdl as tmdl_bridge
from core.compilers.pbip.tmdl import render_table_tmdl
from core.compilers.powerbi import rust_compiler as pbi_compiler_bridge
from core.compilers.powerbi.compiler import compile_powerbi_render_plan
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import DataType, Entity, Expression, Field, Metric, Parameter
from core.dax_converter import convert_tableau_to_dax
from core.importers.powerbi import importer as pbi_importer
from core.importers.powerbi import rust_engine as pbi_import_bridge
from core.importers.powerbi.tmdl_reader import parse_tmdl
from core.rust_binary import workspace_binary
from core.security import credential_safety
from core.security import rust_credential_safety as cred_bridge
from core.twbx_extractor import TWBXExtractor
from tests.importers.test_powerbi_source_ast import _build_pbip_project, _pbip_page

ROOT = Path(__file__).resolve().parents[2]
EXE = ".exe" if os.name == "nt" else ""
POWERBI_COMPILER_BIN = (
    workspace_binary("dataviz-powerbi-compiler")
)
PBIR_IMPORTER_BIN = workspace_binary("import")
TWBX_EXTRACTOR_BIN = workspace_binary("dataviz-twbx-extractor")
TABLEAU_FORMULA_BIN = workspace_binary("dataviz-tableau-formula")
DAX_CONVERTER_BIN = workspace_binary("dataviz-dax-converter")
PBIP_TMDL_BIN = workspace_binary("dataviz-pbip-tmdl")
CREDENTIAL_SAFETY_BIN = (
    workspace_binary("dataviz-credential-safety")
)


def _create_dir_link(link: Path, target: Path) -> bool:
    try:
        os.symlink(target, link, target_is_directory=True)
        return True
    except OSError:
        if os.name == "nt":
            import _winapi

            _winapi.CreateJunction(str(target), str(link))
            return True
    return False


def _make_zip_bytes(members: list[tuple[str, bytes]]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name, data in members:
            zf.writestr(name, data)
    return buf.getvalue()


def _column(entity: str, prop: str) -> dict[str, Any]:
    return {"Column": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": prop}}


def _pbir_project_with_filters(
    tmp_path: Path,
    *,
    page_filters: list[dict[str, Any]] | None = None,
    report_filters: list[dict[str, Any]] | None = None,
) -> Path:
    root = _build_pbip_project(tmp_path)
    sales_tmdl = root / "Sales.SemanticModel" / "definition" / "tables" / "Sales.tmdl"
    sales_text = sales_tmdl.read_text(encoding="utf-8")
    if "column CustomerKey" not in sales_text:
        sales_tmdl.write_text(
            sales_text + "\n\tcolumn CustomerKey\n\t\tdataType: int64\n",
            encoding="utf-8",
        )
    page_dir, _ = _pbip_page(root)
    visual_dir = page_dir / "visuals" / "00000000-0000-0000-0000-000000000011"
    visual_dir.mkdir(parents=True, exist_ok=True)
    (visual_dir / "visual.json").write_text(
        json.dumps(
            {
                "visual": {
                    "visualType": "clusteredBarChart",
                    "query": {
                        "queryState": {
                            "Category": {"projections": [{"field": _column("Customer", "Region")}]},
                        }
                    },
                }
            }
        ),
        encoding="utf-8",
    )
    if page_filters is not None:
        page_json_path = page_dir / "page.json"
        page_data = json.loads(page_json_path.read_text(encoding="utf-8"))
        page_data.pop("filters", None)
        page_data["filterConfig"] = {"filters": page_filters}
        page_json_path.write_text(json.dumps(page_data), encoding="utf-8")
    if report_filters is not None:
        report_json_path = root / "Sales.Report" / "definition" / "report.json"
        report_data = json.loads(report_json_path.read_text(encoding="utf-8"))
        report_data["filterConfig"] = {"filters": report_filters}
        report_json_path.write_text(json.dumps(report_data), encoding="utf-8")
    return root


def test_f1_multibyte_utf8_unquoted_literal_parity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert POWERBI_COMPILER_BIN.is_file()
    monkeypatch.setenv(pbi_compiler_bridge.BINARY_ENV, str(POWERBI_COMPILER_BIN))
    page_filters = [
        {
            "name": "CafeFilter",
            "displayName": "Café filter",
            "field": _column("Customer", "Region"),
            "type": "Advanced",
            "filter": {
                "Version": 2,
                "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
                "Where": [
                    {
                        "Condition": {
                            "Comparison": {
                                "ComparisonKind": 0,
                                "Left": {
                                    "Column": {
                                        "Expression": {"SourceRef": {"Source": "f"}},
                                        "Property": "Region",
                                    }
                                },
                                "Right": {"Literal": {"Value": "Café"}},
                            }
                        }
                    }
                ],
            },
        }
    ]
    root = _pbir_project_with_filters(tmp_path, page_filters=page_filters)
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
    ast = pbi_importer.import_powerbi(root)

    results = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(pbi_compiler_bridge.MODE_ENV, mode)
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=pbi_compiler_bridge.__name__):
            results[mode] = compile_powerbi_render_plan(ast)
        if mode == "shadow":
            assert caplog.messages == ["rust_powerbi_compiler status=match"]

    assert pbi_compiler_bridge._equivalent(results["rust"], results["python"])
    assert pbi_compiler_bridge._equivalent(results["shadow"], results["python"])
    condition = results["rust"].interaction_ir.pages[0].filters[0]
    assert condition.operator.value == "equals"
    assert condition.values == ("Café",)


def test_core25_multi_clause_where_conjunction_and_partial_rejection_parity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert POWERBI_COMPILER_BIN.is_file()
    monkeypatch.setenv(pbi_compiler_bridge.BINARY_ENV, str(POWERBI_COMPILER_BIN))
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")

    def comp(kind: int, value: str) -> dict[str, Any]:
        return {
            "Comparison": {
                "ComparisonKind": kind,
                "Left": {
                    "Column": {
                        "Expression": {"SourceRef": {"Source": "f"}},
                        "Property": "Region",
                    }
                },
                "Right": {"Literal": {"Value": value}},
            }
        }

    conjunction_filter = {
        "name": "MultiRegion",
        "displayName": "Multi region",
        "field": _column("Customer", "Region"),
        "type": "Advanced",
        "filter": {
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
            "Where": [
                {"Condition": comp(1, "'A'")},
                {"Condition": comp(3, "'Z'")},
            ],
        },
    }
    global_conjunction = {
        "name": "GlobalMulti",
        "displayName": "Global multi",
        "field": _column("Customer", "Region"),
        "type": "Advanced",
        "filter": {
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
            "Where": [
                {
                    "Condition": {
                        "And": {
                            "Left": {"StartsWith": {"Right": {"Literal": {"Value": "'W'"}}}},
                            "Right": {
                                "Not": {"Expression": comp(0, "'West-Old'")}
                            },
                        }
                    }
                }
            ],
        },
    }
    ok_root = _pbir_project_with_filters(
        tmp_path / "ok",
        page_filters=[conjunction_filter],
        report_filters=[global_conjunction],
    )
    ok_ast = pbi_importer.import_powerbi(ok_root)
    ok_results = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(pbi_compiler_bridge.MODE_ENV, mode)
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=pbi_compiler_bridge.__name__):
            ok_results[mode] = compile_powerbi_render_plan(ok_ast)
        if mode == "shadow":
            assert caplog.messages == ["rust_powerbi_compiler status=match"]

    assert pbi_compiler_bridge._equivalent(ok_results["rust"], ok_results["python"])
    page_conds = ok_results["rust"].interaction_ir.pages[0].filters
    assert [(c.operator.value, c.values) for c in page_conds] == [
        ("greater_than", ("A",)),
        ("less_than", ("Z",)),
    ]
    assert len({c.filter_id for c in page_conds}) == 2
    global_conds = ok_results["rust"].interaction_ir.global_filters
    assert [(c.operator.value, c.values) for c in global_conds] == [
        ("starts_with", ("W",)),
        ("not_equals", ("West-Old",)),
    ]
    assert len({c.filter_id for c in global_conds}) == 2

    partial_filter = {
        "name": "PartialRegion",
        "displayName": "Partial region",
        "field": _column("Customer", "Region"),
        "type": "Advanced",
        "filter": {
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Customer", "Type": 0}],
            "Where": [
                {"Condition": comp(1, "'A'")},
                {"Condition": comp(2, "'Z'")},
            ],
        },
    }
    bad_root = _pbir_project_with_filters(tmp_path / "partial", page_filters=[partial_filter])
    bad_ast = pbi_importer.import_powerbi(bad_root)
    bad_results = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(pbi_compiler_bridge.MODE_ENV, mode)
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=pbi_compiler_bridge.__name__):
            bad_results[mode] = compile_powerbi_render_plan(bad_ast)
        if mode == "shadow":
            assert caplog.messages == ["rust_powerbi_compiler status=match"]

    assert pbi_compiler_bridge._equivalent(bad_results["rust"], bad_results["python"])
    assert bad_results["rust"].interaction_ir.pages[0].filters == ()
    assert any(
        "Partial region" in note and "raw predicate preserved" in note
        for note in bad_results["rust"].notes
    )
    visual = bad_results["rust"].presentation_ir.pages[0].visuals[0]
    assert visual.properties["query_unavailable_reason"] == "page filter has no exact query translation"
    preserved = bad_results["rust"].render_plan.body["metadata"]["raw_filters_preserved"]
    assert len(preserved) == 1
    assert len(preserved[0]["raw"]["filter"]["Where"]) == 2


def test_core05_pbip_enforces_root_containment_and_no_links_in_python_and_rust(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert PBIR_IMPORTER_BIN.is_file()
    monkeypatch.setenv(pbi_import_bridge.BINARY_ENV, str(PBIR_IMPORTER_BIN))

    outside = tmp_path / "outside_dir"
    outside.mkdir()
    (outside / "secret.txt").write_text("external-secret", encoding="utf-8")

    escape_manifest_root = _build_pbip_project(tmp_path / "escape_manifest")
    (escape_manifest_root / "Sales.pbip").write_text(
        json.dumps({"version": "1.0", "artifacts": [{"report": {"path": "../outside_dir"}}]}),
        encoding="utf-8",
    )
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
    with pytest.raises(ValueError, match="escapes project root"):
        pbi_importer.import_powerbi(escape_manifest_root)
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "rust")
    with pytest.raises(pbi_import_bridge.RustImportFailed) as rust_err:
        pbi_importer.import_powerbi(escape_manifest_root)
    assert rust_err.value.code == "unsafe_entry"

    escape_pbir_root = _build_pbip_project(tmp_path / "escape_pbir")
    (escape_pbir_root / "Sales.Report" / "definition.pbir").write_text(
        json.dumps(
            {
                "version": "4.0",
                "datasetReference": {"byPath": {"path": "../../outside_dir"}},
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
    with pytest.raises(ValueError, match="escapes project root"):
        pbi_importer.import_powerbi(escape_pbir_root)
    monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "rust")
    with pytest.raises(pbi_import_bridge.RustImportFailed) as rust_err:
        pbi_importer.import_powerbi(escape_pbir_root)
    assert rust_err.value.code == "unsafe_entry"

    linked_sibling_root = _build_pbip_project(tmp_path / "linked_sibling")
    report_link = linked_sibling_root / "External.Report"
    if _create_dir_link(report_link, outside):
        try:
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
            with pytest.raises(ValueError, match="Symlinked or junctioned"):
                pbi_importer.import_powerbi(linked_sibling_root)
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "rust")
            with pytest.raises(pbi_import_bridge.RustImportFailed) as rust_err:
                pbi_importer.import_powerbi(linked_sibling_root)
            assert rust_err.value.code == "unsafe_entry"
        finally:
            os.rmdir(report_link)

    internal_link = linked_sibling_root / "Alias.Report"
    if _create_dir_link(internal_link, linked_sibling_root / "Sales.Report"):
        try:
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
            with pytest.raises(ValueError, match="Symlinked or junctioned"):
                pbi_importer.import_powerbi(linked_sibling_root)
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "rust")
            with pytest.raises(pbi_import_bridge.RustImportFailed) as rust_err:
                pbi_importer.import_powerbi(linked_sibling_root)
            assert rust_err.value.code == "unsafe_entry"
        finally:
            os.rmdir(internal_link)

    linked_entry_root = _build_pbip_project(tmp_path / "real_project")
    project_link = tmp_path / "linked_project"
    if _create_dir_link(project_link, linked_entry_root):
        try:
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "python")
            with pytest.raises(ValueError, match="Symlinked or junctioned"):
                pbi_importer.import_powerbi(project_link)
            monkeypatch.setenv(pbi_import_bridge.ENGINE_ENV, "rust")
            with pytest.raises(ValueError, match="Symlinked or junctioned"):
                pbi_importer.import_powerbi(project_link)
            direct_proc = subprocess.run(
                [str(PBIR_IMPORTER_BIN), str(project_link), str(tmp_path)],
                capture_output=True,
                text=True,
                check=True,
            )
            direct_rust = pbi_import_bridge.parse_envelope(direct_proc.stdout.encode("utf-8"))
            assert direct_rust.document is None
            assert direct_rust.rejection == "unsafe_entry"
        finally:
            os.rmdir(project_link)


def test_core10_twbx_enforces_budgets_uniformly_for_paths_and_streams(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert TWBX_EXTRACTOR_BIN.is_file()
    monkeypatch.setenv(twbx_bridge.BINARY_ENV, str(TWBX_EXTRACTOR_BIN))

    bomb_bytes = _make_zip_bytes([("workbook.twb", b"a" * 5000)])
    bomb_path = tmp_path / "bomb.twbx"
    bomb_path.write_bytes(bomb_bytes)

    many_bytes = _make_zip_bytes(
        [
            ("workbook.twb", b"<workbook/>"),
            ("Data/a.txt", b"1"),
            ("Data/b.txt", b"2"),
        ]
    )
    many_path = tmp_path / "many.twbx"
    many_path.write_bytes(many_bytes)

    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(twbx_bridge.MODE_ENV, mode)
        for kind in ("path", "stream"):
            src_bomb: Any = bomb_path if kind == "path" else io.BytesIO(bomb_bytes)
            out_ratio = tmp_path / f"ratio_{mode}_{kind}"
            with pytest.raises(ValueError, match="Ratio de expansión anormal detectado"):
                TWBXExtractor(max_size_bytes=100_000, max_ratio=1.5).extract(src_bomb, out_ratio)
            assert not out_ratio.exists()
            if kind == "stream":
                assert not src_bomb.closed

            src_size: Any = many_path if kind == "path" else io.BytesIO(many_bytes)
            out_size = tmp_path / f"archive_size_{mode}_{kind}"
            with pytest.raises(ValueError, match="Límite de tamaño del archivo TWBX superado"):
                TWBXExtractor(max_archive_bytes=32).extract(src_size, out_size)
            assert not out_size.exists()
            if kind == "stream":
                assert not src_size.closed

            src_members: Any = many_path if kind == "path" else io.BytesIO(many_bytes)
            out_members = tmp_path / f"members_{mode}_{kind}"
            with pytest.raises(ValueError, match="Límite de miembros del archivo TWBX superado"):
                TWBXExtractor(max_members=2).extract(src_members, out_members)
            assert not out_members.exists()
            if kind == "stream":
                assert not src_members.closed

    valid_bytes = _make_zip_bytes([("workbook.twb", b"<workbook/>")])
    monkeypatch.setenv(twbx_bridge.MODE_ENV, "shadow")
    caplog.clear()
    with caplog.at_level(logging.INFO, logger=twbx_bridge.__name__):
        twb = TWBXExtractor().extract(io.BytesIO(valid_bytes), tmp_path / "ok_shadow")
    assert twb.is_file()
    assert caplog.messages == ["rust_twbx_extractor status=match"]


def _invoke_tableau_formula_worker(formula: str) -> dict[str, Any]:
    payload = json.dumps(
        {"protocol": "dataviz.tableau_formula.v1", "formula": formula}
    ).encode("utf-8")
    proc = subprocess.run(
        [str(TABLEAU_FORMULA_BIN)],
        input=payload,
        capture_output=True,
        check=True,
        timeout=5,
    )
    return json.loads(proc.stdout.decode("utf-8"))


def test_core19_scientific_notation_float_literals_and_exact_integers(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert TABLEAU_FORMULA_BIN.is_file()
    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_BINARY", str(TABLEAU_FORMULA_BIN))

    monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", "python")
    for text, expected, expected_type in (
        ("1e3", 1000.0, float),
        ("1E+2", 100.0, float),
        ("2.5E-2", 0.025, float),
        ("-3e-1", -0.3, float),
        ("42", 42, int),
        ("-7", -7, int),
    ):
        py_expr = tableau_formula.parse_tableau_formula(text)
        assert py_expr.kind == "literal"
        assert py_expr.value == expected
        assert type(py_expr.value) is expected_type

        rust_resp = _invoke_tableau_formula_worker(text)
        assert rust_resp["status"] == "ok", (text, rust_resp)
        assert rust_resp["expression"]["kind"] == "literal"
        assert rust_resp["expression"]["value"] == expected
        assert type(rust_resp["expression"]["value"]) is expected_type

    with pytest.raises(ValueError, match="not finite"):
        tableau_formula.parse_tableau_formula("1e999")
    assert _invoke_tableau_formula_worker("1e999")["status"] == "error"

    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv("DATAVIZ_TABLEAU_FORMULA_MODE", mode)
        caplog.clear()
        with caplog.at_level(logging.INFO, logger="core.compilers.rust_tableau_formula"):
            expr_sci = tableau_formula.parse_tableau_formula("2.5E-2")
            expr_int = tableau_formula.parse_tableau_formula("42")
        assert expr_sci.value == 0.025 and type(expr_sci.value) is float
        assert expr_int.value == 42 and type(expr_int.value) is int
        if mode == "shadow":
            assert caplog.messages == [
                "rust_tableau_formula status=match",
                "rust_tableau_formula status=match",
            ]


def test_core20_case_else_default_preserved_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert DAX_CONVERTER_BIN.is_file()
    monkeypatch.setenv(dax_bridge.BINARY_ENV, str(DAX_CONVERTER_BIN))

    cases = [
        ("CASE [Region] WHEN 'East' THEN 1 WHEN 'West' THEN 2 ELSE 42 END", "42"),
        ("CASE [Status] WHEN 'A' THEN [X] ELSE [Y] END", "SUM('Orders'[Y])"),
        ("CASE [Region] WHEN 'East' THEN 1 END", "BLANK()"),
    ]
    for formula, expected_default in cases:
        outputs = {}
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(dax_bridge.MODE_ENV, mode)
            caplog.clear()
            with caplog.at_level(logging.INFO, logger=dax_bridge.__name__):
                outputs[mode] = convert_tableau_to_dax(formula, table_name="Orders")
            if mode == "shadow":
                assert caplog.messages == ["rust_dax_converter status=match"]
        assert outputs["python"] is not None
        assert outputs["rust"] == outputs["python"]
        assert outputs["shadow"] == outputs["python"]
        lines = outputs["rust"].splitlines()
        assert lines[-2].strip() == expected_default
        if expected_default != "BLANK()":
            assert "BLANK()" not in outputs["rust"]


def test_core21_tmdl_quotes_apostrophes_in_measures_and_parameters(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert PBIP_TMDL_BIN.is_file()
    monkeypatch.setenv(tmdl_bridge.BINARY_ENV, str(PBIP_TMDL_BIN))

    entity = Entity(
        name="Owner's Orders",
        fields=(Field(name="Amount", data_type=DataType.DECIMAL),),
    )
    dataset = Dataset(name="Owner's Orders", columns=("Amount",), rows=({"Amount": 10.0},))
    long_expr = Expression(
        kind="func",
        name="coalesce",
        children=(
            Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", name="Amount", entity="Owner's Orders"),),
            ),
            Expression(kind="literal", value="0" * 90),
        ),
    )
    measures = [
        Metric(
            name="Owner's Sales",
            entity="Owner's Orders",
            expression=Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", name="Amount", entity="Owner's Orders"),),
            ),
        ),
        Metric(
            name="Owner's Long Metric",
            entity="Owner's Orders",
            expression=long_expr,
        ),
    ]
    parameters = [
        Parameter(
            name="Owner's Target",
            data_type=DataType.DECIMAL,
            default_value=100.0,
        )
    ]

    outputs = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(tmdl_bridge.MODE_ENV, mode)
        caplog.clear()
        with caplog.at_level(logging.INFO, logger=tmdl_bridge.__name__):
            outputs[mode] = render_table_tmdl(
                entity, dataset, measures=measures, parameters=parameters
            )
        if mode == "shadow":
            assert caplog.messages == ["rust_pbip_tmdl status=match"]

    py_text, py_notes = outputs["python"]
    rs_text, rs_notes = outputs["rust"]
    assert rs_notes == py_notes
    assert tmdl_bridge._same_tmdl(outputs["rust"], outputs["python"])
    assert "\tmeasure 'Owner''s Sales' = " in py_text
    assert "\tmeasure 'Owner''s Long Metric' = ```" in py_text
    assert (
        "\tmeasure 'Owner''s Target' = SELECTEDVALUE('_Parameter_Owner''s Target'[Value], 100.0)"
        in py_text
    )
    assert "\tmeasure 'Owner''s Sales' = " in rs_text
    assert "\tmeasure 'Owner''s Long Metric' = ```" in rs_text
    assert (
        "\tmeasure 'Owner''s Target' = SELECTEDVALUE('_Parameter_Owner''s Target'[Value], 100.0)"
        in rs_text
    )

    blocks = parse_tmdl(rs_text)
    assert len(blocks) == 1
    measure_names = [child.name for child in blocks[0].children if child.keyword == "measure"]
    assert measure_names == ["Owner's Sales", "Owner's Long Metric", "Owner's Target"]


def test_core38_credential_safety_linear_redaction_and_line_numbers(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    assert CREDENTIAL_SAFETY_BIN.is_file()
    monkeypatch.setenv(cred_bridge.BINARY_ENV, str(CREDENTIAL_SAFETY_BIN))

    count = 2500
    text = "\n".join(f"row_{idx} password=synthetic_secret_{idx}" for idx in range(1, count + 1))

    outputs: dict[str, tuple[str, credential_safety.CredentialScanReport]] = {}
    timings: dict[str, float] = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(cred_bridge.MODE_ENV, mode)
        caplog.clear()
        started = time.perf_counter()
        with caplog.at_level(logging.INFO, logger=cred_bridge.__name__):
            outputs[mode] = credential_safety.sanitize_text(text, source="bulk.txt")
        timings[mode] = time.perf_counter() - started
        if mode == "shadow":
            assert caplog.messages == ["rust_credential_safety status=match"]

    py_safe, py_report = outputs["python"]
    rs_safe, rs_report = outputs["rust"]
    assert rs_safe == py_safe
    assert rs_report == py_report
    assert py_report.redactions == count
    assert len(py_report.findings) == count
    assert py_report.findings[0].line == 1
    assert py_report.findings[-1].line == count
    assert "synthetic_secret_" not in py_safe
    assert timings["python"] < 5.0
    assert timings["rust"] < 5.0
