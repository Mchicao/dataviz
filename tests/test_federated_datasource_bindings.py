from pathlib import Path

from core.datasource_mapper import mapear_datasource_a_tabla_pbi
from core.tableau_parser import TableauReader
from core.visual_creator import VisualMapper


def test_federated_datasource_uses_its_real_table(tmp_path: Path):
    workbook = tmp_path / "federated.twb"
    workbook.write_text(
        """<workbook><datasources><datasource name="Sales Source">
        <connection class="federated"><relation type="collection">
        <relation type="table" name="Orders" table="[Orders$]" />
        <relation type="table" name="Extract" table="[Extract].[Old]" />
        </relation></connection></datasource></datasources></workbook>""",
        encoding="utf-8",
    )

    datasource = TableauReader(workbook).get_detailed_datasources()[0]

    assert datasource["Nombre_Tabla_Redshift"] == "Orders"


def test_duplicate_physical_table_maps_to_datasource_specific_entity():
    datasource = {
        "Fuente_Datos_Tableau": "Example 1",
        "Nombre_Tabla_Redshift": "Sheet1",
    }
    tables = {"Sheet1": [], "Sheet1__Example_1": []}

    mapped = mapear_datasource_a_tabla_pbi("federated.example1", datasource, tables)

    assert mapped == "Sheet1__Example_1"


def test_visual_binds_measure_via_measures_map():
    visual = VisualMapper(
        "visual",
        {"Campos_Filas": ["Category"], "Campos_Medidas": ["Sales", "Calculation_1"]},
        "Orders",
        {"category": "Category", "sales": "Sales"},
        measures_map={"Calculation_1": "Calculation_1"},
    ).get_visual_json(0, 0, 100, 100)

    values = visual["visual"]["query"]["queryState"]["Values"]["projections"]
    refs = [item["queryRef"] for item in values]
    assert "Sum(Orders.Sales)" in refs
    measure_proj = next(
        (item for item in values if item["field"].get("Measure") is not None), None
    )
    assert measure_proj is not None
    assert measure_proj["field"]["Measure"]["Property"] == "Calculation_1"
    assert "droppedFields" not in visual


def test_visual_with_omitted_tableau_artifact_stays_schema_compatible():
    visual = VisualMapper(
        "visual",
        {"Campos_Filas": ["Multiple Values", "Measure Names"], "Campos_Medidas": ["Sales"]},
        "Orders",
        {"sales": "Sales"},
    ).get_visual_json(0, 0, 100, 100)

    assert "droppedFields" not in visual
