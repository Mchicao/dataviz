
from __future__ import annotations

import hashlib
import uuid
from contextlib import contextmanager
from datetime import UTC, datetime
from typing import Any

import pytest

from apps.dataviz_service.contracts import Project, Tenant, Version
from apps.dataviz_service.runtime.errors import (
    QueryInputTooLargeError,
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    RLSIntent,
    SemanticModel,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = (
    f"postgresql://dataviz_s04:s04_local@{S04_HOST}:{S04_PORT}/dataviz_s04"
)


class FakeCursor:

    def __init__(self, row: dict[str, Any] | None) -> None:
        self.row = row
        self.calls: list[tuple[str, tuple[Any, ...]]] = []

    def execute(self, statement: str, params: tuple[Any, ...] = ()) -> None:
        self.calls.append((statement, params))

    def fetchone(self) -> dict[str, Any] | None:
        return self.row


def _store_with_fake_row(
    row: dict[str, Any] | None, *, max_query_rows: int = 25
) -> tuple[PostgresStore, FakeCursor]:
    store = object.__new__(PostgresStore)
    store._max_query_rows = max_query_rows
    cursor = FakeCursor(row)

    @contextmanager
    def transaction(_tenant_id: str):
        yield cursor

    store.transaction = transaction
    return store, cursor


def _orders_query() -> QuerySpec:
    category = Expression(kind="field_ref", name="Category")
    sales_metric = Expression(kind="measure_ref", name="Sales")
    return QuerySpec(
        from_datasource="orders",
        select=[
            SelectItem(category, alias="Category"),
            SelectItem(sales_metric, alias="Sales"),
        ],
        filters=[Predicate(op="eq", expression=category, values=["North"])],
        group_by=[category],
    )


def _ready_row(with_semantic_model: bool = False) -> dict[str, Any]:
    row: dict[str, Any] = {
        "runtime_revision": "revision-a",
        "status": "ready",
        "dataset": {
            "name": "orders",
            "columns": ["Category", "Sales"],
            "rows": [
                {"Category": "North", "Sales": 100},
                {"Category": "South", "Sales": 200},
            ],
        },
        "semantic_model": None,
        "presentation_ir": None,
        "interaction_ir": None,
        "checksum": None,
    }
    if with_semantic_model:
        model = SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION,
            name="orders",
            entities=[Entity(name="orders", fields=[Field(name="Category"), Field(name="Sales")])],
            metrics=[
                Metric(
                    name="Sales",
                    entity="orders",
                    expression=Expression(
                        kind="agg",
                        name="sum",
                        children=(Expression(kind="field_ref", name="Sales"),),
                    ),
                )
            ],
        )
        row["semantic_model"] = model.to_dict()
    return row


def _deny_all_semantic_model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="orders",
        entities=[
            Entity(
                name="orders",
                fields=[Field(name="Category"), Field(name="Sales")],
            )
        ],
        rls_intents=[
            RLSIntent(
                name="deny_all",
                entity="orders",
                expression=Expression(kind="literal", value=False),
            )
        ],
    )


def test_execute_query_fails_closed_when_persisted_model_has_rls() -> None:
    row = _ready_row()
    row["semantic_model"] = _deny_all_semantic_model().to_dict()
    store, cursor = _store_with_fake_row(row)

    with pytest.raises(SemanticRLSUnavailableError):
        store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))

    assert len(cursor.calls) == 1


def test_runtime_payload_fails_closed_when_persisted_model_has_rls() -> None:
    store, cursor = _store_with_fake_row(
        {
            "render_plan": {"visuals": []},
            "runtime_results": {"visuals": {"secret": [{"Sales": 200}]}},
            "credential_scan": None,
            "semantic_model": _deny_all_semantic_model().to_dict(),
            "presentation_ir": None,
            "interaction_ir": None,
            "checksum": None,
        }
    )

    with pytest.raises(SemanticRLSUnavailableError):
        store.get_runtime_payload("tenant-a", "version-a")

    assert len(cursor.calls) == 1


def test_runtime_payload_without_rls_preserves_current_results() -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="orders",
        entities=[Entity(name="orders", fields=[Field(name="Sales")])],
    )
    store, _ = _store_with_fake_row(
        {
            "render_plan": {"visuals": ["sales"]},
            "runtime_results": {"visuals": {"sales": [{"Sales": 200}]}},
            "credential_scan": {"safe": True},
            "semantic_model": model.to_dict(),
            "presentation_ir": None,
            "interaction_ir": None,
            "checksum": None,
        }
    )

    assert store.get_runtime_payload("tenant-a", "version-a") == {
        "plan": {"visuals": ["sales"]},
        "results": {"visuals": {"sales": [{"Sales": 200}]}},
        "credential_scan": {"safe": True},
    }


def test_persisted_query_rehydrates_metrics_before_filter_execution() -> None:
    store, cursor = _store_with_fake_row(_ready_row(with_semantic_model=True))
    result = store.execute_query("tenant-a", "version-a", _orders_query())

    assert result.rows == ({"Category": "North", "Sales": 100},)
    assert len(cursor.calls) == 2


def test_execute_query_fetches_once_then_rechecks_only_the_revision() -> None:
    store, cursor = _store_with_fake_row(_ready_row())
    result = store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))

    assert [dict(row) for row in result.rows] == [
        {"Category": "North", "Sales": 100},
        {"Category": "South", "Sales": 200},
    ]
    assert len(cursor.calls) == 2
    validation, identity = cursor.calls[1]
    assert "AS runtime_revision" in validation
    assert "datasets ->" not in validation
    assert identity == ("tenant-a", "version-a")
    statement, params = cursor.calls[0]
    sql = " ".join(statement.lower().split())

    assert "select datasets" not in sql
    assert "datasets -> %s" in sql
    assert "jsonb_typeof" in sql
    assert "jsonb_array_length" in sql
    assert statement.count("%s") == len(params)
    assert "orders" in params
    assert "tenant-a" in params
    assert "version-a" in params
    assert 25 in params


@pytest.mark.parametrize(
    ("status", "dataset"),
    [
        ("missing", None),
        ("malformed", None),
        ("oversized", None),
        ("ready", {"name": "orders"}),
    ],
)
def test_execute_query_classifies_persisted_state_fail_closed(
    status: str, dataset: dict[str, Any] | None
) -> None:
    store, _ = _store_with_fake_row({"status": status, "dataset": dataset, "semantic_model": None})
    if status == "missing":
        with pytest.raises(NotImplementedError):
            store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))
    elif status == "oversized":
        with pytest.raises(QueryInputTooLargeError):
            store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))
    else:
        with pytest.raises(RuntimeMaterializationError):
            store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))


def test_execute_query_fails_closed_when_rows_are_not_row_mappings() -> None:
    row = {
        "status": "ready",
        "dataset": {"name": "orders", "columns": ["a"], "rows": [{"a": 1}, "not-a-mapping"]},
        "semantic_model": None,
    }
    store, _ = _store_with_fake_row(row)
    with pytest.raises(RuntimeMaterializationError):
        store.execute_query("tenant-a", "version-a", QuerySpec(from_datasource="orders"))


def test_constructor_validates_max_query_rows_before_opening_the_pool() -> None:
    with pytest.raises(ValueError, match="max_query_rows"):
        PostgresStore("postgresql://user:pass@127.0.0.1:1/db", max_query_rows=0)
    with pytest.raises(ValueError, match="max_query_rows"):
        PostgresStore("postgresql://user:pass@127.0.0.1:1/db", max_query_rows=-5)

requires_live_pg = pytest.mark.usefixtures("s04_listener")


def _live_store(*, max_query_rows: int) -> PostgresStore:
    store = PostgresStore(S04_DSN, max_query_rows=max_query_rows)
    store.migrate()
    return store


def _seed_materialized_version(
    store: PostgresStore,
    datasets: dict[str, Dataset],
    *,
    semantic_model: SemanticModel | None = None,
    runtime_results: dict[str, Any] | None = None,
) -> tuple[str, str]:
    suffix = uuid.uuid4().hex[:12]
    tenant_id = f"ar03-t-{suffix}"
    project_id = f"ar03-p-{suffix}"
    version_id = f"ar03-v-{suffix}"
    store.create_tenant(
        Tenant(id=tenant_id, name="AR-03 query contract", created_at=datetime.now(UTC))
    )
    store.create_project(
        Project(
            tenant_id=tenant_id,
            id=project_id,
            name="AR-03",
            created_at=datetime.now(UTC),
        )
    )
    store.create_version(
        tenant_id,
        Version(
            id=version_id,
            project_id=project_id,
            version_number=1,
            checksum=hashlib.sha256(b"ar03").hexdigest(),
            created_at=datetime.now(UTC),
        ),
    )
    store.materialize_version(
        tenant_id,
        version_id,
        render_plan={"visuals": []},
        runtime_results=runtime_results,
        datasets=datasets,
        semantic_model=semantic_model,
        presentation_ir=PresentationIR(doc_id=project_id) if semantic_model is not None else None,
        interaction_ir=InteractionIR(doc_id=project_id) if semantic_model is not None else None,
    )
    return tenant_id, version_id


def _cleanup_tenant(store: PostgresStore, tenant_id: str) -> None:
    with store.transaction(tenant_id) as cursor:
        cursor.execute("DELETE FROM tenants WHERE id = %s", (tenant_id,))


@requires_live_pg
def test_live_semantic_rls_fails_closed_for_query_and_precomputed_runtime() -> None:
    store = _live_store(max_query_rows=10)
    try:
        orders = Dataset(
            name="orders",
            columns=("Category", "Sales"),
            rows=({"Category": "North", "Sales": 100},),
        )
        tenant_id, version_id = _seed_materialized_version(
            store,
            {"orders": orders},
            semantic_model=_deny_all_semantic_model(),
            runtime_results={"visuals": {"sales": [{"Sales": 100}]}},
        )
        try:
            with pytest.raises(SemanticRLSUnavailableError):
                store.execute_query(
                    tenant_id, version_id, QuerySpec(from_datasource="orders")
                )
            with pytest.raises(SemanticRLSUnavailableError):
                store.get_runtime_payload(tenant_id, version_id)
        finally:
            _cleanup_tenant(store, tenant_id)
    finally:
        store.close()


@requires_live_pg
def test_live_query_enforces_exact_row_cap_per_requested_datasource() -> None:
    store = _live_store(max_query_rows=3)
    try:
        orders = Dataset(
            name="orders",
            columns=("Category", "Sales"),
            rows=tuple(
                {"Category": f"c{index}", "Sales": index} for index in range(3)
            ),
        )
        huge_sibling = Dataset(
            name="huge_sibling",
            columns=("Bucket",),
            rows=tuple({"Bucket": index} for index in range(500)),
        )
        tenant_id, version_id = _seed_materialized_version(
            store, {"orders": orders, "huge_sibling": huge_sibling}
        )
        try:
            result = store.execute_query(
                tenant_id, version_id, QuerySpec(from_datasource="orders")
            )
            assert len(result.rows) == 3
            with pytest.raises(QueryInputTooLargeError):
                store.execute_query(
                    tenant_id, version_id, QuerySpec(from_datasource="huge_sibling")
                )
            with pytest.raises(NotImplementedError):
                store.execute_query(
                    tenant_id, version_id, QuerySpec(from_datasource="unknown")
                )
        finally:
            _cleanup_tenant(store, tenant_id)

        over_cap = Dataset(
            name="orders",
            columns=("Category", "Sales"),
            rows=tuple(
                {"Category": f"c{index}", "Sales": index} for index in range(4)
            ),
        )
        tenant_id, version_id = _seed_materialized_version(store, {"orders": over_cap})
        try:
            with pytest.raises(QueryInputTooLargeError):
                store.execute_query(
                    tenant_id, version_id, QuerySpec(from_datasource="orders")
                )
        finally:
            _cleanup_tenant(store, tenant_id)
    finally:
        store.close()


@requires_live_pg
@pytest.mark.parametrize(
    "malformed",
    [
        "'{\"name\":\"orders\",\"columns\":[\"a\"],\"rows\":null}'::jsonb",
        "'{\"name\":\"orders\",\"columns\":[\"a\"]}'::jsonb",
    ],
)
def test_live_query_fails_closed_on_malformed_persisted_rows(malformed: str) -> None:
    store = _live_store(max_query_rows=10)
    try:
        orders = Dataset(
            name="orders", columns=("a",), rows=({"a": 1}, {"a": 2})
        )
        tenant_id, version_id = _seed_materialized_version(store, {"orders": orders})
        try:
            with store.transaction(tenant_id) as cursor:
                cursor.execute(
                    "UPDATE versions SET datasets = datasets || jsonb_build_object("
                    "'orders', " + malformed + ") WHERE id = %s",
                    (version_id,),
                )
            with pytest.raises(RuntimeMaterializationError):
                store.execute_query(
                    tenant_id, version_id, QuerySpec(from_datasource="orders")
                )
        finally:
            _cleanup_tenant(store, tenant_id)
    finally:
        store.close()
