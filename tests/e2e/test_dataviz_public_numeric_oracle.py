
from __future__ import annotations

import io
import json
import zipfile
from pathlib import Path

import pandas as pd
import pytest

from core.compilers.powerbi import compile_powerbi_render_plan
from core.importers.powerbi import import_powerbi
from core.migration_pipeline import migrate_tableau_to_pbip
from scripts.run_dataviz_tableau_demo import _has_renderable_values, build_demo

PUBLIC_TWBX = (
    Path(__file__).parents[2]
    / "Demos"
    / "tableau_hierarchy_navigator"
    / "dimensional-flat-v2018.2.twbx"
)
XLS_MEMBER = "Data/en_US-US/Sample - Superstore.xls"


@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ({}, False),
        ({"measure:sales": []}, False),
        ({"measure:sales": [None]}, False),
        ({"measure:sales": [0]}, True),
        ({"field:category": ["Furniture"]}, True),
    ],
)
def test_demo_summary_counts_only_renderable_values(value: object, expected: bool) -> None:
    assert _has_renderable_values(value) is expected


def _source_oracle() -> dict[str, object]:
    with zipfile.ZipFile(PUBLIC_TWBX) as archive:
        workbook = io.BytesIO(archive.read(XLS_MEMBER))
    orders = pd.read_excel(workbook, sheet_name="Orders")
    sales = float(orders["Sales"].sum())
    profit = float(orders["Profit"].sum())
    category_sales = orders.groupby("Category", sort=True)["Sales"].sum()
    furniture = orders.loc[orders["Category"] == "Furniture"]
    discount_by_ship = furniture.groupby(["Segment", "Ship Mode"], sort=False)["Discount"].mean()
    return {
        "rows": len(orders),
        "sales": sales,
        "profit": profit,
        "quantity": int(orders["Quantity"].sum()),
        "discount": float(orders["Discount"].sum()),
        "margin": profit / sales,
        "category_sales": [float(value) for value in category_sales.values],
        "discount_by_ship": {
            f"{segment}|{ship_mode}": float(value)
            for (segment, ship_mode), value in discount_by_ship.items()
        },
    }


def test_public_tableau_runtime_matches_independent_workbook_oracle(tmp_path: Path) -> None:
    oracle = _source_oracle()
    summary = build_demo(PUBLIC_TWBX, tmp_path)
    payload = json.loads((tmp_path / "payload.json").read_text(encoding="utf-8"))

    assert summary["datasources"]["Sample - Superstore"]["rows"] == oracle["rows"]
    results = payload["results"]["visuals"]

    total_visual = next(value for name, value in results.items() if name.endswith("As a % of total sales"))
    assert total_visual["measure:Sales"][0] == pytest.approx(oracle["sales"], rel=1e-12)

    treemap = next(value for name, value in results.items() if name.endswith("Tree map"))
    assert treemap["field:Calculation_2499990414242717697"] == ["Furniture"]
    assert treemap["measure:Sales"] == pytest.approx([oracle["category_sales"][0]], rel=1e-12)

    drilldown = next(value for name, value in results.items() if name.endswith("(drilldown)"))
    percentages = drilldown["measure:Products as a % of total sales (copy)_2534119255185891331"]
    assert percentages == pytest.approx([1.0], abs=1e-12)
    assert drilldown["field:Calculation_2499990414242717697"] == ["Furniture"]

    ship_cost = next(value for name, value in results.items() if name.endswith("Ship cost per Segment"))
    actual_discount = {
        f"{segment}|{ship_mode}": discount
        for segment, ship_mode, discount in zip(
            ship_cost["field:Segment"],
            ship_cost["field:Ship Mode"],
            ship_cost["measure:Discount"],
            strict=True,
        )
    }
    assert actual_discount == pytest.approx(oracle["discount_by_ship"], abs=1e-12)

    assert oracle["profit"] == pytest.approx(286397.0217, abs=1e-7)
    assert oracle["quantity"] == 37873
    assert oracle["discount"] == pytest.approx(1561.09, abs=1e-9)
    assert oracle["margin"] == pytest.approx(0.12467217240315605, abs=1e-15)


def test_public_flat_tableau_pbip_dataviz_roundtrip_preserves_visual_kinds(
    tmp_path: Path,
) -> None:
    pbip_dir = tmp_path / "pbip"
    migrate_tableau_to_pbip(PUBLIC_TWBX, pbip_dir)

    compilation = compile_powerbi_render_plan(import_powerbi(pbip_dir))
    kinds = [visual["kind"] for visual in compilation.render_plan.body["visuals"]]

    assert len(kinds) == 6
    assert sorted(kinds) == ["bar", "bar", "bar", "table", "text_box", "treemap"]
    assert not any("degraded" in note and "treemap" in note for note in compilation.notes)
