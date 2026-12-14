from __future__ import annotations

import asyncio
import json
import os
import runpy
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import jwt
import pytest
import uvicorn
from cryptography.hazmat.primitives.asymmetric import rsa
from mcp.client import Client
from mcp.client.stdio import StdioServerParameters
from mcp.shared.exceptions import MCPError
from mcp.types import METHOD_NOT_FOUND

from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, Project, ResourceNotFoundError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.mcp.rust_engine import (
    RustMCPConfig,
    RustMCPError,
    build_subprocess_env,
    engine_from_environment,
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

AUTHORING_TOOLS = frozenset({
    "validate_operations", "preview_operations",
    "request_authoring_proposal", "analysis_propose_dashboard",
})

AUTHORING_ENDPOINTS = (
    "/api/projects/{project}/authoring/operations/validate",
    "/api/projects/{project}/authoring/operations/preview",
    "/api/projects/{project}/agent/proposals",
    "/api/projects/{project}/agent/dashboard-proposals",
)


def _authoring_tool_calls(project_id: str) -> list[tuple[str, dict[str, Any]]]:
    removal = {"kind": "remove", "target": "metric", "name": "avg_latency", "payload": None}
    total_latency = {
        "from_datasource": "telemetry_events",
        "select": [{"alias": "total_latency", "expression": {
            "kind": "agg", "name": "sum",
            "children": [{"kind": "field_ref", "entity": "telemetry_events", "name": "latency_ms"}]}}],
    }
    return [
        ("validate_operations", {"project_id": project_id, "semantic_ops": [removal]}),
        ("preview_operations", {"project_id": project_id, "semantic_ops": [removal]}),
        ("request_authoring_proposal", {
            "project_id": project_id, "message": "remove metric", "semantic_ops": [removal]}),
        ("analysis_propose_dashboard", {
            "project_id": project_id, "query": total_latency, "title": "Author latency"}),
    ]


def _recording(app: Any, seen: list[tuple[str, str]]) -> Any:
    async def asgi(scope: Any, receive: Any, send: Any) -> None:
        if scope["type"] == "http":
            seen.append((scope["method"], scope["path"]))
        await app(scope, receive, send)

    return asgi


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


class _SyntheticTelemetryStore(InMemoryAuthorizationRepository):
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
        self.version_id = "ver-telemetry-2"
        self.prev_version_id = "ver-telemetry-1"
        self.versions = [
            {
                "id": self.version_id,
                "version_number": 2,
                "checksum": checksum,
                "parent_version_id": self.prev_version_id,
                "created_by": "ci-seed",
                "message": "head",
                "created_at": "2026-11-12T00:00:00Z",
                "semantic": self.model.to_dict(),
                "presentation": self.presentation.to_dict(),
                "interaction": self.interaction.to_dict(),
            },
            {
                "id": self.prev_version_id,
                "version_number": 1,
                "checksum": checksum,
                "parent_version_id": None,
                "created_by": "ci-seed",
                "message": "initial",
                "created_at": "2026-11-11T00:00:00Z",
                "semantic": self.model.to_dict(),
                "presentation": self.presentation.to_dict(),
                "interaction": self.interaction.to_dict(),
            },
        ]
        self.dataset = Dataset.from_records(
            "telemetry_events",
            [
                {"owner": "reader-1", "service_tier": "edge", "latency_ms": 14},
                {"owner": "reader-1", "service_tier": "edge", "latency_ms": 26},
                {"owner": "other-user", "service_tier": "edge", "latency_ms": 9000},
            ],
        )

    def ready(self) -> bool:
        return True

    def consume_api_request(self, tenant_id: str) -> None:
        self.requests += 1

    def get_project(self, tenant_id: str, project_id: str) -> Project:
        if tenant_id != "tenant-a" or project_id != "proj-telemetry":
            raise ResourceNotFoundError("Project", project_id)
        return Project(
            id=project_id,
            tenant_id=tenant_id,
            name="Telemetry Observability",
            created_at=datetime.now(UTC),
        )

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        if tenant_id != "tenant-a" or project_id != "proj-telemetry":
            raise ResourceNotFoundError("Project", project_id)
        return {
            "published_version": self.prev_version_id,
            "head": self.versions[0],
            "history": [
                {
                    k: v
                    for k, v in row.items()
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
                for row in self.versions
            ],
        }

    def get_version(self, tenant_id: str, version_id: str) -> Any:
        if tenant_id != "tenant-a":
            raise ResourceNotFoundError("Version", version_id)
        for row in self.versions:
            if row["id"] == version_id:
                return SimpleNamespace(
                    id=row["id"],
                    project_id="proj-telemetry",
                    version_number=row["version_number"],
                    checksum=row["checksum"],
                    is_active=True,
                )
        raise ResourceNotFoundError("Version", version_id)

    def get_authoring_history_context(
        self,
        tenant_id: str,
        project_id: str,
        *,
        anchor_id: str | None = None,
        anchor_number: int | None = None,
    ) -> dict[str, Any]:
        self.get_project(tenant_id, project_id)
        target = self.versions[0]
        if anchor_id is not None:
            target = next((v for v in self.versions if v["id"] == anchor_id), target)
        return {
            "anchor": {"id": target["id"], "version_number": target["version_number"]},
            "published_version": self.prev_version_id,
        }

    def list_authoring_version_metadata(
        self,
        tenant_id: str,
        project_id: str,
        *,
        anchor_number: int,
        before_number: int | None,
        limit: int,
    ) -> list[dict[str, Any]]:
        self.get_project(tenant_id, project_id)
        rows = [
            {
                k: v
                for k, v in row.items()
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
            for row in self.versions
            if row["version_number"] <= anchor_number
            and (before_number is None or row["version_number"] < before_number)
        ]
        return rows[: limit + 1]

    def get_authoring_version_detail(
        self, tenant_id: str, project_id: str, version_id: str
    ) -> dict[str, Any]:
        self.get_project(tenant_id, project_id)
        for row in self.versions:
            if row["id"] == version_id:
                return row
        raise ResourceNotFoundError("Version", version_id)

    def execute_query(
        self, tenant_id: str, version_id: str, query: Any, *, principal: Any
    ) -> Dataset:
        if tenant_id != principal.tenant_id or tenant_id != "tenant-a":
            raise AccessDeniedError()
        return QueryExecutor(self.model, principal=principal).execute(query, self.dataset)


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


def test_rust_engine_config_validation_and_env_isolation(tmp_path: Path) -> None:
    assert engine_from_environment({}) == "python"
    assert engine_from_environment({"DATAVIZ_MCP_ENGINE": "rust"}) == "rust"
    with pytest.raises(ValueError):
        engine_from_environment({"DATAVIZ_MCP_ENGINE": "invalid"})

    suffix = ".exe" if os.name == "nt" else ""
    fake_bin = tmp_path / f"dataviz-mcp{suffix}"
    fake_bin.write_text("stub", encoding="utf-8")
    token_file = tmp_path / "token.txt"
    token_file.write_text("oidc-tok", encoding="utf-8")

    with pytest.raises(RustMCPError):
        RustMCPConfig.from_environment(
            {
                "DATAVIZ_MCP_ENGINE": "rust",
                "DATAVIZ_MCP_RUST_BINARY": f"relative/dataviz-mcp{suffix}",
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_OIDC_TOKEN": "tok",
            }
        )

    with pytest.raises(ValueError):
        RustMCPConfig.from_environment(
            {
                "DATAVIZ_MCP_ENGINE": "rust",
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://remote.example:8080",
                "DATAVIZ_MCP_OIDC_TOKEN": "tok",
            }
        )

    with pytest.raises(RustMCPError):
        RustMCPConfig.from_environment(
            {
                "DATAVIZ_MCP_ENGINE": "rust",
                "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
                "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
                "DATAVIZ_MCP_OIDC_TOKEN": "tok",
                "DATAVIZ_MCP_OIDC_TOKEN_FILE": str(token_file),
            }
        )

    cfg = RustMCPConfig.from_environment(
        {
            "DATAVIZ_MCP_ENGINE": "rust",
            "DATAVIZ_MCP_RUST_BINARY": str(fake_bin),
            "DATAVIZ_MCP_SERVICE_URL": "http://127.0.0.1:8080",
            "DATAVIZ_MCP_OIDC_TOKEN": "super-secret-jwt",
        }
    )
    assert "super-secret-jwt" not in repr(cfg)
    child_env = build_subprocess_env(
        cfg,
        base_environ={
            "TEMP": str(tmp_path),
            "DATAVIZ_DATABASE_URL": "postgresql://must-not-forward",
            "DATAVIZ_JWKS_JSON": '{"k":[]}',
        },
    )
    assert "DATAVIZ_DATABASE_URL" not in child_env
    assert "DATAVIZ_JWKS_JSON" not in child_env
    assert child_env["DATAVIZ_MCP_SERVICE_URL"] == "http://127.0.0.1:8080"


def _run_mcp_module(monkeypatch: pytest.MonkeyPatch, *args: str) -> BaseException:
    monkeypatch.setattr(sys, "argv", ["apps.dataviz_service.mcp", *args])
    with pytest.raises((SystemExit, Exception)) as outcome:
        runpy.run_module("apps.dataviz_service.mcp", run_name="__main__")
    return outcome.value


def test_python_module_fails_closed_when_rust_engine_misconfigured(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("DATAVIZ_MCP_ENGINE", "rust")
    monkeypatch.setenv("DATAVIZ_MCP_RUST_BINARY", str(tmp_path / "missing.exe"))
    monkeypatch.setenv("DATAVIZ_MCP_SERVICE_URL", "http://127.0.0.1:9999")
    monkeypatch.setenv("DATAVIZ_MCP_OIDC_TOKEN", "tok")
    assert isinstance(_run_mcp_module(monkeypatch), RustMCPError)
    assert capsys.readouterr().out == ""


@pytest.mark.parametrize("latencies,expected_total", [
    ((9223372036854775807, 9223372036854775807, 3), 18446744073709551617),
])
def test_rust_mcp_service_end_to_end_against_dataviz_http_api(
    tmp_path: Path, latencies: tuple[int, ...], expected_total: int,
) -> None:
    repo = Path(__file__).resolve().parents[3]
    binary = _rust_binary_path(repo)

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key()))
    jwk["kid"] = "rust-mcp-e2e"
    verifier = JWTVerifier(
        jwks_by_issuer={"https://issuer.test": {"keys": [jwk]}},
        trusted_audiences={"dataviz"},
    )

    store = _SyntheticTelemetryStore()
    store.dataset = Dataset.from_records("telemetry_events", [
        {"owner": "reader-1", "service_tier": "edge", "latency_ms": value}
        for value in latencies
    ] + [{"owner": "other-user", "service_tier": "edge", "latency_ms": 9000}])
    auth = AuthorizationService(store)
    auth.grant(
        RoleAssignment(
            principal_id="reader-1",
            tenant_id="tenant-a",
            role=Role.VIEWER,
            scope=ResourceScope.PROJECT,
            resource_id="proj-telemetry",
        )
    )
    analysis_repo = _MemoryAnalysisRepo()
    analysis_service = AnalysisService(
        authorization=auth, store=store, repository=analysis_repo
    )

    conn = sqlite3.connect(tmp_path / "knowledge.sqlite", check_same_thread=False)
    doc_repo = SQLiteDocumentRepository(conn)
    now = datetime.now(UTC)
    doc_repo.replace_source(
        "tenant-a",
        "proj-telemetry",
        "runbook",
        [
            EnterpriseDocument(
                id="SLO-1",
                source_id="runbook",
                title="Edge telemetry SLO",
                text="Edge tier p95 latency SLO must stay under 50ms.",
                source_url="https://runbook.test/SLO-1",
                observed_at=now,
                readers=("reader-1",),
            )
        ],
    )
    enterprise_knowledge = EnterpriseKnowledgeService(
        authorization=auth, repository=doc_repo
    )

    port = _free_port()
    app = create_app(
        store=store,
        verifier=verifier,
        allowed_origins=["http://127.0.0.1"],
        allowed_hosts=["127.0.0.1", f"127.0.0.1:{port}", "localhost"],
        analysis=analysis_service,
        enterprise_knowledge=enterprise_knowledge,
    )

    backend_requests: list[tuple[str, str]] = []
    config = uvicorn.Config(
        _recording(app, backend_requests), host="127.0.0.1", port=port, log_level="warning"
    )
    server = uvicorn.Server(config)
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()

    deadline = time.monotonic() + 10.0
    while not server.started:
        assert time.monotonic() < deadline, "uvicorn server failed to start"
        time.sleep(0.05)

    token = jwt.encode(
        {
            "iss": "https://issuer.test",
            "aud": "dataviz",
            "sub": "reader-1",
            "tenant_id": "tenant-a",
            "scope": "dataviz:read",
            "exp": now + timedelta(hours=1),
        },
        key,
        algorithm="RS256",
        headers={"kid": "rust-mcp-e2e"},
    )
    token_file = tmp_path / "oidc_token.txt"
    token_file.write_text(token, encoding="utf-8")

    env = dict(os.environ)
    for k in (
        "DATAVIZ_MCP_OIDC_TOKEN",
        "DATAVIZ_MCP_OIDC_TOKEN_FILE",
        "DATAVIZ_MCP_SERVICE_URL",
        "DATAVIZ_MCP_RUST_BINARY",
    ):
        env.pop(k, None)
    env.update(
        {
            "DATAVIZ_MCP_ENGINE": "rust",
            "DATAVIZ_MCP_RUST_BINARY": str(binary),
            "DATAVIZ_MCP_SERVICE_URL": f"http://127.0.0.1:{port}",
            "DATAVIZ_MCP_OIDC_TOKEN_FILE": str(token_file),
        }
    )

    async def exercise() -> None:
        params = StdioServerParameters(
            command=sys.executable,
            args=["-m", "apps.dataviz_service.mcp"],
            cwd=repo,
            env=env,
        )
        async with Client(params) as client:
            assert client.server_info is not None
            assert client.server_info.name == "dataviz"
            assert client.server_capabilities.prompts is None
            assert client.server_capabilities.resources is None
            assert client.server_capabilities.tools is not None
            assert client.server_capabilities.tools.list_changed is False

            listed = await client.list_tools()
            tool_names = {t.name for t in listed.tools}
            assert len(tool_names) == 29
            assert {"analysis_key_influencers", "bookmark_share", "bookmark_delete"} <= tool_names
            assert AUTHORING_TOOLS <= tool_names

            inspected = await client.call_tool(
                "inspect_project", {"project_id": "proj-telemetry"}
            )
            assert inspected.is_error is False
            assert inspected.structured_content is not None
            assert inspected.structured_content["head"]["id"] == "ver-telemetry-2"

            metric = await client.call_tool(
                "inspect_semantic_element",
                {
                    "project_id": "proj-telemetry",
                    "target": "metric",
                    "name": "avg_latency",
                },
            )
            assert metric.is_error is False
            assert metric.structured_content is not None
            assert metric.structured_content["name"] == "avg_latency"

            discovered = await client.call_tool(
                "search_semantic_elements",
                {"project_id": "proj-telemetry", "target": "field", "search": "latency"},
            )
            assert discovered.is_error is False
            assert discovered.structured_content is not None
            assert [item["name"] for item in discovered.structured_content["items"]] == [
                "latency_ms"
            ]

            context = await client.call_tool(
                "analysis_context", {"project_id": "proj-telemetry"}
            )
            assert context.is_error is False
            assert context.structured_content is not None
            assert context.structured_content["version_id"] == "ver-telemetry-2"

            queried = await client.call_tool(
                "analysis_query",
                {
                    "project_id": "proj-telemetry",
                    "query": {
                        "from_datasource": "telemetry_events",
                        "select": [
                            {
                                "alias": "service_tier",
                                "expression": {
                                    "kind": "field_ref",
                                    "entity": "telemetry_events",
                                    "name": "service_tier",
                                },
                            },
                            {
                                "alias": "total_latency",
                                "expression": {
                                    "kind": "agg",
                                    "name": "sum",
                                    "children": [
                                        {
                                            "kind": "field_ref",
                                            "entity": "telemetry_events",
                                            "name": "latency_ms",
                                        }
                                    ],
                                },
                            },
                        ],
                        "group_by": [
                            {
                                "kind": "field_ref",
                                "entity": "telemetry_events",
                                "name": "service_tier",
                            }
                        ],
                        "limit": 10,
                    },
                },
            )
            assert queried.is_error is False
            assert queried.structured_content is not None
            assert queried.structured_content["rows"] == [
                {"service_tier": "edge", "total_latency": expected_total}
            ]
            snapshot_id = queried.structured_content["snapshot_id"]

            saved = await client.call_tool(
                "analysis_get_snapshot",
                {"project_id": "proj-telemetry", "snapshot_id": snapshot_id},
            )
            assert saved.is_error is False
            assert saved.structured_content is not None
            assert saved.structured_content["snapshot_id"] == snapshot_id

            replayed = await client.call_tool(
                "analysis_replay",
                {"project_id": "proj-telemetry", "snapshot_id": snapshot_id},
            )
            assert replayed.is_error is False
            assert replayed.structured_content is not None
            assert replayed.structured_content["snapshot_id"] != snapshot_id
            assert replayed.structured_content["rows"] == [
                {"service_tier": "edge", "total_latency": expected_total}
            ]

            literal = await client.call_tool("analysis_query", {
                "project_id": "proj-telemetry",
                "query": {
                    "from_datasource": "telemetry_events",
                    "select": [{"alias": "exact", "expression": {
                        "kind": "literal", "value": 18446744073709551617,
                    }}],
                    "limit": 1,
                },
            })
            assert literal.is_error is False
            assert literal.structured_content is not None
            assert literal.structured_content["rows"] == [{"exact": 18446744073709551617}]

            versions_page = await client.call_tool(
                "list_versions_page", {"project_id": "proj-telemetry", "limit": 1}
            )
            assert versions_page.is_error is False
            assert versions_page.structured_content is not None
            assert versions_page.structured_content["has_more"] is True

            version_detail = await client.call_tool(
                "get_authoring_version",
                {"project_id": "proj-telemetry", "version_id": "ver-telemetry-1"},
            )
            assert version_detail.is_error is False
            assert version_detail.structured_content is not None
            assert version_detail.structured_content["version"]["id"] == "ver-telemetry-1"

            connectors = await client.call_tool(
                "connector_capabilities", {"project_id": "proj-telemetry"}
            )
            assert connectors.is_error is False
            assert connectors.structured_content is not None
            assert "csv" in connectors.structured_content["sources"]

            knowledge = await client.call_tool(
                "knowledge_search",
                {"project_id": "proj-telemetry", "search": "SLO", "limit": 5},
            )
            assert knowledge.is_error is False
            assert knowledge.structured_content is not None
            assert knowledge.structured_content["items"][0]["id"] == "SLO-1"

            denied = await client.call_tool(
                "inspect_project", {"project_id": "proj-forbidden"}
            )
            assert denied.is_error is True
            assert "MCP_ACCESS_DENIED" in denied.content[0].text
            assert token not in denied.content[0].text

            spoof = await client.call_tool(
                "inspect_project",
                {"project_id": "proj-telemetry", "tenant_id": "other"},
            )
            assert spoof.is_error is True
            assert "MCP_IDENTITY_SPOOF_REJECTED" in spoof.content[0].text

            raw_sql = await client.call_tool(
                "analysis_query",
                {"project_id": "proj-telemetry", "query": {"raw_sql": "select 1"}},
            )
            assert raw_sql.is_error is True
            assert "MCP_INVALID_ARGUMENT" in raw_sql.content[0].text

            requests_before = len(backend_requests)
            for name, arguments in _authoring_tool_calls("proj-telemetry"):
                denied = await client.call_tool(name, arguments)
                assert denied.is_error is True
                assert "MCP_ACCESS_DENIED" in denied.content[0].text
                assert denied.structured_content is None
                spoofed = await client.call_tool(name, {**arguments, "approver": "reader-1"})
                assert spoofed.is_error is True
                assert "MCP_IDENTITY_SPOOF_REJECTED" in spoofed.content[0].text
                derived = await client.call_tool(name, {**arguments, "confirm_high_cost": True})
                assert derived.is_error is True
                assert "MCP_SERVER_DERIVED_REJECTED" in derived.content[0].text
            assert backend_requests[requests_before:] == [
                ("POST", path.format(project="proj-telemetry")) for path in AUTHORING_ENDPOINTS
            ]

            with pytest.raises(MCPError) as protocol_error:
                await client.call_tool("execute_sql", {})
            assert protocol_error.value.code == METHOD_NOT_FOUND

    try:
        asyncio.run(exercise())
    finally:
        server.should_exit = True
        thread.join(timeout=5.0)
        conn.close()
