from __future__ import annotations

import json
import logging
import random
from dataclasses import replace
from decimal import Decimal

import pytest

from apps.dataviz_service.storage.postgres import DatasetPhysicalField
from apps.dataviz_service.tabular.csv import MAX_IMPORT_BYTES, MAX_IMPORT_ROWS
from apps.dataviz_service.tabular.postgres import _schema_drift, _schema_drift_python
from core.connectors import rust_postgres_compile as rust
from core.connectors.postgres import PostgresColumnInfo
from core.rust_binary import workspace_binary
from tests.test_postgres_sources import profile


@pytest.fixture
def binary(monkeypatch):
    path = workspace_binary("dataviz-query-compiler")
    if not path.is_file():
        pytest.skip("Build the locked query-compiler release binary.")
    monkeypatch.setenv(rust.BINARY_ENV, str(path))


def physical(name, kind, nullable=False, **kwargs):
    return DatasetPhysicalField(name, kind, nullable, **kwargs)


PROJECTION = (
    physical("id", "int64"),
    physical("text", "string", True),
    physical("amount", "decimal", precision=8, scale=2),
    physical("paid", "boolean"),
    physical("day", "date"),
    physical("zoned", "timestamp", time_unit="us", timezone="UTC"),
    physical("local", "timestamp", time_unit="us"),
)
COLUMNS = (
    PostgresColumnInfo("id", "integer", "bigint", False),
    PostgresColumnInfo("text", "string", "character varying", True),
    PostgresColumnInfo("amount", "decimal", "numeric", False, 8, 2),
    PostgresColumnInfo("paid", "boolean", "boolean", False),
    PostgresColumnInfo("day", "date", "date", False),
    PostgresColumnInfo("zoned", "datetime", "timestamp with time zone", False),
    PostgresColumnInfo("local", "datetime", "timestamp without time zone", False),
)


def outcome(call):
    try:
        return call()
    except (ValueError, KeyError, TypeError, OverflowError) as error:
        return type(error), str(error)


@pytest.mark.parametrize("columns", [
    COLUMNS,
    (*COLUMNS, PostgresColumnInfo("unused", "string", "text", False)),
    COLUMNS[1:],
    (replace(COLUMNS[0], neutral_type="float"), *COLUMNS[1:]),
    (*COLUMNS[:2], replace(COLUMNS[2], precision=9), *COLUMNS[3:]),
    (*COLUMNS[:5], replace(COLUMNS[5], source_type="timestamp without time zone"), COLUMNS[6]),
])
def test_schema_drift_matches_oracle_matrix(binary, columns):
    assert outcome(lambda: rust.schema_drift_native(PROJECTION, columns)) == outcome(
        lambda: _schema_drift_python(PROJECTION, columns),
    )


def test_schema_drift_prefers_missing_then_unknown_physical_type(binary):
    projection = (physical("id", "float64"),)
    for columns in ((), COLUMNS):
        assert outcome(lambda: rust.schema_drift_native(projection, columns)) == outcome(
            lambda: _schema_drift_python(projection, columns),
        )


def test_schema_drift_uses_its_own_shadow_mode(binary, monkeypatch, caplog):
    monkeypatch.setenv(rust.COMPILE_MODE_ENV, "python")
    monkeypatch.setenv(rust.SCHEMA_DRIFT_MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=rust.__name__):
        _schema_drift(PROJECTION, COLUMNS)
        with pytest.raises(ValueError, match=r"^Configured source schema drift detected\.$"):
            _schema_drift(PROJECTION, COLUMNS[1:])
    assert "op=schema_drift status=match outcome=value" in caplog.text
    assert "op=schema_drift status=match outcome=error" in caplog.text


@pytest.mark.parametrize("changes", [
    {},
    {"allowed_principals": frozenset()},
    {"label": "label\x1f"},
    {"label": "🧪" * 129},
    {"table_name": "a.b"},
    {"projection": ()},
    {"projection": (physical("ß", "int64"), physical("SS", "string"))},
    {"projection": (physical("measure", "float64"),)},
    {"projection": (physical("at", "timestamp", time_unit="ns"),)},
    {"max_rows": True},
    {"max_rows": MAX_IMPORT_ROWS + 1},
    {"max_bytes": MAX_IMPORT_BYTES + 1},
    {"max_seconds": float("nan")},
    {"max_seconds": Decimal("10.00000000000000000001")},
    {"max_seconds": "bad", "label": ""},
])
def test_profile_admission_matches_python_boundaries(binary, monkeypatch, changes):
    monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "python")
    baseline = profile()
    expected = outcome(lambda: replace(baseline, **changes))
    monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "rust")
    assert outcome(lambda: replace(baseline, **changes)) == expected


def test_seeded_admission_error_precedence(binary, monkeypatch):
    rng = random.Random(1038)
    monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "python")
    original = profile()
    for _ in range(6):
        changes = {
            "config": replace(original.config, sslmode=rng.choice(["verify-full", "require", "disable"]),
                              connect_timeout_seconds=rng.choice([0.99, 1, 10, 10.01])),
            "table_name": rng.choice(["orders", "a.b"]),
            "max_seconds": rng.choice([10, 0.5, "bad"]),
            "projection": rng.choice([PROJECTION, (physical("value", "float64"),)]),
        }
        monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "python")
        expected = outcome(lambda: replace(original, **changes))
        monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "rust")
        assert outcome(lambda: replace(original, **changes)) == expected


def test_profile_rejects_malformed_reply_before_arrow_schema(monkeypatch):
    monkeypatch.setenv(rust.PROFILE_ADMISSION_MODE_ENV, "rust")
    monkeypatch.setattr(rust, "_invoke", lambda _: json.dumps({
        "protocol": rust.PROTOCOL, "status": "ok", "result": {"admit": True},
    }).encode())
    monkeypatch.setattr("apps.dataviz_service.tabular.postgres._arrow_schema", lambda _: pytest.fail("Arrow schema ran"))
    with pytest.raises(rust.RustPostgresError, match="unsupported response"):
        profile()
