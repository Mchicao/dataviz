
from __future__ import annotations

import os
import time
import uuid
from datetime import UTC, datetime, timedelta

import psycopg2
import pytest
from psycopg2 import sql

from apps.dataviz_service.contracts import JobStatus, Scope
from apps.dataviz_service.job_worker import LeaseLostError
from apps.dataviz_service.knowledge.documents import EnterpriseDocument
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.knowledge.refresh import (
    JOB_TYPE_ENTERPRISE_REFRESH,
    PostgresRefreshScheduler,
)
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore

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
    role = f"oi_runtime_{uuid.uuid4().hex[:12]}"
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
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id="owner", tenant_id=tenant, role=Role.OWNER,
                             scope=ResourceScope.PROJECT, resource_id="project"))
    principal = Principal(id="owner", tenant_id=tenant, issuer="https://test.example",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime.now(UTC) + timedelta(hours=1))
    scheduler = PostgresRefreshScheduler(store, auth)
    repository = PostgresDocumentRepository(store)
    yield store, repository, scheduler, principal, other_tenant, runtime_dsn
    store.close()
    admin.close()
    admin_connection.close()


def document(title, *, expiry=None, identifier="OPS-1"):
    return EnterpriseDocument(id=identifier, source_id="jira", title=title, text="CPU evidence",
        source_url="https://jira.example/OPS-1", observed_at=datetime.now(UTC),
        expires_at=expiry, readers=("owner",))


def seed_schedule(database):
    store, repository, scheduler, principal, _, _ = database
    repository.replace_source(principal.tenant_id, "project", "jira", [document("old")])
    schedule = scheduler.save(principal, project_id="project", version_id="version", source_id="jira",
                              interval_seconds=60, next_due_at=datetime.now(UTC) - timedelta(seconds=1))
    queued = scheduler.enqueue_due(principal.tenant_id)
    assert len(queued) == 1
    assert scheduler.enqueue_due(principal.tenant_id) == ()
    claimed = store.claim_job(principal.tenant_id, lease_seconds=60)
    assert claimed is not None
    return schedule, *claimed


def complete(repository, schedule, job, token, title):
    return repository.complete_refresh_job(job, token, source_id="jira", documents=[document(title)],
        result={"documents": 1}, schedule_id=schedule.id, generation=schedule.generation)


def test_postgres_restart_acl_rls_and_retention(database):
    store, repository, _, principal, other, dsn = database
    repository.replace_source(principal.tenant_id, "project", "jira", [document("own")])
    repository.replace_source(other, "project", "jira", [document("other")])
    assert repository.search(principal.tenant_id, "project", "denied", (), 20, datetime.now(UTC)) == ([], False)
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("SELECT DISTINCT tenant_id FROM enterprise_documents")
        assert {row["tenant_id"] for row in cursor.fetchall()} == {principal.tenant_id}
    restarted = PostgresStore(dsn, require_restricted_runtime_login=True)
    try:
        result = PostgresDocumentRepository(restarted).get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1")
        assert result.title == "own"
    finally:
        restarted.close()
    repository.replace_source(principal.tenant_id, "project", "jira", [document("expired", expiry=datetime.now(UTC) - timedelta(seconds=1))])
    assert repository.search(principal.tenant_id, "project", "owner", (), 20, datetime.now(UTC)) == ([], False)
    assert repository.purge_expired(principal.tenant_id, datetime.now(UTC)) == 1
    assert repository.get_document(other, "project", "owner", "jira", "OPS-1").title == "other"


def test_postgres_retention_purge_keeps_live_and_undated_rows(database):
    store, repository, _, principal, _, _ = database
    repository.replace_source(principal.tenant_id, "project", "jira", [
        document("expired", expiry=datetime.now(UTC) - timedelta(minutes=1), identifier="OPS-EXPIRED"),
        document("live", expiry=datetime.now(UTC) + timedelta(hours=1), identifier="OPS-LIVE"),
        document("undated", identifier="OPS-UNDATED"),
    ])
    assert repository.purge_expired(principal.tenant_id, datetime.now(UTC)) == 1
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("SELECT document_id FROM enterprise_documents")
        assert {row["document_id"] for row in cursor.fetchall()} == {"OPS-LIVE", "OPS-UNDATED"}


def test_postgres_refresh_cancel_and_recovery_fence(database):
    store, repository, _, principal, _, _ = database
    schedule, job, token = seed_schedule(database)
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("UPDATE jobs SET lease_expires_at=clock_timestamp()-interval '1 second' WHERE tenant_id=%s AND id=%s", (principal.tenant_id, job.id))
    assert store.recover_expired_jobs(principal.tenant_id) == (1, 0)
    resumed, new_token = store.claim_job(principal.tenant_id, lease_seconds=60)
    assert new_token != token
    assert not complete(repository, schedule, job, token, "obsolete")
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1").title == "old"
    assert store.cancel_job(principal.tenant_id, resumed.id)
    assert not complete(repository, schedule, resumed, new_token, "cancelled")
    assert store.get_job(principal.tenant_id, resumed.id).status is JobStatus.CANCELLED
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1").title == "old"


def test_postgres_refresh_commit_is_atomic_and_revocation_disables_schedule(database):
    store, repository, scheduler, principal, _, _ = database
    schedule, job, token = seed_schedule(database)
    assert complete(repository, schedule, job, token, "new")
    assert store.get_job(principal.tenant_id, job.id).status is JobStatus.COMPLETED
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1").title == "new"
    repository.revoke_source(principal.tenant_id, "project", "jira")
    assert not scheduler.get(principal.tenant_id, schedule.id).enabled
    assert scheduler.enqueue_due(principal.tenant_id, as_of=datetime.now(UTC) + timedelta(days=1)) == ()
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1") is None


def test_postgres_lease_expiring_during_write_rolls_back_index(database, monkeypatch):
    store, repository, _, principal, _, _ = database
    schedule, job, token = seed_schedule(database)
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("UPDATE jobs SET lease_expires_at=clock_timestamp()+interval '0.5 second' WHERE tenant_id=%s AND id=%s", (principal.tenant_id, job.id))
    original = repository._write_source

    def slow_write(*args):
        original(*args)
        time.sleep(0.6)

    monkeypatch.setattr(repository, "_write_source", slow_write)
    with pytest.raises(LeaseLostError):
        complete(repository, schedule, job, token, "must-rollback")
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1").title == "old"
    assert store.get_job(principal.tenant_id, job.id).status is JobStatus.RUNNING


def test_postgres_old_job_cannot_overwrite_newer_refresh(database):
    store, repository, _, principal, _, _ = database
    schedule, old_job, old_token = seed_schedule(database)
    store.enqueue_job(tenant_id=principal.tenant_id, job_id=str(uuid.uuid4()), project_id="project",
        version_id="version", job_type=JOB_TYPE_ENTERPRISE_REFRESH,
        input_payload={"schedule_id": schedule.id, "generation": schedule.generation},
        idempotency_key=str(uuid.uuid4()))
    new_job, new_token = store.claim_job(principal.tenant_id, lease_seconds=60)
    assert complete(repository, schedule, new_job, new_token, "newer")
    assert complete(repository, schedule, old_job, old_token, "older")
    assert repository.get_document(principal.tenant_id, "project", "owner", "jira", "OPS-1").title == "newer"
    with store.transaction(principal.tenant_id) as cursor:
        cursor.execute("SELECT result FROM jobs WHERE tenant_id=%s AND id=%s", (principal.tenant_id, old_job.id))
        assert cursor.fetchone()["result"]["superseded"]
