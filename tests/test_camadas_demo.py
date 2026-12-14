
from __future__ import annotations

import copy
import json
import sqlite3
from datetime import UTC, datetime, timedelta

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from scripts.agents.healthcare_mcp_demo import PROJECT_ID, build_demo_adapter
from scripts.demos.camadas_data import build_camadas_demo

VIEWS = {
    "aging_totals": {
        "dimensions": [
            "company",
            "care_center",
            "insurer",
            "agreement_class",
            "account_class",
            "payer_class",
            "episode_class",
            "urgency_admission_flag",
            "cohort_year",
            "cohort_month",
            "aging_bucket",
        ],
        "measures": ["billed_amount", "settled_amount", "written_off_amount", "receivable_amount"],
    },
    "aging_insurer": {
        "dimensions": ["company", "care_center", "insurer", "cohort_year", "cohort_month", "aging_bucket"],
        "measures": ["insurer_amount", "insurer_percentage"],
    },
    "aging_copay": {
        "dimensions": ["company", "care_center", "cohort_year", "cohort_month", "aging_bucket", "payment_class"],
        "measures": ["copay_amount", "copay_percentage"],
    },
    "payment_settlement": {
        "dimensions": ["company", "care_center", "cohort_year", "cohort_month"],
        "measures": [
            "total_cohort_amount",
            "total_paid_amount",
            "insurer_paid_amount",
            "patient_paid_amount",
        ],
    },
}


def structure_profile() -> dict:
    return {
        "kind": "structure_only_profile",
        "profiled_on": "2026-10-29",
        "source_hashes": ["b" * 64, "c" * 64],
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
    payload = build_camadas_demo(profile, rows=400)
    assert profile == before
    assert payload["kind"] == "synthetic"
    assert payload["schema_version"] == "1.0.0"
    assert set(payload["datasets"]) == set(VIEWS)
    assert sum(map(len, payload["datasets"].values())) == 400
    assert all(len(rows) >= 20 for rows in payload["datasets"].values())
    assert payload["provenance"]["source_hashes"] == sorted(["b" * 64, "c" * 64])
    assert len(payload["provenance"]["source_profile_sha256"]) == 64
    assert "partial" in payload["provenance"]["grounding"]
    assert payload["semantic_model"]["relationships"] == []


def test_determinism_epoch_shift_and_no_source_leak():
    profile = structure_profile()
    profile["raw_source_names"] = ["PRIVATE_SOURCE_TABLE_DO_NOT_COPY"]
    first = build_camadas_demo(profile, rows=200, seed=12)
    assert first == build_camadas_demo(profile, rows=200, seed=12)
    assert first["datasets"] != build_camadas_demo(profile, rows=200, seed=13)["datasets"]
    encoded = json.dumps(first)
    assert "PRIVATE_SOURCE_TABLE_DO_NOT_COPY" not in encoded
    assert "CARE-CENTER-01" in encoded and "AGING-BUCKET-01" in encoded
    shifted = build_camadas_demo(profile, rows=200, seed=12, epoch="2027-01-01")
    for entity in first["datasets"]:
        for left, right in zip(first["datasets"][entity], shifted["datasets"][entity], strict=True):
            for column in ("billed_amount", "total_cohort_amount"):
                if column in left:
                    assert left[column] == right[column]
            assert left["cohort_month"] == right["cohort_month"]
            assert right["cohort_year"] - left["cohort_year"] == 1


def test_partition_invariants_null_semantics_and_buckets():
    payload = build_camadas_demo(structure_profile(), rows=800)
    totals = payload["datasets"]["aging_totals"]
    for row in totals:
        assert row["settled_amount"] + row["written_off_amount"] + row["receivable_amount"] == row["billed_amount"]
        assert min(
            row["billed_amount"],
            row["settled_amount"],
            row["written_off_amount"],
            row["receivable_amount"],
        ) >= 0
        assert row["urgency_admission_flag"] in {0, 1}
        assert 1 <= row["cohort_month"] <= 12
    buckets = {row["aging_bucket"] for row in totals}
    assert buckets == {f"AGING-BUCKET-{index:02d}" for index in range(1, 6)}
    cohorts = {(row["cohort_year"], row["cohort_month"]) for row in totals}
    assert len(cohorts) <= 24
    insurer = payload["datasets"]["aging_insurer"]
    assert any(row["insurer_amount"] is None for row in insurer)
    assert any(row["insurer_percentage"] is None for row in insurer)
    for row in insurer:
        assert row["insurer_percentage"] is None or 0 <= row["insurer_percentage"] <= 100
        assert row["insurer_amount"] is None or row["insurer_amount"] > 0
    copay = payload["datasets"]["aging_copay"]
    assert any(row["copay_amount"] is None for row in copay)
    settlement = payload["datasets"]["payment_settlement"]
    for row in settlement:
        assert row["total_paid_amount"] == row["insurer_paid_amount"] + row["patient_paid_amount"]
        assert row["total_paid_amount"] <= row["total_cohort_amount"]
        assert min(row["total_cohort_amount"], row["insurer_paid_amount"], row["patient_paid_amount"]) >= 0


def test_bucket_count_and_centers_follow_profile_parameters():
    profile = structure_profile()
    profile["aging_buckets"] = 3
    profile["care_centers"] = 6
    profile["cohort_months"] = 4
    payload = build_camadas_demo(profile, rows=200)
    totals = payload["datasets"]["aging_totals"]
    assert {row["aging_bucket"] for row in totals} == {
        "AGING-BUCKET-01",
        "AGING-BUCKET-02",
        "AGING-BUCKET-03",
    }
    assert {row["care_center"] for row in totals} <= {f"CARE-CENTER-{index:02d}" for index in range(1, 7)}
    assert {(row["cohort_year"], row["cohort_month"]) for row in totals} <= {
        (2025, 10),
        (2025, 11),
        (2025, 12),
        (2026, 1),
    }


def test_metrics_and_questions_match_independent_sql():
    payload = build_camadas_demo(structure_profile(), rows=400)
    model = SemanticModel.from_dict(payload["semantic_model"])
    aggregates = {
        "aging_totals": (
            "aging_totals_settled_ratio",
            "SUM(settled_amount)*1.0/SUM(billed_amount)",
        ),
        "aging_totals_written": (
            "aging_totals_written_off_ratio",
            "SUM(written_off_amount)*1.0/SUM(billed_amount)",
        ),
        "aging_totals_distinct": ("aging_totals_distinct_insurers", "COUNT(DISTINCT insurer)"),
        "aging_insurer": ("aging_insurer_insurer_amount_total", "SUM(insurer_amount)"),
        "aging_insurer_avg": ("aging_insurer_average_insurer_percentage", "AVG(insurer_percentage)"),
        "aging_copay": ("aging_copay_copay_amount_total", "SUM(copay_amount)"),
        "payment_settlement": (
            "payment_settlement_payment_ratio",
            "SUM(total_paid_amount)*1.0/SUM(total_cohort_amount)",
        ),
        "payment_settlement_paid": ("payment_settlement_paid_total", "SUM(total_paid_amount)"),
    }
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=list(rows[0]))
        with sqlite3.connect(":memory:") as connection:
            columns = ", ".join(rows[0])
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
            elif question["operation"] == "ratio":
                field = question["field"]
                denominator = (
                    "total_cohort_amount" if entity == "payment_settlement" else "billed_amount"
                )
                numerator = connection.execute(f"SELECT SUM({field}) FROM items").fetchone()[0]
                denominator_value = connection.execute(f"SELECT SUM({denominator}) FROM items").fetchone()[0]
                expected = numerator / denominator_value if denominator_value else None
                assert question["expected"] == pytest.approx(expected)
            else:
                values = [row[question["field"]] for row in rows if row[question["field"]] is not None]
                assert question["expected"] == (sum(values) if values else None)


def test_every_entity_enforces_network_or_matching_center_identity():
    payload = build_camadas_demo(structure_profile(), rows=400)
    model = SemanticModel.from_dict(payload["semantic_model"])
    assert len(model.rls_intents) == len(model.entities) == 4
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=list(rows[0]))
        query = QuerySpec(
            from_datasource=entity,
            select=[SelectItem(Expression(kind="field_ref", entity=entity, name=list(rows[0])[0]))],
        )
        network_rows = QueryExecutor(model, principal=principal()).execute(query, dataset).rows
        center_rows = (
            QueryExecutor(model, principal=principal("CARE-CENTER-01")).execute(query, dataset).rows
        )
        forbidden_rows = QueryExecutor(model, principal=principal("unknown-center")).execute(query, dataset).rows
        assert len(network_rows) == len(rows)
        assert len(center_rows) == sum(row["care_center"] == "CARE-CENTER-01" for row in rows)
        assert not forbidden_rows


def test_registers_through_demo_adapter_with_canonical_rls():
    payload = build_camadas_demo(structure_profile(), rows=400)
    totals = payload["datasets"]["aging_totals"]
    billed = sum(row["billed_amount"] for row in totals)
    center_billed = sum(row["billed_amount"] for row in totals if row["care_center"] == "CARE-CENTER-02")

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
        assert adapter.call("analysis_query", project_id=PROJECT_ID, query=value_query("aging_totals", "billed_amount"))["rows"] == [{"value": billed}]
        search = adapter.call("knowledge_search", project_id=PROJECT_ID, search="aging")
        assert any(item["id"] == "camadas-scope" for item in search["items"])
    with sqlite3.connect(":memory:") as connection:
        restricted = build_demo_adapter(connection, payload=payload, clinic="CARE-CENTER-02")
        assert restricted.call("analysis_query", project_id=PROJECT_ID, query=value_query("aging_totals", "billed_amount"))["rows"] == [{"value": center_billed}]
    with sqlite3.connect(":memory:") as connection, pytest.raises(ValueError, match="fictional clinic"):
        build_demo_adapter(connection, payload=payload, clinic="real-input")


@pytest.mark.parametrize(
    "change",
    [
        lambda profile: profile.pop("kind"),
        lambda profile: profile.update(kind="aggregate_profile"),
        lambda profile: profile.update(source_hashes=["nope"]),
        lambda profile: profile.pop("views"),
        lambda profile: profile.update(views={"unknown_view": {"dimensions": [], "measures": []}}),
        lambda profile: profile["views"]["aging_totals"].update(
            dimensions=VIEWS["aging_totals"]["dimensions"][:-1]
        ),
        lambda profile: profile["views"]["aging_totals"].update(
            measures=VIEWS["aging_totals"]["measures"] + ["mystery_amount"]
        ),
        lambda profile: profile["views"]["payment_settlement"].update(dimensions=None),
        lambda profile: profile.update(aging_buckets=1),
        lambda profile: profile.update(cohort_months=61),
        lambda profile: profile.update(insurers="five"),
    ],
)
def test_invalid_structures_are_rejected(change):
    profile = structure_profile()
    change(profile)
    with pytest.raises(ValueError):
        build_camadas_demo(profile, rows=100)


@pytest.mark.parametrize(
    "kwargs",
    [
        {"rows": 0},
        {"rows": True},
        {"rows": 200_001},
        {"seed": -1},
        {"seed": True},
        {"epoch": "not-a-date"},
    ],
)
def test_invalid_generation_parameters_are_rejected(kwargs):
    with pytest.raises(ValueError):
        build_camadas_demo(structure_profile(), **kwargs)
