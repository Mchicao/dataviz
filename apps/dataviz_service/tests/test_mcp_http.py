from __future__ import annotations

import asyncio
import json
import sqlite3
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import httpx2
import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.mcp.http import build_http_app
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import JWTVerifier


def test_remote_official_client_auth_and_concurrent_tenant_isolation(tmp_path):
    async def exercise():
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        jwk = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key()))
        jwk["kid"] = "test"
        verifier = JWTVerifier(jwks_by_issuer={"https://issuer.test": {"keys": [jwk]}},
                               trusted_audiences={"dataviz"})
        auth = AuthorizationService(InMemoryAuthorizationRepository())
        connection = sqlite3.connect(tmp_path / "knowledge.sqlite", check_same_thread=False)
        repository = SQLiteDocumentRepository(connection)
        now = datetime.now(UTC)
        tokens = {}
        for tenant in ("alpha", "beta"):
            auth.grant(RoleAssignment(principal_id=f"{tenant}-reader", tenant_id=tenant,
                                     role=Role.VIEWER, scope=ResourceScope.PROJECT, resource_id="shared"))
            repository.replace_source(tenant, "shared", "jira", [EnterpriseDocument(
                id="OPS-1", source_id="jira", title=f"CPU {tenant}", text=f"CPU evidence for {tenant}",
                source_url="https://jira.test/OPS-1", observed_at=now,
                readers=(f"{tenant}-reader",),
            )])
            tokens[tenant] = jwt.encode({
                "iss": "https://issuer.test", "aud": "dataviz", "sub": f"{tenant}-reader",
                "tenant_id": tenant, "scope": "dataviz:read", "exp": now + timedelta(hours=1),
            }, key, algorithm="RS256", headers={"kid": "test"})
        class ProbeAdapter(DataVizMCPAdapter):
            connection: sqlite3.Connection

            def call(self, name, **kwargs):
                try:
                    return super().call(name, **kwargs)
                finally:
                    self.connection.close()

        def adapter(principal):
            assert principal.scopes == frozenset({Scope.READ})
            reader = sqlite3.connect(tmp_path / "knowledge.sqlite")
            knowledge = EnterpriseKnowledgeService(
                authorization=auth, repository=SQLiteDocumentRepository(reader),
            )
            result = ProbeAdapter(principal=principal, authorization=auth,
                                     store=SimpleNamespace(consume_api_request=lambda _: None),
                                     knowledge=None, knowledge_repository=None,
                                     connector_registry=lambda: {}, enterprise_knowledge=knowledge)
            result.connection = reader
            return result

        app = build_http_app(verifier=verifier, adapter_factory=adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                          base_url="http://testserver") as anonymous:
                for token in (None, "not-a-jwt"):
                    response = await anonymous.post("/mcp", json={},
                        headers={"Authorization": f"Bearer {token}"} if token else {})
                    assert response.status_code == 401
                    assert response.json() == {"error": "OIDC_TOKEN_INVALID"}

            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                base_url="http://testserver", headers={
                    "Authorization": f"Bearer {tokens['alpha']}",
                    "Accept": "application/json, text/event-stream",
                    "MCP-Protocol-Version": "2026-07-28",
                }) as modern:
                async def rpc(method, arguments=None, *, version="2026-07-28", headers=None):
                    params = {"_meta": {
                        "io.modelcontextprotocol/protocolVersion": version,
                        "io.modelcontextprotocol/clientCapabilities": {},
                    }}
                    request_headers = {"Mcp-Method": method, "MCP-Protocol-Version": version}
                    if arguments is not None:
                        params.update(name="knowledge_search", arguments=arguments)
                        request_headers["Mcp-Name"] = "knowledge_search"
                    request_headers.update(headers or {})
                    return await modern.post("/mcp", json={
                        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
                    }, headers=request_headers)

                discovered = await rpc("server/discover")
                assert discovered.status_code == 200
                assert "2026-07-28" in discovered.json()["result"]["supportedVersions"]
                listed = await rpc("tools/list")
                assert listed.status_code == 200
                assert "Mcp-Session-Id" not in listed.headers
                assert all(tool["inputSchema"]["additionalProperties"] is False
                           for tool in listed.json()["result"]["tools"])
                wire_annotations = {tool["name"]: tool.get("annotations") or {}
                                    for tool in listed.json()["result"]["tools"]}
                assert wire_annotations["inspect_project"]["readOnlyHint"] is True
                assert wire_annotations["knowledge_search"]["openWorldHint"] is False
                proposal = wire_annotations["request_authoring_proposal"]
                assert proposal["readOnlyHint"] is False
                assert proposal["idempotentHint"] is False
                assert proposal["destructiveHint"] is False
                arguments = {"project_id": "shared", "search": "CPU"}
                called = await rpc("tools/call", arguments)
                assert called.status_code == 200
                assert not called.json()["result"].get("isError", False)
                assert [item["title"] for item in called.json()["result"]["structuredContent"]["items"]] == ["CPU alpha"]
                forged = await rpc("tools/call", {**arguments, "tenant_id": "beta"})
                assert forged.json()["result"]["isError"] is True
                mismatch = await rpc("tools/call", arguments, headers={"Mcp-Name": "inspect_project"})
                assert mismatch.status_code == 400
                unsupported = await rpc("tools/list", version="1900-01-01")
                assert unsupported.status_code == 400
                assert unsupported.json()["error"]["code"] == -32022
                invalid_origin = await rpc("tools/list", headers={"Origin": "https://untrusted.test"})
                assert invalid_origin.status_code == 403

            async def search(tenant):
                async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                    headers={"Authorization": f"Bearer {tokens[tenant]}"}) as client:
                    async with streamable_http_client("http://testserver/mcp", http_client=client) as streams:
                        async with ClientSession(*streams) as session:
                            await session.initialize()
                            tools = await session.list_tools()
                            assert "knowledge_search" in {tool.name for tool in tools.tools}
                            results = await asyncio.gather(*[
                                session.call_tool("knowledge_search", {"project_id": "shared", "search": "CPU"})
                                for _ in range(3)
                            ])
                            for result in results:
                                assert not result.is_error
                                payload = json.loads(result.content[0].text)
                                assert [item["title"] for item in payload["items"]] == [f"CPU {tenant}"]
                            denied = await session.call_tool("knowledge_search", {
                                "project_id": "foreign", "search": "CPU",
                            })
                            assert denied.is_error
            await asyncio.gather(search("alpha"), search("beta"))
        connection.close()
        restarted = SQLiteDocumentRepository(sqlite3.connect(tmp_path / "knowledge.sqlite"))
        documents, _ = restarted.search("alpha", "shared", "alpha-reader", ("cpu",), 20, now)
        assert documents[0].title == "CPU alpha"

    asyncio.run(exercise())


@pytest.mark.parametrize("mode", ["delivered", "revoked", "expired"])
@pytest.mark.parametrize("tool", ["validate_operations", "preview_operations"])
def test_write_scoped_author_validates_and_previews_over_the_wire(monkeypatch, tool, mode):
    from mcp.server.mcpserver.utilities import func_metadata

    from apps.dataviz_service.security.identity import Principal
    from apps.dataviz_service.tests.test_mcp_adapter import _adapter, _parameter_op

    principal = Principal(id="agent-a", tenant_id="tenant-a", issuer="https://issuer.example",
                          audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.WRITE}),
                          expires_at=datetime.now(UTC) + timedelta(hours=1))
    adapter = _adapter(principal=principal)
    original = func_metadata._convert_to_content
    fired = [False]

    def tamper_then_convert(value):
        if not fired[0]:
            fired[0] = True
            if mode == "revoked":
                adapter._authorization.revoke(principal_id="agent-a", tenant_id="tenant-a",
                                              scope=ResourceScope.PROJECT, resource_id="project-a")
            elif mode == "expired":
                adapter._principal = adapter._principal.model_copy(
                    update={"expires_at": datetime.now(UTC) - timedelta(seconds=1)})
        return original(value)

    monkeypatch.setattr(func_metadata, "_convert_to_content", tamper_then_convert)

    async def exercise():
        app = build_http_app(verifier=SimpleNamespace(verify=lambda _: principal),
                             adapter_factory=lambda _: adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                          headers={"Authorization": "Bearer synthetic"}) as http:
                async with streamable_http_client("http://testserver/mcp", http_client=http) as streams:
                    async with ClientSession(*streams) as client:
                        await client.initialize()
                        result = await client.call_tool(
                            tool, {"project_id": "project-a", "semantic_ops": [_parameter_op()]})
                        assert fired[0]
                        if mode == "delivered":
                            assert not result.is_error, result.content[0].text
                            assert result.structured_content["project_id"] == "project-a"
                        else:
                            assert result.is_error
                            assert result.structured_content is None
                            assert "MCP_ACCESS_DENIED" in result.content[0].text
    asyncio.run(exercise())


def test_remote_rejects_wildcard_host_configuration():
    with pytest.raises(ValueError):
        build_http_app(verifier=None, adapter_factory=lambda _: None, allowed_hosts=("*",))
