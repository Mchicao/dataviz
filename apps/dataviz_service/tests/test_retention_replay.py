
from __future__ import annotations

import json
import re
import sqlite3
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from typing import Any

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.agent_tools.proposal import (
    Proposal,
    proposal_identity_payload,
    proposal_sha256,
)
from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.storage import postgres as pg
from core.authoring.diff import preview
from core.authoring.operations import add_parameter, materialize
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, DataType, Parameter, SemanticModel

NOW = datetime(2026, 11, 1, tzinfo=UTC)
STALE = NOW - timedelta(days=90)
HORIZON = timedelta(days=30)


class SQLCursor:

    def __init__(self, connection: sqlite3.Connection, statements: list[str]) -> None:
        self.cursor = connection.cursor()
        self.statements = statements

    def execute(self, statement: str, params: tuple[Any, ...] | dict[str, Any] = ()) -> None:
        self.statements.append(" ".join(statement.split()))
        if isinstance(params, dict) and "FROM role_assignments" in statement and "AS allowed" in statement:
            self.cursor.execute(
                "SELECT EXISTS (SELECT 1 FROM permission_assignments "
                "WHERE tenant_id = ? AND resource_id = ? AND principal_id = ? "
                "AND scope = ? AND permission IN (SELECT value FROM json_each(?))) AS allowed",
                (params["t"], params["r"], params["a"], params["s"], json.dumps(params["permissions"])),
            )
            return
        statement = re.sub(r" FOR (?:UPDATE(?: SKIP LOCKED)?|SHARE)", "", statement)
        statement = statement.replace("proposal_payload ? 'candidate'",
                                      "json_type(proposal_payload, '$.candidate') IS NOT NULL")
        statement = statement.replace("jsonb_typeof(input)", "json_type(input)")
        statement = statement.replace("clock_timestamp()", "'2026-11-01T00:00:00+00:00'")
        statement = statement.replace("now()", "'2026-11-01T00:00:00+00:00'")
        values = tuple(value.dumps(value.adapted) if isinstance(value, Json)
                       else value.isoformat() if isinstance(value, datetime) else value
                       for value in params)
        self.cursor.execute(statement.replace("%s", "?"), values)

    @property
    def rowcount(self) -> int:
        return self.cursor.rowcount

    def _decode(self, row: sqlite3.Row | None) -> dict[str, Any] | None:
        if row is None:
            return None
        result = dict(row)
        for key in ("input", "checkpoint", "result", "proposal_payload", "semantic_model",
                    "presentation_ir", "interaction_ir"):
            if result.get(key) is not None:
                result[key] = json.loads(result[key])
        return result

    def fetchone(self) -> dict[str, Any] | None:
        return self._decode(self.cursor.fetchone())

    def fetchall(self) -> list[dict[str, Any]]:
        return [self._decode(row) for row in self.cursor.fetchall()]


class SQLStore(pg.PostgresStore):
    def __init__(self, connection: sqlite3.Connection) -> None:
        self.connection = connection
        self.statements: list[str] = []

    @contextmanager
    def transaction(self, tenant_id: str) -> Iterator[SQLCursor]:
        with self.connection:
            yield SQLCursor(self.connection, self.statements)


@pytest.fixture
def store() -> Iterator[SQLStore]:
    with sqlite3.connect(":memory:") as connection:
        connection.row_factory = sqlite3.Row
        connection.create_function("pg_advisory_xact_lock", 1, lambda key: None)
        connection.executescript("""
            CREATE TABLE tenants (id TEXT PRIMARY KEY, status TEXT NOT NULL DEFAULT 'active');
            INSERT INTO tenants (id) VALUES ('tenant'), ('other');
            CREATE TABLE projects (tenant_id TEXT, id TEXT, published_version INTEGER);
            INSERT INTO projects VALUES ('tenant','project',NULL);
            CREATE TABLE permission_assignments (
                tenant_id TEXT, principal_id TEXT, scope TEXT, resource_id TEXT, permission TEXT);
            INSERT INTO permission_assignments VALUES
                ('tenant','human','project','project','author'),
                ('tenant','wrong','project','project','author'),
                ('tenant','agent','project','project','author');
            CREATE TABLE versions (tenant_id TEXT, project_id TEXT, id TEXT,
                version_number INTEGER, checksum TEXT, is_active BOOLEAN DEFAULT 1,
                created_at TEXT, semantic_model TEXT, presentation_ir TEXT, interaction_ir TEXT);
            CREATE TABLE api_quotas (tenant_id TEXT, concurrent_jobs INTEGER);
            INSERT INTO api_quotas VALUES ('tenant',0);
            CREATE TABLE jobs (tenant_id TEXT, id TEXT, project_id TEXT DEFAULT 'project',
                version_id TEXT DEFAULT 'version', job_type TEXT DEFAULT 'TABLEAU_IMPORT',
                input TEXT, input_sha256 TEXT, checkpoint TEXT, result TEXT, status TEXT,
                idempotency_key TEXT, max_attempts INTEGER DEFAULT 3, attempt INTEGER DEFAULT 2,
                created_at TEXT, started_at TEXT, completed_at TEXT, error_code TEXT,
                error_message TEXT, lease_token TEXT, lease_expires_at TEXT);
            CREATE TABLE agent_proposals (tenant_id TEXT, proposal_id TEXT, doc_id TEXT,
                project_id TEXT, proposal_type TEXT, base_version INTEGER, base_checksum TEXT,
                head_checksum TEXT, proposal_payload TEXT, proposal_sha256 TEXT, status TEXT,
                author TEXT, created_at TEXT, decided_at TEXT, decided_by TEXT, draft_version_id TEXT);
            CREATE TABLE enterprise_refresh_schedules (tenant_id TEXT, id TEXT, generation TEXT,
                enabled BOOLEAN, project_id TEXT, version_id TEXT, source_id TEXT);
        """)
        yield SQLStore(connection)


def seed_job(store: SQLStore, job_id: str = "job", *, tenant: str = "tenant",
             status: str = "COMPLETED", closed: datetime | None = STALE,
             payload: dict[str, Any] | None = None, job_type: str = "TABLEAU_IMPORT") -> dict:
    with store.transaction(tenant) as cursor:
        cursor.execute("""INSERT INTO jobs (tenant_id,id,input,checkpoint,result,status,
            idempotency_key,created_at,completed_at,error_code,error_message,job_type)
            VALUES (%s,%s,%s,%s,%s,%s,%s,%s,%s,'ERR','original error',%s)""",
            (tenant, job_id, Json(payload if payload is not None else {"large": [1, True, None]}),
             Json({"large_checkpoint": [1, 2, 3]}), Json({"arbitrary": {"keys": [0, False, None]}}),
             status, f"key-{job_id}", STALE, closed, job_type))
    return job_row(store, job_id, tenant)


def job_row(store: SQLStore, job_id: str = "job", tenant: str = "tenant") -> dict:
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT * FROM jobs WHERE tenant_id=%s AND id=%s", (tenant, job_id))
        return cursor.fetchone()


def replay_job(store: SQLStore, payload: dict | None = None, **changes):
    request = dict(tenant_id="tenant", job_id="not-the-identity", project_id="project",
                   version_id="version", job_type="TABLEAU_IMPORT",
                   input_payload=payload if payload is not None else {"large": [1, True, None]},
                   idempotency_key="key-job", max_attempts=3)
    return store.enqueue_job(**(request | changes))


@pytest.mark.parametrize("status", ["COMPLETED", "FAILED", "CANCELLED"])
def test_terminal_compaction_preserves_response_and_replay_before_quota_and_target(store, status):
    before = seed_job(store, status=status)
    original_response, created = replay_job(store)
    assert not created
    store.connection.execute("INSERT INTO versions VALUES "
                             "('tenant','project','version',1,'hash',1,NULL,'{}','{}','{}')")
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 1
    after = job_row(store)
    assert after is not None, "retention must not erase the idempotency row"
    assert after["input"] == {} and after["checkpoint"] is None
    assert re.fullmatch("[0-9a-f]{64}", after["input_sha256"])
    assert {k: v for k, v in after.items() if k not in {"input", "checkpoint", "input_sha256"}} == {
        k: v for k, v in before.items() if k not in {"input", "checkpoint", "input_sha256"}}
    assert replay_job(store) == (original_response, False)
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 0


@pytest.mark.parametrize("original", [None, [], [["a", 1]], "", 0, False])
def test_legacy_non_object_job_inputs_keep_original_replay_semantics(store, original):
    seed_job(store)
    with store.transaction("tenant") as cursor:
        cursor.execute("UPDATE jobs SET input=%s WHERE id='job'", (Json(original),))
    before = job_row(store)
    expected = replay_job(store, dict(original or {}))
    assert expected[1] is False
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 0
    assert job_row(store) == before
    assert replay_job(store, dict(original or {})) == expected


def test_legacy_non_object_jobs_do_not_block_eligible_object_input(store):
    for number in range(100):
        seed_job(store, f"legacy-{number:03d}")
    store.connection.execute("UPDATE jobs SET input='[]'")
    seed_job(store, "valid")
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 1
    assert job_row(store, "valid")["input_sha256"] is not None
    assert job_row(store, "legacy-000")["input"] == []


@pytest.mark.parametrize("changes", [dict(project_id="different"), dict(version_id="different"),
                                    dict(job_type="different"), dict(max_attempts=4),
                                    dict(input_payload={"large": [1, True]})])
def test_compacted_request_still_rejects_immutable_changes(store, changes):
    seed_job(store)
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    with pytest.raises(IdempotencyConflictError):
        replay_job(store, **changes)


@pytest.mark.parametrize("equivalent", [True, False])
def test_fingerprint_preserves_nested_python_json_equality(store, equivalent):
    payload = {"nested": {"b": [True, -0.0, 2**100, 0.5], "a": None}, "text": "é"}
    seed_job(store, payload=payload)
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    request = {"text": "é", "nested": {"a": None, "b": [1.0, 0, 2**100, 0.5]}}
    if equivalent:
        assert replay_job(store, request)[1] is False
    else:
        request["nested"]["b"][2] += 1
        with pytest.raises(IdempotencyConflictError):
            replay_job(store, request)


@pytest.mark.parametrize("original,payload", [({"a": [1, 2]}, {"a": [2, 1]}),
    ({"a": [1, 2]}, {"a": [1]}), ({"a": None}, {}), ({}, {"a": None}),
    ({"a": 1}, {"a": "1"}), ({"a": 2**100}, {"a": str(2**100)}),
    ({"a": "é"}, {"a": "e\u0301"}), ({"a": 2**53+1}, {"a": float(2**53+1)})])
def test_fingerprint_distinguishes_missing_null_strings_array_order_and_unicode(store, original, payload):
    seed_job(store, payload=original)
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    with pytest.raises(IdempotencyConflictError):
        replay_job(store, payload)


@pytest.mark.parametrize("value", [float("nan"), float("inf"), Decimal("1"), object(),
                                  (1, 2), {1: "not a string key"}])
def test_fingerprint_rejects_non_json_values_without_stringification(value):
    with pytest.raises((TypeError, ValueError)):
        pg._job_input_sha256({"value": value})


def test_job_input_fingerprint_v1_encoding_is_frozen():
    assert pg._job_input_sha256({"b": [None, "x", 0.5, -0.0], "a": True}) == (
        "a6e3c0cae82b233f9922772748a41671abb63817389226963ff5bed00a7330f1")


@pytest.mark.parametrize("original,replay", [(True, 1.0), (False, 0), (-0.0, 0),
                                            (2**100, float(2**100)), (0.5, 0.5),
                                            (0.1, 0.1), (1e300, int(1e300))])
def test_compacted_numeric_equality_uses_exact_ratios(store, original, replay):
    seed_job(store, payload={"number": original})
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    assert replay_job(store, {"number": replay})[1] is False


def test_uncompacted_rows_keep_legacy_full_input_equality(store):
    seed_job(store, payload={"a": [True, -0.0, 2**100]})
    assert replay_job(store, {"a": [1.0, 0, float(2**100)]})[1] is False
    assert job_row(store)["input_sha256"] is None
    with pytest.raises(IdempotencyConflictError):
        replay_job(store, {"a": [1, 0, 2**100+1]})


def test_eligibility_tenant_boundary_and_active_payloads(store):
    originals = [seed_job(store, "pending", status="PENDING"),
                 seed_job(store, "running", status="RUNNING"),
                 seed_job(store, "nullclosed", closed=None),
                 seed_job(store, "recent", closed=NOW),
                 seed_job(store, "foreign", tenant="other")]
    seed_job(store)
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 1
    assert [job_row(store, row["id"], row["tenant_id"]) for row in originals] == originals


def test_job_batch_is_bounded_and_transaction_rolls_back_on_update_failure(store):
    for number in range(101):
        seed_job(store, f"job-{number:03d}")
    store.connection.execute("""CREATE TRIGGER fail_compaction BEFORE UPDATE ON jobs
        WHEN NEW.id='job-001' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="synthetic failure"):
        store.prune_terminal_jobs("tenant", HORIZON, NOW)
    assert job_row(store, "job-000")["input_sha256"] is None
    store.connection.execute("DROP TRIGGER fail_compaction")
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 100
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 1
    assert store.prune_terminal_jobs("tenant", HORIZON, NOW) == 0
    assert any("FOR UPDATE SKIP LOCKED" in sql and "LIMIT 100" in sql
               for sql in store.statements)


@pytest.mark.parametrize("schedule_id", ["schedule", None, 7])
def test_refresh_compaction_retains_exact_schedule_value(store, schedule_id):
    seed_job(store, job_type="ENTERPRISE_REFRESH", payload={"schedule_id": schedule_id, "big": [1]})
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    assert job_row(store)["input"] == {"schedule_id": schedule_id}


@pytest.mark.parametrize("job_type,payload", [("ENTERPRISE_REFRESH", {"large": [1]}),
                                            ("noop", {"schedule_id": "not a refresh"})])
def test_no_schedule_or_nonrefresh_input_is_removed_entirely(store, job_type, payload):
    seed_job(store, job_type=job_type, payload=payload)
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    assert job_row(store)["input"] == {}


def test_newer_compacted_refresh_still_supersedes_older_running_job(store, monkeypatch):
    seed_job(store, "newer", job_type="ENTERPRISE_REFRESH", payload={"schedule_id": "schedule"})
    seed_job(store, "older", status="RUNNING", closed=None, job_type="ENTERPRISE_REFRESH")
    store.connection.execute("UPDATE jobs SET created_at=?,lease_token='lease',lease_expires_at=? "
                             "WHERE id='older'", ((STALE-timedelta(days=1)).isoformat(),
                                                  (NOW+timedelta(hours=1)).isoformat()))
    store.connection.execute("INSERT INTO enterprise_refresh_schedules VALUES "
                             "('tenant','schedule','generation',1,'project','version','source')")
    store.connection.commit()
    store.prune_terminal_jobs("tenant", HORIZON, NOW)
    repository = PostgresDocumentRepository(store)
    monkeypatch.setattr(repository, "_write_source", lambda *args: pytest.fail("overwrote newer evidence"))
    assert repository.complete_refresh_job(store.get_job("tenant", "older"), "lease",
        source_id="source", documents=[], result={"original": True},
        schedule_id="schedule", generation="generation")
    assert job_row(store, "older")["result"] == {"original": True, "superseded": True}


def proposal() -> Proposal:
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="synthetic")
    presentation, interaction = PresentationIR(doc_id="doc"), InteractionIR(doc_id="doc")
    checksum = publication_version_checksum(semantic.to_dict(), presentation.to_dict(), interaction.to_dict())
    op = add_parameter(Parameter(name="Region", data_type=DataType.STRING))
    return Proposal(proposal_id="proposal", tenant_id="tenant", project_id="project", doc_id="doc",
        base_version=1, base_checksum=checksum, head_checksum=checksum, message="synthetic change",
        ops=(op,), diff=preview(semantic, [op]), author="agent", created_at=STALE.isoformat(),
        candidate_semantic=materialize(semantic, [op]), candidate_presentation=presentation,
        candidate_interaction=interaction)


def seed_proposal(store: SQLStore, status: str = "approved", *, compacted: bool = False) -> Proposal:
    item = proposal()
    identity = proposal_identity_payload(item)
    payload = {"identity": identity, "candidate_checksum": identity["candidate_checksum"]}
    if not compacted:
        payload["candidate"] = {"semantic": item.candidate_semantic.to_dict(),
                                "presentation": item.candidate_presentation.to_dict(),
                                "interaction": item.candidate_interaction.to_dict()}
    with store.transaction("tenant") as cursor:
        cursor.execute("""INSERT INTO agent_proposals VALUES
            ('tenant','proposal','doc','project','authoring',1,%s,%s,%s,%s,%s,'agent',%s,%s,
             'human','draft')""", (item.base_checksum, item.head_checksum, Json(payload),
                                   proposal_sha256(item), status, STALE, STALE))
        base = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="synthetic")
        cursor.execute("""INSERT INTO versions (tenant_id,project_id,id,version_number,checksum,
            created_at,semantic_model,presentation_ir,interaction_ir)
            VALUES ('tenant','project','base',1,%s,%s,%s,%s,%s)""",
            (item.base_checksum, STALE, Json(base.to_dict()),
             Json(item.candidate_presentation.to_dict()), Json(item.candidate_interaction.to_dict())))
        cursor.execute("""INSERT INTO versions (tenant_id,project_id,id,version_number,checksum,created_at)
            VALUES ('tenant','project','draft',2,%s,%s)""", (identity["candidate_checksum"], NOW))
    return item


def proposal_row(store: SQLStore) -> dict:
    with store.transaction("tenant") as cursor:
        cursor.execute("SELECT * FROM agent_proposals WHERE proposal_id='proposal'")
        return cursor.fetchone()


@pytest.mark.parametrize("status", ["approved", "rejected"])
def test_settled_compaction_preserves_exact_identity_decision_and_save_replay_after_head_advance(store, status):
    item = seed_proposal(store, status)
    before = proposal_row(store)
    assert store.save_agent_proposal(item) == item
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 1
    after = proposal_row(store)
    expected = {**before, "proposal_payload": {k: v for k, v in before["proposal_payload"].items()
                                               if k != "candidate"}}
    assert after == expected
    assert store.save_agent_proposal(item) == item
    assert proposal_row(store) == expected, "save replay must not restore candidate or reset decision"
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 0
    if status == "approved":
        assert store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="human").id == "draft"
        with pytest.raises(IdempotencyConflictError):
            store.reject_agent_proposal("tenant", "project", "proposal", principal_id="human",
                                         expected_sha256=proposal_sha256(item))
    else:
        assert store.reject_agent_proposal("tenant", "project", "proposal", principal_id="human",
            expected_sha256=proposal_sha256(item)) == {"proposal_id": "proposal", "status": "rejected"}
        with pytest.raises(IdempotencyConflictError):
            store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="human")
    with pytest.raises(IdempotencyConflictError):
        store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="wrong")
    with pytest.raises(IdempotencyConflictError):
        store.reject_agent_proposal("tenant", "project", "proposal", principal_id="wrong",
                                     expected_sha256=proposal_sha256(item))
    assert store.connection.execute("SELECT count(*) FROM versions").fetchone()[0] == 2


@pytest.mark.parametrize("change", [dict(author="other"), dict(origin="native_agent"),
                                  dict(ops=()), dict(message="altered"),
                                  dict(candidate_semantic=SemanticModel(
                                      schema_version=MODEL_SCHEMA_VERSION, name="different"))])
def test_compacted_save_rejects_altered_immutable_request(store, change):
    item = seed_proposal(store, compacted=True)
    with pytest.raises(IdempotencyConflictError):
        store.save_agent_proposal(replace(item, **change))


def test_compacted_pending_or_corrupt_hash_never_replays(store):
    item = seed_proposal(store, "pending", compacted=True)
    with pytest.raises(IdempotencyConflictError):
        store.save_agent_proposal(item)
    store.connection.execute("UPDATE agent_proposals SET status='approved',proposal_sha256='bad'")
    store.connection.commit()
    with pytest.raises(IdempotencyConflictError):
        store.save_agent_proposal(item)


def test_pending_full_save_replays_after_head_advance_but_missing_incoming_candidate_fails(store):
    item = seed_proposal(store, "pending")
    assert store.save_agent_proposal(item) == item
    with pytest.raises(IdempotencyConflictError, match="complete three-IR candidate"):
        store.save_agent_proposal(replace(item, candidate_semantic=None))


def test_genuinely_new_proposals_still_require_current_head_and_matching_operations(store):
    item = seed_proposal(store)
    with pytest.raises(IdempotencyConflictError, match="stale project head"):
        store.save_agent_proposal(replace(item, proposal_id="new-proposal"))
    with pytest.raises(IdempotencyConflictError, match="typed operations"):
        store.save_agent_proposal(replace(item, proposal_id="new-proposal", ops=()))


def test_settled_candidate_removal_is_bounded_and_atomic(store):
    item = seed_proposal(store)
    template = proposal_row(store)
    for number in range(100):
        other = replace(item, proposal_id=f"batch-{number:03d}")
        payload = {**template["proposal_payload"], "identity": proposal_identity_payload(other)}
        with store.transaction("tenant") as cursor:
            cursor.execute("""INSERT INTO agent_proposals
                SELECT tenant_id,%s,doc_id,project_id,proposal_type,base_version,base_checksum,
                       head_checksum,%s,%s,status,author,created_at,decided_at,decided_by,draft_version_id
                FROM agent_proposals WHERE proposal_id='proposal'""",
                (other.proposal_id, Json(payload), proposal_sha256(other)))
    store.connection.execute("""CREATE TRIGGER fail_compaction BEFORE UPDATE ON agent_proposals
        WHEN NEW.proposal_id='batch-001' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END""")
    with pytest.raises(sqlite3.IntegrityError, match="synthetic failure"):
        store.prune_settled_proposals("tenant", HORIZON, NOW)
    assert store.connection.execute("SELECT count(*) FROM agent_proposals "
        "WHERE json_type(proposal_payload,'$.candidate') IS NOT NULL").fetchone()[0] == 101
    store.connection.execute("DROP TRIGGER fail_compaction")
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 100
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 1
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 0


@pytest.mark.parametrize("malformed", ["legacy", "hash"])
def test_invalid_proposal_page_cannot_starve_later_valid_candidate(store, malformed):
    item = seed_proposal(store)
    template = proposal_row(store)
    for number in range(100):
        other = replace(item, proposal_id=f"blocked-{number:03d}")
        payload = {**template["proposal_payload"], "identity": proposal_identity_payload(other)}
        if malformed == "legacy":
            del payload["identity"]
        with store.transaction("tenant") as cursor:
            cursor.execute("""INSERT INTO agent_proposals
                SELECT tenant_id,%s,doc_id,project_id,proposal_type,base_version,base_checksum,
                       head_checksum,%s,%s,status,author,created_at,decided_at,decided_by,draft_version_id
                FROM agent_proposals WHERE proposal_id='proposal'""",
                (other.proposal_id, Json(payload), "0" * 64))
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 1
    assert "candidate" not in proposal_row(store)["proposal_payload"]
    assert store.connection.execute("SELECT count(*) FROM agent_proposals "
        "WHERE json_type(proposal_payload,'$.candidate') IS NOT NULL").fetchone()[0] == 100
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 0


def test_tampered_identity_and_external_self_approval_still_fail(store):
    seed_proposal(store, compacted=True)
    with pytest.raises(IdempotencyConflictError, match="own proposal"):
        store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="agent")
    payload = proposal_row(store)["proposal_payload"]
    payload["identity"]["message"] = "tampered"
    with store.transaction("tenant") as cursor:
        cursor.execute("UPDATE agent_proposals SET proposal_payload=%s", (Json(payload),))
    with pytest.raises(IdempotencyConflictError, match="tampered"):
        store.approve_agent_proposal_to_draft("tenant", "proposal", approver_id="human")


@pytest.mark.parametrize("mutation", ["legacy", "identity", "hash", "pending", "recent", "nullclosed", "tenant"])
def test_proposal_compaction_skips_ineligible_or_malformed_rows(store, mutation):
    seed_proposal(store)
    row = proposal_row(store)
    payload = row["proposal_payload"]
    if mutation == "legacy":
        payload = {"candidate": payload["candidate"]}
    if mutation == "identity":
        del payload["identity"]["semantic_ops"]
    with store.transaction("tenant") as cursor:
        cursor.execute("UPDATE agent_proposals SET proposal_payload=%s", (Json(payload),))
        if mutation == "hash":
            cursor.execute("UPDATE agent_proposals SET proposal_sha256='bad'")
        if mutation == "pending":
            cursor.execute("UPDATE agent_proposals SET status='pending'")
        if mutation == "recent":
            cursor.execute("UPDATE agent_proposals SET decided_at=%s", (NOW,))
        if mutation == "nullclosed":
            cursor.execute("UPDATE agent_proposals SET decided_at=NULL")
        if mutation == "tenant":
            cursor.execute("UPDATE agent_proposals SET tenant_id='other'")
    before = proposal_row(store)
    assert store.prune_settled_proposals("tenant", HORIZON, NOW) == 0
    assert proposal_row(store) == before
