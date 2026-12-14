from __future__ import annotations

import json
import os
import socket
import subprocess
import threading
import time
from datetime import UTC, datetime, timedelta

import jwt
import pytest
import uvicorn
from cryptography.hazmat.primitives.asymmetric import rsa

from apps.dataviz_service.bookmarks.repository import InMemoryBookmarkRepository
from apps.dataviz_service.bookmarks.service import BookmarkService
from apps.dataviz_service.security.identity import JWTVerifier
from apps.dataviz_service.server import create_app
from apps.dataviz_service.tests.test_advanced_analytics_http import _influencers_body, _model, _rows
from apps.dataviz_service.tests.test_rls_runtime import persisted_store
from core.contracts.dataset import Dataset
from core.rust_binary import workspace_binary

__all__ = ["persisted_store"]
MCP = workspace_binary("dataviz-mcp")
pytestmark = pytest.mark.skipif(
    not (MCP.exists() and workspace_binary("dataviz-advanced-analytics").exists()),
    reason="release workers are not built",
)


class Stdio:

    def __init__(self, url: str, token: str) -> None:
        env = {k: v for k, v in os.environ.items() if not k.startswith("DATAVIZ_MCP_")}
        env.update({"DATAVIZ_MCP_SERVICE_URL": url, "DATAVIZ_MCP_OIDC_TOKEN": token,
                    "DATAVIZ_MCP_TIMEOUT_MS": "20000"})
        self.process = subprocess.Popen([str(MCP)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, env=env, text=True, encoding="utf-8")
        self.next_id = 0
        self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                "clientInfo": {"name": "advanced-analytics-test", "version": "1"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, message: dict) -> None:
        assert self.process.stdin is not None
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def rpc(self, method: str, params: dict) -> dict:
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        assert self.process.stdout is not None
        while True:
            message = json.loads(self.process.stdout.readline())
            if message.get("id") == self.next_id:
                return message

    def call(self, name: str, arguments: dict) -> dict:
        return self.rpc("tools/call", {"name": name, "arguments": arguments})["result"]

    def close(self) -> None:
        self.process.kill()
        self.process.wait()


@pytest.fixture
def service(persisted_store):
    store, persisted = persisted_store
    data = Dataset.from_records("orders", _rows())
    persisted["dataset"] = {"name": data.name, "columns": list(data.columns), "rows": list(data.rows)}
    persisted["semantic_model"] = _model().to_dict()
    store._max_query_rows = 100_000
    repository = InMemoryBookmarkRepository()
    repository.register_version("tenant-a", "project-a", "v1")
    repository.grant_version_read("tenant-a", "alice", "v1")
    repository.grant_version_read("tenant-a", "bob", "v1")
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public = jwt.algorithms.RSAAlgorithm.to_jwk(key.public_key(), as_dict=True)
    public["kid"] = "test-key"
    verifier = JWTVerifier(jwks_by_issuer={"https://auth.dataviz.test": {"keys": [public]}},
                           trusted_audiences={"dataviz-api"})
    app = create_app(store=store, verifier=verifier, allowed_hosts=["127.0.0.1"],
                     allowed_origins=["https://app.dataviz.test"],
                     bookmarks=BookmarkService(repository=repository))
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=port, log_level="warning"))
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()
    deadline = time.monotonic() + 20
    while not server.started and time.monotonic() < deadline:
        time.sleep(0.05)

    def token(user: str) -> str:
        return jwt.encode({"sub": user, "tenant_id": "tenant-a", "aud": "dataviz-api",
                           "iss": "https://auth.dataviz.test", "scope": "dataviz:read",
                           "exp": datetime.now(UTC) + timedelta(minutes=5)},
                          key, algorithm="RS256", headers={"kid": "test-key"})

    clients: list[Stdio] = []

    def connect(user: str) -> Stdio:
        client = Stdio(f"http://127.0.0.1:{port}", token(user))
        clients.append(client)
        return client

    yield connect
    for client in clients:
        client.close()
    server.should_exit = True
    thread.join(timeout=10)


def test_stdio_tools_reach_governed_analysis_and_bookmarks(service):
    alice = service("alice")
    arguments = {"version_id": "v1", **{k: v for k, v in _influencers_body().items() if k != "operation"}}
    influencers = alice.call("analysis_key_influencers", arguments)
    assert influencers.get("isError") is not True, influencers
    result = influencers["structuredContent"]["result"]
    assert result["total"] == 240
    assert result["influencers"][0]["member"] == "West"
    answer = alice.call("analysis_ask", {"version_id": "v1", "question": "Revenue by region",
                                         "datasource": "orders"})
    assert answer["structuredContent"]["result"]["intent"] == "bar"
    follow = alice.call("analysis_ask", {"version_id": "v1", "question": "and only Consumer", "datasource": "orders",
                                         "context": answer["structuredContent"]["result"]["interpretation"]})
    assert sorted(follow["structuredContent"]["data"]["Revenue"]) == [180, 600]
    created = alice.call("bookmark_create", {"version_id": "v1", "name": "West churn", "state": {
        "schema_version": "1.0.0", "target_page_id": "overview",
        "analysis": {"influencers": {"target": "\"Yes\""}}}})
    assert created.get("isError") is not True, created
    bookmark = created["structuredContent"]
    listed = alice.call("bookmarks_list", {"version_id": "v1"})
    assert [item["id"] for item in listed["structuredContent"]["items"]] == [bookmark["id"]]
    deleted = alice.call("bookmark_delete", {"version_id": "v1", "bookmark_id": bookmark["id"]})
    assert deleted["structuredContent"] == {"deleted": True, "id": bookmark["id"]}


def test_stdio_decomposition_and_revocable_shared_branch(service):
    alice, bob = service("alice"), service("bob")
    branch = alice.call("analysis_decomposition", {
        "version_id": "v1", "mode": "high", "value": "Revenue",
        "path": [{"field": {"name": "region"}, "value": "West"}],
        "candidates": [{"alias": "churn", "field": {"name": "churn"}}],
        "query": {"from_datasource": "orders", "select": [
            {"alias": "Revenue", "expression": {"kind": "measure_ref", "name": "Revenue"}},
        ]},
    })
    assert branch["structuredContent"]["result"]["recommendation"]["metric"] == 840
    created = alice.call("bookmark_create", {
        "version_id": "v1", "name": "Branch", "state": {"schema_version": "1.0.0", "target_page_id": "overview"},
    })
    ref = {"version_id": "v1", "bookmark_id": created["structuredContent"]["id"]}
    assert bob.call("bookmark_get", ref)["isError"]
    shared = alice.call("bookmark_share", {**ref, "visibility": "shared", "shared_with": ["bob"]})
    assert shared["structuredContent"]["shared_with"] == ["bob"]
    assert bob.call("bookmark_update", {**ref, "name": "Forbidden"})["isError"]
    renamed = alice.call("bookmark_update", {**ref, "name": "West"})
    assert renamed["structuredContent"]["visibility"] == "shared"
    visible = bob.call("bookmark_get", ref)["structuredContent"]
    assert visible["name"] == "West" and not visible["is_owner"] and visible["shared_with"] == []
    revoked = alice.call("bookmark_share", {**ref, "visibility": "private"})
    assert revoked["structuredContent"]["shared_with"] == []
    assert bob.call("bookmark_get", ref)["isError"]


def test_stdio_tools_deny_unauthorized_principals_and_sql(service):
    mallory = service("mallory")
    arguments = {"version_id": "v1", **{k: v for k, v in _influencers_body().items() if k != "operation"}}
    denied = mallory.call("analysis_key_influencers", arguments)
    assert denied["isError"] is True
    assert "ACCESS_DENIED" in denied["content"][0]["text"] or "MCP_ACCESS_DENIED" in denied["content"][0]["text"]
    created = mallory.call("bookmark_create", {"version_id": "v1", "name": "x", "state": {}})
    assert created["isError"] is True
    alice = service("alice")
    injected = alice.call("analysis_key_influencers", {**arguments, "query": {**arguments["query"],
                                                                              "raw_sql": "select 1"}})
    assert injected["isError"] is True
    unknown = alice.call("analysis_ask", {"version_id": "v1", "question": "x", "datasource": "orders",
                                          "sql": "select 1"})
    assert unknown["isError"] is True
