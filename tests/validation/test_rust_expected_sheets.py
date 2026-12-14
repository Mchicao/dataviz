from __future__ import annotations

import json
import logging
import os
import zipfile
from pathlib import Path
from typing import Any

import pytest

from core.validation import expected_sheets
from core.validation import rust_expected_sheets as bridge

ROOT = Path(__file__).resolve().parents[2]
BINARY = bridge._default_binary()
LOGGER = "core.validation.rust_expected_sheets"

WORKBOOK_XML = "".join(
    [
        "<?xml version='1.0' encoding='utf-8'?>",
        "<workbook>",
        "<worksheets>",
        "<worksheet name='1.0 Ventas | Resumen'><table/></worksheet>",
        "<worksheet name='2. Regional | Pedidos'><table/></worksheet>",
        "<worksheet name='Hoja Oculta Attr' hidden='true'><table/></worksheet>",
        "<worksheet name='Hoja Oculta Window'><table/></worksheet>",
        "<worksheet name='tooltip_detalle'><table/></worksheet>",
        "<worksheet name='Tooltip: Resumen'><table/></worksheet>",
        "<worksheet name='TOOLTIP_MAYUS'><table/></worksheet>",
        "<worksheet name='__internal_helper'><table/></worksheet>",
        "<worksheet name=''><table/></worksheet>",
        "</worksheets>",
        "<dashboards>",
        "<dashboard name='Panel Secundario'>",
        "<zones><zone name='1.0 Ventas | Resumen'/></zones>",
        "</dashboard>",
        "<dashboard name='Panel Principal'>",
        "<zones>",
        "<zone type-v2='filter' name='2. Regional | Pedidos'/>",
        "<zone type='title' name='2. Regional | Pedidos'/>",
        "</zones>",
        "</dashboard>",
        "<dashboard name='Sin Zonas'/>",
        "<dashboard name='Dashboard Oculto' hidden='true'><zones/></dashboard>",
        "<dashboard name='Dashboard Oculto Window'><zones/></dashboard>",
        "<dashboard><zones/></dashboard>",
        "</dashboards>",
        "<windows>",
        "<window class='dashboard' name='Panel Principal'/>",
        "<window class='dashboard' name='Panel Secundario'/>",
        "<window class='dashboard' name='Dashboard Oculto Window' hidden='true'/>",
        "<window class='worksheet' name='Hoja Oculta Window' hidden='true'/>",
        "</windows>",
        "</workbook>",
    ]
)


@pytest.fixture(autouse=True)
def reset_bridge_env(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build rust/expected-sheets release binary first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _write_twb(tmp_path: Path, xml: str, name: str = "case.twb", raw: bytes | None = None) -> Path:
    path = tmp_path / name
    if path.suffix.lower() == ".twbx":
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("nested/sub/ignored.twb", "<workbook/>")
            archive.writestr("Main.twb", xml)
        return path
    path.write_bytes(raw if raw is not None else xml.encode("utf-8"))
    return path


def test_three_mode_parity_normalization_missing_extras_and_override(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    samples = [
        "",
        "   ",
        "1.0 Ventas | Resumen",
        "8. Ops | Revisión Pendiente",
        "12. Ops | Ejecución de Garantía",
        "28. Ops | Sincronización de Socios",
        "Cafe\u0301  . |  Crème\tFinal",
    ]
    created: list[Any] = [
        None,
        "",
        "10 ventas resumen",
        "8 ops | revision pendiente",
        "Hoja Extra 1",
        "Hoja Extra 2",
    ]
    custom_expected = [
        "1.0 Ventas | Resumen",
        "8. Ops | Revisión Pendiente",
        "12. Ops | Ejecución de Garantía",
    ]
    monkeypatch.setattr(expected_sheets, "HOJAS_ESPERADAS", custom_expected)

    results_by_mode: dict[str, dict[str, Any]] = {}
    for mode in ("python", "shadow", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        with caplog.at_level(logging.INFO, logger=LOGGER):
            norm_out = [expected_sheets.normalizar(s) for s in samples]
            faltantes_out = expected_sheets.obtener_hojas_faltantes(created)
            extras_out = expected_sheets.obtener_hojas_extras(created)
        results_by_mode[mode] = {
            "norm": norm_out,
            "faltantes": faltantes_out,
            "extras": extras_out,
        }

    assert results_by_mode["python"] == results_by_mode["shadow"] == results_by_mode["rust"]
    assert results_by_mode["rust"]["faltantes"] == ["12. Ops | Ejecución de Garantía"]
    assert results_by_mode["rust"]["extras"] == ["Hoja Extra 1", "Hoja Extra 2"]

    override_file = tmp_path / "hojas_esperadas.local.json"
    monkeypatch.setattr(expected_sheets, "_override_path", lambda: override_file)
    for payload, expected in (
        (None, list(expected_sheets._HOJAS_GENERICAS)),
        ('["Hoja Uno", "Hoja Dos"]', ["Hoja Uno", "Hoja Dos"]),
        ("[]", list(expected_sheets._HOJAS_GENERICAS)),
        ('["Valida", 123]', list(expected_sheets._HOJAS_GENERICAS)),
        ("{broken json", list(expected_sheets._HOJAS_GENERICAS)),
    ):
        if payload is None:
            override_file.unlink(missing_ok=True)
        else:
            override_file.write_text(payload, encoding="utf-8")
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            assert expected_sheets._cargar_hojas() == expected


def test_twb_and_twbx_extraction_and_filtering_edge_cases_parity(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    twb_path = _write_twb(tmp_path, WORKBOOK_XML, name="workbook.twb")
    twbx_path = _write_twb(tmp_path, WORKBOOK_XML, name="workbook.twbx")
    expected = [
        "Panel Principal",
        "Panel Secundario",
        "Dashboard Sin Nombre",
        "2. Regional | Pedidos",
    ]
    for artifact in (twb_path, twbx_path):
        for mode in ("python", "shadow", "rust"):
            monkeypatch.setenv(bridge.MODE_ENV, mode)
            assert expected_sheets.extraer_hojas_esperadas(artifact) == expected


def test_xml_dtd_malformed_encoding_and_symlink_input_protections(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    with pytest.raises(FileNotFoundError):
        expected_sheets.extraer_hojas_esperadas(tmp_path / "missing.twb")

    bad_suffix = tmp_path / "notes.txt"
    bad_suffix.write_text("<workbook/>", encoding="utf-8")
    with pytest.raises(bridge.RustExpectedSheetsError):
        expected_sheets.extraer_hojas_esperadas(bad_suffix)

    dtd_twb = _write_twb(
        tmp_path,
        "<!DOCTYPE workbook [<!ENTITY x '1'>]><workbook/>",
        name="dtd.twb",
    )
    malformed_twb = _write_twb(tmp_path, "<workbook><worksheets>", name="malformed.twb")
    wrong_root = _write_twb(tmp_path, "<notworkbook/>", name="wrong_root.twb")
    utf16_twb = _write_twb(
        tmp_path,
        "",
        name="utf16.twb",
        raw="<workbook/>".encode("utf-16"),
    )
    latin1_twb = _write_twb(
        tmp_path,
        "",
        name="latin1.twb",
        raw="<?xml version='1.0' encoding='ISO-8859-1'?><workbook name='\u00e9'/>".encode(
            "latin-1"
        ),
    )
    control_twb = _write_twb(tmp_path, "<workbook>\x01</workbook>", name="control.twb")

    for invalid_path in (
        dtd_twb,
        malformed_twb,
        wrong_root,
        utf16_twb,
        latin1_twb,
        control_twb,
    ):
        with pytest.raises(bridge.RustExpectedSheetsError):
            expected_sheets.extraer_hojas_esperadas(invalid_path)

    empty_twbx = tmp_path / "empty.twbx"
    with zipfile.ZipFile(empty_twbx, "w") as archive:
        archive.writestr("extract.hyper", b"data")
    with pytest.raises(bridge.RustExpectedSheetsError, match="TWBX sin workbook TWB"):
        expected_sheets.extraer_hojas_esperadas(empty_twbx)

    escape_twbx = tmp_path / "escape.twbx"
    with zipfile.ZipFile(escape_twbx, "w") as archive:
        archive.writestr("../escape.twb", "<workbook/>")
    with pytest.raises(bridge.RustExpectedSheetsError):
        expected_sheets.extraer_hojas_esperadas(escape_twbx)

    target_dir = tmp_path / "real_dir"
    target_dir.mkdir()
    real_twb = _write_twb(target_dir, WORKBOOK_XML, name="real.twb")
    real_override = target_dir / "override.json"
    real_override.write_text('["Hoja"]', encoding="utf-8")
    link_dir = tmp_path / "linked_dir"
    created_link = False
    try:
        os.symlink(target_dir, link_dir, target_is_directory=True)
        created_link = True
    except OSError:
        if os.name == "nt":
            import _winapi

            _winapi.CreateJunction(str(target_dir), str(link_dir))
            created_link = True
    if created_link:
        with pytest.raises(bridge.RustExpectedSheetsError):
            expected_sheets.extraer_hojas_esperadas(link_dir / real_twb.name)
        with pytest.raises(bridge.RustExpectedSheetsError):
            bridge.cargar_hojas_native(link_dir / real_override.name)


def test_json_response_and_budget_rejections(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    for bad_raw in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.expected_sheets.v1","status":"ok","normalizado":"a","normalizado":"b"}',
        b'{"protocol":"dataviz.expected_sheets.v1","status":"ok","num":NaN}',
        b'{"protocol":"dataviz.expected_sheets.v1","status":"ok","num":Infinity}',
        b'{"protocol":"dataviz.expected_sheets.v1","status":"ok","num":1e999}',
        b'{"protocol":"wrong.v1","status":"ok","normalizado":"a"}',
        b'{"protocol":"dataviz.expected_sheets.v1","status":"rejected","reason":"bad_input"}',
        b'{"protocol":"dataviz.expected_sheets.v1","status":"unknown"}',
        b"[" * 40 + b"]" * 40,
    ):
        with pytest.raises(bridge.RustExpectedSheetsError):
            bridge.parse_response(bad_raw)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    bad_arg: Any = 123
    with pytest.raises(bridge.RustExpectedSheetsError):
        bridge.normalizar_native(bad_arg)

    with pytest.raises(bridge.RustExpectedSheetsError):
        expected_sheets.obtener_hojas_faltantes(bad_arg)

    with pytest.raises(bridge.RustExpectedSheetsError):
        expected_sheets.obtener_hojas_faltantes([123])

    twb = _write_twb(tmp_path, WORKBOOK_XML)
    for attr in ("MAX_XML_BYTES", "MAX_REQUEST_BYTES", "MAX_RESPONSE_BYTES"):
        with monkeypatch.context() as ctx:
            ctx.setattr(bridge, attr, 16)
            with pytest.raises(bridge.RustExpectedSheetsError):
                expected_sheets.extraer_hojas_esperadas(twb)

    override_file = tmp_path / "big_override.json"
    override_file.write_text(json.dumps(["Hoja Largo"] * 20), encoding="utf-8")
    with monkeypatch.context() as ctx:
        ctx.setattr(bridge, "MAX_FILE_BYTES", 8)
        with pytest.raises(bridge.RustExpectedSheetsError):
            bridge.cargar_hojas_native(override_file)


def test_shadow_mode_status_logging_and_privacy(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    secret_name = "Confidencial_Secret_Sheet_99"

    with caplog.at_level(logging.INFO, logger=LOGGER):
        out = expected_sheets.normalizar(secret_name)
    assert out == "confidencial_secret_sheet_99"
    assert caplog.messages == ["rust_expected_sheets status=match"]
    assert secret_name not in caplog.text

    caplog.clear()
    monkeypatch.setattr(bridge, "normalizar_native", lambda _s: "different")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        out = expected_sheets.normalizar(secret_name)
    assert out == "confidencial_secret_sheet_99"
    assert caplog.messages == ["rust_expected_sheets status=mismatch"]
    assert secret_name not in caplog.text

    caplog.clear()
    monkeypatch.setattr(
        bridge,
        "normalizar_native",
        lambda _s: (_ for _ in ()).throw(bridge.RustExpectedSheetsError("failed")),
    )
    with caplog.at_level(logging.INFO, logger=LOGGER):
        out = expected_sheets.normalizar(secret_name)
    assert out == "confidencial_secret_sheet_99"
    assert caplog.messages == ["rust_expected_sheets status=rejected"]

    caplog.clear()
    monkeypatch.setattr(
        expected_sheets,
        "_normalizar_python",
        lambda _s: (_ for _ in ()).throw(RuntimeError("oracle error")),
    )
    with caplog.at_level(logging.INFO, logger=LOGGER):
        with pytest.raises(RuntimeError, match="oracle error"):
            expected_sheets.normalizar(secret_name)
    assert caplog.messages == ["rust_expected_sheets status=python_error"]
