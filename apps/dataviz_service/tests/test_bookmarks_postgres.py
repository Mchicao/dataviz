from __future__ import annotations

import threading
from datetime import UTC, datetime, timedelta
from pathlib import Path

import psycopg2
import pytest
from psycopg2.extensions import connection

from apps.dataviz_service.bookmarks import (
    BookmarkLimitError,
    BookmarkService,
    BookmarkValidationError,
)
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.tests import test_maintenance_purge_postgres as maintenance_pg

live_database = maintenance_pg.database
pytestmark = maintenance_pg.pytestmark

_MIGRATIONS = Path(__file__).resolve().parents[1] / "storage" / "migrations"
_FORWARD = _MIGRATIONS / "0024_version_bookmarks.sql"
_ROLLBACK = _MIGRATIONS / "rollback_0024_version_bookmarks.sql"


def _principal(tenant_id: str, principal_id: str) -> Principal:
    return Principal(
        id=principal_id,
        tenant_id=tenant_id,
        issuer="https://auth.dataviz.test",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def _transaction_body(path: Path) -> str:
    text = path.read_text(encoding="utf-8").strip()
    assert text.startswith("BEGIN;") and text.endswith("COMMIT;")
    return text.removeprefix("BEGIN;").removesuffix("COMMIT;")


def test_bookmarks_postgres_rls_sharing_and_cross_user_denial(
    live_database: tuple[PostgresStore, str, str, connection],
) -> None:
    store, tenant, other_tenant, _ = live_database
    authz = AuthorizationService(store)
    authz.grant(
        RoleAssignment(
            principal_id="bob",
            tenant_id=tenant,
            role=Role.VIEWER,
            scope=ResourceScope.PROJECT,
            resource_id="project",
        )
    )
    authz.grant(
        RoleAssignment(
            principal_id="other_user",
            tenant_id=other_tenant,
            role=Role.VIEWER,
            scope=ResourceScope.PROJECT,
            resource_id="project",
        )
    )

    service = BookmarkService(repository=store)
    human = _principal(tenant, "human")
    bob = _principal(tenant, "bob")
    outsider = _principal(other_tenant, "other_user")

    created = service.create_bookmark(
        human,
        "version",
        name="Personal Postgres View",
        state={"target_page_id": "Overview", "slicer_values": {"region": "West"}},
    )
    assert created.is_owner is True
    assert created.visibility == "private"

    with pytest.raises(AccessDeniedError):
        service.get_bookmark(bob, "version", created.id)
    with pytest.raises(AccessDeniedError):
        service.get_bookmark(outsider, "version", created.id)

    with pytest.raises(BookmarkValidationError):
        service.share_bookmark(human, "version", created.id, visibility="shared", shared_with=["other_user"])
    with pytest.raises(BookmarkValidationError):
        service.share_bookmark(human, "version", created.id, visibility="shared", shared_with=["ungranted"])

    shared = service.share_bookmark(human, "version", created.id, visibility="shared", shared_with=["bob"])
    assert shared.shared_with == ("bob",)

    bob_view = service.get_bookmark(bob, "version", created.id)
    assert bob_view.is_owner is False
    assert bob_view.shared_with == ()

    with pytest.raises(AccessDeniedError):
        service.delete_bookmark(bob, "version", created.id)
    with pytest.raises(AccessDeniedError):
        service.get_bookmark(outsider, "version", created.id)

    with store.transaction(other_tenant) as cursor:
        cursor.execute("SELECT id FROM public.version_bookmarks WHERE id=%s", (created.id,))
        assert cursor.fetchone() is None
        cursor.execute("SAVEPOINT sp_rls_insert")
        with pytest.raises(psycopg2.errors.InsufficientPrivilege):
            cursor.execute(
                """INSERT INTO public.version_bookmarks(
                       tenant_id, id, project_id, version_id, owner_principal_id,
                       name, visibility, shared_with, state
                   )
                   VALUES (%s, %s, 'project', 'version', 'human', 'Cross Tenant', 'private', '{}'::text[], '{}'::jsonb)""",
                (tenant, "bm_" + "a" * 32),
            )
        cursor.execute("ROLLBACK TO SAVEPOINT sp_rls_insert")

    authz.revoke(
        principal_id="bob",
        tenant_id=tenant,
        scope=ResourceScope.PROJECT,
        resource_id="project",
    )
    with pytest.raises(AccessDeniedError):
        service.get_bookmark(bob, "version", created.id)
    with pytest.raises(AccessDeniedError):
        service.list_bookmarks(bob, "version")
    with pytest.raises(BookmarkValidationError):
        service.share_bookmark(human, "version", created.id, visibility="shared", shared_with=["bob"])

    authz.revoke(
        principal_id="human",
        tenant_id=tenant,
        scope=ResourceScope.PROJECT,
        resource_id="project",
    )
    with pytest.raises(AccessDeniedError):
        service.update_bookmark(human, "version", created.id, name="Revoked Owner")
    with pytest.raises(AccessDeniedError):
        service.delete_bookmark(human, "version", created.id)

    authz.grant(
        RoleAssignment(
            principal_id="human",
            tenant_id=tenant,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="project",
        )
    )
    service.delete_bookmark(human, "version", created.id)
    assert service.list_bookmarks(human, "version") == ()


def test_bookmark_postgres_constraints_immutability_and_concurrency(
    live_database: tuple[PostgresStore, str, str, connection],
) -> None:
    store, tenant, _, admin = live_database
    authz = AuthorizationService(store)
    authz.grant(
        RoleAssignment(
            principal_id="bob",
            tenant_id=tenant,
            role=Role.VIEWER,
            scope=ResourceScope.PROJECT,
            resource_id="project",
        )
    )
    service = BookmarkService(repository=store, max_per_owner_version=3)
    human = _principal(tenant, "human")

    created = service.create_bookmark(
        human,
        "version",
        name="DB Guard Target",
        visibility="shared",
        shared_with=["bob"],
        state={"target_page_id": "Overview"},
    )

    try:
        with admin.cursor() as cursor:
            cursor.execute("SELECT set_config('app.tenant_id', %s, true)", (tenant,))
            cursor.execute("INSERT INTO projects(tenant_id, id, name) VALUES (%s, 'project-2', 'Second')", (tenant,))

            cursor.execute("SAVEPOINT sp_fk")
            with pytest.raises(psycopg2.errors.ForeignKeyViolation):
                cursor.execute(
                    """INSERT INTO public.version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, visibility, shared_with, state
                       )
                       VALUES (%s, %s, 'project-2', 'version', 'human', 'Cross Project', 'private', '{}'::text[], '{}'::jsonb)""",
                    (tenant, "bm_" + "1" * 32),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_fk")

            cursor.execute("SAVEPOINT sp_immut")
            with pytest.raises(psycopg2.errors.RaiseException):
                cursor.execute(
                    """UPDATE public.version_bookmarks
                       SET owner_principal_id = 'bob'
                       WHERE tenant_id = %s AND id = %s""",
                    (tenant, created.id),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_immut")

            cursor.execute("SAVEPOINT sp_null_recipient")
            with pytest.raises(psycopg2.Error):
                cursor.execute(
                    """INSERT INTO public.version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, visibility, shared_with, state
                       )
                       VALUES (%s, %s, 'project', 'version', 'human', 'Null Recip', 'shared', ARRAY[NULL::text], '{}'::jsonb)""",
                    (tenant, "bm_" + "2" * 32),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_null_recipient")

            cursor.execute("SAVEPOINT sp_dup_recipient")
            with pytest.raises(psycopg2.errors.RaiseException):
                cursor.execute(
                    """INSERT INTO public.version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, visibility, shared_with, state
                       )
                       VALUES (%s, %s, 'project', 'version', 'human', 'Dup Recip', 'shared', ARRAY['bob', 'bob'], '{}'::jsonb)""",
                    (tenant, "bm_" + "3" * 32),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_dup_recipient")

            cursor.execute("SAVEPOINT sp_self_recipient")
            with pytest.raises(psycopg2.errors.RaiseException):
                cursor.execute(
                    """INSERT INTO public.version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, visibility, shared_with, state
                       )
                       VALUES (%s, %s, 'project', 'version', 'human', 'Self Recip', 'shared', ARRAY['human'], '{}'::jsonb)""",
                    (tenant, "bm_" + "4" * 32),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_self_recipient")

            cursor.execute("SAVEPOINT sp_state_shape")
            with pytest.raises(psycopg2.errors.CheckViolation):
                cursor.execute(
                    """INSERT INTO public.version_bookmarks(
                           tenant_id, id, project_id, version_id, owner_principal_id,
                           name, visibility, shared_with, state
                       )
                       VALUES (%s, %s, 'project', 'version', 'human', 'Bad State', 'private', '{}'::text[], '[]'::jsonb)""",
                    (tenant, "bm_" + "5" * 32),
                )
            cursor.execute("ROLLBACK TO SAVEPOINT sp_state_shape")
    finally:
        admin.rollback()

    pair_barrier = threading.Barrier(2)
    pair_errors: list[Exception] = []

    def run_rename() -> None:
        pair_barrier.wait()
        try:
            service.update_bookmark(human, "version", created.id, name="Postgres Renamed")
        except Exception as exc:
            pair_errors.append(exc)

    def run_revoke() -> None:
        pair_barrier.wait()
        try:
            service.share_bookmark(human, "version", created.id, visibility="private", shared_with=[])
        except Exception as exc:
            pair_errors.append(exc)

    t1 = threading.Thread(target=run_rename)
    t2 = threading.Thread(target=run_revoke)
    t1.start()
    t2.start()
    t1.join()
    t2.join()

    assert pair_errors == []
    merged = service.get_bookmark(human, "version", created.id)
    assert merged.name == "Postgres Renamed"
    assert merged.visibility == "private"
    assert merged.shared_with == ()

    worker_count = 6
    quota_barrier = threading.Barrier(worker_count)
    created_extra = 0
    limit_hits = 0
    guard = threading.Lock()

    def create_worker(idx: int) -> None:
        nonlocal created_extra, limit_hits
        quota_barrier.wait()
        try:
            service.create_bookmark(
                human,
                "version",
                name=f"Quota {idx}",
                state={"target_page_id": "Overview"},
            )
            with guard:
                created_extra += 1
        except BookmarkLimitError:
            with guard:
                limit_hits += 1

    workers = [threading.Thread(target=create_worker, args=(i,)) for i in range(worker_count)]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()

    assert created_extra == 2
    assert limit_hits == worker_count - 2
    assert len(service.list_bookmarks(human, "version")) == 3


def test_bookmark_migration_rolls_back_and_reapplies(
    live_database: tuple[PostgresStore, str, str, connection],
) -> None:
    store, _, _, admin = live_database
    assert store.ready()
    try:
        with admin.cursor() as cursor:
            cursor.execute(_transaction_body(_ROLLBACK))
            cursor.execute("SELECT to_regclass('public.version_bookmarks')")
            assert cursor.fetchone() == (None,)
            cursor.execute("SELECT to_regproc('public.guard_version_bookmarks_integrity')")
            assert cursor.fetchone() == (None,)
            cursor.execute("SELECT version FROM public.schema_migrations WHERE version=24")
            assert cursor.fetchone() is None

            cursor.execute(_transaction_body(_ROLLBACK))

            cursor.execute(_transaction_body(_FORWARD))
            cursor.execute("SELECT to_regclass('public.version_bookmarks')")
            assert cursor.fetchone() == ("version_bookmarks",)
            cursor.execute("SELECT to_regproc('public.guard_version_bookmarks_integrity')")
            assert cursor.fetchone() != (None,)
            cursor.execute("SELECT version FROM public.schema_migrations WHERE version=24")
            assert cursor.fetchone() == (24,)
    finally:
        admin.rollback()
    assert store.ready()
