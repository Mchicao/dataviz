
from __future__ import annotations

import os
import uuid
from dataclasses import replace
from datetime import UTC, datetime, timedelta

import psycopg2
import pytest
from psycopg2 import sql
from psycopg2.extras import Json

from apps.dataviz_service.agent_tools.proposal import proposal_identity_payload, proposal_sha256
from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.tests.test_retention_replay import proposal

ADMIN_DSN = os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL")
pytestmark = pytest.mark.skipif(not ADMIN_DSN, reason="isolated priority134 PostgreSQL not enabled")


@pytest.fixture
def database():
    admin_connection = psycopg2.connect(ADMIN_DSN)
    with admin_connection.cursor() as cursor:
        cursor.execute("SELECT current_database(),current_setting('port'),current_setting('data_directory')")
        database_name, port, directory = cursor.fetchone()
        assert database_name == "dataviz_oi_test" and port == "54439"
        assert directory.replace("\\", "/").endswith("/.cache/test_runs/priority134_postgres/data")
    admin = PostgresStore(ADMIN_DSN)
    admin.migrate()
    role = f"oi_maint_{uuid.uuid4().hex[:12]}"
    tenant = f"oi_{uuid.uuid4().hex[:12]}"
    other_tenant = f"oi_other_{uuid.uuid4().hex[:12]}"
    with admin_connection:
        with admin_connection.cursor() as cursor:
            cursor.execute(sql.SQL("CREATE ROLE {} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB NOREPLICATION").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA public TO {}").format(sql.Identifier(role)))
            for identifier in (tenant, other_tenant):
                cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Synthetic priority134')", (identifier,))
                cursor.execute("INSERT INTO projects(tenant_id,id,name) VALUES (%s,'project','Synthetic')", (identifier,))
                cursor.execute("INSERT INTO versions(tenant_id,project_id,id,version_number,checksum) VALUES (%s,'project','version',1,%s)", (identifier, "a" * 64))
    runtime_dsn = f"postgresql://{role}@127.0.0.1:54439/dataviz_oi_test"
    store = PostgresStore(runtime_dsn, require_restricted_runtime_login=True)
    AuthorizationService(store).grant(
        RoleAssignment(principal_id="human", tenant_id=tenant, role=Role.EDITOR,
                       scope=ResourceScope.PROJECT, resource_id="project")
    )
    yield store, tenant, other_tenant, admin_connection
    store.close()
    admin.close()
    admin_connection.close()


def seed_job(cursor, tenant_id: str, job_id: str, status: str, *,
             created_at: datetime, completed_at: datetime | None = None) -> None:
    cursor.execute(
        """INSERT INTO jobs(tenant_id,id,project_id,version_id,job_type,input,status,
                            idempotency_key,created_at,completed_at,checkpoint,result)
           VALUES (%s,%s,'project','version','noop','{"large":[1,true]}',%s,%s,%s,%s,
                   '{"step":1}','{"arbitrary":{"preserved":[1,null,false]}}')""",
        (tenant_id, job_id, status, f"key-{job_id}", created_at, completed_at),
    )


def seed_proposal(cursor, tenant_id: str, status: str, *,
                  created_at: datetime, decided_at: datetime | None = None) -> None:
    item = replace(proposal(), tenant_id=tenant_id, proposal_id=uuid.uuid4().hex)
    identity = proposal_identity_payload(item)
    payload = {"identity": identity, "candidate_checksum": identity["candidate_checksum"],
               "candidate": {"semantic": item.candidate_semantic.to_dict(),
                             "presentation": item.candidate_presentation.to_dict(),
                             "interaction": item.candidate_interaction.to_dict()}}
    cursor.execute(
        """INSERT INTO agent_proposals(tenant_id,proposal_id,doc_id,base_version,proposal_payload,
                                       proposal_sha256,status,author,created_at,decided_at,
                                       project_id,proposal_type,base_checksum,head_checksum,decided_by)
           VALUES (%s,%s,'doc',1,%s,%s,%s,'agent',%s,%s,'project','authoring',%s,%s,'human')""",
        (tenant_id, item.proposal_id, Json(payload), proposal_sha256(item), status, created_at,
         decided_at, item.base_checksum, item.head_checksum),
    )


def seed_bucket(cursor, tenant_id: str, kind: str, bucket_start: datetime) -> None:
    cursor.execute(
        "INSERT INTO api_usage(tenant_id,bucket_kind,bucket_start,request_count) VALUES (%s,%s,%s,1)",
        (tenant_id, kind, bucket_start),
    )


def test_prune_terminal_jobs_compacts_only_past_cutoff(database):
    store, tenant, other_tenant, admin_connection = database
    now = datetime.now(UTC)
    stale = now - timedelta(days=90)
    recent = now - timedelta(minutes=1)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            seed_job(cursor, tenant, "job-stale-completed", "COMPLETED",
                     created_at=stale, completed_at=stale)
            seed_job(cursor, tenant, "job-stale-failed", "FAILED",
                      created_at=stale, completed_at=stale)
            seed_job(cursor, tenant, "job-stale-cancelled", "CANCELLED",
                     created_at=stale, completed_at=stale)
            seed_job(cursor, tenant, "job-nullclosed", "COMPLETED", created_at=stale)
            seed_job(cursor, tenant, "job-recent-completed", "COMPLETED",
                     created_at=recent, completed_at=recent)
            seed_job(cursor, tenant, "job-stale-pending", "PENDING", created_at=stale)
            seed_job(cursor, other_tenant, "job-other-completed", "COMPLETED",
                     created_at=stale, completed_at=stale)
    assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 3
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT id,input,input_sha256,checkpoint,result FROM jobs WHERE tenant_id=%s", (tenant,))
        rows = cursor.fetchall()
        assert len(rows) == 6
        for row in rows:
            compacted = row["id"] in {"job-stale-completed", "job-stale-failed", "job-stale-cancelled"}
            assert row["input"] == ({} if compacted else {"large": [1, True]})
            assert (row["input_sha256"] is not None) == compacted
            assert row["checkpoint"] == (None if compacted else {"step": 1})
            assert row["result"] == {"arbitrary": {"preserved": [1, None, False]}}
    assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 0
    with store.transaction(other_tenant) as cursor:
        cursor.execute("SELECT id,input_sha256 FROM jobs")
        assert cursor.fetchall() == [{"id": "job-other-completed", "input_sha256": None}]


def test_prune_settled_proposals_compacts_only_past_cutoff(database):
    store, tenant, _other_tenant, admin_connection = database
    now = datetime.now(UTC)
    stale = now - timedelta(days=90)
    recent = now - timedelta(minutes=1)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            seed_proposal(cursor, tenant, "rejected", created_at=stale, decided_at=stale)
            seed_proposal(cursor, tenant, "approved", created_at=stale, decided_at=stale)
            seed_proposal(cursor, tenant, "rejected", created_at=recent, decided_at=recent)
            seed_proposal(cursor, tenant, "pending", created_at=stale)
    assert store.prune_settled_proposals(tenant, timedelta(days=30), now) == 2
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT status,decided_at,decided_by,proposal_payload FROM agent_proposals")
        rows = cursor.fetchall()
    assert len(rows) == 4
    for row in rows:
        compacted = row["status"] != "pending" and row["decided_at"] <= now - timedelta(days=30)
        assert ("candidate" not in row["proposal_payload"]) == compacted
        assert row["proposal_payload"]["identity"]["semantic_ops"]
        assert row["decided_by"] == "human"
    assert store.prune_settled_proposals(tenant, timedelta(days=30), now) == 0


def test_compaction_skips_locked_job_and_is_bounded_under_rls(database):
    store, tenant, other_tenant, admin_connection = database
    now = datetime.now(UTC)
    stale = now - timedelta(days=90)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            for number in range(102):
                seed_job(cursor, tenant, f"batch-{number:03d}", "COMPLETED", created_at=stale, completed_at=stale)
            seed_job(cursor, other_tenant, "foreign", "COMPLETED", created_at=stale, completed_at=stale)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            cursor.execute("SELECT id FROM jobs WHERE tenant_id=%s AND id='batch-000' FOR UPDATE", (tenant,))
            assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 100
            cursor.execute("SELECT input_sha256 FROM jobs WHERE tenant_id=%s AND id='batch-000'", (tenant,))
            assert cursor.fetchone()[0] is None
    assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 2
    assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 0
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT id FROM jobs WHERE tenant_id=%s", (other_tenant,))
        assert cursor.fetchall() == []
    with store.transaction(other_tenant) as cursor:
        cursor.execute("SELECT input_sha256 FROM jobs WHERE id='foreign'")
        assert cursor.fetchone()["input_sha256"] is None


@pytest.mark.parametrize("status", ["COMPLETED", "FAILED", "CANCELLED"])
def test_pg_terminal_response_and_idempotency_survive_compaction(database, status):
    store, tenant, _other_tenant, admin_connection = database
    now = datetime.now(UTC)
    stale = now - timedelta(days=90)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            seed_job(cursor, tenant, "replay", status, created_at=stale, completed_at=stale)
            cursor.execute("UPDATE jobs SET job_type='TABLEAU_IMPORT' WHERE tenant_id=%s AND id='replay'", (tenant,))
            cursor.execute("INSERT INTO api_quotas(tenant_id,concurrent_jobs) VALUES (%s,0)", (tenant,))
            cursor.execute("""UPDATE versions SET semantic_model='{}',presentation_ir='{}',interaction_ir='{}'
                              WHERE tenant_id=%s AND id='version'""", (tenant,))
    request = dict(tenant_id=tenant, project_id="project", version_id="version", job_id="ignored",
                   job_type="TABLEAU_IMPORT", input_payload={"large": [1.0, 1]}, idempotency_key="key-replay")
    before, created = store.enqueue_job(**request)
    assert not created
    assert store.prune_terminal_jobs(tenant, timedelta(days=30), now) == 1
    assert store.enqueue_job(**request) == (before, False)
    with pytest.raises(IdempotencyConflictError):
        store.enqueue_job(**(request | {"input_payload": {"large": [1, "1"]}}))
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT result FROM jobs WHERE tenant_id=%s AND id='replay'", (tenant,))
        assert cursor.fetchone()["result"] == {"arbitrary": {"preserved": [1, None, False]}}


@pytest.mark.parametrize("status", ["approved", "rejected"])
def test_pg_settled_save_and_decision_replay_after_head_advance(database, status):
    store, tenant, _other_tenant, admin_connection = database
    now = datetime.now(UTC)
    stale = now - timedelta(days=90)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            seed_proposal(cursor, tenant, status, created_at=stale, decided_at=stale)
            cursor.execute("SELECT proposal_id,proposal_payload,proposal_sha256 FROM agent_proposals WHERE tenant_id=%s", (tenant,))
            proposal_id, original_payload, digest = cursor.fetchone()
            cursor.execute("INSERT INTO versions(tenant_id,project_id,id,version_number,checksum) VALUES (%s,'project','draft',2,%s)",
                           (tenant, original_payload["candidate_checksum"]))
            cursor.execute("UPDATE agent_proposals SET draft_version_id='draft' WHERE tenant_id=%s", (tenant,))
    item = replace(proposal(), tenant_id=tenant, proposal_id=proposal_id)
    assert store.save_agent_proposal(item) == item
    assert store.prune_settled_proposals(tenant, timedelta(days=30), now) == 1
    assert store.save_agent_proposal(item) == item
    if status == "approved":
        assert store.approve_agent_proposal_to_draft(tenant, proposal_id, approver_id="human").id == "draft"
    else:
        assert store.reject_agent_proposal(tenant, "project", proposal_id, principal_id="human",
            expected_sha256=digest) == {"proposal_id": proposal_id, "status": "rejected"}
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT proposal_payload,status,decided_by FROM agent_proposals WHERE tenant_id=%s AND proposal_id=%s", (tenant, proposal_id))
        row = cursor.fetchone()
        assert row["proposal_payload"] == {key: value for key, value in original_payload.items() if key != "candidate"}
        assert row["status"] == status and row["decided_by"] == "human"
        cursor.execute("SELECT count(*) AS n FROM versions WHERE tenant_id=%s", (tenant,))
        assert cursor.fetchone()["n"] == 2


def test_prune_api_usage_deletes_only_past_cutoff(database):
    store, tenant, _other_tenant, admin_connection = database
    now = datetime.now(UTC).replace(microsecond=0)
    with admin_connection:
        with admin_connection.cursor() as cursor:
            seed_bucket(cursor, tenant, "minute", now - timedelta(days=90))
            seed_bucket(cursor, tenant, "day", now - timedelta(days=90))
            seed_bucket(cursor, tenant, "minute", now - timedelta(minutes=1))
            seed_bucket(cursor, tenant, "day", now - timedelta(days=1))
    assert store.prune_api_usage(tenant, timedelta(days=30), now) == 2
    with store.transaction(tenant) as cursor:
        cursor.execute("SELECT bucket_start FROM api_usage")
        rows = cursor.fetchall()
    assert len(rows) == 2
    assert all(row["bucket_start"] > now - timedelta(days=30) for row in rows)
