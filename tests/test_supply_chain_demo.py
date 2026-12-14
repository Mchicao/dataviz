
from __future__ import annotations

import copy
import json
import sqlite3
from datetime import UTC, date, datetime, timedelta

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from scripts.agents.healthcare_mcp_demo import PROJECT_ID, build_demo_adapter
from scripts.demos.supply_chain_data import build_supply_chain_demo

VIEWS = {
    "stock_snapshots": {
        "dimensions": [
            "company",
            "site",
            "material_key",
            "material_class",
            "stock_status_class",
            "snapshot_date",
        ],
        "measures": ["stock_units", "stock_value", "coverage_days"],
    },
    "availability_checks": {
        "dimensions": ["company", "site", "material_key", "material_class", "day_class", "snapshot_date"],
        "measures": ["stock_units", "daily_consumption", "target_percentage", "availability_percentage"],
    },
    "purchase_orders": {
        "dimensions": [
            "company",
            "site",
            "material_key",
            "material_class",
            "supplier_code",
            "purchase_class",
            "order_status",
            "delay_status",
            "snapshot_date",
        ],
        "measures": ["net_order_value", "line_count", "perfect_delivery_flag", "closed_flag"],
    },
}


def structure_profile() -> dict:
    return {
        "kind": "structure_only_profile",
        "profiled_on": "2026-10-29",
        "source_hashes": ["a" * 64],
        "grounding_scope": "partial: report layer only",
        "views": copy.deepcopy(VIEWS),
    }


def principal(identity: str = "synthetic-network") -> Principal:
    return Principal(
        id=identity,
        tenant_id="fictional",
        issuer="https://issuer.invalid",
        audiences=frozenset({"dataviz"}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def measure_query(entity: str, metric: str) -> QuerySpec:
    return QuerySpec(
        from_datasource=entity,
        select=[SelectItem(Expression(kind="measure_ref", name=metric), alias="value")],
    )


def grouped_expected(rows: list[dict], column: str, field: str) -> list[dict]:
    expected = []
    for member in sorted({row[column] for row in rows}):
        values = [row[field] for row in rows if row[column] == member and row[field] is not None]
        expected.append({column: member, "value": sum(values) if values else None})
    return expected


def test_required_profile_and_exact_row_budget():
    profile = structure_profile()
    before = copy.deepcopy(profile)
    payload = build_supply_chain_demo(profile, rows=240)
    assert profile == before
    assert payload["kind"] == "synthetic"
    assert payload["schema_version"] == "1.0.0"
    assert set(payload["datasets"]) == set(VIEWS)
    assert sum(map(len, payload["datasets"].values())) == 240
    assert all(len(rows) >= 20 for rows in payload["datasets"].values())
    assert payload["provenance"]["source_hashes"] == ["a" * 64]
    assert len(payload["provenance"]["source_profile_sha256"]) == 64
    assert "partial" in payload["provenance"]["grounding"]
    assert payload["semantic_model"]["relationships"] == []


def test_subset_of_declared_views_is_supported():
    profile = structure_profile()
    profile["views"] = {"stock_snapshots": profile["views"]["stock_snapshots"]}
    payload = build_supply_chain_demo(profile, rows=60)
    assert set(payload["datasets"]) == {"stock_snapshots"}
    model = SemanticModel.from_dict(payload["semantic_model"])
    assert [entity.name for entity in model.entities] == ["stock_snapshots"]


def test_determinism_epoch_shift_and_no_source_leak():
    profile = structure_profile()
    profile["raw_source_names"] = ["PRIVATE_SOURCE_TABLE_DO_NOT_COPY"]
    profile["views"]["stock_snapshots"]["raw_entities"] = ["PRIVATE_RAW_ENTITY_DO_NOT_COPY"]
    first = build_supply_chain_demo(profile, rows=120, seed=12)
    assert first == build_supply_chain_demo(profile, rows=120, seed=12)
    assert first["datasets"] != build_supply_chain_demo(profile, rows=120, seed=13)["datasets"]
    encoded = json.dumps(first)
    assert "PRIVATE_SOURCE_TABLE_DO_NOT_COPY" not in encoded
    assert "PRIVATE_RAW_ENTITY_DO_NOT_COPY" not in encoded
    assert "COMPANY-01" in encoded and "SITE-01" in encoded
    shifted = build_supply_chain_demo(profile, rows=120, seed=12, epoch="2027-01-01")
    for entity in first["datasets"]:
        for left, right in zip(first["datasets"][entity], shifted["datasets"][entity], strict=True):
            for column in ("stock_value", "net_order_value"):
                if column in left:
                    assert left[column] == right[column]
            assert (
                date.fromisoformat(right["snapshot_date"]) - date.fromisoformat(left["snapshot_date"])
            ).days == 365


def test_panel_repetition_status_flow_and_null_semantics():
    payload = build_supply_chain_demo(structure_profile(), rows=600)
    stock = payload["datasets"]["stock_snapshots"]
    materials = {row["material_key"] for row in stock}
    snapshots = {row["snapshot_date"] for row in stock}
    assert len(materials) < len(stock)
    assert len(materials) <= 60
    assert len(snapshots) <= 12
    assert all(value.endswith("-01") for value in snapshots)
    assert any(row["coverage_days"] is None for row in stock)
    orders = payload["datasets"]["purchase_orders"]
    assert any(row["order_status"] == "ORDER-STATUS-01" for row in orders)
    assert any(row["order_status"] == "ORDER-STATUS-02" for row in orders)
    for row in orders:
        assert row["closed_flag"] == (1 if row["order_status"] == "ORDER-STATUS-02" else 0)
        assert row["perfect_delivery_flag"] <= row["closed_flag"]
        if row["order_status"] == "ORDER-STATUS-01":
            assert row["delay_status"] is None
        else:
            assert row["delay_status"] in {"DELAY-STATUS-01", "DELAY-STATUS-02"}
    assert any(row["delay_status"] is None for row in orders)
    assert any(row["net_order_value"] is None for row in orders)
    checks = payload["datasets"]["availability_checks"]
    assert any(row["availability_percentage"] is None for row in checks)
    for row in checks:
        assert row["checked_flag"] == (1 if row["availability_percentage"] is not None else 0)
        assert row["target_met_flag"] <= row["checked_flag"]
        if row["checked_flag"]:
            assert row["target_met_flag"] == (
                1 if row["availability_percentage"] >= row["target_percentage"] else 0
            )
    for rows in payload["datasets"].values():
        for row in rows:
            for name, value in row.items():
                if name.endswith(("value", "amount", "units", "consumption", "flag")) or name in {
                    "coverage_days",
                    "line_count",
                    "target_percentage",
                    "availability_percentage",
                }:
                    assert value is None or (type(value) is int and value >= 0), (name, value)


def test_metrics_and_questions_match_independent_sql():
    payload = build_supply_chain_demo(structure_profile(), rows=240)
    model = SemanticModel.from_dict(payload["semantic_model"])
    aggregates = {
        "stock_snapshots": ("stock_snapshots_total_stock_value", "SUM(stock_value)"),
        "availability_checks": (
            "availability_checks_target_hit_rate",
            "SUM(target_met_flag)*1.0/SUM(checked_flag)",
        ),
        "availability_checks_avg": (
            "availability_checks_average_daily_consumption",
            "AVG(daily_consumption)",
        ),
        "purchase_orders": ("purchase_orders_net_order_value_total", "SUM(net_order_value)"),
        "purchase_orders_distinct": (
            "purchase_orders_distinct_suppliers",
            "COUNT(DISTINCT supplier_code)",
        ),
    }
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=list(rows[0]))
        with sqlite3.connect(":memory:") as connection:
            columns = ", ".join(name for name in rows[0])
            connection.execute(f"CREATE TABLE items ({columns})")
            connection.executemany(
                f"INSERT INTO items VALUES ({', '.join('?' for _ in rows[0])})",
                [tuple(row.values()) for row in rows],
            )
            for key, (metric, expression) in aggregates.items():
                if not key.startswith(entity):
                    continue
                expected = connection.execute(f"SELECT {expression} FROM items").fetchone()[0]
                actual = (
                    QueryExecutor(model, principal=principal())
                    .execute(measure_query(entity, metric), dataset)
                    .rows[0]["value"]
                )
                assert actual == pytest.approx(expected), metric
        for question in (item for item in payload["questions"] if item["from_datasource"] == entity):
            if question.get("group_by"):
                assert question["expected"] == grouped_expected(rows, question["group_by"][0], question["field"])
            elif question["operation"] == "count_distinct":
                assert question["expected"] == len({row[question["field"]] for row in rows})
            elif question["operation"] == "ratio":
                checked = sum(row["checked_flag"] for row in rows)
                met = sum(row["target_met_flag"] for row in rows)
                expected = met / checked if checked else None
                assert question["expected"] == pytest.approx(expected)
            else:
                values = [row[question["field"]] for row in rows if row[question["field"]] is not None]
                assert question["expected"] == (sum(values) if values else None)


def test_every_entity_enforces_network_or_matching_site_identity():
    payload = build_supply_chain_demo(structure_profile(), rows=240)
    model = SemanticModel.from_dict(payload["semantic_model"])
    assert len(model.rls_intents) == len(model.entities) == 3
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=list(rows[0]))
        query = QuerySpec(
            from_datasource=entity,
            select=[SelectItem(Expression(kind="field_ref", entity=entity, name=list(rows[0])[0]))],
        )
        network_rows = QueryExecutor(model, principal=principal()).execute(query, dataset).rows
        site_rows = QueryExecutor(model, principal=principal("SITE-01")).execute(query, dataset).rows
        forbidden_rows = QueryExecutor(model, principal=principal("unknown-site")).execute(query, dataset).rows
        assert len(network_rows) == len(rows)
        assert len(site_rows) == sum(row["site"] == "SITE-01" for row in rows)
        assert not forbidden_rows


def test_registers_through_demo_adapter_with_canonical_rls():
    payload = build_supply_chain_demo(structure_profile(), rows=240)
    orders = payload["datasets"]["purchase_orders"]
    stock = payload["datasets"]["stock_snapshots"]
    total = sum(row["net_order_value"] for row in orders if row["net_order_value"] is not None)
    site_total = sum(
        row["stock_value"] for row in stock if row["site"] == "SITE-01" and row["stock_value"] is not None
    )

    def value_query(entity: str, column: str) -> dict:
        return {
            "from_datasource": entity,
            "select": [
                {
                    "alias": "value",
                    "expression": {
                        "kind": "agg",
                        "name": "sum",
                        "children": [{"kind": "field_ref", "entity": entity, "name": column}],
                    },
                }
            ],
        }

    with sqlite3.connect(":memory:") as connection:
        adapter = build_demo_adapter(connection, payload=payload)
        context = adapter.call("analysis_context", project_id=PROJECT_ID)
        entities = {entity["name"] for entity in context["semantic_model"]["entities"]}
        assert entities == set(payload["datasets"])
        assert adapter.call("analysis_query", project_id=PROJECT_ID, query=value_query("purchase_orders", "net_order_value"))["rows"] == [{"value": total}]
    with sqlite3.connect(":memory:") as connection:
        restricted = build_demo_adapter(connection, payload=payload, clinic="SITE-01")
        assert restricted.call("analysis_query", project_id=PROJECT_ID, query=value_query("stock_snapshots", "stock_value"))["rows"] == [{"value": site_total}]
        assert restricted.call("analysis_query", project_id=PROJECT_ID, query=value_query("purchase_orders", "net_order_value"))["rows"] != [{"value": total}]
    with sqlite3.connect(":memory:") as connection, pytest.raises(ValueError, match="fictional clinic"):
        build_demo_adapter(connection, payload=payload, clinic="real-input")


@pytest.mark.parametrize(
    "change",
    [
        lambda profile: profile.pop("kind"),
        lambda profile: profile.update(kind="aggregate_profile"),
        lambda profile: profile.pop("source_hashes"),
        lambda profile: profile.update(source_hashes=["bad"]),
        lambda profile: profile.update(source_hashes=[]),
        lambda profile: profile.pop("views"),
        lambda profile: profile.update(views={}),
        lambda profile: profile.update(views={"unknown_view": {"dimensions": [], "measures": []}}),
        lambda profile: profile["views"]["stock_snapshots"].update(
            dimensions=VIEWS["stock_snapshots"]["dimensions"] + ["extra_dimension"]
        ),
        lambda profile: profile["views"]["stock_snapshots"].update(measures=["only_one_measure"]),
        lambda profile: profile["views"]["stock_snapshots"].update(dimensions="company"),
        lambda profile: profile.update(materials=1),
        lambda profile: profile.update(snapshot_months="twelve"),
    ],
)
def test_invalid_structures_are_rejected(change):
    profile = structure_profile()
    change(profile)
    with pytest.raises(ValueError):
        build_supply_chain_demo(profile, rows=100)


@pytest.mark.parametrize(
    "kwargs",
    [
        {"rows": 0},
        {"rows": True},
        {"rows": 200_001},
        {"seed": -1},
        {"seed": True},
        {"epoch": "invalid"},
    ],
)
def test_invalid_generation_parameters_are_rejected(kwargs):
    with pytest.raises(ValueError):
        build_supply_chain_demo(structure_profile(), **kwargs)
