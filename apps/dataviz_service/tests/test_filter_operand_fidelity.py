
from __future__ import annotations

from dataclasses import asdict
from datetime import date
from decimal import Decimal

import pytest

from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    UnsupportedQueryError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.snapshots import DatasetSnapshotStorage
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import Expression

ENTITY = "ledger"
ROWS = [
    {"id": "a", "amount": Decimal("0.10"), "units": 0, "paid": False, "day": date(2026, 1, 1)},
    {"id": "b", "amount": Decimal("0.20"), "units": 1, "paid": True, "day": date(2026, 2, 1)},
    {"id": "c", "amount": Decimal("1234567890.12"), "units": 2, "paid": True, "day": date(2026, 3, 1)},
    {"id": "d", "amount": None, "units": None, "paid": None, "day": None},
]


def _ids(dataset: Dataset) -> list[str]:
    return sorted(row["id"] for row in dataset.rows)


@pytest.fixture()
def run(tmp_path):
    dataset = Dataset.from_records(ENTITY, ROWS)
    storage = DatasetSnapshotStorage(InMemoryObjectBackend(), staging_directory=tmp_path / "staging")
    manifest = asdict(storage.prepare("synthetic-tenant", ENTITY, dataset).manifest)
    duck = DuckDBQueryExecutor(limits=DuckDBLimits(deadline_seconds=30.0, max_result_rows=100),
                               work_dir=tmp_path / "worker")

    def execute(op: str, field: str, values: list[object]) -> tuple[list[str], list[str] | Exception]:
        query = QuerySpec(from_datasource=ENTITY,
                          select=[SelectItem(Expression(kind="field_ref", name="id"), alias="id")],
                          filters=[Predicate(op, Expression(kind="field_ref", name=field), values)])
        legacy = QueryExecutor().execute(query, dataset)
        try:
            produced = duck.execute_snapshot(
                tenant_id="synthetic-tenant", version_id="v1", query=query, model=None, principal=None,
                rls_roles=frozenset(), storage=storage, manifest=manifest, dataset_name=ENTITY)
        except UnsupportedQueryError as exc:
            return _ids(legacy), exc
        return _ids(legacy), _ids(produced)

    return execute


@pytest.mark.parametrize(("op", "field", "values", "expected"), [
    ("eq", "amount", [0.1], ["a"]),
    ("in", "amount", [0.1, 0.2], ["a", "b"]),
    ("ne", "amount", [0.1], ["b", "c", "d"]),
    ("gte", "amount", [0.2], ["b", "c"]),
    ("lte", "amount", [0.1], ["a"]),
    ("between", "amount", [0.1, 0.2], ["a", "b"]),
    ("eq", "amount", [1234567890.12], ["c"]),
    ("eq", "units", [0], ["a"]),
    ("eq", "paid", [False], ["a"]),
    ("is_null", "units", [], ["d"]),
    ("is_not_null", "paid", [], ["a", "b", "c"]),
    ("between", "day", ["2026-01-15", "2026-03-01"], ["b", "c"]),
    ("gt", "day", ["2026-02-01"], ["c"]),
])
def test_filter_operands_match_typed_columns_in_both_executors(run, op, field, values, expected):
    legacy, produced = run(op, field, values)
    assert legacy == expected
    assert produced == expected


@pytest.mark.parametrize(("op", "field", "values"), [
    ("eq", "units", [False]),
    ("in", "paid", [0]),
    ("eq", "units", [True]),
])
def test_boolean_and_number_operands_never_cross_match(run, op, field, values):
    legacy, produced = run(op, field, values)
    assert legacy == []
    assert isinstance(produced, UnsupportedQueryError)
