from contextlib import closing
from pathlib import Path

import pytest
from psycopg2.extensions import connection, cursor

from apps.dataviz_service.job_worker import PostgresJobListener
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.tests import test_maintenance_purge_postgres as maintenance_pg

live_database = maintenance_pg.database
pytestmark = maintenance_pg.pytestmark

_MIGRATIONS = Path(__file__).resolve().parents[1] / "storage" / "migrations"
_FORWARD = _MIGRATIONS / "0023_job_notifications.sql"
_ROLLBACK = _MIGRATIONS / "rollback_0023_job_notifications.sql"


def _insert_job(tx: cursor, tenant: str, job_id: str) -> None:
    tx.execute(
        """INSERT INTO jobs(tenant_id,id,project_id,version_id,job_type,input,status,idempotency_key)
           VALUES (%s,%s,'project','version','noop','{}','PENDING',%s)""",
        (tenant, job_id, f"key-{job_id}"),
    )


def test_job_notifications_follow_committed_inserts_retries_and_capacity_changes(
    live_database: tuple[PostgresStore, str, str, connection],
) -> None:
    store, tenant, other_tenant, _ = live_database
    with closing(PostgresJobListener(store._lifecycle_dsn)) as listener:
        with pytest.raises(RuntimeError, match="test transaction rollback"):
            with store.transaction(tenant) as cursor:
                _insert_job(cursor, tenant, "rolled-back")
                assert listener.wait(0.01) == []
                raise RuntimeError("test transaction rollback")
        assert listener.wait(0.01) == []

        with store.transaction(other_tenant) as cursor:
            _insert_job(cursor, other_tenant, "other")
        assert listener.wait(2) == [other_tenant]
        assert store.claim_job(tenant) is None

        with store.transaction(tenant) as cursor:
            _insert_job(cursor, tenant, "retry")
        assert listener.wait(2) == [tenant]
        claimed = store.claim_job(tenant)
        assert claimed is not None
        job, token = claimed
        assert job.id == "retry"
        assert store.heartbeat_job(tenant, job.id, token)
        assert listener.wait(0.01) == []

        assert store.fail_job(tenant, job.id, token, error_code="RETRY", error_message="test", retryable=True)
        assert listener.wait(2) == [tenant]
        claimed = store.claim_job(tenant)
        assert claimed is not None
        job, token = claimed
        assert store.complete_job(tenant, job.id, token, {})
        assert listener.wait(2) == [tenant]


def _transaction_body(path: Path) -> str:
    text = path.read_text(encoding="utf-8").strip()
    assert text.startswith("BEGIN;") and text.endswith("COMMIT;")
    return text.removeprefix("BEGIN;").removesuffix("COMMIT;")


def test_job_notification_migration_rolls_back_and_reapplies(
    live_database: tuple[PostgresStore, str, str, connection],
) -> None:
    store, _, _, admin = live_database
    assert store.ready()
    try:
        with admin.cursor() as cursor:
            trigger_query = """SELECT tgname FROM pg_trigger WHERE tgrelid='public.jobs'::regclass
                                AND tgname IN ('jobs_notify_insert', 'jobs_notify_claimable')
                                ORDER BY tgname"""
            cursor.execute(_transaction_body(_ROLLBACK))
            cursor.execute(trigger_query)
            assert cursor.fetchall() == []
            cursor.execute("SELECT to_regprocedure('public.notify_dataviz_jobs()')")
            assert cursor.fetchone() == (None,)
            cursor.execute("SELECT version FROM public.schema_migrations WHERE version=23")
            assert cursor.fetchone() is None

            cursor.execute(_transaction_body(_FORWARD))
            cursor.execute(trigger_query)
            assert cursor.fetchall() == [("jobs_notify_claimable",), ("jobs_notify_insert",)]
            cursor.execute("SELECT version FROM public.schema_migrations WHERE version=23")
            assert cursor.fetchone() == (23,)
    finally:
        admin.rollback()
    assert store.ready()
