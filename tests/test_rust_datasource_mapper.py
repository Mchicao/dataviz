from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from core import datasource_mapper
from core import rust_datasource_mapper as bridge
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parent.parent
BINARY = workspace_binary("dataviz-datasource-mapper")
LOGGER = "core.rust_datasource_mapper"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release datasource-mapper worker first"
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _assert_all_modes(
    monkeypatch: pytest.MonkeyPatch,
    fn: Any,
    oracle: Any,
    *args: Any,
    check_shadow: bool = False,
) -> Any:
    expected = oracle(*args)
    if check_shadow:
        monkeypatch.setenv(bridge.MODE_ENV, "shadow")
        assert bridge._same(fn(*args), expected)

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    native = fn(*args)
    assert bridge._same(native, expected), (native, expected)

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    return expected


def test_redshift_extraction_parity_and_edge_cases(monkeypatch: pytest.MonkeyPatch) -> None:
    cases: list[dict[str, Any]] = [
        {"Nombre_Tabla_Redshift": "[public].[sales_fact]"},
        {"Nombre_Tabla_Redshift": "[Orders$]"},
        {"Nombre_Tabla_Redshift": "[Extract].[Data]"},
        {"Nombre_Tabla_Redshift": "", "tablas": [{"tipo": "join", "nombre": "a"}, {"tipo": "table", "nombre": "[dw].[customers]"}]},
        {"Nombre_Tabla_Redshift": None, "tablas": [{"tipo": "table", "nombre": "Extract_1"}]},
        {"Nombre_Tabla_Redshift": None, "tablas": [{"tipo": "view", "nombre": "v1"}]},
        {"Nombre_Tabla_Redshift": None, "tablas": [{"tipo": "table"}]},
        {},
    ]
    for ds in cases:
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.extraer_tabla_redshift_de_datasource,
            datasource_mapper._extraer_tabla_redshift_de_datasource_python,
            ds,
        )

    assert (
        datasource_mapper.extraer_tabla_redshift_de_datasource(
            {"Nombre_Tabla_Redshift": "[analytics].[orders]"}
        )
        == "analytics_orders"
    )
    assert (
        datasource_mapper.extraer_tabla_redshift_de_datasource(
            {"Nombre_Tabla_Redshift": "[Extract].[Orders]"}
        )
        is None
    )


def test_tmdl_parsing_definition_priority_quotes_and_calculated_columns(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    model_dir = tmp_path / "model"
    def_tables = model_dir / "definition" / "tables"
    legacy_tables = model_dir / "tables"
    def_tables.mkdir(parents=True)
    legacy_tables.mkdir(parents=True)

    (legacy_tables / "LegacyOnly.tmdl").write_text("table LegacyOnly\n\tcolumn OldCol\n", encoding="utf-8")

    (def_tables / "Orders.tmdl").write_bytes(
        b"table Orders\r\n"
        b"\tcolumn OrderID\r\n"
        b"\tcolumn 'Total Sales' = SUM(Orders[Amount])\r\n"
        b'\tcolumn "Sales ($)+Tax" = 1\r\n'
        b"\tcolumn '  Trimmed  '\r\n"
        b"\tcolumn '   '\r\n"
        b"\tcolumn\r\n"
        b"\t\tMultiLineCalc = 42\r\n"
        b"\tmeasure 'Net Profit' = [Total Sales] - 1\r\n"
        b'\tmeasure "Margin %" = 0.25\r\n'
        b"\tmeasure Ratio=DIVIDE(1,2)\r\n"
    )
    (def_tables / "Sub.tmdl.tmdl").write_text(
        "table Sub\n\tcolumn Code\n",
        encoding="utf-8",
    )
    (def_tables / "Ignored.txt").write_text("column NotATmdl\n", encoding="utf-8")

    tables_res = _assert_all_modes(
        monkeypatch,
        datasource_mapper.leer_tablas_semantic_model,
        datasource_mapper._leer_tablas_semantic_model_python,
        str(model_dir),
    )
    assert "LegacyOnly" not in tables_res
    assert "Sub" in tables_res
    assert tables_res["Orders"] == [
        "OrderID",
        "Total Sales",
        "Sales ($)+Tax",
        "Trimmed",
        "MultiLineCalc",
        "Net Profit",
        "Margin %",
        "Ratio",
    ]

    types_res = _assert_all_modes(
        monkeypatch,
        datasource_mapper.leer_tipos_objetos_semantic_model,
        datasource_mapper._leer_tipos_objetos_semantic_model_python,
        str(model_dir),
    )
    assert "Sub.tmdl" in types_res
    assert types_res["Orders"] == {
        "OrderID": "column",
        "Total Sales": "calculatedcolumn",
        "Sales ($)+Tax": "calculatedcolumn",
        "Trimmed": "column",
        "": "column",
        "MultiLineCalc": "calculatedcolumn",
        "Net Profit": "measure",
        "Margin %": "measure",
        "Ratio": "measure",
    }

    legacy_only_dir = tmp_path / "legacy_model"
    (legacy_only_dir / "tables").mkdir(parents=True)
    (legacy_only_dir / "tables" / "DimUser.tmdl").write_text(
        "table DimUser\r\tcolumn UserId\r", encoding="utf-8"
    )
    legacy_tables_res = _assert_all_modes(
        monkeypatch,
        datasource_mapper.leer_tablas_semantic_model,
        datasource_mapper._leer_tablas_semantic_model_python,
        str(legacy_only_dir),
    )
    assert legacy_tables_res == {"DimUser": ["UserId"]}
    _assert_all_modes(
        monkeypatch,
        datasource_mapper.leer_tipos_objetos_semantic_model,
        datasource_mapper._leer_tipos_objetos_semantic_model_python,
        str(legacy_only_dir),
    )

    missing_dir = tmp_path / "missing_model"
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.leer_tablas_semantic_model,
            datasource_mapper._leer_tablas_semantic_model_python,
            str(missing_dir),
        )
        == {}
    )


def test_mapping_precedence_unicode_casefold_and_full_map(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    tablas_pbi = {
        "Sheet1": ["A"],
        "Sheet1__Example_1": ["A"],
        "STRASSE__Main": ["B"],
        "dw_orders": ["C"],
        "Fact_Sales_2025": ["D"],
    }

    manual = {"ds.internal": "ManualTarget", "Caption Match": "ManualByCaption"}
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "ds.internal",
            {"Fuente_Datos_Tableau": "Caption Match", "Nombre_Tabla_Redshift": "Sheet1"},
            tablas_pbi,
            manual,
        )
        == "ManualTarget"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "ds.other",
            {"Fuente_Datos_Tableau": "Caption Match", "Nombre_Tabla_Redshift": "Sheet1"},
            tablas_pbi,
            manual,
        )
        == "ManualByCaption"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "federated.1",
            {"Fuente_Datos_Tableau": "db.Example 1 (Extract)", "Nombre_Tabla_Redshift": "Sheet1"},
            tablas_pbi,
            None,
        )
        == "Sheet1__Example_1"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "federated.2",
            {"Fuente_Datos_Tableau": "Main (Local)", "Nombre_Tabla_Redshift": "Straße"},
            tablas_pbi,
            None,
        )
        == "STRASSE__Main"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "federated.3",
            {"Fuente_Datos_Tableau": "Other", "Nombre_Tabla_Redshift": "DW.Orders"},
            tablas_pbi,
            None,
        )
        == "dw_orders"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "federated.4",
            {"Fuente_Datos_Tableau": "Other", "Nombre_Tabla_Redshift": "fact_sales"},
            tablas_pbi,
            None,
        )
        == "Fact_Sales_2025"
    )
    assert (
        _assert_all_modes(
            monkeypatch,
            datasource_mapper.mapear_datasource_a_tabla_pbi,
            datasource_mapper._mapear_datasource_a_tabla_pbi_python,
            "federated.5",
            {"Fuente_Datos_Tableau": "Other", "Nombre_Tabla_Redshift": "Unmatched"},
            tablas_pbi,
            None,
        )
        is None
    )

    sm_dir = tmp_path / "sm"
    tables_dir = sm_dir / "definition" / "tables"
    tables_dir.mkdir(parents=True)
    (tables_dir / "STRASSE__Main.tmdl").write_text(
        "table STRASSE__Main\n\tcolumn Region\n\tcolumn CalcCol = 1\n\tmeasure TotalSales = SUM(STRASSE__Main[Region])\n",
        encoding="utf-8",
    )
    datasources_tableau = [
        {
            "DataSource_Name_Internal": "federated.1",
            "Fuente_Datos_Tableau": "Main (Extract)",
            "Nombre_Tabla_Redshift": "Straße",
        },
        {
            "DataSource_Name_Internal": "federated.params",
            "Fuente_Datos_Tableau": "Parameters",
            "Nombre_Tabla_Redshift": "Straße",
        },
        {
            "DataSource_Name_Internal": "",
            "Fuente_Datos_Tableau": "EmptyInternal",
            "Nombre_Tabla_Redshift": "Straße",
        },
    ]
    mapa_fuentes, cols = _assert_all_modes(
        monkeypatch,
        datasource_mapper.crear_mapa_completo_datasources,
        datasource_mapper._crear_mapa_completo_datasources_python,
        datasources_tableau,
        str(sm_dir),
        None,
        check_shadow=True,
    )
    assert mapa_fuentes == {
        "federated.1": "STRASSE__Main",
        "Main (Extract)": "STRASSE__Main",
    }
    assert cols == {
        "STRASSE__Main": {
            "Region": "Region",
            "CalcCol": "CalcCol",
            "TotalSales": "TotalSales",
            "__kind__:region": "column",
            "__kind__:calccol": "calculatedcolumn",
            "__kind__:totalsales": "measure",
        }
    }
