
from __future__ import annotations

import base64
import hashlib
import json
import os
import uuid
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from starlette.testclient import TestClient

from apps.dataviz_service.analysis.freshness import SourceObservation
from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import (
    IdempotencyConflictError,
    Job,
    JobStatus,
    ResourceNotFoundError,
    Scope,
    Version,
)
from apps.dataviz_service.governance.publication import PublicationSnapshot
from apps.dataviz_service.intelligence import RefreshScheduleDirectory
from apps.dataviz_service.motion_api import build_motion_worker
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.connector_credentials import (
    MASTER_KEY_ENV_VAR,
    ConnectorCredentialService,
    CredentialCipher,
)
from apps.dataviz_service.security.identity import JWTVerifier, OIDCTokenError, Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from apps.dataviz_service.tests.test_analysis_service import sum_query
from apps.dataviz_service.tests.test_connector_credentials import (
    _MemoryRecords,
    secret_payload,
)
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission
from core.contracts.query_ast import QuerySpec
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    RLSIntent,
    SemanticModel,
)

TENANT_A = "a" * 128
TENANT_B = "b" * 128
PROJECT = "project-a"
VERSION = "version-a"
VERSION_SOLO_A = "version-solo-A"
PROJECT_SOLO_A = "project-solo-A"
SOURCE = "jira-a"
SECRET_A = "SECRET-TOKEN-A"
MESSAGE_A = "mensaje-privado-del-tenant-A"
ISSUER = "https://issuer.adversarial.test"

FOREIGN_MARKERS = (
    TENANT_A,
    SECRET_A,
    MESSAGE_A,
    "version-solo-A",
    "project-solo-A",
)


def checksum(label: str) -> str:
    return hashlib.sha256(label.encode("utf-8")).hexdigest()


def principal_of(tenant_id: str, user: str) -> Principal:
    return Principal(
        id=user,
        tenant_id=tenant_id,
        issuer=ISSUER,
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ, Scope.WRITE, Scope.RUN}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def _model() -> SemanticModel:
    owner = Expression(kind="field_ref", entity="orders", name="owner", data_type=DataType.STRING)
    identity = Expression(kind="principal", name="id", data_type=DataType.STRING)
    restriction = Expression(
        kind="binary", op="eq", children=(owner, identity), data_type=DataType.BOOLEAN
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="adversarial",
        entities=[Entity(name="orders", fields=[Field("owner", DataType.STRING),
                                                Field("amount", DataType.INTEGER)])],
        rls_intents=[RLSIntent(name="owner_only", entity="orders", expression=restriction)],
    )


class TwoTenantStore(InMemoryAuthorizationRepository):

    def __init__(self) -> None:
        super().__init__()
        self._auth: AuthorizationService | None = None
        self.principals: dict[str, Principal] = {}
        self.models = {TENANT_A: _model(), TENANT_B: _model()}
        self.datasets = {
            TENANT_A: Dataset.from_records(
                "orders", [{"owner": "alice", "amount": 12}, {"owner": "alice", "amount": 8}]
            ),
            TENANT_B: Dataset.from_records("orders", [{"owner": "bob", "amount": 999}]),
        }
        self.versions: dict[tuple[str, str, str], str] = {
            (TENANT_A, PROJECT, VERSION): checksum(f"{TENANT_A}:{VERSION}"),
            (TENANT_B, PROJECT, VERSION): checksum(f"{TENANT_B}:{VERSION}"),
            (TENANT_A, PROJECT_SOLO_A, VERSION_SOLO_A): checksum("solo-a"),
        }
        self.heads: dict[tuple[str, str], tuple[int, str]] = {
            (TENANT_A, PROJECT): (1, checksum(f"{TENANT_A}:{VERSION}")),
            (TENANT_B, PROJECT): (1, checksum(f"{TENANT_B}:{VERSION}")),
        }
        self._jobs: dict[tuple[str, str], Job] = {}
        self._job_payloads: dict[tuple[str, str], dict] = {}
        self._jobs_by_key: dict[tuple[str, str], str] = {}
        self._candidates: dict[tuple[str, str], object] = {}
        self._proposals: dict[tuple[str, str, str], dict] = {}
        self.state_messages: dict[str, list[str]] = {
            TENANT_A: [MESSAGE_A],
            TENANT_B: ["mensaje-b"],
        }

    def attach(self, auth: AuthorizationService) -> None:
        self._auth = auth

    def consume_api_request(self, tenant_id: str) -> None:
        return None

    def _authorized(self, tenant_id: str, principal_id: str, permission: Permission,
                    project_id: str | None) -> bool:
        principal = self.principals.get(principal_id)
        if self._auth is None or principal is None or principal.tenant_id != tenant_id:
            return False
        return self._auth.is_authorized(
            principal, permission,
            ResourceRef(tenant_id=tenant_id, organization_id=tenant_id, project_id=project_id),
        )

    def ready(self) -> bool:
        return True

    def can_read_version(self, tenant_id: str, principal_id: str, version_id: str) -> bool:
        for tenant, project, version in self.versions:
            if tenant == tenant_id and version == version_id:
                return self._authorized(tenant_id, principal_id, Permission.READ, project)
        return False

    def can_run_version_jobs(
        self, tenant_id: str, principal_id: str, project_id: str, version_id: str
    ) -> bool:
        if (tenant_id, project_id, version_id) not in self.versions:
            return False
        return self._authorized(tenant_id, principal_id, Permission.WRITE, project_id)

    def get_runtime_payload(self, tenant_id: str, version_id: str, *,
                            principal: Principal | None = None) -> dict:
        return {
            "plan": {"tenant": tenant_id, "version": version_id, "visuals": []},
            "results": {"tenant": tenant_id, "rows": []},
        }

    def execute_query(self, tenant_id: str, version_id: str, query: QuerySpec, *,
                      principal: Principal):
        from apps.dataviz_service.runtime.executor import QueryExecutor

        return QueryExecutor(self.models[tenant_id], principal=principal).execute(
            query, self.datasets[tenant_id]
        )

    def get_version(self, tenant_id: str, version_id: str):
        for tenant, project, version in self.versions:
            if tenant == tenant_id and version == version_id:
                return SimpleNamespace(project_id=project)
        raise ResourceNotFoundError("Version", version_id)

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict:
        number, current = self.heads[(tenant_id, project_id)]
        return {
            "head": {"id": VERSION, "version_number": number, "checksum": current,
                     "semantic": self.models[tenant_id].to_dict()},
            "history": [{"message": message} for message in self.state_messages[tenant_id]],
            "published_version": None,
        }

    def apply_authoring_operations_to_draft(
        self, tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
        base_version: int, base_checksum: str, semantic_ops: list, presentation_ops: list,
        interaction_ops: list, message: str = "", can_manage_rls: bool = False,
        applied_proposal_id: str | None = None,
    ) -> Version:
        if (tenant_id, project_id) not in self.heads:
            raise ResourceNotFoundError("Project", project_id)
        number, current = self.heads[(tenant_id, project_id)]
        if base_version != number or base_checksum != current:
            raise IdempotencyConflictError("La base cambió respecto al head del proyecto.")
        self.heads[(tenant_id, project_id)] = (number + 1, checksum(f"{tenant_id}:{number + 1}"))
        self.state_messages[tenant_id].append(message)
        return Version(id=uuid.uuid4().hex[:8], project_id=project_id,
                       version_number=number + 1,
                       checksum=checksum(f"{tenant_id}:{number + 1}"), is_active=False)

    def rollback_authoring_to_draft(
        self, tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
        base_version: int, base_checksum: str, target_version: int, message: str = "",
        can_manage_rls: bool = False,
    ) -> Version:
        if (tenant_id, project_id) not in self.heads:
            raise ResourceNotFoundError("Version", str(target_version))
        number, _ = self.heads[(tenant_id, project_id)]
        self.state_messages[tenant_id].append(message)
        return Version(id=uuid.uuid4().hex[:8], project_id=project_id,
                       version_number=number + 1,
                       checksum=checksum(f"{tenant_id}:rollback:{number + 1}"), is_active=False)

    def enqueue_job(self, *, tenant_id: str, job_id: str, project_id: str, version_id: str,
                    job_type: str, input_payload: dict, idempotency_key: str,
                    max_attempts: int = 3) -> tuple[Job, bool]:
        existing = self._jobs_by_key.get((tenant_id, idempotency_key))
        if existing is not None:
            previous = self._job_payloads[(tenant_id, existing)]
            equivalent = (
                previous["project_id"] == project_id
                and previous["version_id"] == version_id
                and previous["job_type"] == job_type
                and previous["input"] == dict(input_payload)
            )
            if not equivalent:
                raise IdempotencyConflictError(
                    "The idempotency key was already used for a different job request."
                )
            return self._jobs[(tenant_id, existing)], False
        job = Job(id=job_id, tenant_id=tenant_id, project_id=project_id, version_id=version_id,
                  job_type=job_type, status=JobStatus.PENDING, idempotency_key=idempotency_key,
                  created_at=datetime.now(UTC))
        self._jobs[(tenant_id, job_id)] = job
        self._job_payloads[(tenant_id, job_id)] = {
            "project_id": project_id, "version_id": version_id,
            "job_type": job_type, "input": dict(input_payload),
        }
        self._jobs_by_key[(tenant_id, idempotency_key)] = job_id
        return job, True

    def get_job(self, tenant_id: str, job_id: str) -> Job:
        job = self._jobs.get((tenant_id, job_id))
        if job is None:
            raise ResourceNotFoundError("Job", job_id)
        return job

    def cancel_job(self, tenant_id: str, job_id: str) -> bool:
        job = self._jobs.get((tenant_id, job_id))
        if job is None or job.status not in {JobStatus.PENDING, JobStatus.RUNNING}:
            return False
        self._jobs[(tenant_id, job_id)] = job.model_copy(update={"status": JobStatus.CANCELLED})
        return True

    def resolve_publication_snapshot(self, resource: ResourceRef, target_version: int, *,
                                     base_version: int | None) -> PublicationSnapshot:
        return PublicationSnapshot(
            tenant_id=resource.tenant_id, organization_id=resource.organization_id,
            project_id=str(resource.project_id), target_version=target_version,
            checksum=checksum(f"{resource.tenant_id}:{target_version}"),
            diff_payload={"tenant": resource.tenant_id},
        )

    def save_publication_candidate(self, candidate):
        self._candidates[(candidate.tenant_id, candidate.id)] = candidate
        return candidate

    def get_publication_candidate(self, tenant_id: str, candidate_id: str):
        candidate = self._candidates.get((tenant_id, candidate_id))
        if candidate is None:
            raise ResourceNotFoundError("publication_candidate", candidate_id)
        return candidate

    def save_publication_approval(self, approval):
        return approval

    def get_publication_approval(self, tenant_id: str, approval_id: str):
        raise ResourceNotFoundError("publication_approval", approval_id)

    def get_published_version(self, tenant_id: str, project_id: str) -> int | None:
        return None

    def get_publication_history(self, tenant_id: str, project_id: str) -> tuple:
        return ()

    def seed_proposal(self, tenant_id: str, project_id: str, proposal_id: str) -> dict:
        row = {
            "project_id": project_id,
            "author": "alice" if tenant_id == TENANT_A else "bob",
            "status": "pending",
            "proposal_sha256": checksum(f"{tenant_id}:{proposal_id}"),
            "base_checksum": checksum(f"{tenant_id}:{VERSION}"),
        }
        self._proposals[(tenant_id, project_id, proposal_id)] = row
        return row

    def review_agent_proposal(self, tenant_id: str, project_id: str, proposal_id: str) -> dict:
        row = self._proposals.get((tenant_id, project_id, proposal_id))
        if row is None:
            raise ResourceNotFoundError("Agent proposal", proposal_id)
        return dict(row)

    def reject_agent_proposal(self, tenant_id: str, project_id: str, proposal_id: str, *,
                              principal_id: str, expected_sha256: str) -> dict:
        row = self.review_agent_proposal(tenant_id, project_id, proposal_id)
        if row["proposal_sha256"] != expected_sha256:
            raise IdempotencyConflictError("La propuesta cambió durante la revisión.")
        row["status"] = "rejected"
        return {"proposal_id": proposal_id, "status": "rejected"}

    def approve_agent_proposal_to_draft(self, *args, **kwargs):
        raise AssertionError("aprobar una propuesta ajena no debe alcanzar el repositorio")


class StaticVerifier:
    def __init__(self, *principals: Principal) -> None:
        self._by_token = {principal.id: principal for principal in principals}

    def verify(self, token: str) -> Principal:
        principal = self._by_token.get(token)
        if principal is None:
            raise OIDCTokenError()
        return principal


class _ScheduleCursor:
    def __init__(self, table: dict, rows: list) -> None:
        self._table, self._rows = table, rows

    def execute(self, query: str, params: tuple = ()) -> None:
        statement = " ".join(query.split())
        if statement.startswith("INSERT INTO enterprise_refresh_schedules"):
            (tenant, schedule_id, project, version, source, principal_id,
             generation, interval, due, enabled) = params
            self._table[(tenant, schedule_id)] = {
                "tenant_id": tenant, "id": schedule_id, "project_id": project,
                "version_id": version, "source_id": source, "principal_id": principal_id,
                "generation": generation, "interval_seconds": interval,
                "next_due_at": due, "enabled": enabled,
            }
        elif statement.startswith(
            "SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND id=%s"
        ):
            row = self._table.get((params[0], params[1]))
            self._rows[:] = [row] if row is not None else []
        elif statement.startswith(
            "SELECT * FROM enterprise_refresh_schedules WHERE tenant_id=%s AND project_id=%s"
        ):
            self._rows[:] = sorted(
                (row for (_, _), row in self._table.items()
                 if row["tenant_id"] == params[0] and row["project_id"] == params[1]),
                key=lambda row: (row["next_due_at"], row["id"]),
            )
        else:
            raise AssertionError(f"sentencia inesperada: {statement}")

    def fetchone(self):
        return self._rows[0] if self._rows else None

    def fetchall(self):
        return list(self._rows)


class ScheduleStore:

    def __init__(self) -> None:
        self.rows: dict[tuple[str, str], dict] = {}
        self._rows: list = []
        self.versions = {
            (TENANT_A, VERSION): SimpleNamespace(project_id=PROJECT),
            (TENANT_B, "version-b"): SimpleNamespace(project_id=PROJECT),
        }

    def get_version(self, tenant_id: str, version_id: str):
        version = self.versions.get((tenant_id, version_id))
        if version is None:
            raise ResourceNotFoundError("Version", version_id)
        return version

    @contextmanager
    def transaction(self, tenant_id: str):
        yield _ScheduleCursor(self.rows, self._rows)


def credential_body(**overrides) -> dict:
    payload = secret_payload(token=SECRET_A)
    payload.update(overrides)
    return payload


def build_two_tenant_auth() -> tuple[TwoTenantStore, AuthorizationService, Principal, Principal]:
    store = TwoTenantStore()
    auth = AuthorizationService(store)
    store.attach(auth)
    alice, bob = principal_of(TENANT_A, "alice"), principal_of(TENANT_B, "bob")
    store.principals.update({"alice": alice, "bob": bob})
    auth.grant(RoleAssignment(principal_id="alice", tenant_id=TENANT_A, role=Role.EDITOR,
                              scope=ResourceScope.PROJECT, resource_id=PROJECT))
    auth.grant(RoleAssignment(principal_id="bob", tenant_id=TENANT_B, role=Role.EDITOR,
                              scope=ResourceScope.PROJECT, resource_id=PROJECT))
    for tenant, user in ((TENANT_A, "alice"), (TENANT_B, "bob")):
        auth.grant_permission(PermissionAssignment(
            tenant_id=tenant, principal_id=user, permission=Permission.MANAGE_CONNECTIONS,
            scope=ResourceScope.PROJECT, resource_id=PROJECT))
    return store, auth, alice, bob


@pytest.fixture
def api(monkeypatch):
    monkeypatch.setenv(MASTER_KEY_ENV_VAR, base64.b64encode(os.urandom(32)).decode())
    store, auth, alice, bob = build_two_tenant_auth()
    analysis = AnalysisService(
        authorization=auth, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend())),
    )
    credentials = ConnectorCredentialService(_MemoryRecords(), CredentialCipher.from_environment())
    client = TestClient(create_app(
        store=store, verifier=StaticVerifier(alice, bob),
        allowed_origins=["http://localhost"], allowed_hosts=["testserver"],
        analysis=analysis, refresh=RefreshScheduleDirectory(ScheduleStore(), auth),
        credentials=credentials,
    ))
    return SimpleNamespace(client=client, store=store, auth=auth, alice=alice, bob=bob,
                           analysis=analysis)


def headers(user: str) -> dict[str, str]:
    return {"Authorization": f"Bearer {user}"}


def assert_no_tenant_a_leak(response) -> None:
    body = response.text
    for marker in FOREIGN_MARKERS:
        assert marker not in body, f"fuga del tenant A detectada: {marker!r} en {body[:200]}"


def alice_snapshot(api) -> str:
    return api.analysis.run(api.alice, PROJECT, sum_query()).snapshot_id


def seed_alice_job(store: TwoTenantStore, idempotency_key: str) -> Job:
    job, _ = store.enqueue_job(
        tenant_id=TENANT_A, job_id=str(uuid.uuid4()), project_id=PROJECT, version_id=VERSION,
        job_type="TABLEAU_IMPORT",
        input_payload={"source_key": f"{TENANT_A}/uploads/reporte-A.twbx",
                       "source_name": "reporte-A.twbx", "display_name": None},
        idempotency_key=idempotency_key,
    )
    return job


def alice_schedule(api) -> str:
    created = api.client.post(
        f"/api/projects/{PROJECT}/refresh-schedules", headers=headers("alice"),
        json={"version_id": VERSION, "source_id": SOURCE, "interval_seconds": 120},
    )
    assert created.status_code == 201, created.text
    return created.json()["id"]


def alice_candidate(api) -> str:
    created = api.client.post(f"/api/projects/{PROJECT}/publication-requests",
                              headers=headers("alice"), json={"target_version": 1})
    assert created.status_code == 201, created.text
    return created.json()["id"]


def test_every_authenticated_route_rejects_foreign_ids_without_leaking(api):
    snapshot_a = alice_snapshot(api)
    job_a = seed_alice_job(api.store, "idem-ruta")
    schedule_a = alice_schedule(api)
    candidate_a = alice_candidate(api)
    proposal_a = str(uuid.uuid4())
    api.store.seed_proposal(TENANT_A, PROJECT, proposal_a)
    attacks = [
        ("GET", f"/api/versions/{VERSION_SOLO_A}/runtime", None),
        ("POST", f"/api/versions/{VERSION_SOLO_A}/query", {"from_datasource": "orders"}),
        ("GET", f"/api/projects/{PROJECT_SOLO_A}/authoring", None),
        ("POST", f"/api/projects/{PROJECT_SOLO_A}/authoring/drafts",
         {"base_version": 1, "base_checksum": checksum("solo-a"),
          "semantic_ops": [{"kind": "remove", "target": "entity", "name": "x"}]}),
        ("POST", f"/api/projects/{PROJECT_SOLO_A}/authoring/rollback",
         {"base_version": 1, "base_checksum": checksum("solo-a"), "target_version": 1}),
        ("POST", f"/api/projects/{PROJECT_SOLO_A}/publication-requests",
         {"target_version": 1}),
        ("POST", f"/api/publication-candidates/{candidate_a}/approve", None),
        ("POST", f"/api/publication-candidates/{candidate_a}/activate",
         {"approval_id": str(uuid.uuid4())}),
        ("POST", f"/api/projects/{PROJECT_SOLO_A}/versions/{VERSION_SOLO_A}/jobs",
         {"source_key": "k/t.zip", "source_name": "t.zip"}),
        ("GET", f"/api/jobs/{job_a.id}", None),
        ("POST", f"/api/jobs/{job_a.id}/cancel", None),
        ("GET", f"/api/projects/{PROJECT}/analysis/{snapshot_a}", None),
        ("POST", f"/api/projects/{PROJECT}/analysis/{snapshot_a}/replay", None),
        ("GET", f"/api/projects/{PROJECT_SOLO_A}/knowledge/search?q=cpu", None),
        ("GET", f"/api/projects/{PROJECT_SOLO_A}/refresh-schedules", None),
        ("GET", f"/api/projects/{PROJECT}/refresh-schedules/{schedule_a}", None),
        ("GET", f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}", None),
        ("DELETE", f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}", None),
        ("POST", f"/api/projects/{PROJECT}/agent/proposals/{proposal_a}/reject",
         {"proposal_sha256": checksum(f"{TENANT_A}:{proposal_a}"),
          "base_checksum": checksum(f"{TENANT_A}:{VERSION}")}),
    ]
    for method, path, body in attacks:
        response = api.client.request(method, path, headers=headers("bob"), json=body)
        assert response.status_code in {400, 403, 404}, (path, response.status_code, response.text)
        assert_no_tenant_a_leak(response)
    assert api.store.state_messages[TENANT_A] == [MESSAGE_A]
    assert api.store.get_job(TENANT_A, job_a.id).status is JobStatus.PENDING


def test_candidate_and_proposal_of_another_tenant_stay_invisible_even_with_real_hashes(api):
    candidate_a = alice_candidate(api)
    approval_a = str(uuid.uuid4())
    proposal_a = str(uuid.uuid4())
    api.store.seed_proposal(TENANT_A, PROJECT, proposal_a)
    approve = api.client.post(f"/api/publication-candidates/{candidate_a}/approve",
                              headers=headers("bob"))
    activate = api.client.post(f"/api/publication-candidates/{candidate_a}/activate",
                               headers=headers("bob"), json={"approval_id": approval_a})
    reject = api.client.post(
        f"/api/projects/{PROJECT}/agent/proposals/{proposal_a}/reject",
        headers=headers("bob"),
        json={"proposal_sha256": checksum(f"{TENANT_A}:{proposal_a}"),
              "base_checksum": checksum(f"{TENANT_A}:{VERSION}")},
    )
    for response in (approve, activate, reject):
        assert response.status_code in {403, 404}
        assert_no_tenant_a_leak(response)
        assert checksum(f"{TENANT_A}:{proposal_a}") not in response.text
    wrong_sha = api.client.post(
        f"/api/projects/{PROJECT}/agent/proposals/{proposal_a}/reject",
        headers=headers("alice"),
        json={"proposal_sha256": "0" * 64, "base_checksum": checksum(f"{TENANT_A}:{VERSION}")},
    )
    assert wrong_sha.status_code == 409
    assert checksum(f"{TENANT_A}:{proposal_a}") not in wrong_sha.text


def test_connectors_registry_is_byte_identical_for_every_tenant(api):
    alice_view = api.client.get("/api/connectors", headers=headers("alice"))
    bob_view = api.client.get("/api/connectors", headers=headers("bob"))
    assert alice_view.status_code == 200 and bob_view.status_code == 200
    assert alice_view.content == bob_view.content
    assert TENANT_A not in alice_view.text and TENANT_B not in bob_view.text


def test_same_idempotency_key_in_two_tenants_creates_two_jobs_and_dedupes_within_one(api):
    job_payload = {"source_key": f"{TENANT_A}/uploads/{PROJECT}/reporte.twbx",
                   "source_name": "reporte.twbx"}
    key = "idem-compartida-123"
    first = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("alice"), "Idempotency-Key": key}, json=job_payload)
    second = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": key},
        json={**job_payload, "source_key": f"{TENANT_B}/uploads/{PROJECT}/reporte.twbx"})
    assert first.status_code == 201 and second.status_code == 201
    job_a, job_b = first.json(), second.json()
    assert job_a["id"] != job_b["id"]
    assert job_a["tenant_id"] == TENANT_A and job_b["tenant_id"] == TENANT_B
    replay = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("alice"), "Idempotency-Key": key}, json=job_payload)
    assert replay.status_code == 200 and replay.json()["id"] == job_a["id"]
    conflict = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("alice"), "Idempotency-Key": key},
        json={**job_payload, "source_name": "otro.twbx"})
    assert conflict.status_code == 409
    assert conflict.json()["error"] == "IDEMPOTENCY_CONFLICT"
    assert job_b["id"] not in conflict.text and job_a["id"] not in second.text


@pytest.fixture
def jwt_world(monkeypatch):
    monkeypatch.setenv(MASTER_KEY_ENV_VAR, base64.b64encode(os.urandom(32)).decode())
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key()))
    jwk["kid"] = "adv"
    verifier = JWTVerifier(jwks_by_issuer={ISSUER: {"keys": [jwk]}},
                           trusted_audiences={"dataviz"})

    def encode(sub: str, tenant_id: str) -> str:
        return jwt.encode(
            {"iss": ISSUER, "aud": "dataviz", "sub": sub, "tenant_id": tenant_id,
             "scope": "dataviz:read dataviz:write jobs:run",
             "exp": datetime.now(UTC) + timedelta(hours=1)},
            key, algorithm="RS256", headers={"kid": "adv"},
        )

    store, auth, alice, bob = build_two_tenant_auth()
    client = TestClient(create_app(store=store, verifier=verifier,
                                   allowed_origins=["http://localhost"],
                                   allowed_hosts=["testserver"]))
    return SimpleNamespace(client=client, store=store, auth=auth, encode=encode,
                           alice=alice, bob=bob)


def test_swapped_tenant_claim_yields_a_principal_without_grants_in_either_tenant(jwt_world):
    world = jwt_world
    legit = world.encode("alice", TENANT_A)
    swapped = world.encode("alice", TENANT_B)
    job_a = seed_alice_job(world.store, "idem-swap")
    ok = world.client.get(f"/api/projects/{PROJECT}/authoring", headers=headers(legit))
    assert ok.status_code == 200 and MESSAGE_A in ok.text
    for method, path, body in (
        ("GET", f"/api/projects/{PROJECT}/authoring", None),
        ("GET", f"/api/versions/{VERSION}/runtime", None),
        ("POST", f"/api/versions/{VERSION}/query", {"from_datasource": "orders"}),
        ("GET", f"/api/jobs/{job_a.id}", None),
        ("POST", f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
         {"source_key": "k/x.twbx", "source_name": "x.twbx"}),
    ):
        extra = {"Idempotency-Key": str(uuid.uuid4())} if path.endswith("/jobs") else {}
        request_headers = {**headers(swapped), **extra}
        response = world.client.request(method, path, headers=request_headers, json=body)
        assert response.status_code == 403, (path, response.status_code, response.text)
        assert_no_tenant_a_leak(response)
        assert TENANT_B not in response.text
    world.auth.grant(RoleAssignment(principal_id="bob", tenant_id=TENANT_B, role=Role.EDITOR,
                                    scope=ResourceScope.PROJECT, resource_id=PROJECT))
    still_denied = world.client.get(f"/api/projects/{PROJECT}/authoring",
                                    headers=headers(swapped))
    assert still_denied.status_code == 403


def test_permission_revoked_between_requests_is_rechecked_on_every_request(api):
    saved = api.client.post(f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
                            headers=headers("alice"), json=credential_body())
    assert saved.status_code == 201
    snapshot_a = alice_snapshot(api)
    assert api.client.get(f"/api/projects/{PROJECT}/connector-credentials",
                          headers=headers("alice")).status_code == 200
    assert api.client.get(f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
                          headers=headers("alice")).status_code == 200
    assert api.client.get(f"/api/projects/{PROJECT}/analysis/{snapshot_a}",
                          headers=headers("alice")).status_code == 200
    api.auth.revoke(principal_id="alice", tenant_id=TENANT_A,
                    scope=ResourceScope.PROJECT, resource_id=PROJECT)
    api.auth.revoke_permission(principal_id="alice", tenant_id=TENANT_A,
                               permission=Permission.MANAGE_CONNECTIONS,
                               scope=ResourceScope.PROJECT, resource_id=PROJECT)
    for method, path in (
        ("GET", f"/api/projects/{PROJECT}/connector-credentials"),
        ("GET", f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}"),
        ("GET", f"/api/projects/{PROJECT}/analysis/{snapshot_a}"),
        ("GET", f"/api/projects/{PROJECT}/authoring"),
    ):
        response = api.client.request(method, path, headers=headers("alice"))
        assert response.status_code == 403, (path, response.status_code)
        assert_no_tenant_a_leak(response)
    assert SECRET_A not in api.client.get(
        f"/api/projects/{PROJECT}/connector-credentials", headers=headers("alice")).text


def test_refresh_schedules_with_identical_ids_stay_tenant_scoped(api):
    schedule_a = alice_schedule(api)
    bob_list = api.client.get(f"/api/projects/{PROJECT}/refresh-schedules",
                              headers=headers("bob"))
    assert bob_list.status_code == 200 and bob_list.json()["schedules"] == []
    bob_get = api.client.get(f"/api/projects/{PROJECT}/refresh-schedules/{schedule_a}",
                             headers=headers("bob"))
    assert bob_get.status_code == 404
    assert_no_tenant_a_leak(bob_get)
    foreign_version = api.client.post(
        f"/api/projects/{PROJECT}/refresh-schedules", headers=headers("bob"),
        json={"version_id": VERSION, "source_id": SOURCE, "interval_seconds": 120})
    assert foreign_version.status_code == 404
    assert_no_tenant_a_leak(foreign_version)
    own = api.client.post(
        f"/api/projects/{PROJECT}/refresh-schedules", headers=headers("bob"),
        json={"version_id": "version-b", "source_id": SOURCE, "interval_seconds": 120})
    assert own.status_code == 201
    alice_list = api.client.get(f"/api/projects/{PROJECT}/refresh-schedules",
                                headers=headers("alice"))
    assert [item["id"] for item in alice_list.json()["schedules"]] == [schedule_a]
    bob_listed = api.client.get(f"/api/projects/{PROJECT}/refresh-schedules",
                                headers=headers("bob"))
    assert [item["id"] for item in bob_listed.json()["schedules"]] == [own.json()["id"]]
    assert own.json()["id"] != schedule_a


def test_connector_credentials_with_identical_source_ids_stay_tenant_scoped(api):
    saved = api.client.post(f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
                            headers=headers("alice"), json=credential_body())
    assert saved.status_code == 201
    bob_get = api.client.get(f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
                             headers=headers("bob"))
    assert bob_get.status_code == 404 and SECRET_A not in bob_get.text
    bob_saved = api.client.post(
        f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
        headers=headers("bob"), json={**credential_body(), "token": "SECRET-TOKEN-B"})
    assert bob_saved.status_code == 201
    bob_list = api.client.get(f"/api/projects/{PROJECT}/connector-credentials",
                              headers=headers("bob"))
    alice_list = api.client.get(f"/api/projects/{PROJECT}/connector-credentials",
                                headers=headers("alice"))
    assert "SECRET-TOKEN-B" not in alice_list.text
    assert SECRET_A not in bob_list.text
    assert [item["source_id"] for item in bob_list.json()["credentials"]] == [SOURCE]
    assert [item["source_id"] for item in alice_list.json()["credentials"]] == [SOURCE]


@pytest.mark.parametrize("weird_job_id", [" ", "j" * 2048, "job-🚀-α", "../../etc/passwd"])
def test_hostile_job_ids_never_leak_or_crash(api, weird_job_id):
    response = api.client.get(f"/api/jobs/{weird_job_id}", headers=headers("bob"))
    assert response.status_code in {400, 403, 404}, (weird_job_id, response.text)
    assert_no_tenant_a_leak(response)
    cancel = api.client.post(f"/api/jobs/{weird_job_id}/cancel", headers=headers("bob"))
    assert cancel.status_code in {400, 403, 404}
    assert_no_tenant_a_leak(cancel)


def test_duplicate_json_keys_and_schema_bounds_are_handled_without_leaking(api):
    seed_alice_job(api.store, "idem-dup")
    source_prefix = f"{TENANT_B}/uploads/{PROJECT}/"
    raw = json.dumps({"source_key": source_prefix + "dup.twbx", "source_name": "uno.twbx",
                      "source_name": "dos.twbx"})
    duplicated = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": "idem-claves-duplicadas",
                 "Content-Type": "application/json"},
        content=raw)
    assert duplicated.status_code in {200, 201, 400}
    assert_no_tenant_a_leak(duplicated)
    empty_key = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": "   "},
        json={"source_key": source_prefix + "x.twbx", "source_name": "x.twbx"})
    assert empty_key.status_code == 400
    oversized_key = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": "k" * 256},
        json={"source_key": source_prefix + "x.twbx", "source_name": "x.twbx"})
    assert oversized_key.status_code == 400
    oversized_source = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": str(uuid.uuid4())},
        json={"source_key": source_prefix.ljust(513, "s"), "source_name": "x.twbx"})
    assert oversized_source.status_code == 400
    max_source = api.client.post(
        f"/api/projects/{PROJECT}/versions/{VERSION}/jobs",
        headers={**headers("bob"), "Idempotency-Key": str(uuid.uuid4())},
        json={"source_key": source_prefix.ljust(510, "s"), "source_name": "🎮-unicode.twbx",
              "display_name": "título 日本 🚀"})
    assert max_source.status_code == 201
    assert_no_tenant_a_leak(max_source)


def test_refresh_interval_and_credential_ttl_bounds(api):
    for interval, expected in ((59, 400), (60, 201), (604800, 201), (604801, 400)):
        response = api.client.post(
            f"/api/projects/{PROJECT}/refresh-schedules", headers=headers("alice"),
            json={"version_id": VERSION, "source_id": SOURCE, "interval_seconds": interval})
        assert response.status_code == expected, (interval, response.status_code, response.text)
    for ttl, expected in ((0, 400), (1, 201), (31536000, 201), (31536001, 400)):
        response = api.client.post(
            f"/api/projects/{PROJECT}/connector-credentials/{SOURCE}",
            headers=headers("alice"), json=credential_body(ttl_seconds=ttl))
        assert response.status_code == expected, (ttl, response.status_code)


def test_identical_resource_ids_return_disjoint_tenant_data(api):
    alice_runtime = api.client.get(f"/api/versions/{VERSION}/runtime", headers=headers("alice"))
    bob_runtime = api.client.get(f"/api/versions/{VERSION}/runtime", headers=headers("bob"))
    assert alice_runtime.status_code == 200 and bob_runtime.status_code == 200
    assert TENANT_A in alice_runtime.text and TENANT_A not in bob_runtime.text
    assert TENANT_B in bob_runtime.text and TENANT_B not in alice_runtime.text
    aggregate = sum_query().to_dict()
    alice_rows = api.client.post(f"/api/versions/{VERSION}/query", headers=headers("alice"),
                                 json=aggregate)
    bob_rows = api.client.post(f"/api/versions/{VERSION}/query", headers=headers("bob"),
                               json=aggregate)
    assert alice_rows.status_code == 200 and bob_rows.status_code == 200
    assert '"total":20' in alice_rows.text and '"total":999' not in alice_rows.text
    assert '"total":999' in bob_rows.text and '"total":20' not in bob_rows.text
    alice_state = api.client.get(f"/api/projects/{PROJECT}/authoring", headers=headers("alice"))
    bob_state = api.client.get(f"/api/projects/{PROJECT}/authoring", headers=headers("bob"))
    assert MESSAGE_A in alice_state.text and MESSAGE_A not in bob_state.text
    assert "mensaje-b" in bob_state.text and "mensaje-b" not in alice_state.text


def test_foreign_base_checksum_replay_is_rejected_by_cas_not_applied(api):
    client = TestClient(
        create_app(store=api.store, verifier=StaticVerifier(api.alice, api.bob),
                   allowed_origins=["http://localhost"], allowed_hosts=["testserver"],
                   analysis=api.analysis,
                   refresh=RefreshScheduleDirectory(ScheduleStore(), api.auth)),
        raise_server_exceptions=False,
    )
    alice_head = api.store.get_authoring_state(TENANT_A, PROJECT)["head"]
    bob_before = api.store.state_messages[TENANT_B][:]
    replayed = client.post(
        f"/api/projects/{PROJECT}/authoring/drafts",
        headers={**headers("bob"), "Idempotency-Key": "idem-cas"},
        json={"base_version": alice_head["version_number"],
              "base_checksum": alice_head["checksum"],
              "semantic_ops": [{"kind": "remove", "target": "entity", "name": "x"}],
              "message": MESSAGE_A})
    assert replayed.status_code == 409, (
        "F1: conflicto CAS devolvió "
        f"{replayed.status_code} {replayed.text!r} en vez de 409 AUTHORING_CONFLICT"
    )
    assert_no_tenant_a_leak(replayed)
    assert api.store.state_messages[TENANT_B] == bob_before
    own = client.post(
        f"/api/projects/{PROJECT}/authoring/drafts",
        headers={**headers("bob"), "Idempotency-Key": "idem-cas-2"},
        json={"base_version": 1, "base_checksum": checksum(f"{TENANT_B}:{VERSION}"),
              "semantic_ops": [{"kind": "remove", "target": "entity", "name": "x"}],
              "message": "cambio-legitimo-b"})
    assert own.status_code == 201
    assert MESSAGE_A not in " ".join(api.store.state_messages[TENANT_B])
    assert "cambio-legitimo-b" in api.store.state_messages[TENANT_B]
    assert api.store.state_messages[TENANT_A] == [MESSAGE_A]


@pytest.fixture
def motion_world(tmp_path):
    store, auth, alice, bob = build_two_tenant_auth()
    now = datetime.now(UTC)
    analysis = AnalysisService(
        authorization=auth, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(InMemoryObjectBackend())),
        source_observer=lambda *_: SourceObservation(
            version_id=VERSION, datasource="orders", checked_at=now - timedelta(minutes=1),
            valid_until=now + timedelta(hours=1)),
    )
    font = tmp_path / "fixture.ttf"
    font.write_bytes(b"fixture font")
    lock = tmp_path / "Cargo.lock"
    lock.write_text("version = 4\n", encoding="utf-8")
    worker = build_motion_worker(analysis, root=tmp_path / "jobs", font_file=font,
                                 font_family="Fixture", cargo_lock=lock)
    client = TestClient(create_app(store=store, verifier=StaticVerifier(alice, bob),
                                   allowed_origins=["http://localhost"],
                                   allowed_hosts=["testserver"],
                                   analysis=analysis, motion_worker=worker))
    return SimpleNamespace(client=client, worker=worker, analysis=analysis, alice=alice, bob=bob)


def prepared_motion_job(world) -> dict:
    snapshot = world.analysis.run(world.alice, PROJECT, sum_query())
    base = f"/api/projects/{PROJECT}/motion"
    draft = world.client.post(base + "/draft", headers=headers("alice"),
                              json={"snapshot_id": snapshot.snapshot_id})
    assert draft.status_code == 200, draft.text
    spec = draft.json()["spec"]
    prepared = world.client.post(base, headers=headers("alice"),
                                 json={"snapshot_id": snapshot.snapshot_id, "spec": spec})
    assert prepared.status_code == 200, prepared.text
    return prepared.json()


def test_motion_job_of_another_tenant_is_invisible_even_with_valid_permissions(motion_world):
    job = prepared_motion_job(motion_world)
    route = f"/api/projects/{PROJECT}/motion/{job['job_id']}"
    for method, path, body in (
        ("GET", route, None),
        ("GET", route + "/captions", None),
        ("GET", route + "/video", None),
        ("POST", route + "/render", {"spec_hash": job["spec_hash"]}),
        ("POST", route + "/cancel", {"spec_hash": job["spec_hash"]}),
    ):
        response = motion_world.client.request(method, path, headers=headers("bob"), json=body)
        assert response.status_code == 403, (path, response.status_code, response.text)
        assert job["job_id"] not in response.text
    own = motion_world.client.get(route, headers=headers("alice"))
    assert own.status_code == 200 and own.json()["job_id"] == job["job_id"]
    assert own.json()["status"] == "prepared"


@pytest.mark.parametrize("weird", [" ", "z" * 2048, "job-🚀", "../../escape"])
def test_motion_hostile_job_ids_are_bounded_without_leaking(motion_world, weird):
    job = prepared_motion_job(motion_world)
    for user in ("bob", "alice"):
        response = motion_world.client.get(
            f"/api/projects/{PROJECT}/motion/{weird}", headers=headers(user))
        assert response.status_code in {400, 403, 404}, (weird, response.text)
        assert job["job_id"] not in response.text


def test_motion_draft_with_foreign_snapshot_id_is_denied(motion_world):
    snapshot = motion_world.analysis.run(motion_world.alice, PROJECT, sum_query())
    response = motion_world.client.post(
        f"/api/projects/{PROJECT}/motion/draft", headers=headers("bob"),
        json={"snapshot_id": snapshot.snapshot_id})
    assert response.status_code in {403, 404}
    assert snapshot.snapshot_id not in response.text
