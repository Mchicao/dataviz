from __future__ import annotations

import copy
import csv
import hashlib
import json
import sqlite3
from datetime import UTC, date, datetime, timedelta
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression, SemanticModel
from scripts.demos.revenue_cycle_data import (
    COLUMNS,
    build_revenue_cycle_demo,
    export_revenue_cycle_demo,
)


def aggregate_profile():
    profiles = [
        {
            "field": "financial_value",
            "role": "financial_amount",
            "null_share": 0.1,
            "magnitude_shares": {"abs_1e3_to_1e4": 0.7, "abs_1e4_to_1e5": 0.25, "zero": 0.05},
            "sign_shares": {"negative": 0.4, "positive": 0.55, "zero": 0.05},
        },
        {
            "field": "episode",
            "role": "episode_identifier",
            "null_share": 0.2,
            "distinct_rounded_20": 200,
            "unique_among_non_null": False,
        },
        {
            "field": "clinic",
            "role": "category",
            "null_share": 0.0,
            "categories_at_least_20": 2,
            "largest_category_shares": [0.7, 0.3],
        },
        {
            "field": "company",
            "role": "category",
            "null_share": 0.0,
            "categories_at_least_20": 2,
            "largest_category_shares": [0.5, 0.5],
        },
        {
            "field": "document",
            "role": "category",
            "null_share": 0.1,
            "categories_at_least_20": 3,
            "largest_category_shares": [0.5, 0.3, 0.2],
        },
        {
            "field": "reference_date",
            "role": "date_candidate",
            "null_share": 0.1,
            "supported_month_span": ["2015-01", "2016-01"],
        },
    ]
    return {
        "source_sha256": "a" * 64,
        "minimum_group_size": 20,
        "shares_rounded_to": 0.05,
        "extracts": [
            {
                "extract_index": index,
                "extract_sha256": checksum * 64,
                "tables": [
                    {
                        "table_index": 0,
                        "row_count": count,
                        "columns": [
                            {"name": item["field"], "role": item["role"], "type": "TEXT"}
                            for item in profiles
                        ],
                        "profiles": copy.deepcopy(profiles) if count else [],
                    }
                ],
            }
            for index, checksum, count in ((0, "b", 1000), (1, "c", 50), (2, "d", 0))
        ],
    }


def principal(identity="synthetic-network"):
    return Principal(
        id=identity,
        tenant_id="fictional",
        issuer="https://issuer.invalid",
        audiences=frozenset({"dataviz"}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def test_required_profile_and_exact_scaled_view_budget_preserve_empty_case():
    profile = aggregate_profile()
    before = copy.deepcopy(profile)
    payload = build_revenue_cycle_demo(profile, rows=240)
    assert profile == before
    assert set(payload["datasets"]) == {"view_00", "view_01", "view_02"}
    assert sum(map(len, payload["datasets"].values())) == 240
    assert len(payload["datasets"]["view_00"]) > len(payload["datasets"]["view_01"]) >= 20
    assert payload["datasets"]["view_02"] == []
    assert payload["semantic_model"]["relationships"] == []
    assert payload["kind"] == "synthetic"
    assert payload["provenance"]["source_hashes"] == ["a" * 64]
    assert len(payload["provenance"]["source_profile_sha256"]) == 64
    assert "not additive" in payload["provenance"]["limitations"]


def test_fresh_grain_signed_nullable_values_and_episode_repetition():
    payload = build_revenue_cycle_demo(aggregate_profile(), rows=500)
    ids = set()
    for entity, rows in payload["datasets"].items():
        assert all(tuple(row) == COLUMNS for row in rows)
        assert all(row["financial_item_id"] not in ids for row in rows)
        ids.update(row["financial_item_id"] for row in rows)
        if not rows:
            continue
        assert len({row["financial_item_id"] for row in rows}) == len(rows)
        values = [row["amount_clp"] for row in rows]
        assert None in values and 0 in values
        assert any(value is not None and value < 0 for value in values)
        assert any(value is not None and value > 0 for value in values)
        assert all(value is None or type(value) is int for value in values)
        episodes = [row["episode_id"] for row in rows if row["episode_id"] is not None]
        assert len(set(episodes)) < len(episodes)
        assert any(row["episode_id"] is None for row in rows)
        assert all(row["clinic"].startswith("CLINIC-") for row in rows)
        for row in rows:
            if row["service_date"] is None:
                assert row["age_days"] is None
            else:
                assert (
                    row["age_days"]
                    == (date(2026, 1, 1) - date.fromisoformat(row["service_date"])).days
                )
                assert 0 <= row["age_days"] <= 395
    assert len(ids) == 500


def test_determinism_epoch_shift_and_no_original_values_or_labels_leak():
    profile = aggregate_profile()
    profile["private_records"] = [
        {"patient_name": "ORIGINAL_LABEL_DO_NOT_COPY", "amount": 123456789.12}
    ]
    first = build_revenue_cycle_demo(profile, rows=120, seed=12)
    assert first == build_revenue_cycle_demo(profile, rows=120, seed=12)
    assert first["datasets"] != build_revenue_cycle_demo(profile, rows=120, seed=13)["datasets"]
    encoded = json.dumps(first)
    assert "ORIGINAL_LABEL_DO_NOT_COPY" not in encoded
    assert "financial_value" not in encoded
    shifted = build_revenue_cycle_demo(profile, rows=120, seed=12, epoch="2027-01-01")
    for entity in first["datasets"]:
        for left, right in zip(first["datasets"][entity], shifted["datasets"][entity], strict=True):
            assert left["age_days"] == right["age_days"]
            assert left["amount_clp"] == right["amount_clp"]
            if left["service_date"]:
                assert (
                    date.fromisoformat(right["service_date"])
                    - date.fromisoformat(left["service_date"])
                ).days == 365


def test_rounded_supported_zero_weight_tail_is_retained():
    profile = aggregate_profile()
    field = profile["extracts"][0]["tables"][0]["profiles"][0]
    field["sign_shares"] = {"positive": 1.0, "negative": 0.0, "zero": 0.0}
    field["null_share"] = 1.0
    values = [
        row["amount_clp"]
        for row in build_revenue_cycle_demo(profile, rows=1000)["datasets"]["view_00"]
    ]
    assert None in values
    assert any(value is not None and value < 0 for value in values)
    assert 0 in values
    assert any(value is not None and value > 0 for value in values)


def test_missing_supported_fields_are_not_fabricated_as_source_evidence():
    profile = aggregate_profile()
    table = profile["extracts"][1]["tables"][0]
    table["profiles"] = []
    payload = build_revenue_cycle_demo(profile, rows=120)
    for row in payload["datasets"]["view_01"]:
        assert (
            row["amount_clp"] is row["episode_id"] is row["service_date"] is row["age_days"] is None
        )
        assert row["clinic"] == "CLINIC-UNASSIGNED"


def test_recipe_answers_and_canonical_metrics_match_independent_sql():
    payload = build_revenue_cycle_demo(aggregate_profile(), rows=240)
    model = SemanticModel.from_dict(payload["semantic_model"])
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=COLUMNS)
        with sqlite3.connect(":memory:") as connection:
            connection.execute(
                "CREATE TABLE items (episode_id TEXT, clinic TEXT, amount_clp INTEGER, age_days INTEGER)"
            )
            connection.executemany(
                "INSERT INTO items VALUES (?,?,?,?)",
                [
                    (row["episode_id"], row["clinic"], row["amount_clp"], row["age_days"])
                    for row in rows
                ],
            )
            expected = connection.execute(
                "SELECT SUM(amount_clp), COUNT(DISTINCT episode_id), AVG(age_days) FROM items"
            ).fetchone()
            for suffix, value in zip(
                ("signed_balance", "distinct_episodes", "average_age_days"), expected, strict=True
            ):
                query = QuerySpec(
                    from_datasource=entity,
                    select=[
                        SelectItem(
                            Expression(kind="measure_ref", name=f"{entity}_{suffix}"), alias="value"
                        )
                    ],
                )
                actual = (
                    QueryExecutor(model, principal=principal())
                    .execute(query, dataset)
                    .rows[0]["value"]
                )
                assert actual == pytest.approx(value) if value is not None else actual is None
            clinic_expected = connection.execute(
                "SELECT SUM(amount_clp) FROM items WHERE clinic='CLINIC-01'"
            ).fetchone()[0]
            clinic_query = QuerySpec(
                from_datasource=entity,
                select=[
                    SelectItem(
                        Expression(kind="measure_ref", name=f"{entity}_clinic_balance"),
                        alias="value",
                    )
                ],
            )
            assert (
                QueryExecutor(model, principal=principal())
                .execute(clinic_query, dataset)
                .rows[0]["value"]
                == clinic_expected
            )
            for question in (
                item for item in payload["questions"] if item["from_datasource"] == entity
            ):
                if question.get("group_by"):
                    grouped = connection.execute(
                        "SELECT clinic,SUM(amount_clp) FROM items GROUP BY clinic ORDER BY clinic"
                    ).fetchall()
                    assert question["expected"] == [
                        {"clinic": clinic, "value": value} for clinic, value in grouped
                    ]
                else:
                    position = {"sum": 0, "count_distinct": 1, "avg": 2}[question["operation"]]
                    assert question["expected"] == expected[position]


def test_every_entity_enforces_network_or_matching_clinic_identity():
    payload = build_revenue_cycle_demo(aggregate_profile(), rows=240)
    model = SemanticModel.from_dict(payload["semantic_model"])
    assert len(model.rls_intents) == len(model.entities) == 3
    for entity, rows in payload["datasets"].items():
        dataset = Dataset.from_records(entity, rows, columns=COLUMNS)
        query = QuerySpec(
            from_datasource=entity,
            select=[
                SelectItem(Expression(kind="field_ref", entity=entity, name="financial_item_id"))
            ],
        )
        network_rows = QueryExecutor(model, principal=principal()).execute(query, dataset).rows
        clinic_rows = (
            QueryExecutor(model, principal=principal("CLINIC-01")).execute(query, dataset).rows
        )
        forbidden_rows = (
            QueryExecutor(model, principal=principal("unknown-clinic")).execute(query, dataset).rows
        )
        assert len(network_rows) == len(rows)
        assert len(clinic_rows) == sum(row["clinic"] == "CLINIC-01" for row in rows)
        assert not forbidden_rows


def test_metadata_adds_hashes_without_exporting_source_paths_or_names():
    profile = {
        "aggregate_profile": aggregate_profile(),
        "metadata_profile": {
            "tableau": [{"source": "PRIVATE_ORIGINAL_PATH.twb", "sha256": "e" * 64}],
            "pbix": [{"source": "PRIVATE_ORIGINAL_NAME.pbix", "sha256": "f" * 64}],
        },
    }
    payload = build_revenue_cycle_demo(profile, rows=100)
    assert payload["provenance"]["source_hashes"] == [character * 64 for character in "aef"]
    assert "PRIVATE_ORIGINAL" not in json.dumps(payload)
    assert len(payload["knowledge_documents"]) >= 3
    assert all(
        set(document) == {"id", "title", "text"} for document in payload["knowledge_documents"]
    )


@pytest.mark.parametrize(
    "change",
    [
        lambda profile: profile.pop("source_sha256"),
        lambda profile: profile.update(source_sha256="bad"),
        lambda profile: profile.update(shares_rounded_to=float("nan")),
        lambda profile: profile.update(minimum_group_size=1),
        lambda profile: profile.update(extracts=[]),
        lambda profile: profile.update(extracts=[None]),
        lambda profile: profile.update(minimum_group_size="twenty"),
        lambda profile: profile["extracts"][0].update(extract_sha256="bad"),
        lambda profile: profile["extracts"][0]["tables"][0].update(row_count=-1),
        lambda profile: profile["extracts"][0]["tables"][0]["profiles"][0].update(null_share=2),
        lambda profile: profile["extracts"][0]["tables"][0]["profiles"][0].update(
            magnitude_shares={"unrecognized": 1}
        ),
    ],
)
def test_invalid_or_missing_grounding_is_rejected(change):
    profile = aggregate_profile()
    change(profile)
    with pytest.raises(ValueError):
        build_revenue_cycle_demo(profile, rows=100)


@pytest.mark.parametrize(
    "kwargs",
    [
        {"rows": 0},
        {"rows": 1},
        {"rows": True},
        {"rows": 200_001},
        {"seed": -1},
        {"seed": True},
        {"epoch": "invalid"},
    ],
)
def test_invalid_generation_parameters_are_rejected(kwargs):
    with pytest.raises(ValueError):
        build_revenue_cycle_demo(aggregate_profile(), **kwargs)


def test_exported_csv_preserves_counts_values_and_hashes_without_overwrite(tmp_path: Path):
    destination = tmp_path / "demo"
    manifest = export_revenue_cycle_demo(aggregate_profile(), destination, rows=100)
    payload = json.loads((destination / "revenue_cycle.json").read_text(encoding="utf-8"))
    for entity, rows in payload["datasets"].items():
        with (destination / f"{entity}.csv").open(encoding="utf-8", newline="") as stream:
            exported = list(csv.DictReader(stream))
        assert len(exported) == manifest["row_counts"][entity] == len(rows)
        for source, target in zip(rows, exported, strict=True):
            assert target == {
                key: "" if value is None else str(value) for key, value in source.items()
            }
    for filename, metadata in manifest["files"].items():
        raw = (destination / filename).read_bytes()
        assert hashlib.sha256(raw).hexdigest() == metadata["sha256"]
        assert len(raw) == metadata["bytes"]
    existing = (destination / "revenue_cycle.json").read_bytes()
    with pytest.raises(FileExistsError):
        export_revenue_cycle_demo(aggregate_profile(), destination, rows=100)
    assert (destination / "revenue_cycle.json").read_bytes() == existing
