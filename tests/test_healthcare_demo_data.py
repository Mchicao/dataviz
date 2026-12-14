from __future__ import annotations

import csv
import hashlib
import json
import random
import sqlite3
import subprocess
import sys
from collections import Counter
from pathlib import Path

import pytest

from scripts.demos.healthcare_data import (
    CLINICS,
    COLUMNS,
    SPECIALTIES,
    build_healthcare_demo,
    export_healthcare_demo,
)


def test_default_demo_has_slot_grain_and_consistent_operational_states() -> None:
    payload = build_healthcare_demo()
    rows = payload["rows"]
    assert payload["kind"] == "synthetic"
    assert payload["provenance"]["source"].startswith("Independent fictional generation")
    assert len(rows) == 90 * 3 * 4 * 8
    assert len({row["slot_id"] for row in rows}) == len(rows)
    groups = Counter((row["service_date"], row["clinic"], row["specialty"]) for row in rows)
    assert set(groups.values()) == {8}
    assert {row["clinic"] for row in rows} == set(CLINICS)
    assert {row["specialty"] for row in rows} == set(SPECIALTIES)
    assert {row["status"] for row in rows} == {"available", "attended", "cancelled", "no_show"}
    assert rows[0]["service_date"] == "2026-01-01"
    assert rows[-1]["service_date"] == "2026-03-31"
    for row in rows:
        assert tuple(row) == COLUMNS
        assert row["capacity_flag"] == 1
        assert row["scheduled_flag"] == sum(
            row[key] for key in ("attended_flag", "cancellation_flag", "no_show_flag")
        )
        assert row["scheduled_flag"] == int(row["status"] != "available")
        assert row["attended_flag"] == int(row["status"] == "attended")
        assert row["cancellation_flag"] == int(row["status"] == "cancelled")
        assert row["no_show_flag"] == int(row["status"] == "no_show")
        if row["status"] == "available":
            assert row["wait_days"] is None
        else:
            assert isinstance(row["wait_days"], int) and row["wait_days"] >= 0
        assert (row["revenue_clp"] > 0) == (row["status"] == "attended")


def test_generation_is_repeatable_without_changing_global_random_state() -> None:
    global_state = random.getstate()
    first = build_healthcare_demo(seed=20, days=3)
    assert first == build_healthcare_demo(seed=20, days=3)
    assert random.getstate() == global_state
    assert first["rows"] != build_healthcare_demo(seed=21, days=3)["rows"]
    first["metric_definitions"]["attended"] = "changed"
    assert build_healthcare_demo(seed=20, days=3)["metric_definitions"]["attended"] != "changed"


@pytest.mark.parametrize(
    "kwargs",
    [
        {"days": 0},
        {"days": 367},
        {"days": True},
        {"days": 1.5},
        {"seed": -1},
        {"seed": 2**32},
        {"seed": False},
        {"seed": "42"},
    ],
)
def test_generation_rejects_invalid_bounds_and_types(kwargs) -> None:
    with pytest.raises(ValueError):
        build_healthcare_demo(**kwargs)


def test_reference_answers_match_independent_sql_aggregations() -> None:
    payload = build_healthcare_demo(days=7)
    with sqlite3.connect(":memory:") as connection:
        connection.execute(
            "CREATE TABLE slots (clinic TEXT, specialty TEXT, capacity_flag INTEGER, scheduled_flag INTEGER, attended_flag INTEGER, cancellation_flag INTEGER, revenue_clp INTEGER, wait_days INTEGER)"
        )
        fields = (
            "clinic",
            "specialty",
            "capacity_flag",
            "scheduled_flag",
            "attended_flag",
            "cancellation_flag",
            "revenue_clp",
            "wait_days",
        )
        connection.executemany(
            "INSERT INTO slots VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            [tuple(row[field] for field in fields) for row in payload["rows"]],
        )
        for question in payload["questions"]:
            if question["operation"] == "ratio":
                actual = connection.execute(
                    f"SELECT 1.0 * SUM({question['numerator']}) / SUM({question['denominator']}) FROM slots"
                ).fetchone()[0]
                assert question["unit"] == "fraction"
                assert actual == pytest.approx(question["expected"])
            elif question.get("group_by"):
                dimension = question["group_by"][0]
                actual = connection.execute(
                    f"SELECT {dimension}, SUM({question['field']}) FROM slots GROUP BY {dimension} ORDER BY {dimension}"
                ).fetchall()
                assert [{dimension: key, "value": value} for key, value in actual] == question[
                    "expected"
                ]
            else:
                where = " WHERE scheduled_flag = 1" if question.get("filters") else ""
                actual = connection.execute(
                    f"SELECT {question['operation']}({question['field']}) FROM slots{where}"
                ).fetchone()[0]
                assert actual == pytest.approx(question["expected"])
    by_id = {question["id"]: question for question in payload["questions"]}
    scheduled = by_id["scheduled-total"]["expected"]
    attended = by_id["attended-total"]["expected"]
    cancelled = by_id["cancelled-total"]["expected"]
    capacity = by_id["capacity-total"]["expected"]
    assert 0 < attended < scheduled < capacity
    assert by_id["cancellation-rate"]["expected"] == cancelled / scheduled
    assert by_id["cancellation-rate"]["expected"] != cancelled / capacity
    assert by_id["capacity-utilization"]["expected"] == attended / capacity


def test_export_preserves_source_counts_values_and_hashes(tmp_path: Path) -> None:
    destination = tmp_path / "demo"
    manifest = export_healthcare_demo(destination, seed=3, days=2)
    payload = json.loads((destination / "healthcare.json").read_text(encoding="utf-8"))
    with (destination / "healthcare.csv").open(encoding="utf-8", newline="") as stream:
        csv_rows = list(csv.DictReader(stream))
    assert manifest["row_count"] == len(payload["rows"]) == len(csv_rows) == 192
    for source, exported in zip(payload["rows"], csv_rows, strict=True):
        assert exported == {
            field: "" if value is None else str(value) for field, value in source.items()
        }
    for filename, metadata in manifest["files"].items():
        raw = (destination / filename).read_bytes()
        assert len(raw) == metadata["bytes"]
        assert hashlib.sha256(raw).hexdigest() == metadata["sha256"]
    assert json.loads((destination / "manifest.json").read_text(encoding="utf-8")) == manifest


def test_export_refuses_existing_destination_without_changing_content(tmp_path: Path) -> None:
    destination = tmp_path / "existing"
    destination.mkdir()
    original = destination / "healthcare.json"
    original.write_bytes(b"original work")
    with pytest.raises(FileExistsError):
        export_healthcare_demo(destination, days=1)
    assert original.read_bytes() == b"original work"
    assert list(destination.iterdir()) == [original]


def test_cli_exports_a_small_demo(tmp_path: Path) -> None:
    destination = tmp_path / "cli-demo"
    command = [
        sys.executable,
        "scripts/demos/healthcare_data.py",
        "--days",
        "1",
        "--seed",
        "0",
        "--output",
        str(destination),
    ]
    result = subprocess.run(
        command,
        cwd=Path(__file__).resolve().parents[1],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert (
        json.loads((destination / "manifest.json").read_text(encoding="utf-8"))["row_count"] == 96
    )
