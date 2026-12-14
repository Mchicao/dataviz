
from __future__ import annotations

import asyncio
import sqlite3
from dataclasses import replace
from datetime import UTC, datetime, timedelta

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisDecision, NativeAnalysisAgent
from apps.dataviz_service.connectors.enterprise import (
    DynatraceConnector,
    HttpResponse,
    JiraConnector,
)
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.knowledge.documents import (
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.mcp.stdio import build_server
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
)
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from apps.dataviz_service.tests.test_enterprise_sources import FixtureTransport, issue
from core.contracts.connector import CredentialRef
from core.contracts.enterprise_source import EnterpriseBinding
from core.contracts.permissions import Permission


class EvidenceProvider:
    name = "fixture:no-network"

    def decide(self, context):
        observations = context["observations"]
        if not observations:
            return AnalysisDecision(action="knowledge", search="CPU")
        if len(observations) == 1:
            return AnalysisDecision(action="query", query=sum_query().to_dict())
        return AnalysisDecision(
            action="answer", answer="Total visible: 20. Jira registra una regresión de CPU; no demuestra causalidad.",
            citations=[observations[0]["payload"]["reference"],
                       observations[1]["payload"]["evidence"][0]["evidence_id"]],
        )


@pytest.fixture
def vertical(tmp_path):
    store, auth, reader, analysis = analysis_fixture()
    writer = reader.model_copy(update={"scopes": frozenset({Scope.READ, Scope.WRITE})})
    auth.grant_permission(PermissionAssignment(
        tenant_id="tenant", principal_id=writer.id, permission=Permission.MANAGE_CONNECTIONS,
        scope=ResourceScope.PROJECT, resource_id="project",
    ))
    resource = ResourceRef(tenant_id="tenant", organization_id="tenant", project_id="project")
    connection = sqlite3.connect(tmp_path / "evidence.sqlite", check_same_thread=False)
    repository = SQLiteDocumentRepository(connection)
    knowledge = EnterpriseKnowledgeService(authorization=auth, repository=repository)
    binding = EnterpriseBinding("tenant", "jira", CredentialRef("refs/jira"), (reader.id,), "OPS")
    transport = FixtureTransport(HttpResponse(200, {"issues": [issue()], "isLast": True}))
    connector = JiraConnector(binding, "https://source.example", ("source.example",),
                              lambda ref: {"token": "synthetic"}, transport=transport)
    knowledge.synchronize_connector(writer, resource, connector)
    agent = NativeAnalysisAgent(analysis=analysis, provider=EvidenceProvider(), enterprise_knowledge=knowledge)
    adapter = DataVizMCPAdapter(
        principal=reader, store=store, authorization=auth, knowledge=None, knowledge_repository=None,
        connector_registry=lambda: {}, analysis=analysis, analysis_agent=agent, enterprise_knowledge=knowledge,
    )
    yield store, reader, writer, resource, analysis, knowledge, agent, adapter, repository, connector
    connection.close()


def test_source_agent_http_and_official_mcp_share_evidence(vertical, tmp_path):
    store, reader, _, resource, analysis, knowledge, agent, adapter, repository, _ = vertical
    source_result = knowledge.search(reader, resource, query="CPU")
    assert source_result.items[0].id == "OPS-1"
    assert source_result.items[0].updated_at == datetime(2026, 10, 8, 11, tzinfo=UTC)
    assert source_result.items[0].expires_at > datetime.now(UTC)
    direct = agent.answer(reader, "project", "¿Qué sabemos de CPU y mis ventas?")
    assert direct["status"] == "answered"
    assert direct["snapshots"][0]["rows"] == [{"total": 20}]
    assert len(direct["citations"]) == 2
    assert direct["knowledge"][0]["payload"]["items"][0]["source_url"] == source_result.items[0].source_url
    assert "readers" not in direct["knowledge"][0]["payload"]["items"][0]

    class Verifier:
        def verify(self, token):
            assert token == "synthetic"
            return reader

    app = create_app(store=store, verifier=Verifier(), analysis=analysis,
                     analysis_provider=EvidenceProvider(), enterprise_knowledge=knowledge,
                     allowed_hosts=["testserver"], allowed_origins=["https://ui.example"])
    with TestClient(app) as client:
        headers = {"Authorization": "Bearer synthetic"}
        http_search = client.get("/api/projects/project/knowledge/search?q=CPU", headers=headers)
        assert http_search.status_code == 200
        http_answer = client.post("/api/projects/project/agent/analysis", headers=headers,
                                  json={"question": "¿Qué sabemos de CPU y mis ventas?"})
        assert http_answer.status_code == 200
        assert http_answer.headers["cache-control"] == "private, no-store"
        assert http_answer.json()["answer"] == direct["answer"]
        assert http_answer.json()["knowledge"][0]["reference"] == direct["knowledge"][0]["reference"]

    server = build_server(adapter)
    external = asyncio.run(server.call_tool("knowledge_search", {"project_id": "project", "search": "CPU"}))
    assert not external.is_error
    assert external.structured_content["items"] == http_search.json()["items"]
    external_answer = asyncio.run(server.call_tool("analysis_answer", {
        "project_id": "project", "question": "¿Qué sabemos de CPU y mis ventas?",
    }))
    assert not external_answer.is_error
    assert external_answer.structured_content["answer"] == direct["answer"]
    assert external_answer.structured_content["snapshots"][0]["rows"] == [{"total": 20}]

    with sqlite3.connect(tmp_path / "evidence.sqlite") as reopened:
        restarted = EnterpriseKnowledgeService(authorization=AuthorizationService(store),
                                               repository=SQLiteDocumentRepository(reopened))
        assert restarted.search(reader, resource, query="CPU").items == source_result.items


def test_source_revocation_during_reasoning_blocks_final_answer(vertical):
    _, reader, writer, resource, analysis, knowledge, _, _, _, _ = vertical

    class RevokingProvider(EvidenceProvider):
        def decide(self, context):
            if context["observations"]:
                knowledge.revoke_source(writer, resource, "jira")
            return super().decide(context)

    with pytest.raises(AccessDeniedError):
        NativeAnalysisAgent(analysis=analysis, provider=RevokingProvider(),
                            enterprise_knowledge=knowledge).answer(reader, "project", "CPU")


def test_partial_cancelled_or_unauthorized_sync_preserves_previous_evidence(vertical):
    _, reader, writer, resource, _, knowledge, _, _, _, connector = vertical
    connector.transport = FixtureTransport(HttpResponse(200, {
        "issues": [issue("OPS-2")], "isLast": False, "nextPageToken": "more",
    }))
    result = knowledge.synchronize_connector(writer, resource, connector, max_pages=1)
    assert not result.complete
    assert [item.id for item in knowledge.search(reader, resource, query="CPU").items] == ["OPS-1"]
    result = knowledge.synchronize_connector(writer, resource, connector, cancelled=lambda: True)
    assert result.stopped_reason == "cancelled"
    with pytest.raises(AccessDeniedError):
        knowledge.synchronize_connector(reader, resource, connector)
    connector.binding = replace(connector.binding, tenant_id="other")
    connector.secret_resolver = lambda ref: pytest.fail("resolución de secreto sin autorización")
    with pytest.raises(AccessDeniedError):
        knowledge.synchronize_connector(writer, resource, connector)
    assert [item.id for item in knowledge.search(reader, resource, query="CPU").items] == ["OPS-1"]


def test_dynatrace_provenance_can_be_ingested_and_expiry_removes_it(vertical):
    store, reader, writer, resource, _, knowledge, _, _, repository, jira = vertical
    binding = replace(jira.binding, source_id="dynatrace", scope="123")
    observed = datetime.now(UTC)
    connector = DynatraceConnector(
        binding, jira.base_url, ("source.example",), lambda ref: {"token": "synthetic"},
        now=lambda: observed,
        transport=FixtureTransport(HttpResponse(200, {"problems": [
            {"problemId": "p1", "title": "CPU", "managementZones": [{"id": "123"}]},
        ]})),
    )
    knowledge.synchronize_connector(writer, resource, connector)
    result = knowledge.search(reader, resource, query="CPU")
    assert {item.source_id for item in result.items} == {"jira", "dynatrace"}
    document = next(item for item in result.items if item.source_id == "dynatrace")
    assert document.kind == "event"
    assert document.source_url == "https://source.example/api/v2/problems/p1"
    later = EnterpriseKnowledgeService(authorization=AuthorizationService(store), repository=repository,
                                       clock=lambda: observed + timedelta(seconds=binding.ttl_seconds))
    assert not later.search(reader, resource, query="CPU").items
