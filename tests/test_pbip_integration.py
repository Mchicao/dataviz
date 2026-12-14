import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

from core.interfaces.migration_types import MigrationMode, MigrationRequest
from core.pbip_manager import PBIPManager
from core.pbir_logic import verificar_formato_pbir
from core.validation import validate_pbip_output
from core.validation.validate_pbip_output import validar_proyecto


def test_validator_cli_runs_directly_with_cp1252_output(tmp_path):
    project_root = Path(__file__).resolve().parents[1]
    environment = os.environ.copy()
    environment["PYTHONIOENCODING"] = "cp1252"

    result = subprocess.run(
        [
            sys.executable,
            "core/validation/validate_pbip_output.py",
            str(tmp_path),
        ],
        cwd=project_root,
        env=environment,
        capture_output=True,
        text=True,
        encoding="cp1252",
        errors="replace",
        check=False,
    )

    assert result.returncode == 0, result.stderr
    assert "RESULTADO: FALLO" in result.stdout


def test_validator_cli_sanitizes_result_messages_for_cp1252():
    rendered = validate_pbip_output._console_safe("✅ Validación exitosa", "cp1252")

    assert rendered == "? Validación exitosa"


@pytest.fixture
def temp_workspace():
    tmpdir = tempfile.mkdtemp()
    yield tmpdir
    shutil.rmtree(tmpdir)


def test_validator_uses_report_declared_by_pbip_when_run_has_revisions(tmp_path):
    (tmp_path / "old.Report" / "definition" / "pages" / "old" / "visuals").mkdir(parents=True)
    (tmp_path / "active.Report" / "definition" / "pages" / "active" / "visuals" / "v").mkdir(
        parents=True
    )
    (tmp_path / "model.SemanticModel" / "definition" / "tables").mkdir(parents=True)
    (tmp_path / "old.Report" / "definition" / "pages" / "old" / "page.json").write_text(
        '{"displayName":"Old"}', encoding="utf-8"
    )
    (tmp_path / "active.Report" / "definition" / "pages" / "active" / "page.json").write_text(
        '{"displayName":"Active"}', encoding="utf-8"
    )
    (
        tmp_path
        / "active.Report"
        / "definition"
        / "pages"
        / "active"
        / "visuals"
        / "v"
        / "visual.json"
    ).write_text('{"visual":{"visualType":"textbox"}}', encoding="utf-8")
    (tmp_path / "model.SemanticModel" / "definition" / "tables" / "t.tmdl").write_text(
        "table t\\n", encoding="utf-8"
    )
    (tmp_path / "current.pbip").write_text(
        '{"artifacts":[{"report":{"path":"active.Report"}}]}', encoding="utf-8"
    )

    result = validar_proyecto(str(tmp_path / "current.pbip"), expected_pages=["Active"])

    assert result["total_creadas"] == 1
    assert result["faltantes"] == []


def test_validator_rejects_aggregated_series_projection(tmp_path):
    visuals = tmp_path / "report.Report" / "definition" / "pages" / "page" / "visuals" / "chart"
    visuals.mkdir(parents=True)
    tables = tmp_path / "model.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "orders.tmdl").write_text("table orders\n\tcolumn category\n", encoding="utf-8")
    (tmp_path / "report.Report" / "definition" / "pages" / "pages.json").write_text(
        '{"pageOrder":["page"]}', encoding="utf-8"
    )
    (tmp_path / "report.Report" / "definition" / "pages" / "page" / "page.json").write_text(
        '{"displayName":"Page"}', encoding="utf-8"
    )
    (visuals / "visual.json").write_text(
        '{"visual":{"visualType":"columnChart","query":{"queryState":{"Series":{"projections":[{"field":{"Aggregation":{}}}]}}}}}',
        encoding="utf-8",
    )
    (tmp_path / "project.pbip").write_text(
        '{"artifacts":[{"report":{"path":"report.Report"}}]}', encoding="utf-8"
    )

    result = validar_proyecto(str(tmp_path / "project.pbip"), expected_pages=["Page"])

    assert "ROL_INVALIDO_SERIES_1" in result["errores"]
    assert not result["exito"]


def test_validator_rejects_active_tableau_syntax_in_tmdl(tmp_path):
    visuals = tmp_path / "report.Report" / "definition" / "pages" / "page" / "visuals" / "text"
    visuals.mkdir(parents=True)
    tables = tmp_path / "model.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "orders.tmdl").write_text(
        "table orders\n\tmeasure bad =\n\t\tIF [Value] > 0 THEN 1 ELSE 0 END\n",
        encoding="utf-8",
    )
    (tmp_path / "report.Report" / "definition" / "pages" / "pages.json").write_text(
        '{"pageOrder":["page"]}', encoding="utf-8"
    )
    (tmp_path / "report.Report" / "definition" / "pages" / "page" / "page.json").write_text(
        '{"displayName":"Page"}', encoding="utf-8"
    )
    (visuals / "visual.json").write_text('{"visual":{"visualType":"textbox"}}', encoding="utf-8")
    (tmp_path / "project.pbip").write_text(
        '{"artifacts":[{"report":{"path":"report.Report"}}]}', encoding="utf-8"
    )

    result = validar_proyecto(str(tmp_path / "project.pbip"), expected_pages=["Page"])

    assert "DAX_TABLEAU_RESIDUAL_1" in result["errores"]
    assert not result["exito"]


def test_validator_ignores_tableau_syntax_inside_tmdl_comments(tmp_path):
    visuals = tmp_path / "report.Report" / "definition" / "pages" / "page" / "visuals" / "text"
    visuals.mkdir(parents=True)
    tables = tmp_path / "model.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "orders.tmdl").write_text(
        "table orders\n\t/// IF [Value] > 0 THEN 1 ELSE 0 END\n\tmeasure good = 1\n",
        encoding="utf-8",
    )
    (tmp_path / "report.Report" / "definition" / "pages" / "pages.json").write_text(
        '{"pageOrder":["page"]}', encoding="utf-8"
    )
    (tmp_path / "report.Report" / "definition" / "pages" / "page" / "page.json").write_text(
        '{"displayName":"Page"}', encoding="utf-8"
    )
    (visuals / "visual.json").write_text('{"visual":{"visualType":"textbox"}}', encoding="utf-8")
    (tmp_path / "project.pbip").write_text(
        '{"artifacts":[{"report":{"path":"report.Report"}}]}', encoding="utf-8"
    )

    result = validar_proyecto(str(tmp_path / "project.pbip"), expected_pages=["Page"])

    assert not any(error.startswith("DAX_TABLEAU_RESIDUAL_") for error in result["errores"])
    assert result["exito"]


def test_pbirs_mode_generates_report_json(temp_workspace):
    project_name = "TestProjectPBIRS"
    source = os.path.join(temp_workspace, "test.twb")
    with open(source, "w", encoding="utf-8") as f:
        f.write("<workbook/>")
    manager = PBIPManager(
        MigrationRequest(
            project_name=project_name,
            source_file=source,
            output_dir=temp_workspace,
            mode=MigrationMode.PBIRS,
        )
    )

    manager.create_structure()

    tableau_xml = source
    with open(tableau_xml, "w") as f:
        f.write(
            '<workbook><datasources><datasource caption="DS1" name="federated.1"/></datasources><worksheets><worksheet name="Sheet1"><table/></worksheet></worksheets></workbook>'
        )

    manager.generate_report_visuals(tableau_xml)

    report_folder = os.path.join(temp_workspace, f"{project_name}.Report")

    assert os.path.exists(os.path.join(report_folder, "report.json")), "Debe existir report.json"

    pages_dir = os.path.join(report_folder, "definition", "pages")
    assert not os.path.exists(pages_dir), (
        "No debe existir estructura PBIR (definition/pages) en modo PBIRS"
    )


def test_pbir_mode_generates_page_folders(temp_workspace):
    project_name = "TestProjectPBIR"
    source = os.path.join(temp_workspace, "test.twb")
    with open(source, "w", encoding="utf-8") as f:
        f.write("<workbook/>")
    manager = PBIPManager(
        MigrationRequest(
            project_name=project_name,
            source_file=source,
            output_dir=temp_workspace,
            mode=MigrationMode.PBIR,
        )
    )

    manager.create_structure()

    worksheets_data = [
        {
            "Nombre": "Dashboard Ventas",
            "Nombre_Hoja": "Dashboard Ventas",
            "Tipo_Visual": "bar",
            "Campos_Filas": ["Region"],
            "Campos_Columnas": [],
            "Campos_Medidas": ["Ventas"],
            "Fuente_Datos": "Extract",
        },
        {
            "Nombre": "Detalle Tabla",
            "Nombre_Hoja": "Detalle Tabla",
            "Tipo_Visual": "text",
            "Campos_Filas": ["Cliente"],
            "Campos_Columnas": [],
            "Campos_Medidas": ["Ventas"],
            "Fuente_Datos": "Extract",
        },
    ]

    manager.generate_report_visuals("dummy.twb", worksheets_data=worksheets_data)

    report_folder = os.path.join(temp_workspace, f"{project_name}.Report")
    pages_dir = os.path.join(report_folder, "definition", "pages")

    assert VERIFICAR_FORMATO_PBIR_PATCHED(report_folder), "Debe ser reconocido como formato PBIR"
    assert os.path.exists(pages_dir), "Debe existir carpeta definition/pages"

    subdirs = [d for d in os.listdir(pages_dir) if os.path.isdir(os.path.join(pages_dir, d))]
    assert len(subdirs) >= 2, "Deben existir al menos 2 carpetas de páginas"

    page_1 = subdirs[0]
    visuals_dir = os.path.join(pages_dir, page_1, "visuals")
    assert os.path.exists(visuals_dir), "Debe existir carpeta visuals dentro de la página"

    visuals = os.listdir(visuals_dir)
    assert not visuals, "Sin modelo materializado no deben emitirse visuales vacíos"


def VERIFICAR_FORMATO_PBIR_PATCHED(report_folder):
    return verificar_formato_pbir(report_folder)


def _write_minimal_pbip(
    tmp_path: Path,
    display_name: str = "Page",
    page_folder: str = "page",
    visuals: dict[str, str] | None = None,
) -> Path:
    pages_root = tmp_path / "report.Report" / "definition" / "pages"
    visuals_root = pages_root / page_folder / "visuals"
    visuals_root.mkdir(parents=True)
    tables = tmp_path / "model.SemanticModel" / "definition" / "tables"
    tables.mkdir(parents=True)
    (tables / "orders.tmdl").write_text("table orders\n\tcolumn category\n", encoding="utf-8")
    (pages_root / "pages.json").write_text(json.dumps({"pageOrder": [page_folder]}), encoding="utf-8")
    (pages_root / page_folder / "page.json").write_text(
        json.dumps({"displayName": display_name}), encoding="utf-8"
    )
    for name, content in (visuals or {}).items():
        target_dir = visuals_root / name
        target_dir.mkdir(parents=True, exist_ok=True)
        (target_dir / "visual.json").write_text(content, encoding="utf-8")
    (tmp_path / "project.pbip").write_text(
        json.dumps({"artifacts": [{"report": {"path": "report.Report"}}]}), encoding="utf-8"
    )
    return tmp_path / "project.pbip"


def test_validator_default_marks_empty_visual_as_critical(tmp_path):
    pbip = _write_minimal_pbip(
        tmp_path,
        display_name="Instrucciones",
        visuals={"v": '{"visual":{"visualType":"columnChart","query":{"queryState":{}}}}'},
    )

    result = validar_proyecto(str(pbip))

    assert "VISUAL_VACIO_1" in result["errores"]
    assert not result["exito"]


def test_validator_expected_empty_page_suppresses_visual_vacio(tmp_path):
    pbip = _write_minimal_pbip(
        tmp_path,
        display_name="Instrucciones",
        visuals={"v": '{"visual":{"visualType":"columnChart","query":{"queryState":{}}}}'},
    )

    result = validar_proyecto(str(pbip), expected_empty_pages=["Instrucciones"])

    assert not any(error.startswith("VISUAL_VACIO_") for error in result["errores"])
    assert result["paginas_vacias_esperadas"] == ["Instrucciones"]
    assert result["exito"]


def test_validator_expected_empty_page_with_broken_binding_still_errors(tmp_path):
    broken = json.dumps(
        {
            "visual": {
                "visualType": "columnChart",
                "query": {
                    "queryState": {
                        "Y": {
                            "projections": [
                                {
                                    "field": {
                                        "Column": {
                                            "Expression": {"SourceRef": {"Entity": "orders"}},
                                            "Property": "missing",
                                        }
                                    }
                                }
                            ]
                        }
                    }
                },
            }
        }
    )
    empty = '{"visual":{"visualType":"columnChart","query":{"queryState":{}}}}'
    pbip = _write_minimal_pbip(
        tmp_path,
        display_name="Instrucciones",
        visuals={"broken": broken, "empty": empty},
    )

    result = validar_proyecto(str(pbip), expected_empty_pages=["Instrucciones"])

    assert "BINDING_ROTO_1" in result["errores"]
    assert not any(error.startswith("VISUAL_VACIO_") for error in result["errores"])
    assert "Instrucciones" in result["paginas_vacias_esperadas"]
    assert not result["exito"]
