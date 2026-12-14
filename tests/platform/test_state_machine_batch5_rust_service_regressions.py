from __future__ import annotations

import json
import subprocess
from contextlib import nullcontext
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any
from unittest.mock import Mock

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from jwt.algorithms import RSAAlgorithm

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    Job,
    JobStatus,
    SanitizedServiceError,
    Scope,
)
from apps.dataviz_service.governance import rust_publication
from apps.dataviz_service.governance.publication import (
    PublicationConflictError,
    PublicationService,
)
from apps.dataviz_service.knowledge.documents import EnterpriseDocument
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.runtime import rust_query_planner
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.query_planner import PolicyViolationError, QueryPlanner
from apps.dataviz_service.runtime.rust_executor import RustQueryConfig
from apps.dataviz_service.security import (
    rust_authorization,
    rust_connector_credentials,
    rust_identity,
    rust_rls,
    rust_ssrf,
)
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceRef,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.connector_credentials import (
    CONNECTOR_BINDING_STALE,
    ConnectorCredentialSecret,
    ConnectorCredentialService,
)
from apps.dataviz_service.security.identity import (
    JWTVerifier,
    OIDCBoundary,
    Principal,
    issuer_scoped_principal_id,
)
from apps.dataviz_service.security.rls import (
    RLSContractError,
    RLSContractValidator,
    RLSRoleContract,
)
from apps.dataviz_service.security.ssrf import SSRFBoundary, SSRFError
from apps.dataviz_service.tests.test_connector_credentials import (
    _MemoryRecords,
    make_cipher,
    secret_payload,
)
from apps.dataviz_service.tests.test_publication_approval import (
    FakePublicationVersions,
    configured_service,
    grant,
    principal,
    request_candidate,
)
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission
from core.contracts.query_ast import Predicate, QueryPolicy, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    SemanticModel,
)
from core.rust_binary import workspace_binary


def _field_ref(name: str) -> Expression:
    return Expression(kind="field_ref", name=name)

REPO_ROOT = Path(__file__).resolve().parents[2]
MODES = ("python", "shadow", "rust")


def _bin(name: str) -> Path:
    path = workspace_binary(name)
    assert path.is_file(), f"Missing release binary at {path}"
    return path


@pytest.mark.parametrize("mode", MODES)
def test_f2_ssrf_blocks_ipv6_multicast_across_modes(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_ssrf.MODE_ENV, mode)
    monkeypatch.setenv(rust_ssrf.BINARY_ENV, str(_bin("dataviz-service-ssrf")))
    boundary = SSRFBoundary()
    for blocked in (
        "https://[ff02::1]/meta",
        "https://[ff0e::1]/meta",
        "https://[ff00::1]/meta",
    ):
        with pytest.raises(SSRFError):
            boundary.validate_url(blocked)
    assert boundary.validate_url("https://[2606:4700:4700::1111]/ok") == (
        "https://[2606:4700:4700::1111]/ok"
    )


@pytest.mark.parametrize("mode", MODES)
def test_f3_rls_rejects_empty_column_literal_mentions_and_self_comparisons(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_rls.MODE_ENV, mode)
    monkeypatch.setenv(rust_rls.BINARY_ENV, str(_bin("dataviz-service-rls")))

    with pytest.raises(RLSContractError):
        RLSContractValidator.validate_sql_tenant_predicate("region = 'west'", "")
    with pytest.raises(RLSContractError):
        RLSContractValidator.validate_role_contract(
            RLSRoleContract(
                role_name="r1",
                table_name="orders",
                filter_expression="region = 'west'",
                tenant_key_column="",
            ),
            "tenant-a",
        )
    with pytest.raises(RLSContractError):
        RLSContractValidator.validate_sql_tenant_predicate("region = 'tenant_id'", "tenant_id")

    for tautology in (
        "tenant_id = tenant_id",
        "tenant_id == tenant_id",
        "tenant_id >= tenant_id",
        "tenant_id IN (tenant_id)",
        "tenant_id IN ('tenant-a', tenant_id)",
        "t.tenant_id = t.tenant_id",
        "[tenant_id] = [TENANT_ID]",
        "lower(tenant_id) = lower(tenant_id)",
    ):
        with pytest.raises(RLSContractError):
            RLSContractValidator.validate_sql_tenant_predicate(tautology, "tenant_id")
        with pytest.raises(RLSContractError):
            RLSContractValidator.validate_role_contract(
                RLSRoleContract(
                    role_name="r1",
                    table_name="orders",
                    filter_expression=tautology,
                    tenant_key_column="tenant_id",
                ),
                "tenant-a",
            )

    assert (
        RLSContractValidator.validate_sql_tenant_predicate("tenant_id = 'tenant-a'", "tenant_id")
        == "tenant_id = 'tenant-a'"
    )
    RLSContractValidator.validate_role_contract(
        RLSRoleContract(
            role_name="r1",
            table_name="orders",
            filter_expression="USERPRINCIPALNAME() = [Tenant_Key]",
            tenant_key_column="tenant_key",
        ),
        "tenant-a",
    )


@pytest.mark.parametrize("mode", MODES)
def test_be03_multi_issuer_identity_and_authorization_prevent_subject_collision(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_identity.MODE_ENV, mode)
    monkeypatch.setenv(
        rust_identity.BINARY_ENV, str(_bin("dataviz-service-identity"))
    )
    monkeypatch.setenv(rust_authorization.MODE_ENV, mode)
    monkeypatch.setenv(
        rust_authorization.BINARY_ENV,
        str(_bin("dataviz-service-authorization")),
    )

    issuer_a = "https://idp-a.example.test"
    issuer_b = "https://idp-b.example.test"
    now = datetime.now(UTC)

    multi_boundary = OIDCBoundary(
        trusted_issuers={issuer_a, issuer_b},
        trusted_audiences={"dataviz-api"},
        clock=lambda: now,
    )
    alice_a = multi_boundary.validate(
        {
            "sub": "alice",
            "iss": issuer_a,
            "aud": "dataviz-api",
            "tenant_id": "tenant-a",
            "exp": now + timedelta(minutes=5),
        }
    )
    alice_b = multi_boundary.validate(
        {
            "sub": "alice",
            "iss": issuer_b,
            "aud": "dataviz-api",
            "tenant_id": "tenant-a",
            "exp": now + timedelta(minutes=5),
        }
    )
    assert alice_a.id == issuer_scoped_principal_id(issuer_a, "alice")
    assert alice_b.id == issuer_scoped_principal_id(issuer_b, "alice")
    assert alice_a.id != alice_b.id

    single_boundary = OIDCBoundary(
        trusted_issuers={issuer_a},
        trusted_audiences={"dataviz-api"},
        clock=lambda: now,
    )
    single_alice = single_boundary.validate(
        {
            "sub": "alice",
            "iss": issuer_a,
            "aud": "dataviz-api",
            "tenant_id": "tenant-a",
            "exp": now + timedelta(minutes=5),
        }
    )
    assert single_alice.id == "alice"

    key_a = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_b = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk_a = RSAAlgorithm.to_jwk(key_a.public_key(), as_dict=True)
    jwk_b = RSAAlgorithm.to_jwk(key_b.public_key(), as_dict=True)
    jwk_a["kid"] = "ka"
    jwk_b["kid"] = "kb"
    verifier = JWTVerifier(
        jwks_by_issuer={issuer_a: {"keys": [jwk_a]}, issuer_b: {"keys": [jwk_b]}},
        trusted_audiences={"dataviz-api"},
    )
    tok_a = jwt.encode(
        {
            "sub": "alice",
            "iss": issuer_a,
            "aud": "dataviz-api",
            "tenant_id": "tenant-a",
            "exp": now + timedelta(minutes=5),
        },
        key_a,
        algorithm="RS256",
        headers={"kid": "ka"},
    )
    tok_b = jwt.encode(
        {
            "sub": "alice",
            "iss": issuer_b,
            "aud": "dataviz-api",
            "tenant_id": "tenant-a",
            "exp": now + timedelta(minutes=5),
        },
        key_b,
        algorithm="RS256",
        headers={"kid": "kb"},
    )
    jwt_a = verifier.verify(tok_a)
    jwt_b = verifier.verify(tok_b)
    assert jwt_a.id == alice_a.id
    assert jwt_b.id == alice_b.id

    repo = InMemoryAuthorizationRepository()
    authz = AuthorizationService(repo)
    target = ResourceRef(tenant_id="tenant-a", organization_id="org-a", project_id="proj-a")
    authz.grant(
        RoleAssignment(
            principal_id="alice",
            issuer=issuer_a,
            tenant_id="tenant-a",
            role=Role.OWNER,
            scope=ResourceScope.PROJECT,
            resource_id="proj-a",
        )
    )
    assert authz.is_authorized(alice_a, Permission.PUBLISH, target) is True
    assert authz.is_authorized(alice_b, Permission.PUBLISH, target) is False
    with pytest.raises(AccessDeniedError):
        authz.authorize(alice_b, Permission.READ, target)

    direct_a = Principal(
        id="alice",
        tenant_id="tenant-a",
        issuer=issuer_a,
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ}),
        expires_at=now + timedelta(hours=1),
    )
    direct_b = Principal(
        id="alice",
        tenant_id="tenant-a",
        issuer=issuer_b,
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ}),
        expires_at=now + timedelta(hours=1),
    )
    assert authz.is_authorized(direct_a, Permission.PUBLISH, target) is True
    assert authz.is_authorized(direct_b, Permission.PUBLISH, target) is False


def test_be03_rust_authorization_binary_evaluate_grants_scopes_by_issuer() -> None:
    binary = _bin("dataviz-service-authorization")
    request = {
        "protocol": rust_authorization.PROTOCOL,
        "op": "evaluate_grants",
        "tenant_id": "tenant-a",
        "principal_id": "alice",
        "issuer": "https://idp-b.example.test",
        "organization_id": "org-a",
        "project_id": "proj-a",
        "version_id": None,
        "role_assignments": [
            {
                "tenant_id": "tenant-a",
                "principal_id": "alice",
                "issuer": "https://idp-a.example.test",
                "scope": "project",
                "resource_id": "proj-a",
                "role": "owner",
            }
        ],
        "permission_assignments": [],
    }
    proc = subprocess.run(
        [str(binary)],
        input=json.dumps(request).encode("utf-8"),
        capture_output=True,
        check=True,
        timeout=30,
        env={},
    )
    response = json.loads(proc.stdout.decode("utf-8"))
    assert response["status"] == "ok"
    assert response["result"]["roles"] == []


@pytest.mark.parametrize("mode", MODES)
def test_be06_publication_approval_and_activation_fences_enforce_permissions_on_fresh_and_replay(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_publication.MODE_ENV, mode)
    monkeypatch.setenv(
        rust_publication.BINARY_ENV,
        str(_bin("dataviz-service-governance-publication")),
    )
    service, authz, versions, requester, approver, _, project = configured_service()
    second_approver = principal("approver-2")
    grant(authz, second_approver.id, Permission.PUBLISH)

    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["v1"]}
    )
    approval = service.approve(approver, candidate.id)
    assert service.approve(approver, candidate.id) == approval

    with pytest.raises(PublicationConflictError, match="different actor"):
        service.approve(second_approver, candidate.id)

    authz.revoke_permission(
        principal_id=approver.id,
        tenant_id=project.tenant_id,
        permission=Permission.PUBLISH,
        scope=ResourceScope.PROJECT,
        resource_id=project.project_id,
    )
    with pytest.raises(AccessDeniedError):
        service.approve(approver, candidate.id)

    grant(authz, approver.id, Permission.PUBLISH)
    record = service.publish(approver, candidate.id, approval_id=approval.id)
    assert service.publish(approver, candidate.id, approval_id=approval.id) == record

    authz.revoke_permission(
        principal_id=approver.id,
        tenant_id=project.tenant_id,
        permission=Permission.PUBLISH,
        scope=ResourceScope.PROJECT,
        resource_id=project.project_id,
    )
    with pytest.raises(AccessDeniedError):
        service.publish(approver, candidate.id, approval_id=approval.id)

    revoking_versions = FakePublicationVersions()
    revoking_authz = AuthorizationService(InMemoryAuthorizationRepository())
    grant(revoking_authz, requester.id, Permission.REQUEST_PUBLISH)
    grant(revoking_authz, approver.id, Permission.PUBLISH)
    revoking_service = PublicationService(revoking_authz, revoking_versions, revoking_versions)
    cand2 = request_candidate(
        revoking_service, revoking_versions, requester, project, target_version=1, diff={"k": 1}
    )
    original_resolve = revoking_versions.resolve_publication_snapshot

    def revoke_during_resolve(*args: Any, **kwargs: Any) -> Any:
        revoking_authz.revoke_permission(
            principal_id=approver.id,
            tenant_id=project.tenant_id,
            permission=Permission.PUBLISH,
            scope=ResourceScope.PROJECT,
            resource_id=project.project_id,
        )
        return original_resolve(*args, **kwargs)

    revoking_versions.resolve_publication_snapshot = revoke_during_resolve
    with pytest.raises(AccessDeniedError):
        revoking_service.approve(approver, cand2.id)
    assert revoking_versions.approvals == {}


class _FakeDocumentCursor:
    def __init__(self) -> None:
        self.rows: list[dict[str, Any]] = []
        self.rowcount = 1
        self._result: list[dict[str, Any]] = []

    def execute(self, sql: str, params: tuple[Any, ...] = ()) -> None:
        normalized = " ".join(sql.split())
        if normalized.startswith("SELECT id FROM projects"):
            self._result = [{"id": params[1]}]
            return
        if normalized.startswith("SELECT id,created_at FROM jobs"):
            self._result = [{"id": params[1], "created_at": datetime.now(UTC)}]
            return
        if normalized.startswith("SELECT id FROM enterprise_refresh_schedules"):
            self._result = [{"id": params[1]}]
            return
        if normalized.startswith("SELECT id FROM jobs WHERE"):
            self._result = []
            return
        if normalized.startswith("DELETE FROM enterprise_documents"):
            tenant_id, project_id, source_id = params
            self.rows = [
                row
                for row in self.rows
                if not (
                    row["tenant_id"] == tenant_id
                    and row["project_id"] == project_id
                    and row["source_id"] == source_id
                )
            ]
            self._result = []
            return
        if normalized.startswith("UPDATE jobs SET status='COMPLETED'"):
            self.rowcount = 1
            self._result = []
            return
        if normalized.startswith("UPDATE enterprise_refresh_schedules"):
            self._result = []
            return
        if normalized.startswith("SELECT payload,readers FROM enterprise_documents"):
            tenant_id, project_id, principal_id = params[0], params[1], params[2]
            disallowed: set[str] = set()
            if "AND NOT (source_id=ANY(%s))" in normalized:
                disallowed = set(params[4])
            matched = []
            for row in self.rows:
                if (
                    row["tenant_id"] == tenant_id
                    and row["project_id"] == project_id
                    and principal_id in row["readers"]
                    and row["source_id"] not in disallowed
                ):
                    matched.append({"payload": row["payload"], "readers": row["readers"]})
            self._result = matched
            return
        self._result = []

    def executemany(self, _sql: str, rows: list[tuple[Any, ...]]) -> None:
        for tenant_id, project_id, source_id, doc_id, payload, readers, search_text, expires_at in rows:
            self.rows.append(
                {
                    "tenant_id": tenant_id,
                    "project_id": project_id,
                    "source_id": source_id,
                    "document_id": doc_id,
                    "payload": payload.adapted,
                    "readers": list(readers),
                    "search_text": search_text,
                    "expires_at": expires_at,
                }
            )

    def fetchone(self) -> dict[str, Any] | None:
        return self._result[0] if self._result else None

    def fetchall(self) -> list[dict[str, Any]]:
        return list(self._result)


@pytest.mark.parametrize("mode", MODES)
def test_be07_credential_generation_fences_stale_commits_and_enforces_current_acl(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_connector_credentials.MODE_ENV, mode)
    monkeypatch.setenv(
        rust_connector_credentials.BINARY_ENV,
        str(_bin("dataviz-service-connector-credentials")),
    )
    records = _MemoryRecords()
    service = ConnectorCredentialService(records, make_cipher())
    saved_v1 = service.save(
        "tenant-a",
        "alice",
        "project-a",
        "jira-a",
        ConnectorCredentialSecret.model_validate(
            secret_payload(allowed_principals=["alice", "bob"])
        ),
    )
    assert saved_v1["binding_generation"] == 1
    connector = service.resolve("tenant-a", "project-a", "jira-a")
    assert connector.binding_generation == 1

    cursor = _FakeDocumentCursor()
    fake_store = Mock()
    fake_store.transaction = lambda _tenant_id: nullcontext(cursor)
    repo = PostgresDocumentRepository(fake_store, credentials=service)

    now = datetime.now(UTC)
    doc_both = EnterpriseDocument(
        id="OPS-1",
        source_id="jira-a",
        title="CPU spike",
        text="High load",
        source_url="https://source.example/OPS-1",
        observed_at=now,
        readers=("alice", "bob"),
    )
    repo.replace_source(
        "tenant-a",
        "project-a",
        "jira-a",
        [doc_both],
        expected_binding_generation=1,
    )
    assert len(repo.search("tenant-a", "project-a", "bob", (), 10, now)[0]) == 1

    saved_v2 = service.save(
        "tenant-a",
        "alice",
        "project-a",
        "jira-a",
        ConnectorCredentialSecret.model_validate(secret_payload(allowed_principals=["alice"])),
    )
    assert saved_v2["binding_generation"] == 2

    assert repo.search("tenant-a", "project-a", "bob", (), 10, now) == ([], False)
    assert repo.get_document("tenant-a", "project-a", "bob", "jira-a", "OPS-1") is None
    assert repo.get_document("tenant-a", "project-a", "alice", "jira-a", "OPS-1") is not None

    with pytest.raises(SanitizedServiceError) as stale_err:
        repo.replace_source(
            "tenant-a",
            "project-a",
            "jira-a",
            [doc_both],
            expected_binding_generation=1,
        )
    assert stale_err.value.error_code == CONNECTOR_BINDING_STALE
    assert stale_err.value.status_code == 409

    with pytest.raises(SanitizedServiceError) as acl_err:
        repo.replace_source(
            "tenant-a",
            "project-a",
            "jira-a",
            [doc_both],
            expected_binding_generation=2,
        )
    assert acl_err.value.error_code == CONNECTOR_BINDING_STALE

    job = Job(
        id="job-1",
        tenant_id="tenant-a",
        project_id="project-a",
        version_id="version-a",
        job_type="ENTERPRISE_REFRESH",
        idempotency_key="idem-1",
        status=JobStatus.RUNNING,
    )
    with pytest.raises(SanitizedServiceError) as job_stale_err:
        repo.complete_refresh_job(
            job,
            "lease-1",
            source_id="jira-a",
            documents=[doc_both.model_copy(update={"readers": ("alice",)})],
            result={"documents": 1},
            schedule_id="sched-1",
            generation="gen-1",
            binding_generation=1,
        )
    assert job_stale_err.value.error_code == CONNECTOR_BINDING_STALE

    assert repo.complete_refresh_job(
        job,
        "lease-1",
        source_id="jira-a",
        documents=[doc_both.model_copy(update={"readers": ("alice",)})],
        result={"documents": 1},
        schedule_id="sched-1",
        generation="gen-1",
        binding_generation=2,
    )

    assert service.delete("tenant-a", "project-a", "jira-a") is True
    assert service.binding_generation("tenant-a", "project-a", "jira-a") == 3
    assert repo.search("tenant-a", "project-a", "alice", (), 10, now) == ([], False)
    with pytest.raises(SanitizedServiceError) as deleted_err:
        repo.replace_source(
            "tenant-a",
            "project-a",
            "jira-a",
            [doc_both.model_copy(update={"readers": ("alice",)})],
            expected_binding_generation=3,
        )
    assert deleted_err.value.error_code == CONNECTOR_BINDING_STALE


@pytest.mark.parametrize("mode", MODES)
def test_be10_query_planner_requires_explicit_select_when_field_policy_configured(
    monkeypatch: pytest.MonkeyPatch, mode: str
) -> None:
    monkeypatch.setenv(rust_query_planner.MODE_ENV, mode)
    monkeypatch.setenv(
        rust_query_planner.BINARY_ENV,
        str(_bin("dataviz-service-query-planner")),
    )
    for policy in (
        QueryPolicy(allowed_fields=frozenset({"sales"})),
        QueryPolicy(denied_fields=frozenset({"secret"})),
    ):
        planner = QueryPlanner(policy)
        with pytest.raises(PolicyViolationError, match="explicit select list"):
            planner.plan(QuerySpec(from_datasource="orders", select=()))
        planned = planner.plan(
            QuerySpec(
                from_datasource="orders",
                select=(SelectItem(expression=_field_ref("sales"), alias="sales"),),
            )
        )
        assert len(planned.query.select) == 1

    open_planner = QueryPlanner(QueryPolicy())
    assert open_planner.plan(QuerySpec(from_datasource="orders", select=())).query.select == ()


def _lod_model() -> SemanticModel:
    part_sum = Expression(
        kind="lod",
        name="fixed",
        children=(
            Expression(kind="agg", name="sum", children=(_field_ref("amount"),)),
            _field_ref("region"),
        ),
    )
    total_sum = Expression(
        kind="lod",
        name="fixed",
        children=(Expression(kind="agg", name="sum", children=(_field_ref("amount"),)),),
    )
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="lod-model",
        entities=(
            Entity(
                name="orders",
                fields=(
                    Field(name="tenant_id", data_type=DataType.STRING),
                    Field(name="region", data_type=DataType.STRING),
                    Field(name="amount", data_type=DataType.INTEGER),
                    Field(name="region_total", data_type=DataType.INTEGER, expression=part_sum),
                    Field(name="grand_total", data_type=DataType.INTEGER, expression=total_sum),
                ),
            ),
        ),
    )


@pytest.mark.parametrize("mode", MODES)
def test_be12_ungrouped_fixed_lod_aggregates_over_rls_filtered_partition(mode: str) -> None:
    dataset = Dataset.from_records(
        "orders",
        [
            {"tenant_id": "t1", "region": "east", "amount": 10},
            {"tenant_id": "t1", "region": "east", "amount": 25},
            {"tenant_id": "t1", "region": "west", "amount": 7},
            {"tenant_id": "t2", "region": "east", "amount": 900},
        ],
    )
    query = QuerySpec(
        from_datasource="orders",
        select=(
            SelectItem(expression=_field_ref("region"), alias="region"),
            SelectItem(expression=_field_ref("amount"), alias="amount"),
            SelectItem(expression=_field_ref("region_total"), alias="region_total"),
            SelectItem(expression=_field_ref("grand_total"), alias="grand_total"),
        ),
        filters=(Predicate(op="eq", expression=_field_ref("tenant_id"), values=["t1"]),),
    )
    rust_cfg = RustQueryConfig(
        mode=mode,
        binary=_bin("dataviz-query-runtime"),
    )
    executor = QueryExecutor(model=_lod_model())
    executor._rust_config = rust_cfg
    result = executor.execute(query, dataset)
    assert result.rows == (
        {"region": "east", "amount": 10, "region_total": 35, "grand_total": 42},
        {"region": "east", "amount": 25, "region_total": 35, "grand_total": 42},
        {"region": "west", "amount": 7, "region_total": 7, "grand_total": 42},
    )


@pytest.mark.parametrize("mode", ("python", "rust"))
def test_be24_fixed_lod_preindexes_and_scales_linearly(mode: str) -> None:
    rows = [{"tenant_id": "t1", "region": f"r{i % 4}", "amount": 1} for i in range(1500)]
    dataset = Dataset.from_records("orders", rows)
    query = QuerySpec(
        from_datasource="orders",
        select=(
            SelectItem(expression=_field_ref("region"), alias="region"),
            SelectItem(expression=_field_ref("region_total"), alias="region_total"),
            SelectItem(expression=_field_ref("grand_total"), alias="grand_total"),
        ),
        limit=4,
    )
    rust_cfg = RustQueryConfig(
        mode=mode,
        binary=_bin("dataviz-query-runtime"),
        max_work_units=60_000,
    )
    executor = QueryExecutor(model=_lod_model())
    executor._rust_config = rust_cfg
    result = executor.execute(query, dataset)
    assert result.rows == (
        {"region": "r0", "region_total": 375, "grand_total": 1500},
        {"region": "r1", "region_total": 375, "grand_total": 1500},
        {"region": "r2", "region_total": 375, "grand_total": 1500},
        {"region": "r3", "region_total": 375, "grand_total": 1500},
    )
