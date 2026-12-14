from __future__ import annotations

import asyncio
import json
import os
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from contextlib import asynccontextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast

import httpx2
import jwt
import pytest
import uvicorn
from cryptography.hazmat.primitives.asymmetric import rsa
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client
from mcp.shared.exceptions import MCPError
from mcp.types import METHOD_NOT_FOUND, TextContent

from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, Project, ResourceNotFoundError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.mcp.rust_engine import (
    RustMCPError,
    RustMCPHttpConfig,
    build_http_subprocess_env,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import JWTVerifier
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_rust_mcp_service import (
    AUTHORING_ENDPOINTS,
    AUTHORING_TOOLS,
    _authoring_tool_calls,
    _recording,
    _run_mcp_module,
)
from core.contracts.analysis import StoredAnalysis
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    RLSIntent,
    SemanticModel,
)
from core.rust_binary import workspace_binary


class _MemoryAnalysisRepo:
    def __init__(self) -> None:
        self._records: dict[tuple[str, str, str], StoredAnalysis] = {}

    def save(self, principal: Any, record: StoredAnalysis) -> None:
        key = (principal.tenant_id, record.snapshot.project_id, record.snapshot.snapshot_id)
        self._records[key] = record

    def get(self, principal: Any, project_id: str, snapshot_id: str) -> StoredAnalysis:
        key = (principal.tenant_id, project_id, snapshot_id)
        record = self._records.get(key)
        if record is None:
            raise ResourceNotFoundError("analysis", snapshot_id)
        return record


class _MultiTenantStore(InMemoryAuthorizationRepository):
    def __init__(self) -> None:
        super().__init__()
        self.requests = 0
        owner = Expression(
            kind="field_ref",
            entity="telemetry_events",
            name="owner",
            data_type=DataType.STRING,
        )
        identity = Expression(kind="principal", name="id", data_type=DataType.STRING)
        rls_expr = Expression(
            kind="binary",
            op="eq",
            children=(owner, identity),
            data_type=DataType.BOOLEAN,
        )
        latency_field = Expression(
            kind="field_ref",
            entity="telemetry_events",
            name="latency_ms",
            data_type=DataType.INTEGER,
        )
        self.model = SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION,
            name="Telemetry Observability",
            entities=[
                Entity(
                    name="telemetry_events",
                    description="Edge telemetry spans",
                    fields=[
                        Field("owner", DataType.STRING, description="Span owner"),
                        Field("service_tier", DataType.STRING, description="Edge routing tier"),
                        Field("latency_ms", DataType.INTEGER, description="Observed latency in ms"),
                    ],
                )
            ],
            metrics=[
                Metric(
                    name="avg_latency",
                    data_type=DataType.DECIMAL,
                    entity="telemetry_events",
                    description="Mean telemetry latency",
                    expression=Expression(
                        kind="agg",
                        name="avg",
                        children=(latency_field,),
                        data_type=DataType.DECIMAL,
                    ),
                )
            ],
            rls_intents=[RLSIntent(name="owner_only", entity="telemetry_events", expression=rls_expr)],
        )
        self.presentation = PresentationIR(
            doc_id="doc-telemetry",
            pages=(PagePresentation(page_id="page-1", name="Telemetry Overview"),),
        )
        self.interaction = InteractionIR(
            doc_id="doc-telemetry",
            pages=(PageInteractionSpec(page_id="page-1"),),
        )
        checksum = publication_version_checksum(
            self.model.to_dict(),
            self.presentation.to_dict(),
            self.interaction.to_dict(),
        )
        self.projects = {
            ("tenant-alpha", "proj-alpha"): "ver-alpha-1",
            ("tenant-beta", "proj-beta"): "ver-beta-1",
        }
        self.versions_by_project: dict[tuple[str, str], dict[str, Any]] = {}
        for (tenant_id, project_id), ver_id in self.projects.items():
            self.versions_by_project[(tenant_id, project_id)] = {
                "id": ver_id,
                "version_number": 1,
                "checksum": checksum,
                "parent_version_id": None,
                "created_by": "ci-seed",
                "message": "head",
                "created_at": "2026-11-12T00:00:00Z",
                "semantic": self.model.to_dict(),
                "presentation": self.presentation.to_dict(),
                "interaction": self.interaction.to_dict(),
            }
        self.datasets = {
            "tenant-alpha": Dataset.from_records(
                "telemetry_events",
                [
                    {"owner": "alpha-reader-1", "service_tier": "small", "latency_ms": 14},
                    {"owner": "alpha-reader-1", "service_tier": "small", "latency_ms": 26},
                    {
                        "owner": "alpha-reader-1",
                        "service_tier": "big",
                        "latency_ms": 9223372036854775807,
                    },
                    {
                        "owner": "alpha-reader-1",
                        "service_tier": "big",
                        "latency_ms": 9223372036854775807,
                    },
                    {"owner": "alpha-reader-1", "service_tier": "big", "latency_ms": 3},
                    {"owner": "alpha-reader-2", "service_tier": "small", "latency_ms": 9000},
                    {"owner": "alpha-author-1", "service_tier": "small", "latency_ms": 5},
                ],
            ),
            "tenant-beta": Dataset.from_records(
                "telemetry_events",
                [
                    {"owner": "beta-reader", "service_tier": "small", "latency_ms": 77},
                ],
            ),
        }
        self.proposals: list[Any] = []

    def ready(self) -> bool:
        return True

    def consume_api_request(self, tenant_id: str) -> None:
        self.requests += 1

    def save_agent_proposal(self, proposal: Any) -> Any:
        self.proposals.append(proposal)
        return proposal

    def get_project(self, tenant_id: str, project_id: str) -> Project:
        if (tenant_id, project_id) not in self.projects:
            raise ResourceNotFoundError("Project", project_id)
        return Project(
            id=project_id,
            tenant_id=tenant_id,
            name=f"Project {project_id}",
            created_at=datetime.now(UTC),
        )

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        self.get_project(tenant_id, project_id)
        ver = self.versions_by_project[(tenant_id, project_id)]
        return {
            "published_version": None,
            "head": ver,
            "history": [
                {
                    k: v
                    for k, v in ver.items()
                    if k
                    in {
                        "id",
                        "version_number",
                        "checksum",
                        "parent_version_id",
                        "created_by",
                        "message",
                        "created_at",
                    }
                }
            ],
        }

    def get_version(self, tenant_id: str, version_id: str) -> Any:
        for (t_id, p_id), ver in self.versions_by_project.items():
            if t_id == tenant_id and ver["id"] == version_id:
                return SimpleNamespace(
                    id=ver["id"],
                    project_id=p_id,
                    version_number=ver["version_number"],
                    checksum=ver["checksum"],
                    is_active=True,
                )
        raise ResourceNotFoundError("Version", version_id)

    def execute_query(
        self, tenant_id: str, version_id: str, query: Any, *, principal: Any
    ) -> Dataset:
        if tenant_id != principal.tenant_id or tenant_id not in self.datasets:
            raise AccessDeniedError()
        return QueryExecutor(self.model, principal=principal).execute(query, self.datasets[tenant_id])


def _rust_binary_path(repo: Path) -> Path:
    binary = workspace_binary("dataviz-mcp")
    if not binary.is_file():
        completed = subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "--offline",
                "--manifest-path",
                str(repo / "rust" / "dataviz-mcp" / "Cargo.toml"),
            ],
            cwd=repo,
            capture_output=True,
            text=True,
            check=False,
        )
        assert completed.returncode == 0, completed.stderr
    assert binary.is_file()
    return binary


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _wait_tcp(host: str, port: int, proc: subprocess.Popen[str]) -> None:
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise AssertionError(f"Rust HTTP MCP exited prematurely: {proc.stderr.read() if proc.stderr else ''}")
        try:
            with socket.create_connection((host, port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)
    raise AssertionError("Timed out waiting for Rust HTTP MCP listener")


def test_rust_http_config_validation_and_env_isolation(tmp_path: Path) -> None:
    suffix = ".exe" if os.name == "nt" else ""
    fake_bin = tmp_path / f"dataviz-mcp{suffix}"
    fake_bin.write_text("stub", encoding="utf-8")

    with pytest.raises(RustMCPError):
        RustMCPHttpConfig.from_environment(
            {
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_ALLOWED_HOSTS": "127.0.0.1",
                "DATAVIZ_MCP_OIDC_TOKEN": "must-be-rejected",
            }
        )

    with pytest.raises(RustMCPError):
        RustMCPHttpConfig.from_environment(
            {
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_ALLOWED_HOSTS": "*",
            }
        )

    with pytest.raises(RustMCPError):
        RustMCPHttpConfig.from_environment(
            {
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_ALLOWED_HOSTS": "127.0.0.1",
                "DATAVIZ_MCP_ALLOWED_ORIGINS": "https://*",
            }
        )

    with pytest.raises(RustMCPError):
        RustMCPHttpConfig.from_environment(
            {
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_ALLOWED_HOSTS": "127.0.0.1",
                "DATAVIZ_MCP_HTTP_BIND": "0.0.0.0:8787",
            }
        )

    cfg = RustMCPHttpConfig.from_environment(
        {
            "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
            "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
            "DATAVIZ_MCP_ALLOWED_HOSTS": "127.0.0.1,localhost:8787",
            "DATAVIZ_MCP_ALLOWED_ORIGINS": "http://127.0.0.1:3000",
            "DATAVIZ_MCP_HTTP_BIND": "127.0.0.1:8787",
        }
    )
    child_env = build_http_subprocess_env(
        cfg,
        base_environ={
            "TEMP": str(tmp_path),
            "DATAVIZ_MCP_OIDC_TOKEN": "should-never-forward",
            "DATAVIZ_MCP_OIDC_TOKEN_FILE": str(fake_bin),
            "DATAVIZ_DATABASE_URL": "postgresql://must-not-forward",
            "DATAVIZ_JWKS_JSON": '{"k":[]}',
        },
    )
    assert "DATAVIZ_MCP_OIDC_TOKEN" not in child_env
    assert "DATAVIZ_MCP_OIDC_TOKEN_FILE" not in child_env
    assert "DATAVIZ_DATABASE_URL" not in child_env
    assert "DATAVIZ_JWKS_JSON" not in child_env
    assert child_env["DATAVIZ_MCP_ALLOWED_HOSTS"] == "127.0.0.1,localhost:8787"


def test_python_module_http_requires_rust_engine(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.delenv("DATAVIZ_MCP_ENGINE", raising=False)
    outcome = _run_mcp_module(monkeypatch, "--http")
    assert isinstance(outcome, SystemExit) and outcome.code == 2
    assert capsys.readouterr().out == ""

    monkeypatch.setenv("DATAVIZ_MCP_ENGINE", "rust")
    monkeypatch.setenv("DATAVIZ_MCP_RUST_BINARY", str(tmp_path / "missing.exe"))
    monkeypatch.setenv("DATAVIZ_MCP_SERVICE_URL", "http://127.0.0.1:9999")
    monkeypatch.setenv("DATAVIZ_MCP_ALLOWED_HOSTS", "127.0.0.1")
    assert isinstance(_run_mcp_module(monkeypatch, "--http"), RustMCPError)
    assert capsys.readouterr().out == ""


def test_rust_mcp_http_end_to_end_multi_tenant_rls_precision_and_security(tmp_path: Path) -> None:
    repo = Path(__file__).resolve().parents[3]
    binary = _rust_binary_path(repo)

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    wrong_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key()))
    jwk["kid"] = "rust-http-e2e"
    verifier = JWTVerifier(
        jwks_by_issuer={"https://issuer.test": {"keys": [jwk]}},
        trusted_audiences={"dataviz"},
    )

    store = _MultiTenantStore()
    auth = AuthorizationService(store)
    for principal_id, tenant_id, project_id in (
        ("alpha-reader-1", "tenant-alpha", "proj-alpha"),
        ("alpha-reader-2", "tenant-alpha", "proj-alpha"),
        ("beta-reader", "tenant-beta", "proj-beta"),
    ):
        auth.grant(
            RoleAssignment(
                principal_id=principal_id,
                tenant_id=tenant_id,
                role=Role.VIEWER,
                scope=ResourceScope.PROJECT,
                resource_id=project_id,
            )
        )
    auth.grant(
        RoleAssignment(
            principal_id="alpha-author-1",
            tenant_id="tenant-alpha",
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="proj-alpha",
        )
    )

    analysis_repo = _MemoryAnalysisRepo()
    analysis_service = AnalysisService(authorization=auth, store=store, repository=analysis_repo)

    conn = sqlite3.connect(tmp_path / "knowledge.sqlite", check_same_thread=False)
    doc_repo = SQLiteDocumentRepository(conn)
    now = datetime.now(UTC)
    doc_repo.replace_source(
        "tenant-alpha",
        "proj-alpha",
        "runbook",
        [
            EnterpriseDocument(
                id="SLO-A1",
                source_id="runbook",
                title="Edge telemetry SLO",
                text="Alpha edge latency telemetry threshold.",
                source_url="https://runbook.test/SLO-A1",
                observed_at=now,
                readers=("alpha-reader-1",),
            )
        ],
    )
    doc_repo.replace_source(
        "tenant-beta",
        "proj-beta",
        "runbook",
        [
            EnterpriseDocument(
                id="SLO-B1",
                source_id="runbook",
                title="Beta runbook",
                text="Beta edge latency telemetry threshold.",
                source_url="https://runbook.test/SLO-B1",
                observed_at=now,
                readers=("beta-reader",),
            )
        ],
    )
    enterprise_knowledge = EnterpriseKnowledgeService(authorization=auth, repository=doc_repo)

    api_port = _free_port()
    mcp_port = _free_port()
    app = create_app(
        store=cast(Any, store),
        verifier=verifier,
        allowed_origins=["http://127.0.0.1"],
        allowed_hosts=["127.0.0.1", f"127.0.0.1:{api_port}", "localhost"],
        analysis=analysis_service,
        enterprise_knowledge=enterprise_knowledge,
    )

    backend_requests: list[tuple[str, str]] = []
    api_server = uvicorn.Server(uvicorn.Config(
        _recording(app, backend_requests), host="127.0.0.1", port=api_port, log_level="warning"
    ))
    api_thread = threading.Thread(target=api_server.run, daemon=True)
    api_thread.start()

    deadline = time.monotonic() + 10.0
    while not api_server.started:
        assert time.monotonic() < deadline, "uvicorn server failed to start"
        time.sleep(0.05)

    def mint(sub: str, tenant: str, *, scope: str = "dataviz:read", exp_delta: timedelta = timedelta(hours=1), sign_key: Any = key) -> str:
        return jwt.encode(
            {
                "iss": "https://issuer.test",
                "aud": "dataviz",
                "sub": sub,
                "tenant_id": tenant,
                "scope": scope,
                "exp": now + exp_delta,
            },
            sign_key,
            algorithm="RS256",
            headers={"kid": "rust-http-e2e"},
        )

    tok_alpha_1 = mint("alpha-reader-1", "tenant-alpha")
    tok_alpha_2 = mint("alpha-reader-2", "tenant-alpha")
    tok_beta = mint("beta-reader", "tenant-beta")
    tok_author = mint("alpha-author-1", "tenant-alpha", scope="dataviz:read dataviz:write")
    tok_expired = mint("alpha-reader-1", "tenant-alpha", exp_delta=timedelta(minutes=-5))
    tok_bad_sig = mint("alpha-reader-1", "tenant-alpha", sign_key=wrong_key)
    tok_no_scope = mint("alpha-reader-1", "tenant-alpha", scope="")

    mcp_env = dict(os.environ)
    for k in (
        "DATAVIZ_MCP_OIDC_TOKEN",
        "DATAVIZ_MCP_OIDC_TOKEN_FILE",
        "DATAVIZ_MCP_ALLOWED_ORIGINS",
    ):
        mcp_env.pop(k, None)
    mcp_env.update(
        {
            "DATAVIZ_MCP_ENGINE": "rust",
            "DATAVIZ_MCP_RUST_BINARY": str(binary),
            "DATAVIZ_MCP_SERVICE_URL": f"http://127.0.0.1:{api_port}",
            "DATAVIZ_MCP_HTTP_BIND": f"127.0.0.1:{mcp_port}",
            "DATAVIZ_MCP_HTTP_PATH": "/mcp",
            "DATAVIZ_MCP_ALLOWED_HOSTS": f"127.0.0.1:{mcp_port},127.0.0.1",
            "DATAVIZ_MCP_MAX_HTTP_BODY_BYTES": "65536",
        }
    )

    stdout_path = tmp_path / "mcp_http.stdout.log"
    stderr_path = tmp_path / "mcp_http.stderr.log"
    stdout_file = stdout_path.open("w+", encoding="utf-8")
    stderr_file = stderr_path.open("w+", encoding="utf-8")

    mcp_proc = subprocess.Popen(
        [sys.executable, "-m", "apps.dataviz_service.mcp", "--http"],
        cwd=repo,
        env=mcp_env,
        stdin=subprocess.DEVNULL,
        stdout=stdout_file,
        stderr=stderr_file,
        text=True,
    )

    mcp_url = f"http://127.0.0.1:{mcp_port}/mcp"

    try:
        _wait_tcp("127.0.0.1", mcp_port, mcp_proc)

        async def exercise() -> None:
            async with httpx2.AsyncClient(base_url=f"http://127.0.0.1:{mcp_port}") as raw_client:
                for auth_headers in ({}, {"Authorization": "Bearer not-a-jwt"}, {"Authorization": f"Bearer {tok_expired}"}, {"Authorization": f"Bearer {tok_bad_sig}"}):
                    resp = await raw_client.post(
                        "/mcp",
                        json={"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
                        headers={
                            "Accept": "application/json, text/event-stream",
                            **auth_headers,
                        },
                    )
                    assert resp.status_code == 401
                    assert resp.json() == {"error": "OIDC_TOKEN_INVALID"}
                    assert resp.headers.get("www-authenticate") == "Bearer"
                    assert resp.headers.get("cache-control") == "private, no-store"
                    assert resp.headers.get("vary") == "Authorization"
                    assert resp.headers.get("x-content-type-options") == "nosniff"
                    assert "mcp-session-id" not in {k.lower() for k in resp.headers}

                denied_scope = await raw_client.post(
                    "/mcp",
                    json={"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}},
                    headers={
                        "Authorization": f"Bearer {tok_no_scope}",
                        "Accept": "application/json, text/event-stream",
                    },
                )
                assert denied_scope.status_code == 403

                bad_origin = await raw_client.post(
                    "/mcp",
                    json={},
                    headers={
                        "Authorization": f"Bearer {tok_alpha_1}",
                        "Origin": "https://untrusted.example",
                    },
                )
                assert bad_origin.status_code == 403

                bad_host = await raw_client.post(
                    "/mcp",
                    json={},
                    headers={
                        "Host": "evil.example",
                        "Authorization": f"Bearer {tok_alpha_1}",
                    },
                )
                assert bad_host.status_code == 403

                oversized = await raw_client.post(
                    "/mcp",
                    content=b"{" + b" " * 70_000 + b"}",
                    headers={
                        "Authorization": f"Bearer {tok_alpha_1}",
                        "Content-Type": "application/json",
                        "Accept": "application/json, text/event-stream",
                    },
                )
                assert oversized.status_code == 413

                ok_alpha = await raw_client.post(
                    "/mcp",
                    json={
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "inspect_project", "arguments": {"project_id": "proj-alpha"}},
                    },
                    headers={
                        "Authorization": f"Bearer {tok_alpha_1}",
                        "Accept": "application/json, text/event-stream",
                    },
                )
                assert ok_alpha.status_code == 200
                assert ok_alpha.json()["result"]["structuredContent"]["project_id"] == "proj-alpha"

                after_drop = await raw_client.post(
                    "/mcp",
                    json={"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
                    headers={"Accept": "application/json, text/event-stream"},
                )
                assert after_drop.status_code == 401

                switch_beta = await raw_client.post(
                    "/mcp",
                    json={
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {"name": "inspect_project", "arguments": {"project_id": "proj-alpha"}},
                    },
                    headers={
                        "Authorization": f"Bearer {tok_beta}",
                        "Accept": "application/json, text/event-stream",
                    },
                )
                assert switch_beta.status_code == 200
                assert switch_beta.json()["result"]["isError"] is True

            async def run_alpha_1() -> None:
                async with httpx2.AsyncClient(headers={"Authorization": f"Bearer {tok_alpha_1}"}) as http_client:
                    async with streamable_http_client(mcp_url, http_client=http_client) as streams:
                        async with ClientSession(*streams) as session:
                            init_res = await session.initialize()
                            assert init_res.server_info.name == "dataviz"
                            listed = await session.list_tools()
                            names = {t.name for t in listed.tools}
                            assert len(names) == 29
                            assert AUTHORING_TOOLS <= names

                            small_q = await session.call_tool(
                                "analysis_query",
                                {
                                    "project_id": "proj-alpha",
                                    "query": {
                                        "from_datasource": "telemetry_events",
                                        "filters": [
                                            {
                                                "op": "eq",
                                                "expression": {
                                                    "kind": "field_ref",
                                                    "entity": "telemetry_events",
                                                    "name": "service_tier",
                                                },
                                                "values": ["small"],
                                            }
                                        ],
                                        "select": [
                                            {
                                                "alias": "total_latency",
                                                "expression": {
                                                    "kind": "agg",
                                                    "name": "sum",
                                                    "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}],
                                                },
                                            }
                                        ],
                                    },
                                },
                            )
                            assert not small_q.is_error
                            assert small_q.structured_content["rows"] == [{"total_latency": 40}]

                            big_q = await session.call_tool(
                                "analysis_query",
                                {
                                    "project_id": "proj-alpha",
                                    "query": {
                                        "from_datasource": "telemetry_events",
                                        "filters": [
                                            {
                                                "op": "eq",
                                                "expression": {
                                                    "kind": "field_ref",
                                                    "entity": "telemetry_events",
                                                    "name": "service_tier",
                                                },
                                                "values": ["big"],
                                            }
                                        ],
                                        "select": [
                                            {
                                                "alias": "total_latency",
                                                "expression": {
                                                    "kind": "agg",
                                                    "name": "sum",
                                                    "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}],
                                                },
                                            },
                                            {
                                                "alias": "echo_u64",
                                                "expression": {"kind": "literal", "value": 18446744073709551617},
                                            },
                                        ],
                                    },
                                },
                            )
                            assert not big_q.is_error
                            assert big_q.structured_content["rows"] == [
                                {
                                    "total_latency": 18446744073709551617,
                                    "echo_u64": 18446744073709551617,
                                }
                            ]

                            snap_id = big_q.structured_content["snapshot_id"]
                            snap = await session.call_tool(
                                "analysis_get_snapshot",
                                {"project_id": "proj-alpha", "snapshot_id": snap_id},
                            )
                            assert not snap.is_error
                            assert snap.structured_content["rows"] == [
                                {
                                    "total_latency": 18446744073709551617,
                                    "echo_u64": 18446744073709551617,
                                }
                            ]

                            kb = await session.call_tool(
                                "knowledge_search",
                                {"project_id": "proj-alpha", "search": "latency"},
                            )
                            assert not kb.is_error
                            assert [i["title"] for i in kb.structured_content["items"]] == ["Edge telemetry SLO"]

                            caps = await session.call_tool(
                                "connector_capabilities",
                                {"project_id": "proj-alpha"},
                            )
                            assert not caps.is_error

                            with pytest.raises(MCPError) as exc_info:
                                await session.call_tool("nonexistent_tool", {})
                            assert exc_info.value.error.code == METHOD_NOT_FOUND

            async def run_alpha_2() -> None:
                async with httpx2.AsyncClient(headers={"Authorization": f"Bearer {tok_alpha_2}"}) as http_client:
                    async with streamable_http_client(mcp_url, http_client=http_client) as streams:
                        async with ClientSession(*streams) as session:
                            await session.initialize()
                            rls_q = await session.call_tool(
                                "analysis_query",
                                {
                                    "project_id": "proj-alpha",
                                    "query": {
                                        "from_datasource": "telemetry_events",
                                        "select": [
                                            {
                                                "alias": "total_latency",
                                                "expression": {
                                                    "kind": "agg",
                                                    "name": "sum",
                                                    "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}],
                                                },
                                            }
                                        ],
                                    },
                                },
                            )
                            assert not rls_q.is_error
                            assert rls_q.structured_content["rows"] == [{"total_latency": 9000}]

            async def run_beta() -> None:
                async with httpx2.AsyncClient(headers={"Authorization": f"Bearer {tok_beta}"}) as http_client:
                    async with streamable_http_client(mcp_url, http_client=http_client) as streams:
                        async with ClientSession(*streams) as session:
                            await session.initialize()
                            kb = await session.call_tool(
                                "knowledge_search",
                                {"project_id": "proj-beta", "search": "latency"},
                            )
                            assert not kb.is_error
                            assert [i["title"] for i in kb.structured_content["items"]] == ["Beta runbook"]

                            cross_tenant = await session.call_tool(
                                "inspect_project",
                                {"project_id": "proj-alpha"},
                            )
                            assert cross_tenant.is_error

            @asynccontextmanager
            async def mcp_session(token: str):
                async with httpx2.AsyncClient(headers={"Authorization": f"Bearer {token}"}) as http_client:
                    async with streamable_http_client(mcp_url, http_client=http_client) as streams:
                        async with ClientSession(*streams) as session:
                            await session.initialize()
                            yield session

            def typed_calls_since(index: int) -> list[tuple[str, str]]:
                return [request for request in backend_requests[index:]
                        if request != ("GET", "/api/connectors")]

            async def run_authoring_tools() -> None:
                endpoints = [("POST", path.format(project="proj-alpha")) for path in AUTHORING_ENDPOINTS]
                head = store.versions_by_project[("tenant-alpha", "proj-alpha")]["checksum"]
                for token in (tok_alpha_1, tok_beta):
                    async with mcp_session(token) as session:
                        requests_before = len(backend_requests)
                        for name, arguments in _authoring_tool_calls("proj-alpha"):
                            denied = await session.call_tool(name, arguments)
                            assert denied.is_error
                            assert isinstance(denied.content[0], TextContent)
                            assert "MCP_ACCESS_DENIED" in denied.content[0].text
                            assert denied.structured_content is None
                            for field, code in (("approver", "MCP_IDENTITY_SPOOF_REJECTED"),
                                                ("confirm_high_cost", "MCP_SERVER_DERIVED_REJECTED")):
                                reserved = await session.call_tool(name, {**arguments, field: "x"})
                                assert reserved.is_error
                                assert isinstance(reserved.content[0], TextContent)
                                assert code in reserved.content[0].text
                        assert typed_calls_since(requests_before) == endpoints
                assert store.proposals == []

                removal = {"kind": "remove", "target": "metric", "name": "avg_latency", "payload": None}
                dashboard_query = _authoring_tool_calls("proj-alpha")[-1][1]["query"]
                async with mcp_session(tok_author) as session:
                    validated = await session.call_tool(
                        "validate_operations", {"project_id": "proj-alpha", "semantic_ops": [removal]})
                    assert not validated.is_error, validated.content[0].text
                    assert validated.structured_content["base_checksum"] == head
                    assert validated.structured_content["cost_report"]["requires_user_confirmation"] is False

                    previewed = await session.call_tool(
                        "preview_operations", {"project_id": "proj-alpha", "semantic_ops": [removal]})
                    assert not previewed.is_error
                    assert previewed.structured_content["semantic_diff"]["removed"] == [
                        {"target": "metric", "name": "avg_latency"}]

                    proposed = await session.call_tool("request_authoring_proposal", {
                        "project_id": "proj-alpha", "message": "remove metric",
                        "semantic_ops": [removal], "expected_base_checksum": head})
                    assert not proposed.is_error, proposed.content[0].text
                    assert proposed.structured_content["status"] == "pending"
                    assert proposed.structured_content["author"] == "alpha-author-1"

                    stale = await session.call_tool("request_authoring_proposal", {
                        "project_id": "proj-alpha", "semantic_ops": [removal],
                        "expected_base_checksum": "0" * 64})
                    assert stale.is_error
                    assert isinstance(stale.content[0], TextContent)
                    assert "MCP_STATE_CONFLICT" in stale.content[0].text

                    dashboard = await session.call_tool("analysis_propose_dashboard", {
                        "project_id": "proj-alpha", "query": dashboard_query, "title": "Author latency"})
                    assert not dashboard.is_error, dashboard.content[0].text
                    assert dashboard.structured_content["snapshot"]["rows"] == [{"total_latency": 5}]
                    assert dashboard.structured_content["proposal"]["status"] == "pending"
                    assert dashboard.structured_content["preview"]["base_checksum"] == head
                assert [proposal.status for proposal in store.proposals] == ["pending", "pending"]
                assert {proposal.author for proposal in store.proposals} == {"alpha-author-1"}
                assert store.versions_by_project[("tenant-alpha", "proj-alpha")]["checksum"] == head
                assert not any("drafts" in path for _, path in backend_requests)

            await asyncio.gather(run_alpha_1(), run_alpha_2(), run_beta())
            await run_authoring_tools()

        asyncio.run(exercise())
    finally:
        if os.name == "nt":
            subprocess.run(
                ["taskkill", "/T", "/F", "/PID", str(mcp_proc.pid)],
                capture_output=True,
                check=False,
            )
        else:
            mcp_proc.terminate()
        try:
            mcp_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            mcp_proc.kill()
            mcp_proc.wait(timeout=5)
        stdout_file.close()
        stderr_file.close()
        out_text = stdout_path.read_text(encoding="utf-8")
        err_text = stderr_path.read_text(encoding="utf-8")
        for tok in (tok_alpha_1, tok_alpha_2, tok_beta, tok_author, tok_expired, tok_bad_sig, tok_no_scope):
            assert tok not in out_text
            assert tok not in err_text
        api_server.should_exit = True
        api_thread.join(timeout=5)
        conn.close()
