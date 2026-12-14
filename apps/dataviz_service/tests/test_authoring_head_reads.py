
from __future__ import annotations

import json
import sqlite3
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Any
from unittest.mock import patch

import pytest

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    ResourceNotFoundError,
)
from apps.dataviz_service.governance.publication import PublicationConflictError
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_dataset_storage_contract import version
from apps.dataviz_service.tests.test_mcp_adapter import _adapter


class SQLCursor:

    def __init__(self, connection: sqlite3.Connection) -> None:
        self.cursor = connection.cursor()
        self.statements: list[str] = []
        self.ir_rows = 0

    def execute(self, sql: str, params: tuple[Any, ...]) -> None:
        self.statements.append(" ".join(sql.split()))
        self.cursor.execute(sql.replace("%s", "?"), params)

    def _decode(self, row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        result = dict(row)
        if "semantic_model" in result:
            self.ir_rows += 1
        for key in ("semantic_model", "presentation_ir", "interaction_ir"):
            if result.get(key) is not None:
                result[key] = json.loads(result[key])
        return result

    def fetchone(self) -> dict[str, Any] | None:
        return self._decode(self.cursor.fetchone())

    def fetchall(self) -> list[dict[str, Any]]:
        return [result for row in self.cursor.fetchall()
                if (result := self._decode(row)) is not None]


class SQLStore(pg.PostgresStore):
    def __init__(self, connection: sqlite3.Connection) -> None:
        self.connection = connection
        self.reads = SQLCursor(connection)

    @contextmanager
    def transaction(self, tenant_id: str) -> Iterator[SQLCursor]:
        yield self.reads


@pytest.fixture
def sql_store() -> Iterator[SQLStore]:
    with sqlite3.connect(":memory:") as connection:
        connection.row_factory = sqlite3.Row
        connection.execute("""CREATE TABLE projects (
            tenant_id TEXT, id TEXT, published_version INTEGER,
            PRIMARY KEY (tenant_id, id))""")
        connection.execute("""CREATE TABLE versions (
            tenant_id TEXT, project_id TEXT, id TEXT, version_number INTEGER,
            checksum TEXT, semantic_model TEXT, presentation_ir TEXT, interaction_ir TEXT,
            parent_version_id TEXT, created_by TEXT, message TEXT, created_at TEXT,
            UNIQUE (tenant_id, project_id, version_number))""")
        connection.execute("INSERT INTO projects VALUES ('tenant', 'project', 1)")
        for number in range(1, 1001):
            row = version(number, number)
            connection.execute("INSERT INTO versions VALUES (?,?,?,?,?,?,?,?,?,?,?,?)", (
                "tenant", "project", row["id"], number, row["checksum"],
                json.dumps(row["semantic_model"]), json.dumps(row["presentation_ir"]),
                json.dumps(row["interaction_ir"]), f"v{number - 1}" if number > 1 else None,
                "author", f"draft {number}", row["created_at"].isoformat(),
            ))
        yield SQLStore(connection)


def test_head_sql_limits_1000_versions_to_one_canonical_triple(sql_store):
    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as calls:
        head = sql_store.get_authoring_head("tenant", "project")
    assert calls.call_count == 1
    assert sql_store.reads.ir_rows == 1
    version_sql = [sql for sql in sql_store.reads.statements if "FROM versions" in sql]
    assert len(version_sql) == 1
    assert "WHERE tenant_id=%s AND project_id=%s" in version_sql[0]
    assert version_sql[0].endswith("ORDER BY version_number DESC LIMIT 1")
    assert not any(key in version_sql[0] for key in ("datasets", "render_plan", "runtime_results"))
    assert head["id"] == "v1000"
    assert head["version_number"] == 1000
    assert head["semantic"]["name"] == "model-1000"
    assert head["checksum"] == version(1000, 1000)["checksum"]

    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as calls:
        state = sql_store.get_authoring_state("tenant", "project")
    assert calls.call_count == 1000
    assert len(state["history"]) == 1000
    assert state["history"][-1] == state["head"] == head
    assert state["published_version"] == 1


@pytest.mark.parametrize("tenant,project", [
    ("foreign", "project"), ("tenant", "foreign"), ("tenant", "empty"),
])
def test_missing_or_foreign_head_fails_closed(sql_store, tenant, project):
    sql_store.connection.execute("INSERT INTO projects VALUES ('tenant', 'empty', NULL)")
    with pytest.raises(ResourceNotFoundError):
        sql_store.get_authoring_head(tenant, project)
    assert sql_store.reads.ir_rows == 0


@pytest.mark.parametrize("assignment", [
    "interaction_ir=NULL", "semantic_model='{}'", "checksum='corrupt'",
])
def test_invalid_latest_version_never_falls_back_to_valid_published_version(sql_store, assignment):
    sql_store.connection.execute(f"UPDATE versions SET {assignment} WHERE id='v1000'")
    with pytest.raises((PublicationConflictError, IdempotencyConflictError)):
        sql_store.get_authoring_head("tenant", "project")
    assert sql_store.reads.ir_rows == 1


def _consumers(sql_store, monkeypatch):
    store, auth, principal, analysis = analysis_fixture()
    monkeypatch.setattr(store, "get_authoring_head", sql_store.get_authoring_head, raising=False)

    def no_history(*args):
        pytest.fail("head-only consumers must not load history")

    monkeypatch.setattr(store, "get_authoring_state", no_history)
    adapter = _adapter(principal=principal)
    monkeypatch.setattr(adapter, "_store", store)
    monkeypatch.setattr(adapter, "_authorization", auth)
    return store, principal, analysis, adapter


def test_analysis_and_mcp_share_bounded_head_reads(sql_store, monkeypatch):
    _, principal, analysis, adapter = _consumers(sql_store, monkeypatch)
    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as calls:
        context = analysis.context(principal, " project ")
        snapshot = analysis.run(principal, "project", sum_query())
        inspected = adapter.inspect_project(project_id="project")
    assert calls.call_count == sql_store.reads.ir_rows == 3
    assert context["version_id"] == snapshot.version_ref == inspected["head"]["id"] == "v1000"
    assert context["semantic_model"]["name"] == "model-1000"
    assert snapshot.rows == ({"total": 20},)


def test_explicit_analysis_version_does_not_read_head(sql_store, monkeypatch):
    _, principal, analysis, _ = _consumers(sql_store, monkeypatch)
    assert analysis.run(principal, "project", sum_query(), version_id="version").version_ref == "version"
    assert sql_store.reads.statements == []


def test_head_reads_still_authorize_before_io_and_reject_revocation(sql_store, monkeypatch):
    store, principal, analysis, adapter = _consumers(sql_store, monkeypatch)
    with pytest.raises(AccessDeniedError):
        analysis.context(principal, "foreign")
    with pytest.raises(AccessDeniedError):
        adapter.inspect_project(project_id="foreign")
    assert sql_store.reads.statements == []
    store.revoke_on_execution = True
    with pytest.raises(AccessDeniedError):
        analysis.run(principal, "project", sum_query())
    assert store.executions == 1


def test_legacy_fake_stores_remain_supported():
    _, _, principal, analysis = analysis_fixture()
    assert analysis.context(principal, "project")["version_id"] == "version"
    assert analysis.run(principal, "project", sum_query()).rows == ({"total": 20},)
    adapter = _adapter()
    assert adapter.inspect_project(project_id="project-a")["head"]["id"] == "project-a-v1"
    assert len(adapter.list_versions(project_id="project-a")["versions"]) == 1


def test_same_project_in_other_tenant_and_other_project_do_not_change_head(sql_store):
    for tenant, project in (("foreign", "project"), ("tenant", "foreign")):
        sql_store.connection.execute("""INSERT INTO versions
            SELECT ?, ?, id || '-foreign', 9999, checksum, semantic_model, presentation_ir,
                interaction_ir, parent_version_id, created_by, message, created_at
            FROM versions WHERE tenant_id='tenant' AND project_id='project' AND id='v1000'
            """, (tenant, project))
    assert sql_store.get_authoring_head("tenant", "project")["id"] == "v1000"
    assert sql_store.reads.ir_rows == 1


def test_invalid_old_history_does_not_get_loaded_or_canonicalized(sql_store):
    sql_store.connection.execute("UPDATE versions SET semantic_model='{}' WHERE version_number<1000")
    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as calls:
        assert sql_store.get_authoring_head("tenant", "project")["id"] == "v1000"
    assert calls.call_count == sql_store.reads.ir_rows == 1


def test_cached_mcp_head_cannot_hide_corrupt_durable_content(sql_store, monkeypatch):
    _, _, _, adapter = _consumers(sql_store, monkeypatch)
    assert adapter.inspect_project(project_id="project")["head"]["id"] == "v1000"
    sql_store.connection.execute("""UPDATE versions SET semantic_model=? WHERE id='v1000'""",
        (json.dumps(version(999, 999)["semantic_model"]),))
    with pytest.raises(IdempotencyConflictError):
        adapter.inspect_project(project_id="project")


def test_context_version_check_and_missing_fast_head_do_not_fall_back(sql_store, monkeypatch):
    store, principal, analysis, _ = _consumers(sql_store, monkeypatch)
    with pytest.raises(ValueError, match="head actual"):
        analysis.context(principal, "project", version_id="v1")
    monkeypatch.setattr(store, "get_authoring_head", lambda tenant, project: None)
    with pytest.raises(ValueError, match="head is missing"):
        analysis.context(principal, "project")


def test_list_versions_keeps_history_when_fast_head_is_available(monkeypatch):
    adapter = _adapter()

    def no_head(*args):
        pytest.fail("list_versions must retain the history API")

    monkeypatch.setattr(adapter._store, "get_authoring_head", no_head, raising=False)
    result = adapter.list_versions(project_id="project-a")
    assert result["versions"][0]["id"] == "project-a-v1"
