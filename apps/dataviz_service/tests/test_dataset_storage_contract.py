from __future__ import annotations

import copy
import json
from contextlib import contextmanager
from datetime import UTC, date, datetime
from decimal import Decimal

import pandas as pd
import pytest
from psycopg2.extras import Json

from apps.dataviz_service.storage import postgres as pg
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel


def version(number, amount):
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name=f"model-{number}")
    presentation = PresentationIR(doc_id="doc")
    interaction = InteractionIR(doc_id="doc")
    _, checksum = pg._publication_ir_payload(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict())
    return {"id": f"v{number}", "project_id": "project", "version_number": number,
            "checksum": checksum, "is_active": True, "created_at": datetime(2026, 10, 29, tzinfo=UTC),
            "semantic_model": semantic.to_dict(), "presentation_ir": presentation.to_dict(),
            "interaction_ir": interaction.to_dict(),
            "datasets": pg._serialize_datasets({"orders": Dataset.from_records("orders", [{"amount": amount}])}),
            "credential_scan": {"source": f"scan-{number}"}}


class AuthoringCursor:

    def __init__(self, rows):
        self.rows = rows
        self.result = None

    def execute(self, sql, params):
        for value in params:
            if isinstance(value, Json):
                value.dumps(value.adapted)
        if sql == "SELECT pg_advisory_xact_lock(%s)":
            self.result = None
        elif "FROM role_assignments" in sql and sql.endswith("AS allowed"):
            self.result = {"allowed": (
                params["t"], params["s"], params["r"], params["a"]
            ) == ("tenant", "project", "project", "author") and "revert" in params["permissions"]}
        elif "SELECT published_version" in sql:
            self.result = {"published_version": 1}
        elif "SELECT id FROM projects" in sql:
            self.result = {"id": "project"}
        elif "SELECT request_sha256" in sql:
            self.result = None
        elif "SELECT * FROM versions" in sql:
            self.result = self.rows[-1]
        elif "AND version_number=%s" in sql:
            target = self.rows[params[-1] - 1]
            columns = sql.split("SELECT", 1)[1].split("FROM", 1)[0]
            self.result = {name.strip(): target[name.strip()] for name in columns.split(",")}
        elif "INSERT INTO versions" in sql:
            self.result = {"id": params[2], "project_id": params[1], "version_number": params[3],
                           "checksum": params[4], "is_active": True,
                           "created_at": datetime(2026, 10, 29, tzinfo=UTC)}
            self.rows.append({**self.result, "semantic_model": params[5].adapted,
                              "presentation_ir": params[6].adapted, "interaction_ir": params[7].adapted,
                              "parent_version_id": params[8],
                              "datasets": params[13].adapted if params[13] else None,
                              "credential_scan": params[14].adapted if params[14] else None})
        elif "ORDER BY version_number" in sql:
            self.result = self.rows

    def fetchone(self):
        return self.result

    def fetchall(self):
        return self.result


def store_with_rows(rows):
    store = object.__new__(pg.PostgresStore)
    cursor = AuthoringCursor(rows)

    @contextmanager
    def transaction(_):
        yield cursor

    store.transaction = transaction
    return store


@pytest.mark.parametrize("empty_target", [False, True])
def test_rollback_restores_target_data_and_scan_not_head(empty_target):
    target, head = version(1, 12), version(2, 999)
    if empty_target:
        target.update(datasets=None, credential_scan={})
    original = copy.deepcopy([target, head])
    rows = [target, head]
    store = store_with_rows(rows)
    result = store.rollback_authoring_to_draft(
        "tenant", "project", principal_id="author", idempotency_key="restore",
        base_version=2, base_checksum=head["checksum"], target_version=1)
    restored = rows[-1]
    assert restored["datasets"] == target["datasets"]
    assert restored["credential_scan"] == target["credential_scan"]
    assert restored["checksum"] == result.checksum == target["checksum"]
    assert restored["semantic_model"] == target["semantic_model"]
    assert restored["presentation_ir"] == target["presentation_ir"]
    assert restored["interaction_ir"] == target["interaction_ir"]
    assert restored["parent_version_id"] == head["id"]
    assert rows[:2] == original
    state = store.get_authoring_state("tenant", "project")
    assert state["head"]["id"] == result.id
    assert state["head"]["checksum"] == target["checksum"]
    assert state["head"]["semantic"] == target["semantic_model"]


def test_query_read_decodes_native_values_before_execution():
    values = {"day": date(2026, 10, 29), "amount": Decimal("12.3400"),
              "time": pd.Timestamp("2026-10-29T10:00:00.123456789Z")}
    dataset = Dataset.from_records("orders", [values])
    serialized = pg._serialize_datasets({"orders": dataset})
    persisted = json.loads(Json(serialized).dumps(serialized))["orders"]
    cursor = AuthoringCursor([])
    cursor.result = {"status": "ready", "dataset": persisted, "semantic_model": None,
                     "presentation_ir": None, "interaction_ir": None, "checksum": None,
                     "runtime_revision": None}
    store = object.__new__(pg.PostgresStore)
    store._max_query_rows = 25

    @contextmanager
    def transaction(_):
        yield cursor

    store.transaction = transaction
    result = store.execute_query("tenant", "version", QuerySpec(from_datasource="orders"))
    assert result.rows == (values,)
    assert all(type(result.rows[0][key]) is type(value) for key, value in values.items())
