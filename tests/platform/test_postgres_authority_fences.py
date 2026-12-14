
from __future__ import annotations

import uuid
from collections.abc import Iterator

import psycopg2
import pytest
from psycopg2 import sql
from psycopg2.extras import Json

from apps.dataviz_service.bootstrap import WorkerSettings, build_worker
from apps.dataviz_service.contracts import (
    IdempotencyConflictError,
    Project,
    ResourceNotFoundError,
    Tenant,
    Version,
)
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.runtime.errors import RuntimeMaterializationError
from apps.dataviz_service.storage.postgres import (
    PostgresStore,
    PrivilegedDatabaseRoleError,
)
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Field,
    SemanticModel,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DATABASE = "dataviz_s04"
S04_DSN = f"postgresql://dataviz_s04:s04_local@{S04_HOST}:{S04_PORT}/{S04_DATABASE}"

_PLACEHOLDER_CHECKSUM = "0" * 64


pytestmark = pytest.mark.usefixtures("s04_listener")


def _base_ir(doc_id: str) -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    semantic = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Fence Test",
        entities=[Entity(name="Sales", fields=[Field(name="Amount", data_type=DataType.DECIMAL)])],
    )
    presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    return semantic, presentation, interaction


def _canonical_checksum(doc_id: str) -> tuple[str, dict[str, object]]:
    semantic, presentation, interaction = _base_ir(doc_id)
    return (
        publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
        ),
        {
            "semantic": semantic.to_dict(),
            "presentation": presentation.to_dict(),
            "interaction": interaction.to_dict(),
        },
    )


@pytest.fixture(scope="module")
def admin_store() -> Iterator[PostgresStore]:
    store = PostgresStore(S04_DSN)
    store.migrate()
    try:
        yield store
    finally:
        store.close()


def _create_restricted_login() -> tuple[str, str]:
    role = f"fence_rl_{uuid.uuid4().hex[:12]}"
    password = f"pw_{uuid.uuid4().hex}"
    admin = psycopg2.connect(S04_DSN)
    admin.autocommit = True
    try:
        with admin.cursor() as cursor:
            cursor.execute(
                sql.SQL(
                    "CREATE ROLE {} LOGIN PASSWORD %s "
                    "NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB"
                ).format(sql.Identifier(role)),
                (password,),
            )
            cursor.execute(
                sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role))
            )
            cursor.execute(
                sql.SQL(
                    "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {}"
                ).format(sql.Identifier(role))
            )
            cursor.execute(
                sql.SQL(
                    "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {}"
                ).format(sql.Identifier(role))
            )
    finally:
        admin.close()
    return role, password


def _drop_restricted_login(role: str) -> None:
    admin = psycopg2.connect(S04_DSN)
    admin.autocommit = True
    try:
        with admin.cursor() as cursor:
            cursor.execute(sql.SQL("DROP OWNED BY {}").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("DROP ROLE {}").format(sql.Identifier(role)))
    finally:
        admin.close()


@pytest.fixture()
def runtime_store() -> Iterator[PostgresStore]:
    role, password = _create_restricted_login()
    dsn = f"postgresql://{role}:{password}@{S04_HOST}:{S04_PORT}/{S04_DATABASE}"
    store = PostgresStore(dsn, require_restricted_runtime_login=True)
    try:
        yield store
    finally:
        store.close()
        _drop_restricted_login(role)


def _login_is_privileged() -> bool:
    admin = psycopg2.connect(S04_DSN)
    try:
        with admin.cursor() as cursor:
            cursor.execute(
                """SELECT rolsuper, rolbypassrls, rolcreaterole, rolcreatedb
                   FROM pg_roles WHERE rolname = session_user"""
            )
            return any(cursor.fetchone())
    finally:
        admin.close()


def _seed_project(
    store: PostgresStore, tenant_id: str, project_id: str, *, second_project: str | None = None
) -> None:
    store.create_tenant(Tenant(id=tenant_id, name="Fence tenant"))
    store.create_project(Project(id=project_id, tenant_id=tenant_id, name="Fence project"))
    if second_project is not None:
        store.create_project(
            Project(id=second_project, tenant_id=tenant_id, name="Second project")
        )


def _seed_canonical_version(
    store: PostgresStore, tenant_id: str, project_id: str, version_id: str
) -> str:
    checksum, triple = _canonical_checksum(project_id)
    with store.transaction(tenant_id) as cursor:
        cursor.execute(
            """INSERT INTO versions(
                   tenant_id, project_id, id, version_number, checksum, is_active,
                   semantic_model, presentation_ir, interaction_ir, created_at
               ) VALUES (%s,%s,%s,1,%s,true,%s,%s,%s,now())""",
            (
                tenant_id,
                project_id,
                version_id,
                checksum,
                Json(triple["semantic"]),
                Json(triple["presentation"]),
                Json(triple["interaction"]),
            ),
        )
    return checksum


def _seed_import_version(
    store: PostgresStore, tenant_id: str, project_id: str, version_id: str
) -> str:
    store.create_version(
        tenant_id,
        Version(
            id=version_id,
            project_id=project_id,
            version_number=1,
            checksum=_PLACEHOLDER_CHECKSUM,
        ),
    )
    return _PLACEHOLDER_CHECKSUM


def test_runtime_posture_rejects_privileged_login_and_accepts_restricted(
    runtime_store: PostgresStore,
) -> None:
    if _login_is_privileged():
        with pytest.raises(PrivilegedDatabaseRoleError):
            PostgresStore(S04_DSN, require_restricted_runtime_login=True)
    else:
        permissive = PostgresStore(S04_DSN, require_restricted_runtime_login=True)
        permissive.close()
    admin = PostgresStore(S04_DSN)
    admin.close()


def test_worker_startup_rejects_privileged_runtime_dsn(runtime_store: PostgresStore) -> None:
    settings = WorkerSettings(
        database_url=S04_DSN,
        s3_endpoint_url="https://objects.example",
        s3_bucket="dataviz-artifacts",
        s3_access_key_id="access",
        s3_secret_access_key="secret",
        s3_allow_http=False,
        tenants=("t_fence",),
    )
    if _login_is_privileged():
        with pytest.raises(PrivilegedDatabaseRoleError):
            build_worker(settings)
    else:
        store, _ = build_worker(settings)
        store.close()


def test_restricted_login_rls_blocks_cross_tenant(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_a, tenant_b = f"fa_{run}", f"fb_{run}"
    project_a, project_b = f"pa_{run}", f"pb_{run}"
    _seed_project(admin_store, tenant_a, project_a)
    _seed_project(admin_store, tenant_b, project_b)

    assert [project.id for project in runtime_store.list_projects(tenant_a)] == [project_a]
    with pytest.raises(ResourceNotFoundError):
        runtime_store.get_project(tenant_a, project_b)
    with pytest.raises(psycopg2.Error, match="row-level security"):
        with runtime_store.transaction(tenant_a) as cursor:
            cursor.execute(
                "INSERT INTO projects(tenant_id,id,name) VALUES (%s,%s,%s)",
                (tenant_b, f"evil_{run}", "Evil"),
            )


def test_canonical_direct_updates_are_fenced(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, version_id = f"ft_{run}", f"fp_{run}", f"fv_{run}"
    other_project = f"fp2_{run}"
    _seed_project(admin_store, tenant_id, project_id, second_project=other_project)
    _seed_canonical_version(admin_store, tenant_id, project_id, version_id)

    fenced = [
        ("UPDATE versions SET semantic_model=%s::jsonb WHERE tenant_id=%s AND id=%s",
         ('{"tampered":true}',), "write-once"),
        ("UPDATE versions SET presentation_ir=%s::jsonb WHERE tenant_id=%s AND id=%s",
         ('{"tampered":true}',), "write-once"),
        ("UPDATE versions SET interaction_ir=%s::jsonb WHERE tenant_id=%s AND id=%s",
         ('{"tampered":true}',), "write-once"),
        ("UPDATE versions SET checksum=%s WHERE tenant_id=%s AND id=%s",
         ("f" * 64,), "write-once"),
        ("UPDATE versions SET version_number=99 WHERE tenant_id=%s AND id=%s",
         (), "immutable"),
        ("UPDATE versions SET project_id=%s WHERE tenant_id=%s AND id=%s",
         (other_project,), "immutable"),
    ]
    for statement, extra, message in fenced:
        with pytest.raises(psycopg2.Error, match=message):
            with runtime_store.transaction(tenant_id) as cursor:
                cursor.execute(statement, (*extra, tenant_id, version_id))

    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            """UPDATE versions SET render_plan=%s::jsonb, runtime_results=%s::jsonb
               WHERE tenant_id=%s AND id=%s""",
            ('{"nodes":[]}', '{"ok":true}', tenant_id, version_id),
        )


def test_materialization_lifecycle_through_fence(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, version_id = f"lt_{run}", f"lp_{run}", f"lv_{run}"
    _seed_project(admin_store, tenant_id, project_id)
    _seed_import_version(admin_store, tenant_id, project_id, version_id)
    checksum, triple = _canonical_checksum(project_id)

    with pytest.raises(psycopg2.Error, match="all-or-none"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE versions SET presentation_ir=%s::jsonb WHERE tenant_id=%s AND id=%s",
                ('{"tampered":true}', tenant_id, version_id),
            )
    with pytest.raises(psycopg2.Error, match="before canonical materialization"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE versions SET checksum=%s WHERE tenant_id=%s AND id=%s",
                ("f" * 64, tenant_id, version_id),
            )
    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            "UPDATE versions SET render_plan=%s::jsonb WHERE tenant_id=%s AND id=%s",
            ('{"nodes":[]}', tenant_id, version_id),
        )
    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            """UPDATE versions SET semantic_model=%s, presentation_ir=%s,
                                      interaction_ir=%s, checksum=%s
               WHERE tenant_id=%s AND id=%s""",
            (
                Json(triple["semantic"]),
                Json(triple["presentation"]),
                Json(triple["interaction"]),
                checksum,
                tenant_id,
                version_id,
            ),
        )
    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            "UPDATE versions SET runtime_results=%s::jsonb WHERE tenant_id=%s AND id=%s",
            ('{"ok":true}', tenant_id, version_id),
        )
    with pytest.raises(psycopg2.Error, match="write-once"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE versions SET semantic_model=%s::jsonb WHERE tenant_id=%s AND id=%s",
                ('{"tampered":true}', tenant_id, version_id),
            )


def test_new_semantic_only_materialization_is_rejected(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, version_id = f"st_{run}", f"sp_{run}", f"sv_{run}"
    _seed_project(admin_store, tenant_id, project_id)
    _seed_import_version(admin_store, tenant_id, project_id, version_id)
    semantic, _, _ = _base_ir(project_id)

    with pytest.raises(psycopg2.Error, match="all-or-none"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                "UPDATE versions SET semantic_model=%s WHERE tenant_id=%s AND id=%s",
                (Json(semantic.to_dict()), tenant_id, version_id),
            )

    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            "UPDATE versions SET render_plan=%s::jsonb WHERE tenant_id=%s AND id=%s",
            ('{"nodes":[]}', tenant_id, version_id),
        )


def test_migration_manifest_and_constraints_are_fully_validated(
    admin_store: PostgresStore,
) -> None:
    assert admin_store.ready()
    connection = admin_store._pool.getconn()
    try:
        with connection.cursor() as cursor:
            cursor.execute("SELECT version, sha256 FROM schema_migrations ORDER BY version")
            rows = cursor.fetchall()
            assert rows and all(digest is not None and len(digest) == 64 for _, digest in rows)
            cursor.execute(
                """SELECT conname, convalidated FROM pg_constraint
                   WHERE conname IN (
                     'jobs_version_in_project_fk',
                     'authoring_mutations_result_in_project_fk',
                     'versions_parent_version_fk',
                     'versions_parent_in_project_fk'
                   )"""
            )
            validations = dict(cursor.fetchall())
            assert len(validations) == 4
            assert all(validations.values())
    finally:
        admin_store._pool.putconn(connection)


def test_partial_insert_and_version_delete_fail_closed(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id = f"di_t_{run}", f"di_p_{run}"
    _seed_project(admin_store, tenant_id, project_id)
    semantic, _, _ = _base_ir(project_id)

    with pytest.raises(psycopg2.Error, match="inserted all-or-none"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, semantic_model)
                   VALUES (%s,%s,%s,1,%s,%s)""",
                (tenant_id, project_id, f"partial_{run}", _PLACEHOLDER_CHECKSUM, Json(semantic.to_dict())),
            )

    version_id = f"canonical_{run}"
    _seed_canonical_version(admin_store, tenant_id, project_id, version_id)
    with pytest.raises(psycopg2.Error, match="append-only"):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                "DELETE FROM versions WHERE tenant_id=%s AND id=%s",
                (tenant_id, version_id),
            )


def test_store_api_cannot_overwrite_canonical_version(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, version_id = f"at_{run}", f"ap_{run}", f"av_{run}"
    _seed_project(admin_store, tenant_id, project_id)
    _seed_canonical_version(admin_store, tenant_id, project_id, version_id)

    semantic, presentation, interaction = _base_ir(project_id)
    with pytest.raises(IdempotencyConflictError):
        runtime_store.materialize_version(
            tenant_id,
            version_id,
            render_plan={"nodes": []},
            semantic_model=semantic,
            presentation_ir=presentation,
            interaction_ir=interaction,
        )


def test_composite_project_version_constraints(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"ct_{run}"
    project_a, project_b = f"ca_{run}", f"cb_{run}"
    version_a, version_b = f"cva_{run}", f"cvb_{run}"
    _seed_project(admin_store, tenant_id, project_a, second_project=project_b)
    _seed_import_version(admin_store, tenant_id, project_a, version_a)
    _seed_import_version(admin_store, tenant_id, project_b, version_b)

    with pytest.raises(psycopg2.errors.ForeignKeyViolation):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO jobs(tenant_id,id,project_id,version_id,job_type,input,
                                      status,idempotency_key)
                   VALUES (%s,%s,%s,%s,'TABLEAU_TO_PBIP',%s,'PENDING',%s)""",
                (
                    tenant_id,
                    f"crossed_{run}",
                    project_a,
                    version_b,
                    Json({"source": "demo"}),
                    f"idem_crossed_{run}",
                ),
            )
    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            """INSERT INTO jobs(tenant_id,id,project_id,version_id,job_type,input,
                                  status,idempotency_key)
               VALUES (%s,%s,%s,%s,'TABLEAU_TO_PBIP',%s,'PENDING',%s)""",
            (
                tenant_id,
                f"coherent_{run}",
                project_a,
                version_a,
                Json({"source": "demo"}),
                f"idem_coherent_{run}",
            ),
        )

    with pytest.raises(psycopg2.errors.ForeignKeyViolation):
        with runtime_store.transaction(tenant_id) as cursor:
            cursor.execute(
                """INSERT INTO authoring_mutations(
                       tenant_id, project_id, idempotency_key, request_sha256,
                       base_version, base_checksum, result_version_id, created_by
                   ) VALUES (%s,%s,%s,%s,1,%s,%s,'human:fence')""",
                (
                    tenant_id,
                    project_a,
                    f"ledger_crossed_{run}",
                    "a" * 64,
                    "b" * 64,
                    version_b,
                ),
            )
    with runtime_store.transaction(tenant_id) as cursor:
        cursor.execute(
            """INSERT INTO authoring_mutations(
                   tenant_id, project_id, idempotency_key, request_sha256,
                   base_version, base_checksum, result_version_id, created_by
               ) VALUES (%s,%s,%s,%s,1,%s,%s,'human:fence')""",
            (
                tenant_id,
                project_a,
                f"ledger_coherent_{run}",
                "c" * 64,
                "d" * 64,
                version_a,
            ),
        )


def test_runtime_reads_reject_tampered_canonical_checksum(
    admin_store: PostgresStore, runtime_store: PostgresStore
) -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, version_id = f"rt_{run}", f"rp_{run}", f"rv_{run}"
    _seed_project(admin_store, tenant_id, project_id)
    _seed_canonical_version(admin_store, tenant_id, project_id, version_id)

    admin = psycopg2.connect(S04_DSN)
    admin.autocommit = True
    try:
        with admin.cursor() as cursor:
            cursor.execute("ALTER TABLE versions DISABLE TRIGGER versions_write_once_fence")
            cursor.execute(
                "UPDATE versions SET checksum=%s WHERE tenant_id=%s AND id=%s",
                ("e" * 64, tenant_id, version_id),
            )
            cursor.execute("ALTER TABLE versions ENABLE TRIGGER versions_write_once_fence")
    finally:
        admin.close()

    with pytest.raises(RuntimeMaterializationError, match="checksum"):
        runtime_store.get_runtime_payload(tenant_id, version_id)
