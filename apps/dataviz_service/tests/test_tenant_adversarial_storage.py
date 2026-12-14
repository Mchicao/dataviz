
from __future__ import annotations

import asyncio
import os
import sqlite3
import uuid
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import psycopg2
import pytest
from psycopg2 import sql

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    Job,
    JobStatus,
    ResourceNotFoundError,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.knowledge.refresh import (
    EnterpriseRefreshHandler,
    PostgresRefreshScheduler,
)
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter, MCPToolError
from apps.dataviz_service.mcp.http import _principal, _RequestAdapter
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.connector_credentials import (
    ConnectorCredentialSecret,
    ConnectorCredentialService,
    StoredCredentialConnectorResolver,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.tests.test_analysis_service import sum_query
from apps.dataviz_service.tests.test_connector_credentials import (
    _MemoryRecords,
    make_cipher,
    secret_payload,
)
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission
from core.contracts.query_ast import QuerySpec

TENANT_A = "tenant-alpha-adv"
TENANT_B = "tenant-beta-adv"
PROJECT = "shared-project"
SOURCE = "jira-adv"
SECRET_B = "SECRET-TOKEN-B"


def principal_of(tenant_id: str, user: str) -> Principal:
    return Principal(
        id=user, tenant_id=tenant_id, issuer="https://issuer.adv.test",
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ, Scope.WRITE, Scope.RUN}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def build_auth() -> tuple[AuthorizationService, Principal, Principal]:
    repository = InMemoryAuthorizationRepository()
    auth = AuthorizationService(repository)
    alice, bob = principal_of(TENANT_A, "alice"), principal_of(TENANT_B, "bob")
    for tenant, user in ((TENANT_A, "alice"), (TENANT_B, "bob")):
        auth.grant(RoleAssignment(principal_id=user, tenant_id=tenant, role=Role.EDITOR,
                                  scope=ResourceScope.PROJECT, resource_id=PROJECT))
        auth.grant_permission(PermissionAssignment(
            tenant_id=tenant, principal_id=user, permission=Permission.MANAGE_CONNECTIONS,
            scope=ResourceScope.PROJECT, resource_id=PROJECT))
    return auth, alice, bob


def analysis_fixture_pair():
    class Store(InMemoryAuthorizationRepository):
        def __init__(self) -> None:
            super().__init__()
            self.models = {}
            self.datasets = {}
            self.executions = 0

        def consume_api_request(self, tenant_id: str) -> None:
            return None

        def get_authoring_state(self, tenant_id: str, project_id: str) -> dict:
            return {"head": {"id": "version", "semantic": self.models[tenant_id].to_dict()}}

        def get_version(self, tenant_id: str, version_id: str):
            return SimpleNamespace(project_id=PROJECT)

        def execute_query(self, tenant_id: str, version_id: str, query: QuerySpec, *,
                          principal: Principal):
            from apps.dataviz_service.runtime.executor import QueryExecutor

            self.executions += 1
            return QueryExecutor(self.models[tenant_id], principal=principal).execute(
                query, self.datasets[tenant_id]
            )

    from apps.dataviz_service.tests.test_tenant_adversarial import _model

    store = Store()
    auth, alice, bob = build_auth()
    for tenant, user, amount in ((TENANT_A, "alice", 20), (TENANT_B, "bob", 999)):
        store.models[tenant] = _model()
        store.datasets[tenant] = Dataset.from_records("orders", [{"owner": user, "amount": amount}])
    backend = InMemoryObjectBackend()
    analysis = AnalysisService(authorization=auth, store=store,
                               repository=ArtifactAnalysisRepository(ArtifactService(backend)))
    return SimpleNamespace(store=store, auth=auth, alice=alice, bob=bob,
                           backend=backend, analysis=analysis)


def test_object_store_keys_stay_tenant_led_even_when_snapshot_id_is_known():
    world = analysis_fixture_pair()
    snapshot_a = world.analysis.run(world.alice, PROJECT, sum_query())
    keys_before = dict(world.backend._snapshot())
    assert any(key.startswith(f"{TENANT_A}/") for key in keys_before)
    with pytest.raises(ResourceNotFoundError):
        world.analysis.get_snapshot(world.bob, PROJECT, snapshot_a.snapshot_id)
    with pytest.raises(ResourceNotFoundError):
        ArtifactAnalysisRepository(ArtifactService(world.backend)).get(
            world.bob, PROJECT, snapshot_a.snapshot_id)
    assert world.backend._snapshot() == keys_before
    assert all(not key.startswith(f"{TENANT_B}/") for key in world.backend._snapshot())
    recovered = world.analysis.get_snapshot(world.alice, PROJECT, snapshot_a.snapshot_id)
    assert recovered.rows == ({"total": 20},)


def test_traversal_and_foreign_snapshot_ids_fail_closed_at_the_repository():
    world = analysis_fixture_pair()
    repository = ArtifactAnalysisRepository(ArtifactService(world.backend))
    for snapshot_id in ("..", "../otro-tenant/clave", "a/b", "..\\win"):
        with pytest.raises(ValueError):
            repository.get(world.bob, PROJECT, snapshot_id)
    assert world.backend._snapshot() == {}


def running_refresh_job() -> Job:
    return Job(id="job-refresh", tenant_id=TENANT_A, project_id=PROJECT, version_id="version",
               job_type="ENTERPRISE_REFRESH", status=JobStatus.RUNNING,
               idempotency_key="idem-refresh", created_at=datetime.now(UTC))


def handler_world(auth, schedule, *, principal, connector_binding=None,
                  resolver=None):
    class SchedulerNS:
        def get(self, tenant_id: str, schedule_id: str):
            if tenant_id == schedule.tenant_id and schedule_id == schedule.id:
                return schedule
            return None

    class StoreNS:
        def get_job(self, tenant_id: str, job_id: str):
            if tenant_id != TENANT_A:
                raise ResourceNotFoundError("Job", job_id)
            return running_refresh_job()

    connector = SimpleNamespace(
        binding=connector_binding
        or SimpleNamespace(tenant_id=TENANT_A, source_id=schedule.source_id,
                           allowed_principals=("alice",)),
        read=lambda context, cancelled=None: SimpleNamespace(complete=False),
    )
    return EnterpriseRefreshHandler(
        store=StoreNS(), scheduler=SchedulerNS(),
        repository=SimpleNamespace(complete_refresh_job=lambda *args, **kwargs: True),
        authorization=auth,
        principal_resolver=lambda tenant, identifier: principal,
        connector_resolver=resolver or (lambda tenant, project, source: connector),
    )


def refresh_schedule(tenant_id: str, schedule_id: str) -> SimpleNamespace:
    return SimpleNamespace(
        tenant_id=tenant_id, id=schedule_id, project_id=PROJECT, version_id="version",
        source_id=SOURCE, principal_id="alice", generation="generacion-1",
        interval_seconds=60, next_due_at=datetime.now(UTC) + timedelta(minutes=1),
        enabled=True,
    )


def test_schedule_of_another_tenant_never_resolves_inside_a_job():
    auth, alice, _ = build_auth()
    schedule_a = refresh_schedule(TENANT_A, "schedule-a")
    handler = handler_world(auth, schedule_a, principal=alice)
    forged = {"schedule_id": "schedule-b-DEL-TENANT-B", "generation": "generacion-1"}
    with pytest.raises(SanitizedServiceError) as changed:
        handler(running_refresh_job(), forged, lambda checkpoint: None)
    assert changed.value.error_code == "REFRESH_SCHEDULE_CHANGED"


def test_principal_of_another_tenant_is_rejected_before_any_read():
    auth, alice, bob = build_auth()
    schedule_a = refresh_schedule(TENANT_A, "schedule-a")
    handler = handler_world(auth, schedule_a, principal=bob)
    payload = {"schedule_id": "schedule-a", "generation": "generacion-1"}
    with pytest.raises(AccessDeniedError):
        handler(running_refresh_job(), payload, lambda checkpoint: None)


def test_connector_binding_of_another_tenant_fails_closed():
    auth, alice, _ = build_auth()
    schedule_a = refresh_schedule(TENANT_A, "schedule-a")
    foreign_binding = SimpleNamespace(tenant_id=TENANT_B, source_id=SOURCE,
                                      allowed_principals=("bob",))
    handler = handler_world(auth, schedule_a, principal=alice,
                            connector_binding=foreign_binding)
    payload = {"schedule_id": "schedule-a", "generation": "generacion-1"}
    with pytest.raises(AccessDeniedError):
        handler(running_refresh_job(), payload, lambda checkpoint: None)


def test_credential_of_another_tenant_never_resolves_for_this_tenant():
    records = _MemoryRecords()
    service = ConnectorCredentialService(records, make_cipher())
    service.save(TENANT_B, "bob", PROJECT, SOURCE, ConnectorCredentialSecret.model_validate(
        secret_payload(token=SECRET_B)))
    with pytest.raises(SanitizedServiceError) as unresolved:
        StoredCredentialConnectorResolver(service)(TENANT_A, PROJECT, SOURCE)
    assert unresolved.value.error_code == "REFRESH_CONNECTOR_UNRESOLVED"
    assert SECRET_B not in str(unresolved.value)


def mcp_adapter(principal, auth) -> DataVizMCPAdapter:
    return DataVizMCPAdapter(
        principal=principal,
        store=SimpleNamespace(
            consume_api_request=lambda tenant_id: None,
            get_authoring_state=lambda tenant_id, project_id: {"head": {}},
            get_version=lambda tenant_id, version_id: SimpleNamespace(project_id=PROJECT),
            save_agent_proposal=lambda proposal: (_ for _ in ()).throw(AssertionError()),
        ),
        authorization=auth, knowledge=None, knowledge_repository=None,
        connector_registry=lambda: {"capabilities": "estaticas"},
    )


def test_adapter_factory_binds_exactly_one_principal_per_request_context():
    auth, alice, bob = build_auth()
    seen: list[Principal] = []

    def factory(principal: Principal) -> DataVizMCPAdapter:
        seen.append(principal)
        return mcp_adapter(principal, auth)

    adapter = _RequestAdapter(factory)
    binding_a = _principal.set(alice)
    try:
        adapter.call("connector_capabilities", project_id=PROJECT)
    finally:
        _principal.reset(binding_a)
    binding_b = _principal.set(bob)
    try:
        adapter.call("connector_capabilities", project_id=PROJECT)
    finally:
        _principal.reset(binding_b)
    assert [principal.tenant_id for principal in seen] == [TENANT_A, TENANT_B]
    assert seen[0].id == "alice" and seen[1].id == "bob"
    with pytest.raises(RuntimeError, match="no authenticated identity"):
        _RequestAdapter(factory).call("connector_capabilities", project_id=PROJECT)


def test_concurrent_requests_through_one_factory_never_swap_principals():
    auth, alice, bob = build_auth()

    def factory(principal: Principal) -> DataVizMCPAdapter:
        return mcp_adapter(principal, auth)

    adapter = _RequestAdapter(factory)

    async def call_as(principal: Principal) -> str:
        binding = _principal.set(principal)
        try:
            await asyncio.sleep(0)
            adapter.call("connector_capabilities", project_id=PROJECT)
            await asyncio.sleep(0)
            return _principal.get().tenant_id
        finally:
            _principal.reset(binding)

    async def scenario() -> list[str]:
        return list(await asyncio.gather(call_as(alice), call_as(bob)))

    observed = asyncio.run(scenario())
    assert observed == [TENANT_A, TENANT_B]


def test_identity_and_server_derived_fields_are_rejected_at_the_adapter():
    auth, alice, _ = build_auth()
    adapter = mcp_adapter(alice, auth)
    for kwargs in ({"tenant_id": TENANT_B}, {"scopes": {"dataviz:admin"}},
                   {"role": "admin"}, {"capabilities": {"*": True}}):
        with pytest.raises(MCPToolError) as spoof:
            adapter.call("connector_capabilities", project_id=PROJECT, **kwargs)
        assert spoof.value.error_code == "MCP_IDENTITY_SPOOF_REJECTED"
    with pytest.raises(MCPToolError) as derived:
        adapter.call("connector_capabilities", project_id=PROJECT, confirm_high_cost=True)
    assert derived.value.error_code == "MCP_SERVER_DERIVED_REJECTED"


def test_knowledge_search_through_shared_repository_returns_only_own_tenant(tmp_path):
    auth, alice, bob = build_auth()
    connection = SQLiteDocumentRepository(
        sqlite3.connect(tmp_path / "knowledge.sqlite", check_same_thread=False)
    )
    now = datetime.now(UTC)
    for tenant, user in ((TENANT_A, "alice"), (TENANT_B, "bob")):
        connection.replace_source(tenant, PROJECT, SOURCE, [EnterpriseDocument(
            id="OPS-1", source_id=SOURCE, title=f"CPU {tenant} 🚀",
            text=f"evidencia de {tenant}", source_url="https://jira.test/OPS-1",
            observed_at=now, readers=(user,),
        )])
    enterprise = EnterpriseKnowledgeService(authorization=auth, repository=connection)
    store = SimpleNamespace(consume_api_request=lambda tenant_id: None)

    def adapter_for(principal: Principal) -> DataVizMCPAdapter:
        return DataVizMCPAdapter(
            principal=principal, store=store, authorization=auth, knowledge=None,
            knowledge_repository=None, connector_registry=lambda: {},
            enterprise_knowledge=enterprise)

    alice_result = adapter_for(alice).call("knowledge_search", project_id=PROJECT,
                                           search="CPU")
    bob_result = adapter_for(bob).call("knowledge_search", project_id=PROJECT, search="CPU")
    unicode_result = adapter_for(alice).call("knowledge_search", project_id=PROJECT,
                                             search="🚀 café")
    assert f"CPU {TENANT_A}" in str(alice_result)
    assert TENANT_B not in str(alice_result) and SECRET_B not in str(alice_result)
    assert f"CPU {TENANT_B}" in str(bob_result)
    assert TENANT_A not in str(bob_result)
    assert TENANT_B not in str(unicode_result)
    with pytest.raises(MCPToolError) as denied:
        adapter_for(bob).call("knowledge_search", project_id="proyecto-ajeno", search="CPU")
    assert denied.value.error_code == "MCP_ACCESS_DENIED"

ADMIN_DSN = os.environ.get("DATAVIZ_OI_TEST_DATABASE_URL")
PG_UNAVAILABLE = pytest.mark.skipif(
    not ADMIN_DSN, reason="cluster PostgreSQL sintético priority134 no habilitado")


@pytest.fixture
def pg_world():
    admin_connection = psycopg2.connect(ADMIN_DSN)
    with admin_connection.cursor() as cursor:
        cursor.execute("SELECT current_setting('port'),current_setting('data_directory')")
        port, directory = cursor.fetchone()
        assert port == "54439"
        assert directory.replace("\\", "/").endswith("/.cache/test_runs/priority134_postgres/data")
    admin = PostgresStore(ADMIN_DSN)
    admin.migrate()
    role = f"oi_adv_{uuid.uuid4().hex[:12]}"
    tenant_a = f"oi_{uuid.uuid4().hex[:12]}"
    tenant_b = f"oi_{uuid.uuid4().hex[:12]}"
    with admin_connection:
        with admin_connection.cursor() as cursor:
            cursor.execute(sql.SQL(
                "CREATE ROLE {} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB "
                "NOREPLICATION").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role)))
            cursor.execute(sql.SQL(
                "GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA public TO {}"
            ).format(sql.Identifier(role)))
            for tenant in (tenant_a, tenant_b):
                cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Adversarial')", (tenant,))
                cursor.execute("INSERT INTO projects(tenant_id,id,name) VALUES (%s,'p','A')",
                               (tenant,))
                cursor.execute(
                    "INSERT INTO versions(tenant_id,project_id,id,version_number,checksum) "
                    "VALUES (%s,'p','v',1,%s)", (tenant, "a" * 64))
    store = PostgresStore(f"postgresql://{role}@127.0.0.1:54439/dataviz_oi_test",
                          require_restricted_runtime_login=True)
    yield SimpleNamespace(store=store, tenant_a=tenant_a, tenant_b=tenant_b)
    store.close()
    admin.close()
    admin_connection.close()


@PG_UNAVAILABLE
class TestPostgresAdversarial:
    def test_same_idempotency_key_creates_two_jobs_and_leases_never_cross(self, pg_world):
        world = pg_world
        payload = {"source_key": "k/x.twbx", "source_name": "x.twbx"}
        job_a, created_a = world.store.enqueue_job(
            tenant_id=world.tenant_a, job_id=str(uuid.uuid4()), project_id="p", version_id="v",
            job_type="TABLEAU_IMPORT", input_payload=payload, idempotency_key="idem-adv")
        job_b, created_b = world.store.enqueue_job(
            tenant_id=world.tenant_b, job_id=str(uuid.uuid4()), project_id="p", version_id="v",
            job_type="TABLEAU_IMPORT", input_payload=payload, idempotency_key="idem-adv")
        assert created_a and created_b and job_a.id != job_b.id
        with pytest.raises(ResourceNotFoundError):
            world.store.get_job(world.tenant_b, job_a.id)
        claimed = []
        while True:
            lease = world.store.claim_job(world.tenant_a, lease_seconds=60)
            if lease is None:
                break
            claimed_job, _token = lease
            claimed.append(claimed_job.id)
        assert claimed == [job_a.id]
        assert world.store.claim_job(world.tenant_a, lease_seconds=60) is None
        foreign_lease = world.store.claim_job(world.tenant_b, lease_seconds=60)
        assert foreign_lease is not None and foreign_lease[0].id == job_b.id

    def test_rls_hides_other_tenant_rows_in_enterprise_tables(self, pg_world):
        world = pg_world
        credentials = ConnectorCredentialService(world.store, make_cipher())
        credentials.save(world.tenant_b, "p", "bob", SOURCE,
                         ConnectorCredentialSecret.model_validate(secret_payload(token=SECRET_B)))
        with world.store.transaction(world.tenant_a) as cursor:
            cursor.execute("SELECT count(*) AS n FROM connector_credentials")
            assert cursor.fetchone()["n"] == 0
        with world.store.transaction(world.tenant_b) as cursor:
            cursor.execute("SELECT count(*) AS n FROM connector_credentials")
            assert cursor.fetchone()["n"] == 1

    def test_refresh_credential_chain_fails_closed_across_tenants(self, pg_world):
        world = pg_world
        credentials = ConnectorCredentialService(world.store, make_cipher())
        credentials.save(world.tenant_b, "p", "bob", SOURCE,
                         ConnectorCredentialSecret.model_validate(secret_payload(token=SECRET_B)))
        auth = AuthorizationService(world.store)
        scheduler = PostgresRefreshScheduler(world.store, auth)
        principal = Principal(id="owner", tenant_id=world.tenant_a, issuer="https://t.example",
                              audiences=frozenset({"dataviz"}),
                              scopes=frozenset({Scope.READ, Scope.WRITE}),
                              expires_at=datetime.now(UTC) + timedelta(hours=1))
        auth.grant(RoleAssignment(principal_id="owner", tenant_id=world.tenant_a, role=Role.OWNER,
                                  scope=ResourceScope.PROJECT, resource_id="p"))
        schedule = scheduler.save(principal, project_id="p", version_id="v", source_id=SOURCE,
                                  interval_seconds=60)
        assert schedule.tenant_id == world.tenant_a
        with pytest.raises(SanitizedServiceError) as unresolved:
            StoredCredentialConnectorResolver(credentials)(world.tenant_a, "p", SOURCE)
        assert unresolved.value.error_code == "REFRESH_CONNECTOR_UNRESOLVED"
        assert SECRET_B not in str(unresolved.value)
