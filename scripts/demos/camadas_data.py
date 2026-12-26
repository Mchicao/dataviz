
from __future__ import annotations

import hashlib
import json
import math
import random
import re
from datetime import date
from typing import Any

MODEL_SCHEMA_VERSION = "2.0.0"
SCHEMA_VERSION = "1.0.0"
NETWORK_IDENTITY = "synthetic-network"

VIEW_KEYS = {
    "aging_totals": "aging_row_id",
    "aging_insurer": "insurer_row_id",
    "aging_copay": "copay_row_id",
    "payment_settlement": "settlement_id",
}
VIEW_DIMENSIONS = {
    "aging_totals": (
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
    ),
    "aging_insurer": ("company", "care_center", "insurer", "cohort_year", "cohort_month", "aging_bucket"),
    "aging_copay": ("company", "care_center", "cohort_year", "cohort_month", "aging_bucket", "payment_class"),
    "payment_settlement": ("company", "care_center", "cohort_year", "cohort_month"),
}
VIEW_MEASURES = {
    "aging_totals": ("billed_amount", "settled_amount", "written_off_amount", "receivable_amount"),
    "aging_insurer": ("insurer_amount", "insurer_percentage"),
    "aging_copay": ("copay_amount", "copay_percentage"),
    "payment_settlement": (
        "total_cohort_amount",
        "total_paid_amount",
        "insurer_paid_amount",
        "patient_paid_amount",
    ),
}
COLUMNS: dict[str, tuple[str, ...]] = {
    view: (key, *VIEW_DIMENSIONS[view], *VIEW_MEASURES[view]) for view, key in VIEW_KEYS.items()
}
INTEGER_COLUMNS = frozenset({
    "urgency_admission_flag",
    "cohort_year",
    "cohort_month",
    "billed_amount",
    "settled_amount",
    "written_off_amount",
    "receivable_amount",
    "insurer_amount",
    "insurer_percentage",
    "copay_amount",
    "copay_percentage",
    "total_cohort_amount",
    "total_paid_amount",
    "insurer_paid_amount",
    "patient_paid_amount",
})
NULLABLE_COLUMNS: dict[str, frozenset[str]] = {
    "aging_totals": frozenset(),
    "aging_insurer": frozenset({"insurer_amount", "insurer_percentage"}),
    "aging_copay": frozenset({"copay_amount", "copay_percentage"}),
    "payment_settlement": frozenset(),
}
PARAMETER_SPECS: dict[str, tuple[int, int, int]] = {
    "companies": (1, 8, 2),
    "care_centers": (2, 12, 4),
    "insurers": (2, 12, 5),
    "aging_buckets": (2, 12, 5),
    "cohort_months": (1, 60, 24),
}

METRIC_DEFINITIONS = {
    "aging_totals_billed_total": "SUM of fictional billed amounts in one aging view; nulls excluded; all-null sums are null. Views are not additive across entities.",
    "aging_totals_settled_total": "SUM of fictional settled amounts; by construction settled + written_off + receivable equals billed within each row.",
    "aging_totals_written_off_total": "SUM of fictional written-off amounts; a fictional provisioning outcome, not a client figure.",
    "aging_totals_receivable_total": "SUM of fictional open receivable amounts in one view.",
    "aging_totals_settled_ratio": "SUM(settled_amount) / SUM(billed_amount): fictional settlement share with an explicit denominator. Zero billed returns null, not zero.",
    "aging_totals_written_off_ratio": "SUM(written_off_amount) / SUM(billed_amount); zero billed returns null.",
    "aging_totals_distinct_insurers": "COUNT_DISTINCT of fictional insurer labels in one view.",
    "aging_insurer_insurer_amount_total": "SUM of fictional insurer-segment amounts; nulls excluded; the insurer view is a segment of the aging population, not an addition to it.",
    "aging_insurer_average_insurer_percentage": "MEAN of fictional bucket-percentage values, excluding nulls. Denominator is the non-null row count.",
    "aging_copay_copay_amount_total": "SUM of fictional copay amounts; nulls excluded; the copay view is a segment, not an addition to other views.",
    "aging_copay_average_copay_percentage": "MEAN of fictional copay-percentage values, excluding nulls.",
    "payment_settlement_cohort_total": "SUM of fictional cohort-layer totals in the settlement view.",
    "payment_settlement_paid_total": "SUM of fictional paid amounts; by construction total_paid = insurer_paid + patient_paid and never exceeds the cohort layer total.",
    "payment_settlement_payment_ratio": "SUM(total_paid_amount) / SUM(total_cohort_amount): fictional turnover-style payment share; zero cohort returns null.",
}


def _hash(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(
            value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":")
        ).encode()
    ).hexdigest()


def _checksum(value: Any) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", value):
        raise ValueError("source SHA-256 hashes are required")
    return value.lower()


def _label(prefix: str, index: int) -> str:
    return f"{prefix}-{index + 1:02d}"


def _allocate(weights: list[float], total: int, minimum: int = 0) -> list[int]:
    if not weights:
        return []
    minimum = min(minimum, total // len(weights))
    remaining = total - minimum * len(weights)
    denominator = sum(weights)
    exact = [remaining * weight / denominator for weight in weights]
    counts = [minimum + math.floor(value) for value in exact]
    remainder = total - sum(counts)
    order = sorted(range(len(weights)), key=lambda index: (-(exact[index] % 1), index))
    for index in order[:remainder]:
        counts[index] += 1
    return counts


def _normalize(profile: dict[str, Any]) -> tuple[list[str], dict[str, int], list[str], str]:
    if not isinstance(profile, dict):
        raise ValueError("a structure-only source profile is required")
    if profile.get("kind") != "structure_only_profile":
        raise ValueError("profile kind must be structure_only_profile")
    hashes = profile.get("source_hashes")
    if not isinstance(hashes, list) or not 1 <= len(hashes) <= 8:
        raise ValueError("profile must declare between one and eight source hashes")
    source_hashes = sorted({_checksum(item) for item in hashes})
    declared = profile.get("views")
    if not isinstance(declared, dict) or not declared:
        raise ValueError("profile must declare at least one view")
    views: list[str] = []
    for name, section in declared.items():
        if name not in VIEW_KEYS:
            continue
        if not isinstance(section, dict):
            raise ValueError("view sections must be objects")
        dimensions = section.get("dimensions")
        measures = section.get("measures")
        if not isinstance(dimensions, list) or not isinstance(measures, list):
            raise ValueError("view dimensions and measures must be string lists")
        if sorted(dimensions) != sorted(VIEW_DIMENSIONS[name]):
            raise ValueError(f"{name} dimensions must match the generic profile contract exactly")
        if sorted(measures) != sorted(VIEW_MEASURES[name]):
            raise ValueError(f"{name} measures must match the generic profile contract exactly")
        if any(not isinstance(item, str) for item in (*dimensions, *measures)):
            raise ValueError("view dimensions and measures must be strings")
        views.append(name)
    if not views:
        raise ValueError("profile views must be a subset of the known camadas views")
    parameters: dict[str, int] = {}
    for name, (low, high, default) in PARAMETER_SPECS.items():
        value = profile.get(name, default)
        if type(value) is not int or not low <= value <= high:
            raise ValueError(f"{name} must be an integer between {low} and {high}")
        parameters[name] = value
    return views, parameters, source_hashes, _hash(profile)


def _cohort_grid(epoch: date, months: int) -> list[tuple[int, int]]:
    year, month = epoch.year, epoch.month
    cohorts: list[tuple[int, int]] = []
    for _ in range(months):
        cohorts.append((year, month))
        month -= 1
        if month == 0:
            year, month = year - 1, 12
    return sorted(cohorts)


def _weighted_label(rng: random.Random, prefix: str, count: int, head: float) -> str:
    labels = [_label(prefix, index) for index in range(count)]
    weights = [head] + [(1 - head) / (len(labels) - 1)] * (len(labels) - 1)
    return rng.choices(labels, weights=weights, k=1)[0]


def _company(rng: random.Random, companies: list[str]) -> str:
    if len(companies) == 1:
        return companies[0]
    return rng.choices(companies, weights=[0.6] + [0.4 / (len(companies) - 1)] * (len(companies) - 1), k=1)[0]


def _bucket(rng: random.Random, buckets: int) -> str:
    weights = [0.5**index for index in range(buckets)]
    return rng.choices([_label("AGING-BUCKET", index) for index in range(buckets)], weights=weights, k=1)[0]


def _generate_aging_totals(
    count: int,
    rng: random.Random,
    cohorts: list[tuple[int, int]],
    companies: list[str],
    centers: list[str],
    insurers: list[str],
    buckets: int,
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        year, month = rng.choice(cohorts)
        billed = rng.randint(100, 100_000) * 100
        settled = int(billed * rng.uniform(0.0, 0.85)) // 100 * 100
        written_off = int(billed * rng.uniform(0.0, 0.06)) // 100 * 100
        rows.append(
            {
                "aging_row_id": f"AGING-{index:06d}",
                "company": _company(rng, companies),
                "care_center": rng.choice(centers),
                "insurer": rng.choices(insurers, weights=[0.35] + [0.65 / (len(insurers) - 1)] * (len(insurers) - 1), k=1)[0],
                "agreement_class": _weighted_label(rng, "AGREEMENT-CLASS", 3, 0.5),
                "account_class": _weighted_label(rng, "ACCOUNT-CLASS", 3, 0.5),
                "payer_class": _weighted_label(rng, "PAYER-CLASS", 2, 0.55),
                "episode_class": _weighted_label(rng, "EPISODE-CLASS", 3, 0.4),
                "urgency_admission_flag": 1 if rng.random() < 0.35 else 0,
                "cohort_year": year,
                "cohort_month": month,
                "aging_bucket": _bucket(rng, buckets),
                "billed_amount": billed,
                "settled_amount": settled,
                "written_off_amount": written_off,
                "receivable_amount": billed - settled - written_off,
            }
        )
    return rows


def _generate_aging_insurer(
    count: int,
    rng: random.Random,
    cohorts: list[tuple[int, int]],
    companies: list[str],
    centers: list[str],
    insurers: list[str],
    buckets: int,
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        year, month = rng.choice(cohorts)
        rows.append(
            {
                "insurer_row_id": f"INS-{index:06d}",
                "company": _company(rng, companies),
                "care_center": rng.choice(centers),
                "insurer": rng.choices(insurers, weights=[0.35] + [0.65 / (len(insurers) - 1)] * (len(insurers) - 1), k=1)[0],
                "cohort_year": year,
                "cohort_month": month,
                "aging_bucket": _bucket(rng, buckets),
                "insurer_amount": None if rng.random() < 0.08 else rng.randint(10, 50_000) * 100,
                "insurer_percentage": None if rng.random() < 0.15 else rng.randint(0, 100),
            }
        )
    return rows


def _generate_aging_copay(
    count: int,
    rng: random.Random,
    cohorts: list[tuple[int, int]],
    companies: list[str],
    centers: list[str],
    buckets: int,
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        year, month = rng.choice(cohorts)
        rows.append(
            {
                "copay_row_id": f"COPAY-{index:06d}",
                "company": _company(rng, companies),
                "care_center": rng.choice(centers),
                "cohort_year": year,
                "cohort_month": month,
                "aging_bucket": _bucket(rng, buckets),
                "payment_class": _weighted_label(rng, "PAYMENT-CLASS", 2, 0.6),
                "copay_amount": None if rng.random() < 0.08 else rng.randint(5, 20_000) * 100,
                "copay_percentage": None if rng.random() < 0.15 else rng.randint(0, 100),
            }
        )
    return rows


def _generate_payment_settlement(
    count: int,
    rng: random.Random,
    cohorts: list[tuple[int, int]],
    companies: list[str],
    centers: list[str],
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for index in range(count):
        year, month = rng.choice(cohorts)
        cohort = rng.randint(100, 80_000) * 100
        insurer_paid = int(cohort * rng.uniform(0.15, 0.65)) // 100 * 100
        patient_paid = int(cohort * rng.uniform(0.02, 0.25)) // 100 * 100
        rows.append(
            {
                "settlement_id": f"SETTLE-{index:06d}",
                "company": _company(rng, companies),
                "care_center": rng.choice(centers),
                "cohort_year": year,
                "cohort_month": month,
                "total_cohort_amount": cohort,
                "total_paid_amount": insurer_paid + patient_paid,
                "insurer_paid_amount": insurer_paid,
                "patient_paid_amount": patient_paid,
            }
        )
    return rows


def _generate_view(
    view: str, count: int, rng: random.Random, parameters: dict[str, int], epoch: date
) -> list[dict[str, Any]]:
    cohorts = _cohort_grid(epoch, parameters["cohort_months"])
    companies = [_label("COMPANY", index) for index in range(parameters["companies"])]
    centers = [_label("CARE-CENTER", index) for index in range(parameters["care_centers"])]
    insurers = [_label("INSURER", index) for index in range(parameters["insurers"])]
    buckets = parameters["aging_buckets"]
    if view == "aging_totals":
        return _generate_aging_totals(count, rng, cohorts, companies, centers, insurers, buckets)
    if view == "aging_insurer":
        return _generate_aging_insurer(count, rng, cohorts, companies, centers, insurers, buckets)
    if view == "aging_copay":
        return _generate_aging_copay(count, rng, cohorts, companies, centers, buckets)
    return _generate_payment_settlement(count, rng, cohorts, companies, centers)


def _expr(
    kind: str,
    *,
    value: object = None,
    data_type: str = "unknown",
    name: str = "",
    entity: str = "",
    op: str = "",
    distinct: bool = False,
    children: tuple[dict[str, Any], ...] = (),
) -> dict[str, Any]:
    return {
        "kind": kind,
        "value": value,
        "data_type": data_type,
        "name": name,
        "entity": entity,
        "op": op,
        "distinct": distinct,
        "children": list(children),
    }


def _semantic_model(
    datasets: dict[str, list[dict[str, Any]]], provenance: dict[str, Any]
) -> dict[str, Any]:
    entities: list[dict[str, Any]] = []
    metrics: list[dict[str, Any]] = []
    policies: list[dict[str, Any]] = []
    for view in datasets:
        key = VIEW_KEYS[view]
        nullable = NULLABLE_COLUMNS[view]
        fields = [
            {
                "name": name,
                "data_type": "integer" if name in INTEGER_COLUMNS else "string",
                "is_key": name == key,
                "nullable": name in nullable,
                "hidden": False,
                "description": f"Synthetic. Generic role from the sanitized structure profile: {name}.",
                "source_column": "",
                "expression": None,
            }
            for name in COLUMNS[view]
        ]
        entities.append(
            {
                "name": view,
                "fields": fields,
                "grain": {
                    "fields": [key],
                    "description": "Generated synthetic row key; the source grain is not certified.",
                },
                "description": "Separate fictional aging view; views and segments are not additive.",
                "hidden": False,
            }
        )

        def ref(column: str, entity_name: str = view) -> dict[str, Any]:
            return _expr(
                "field_ref",
                entity=entity_name,
                name=column,
                data_type="integer" if column in INTEGER_COLUMNS else "string",
            )

        def aggregate(column: str, function: str = "sum") -> dict[str, Any]:
            return _expr(
                "agg",
                name=function,
                children=(ref(column),),
                data_type="decimal" if function == "avg" else "integer",
            )

        def ratio(numerator: str, denominator: str) -> dict[str, Any]:
            return _expr(
                "binary",
                op="div",
                data_type="decimal",
                children=(aggregate(numerator), aggregate(denominator)),
            )

        specs: list[tuple[str, dict[str, Any], str, str | None]]
        if view == "aging_totals":
            specs = [
                ("billed_total", aggregate("billed_amount"), "integer", None),
                ("settled_total", aggregate("settled_amount"), "integer", None),
                ("written_off_total", aggregate("written_off_amount"), "integer", None),
                ("receivable_total", aggregate("receivable_amount"), "integer", None),
                ("settled_ratio", ratio("settled_amount", "billed_amount"), "decimal", "0.0%"),
                (
                    "written_off_ratio",
                    ratio("written_off_amount", "billed_amount"),
                    "decimal",
                    "0.0%",
                ),
                ("distinct_insurers", aggregate("insurer", "count_distinct"), "integer", None),
            ]
        elif view == "aging_insurer":
            specs = [
                ("insurer_amount_total", aggregate("insurer_amount"), "integer", None),
                (
                    "average_insurer_percentage",
                    aggregate("insurer_percentage", "avg"),
                    "decimal",
                    None,
                ),
            ]
        elif view == "aging_copay":
            specs = [
                ("copay_amount_total", aggregate("copay_amount"), "integer", None),
                ("average_copay_percentage", aggregate("copay_percentage", "avg"), "decimal", None),
            ]
        else:
            specs = [
                ("cohort_total", aggregate("total_cohort_amount"), "integer", None),
                ("paid_total", aggregate("total_paid_amount"), "integer", None),
                ("payment_ratio", ratio("total_paid_amount", "total_cohort_amount"), "decimal", "0.0%"),
            ]
        for name, expression, data_type, format_string in specs:
            metrics.append(
                {
                    "name": f"{view}_{name}",
                    "expression": expression,
                    "entity": view,
                    "data_type": data_type,
                    "format_string": format_string or "",
                    "description": f"Synthetic. {METRIC_DEFINITIONS[f'{view}_{name}']}",
                    "hidden": False,
                }
            )
        identity = _expr("principal", name="id", data_type="string")
        network = _expr(
            "binary",
            op="eq",
            children=(
                identity,
                _expr("literal", value=NETWORK_IDENTITY, data_type="string"),
            ),
            data_type="boolean",
        )
        own_center = _expr(
            "binary", op="eq", children=(ref("care_center"), identity), data_type="boolean"
        )
        policies.append(
            {
                "name": f"{view}_demo_access",
                "entity": view,
                "expression": _expr(
                    "binary", op="or", children=(network, own_center), data_type="boolean"
                ),
                "roles": [],
                "description": "Synthetic demo authorization scope; network identity sees all care centers, a center identity sees its own rows. Not a privacy guarantee.",
            }
        )
    return {
        "schema_version": MODEL_SCHEMA_VERSION,
        "name": "Fictional receivables aging layers (synthetic)",
        "entities": entities,
        "relationships": [],
        "metrics": metrics,
        "parameters": [],
        "filters": [],
        "rls_intents": policies,
        "description": json.dumps({"kind": "synthetic", "provenance": provenance}, ensure_ascii=False),
    }


def _questions(datasets: dict[str, list[dict[str, Any]]]) -> list[dict[str, Any]]:
    questions: list[dict[str, Any]] = []
    for view, records in datasets.items():
        base = {"from_datasource": view}
        if view == "aging_totals":
            billed = sum(row["billed_amount"] for row in records)
            settled = sum(row["settled_amount"] for row in records)
            groups = sorted({row["care_center"] for row in records})
            questions.extend(
                [
                    {
                        **base,
                        "id": f"{view}-billed",
                        "question": f"What is the total fictional billed amount in {view}?",
                        "operation": "sum",
                        "field": "billed_amount",
                        "expected": billed if records else None,
                        "unit": "fictional CLP",
                        "family": "sum",
                        "split": "development",
                    },
                    {
                        **base,
                        "id": f"{view}-settled-ratio",
                        "question": f"What fictional share of billed amounts is settled in {view}?",
                        "operation": "ratio",
                        "field": "settled_amount",
                        "expected": settled / billed if billed else None,
                        "unit": "ratio",
                        "family": "ratio",
                        "split": "development",
                    },
                    {
                        **base,
                        "id": f"{view}-center-receivable",
                        "question": f"Break fictional receivables of {view} down by fictional care center.",
                        "operation": "sum",
                        "field": "receivable_amount",
                        "group_by": ["care_center"],
                        "expected": [
                            {
                                "care_center": center,
                                "value": sum(values)
                                if (
                                    values := [
                                        row["receivable_amount"]
                                        for row in records
                                        if row["care_center"] == center
                                    ]
                                )
                                else None,
                            }
                            for center in groups
                        ],
                        "unit": "fictional CLP",
                        "family": "grouped_sum",
                        "split": "heldout",
                    },
                    {
                        **base,
                        "id": f"{view}-bucket-occupancy",
                        "question": f"How is the fictional billed amount of {view} distributed across aging buckets?",
                        "operation": "sum",
                        "field": "billed_amount",
                        "group_by": ["aging_bucket"],
                        "expected": [
                            {
                                "aging_bucket": bucket,
                                "value": sum(values)
                                if (
                                    values := [
                                        row["billed_amount"]
                                        for row in records
                                        if row["aging_bucket"] == bucket
                                    ]
                                )
                                else None,
                            }
                            for bucket in sorted({row["aging_bucket"] for row in records})
                        ],
                        "unit": "fictional CLP",
                        "family": "grouped_sum",
                        "split": "heldout",
                    },
                ]
            )
        if view == "payment_settlement":
            cohort = sum(row["total_cohort_amount"] for row in records)
            paid = sum(row["total_paid_amount"] for row in records)
            questions.append(
                {
                    **base,
                    "id": f"{view}-payment-ratio",
                    "question": f"What fictional share of cohort layers is paid in {view}?",
                    "operation": "ratio",
                    "field": "total_paid_amount",
                    "expected": paid / cohort if cohort else None,
                    "unit": "ratio",
                    "family": "ratio",
                    "split": "development",
                }
            )
        if view in {"aging_insurer", "aging_copay"}:
            amount = "insurer_amount" if view == "aging_insurer" else "copay_amount"
            values = [row[amount] for row in records if row[amount] is not None]
            questions.append(
                {
                    **base,
                    "id": f"{view}-segment-total",
                    "question": f"What is the total fictional {amount.replace('_amount', '')} amount in {view}, excluding nulls?",
                    "operation": "sum",
                    "field": amount,
                    "expected": sum(values) if values else None,
                    "unit": "fictional CLP",
                    "family": "sum",
                    "split": "development",
                }
            )
    return questions


def build_camadas_demo(
    profile: dict[str, Any], *, seed: int = 42, rows: int = 5000, epoch: str = "2026-01-01"
) -> dict[str, Any]:
    if (
        type(seed) is not int
        or not 0 <= seed < 2**32
        or type(rows) is not int
        or not 1 <= rows <= 200_000
    ):
        raise ValueError("seed must be a uint32 and rows must be between one and 200000")
    if not isinstance(epoch, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", epoch):
        raise ValueError("epoch must be an ISO date in YYYY-MM-DD format")
    views, parameters, source_hashes, profile_hash = _normalize(profile)
    if rows < len(views):
        raise ValueError("row budget must retain at least one row per declared view")
    rng = random.Random(seed)
    counts = iter(_allocate([1.0] * len(views), rows, minimum=20))
    datasets = {
        view: _generate_view(view, next(counts), rng, parameters, date.fromisoformat(epoch))
        for view in views
    }
    provenance = {
        "source": "Structure-profile-grounded fictional generation; original records, labels, and figures are not copied.",
        "grounding": "partial: report-layer structure only; the tabular model was not readable, so distributions, bucket counts, cohort spans, and label values are invented demo choices.",
        "seed": seed,
        "epoch": epoch,
        "requested_rows": rows,
        "source_profile_sha256": profile_hash,
        "source_hashes": source_hashes,
        "view_parameters": dict(parameters),
        "scaling": "Exact synthetic row budget split evenly across declared views with a minimum per view; generated counts are not original counts.",
        "inferred_sampler_choices": "Each aging row partitions billed into settled + written_off + receivable, mirroring the paid/receivable/written-off split visible in the report gauges; settlement rows never pay more than the cohort layer. Bucket count and cohort span are demo parameters, not source facts. Percentages carry invented null shares; amounts are fresh rounded fictional integers with no negatives because none were observable in the report layer.",
        "limitations": "Not anonymization, representativeness, a source-fidelity certificate, or validation of the original dashboards. Separate views and segments are not additive. Rate denominators are explicit in metric definitions; zero denominators return null. Structure grounding is partial.",
    }
    documents = [
        {
            "id": "camadas-scope",
            "title": "Fictional receivables aging demo scope",
            "text": "The profile structure covers aging totals with a written-off split, insurer and copay segments, and cohort-layer settlements. The generated entities are separate views and segments; never add them to infer a real receivables position.",
        },
        {
            "id": "camadas-metric-dictionary",
            "title": "Settlement and payment semantics",
            "text": " ".join(METRIC_DEFINITIONS.values()),
        },
        {
            "id": "camadas-source-provenance",
            "title": "Grounding and reproducibility",
            "text": (
                f"Synthetic seed {seed}; fixed snapshot {epoch}; sanitized structure profile "
                f"SHA-256 {profile_hash}; source SHA-256 hashes {', '.join(source_hashes)}. "
                "Grounding is partial: report-layer structure only. No real record, identifier, "
                "or figure is present. This is an independent synthetic baseline, not final "
                "client validation."
            ),
        },
        {
            "id": "camadas-evidence-limits",
            "title": "Questions requiring more evidence",
            "text": "These rows do not establish real receivables, insurer behavior, collection performance, or causes of aging. Unknown metric denominators require clarification.",
        },
    ]
    return {
        "schema_version": SCHEMA_VERSION,
        "kind": "synthetic",
        "provenance": provenance,
        "datasets": datasets,
        "semantic_model": _semantic_model(datasets, provenance),
        "questions": _questions(datasets),
        "metric_definitions": dict(METRIC_DEFINITIONS),
        "knowledge_documents": documents,
    }
