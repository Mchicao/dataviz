
from __future__ import annotations

import argparse
import csv
import hashlib
import json
import random
from datetime import date, timedelta
from pathlib import Path
from typing import Any

CLINICS = ("CLINIC-A", "CLINIC-B", "CLINIC-C")
SPECIALTIES = ("General medicine", "Cardiology", "Dermatology", "Ophthalmology")
COLUMNS = (
    "slot_id",
    "service_date",
    "clinic",
    "specialty",
    "status",
    "capacity_flag",
    "scheduled_flag",
    "attended_flag",
    "cancellation_flag",
    "no_show_flag",
    "wait_days",
    "revenue_clp",
)
START_DATE = date(2026, 1, 1)
SLOTS_PER_COMBINATION = 8

METRIC_DEFINITIONS = {
    "capacity": "Count of offered capacity slots, including available and cancelled slots; sum(capacity_flag).",
    "scheduled": "Slots booked at some point: attended, cancelled, or no_show; sum(scheduled_flag).",
    "attended": "Slots marked attended; sum(attended_flag).",
    "cancelled": "Slots marked cancelled; sum(cancellation_flag). Cancellation does not remove capacity.",
    "no_show": "Booked slots marked no_show; sum(no_show_flag).",
    "capacity_utilization": "Attended / offered capacity, as a fraction; not booked / capacity.",
    "cancellation_rate": "Cancelled / scheduled, as a fraction; scheduled includes cancellations and no-shows.",
    "wait_days": "Booking-to-planned-visit lead time in whole days for scheduled slots, including cancellations and no-shows; null for available slots. Not observed queue waiting time.",
    "revenue_clp": "Invented realized revenue in integer CLP for attended slots only; not billed revenue, profit, or a real tariff.",
}


def build_healthcare_demo(seed: int = 42, days: int = 90) -> dict[str, Any]:
    if type(seed) is not int or not 0 <= seed <= 2**32 - 1:
        raise ValueError("seed must be an integer between 0 and 4294967295")
    if type(days) is not int or not 1 <= days <= 366:
        raise ValueError("days must be an integer between 1 and 366")
    rng = random.Random(seed)
    rows: list[dict[str, Any]] = []
    for day_index in range(days):
        service_date = START_DATE + timedelta(days=day_index)
        for clinic_index, clinic in enumerate(CLINICS):
            for specialty_index, specialty in enumerate(SPECIALTIES):
                for slot_index in range(SLOTS_PER_COMBINATION):
                    booking_probability = (
                        (0.80 if service_date.weekday() < 5 else 0.52)
                        - clinic_index * 0.025
                        + specialty_index * 0.01
                    )
                    scheduled = rng.random() < booking_probability
                    status = "available"
                    wait_days = None
                    revenue = 0
                    if scheduled:
                        cancellation_probability = (
                            0.065
                            + specialty_index * 0.01
                            + (0.12 * min(day_index, 89) / 89 if clinic_index == 2 else 0)
                        )
                        outcome = rng.random()
                        status = (
                            "cancelled"
                            if outcome < cancellation_probability
                            else "no_show"
                            if outcome < cancellation_probability + 0.055
                            else "attended"
                        )
                        wait_days = (
                            rng.randint(1, 18)
                            + clinic_index * 3
                            + specialty_index * 2
                            + (min(day_index, 89) // 21 if clinic_index == 2 else 0)
                        )
                        if status == "attended":
                            revenue = 25_000 + specialty_index * 12_000 + rng.randrange(6) * 1_000
                    rows.append(
                        {
                            "slot_id": f"S-{day_index:03d}-{clinic_index}-{specialty_index}-{slot_index}",
                            "service_date": service_date.isoformat(),
                            "clinic": clinic,
                            "specialty": specialty,
                            "status": status,
                            "capacity_flag": 1,
                            "scheduled_flag": int(scheduled),
                            "attended_flag": int(status == "attended"),
                            "cancellation_flag": int(status == "cancelled"),
                            "no_show_flag": int(status == "no_show"),
                            "wait_days": wait_days,
                            "revenue_clp": revenue,
                        }
                    )
    return {
        "schema_version": "1.0.0",
        "kind": "synthetic",
        "provenance": {
            "source": "Independent fictional generation; no client data, schemas, or business rules used.",
            "seed": seed,
            "days": days,
            "start_date": START_DATE.isoformat(),
            "grain": "One offered capacity slot per service_date, clinic, specialty, and slot index.",
            "slots_per_combination": SLOTS_PER_COMBINATION,
            "limitations": "Invented operational patterns and prices; not clinically or statistically representative. No patient or professional identities are present.",
            "planted_association": "CLINIC-C cancellation probability and booking lead time increase over calendar time. This generated association does not establish a real-world cause.",
        },
        "rows": rows,
        "questions": _reference_questions(rows),
        "metric_definitions": dict(METRIC_DEFINITIONS),
    }


def _reference_questions(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    totals = {
        field: sum(row[field] for row in rows)
        for field in (
            "capacity_flag",
            "scheduled_flag",
            "attended_flag",
            "cancellation_flag",
            "revenue_clp",
        )
    }
    questions: list[dict[str, Any]] = [
        {
            "id": identifier,
            "question": question,
            "operation": "sum",
            "field": field,
            "expected": totals[field],
        }
        for identifier, question, field in (
            ("capacity-total", "How many capacity slots were offered?", "capacity_flag"),
            (
                "scheduled-total",
                "How many slots were booked, including cancellations and no-shows?",
                "scheduled_flag",
            ),
            ("attended-total", "How many visits were attended?", "attended_flag"),
            ("cancelled-total", "How many booked visits were cancelled?", "cancellation_flag"),
            ("revenue-total", "What was the invented realized revenue in CLP?", "revenue_clp"),
        )
    ]
    lead_times = [row["wait_days"] for row in rows if row["scheduled_flag"]]
    questions.append(
        {
            "id": "booking-lead-time",
            "question": "What was the mean booking-to-planned-visit lead time for all booked slots?",
            "operation": "avg",
            "field": "wait_days",
            "filters": [{"field": "scheduled_flag", "op": "eq", "value": 1}],
            "expected": sum(lead_times) / len(lead_times) if lead_times else None,
        }
    )
    for identifier, question, field, dimension, values in (
        (
            "attended-by-clinic",
            "How many attended visits were recorded by clinic?",
            "attended_flag",
            "clinic",
            CLINICS,
        ),
        (
            "cancelled-by-specialty",
            "How many cancellations were recorded by specialty?",
            "cancellation_flag",
            "specialty",
            SPECIALTIES,
        ),
    ):
        questions.append(
            {
                "id": identifier,
                "question": question,
                "operation": "sum",
                "field": field,
                "group_by": [dimension],
                "expected": [
                    {
                        dimension: value,
                        "value": sum(row[field] for row in rows if row[dimension] == value),
                    }
                    for value in sorted(values)
                ],
            }
        )
    for identifier, question, numerator, denominator in (
        (
            "capacity-utilization",
            "What fraction of offered capacity resulted in attended visits?",
            "attended_flag",
            "capacity_flag",
        ),
        (
            "cancellation-rate",
            "What fraction of booked visits were cancelled?",
            "cancellation_flag",
            "scheduled_flag",
        ),
    ):
        questions.append(
            {
                "id": identifier,
                "question": question,
                "operation": "ratio",
                "numerator": numerator,
                "denominator": denominator,
                "expected": totals[numerator] / totals[denominator]
                if totals[denominator]
                else None,
                "unit": "fraction",
            }
        )
    return questions


def export_healthcare_demo(output_dir: Path, seed: int = 42, days: int = 90) -> dict[str, Any]:
    payload = build_healthcare_demo(seed=seed, days=days)
    output_dir.mkdir(parents=True, exist_ok=False)
    source = output_dir / "healthcare.json"
    source.write_text(
        json.dumps(payload, indent=2, ensure_ascii=False, allow_nan=False) + "\n", encoding="utf-8"
    )
    csv_path = output_dir / "healthcare.csv"
    with csv_path.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=COLUMNS)
        writer.writeheader()
        writer.writerows(payload["rows"])
    manifest = {
        "schema_version": "1.0.0",
        "kind": "synthetic",
        "row_count": len(payload["rows"]),
        "provenance": payload["provenance"],
        "files": {
            path.name: {
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "bytes": path.stat().st_size,
            }
            for path in (source, csv_path)
        },
    }
    (output_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    return manifest


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate fictional outpatient operations data without client-derived inputs.")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--days", type=int, default=90)
    parser.add_argument(
        "--output", type=Path, required=True, help="New directory for JSON, CSV, and hash manifest"
    )
    args = parser.parse_args()
    export_healthcare_demo(args.output, seed=args.seed, days=args.days)

if __name__ == "__main__":
    main()
