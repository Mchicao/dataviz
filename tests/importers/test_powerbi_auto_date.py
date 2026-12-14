import json
import os
from datetime import datetime
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.render_plan import RenderPlan
from core.contracts.dataset import Dataset
from core.importers.powerbi.importer import import_powerbi_with_outcome
from core.importers.powerbi.rust_engine import BINARY_ENV, ENGINE_ENV, canonical_json

RELATIONSHIP = "0a1b2c3d-0000-0000-0000-000000000001"

SALES = f"""table Sales
\tcolumn OrderDate
\t\tdataType: dateTime
\t\tsummarizeBy: none
\t\tsourceColumn: OrderDate

\t\tvariation Variation
\t\t\tisDefault
\t\t\trelationship: {RELATIONSHIP}
\t\t\tdefaultHierarchy: LocalDateTable_x.'Date Hierarchy'

\tcolumn Amount
\t\tdataType: int64
\t\tsummarizeBy: none
\tmeasure Total = SUM(Sales[Amount])
"""

LOCAL = """table LocalDateTable_x
\tisHidden
\tshowAsVariationsOnly

\tcolumn Date
\t\tdataType: dateTime
\t\tisHidden
\t\tsummarizeBy: none
\t\tsourceColumn: [Date]

\tcolumn Year = YEAR([Date])
\t\tdataType: int64
\t\tisHidden
\t\tsummarizeBy: none

\tcolumn MonthNo = MONTH([Date])
\t\tdataType: int64
\t\tisHidden
\t\tsummarizeBy: none

\tcolumn Month = FORMAT([Date], "MMMM")
\t\tdataType: string
\t\tisHidden
\t\tsummarizeBy: none
\t\tsortByColumn: MonthNo

\tcolumn QuarterNo = INT(([MonthNo] + 2) / 3)
\t\tdataType: int64
\t\tisHidden
\t\tsummarizeBy: none

\tcolumn Quarter = "Qtr " & [QuarterNo]
\t\tdataType: string
\t\tisHidden
\t\tsummarizeBy: none

\tcolumn Day = DAY([Date])
\t\tdataType: int64
\t\tisHidden
\t\tsummarizeBy: none

\thierarchy 'Date Hierarchy'
\t\tlevel Year
\t\t\tcolumn: Year
\t\tlevel Quarter
\t\t\tcolumn: Quarter
\t\tlevel Month
\t\t\tcolumn: Month
\t\tlevel Day
\t\t\tcolumn: Day

\tpartition LocalDateTable_x = calculated
\t\tmode: import
\t\tsource = Calendar(Date(Year(MIN('Sales'[OrderDate])), 1, 1), Date(Year(MAX('Sales'[OrderDate])), 12, 31))

\tannotation __PBI_LocalDateTable = true
"""

RELATIONSHIPS = f"""relationship {RELATIONSHIP}
\tjoinOnDateBehavior: datePartOnly
\tfromColumn: Sales.OrderDate
\ttoColumn: LocalDateTable_x.Date
"""

ROWS = [
    {"OrderDate": datetime(2024, 2, 10, 15, 30), "Amount": 1},
    {"OrderDate": datetime(2024, 11, 10), "Amount": 2},
    {"OrderDate": datetime(2025, 2, 3), "Amount": 4},
    {"OrderDate": None, "Amount": 8},
]


def auto_date_level(level: str, variation: str = "Variation") -> dict:
    source = {
        "PropertyVariationSource": {
            "Expression": {"SourceRef": {"Entity": "Sales"}},
            "Name": variation,
            "Property": "OrderDate",
        }
    }
    return {
        "HierarchyLevel": {
            "Expression": {"Hierarchy": {"Expression": source, "Hierarchy": "Date Hierarchy"}},
            "Level": level,
        }
    }


def auto_date_project(root: Path, level: dict, edits: dict[str, tuple[str, str]] | None = None):
    files = {"Sales": SALES, "LocalDateTable_x": LOCAL, "relationships": RELATIONSHIPS}
    for name, (old, new) in (edits or {}).items():
        assert files[name].count(old) == 1
        files[name] = files[name].replace(old, new)
    tables = root / "Retail.SemanticModel/definition/tables"
    tables.mkdir(parents=True)
    (root / "Retail.pbip").write_text('{"version":"1.0"}', encoding="utf-8")
    (tables / "Sales.tmdl").write_text(files["Sales"], encoding="utf-8")
    (tables / "LocalDateTable_x.tmdl").write_text(files["LocalDateTable_x"], encoding="utf-8")
    (tables.parent / "relationships.tmdl").write_text(files["relationships"], encoding="utf-8")
    total = {"Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"}}
    payload = {
        "name": "dates",
        "visual": {
            "visualType": "clusteredColumnChart",
            "query": {
                "queryState": {
                    "Category": {
                        "projections": [
                            {
                                "field": level,
                                "queryRef": "Sales.OrderDate.Variation.Date Hierarchy.Year",
                                "nativeQueryRef": "OrderDate Year",
                            }
                        ]
                    },
                    "Y": {"projections": [{"field": total, "queryRef": "Sales.Total"}]},
                },
                "sortDefinition": {"sort": [{"field": level, "direction": "Ascending"}]},
            },
        },
    }
    visual = root / "Retail.Report/definition/pages/overview/visuals/dates"
    visual.mkdir(parents=True)
    (visual / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    return root, payload


@pytest.fixture(params=["python", "rust"])
def engine(request, monkeypatch: pytest.MonkeyPatch) -> str:
    mode = request.param
    if mode == "rust" and not os.environ.get(BINARY_ENV):
        pytest.skip("real Rust importer binary is not configured")
    monkeypatch.setenv(ENGINE_ENV, mode)
    monkeypatch.setenv("DATAVIZ_POWERBI_DAX_ENGINE", "python")
    return mode


@pytest.mark.parametrize(
    ("level", "expected"),
    [
        ("Year", [(None, 8), (2024, 3), (2025, 4)]),
        ("Quarter", [(None, 8), ("Qtr 1", 5), ("Qtr 4", 2)]),
        ("Day", [(None, 8), (3, 4), (10, 3)]),
    ],
)
def test_auto_date_level_groups_the_fact_date(
    tmp_path: Path, engine: str, level: str, expected: list
) -> None:
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level(level))
    document, outcome = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    assert outcome.engine == engine
    result = compile_powerbi_render_plan(document)
    query = RenderPlan.from_dict(result.render_plan.body).visuals[0].query
    assert query is not None and query.from_datasource == "Sales"
    token = f"OrderDate {level}"
    binding = result.presentation_ir.pages[0].visuals[0].bindings[0]
    assert (binding.field_name, binding.sort_order) == (token, "asc")
    dataset = Dataset.from_records("Sales", ROWS)
    rows = QueryExecutor(result.semantic_model).execute(query, dataset).rows
    key = next(name for name in rows[0] if name != "Total")
    assert sorted(((row[key], row["Total"]) for row in rows), key=repr) == sorted(
        expected, key=repr
    )


def test_auto_date_month_name_stays_blocked(tmp_path: Path, engine: str) -> None:
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level("Month"))
    document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    result = compile_powerbi_render_plan(document)
    assert RenderPlan.from_dict(result.render_plan.body).visuals[0].query is None
    names = {field.name for entity in result.semantic_model.entities for field in entity.fields}
    assert "OrderDate Month" not in names


@pytest.mark.parametrize(
    "edits",
    [
        {"relationships": (RELATIONSHIP, "0a1b2c3d-0000-0000-0000-000000000002")},
        {"relationships": ("\tjoinOnDateBehavior: datePartOnly\n", "")},
        {"relationships": ("\tjoinOnDateBehavior", "\tisActive: false\n\tjoinOnDateBehavior")},
        {
            "relationships": (
                "\tjoinOnDateBehavior",
                "\tcrossFilteringBehavior: bothDirections\n\tjoinOnDateBehavior",
            )
        },
        {"relationships": ("Sales.OrderDate", "Sales.Amount")},
        {"LocalDateTable_x": ("12, 31", "12, 30")},
        {"LocalDateTable_x": ("\tannotation __PBI_LocalDateTable = true\n", "")},
        {
            "LocalDateTable_x": (
                "\t\tdataType: dateTime\n\t\tisHidden\n",
                "\t\tdataType: string\n\t\tisHidden\n",
            )
        },
        {"Sales": ("'Date Hierarchy'", "'Other Hierarchy'")},
        {"Sales": ("\t\tdataType: dateTime", "\t\tdataType: string")},
        {
            "Sales": (
                "\tcolumn Amount",
                "\t\tvariation Variation\n\t\t\tdefaultHierarchy: X.Y\n\n\tcolumn Amount",
            )
        },
    ],
    ids=[
        "relationship_id",
        "join_behavior",
        "inactive",
        "both_directions",
        "from_column",
        "calendar_template",
        "annotation",
        "date_type",
        "default_hierarchy",
        "fact_type",
        "duplicate_variation",
    ],
)
def test_auto_date_level_fails_closed_without_exact_metadata(
    tmp_path: Path, engine: str, edits: dict[str, tuple[str, str]]
) -> None:
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level("Year"), edits)
    with pytest.raises(ValueError, match="HierarchyLevel has no declared physical column"):
        import_powerbi_with_outcome(source, workspace_root=tmp_path)


def test_auto_date_variation_name_must_match(tmp_path: Path, engine: str) -> None:
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level("Year", "Other"))
    with pytest.raises(ValueError, match="HierarchyLevel has no declared physical column"):
        import_powerbi_with_outcome(source, workspace_root=tmp_path)


def test_auto_date_canonical_ast_parity(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    if not os.environ.get(BINARY_ENV):
        pytest.skip("real Rust importer binary is not configured")
    source, _ = auto_date_project(tmp_path / "dates", auto_date_level("Quarter"))
    monkeypatch.setenv(ENGINE_ENV, "python")
    expected = canonical_json(import_powerbi_with_outcome(source)[0])
    monkeypatch.setenv(ENGINE_ENV, "rust")
    actual, outcome = import_powerbi_with_outcome(source)
    assert outcome.engine == "rust"
    assert canonical_json(actual) == expected
