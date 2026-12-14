from __future__ import annotations

import logging
import math
import os
import shutil
import sqlite3
import subprocess
import sys
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest
from pydantic import ValidationError

from apps.dataviz_service import rust_runtime_bridges as bridge
from apps.dataviz_service.connectors.enterprise.sdk import (
    _cursor_repeated,
    _header_positions,
    _http_outcome,
    _retry_delay,
)
from apps.dataviz_service.contracts import (
    AccessDeniedError,
    RequestContext,
    SanitizedServiceError,
    Scope,
    check_authorization,
    sanitized_error_boundary,
)
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.knowledge.read import KnowledgeReadEnvelope
from apps.dataviz_service.legacy_jobs import (
    JobStatus,
    JobStore,
    _lease_deadline,
    _transition,
)
from apps.dataviz_service.runtime.connectors.target_sources import (
    TARGET_SOURCE_CONTRACTS,
    _planned_source,
    to_registry_dict,
)
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.materializer import materialize_runtime_results
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.credentials import (
    CredentialResolverError,
    EphemeralCredentials,
    StaticCredentialResolver,
)
from core.compilers.render_plan import (
    SCHEMA_VERSION as RENDER_PLAN_SCHEMA_VERSION,
)
from core.compilers.render_plan import (
    RenderPlan,
    VisualSpec,
)
from core.contracts.connector import AuthKind, CapabilitySupport, QueryKind
from core.contracts.dataset import Dataset
from core.contracts.permissions import Permission
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    RLSIntent,
    SemanticModel,
)
from core.rust_binary import workspace_binary

NOW = datetime(2026, 11, 2, 8, 14, 25, 54321, tzinfo=UTC)


@pytest.fixture(scope="session")
def binary() -> Path:
    configured = os.environ.get(bridge.BINARY_ENV)
    if configured:
        return Path(configured)
    root = Path(__file__).resolve().parents[3]
    default = (
        workspace_binary("dataviz-service-runtime-bridges")
    )
    if default.is_file():
        return default
    cargo = shutil.which("cargo")
    if cargo is None:
        pytest.fail("Cargo or DATAVIZ_SERVICE_RUNTIME_BRIDGES_BIN is required for native verification.")
    subprocess.run(
        [
            cargo,
            "build",
            "--release",
            "--locked",
            "--offline",
            "--manifest-path",
            str(root / "rust" / "service-runtime-bridges" / "Cargo.toml"),
        ],
        check=True,
        cwd=root,
        timeout=120,
    )
    return default


@pytest.fixture(params=["python", "shadow", "rust"])
def mode(request, monkeypatch, binary, caplog):
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    monkeypatch.setenv(bridge.MODE_ENV, request.param)
    caplog.set_level(logging.INFO, logger=bridge.__name__)
    yield request.param
    if request.param == "shadow":
        outcomes = [
            record.message
            for record in caplog.get_records("call")
            if record.name == bridge.__name__
        ]
        assert outcomes and all(message.endswith("status=match") for message in outcomes), outcomes


def test_contracts_error_boundary_and_authorization(mode):
    @sanitized_error_boundary()
    def fail_internal() -> None:
        raise RuntimeError("sensitive internal detail")

    @sanitized_error_boundary()
    def fail_sanitized() -> None:
        raise SanitizedServiceError("public validation message", status_code=422, error_code="BAD_INPUT")

    with pytest.raises(SanitizedServiceError) as internal:
        fail_internal()
    assert internal.value.status_code == 500
    assert internal.value.error_code == "INTERNAL_SERVER_ERROR"
    assert "sensitive" not in internal.value.message

    with pytest.raises(SanitizedServiceError) as public:
        fail_sanitized()
    assert public.value.status_code == 422
    assert public.value.message == "public validation message"

    reader = RequestContext(tenant_id="tenant-a", scopes={Scope.READ})
    admin = RequestContext(tenant_id="tenant-a", scopes={Scope.ADMIN})
    check_authorization(reader, {Scope.READ}, "tenant-a")
    check_authorization(reader, set(), "tenant-a")
    check_authorization(admin, {Scope.WRITE, Scope.RUN}, "tenant-a")
    with pytest.raises(AccessDeniedError):
        check_authorization(reader, {Scope.READ}, "tenant-b")
    with pytest.raises(AccessDeniedError):
        check_authorization(reader, {Scope.WRITE}, "tenant-a")


def test_materializer_visual_selections(mode):
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sales-model",
        entities=[Entity("orders", [Field("region"), Field("revenue")])],
    )
    single_row = Dataset.from_records("orders", [{"region": "North", "revenue": 42}])
    multi_row = Dataset.from_records(
        "orders",
        [{"region": "North", "revenue": 42}, {"region": "South", "revenue": 58}],
    )
    query = QuerySpec(
        "orders",
        select=[
            SelectItem(Expression(kind="field_ref", name="region"), "region"),
            SelectItem(Expression(kind="field_ref", name="revenue"), "revenue"),
        ],
    )
    plan = RenderPlan(
        schema_version=RENDER_PLAN_SCHEMA_VERSION,
        visuals=[
            VisualSpec(
                name="kpi_total",
                kind="kpi",
                data_roles={"value": "field:revenue", "target": "parameter:goal"},
                query=query,
            ),
            VisualSpec(
                name="bar_regions",
                kind="bar",
                data_roles={"category": "field:region", "value": "field:revenue"},
                query=query,
            ),
        ],
    )
    single_out = materialize_runtime_results(
        plan, model, {"orders": single_row}, parameters={"goal": 100}
    )
    assert single_out["visuals"]["kpi_total"] == {"field:revenue": 42, "parameter:goal": 100}
    assert single_out["visuals"]["bar_regions"] == {"field:region": ["North"], "field:revenue": [42]}

    multi_out = materialize_runtime_results(
        plan, model, {"orders": multi_row}, parameters={"goal": 100}
    )
    assert multi_out["visuals"]["kpi_total"]["field:revenue"] == [42, 58]

    for bad_roles, match in [
        ({"value": "invalid_ref"}, "Invalid neutral reference"),
        ({"value": "field:"}, "Invalid neutral reference"),
        ({"value": "parameter:absent"}, "is unavailable"),
        ({"value": "field:missing_col"}, "no executable result"),
    ]:
        bad_plan = RenderPlan(
            schema_version=RENDER_PLAN_SCHEMA_VERSION,
            visuals=[VisualSpec(name="bad", kind="card", data_roles=bad_roles, query=query)],
        )
        with pytest.raises(RuntimeMaterializationError, match=match):
            materialize_runtime_results(bad_plan, model, {"orders": single_row}, parameters={"goal": 100})


def test_rls_physical_identity(mode):
    policy = RLSIntent(
        "owner_policy",
        "orders",
        Expression(
            kind="binary",
            op="eq",
            children=[
                Expression(kind="field_ref", entity="", name="owner"),
                Expression(kind="principal"),
            ],
        ),
    )
    other_entity_policy = RLSIntent(
        "other_ref",
        "orders",
        Expression(
            kind="binary",
            op="eq",
            children=[
                Expression(kind="field_ref", entity="customers", name="owner"),
                Expression(kind="principal"),
            ],
        ),
    )
    valid_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="valid",
        entities=[
            Entity("orders", [Field("owner", source_column="owner"), Field("amount")]),
            Entity("customers", [Field("owner", source_column="raw_customer_owner")]),
        ],
        rls_intents=[policy, other_entity_policy],
    )
    require_physical_rls_identity(valid_model, "orders")

    mapped_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="mapped",
        entities=[Entity("orders", [Field("owner", source_column="raw_owner")])],
        rls_intents=[policy],
    )
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        require_physical_rls_identity(mapped_model, "orders")

    calculated_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="calculated",
        entities=[
            Entity(
                "orders",
                [Field("owner", expression=Expression(kind="field_ref", name="raw_owner"))],
            )
        ],
        rls_intents=[policy],
    )
    with pytest.raises(SemanticRLSUnavailableError, match="physical mapping"):
        require_physical_rls_identity(calculated_model, "orders")


def test_target_sources_planned_and_registry(mode):
    planned = _planned_source(
        "custom_sql",
        auth=(AuthKind.PASSWORD_REF, AuthKind.TOKEN_REF),
        query_kind=QueryKind.SQL,
        description="Planned SQL connector",
    )
    assert planned.connector_id == "custom_sql"
    assert planned.implementation is CapabilitySupport.UNSUPPORTED
    assert planned.auth.kinds == (AuthKind.PASSWORD_REF, AuthKind.TOKEN_REF)
    assert planned.query.kind is QueryKind.SQL

    registry = to_registry_dict()
    keys = list(registry["sources"].keys())
    assert keys == sorted(TARGET_SOURCE_CONTRACTS.keys())
    assert registry["sources"]["snowflake"] == TARGET_SOURCE_CONTRACTS["snowflake"].to_dict()


def test_legacy_jobs_transitions_and_leases(mode, tmp_path):
    assert _transition("claim") == (JobStatus.QUEUED, JobStatus.RUNNING)
    assert _transition("heartbeat") == (JobStatus.RUNNING, JobStatus.RUNNING)
    assert _transition("recover") == (JobStatus.RUNNING, JobStatus.QUEUED)
    assert _transition("succeeded") == (JobStatus.RUNNING, JobStatus.SUCCEEDED)
    assert _transition("failed") == (JobStatus.RUNNING, JobStatus.FAILED)
    with pytest.raises(KeyError):
        _transition("pause")
    assert _lease_deadline(NOW, 90) == (NOW + timedelta(seconds=90)).isoformat()

    source = tmp_path / "sample.twb"
    source.write_text("<workbook/>", encoding="utf-8")
    store = JobStore(tmp_path / "jobs.sqlite")
    store.initialize()
    queued = store.enqueue(source, tmp_path / "out")
    assert queued.status is JobStatus.QUEUED
    claimed = store.claim_next(lease_seconds=30)
    assert claimed is not None and claimed.status is JobStatus.RUNNING and claimed.lease_id
    beaten = store.heartbeat(claimed.id, claimed.lease_id, lease_seconds=60)
    assert beaten.status is JobStatus.RUNNING
    assert store.recover_expired(now=(datetime.now(UTC) + timedelta(hours=1)).isoformat()) == 1
    reclaimed = store.claim_next(lease_seconds=30)
    assert reclaimed is not None and reclaimed.lease_id
    done = store.succeed(reclaimed.id, reclaimed.lease_id)
    assert done.status is JobStatus.SUCCEEDED


def test_knowledge_documents_and_read_envelope(mode):
    connection = sqlite3.connect(":memory:")
    try:
        repository = SQLiteDocumentRepository(connection)
        auth = AuthorizationService(InMemoryAuthorizationRepository())
        for user in ("alice", "bob"):
            for permission in (Permission.READ, Permission.MANAGE_CONNECTIONS):
                auth.grant_permission(
                    PermissionAssignment(
                        tenant_id="tenant-a",
                        principal_id=user,
                        permission=permission,
                        scope=ResourceScope.PROJECT,
                        resource_id="project-a",
                    )
                )
        service = EnterpriseKnowledgeService(
            authorization=auth, repository=repository, clock=lambda: NOW
        )
        alice = Principal(
            id="alice",
            tenant_id="tenant-a",
            issuer="https://example.test",
            audiences=frozenset({"dataviz"}),
            scopes=frozenset({Scope.READ, Scope.WRITE}),
            expires_at=NOW + timedelta(hours=1),
        )
        resource = ResourceRef(
            tenant_id="tenant-a", organization_id="tenant-a", project_id="project-a"
        )
        docs = [
            EnterpriseDocument(
                id="DOC-2",
                source_id="notion",
                title="Q4 Sales",
                text="Sales margin improved",
                source_url="https://example.test/doc/2",
                observed_at=NOW,
                readers=("alice",),
            ),
            EnterpriseDocument(
                id="DOC-1",
                source_id="notion",
                title="Q4 Sales",
                text="Sales margin forecast",
                source_url="https://example.test/doc/1",
                observed_at=NOW,
                readers=("alice",),
            ),
            EnterpriseDocument(
                id="DOC-3",
                source_id="notion",
                title="Q4 Sales",
                text="Sales margin restricted",
                source_url="https://example.test/doc/3",
                observed_at=NOW,
                readers=("bob",),
            ),
        ]
        service.synchronize(alice, resource, source_id="notion", documents=docs, complete=True)
        result = service.search(alice, resource, query=" \x1cSales\u2003SALES margin ", limit=1)
        assert [item.id for item in result.items] == ["DOC-1"]
        assert result.truncated is True

        with pytest.raises(ValueError, match="1 a 500"):
            service.search(alice, resource, query=" \x1c\u2003 ")
        with pytest.raises(ValueError, match="1 a 500"):
            service.search(alice, resource, query="a" * 501)
        no_scope = alice.model_copy(update={"scopes": frozenset()})
        with pytest.raises(AccessDeniedError, match="Scope"):
            service.search(no_scope, resource, query="sales")
    finally:
        connection.close()

    envelope = KnowledgeReadEnvelope(as_of=NOW, tenant_id="\x1c tenant-a \u2003")
    assert envelope.tenant_id == "tenant-a"
    with pytest.raises(ValidationError, match="timezone-aware"):
        KnowledgeReadEnvelope(as_of=datetime(2026, 11, 2, 8, 0), tenant_id="tenant-a")
    with pytest.raises(ValidationError, match="tenant_id must not be empty"):
        KnowledgeReadEnvelope(as_of=NOW, tenant_id=" \x1c\u2003 ")


def test_enterprise_sdk_headers_retry_outcome_and_cursors(mode):
    assert _header_positions(["Host", "X-Test", "HOST", "Accept"], "host") == [0, 2]
    assert _header_positions(["Accept"], "retry-after") == []

    assert _retry_delay({"Retry-After": "2.5"}, 1, lambda: NOW) == 2.5
    zero = _retry_delay({"Retry-After": "-0.0"}, 1, lambda: NOW)
    assert zero == 0.0 and math.copysign(1.0, zero) == 1.0
    assert _retry_delay({"Retry-After": "-5"}, 1, lambda: NOW) == 0.0
    assert _retry_delay({"Retry-After": "not-a-date"}, 3, lambda: NOW) == 8.0
    assert _retry_delay({}, 2, lambda: NOW) == 1.0
    assert _retry_delay({"Retry-After": "inf"}, 1, lambda: NOW) == math.inf
    assert _retry_delay({"Retry-After": "nan"}, 1, lambda: NOW) == 0.0
    with pytest.raises(OverflowError):
        _retry_delay({"Retry-After": "invalid"}, 1024, lambda: NOW)

    assert _http_outcome(429, 0, 2) == "retry"
    assert _http_outcome(503, 1, 2) == "retry"
    assert _http_outcome(429, 2, 2) == "rate_limited"
    assert _http_outcome(401, 0, 3) == "authentication"
    assert _http_outcome(403, 0, 3) == "authorization"
    assert _http_outcome(404, 0, 3) == "not_found"
    assert _http_outcome(500, 0, 3) == "source_error"
    assert _http_outcome(502, 300, 301) == "retry"

    seen = {"page-1", "雪-\ud800"}
    assert _cursor_repeated("page-1", seen) is True
    assert _cursor_repeated("雪-\ud800", seen) is True
    assert _cursor_repeated("page-2", seen) is False


def test_storage_credentials_redaction_ttl_and_expiry(mode):
    creds = EphemeralCredentials(
        access_key_id="ASIA-PUBLIC",
        secret_access_key="SUPER-SECRET-KEY",
        session_token="SECRET-SESSION-TOKEN",
        expires_at=NOW + timedelta(minutes=10),
    )
    rendered = repr(creds)
    assert rendered == str(creds)
    assert "ASIA-PUBLIC" in rendered
    assert "SUPER-SECRET-KEY" not in rendered
    assert "SECRET-SESSION-TOKEN" not in rendered
    assert "**redacted**" in rendered

    resolver = StaticCredentialResolver(creds, max_ttl_seconds=300, clock=lambda: NOW)
    short = resolver.resolve(tenant_id="tenant-a", scope=ResourceScope.PROJECT, ttl_seconds=60)
    assert short.expires_at == NOW + timedelta(seconds=60)
    clamped = resolver.resolve(tenant_id="tenant-a", scope=ResourceScope.PROJECT, ttl_seconds=900)
    assert clamped.expires_at == NOW + timedelta(seconds=300)

    near_expiry = creds.model_copy(update={"expires_at": NOW + timedelta(seconds=120)})
    near_resolver = StaticCredentialResolver(near_expiry, max_ttl_seconds=300, clock=lambda: NOW)
    capped = near_resolver.resolve(tenant_id="tenant-a", scope=ResourceScope.PROJECT, ttl_seconds=200)
    assert capped.expires_at == NOW + timedelta(seconds=120)

    expired_creds = creds.model_copy(update={"expires_at": NOW})
    expired_resolver = StaticCredentialResolver(expired_creds, max_ttl_seconds=300, clock=lambda: NOW)
    with pytest.raises(CredentialResolverError, match="expired"):
        expired_resolver.resolve(tenant_id="tenant-a", scope=ResourceScope.PROJECT, ttl_seconds=60)
    with pytest.raises(CredentialResolverError, match="tenant_id"):
        resolver.resolve(tenant_id=" \u2003 ", scope=ResourceScope.PROJECT, ttl_seconds=60)


def test_modes_fail_closed_and_shadow_preserves_python(monkeypatch, caplog):
    monkeypatch.setenv(bridge.BINARY_ENV, "relative-binary")
    caplog.set_level(logging.INFO, logger=bridge.__name__)

    monkeypatch.setenv(bridge.MODE_ENV, "python")
    assert _http_outcome(404, 0, 1) == "not_found"

    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    assert _http_outcome(404, 0, 1) == "not_found"
    assert "status=rejected" in caplog.text

    monkeypatch.setattr(bridge, "execute", lambda op, fields: "source_error")
    assert _http_outcome(404, 0, 1) == "not_found"
    assert "status=mismatch" in caplog.text

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    assert _http_outcome(404, 0, 1) == "source_error"

    monkeypatch.setattr(bridge, "execute", lambda op, fields: 404)
    with pytest.raises(bridge.RustServiceRuntimeError, match="shape"):
        _http_outcome(404, 0, 1)

    monkeypatch.setattr(bridge, "execute", lambda op, fields: [999])
    with pytest.raises(bridge.RustServiceRuntimeError, match="shape"):
        _header_positions(["Host"], "host")

    monkeypatch.setattr(bridge, "execute", lambda op, fields: "tampered {secret_access_key}")
    creds = EphemeralCredentials(
        access_key_id="ASIA",
        secret_access_key="TOPSECRET",
        expires_at=NOW + timedelta(minutes=5),
    )
    assert "TOPSECRET" not in repr(creds)

    monkeypatch.setenv(bridge.MODE_ENV, "invalid")
    with pytest.raises(bridge.RustServiceRuntimeError, match="mode"):
        _http_outcome(404, 0, 1)


def test_binary_path_hardening(monkeypatch, tmp_path):
    for bad in ["", "relative.exe", str(tmp_path / "missing.exe")]:
        monkeypatch.setenv(bridge.BINARY_ENV, bad)
        with pytest.raises(bridge.RustServiceRuntimeError):
            bridge.configured_binary()

    monkeypatch.setattr(bridge.os, "environ", {bridge.BINARY_ENV: str(tmp_path / "bad\x00.exe")})
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge.configured_binary()
    monkeypatch.undo()

    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path / ".." / "escape.exe"))
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge.configured_binary()

    monkeypatch.setenv(bridge.BINARY_ENV, str(tmp_path))
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge.configured_binary()

    plain = tmp_path / "worker.txt"
    plain.write_text("x", encoding="utf-8")
    monkeypatch.setenv(bridge.BINARY_ENV, str(plain))
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge.configured_binary()


@pytest.mark.parametrize(
    "response",
    [
        b'{"protocol":"different","status":"ok","result":1}',
        b'{"protocol":"dataviz.service_runtime_bridges.v1","status":"ok","result":1,"result":2}',
        b'{"protocol":"dataviz.service_runtime_bridges.v1","status":"ok","result":NaN}',
        b'{"protocol":"dataviz.service_runtime_bridges.v1","status":"ok","result":1e3000}',
        b"[" * 65 + b"]" * 65,
        b'{"protocol":',
        b"\xff",
    ],
)
def test_response_validation(response):
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge.parse_response(response)


def test_native_protocol_budgets_and_rejections(monkeypatch, binary):
    monkeypatch.setenv(bridge.BINARY_ENV, str(binary))
    with pytest.raises(bridge.RustServiceRuntimeError, match="unknown_operation"):
        bridge.execute("unknown_operation", {})
    with pytest.raises(bridge.RustServiceRuntimeError, match="invalid_argument"):
        bridge.execute("read_timestamp", {"aware": "yes"})
    with pytest.raises(bridge.RustServiceRuntimeError, match="not encodable"):
        bridge.encode_request("retry_delay", {"attempt": 1, "seconds": float("nan")})

    raw_dup = bridge._invoke(
        b'{"protocol":"dataviz.service_runtime_bridges.v1","op":"source_registry","args":{"schema_version":"1.2.0","sources":{"a":{"k":1,"k":2}}}}',
        time.monotonic() + 10.0,
    )
    assert bridge.parse_response(raw_dup) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "invalid_request",
    }

    raw_proto = bridge._invoke(
        b'{"protocol":"wrong","op":"nope","args":{}}',
        time.monotonic() + 10.0,
    )
    assert bridge.parse_response(raw_proto) == {
        "protocol": bridge.PROTOCOL,
        "status": "rejected",
        "reason": "protocol",
    }

    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 128)
    with pytest.raises(bridge.RustServiceRuntimeError, match="request budget"):
        bridge.execute("read_tenant", {"tenant": "x" * 129})


@pytest.mark.parametrize(
    "program",
    [
        b"import sys\nsys.stdout.write('x' * 100000)\n",
        b"import sys\nsys.stderr.write('x' * 100000)\n",
        b"import time\ntime.sleep(15)\n",
        b"raise SystemExit(23)\n",
    ],
)
def test_child_process_limits_and_exit(monkeypatch, program):
    monkeypatch.setattr(bridge, "configured_binary", lambda: Path(sys.executable))
    monkeypatch.setattr(bridge, "MAX_RESPONSE_BYTES", 1024)
    monkeypatch.setattr(bridge, "MAX_STDERR_BYTES", 1024)
    started = time.monotonic()
    with pytest.raises(bridge.RustServiceRuntimeError):
        bridge._invoke(program, started + 1.0)
    assert time.monotonic() - started < 10.0
