
from __future__ import annotations

import hashlib
import os
import threading
import uuid
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from urllib.parse import urlsplit, urlunsplit

import psycopg2
import pytest
from psycopg2 import sql

from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from apps.dataviz_service.workspaces import WorkspaceService
from apps.dataviz_service.workspaces.models import (
    InvitationExpiredError,
    InvitationInvalidError,
    InvitationUsedError,
    LastOwnerError,
    MembershipConflictError,
)
from core.contracts.interaction_ir import InteractionIR
from core.contracts.permissions import Permission
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel

ADMIN_DSN = os.environ.get("DATAVIZ_WORKSPACES_TEST_DATABASE_URL", "")
pytestmark = pytest.mark.skipif(not ADMIN_DSN, reason="disposable workspace PostgreSQL not configured")


def who(pid: str, tenant: str) -> Principal:
    return Principal(id=pid, tenant_id=tenant, issuer="https://idp.test", audiences=frozenset({"dataviz"}),
                     scopes=frozenset({Scope.READ, Scope.WRITE}),
                     expires_at=datetime.now(UTC) + timedelta(hours=1))


@pytest.fixture
def pg():
    connection = psycopg2.connect(ADMIN_DSN)
    with connection.cursor() as cursor:
        cursor.execute("SELECT current_database()")
        row = cursor.fetchone()
        assert row and row[0].endswith("_test"), "refusing to run outside a *_test database"
    admin = PostgresStore(ADMIN_DSN)
    admin.migrate()
    role = f"ws_runtime_{uuid.uuid4().hex[:10]}"
    password = uuid.uuid4().hex
    t1, t2 = f"ws_a_{uuid.uuid4().hex[:10]}", f"ws_b_{uuid.uuid4().hex[:10]}"
    with connection, connection.cursor() as cursor:
        cursor.execute(sql.SQL("CREATE ROLE {} LOGIN PASSWORD %s NOSUPERUSER NOBYPASSRLS NOCREATEROLE "
                               "NOCREATEDB NOREPLICATION").format(sql.Identifier(role)), (password,))
        cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role)))
        cursor.execute(sql.SQL("GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA public TO {}")
                       .format(sql.Identifier(role)))
        for tenant in (t1, t2):
            cursor.execute("INSERT INTO tenants(id,name) VALUES (%s,'Synthetic workspace')", (tenant,))
    parts = urlsplit(ADMIN_DSN)
    netloc = f"{role}:{password}@{parts.hostname}" + (f":{parts.port}" if parts.port else "")
    store = PostgresStore(str(urlunsplit(parts._replace(netloc=netloc))),
                          require_restricted_runtime_login=True)
    auth = AuthorizationService(store)
    for pid, tenant in (("owner", t1), ("owner", t2)):
        auth.grant(RoleAssignment(principal_id=pid, tenant_id=tenant, role=Role.OWNER,
                                  scope=ResourceScope.ORGANIZATION, resource_id=tenant))
    service = WorkspaceService(repository=store, authorization=auth)
    yield SimpleNamespace(store=store, auth=auth, service=service, t1=t1, t2=t2)
    store.close()
    admin.close()
    connection.close()


def test_catalog_hides_unpublished_drafts_and_isolates_tenants(pg):
    created = pg.service.create_project(who("owner", pg.t1), pg.t1, name="Pipeline", description=None,
                                        idempotency_key="k1")
    project = created.project
    assert project.draft.version_number == 1 and project.capabilities.manage
    state = pg.store.get_authoring_state(pg.t1, project.id)
    assert state["head"]["version_number"] == 1 and state["published_version"] is None
    pg.auth.grant(RoleAssignment(principal_id="vera", tenant_id=pg.t1, role=Role.VIEWER,
                                 scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    assert pg.service.list_projects(who("vera", pg.t1), pg.t1).items == ()
    assert pg.service.list_projects(who("owner", pg.t2), pg.t2).items == ()
    assert pg.service.create_project(who("owner", pg.t1), pg.t1, name="Pipeline", description=None,
                                     idempotency_key="k1").replayed


def test_org_removal_revokes_runtime_read_immediately(pg):
    project = pg.service.create_project(who("owner", pg.t1), pg.t1, name="Ops", description=None,
                                        idempotency_key="ops").project
    version_id = project.draft.version_id
    pg.auth.grant(RoleAssignment(principal_id="alice", tenant_id=pg.t1, role=Role.VIEWER,
                                 scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    pg.auth.grant(RoleAssignment(principal_id="alice", tenant_id=pg.t1, role=Role.VIEWER,
                                 scope=ResourceScope.VERSION, resource_id=version_id))
    pg.store.upsert_permission_assignment(pg.t1, "alice", "project", project.id, "read")
    assert pg.store.can_read_version(pg.t1, "alice", version_id)
    pg.service.remove_member(who("owner", pg.t1), pg.t1, None, member_id="alice", expected_role="viewer")
    assert not pg.store.can_read_version(pg.t1, "alice", version_id)
    with pytest.raises(MembershipConflictError):
        pg.service.set_member_role(who("owner", pg.t1), pg.t1, None, member_id="owner", role="owner",
                                   expected_role="viewer")


def test_concurrent_mutual_demotion_keeps_one_owner(pg):
    pg.auth.grant(RoleAssignment(principal_id="owner2", tenant_id=pg.t1, role=Role.OWNER,
                                 scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    barrier = threading.Barrier(2)
    outcomes: list[str] = []

    def demote(actor: str, target: str) -> None:
        barrier.wait(timeout=5)
        try:
            pg.service.set_member_role(who(actor, pg.t1), pg.t1, None, member_id=target, role="viewer",
                                       expected_role="owner")
            outcomes.append("ok")
        except (LastOwnerError, AccessDeniedError, MembershipConflictError) as exc:
            outcomes.append(type(exc).__name__)

    threads = [threading.Thread(target=demote, args=pair) for pair in (("owner", "owner2"), ("owner2", "owner"))]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=5)
    assert not any(thread.is_alive() for thread in threads), "owner demotion did not finish"
    assert outcomes.count("ok") == 1, outcomes
    roles, _ = pg.store.principal_identity_grants(pg.t1, "owner")
    roles2, _ = pg.store.principal_identity_grants(pg.t1, "owner2")
    assert sorted([*roles, *roles2]) == ["owner", "viewer"]
    survivor = "owner" if "owner" in roles else "owner2"
    with pytest.raises(LastOwnerError):
        pg.service.remove_member(who(survivor, pg.t1), pg.t1, None, member_id=survivor, expected_role="owner")


def test_invitations_are_hashed_one_use_expiring_and_tenant_bound(pg):
    issued = pg.service.create_invitation(who("owner", pg.t1), pg.t1, None, role="editor")
    with pg.store.transaction(pg.t1) as cursor:
        cursor.execute("SELECT token_sha256 FROM workspace_invitations WHERE tenant_id=%s", (pg.t1,))
        stored = [row["token_sha256"] for row in cursor.fetchall()]
    assert issued.token not in stored and len(stored) == 1
    with pytest.raises(InvitationInvalidError):
        pg.service.accept_invitation(who("mallory", pg.t2), issued.token)
    assert pg.service.accept_invitation(who("carol", pg.t1), issued.token).role == "editor"
    with pytest.raises(InvitationUsedError):
        pg.service.accept_invitation(who("carol", pg.t1), issued.token)
    expiring = WorkspaceService(repository=pg.store, authorization=pg.auth,
                                clock=lambda: datetime.now(UTC) - timedelta(hours=2))
    stale = expiring.create_invitation(who("owner", pg.t1), pg.t1, None, role="viewer", ttl_hours=1)
    with pytest.raises(InvitationExpiredError):
        pg.service.accept_invitation(who("late", pg.t1), stale.token)


def test_viewer_project_pages_skip_unpublished_rows_in_sql(pg):
    for index in range(3):
        pg.service.create_project(who("owner", pg.t1), pg.t1, name=f"Hidden {index}", description=None,
                                  idempotency_key=f"hidden-{index}")
    pg.auth.grant(RoleAssignment(principal_id="vera", tenant_id=pg.t1, role=Role.VIEWER,
                                 scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    page = pg.service.list_projects(who("vera", pg.t1), pg.t1, limit=1)
    assert page.items == () and page.next_cursor is None


@pytest.mark.parametrize("replay", [False, True])
@pytest.mark.parametrize("revocation", ["remove", "demote", "direct_permission"])
def test_create_and_replay_recheck_write_after_service_authorization(pg, monkeypatch, replay, revocation):
    if revocation == "direct_permission":
        pg.store.upsert_permission_assignment(pg.t1, "alice", "organization", pg.t1, "write")
    else:
        pg.auth.grant(RoleAssignment(principal_id="alice", tenant_id=pg.t1, role=Role.EDITOR,
                                     scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    arguments = dict(name="Synthetic blank", description=None, idempotency_key="stale-create")
    existing = pg.service.create_project(who("alice", pg.t1), pg.t1, **arguments) if replay else None
    create = pg.store.workspace_create_project

    def revoke_then_create(*args, **kwargs):
        if revocation == "demote":
            pg.service.set_member_role(who("owner", pg.t1), pg.t1, None, member_id="alice",
                                       role="viewer", expected_role="editor")
        else:
            pg.service.remove_member(who("owner", pg.t1), pg.t1, None, member_id="alice",
                                     expected_role=None if revocation == "direct_permission" else "editor")
        return create(*args, **kwargs)

    monkeypatch.setattr(pg.store, "workspace_create_project", revoke_then_create)
    with pytest.raises(AccessDeniedError):
        pg.service.create_project(who("alice", pg.t1), pg.t1, **arguments)
    with pg.store.transaction(pg.t1) as cursor:
        cursor.execute("SELECT count(*) AS total FROM projects WHERE tenant_id=%s", (pg.t1,))
        assert cursor.fetchone()["total"] == int(replay)
        cursor.execute("SELECT count(*) AS total FROM versions WHERE tenant_id=%s", (pg.t1,))
        assert cursor.fetchone()["total"] == int(replay)
        cursor.execute("SELECT count(*) AS total FROM role_assignments "
                       "WHERE tenant_id=%s AND principal_id='alice' AND scope='project'", (pg.t1,))
        assert cursor.fetchone()["total"] == int(replay and revocation == "demote")
    if existing:
        assert pg.store.get_authoring_head(pg.t1, existing.project.id)["id"] == existing.project.draft.version_id


def test_atomic_create_accepts_direct_write_but_not_project_only_write(pg):
    pg.store.upsert_permission_assignment(pg.t1, "writer", "organization", pg.t1, "write")
    project = pg.service.create_project(who("writer", pg.t1), pg.t1, name="Direct writer",
                                        description=None, idempotency_key="direct").project
    assert project.capabilities.manage
    pg.store.upsert_permission_assignment(pg.t1, "project_writer", "project", project.id, "write")
    with pytest.raises(AccessDeniedError):
        pg.service.create_project(who("project_writer", pg.t1), pg.t1, name="Denied",
                                  description=None, idempotency_key="project-only")


def test_member_listing_uses_actual_role_and_direct_grant_timestamps(pg):
    pg.store.upsert_permission_assignment(pg.t1, "direct", "organization", pg.t1, "read")
    pg.store.upsert_permission_assignment(pg.t1, "direct", "organization", pg.t1, "write")
    page = pg.service.list_members(who("owner", pg.t1), pg.t1)
    members = {member.principal_id: member for member in page.items}
    assert set(members) == {"direct", "owner"}
    assert members["owner"].role == "owner" and members["owner"].granted_at is not None
    assert members["direct"].role is None
    assert members["direct"].permissions == ("read", "write")
    with pg.store.transaction(pg.t1) as cursor:
        cursor.execute("SELECT min(created_at) AS first_grant FROM permission_assignments "
                       "WHERE tenant_id=%s AND principal_id='direct'", (pg.t1,))
        assert members["direct"].granted_at == cursor.fetchone()["first_grant"]


def test_restricted_runtime_force_rls_and_cross_tenant_writes(pg):
    issued = pg.service.create_invitation(who("owner", pg.t2), pg.t2, None, role="viewer")
    with pg.store.transaction(pg.t1) as cursor:
        cursor.execute("SELECT rolsuper, rolbypassrls, rolcreaterole, rolcreatedb, rolreplication "
                       "FROM pg_roles WHERE rolname=current_user")
        assert not any(cursor.fetchone().values())
        cursor.execute("SELECT relname, relrowsecurity, relforcerowsecurity FROM pg_class "
                       "WHERE oid IN ('tenants'::regclass,'projects'::regclass,'versions'::regclass,"
                       "'role_assignments'::regclass,'permission_assignments'::regclass,"
                       "'workspace_invitations'::regclass)")
        rows = cursor.fetchall()
        assert len(rows) == 6 and all(row["relrowsecurity"] and row["relforcerowsecurity"] for row in rows)
        cursor.execute("SELECT id FROM workspace_invitations WHERE id=%s", (issued.invitation.id,))
        assert cursor.fetchall() == []
        cursor.execute("UPDATE role_assignments SET role='viewer' WHERE tenant_id=%s", (pg.t2,))
        assert cursor.rowcount == 0
    with pytest.raises(psycopg2.errors.InsufficientPrivilege), pg.store.transaction(pg.t1) as cursor:
        cursor.execute("INSERT INTO role_assignments(tenant_id,principal_id,scope,resource_id,role) "
                       "VALUES (%s,'intruder','organization',%s,'owner')", (pg.t2, pg.t2))


def test_blank_v1_roundtrips_canonical_authoring_read_contracts(pg):
    project = pg.service.create_project(who("owner", pg.t1), pg.t1, name="Synthetic blank",
                                        description=None, idempotency_key="canonical").project
    state = pg.store.get_authoring_state(pg.t1, project.id)
    head = pg.store.get_authoring_head(pg.t1, project.id)
    detail = pg.store.get_authoring_version_detail(pg.t1, project.id, head["id"])
    assert state["head"] == head == state["history"][0]
    assert len(state["history"]) == 1 and state["published_version"] is None
    assert head["version_number"] == 1 and head["id"] == project.draft.version_id
    assert head["parent_version_id"] is None and head["created_by"] == "owner"
    semantic = SemanticModel.from_dict(head["semantic"])
    presentation = PresentationIR.from_dict(head["presentation"])
    interaction = InteractionIR.from_dict(head["interaction"])
    assert semantic.name == "Synthetic blank" and not semantic.entities
    assert presentation.doc_id == interaction.doc_id == project.id
    assert len(presentation.pages) == len(interaction.pages) == 1
    assert presentation.pages[0].page_id == interaction.pages[0].page_id == "page-1"
    assert not presentation.pages[0].visuals and not interaction.pages[0].filters
    assert head["checksum"] == publication_version_checksum(
        head["semantic"], head["presentation"], head["interaction"])
    for key in ("semantic", "presentation", "interaction", "checksum"):
        assert detail[key] == head[key]


def test_invitation_is_principal_pinned_and_hash_is_exact(pg):
    issued = pg.service.create_invitation(who("owner", pg.t1), pg.t1, None,
                                          role="viewer", invitee_principal_id="pinned")
    with pg.store.transaction(pg.t1) as cursor:
        cursor.execute("SELECT token_sha256 FROM workspace_invitations WHERE tenant_id=%s AND id=%s",
                       (pg.t1, issued.invitation.id))
        assert cursor.fetchone()["token_sha256"] == hashlib.sha256(issued.token.encode()).hexdigest()
    with pytest.raises(InvitationInvalidError):
        pg.service.accept_invitation(who("other", pg.t1), issued.token)
    assert pg.service.accept_invitation(who("pinned", pg.t1), issued.token).role == "viewer"
    assert pg.auth.is_authorized(who("pinned", pg.t1), Permission.READ,
                                 pg.service._resource(who("pinned", pg.t1), None))


def test_create_waits_for_inflight_membership_revocation(pg, monkeypatch):
    pg.auth.grant(RoleAssignment(principal_id="alice", tenant_id=pg.t1, role=Role.EDITOR,
                                 scope=ResourceScope.ORGANIZATION, resource_id=pg.t1))
    removal_locked = threading.Event()
    creator_waiting = threading.Event()
    allow_removal = threading.Event()
    creator_finished = threading.Event()
    outcomes: dict[str, object] = {}
    lock = pg.store._workspace_lock
    require_manager = pg.store._workspace_require_manager

    def coordinated_lock(cursor, tenant_id):
        if threading.current_thread().name == "workspace-creator":
            creator_waiting.set()
        lock(cursor, tenant_id)

    def coordinated_manager(*args):
        require_manager(*args)
        removal_locked.set()
        assert allow_removal.wait(timeout=5), "removal synchronization timed out"

    def remove():
        try:
            outcomes["removal"] = pg.service.remove_member(
                who("owner", pg.t1), pg.t1, None, member_id="alice", expected_role="editor")
        except Exception as exc:
            outcomes["removal"] = exc

    def create():
        try:
            outcomes["creation"] = pg.service.create_project(
                who("alice", pg.t1), pg.t1, name="Blocked creator", description=None,
                idempotency_key="blocked")
        except Exception as exc:
            outcomes["creation"] = exc
        finally:
            creator_finished.set()

    monkeypatch.setattr(pg.store, "_workspace_lock", coordinated_lock)
    monkeypatch.setattr(pg.store, "_workspace_require_manager", coordinated_manager)
    remover = threading.Thread(target=remove, name="workspace-remover", daemon=True)
    creator = threading.Thread(target=create, name="workspace-creator", daemon=True)
    try:
        remover.start()
        assert removal_locked.wait(timeout=5), "removal never acquired membership lock"
        creator.start()
        assert creator_waiting.wait(timeout=5), "creation did not attempt membership lock"
        assert not creator_finished.is_set(), "creation did not wait for membership transaction"
    finally:
        allow_removal.set()
        remover.join(timeout=5)
        if creator.ident is not None:
            creator.join(timeout=5)
    assert not remover.is_alive() and not creator.is_alive(), "workspace transactions did not finish"
    assert not isinstance(outcomes["removal"], Exception), type(outcomes["removal"]).__name__
    assert isinstance(outcomes["creation"], AccessDeniedError), type(outcomes["creation"]).__name__
    assert pg.service.list_projects(who("owner", pg.t1), pg.t1).items == ()


def test_concurrent_invitation_acceptance_is_single_use(pg):
    issued = pg.service.create_invitation(who("owner", pg.t1), pg.t1, None, role="viewer")
    barrier = threading.Barrier(2)
    outcomes: list[object] = []

    def accept(principal_id):
        try:
            barrier.wait(timeout=5)
            outcomes.append(pg.service.accept_invitation(who(principal_id, pg.t1), issued.token))
        except Exception as exc:
            outcomes.append(exc)

    threads = [threading.Thread(target=accept, args=(principal_id,), daemon=True)
               for principal_id in ("first", "second")]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=5)
    assert not any(thread.is_alive() for thread in threads), "invitation acceptance did not finish"
    assert len(outcomes) == 2 and sum(isinstance(item, InvitationUsedError) for item in outcomes) == 1
    assert sum(not isinstance(item, Exception) for item in outcomes) == 1


def test_project_removal_revokes_version_grants_but_keeps_org_access(pg):
    project = pg.service.create_project(who("owner", pg.t1), pg.t1, name="Removal scope",
                                        description=None, idempotency_key="removal-scope").project
    for scope, resource_id in ((ResourceScope.ORGANIZATION, pg.t1), (ResourceScope.PROJECT, project.id),
                               (ResourceScope.VERSION, project.draft.version_id)):
        pg.auth.grant(RoleAssignment(principal_id="alice", tenant_id=pg.t1, role=Role.VIEWER,
                                     scope=scope, resource_id=resource_id))
        pg.store.upsert_permission_assignment(pg.t1, "alice", scope.value, resource_id, "read")
    assert pg.store.can_read_version(pg.t1, "alice", project.draft.version_id)
    result = pg.service.remove_member(who("owner", pg.t1), pg.t1, project.id,
                                      member_id="alice", expected_role="viewer")
    assert result.retains_workspace_access
    assert pg.store.can_read_version(pg.t1, "alice", project.draft.version_id)
    with pg.store.transaction(pg.t1) as cursor:
        for table in ("role_assignments", "permission_assignments"):
            cursor.execute(sql.SQL("SELECT scope FROM {} WHERE tenant_id=%s AND principal_id='alice'")
                           .format(sql.Identifier(table)), (pg.t1,))
            assert [row["scope"] for row in cursor.fetchall()] == ["organization"]
