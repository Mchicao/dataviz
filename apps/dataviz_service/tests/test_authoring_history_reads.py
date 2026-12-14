
from __future__ import annotations

import asyncio
import base64
import json
import sqlite3
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from unittest.mock import patch

import httpx2
import pytest
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

from apps.dataviz_service.authoring_read import (
    AuthoringReadError,
    AuthoringReadService,
    HistoryCursor,
)
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError, Scope
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter, MCPToolError
from apps.dataviz_service.mcp.http import build_http_app
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.server import create_app
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.tests.test_analysis_service import FixtureStore, sum_query
from apps.dataviz_service.tests.test_authoring_head_reads import SQLCursor, SQLStore
from apps.dataviz_service.tests.test_authoring_head_reads import sql_store as sql_store
from apps.dataviz_service.tests.test_dataset_storage_contract import version


class CountingCursor(SQLCursor):
    def __init__(self, connection):
        super().__init__(connection)
        self.metadata_rows = 0
        self.context_rows = 0

    def _decode(self, row):
        result = super()._decode(row)
        if result is not None:
            if "message" in result and "semantic_model" not in result:
                self.metadata_rows += 1
            elif "semantic_model" not in result:
                self.context_rows += 1
        return result


@pytest.fixture
def reader(sql_store):
    principal = Principal(
        id="reader", tenant_id="tenant", issuer="https://synthetic.test",
        audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )
    auth = AuthorizationService(InMemoryAuthorizationRepository())
    auth.grant(RoleAssignment(principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.PROJECT, resource_id="project"))
    sql_store.reads = CountingCursor(sql_store.connection)
    sql_store.quota = []
    sql_store.consume_api_request = sql_store.quota.append
    return AuthoringReadService(store=sql_store, authorization=auth), principal, auth


def test_page_reads_51_metadata_rows_and_bounded_context_without_ir(reader, sql_store):
    service, principal, _ = reader
    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as canonical:
        page = service.list_versions_page(principal, "project")
    assert canonical.call_count == sql_store.reads.ir_rows == 0
    assert sql_store.reads.metadata_rows == 51
    assert sql_store.reads.context_rows <= 3
    assert len(page["versions"]) == 50
    assert page["anchor"] == {"id": "v1000", "version_number": 1000}
    assert page["published_version"] == 1 and page["published_version_id"] == "v1"
    assert page["versions"][-1]["id"] == "v951"
    assert page["has_more"] and page["next_cursor"]
    assert HistoryCursor.decode(page["next_cursor"], "tenant", "project").before_number == 951
    assert sql_store.quota == ["tenant"]
    statements = " ".join(sql_store.reads.statements).lower()
    for forbidden in ("count(", "offset", "semantic_model", "datasets", "render_plan", "runtime_results"):
        assert forbidden not in statements


def test_traversal_gaps_equal_timestamps_append_and_live_publication(reader, sql_store):
    service, principal, _ = reader
    sql_store.connection.execute("DELETE FROM versions WHERE version_number IN (3, 25, 811)")
    sql_store.connection.execute("UPDATE versions SET created_at='2026-01-01'")
    first = service.list_versions_page(principal, "project")
    sql_store.connection.execute("""INSERT INTO versions SELECT tenant_id, project_id, 'new',
        1001, checksum, semantic_model, presentation_ir, interaction_ir,
        id, created_by, message, created_at FROM versions WHERE id='v1000'""")
    sql_store.connection.execute("UPDATE projects SET published_version=1001")
    seen = [v["version_number"] for v in first["versions"]]
    cursor = first["next_cursor"]
    while cursor:
        page = service.list_versions_page(principal, "project", cursor=cursor)
        assert page["anchor"] == first["anchor"]
        assert page["published_version_id"] == "new" and page["published_version"] == 1001
        seen.extend(v["version_number"] for v in page["versions"])
        cursor = page["next_cursor"]
    assert seen == [n for n in range(1000, 0, -1) if n not in (3, 25, 811)]
    assert service.list_versions_page(principal, "project")["anchor"]["id"] == "new"


@pytest.mark.parametrize("limit", [0, -1, 101, True, False, 1.5, 50.0, "50", None])
def test_limits_are_strict_and_fail_before_content_io(reader, sql_store, limit):
    service, principal, _ = reader
    with pytest.raises(ValueError):
        service.list_versions_page(principal, "project", limit=limit)
    assert sql_store.reads.statements == []


def _cursor_payload(**updates):
    payload = dict(tenant_id="tenant", project_id="project", anchor_id="v1000",
                   anchor_number=1000, before_number=951)
    payload.update(updates)
    return "v1." + base64.urlsafe_b64encode(json.dumps(payload).encode()).decode().rstrip("=")


@pytest.mark.parametrize("cursor", [
    "", "invalid", "v2.e30", "v1.!!!!", "v1." + "a" * 4096,
    _cursor_payload(tenant_id="foreign"), _cursor_payload(project_id="foreign"),
    _cursor_payload(anchor_number=True), _cursor_payload(before_number=1.5),
    _cursor_payload(before_number=1001), _cursor_payload(anchor_number=2147483648),
    _cursor_payload(before_number=0), _cursor_payload(extra="no"),
])
def test_malformed_or_mixed_scope_cursor_rejected_without_content_io(reader, sql_store, cursor):
    service, principal, _ = reader
    with pytest.raises(ValueError):
        service.list_versions_page(principal, "project", cursor=cursor)
    assert sql_store.reads.statements == []


def test_missing_or_mismatched_anchor_requires_restart(reader, sql_store):
    service, principal, _ = reader
    for cursor in (_cursor_payload(anchor_id="v999"), _cursor_payload(anchor_id="missing")):
        with pytest.raises(AuthoringReadError, match="restart") as error:
            service.list_versions_page(principal, "project", cursor=cursor)
        assert error.value.status_code == 409
    cursor = service.list_versions_page(principal, "project")["next_cursor"]
    sql_store.connection.execute("DELETE FROM versions WHERE id='v1000'")
    with pytest.raises(AuthoringReadError, match="restart"):
        service.list_versions_page(principal, "project", cursor=cursor)


def test_empty_project_returns_empty_page(reader, sql_store):
    service, principal, _ = reader
    sql_store.connection.execute("DELETE FROM versions")
    sql_store.connection.execute("UPDATE projects SET published_version=NULL")
    page = service.list_versions_page(principal, "project")
    assert page == dict(schema_version="1.0", project_id="project", anchor=None,
                        published_version=None, published_version_id=None,
                        versions=[], has_more=False, next_cursor=None)


@pytest.mark.parametrize("limit", [1, 100])
def test_page_boundary_sentinel_and_missing_project(reader, sql_store, limit):
    service, principal, _ = reader
    page = service.list_versions_page(principal, "project", limit=limit)
    assert len(page["versions"]) == limit
    assert sql_store.reads.metadata_rows == limit + 1
    sql_store.connection.execute("DELETE FROM projects")
    with pytest.raises(ResourceNotFoundError):
        service.list_versions_page(principal, "project")


def test_cursor_anchor_requires_real_tenant_project_ownership(reader, sql_store):
    service, principal, _ = reader
    for tenant, project in (("foreign", "project"), ("tenant", "foreign")):
        sql_store.connection.execute("""INSERT INTO versions
            SELECT ?, ?, 'foreign-anchor', 2000, checksum, semantic_model, presentation_ir,
            interaction_ir, parent_version_id, created_by, message, created_at
            FROM versions WHERE id='v1000'""", (tenant, project))
    assert service.list_versions_page(principal, "project")["anchor"]["id"] == "v1000"
    with pytest.raises(AuthoringReadError) as error:
        service.list_versions_page(principal, "project", cursor=_cursor_payload(
            anchor_id="foreign-anchor", anchor_number=2000, before_number=1500,
        ))
    assert error.value.error_code == "AUTHORING_HISTORY_RESTART_REQUIRED"
    with pytest.raises(ResourceNotFoundError):
        service.get_authoring_version(principal, "project", "foreign-anchor")


@pytest.mark.parametrize("payload", [
    b'[]', b'{}', b'{"tenant_id":"tenant","tenant_id":"tenant"}',
    json.dumps(dict(tenant_id="tenant", project_id="project", anchor_id=None,
                    anchor_number=1000, before_number=951)).encode(),
])
def test_cursor_rejects_wrong_shape_missing_duplicate_and_null_fields(payload):
    encoded = "v1." + base64.urlsafe_b64encode(payload).decode().rstrip("=")
    with pytest.raises(ValueError):
        HistoryCursor.decode(encoded, "tenant", "project")


def test_dangling_publication_fails_explicitly_without_promoting_head(reader, sql_store):
    service, principal, _ = reader
    sql_store.connection.execute("UPDATE projects SET published_version=1001")
    with pytest.raises(AuthoringReadError) as error:
        service.list_versions_page(principal, "project")
    assert error.value.error_code == "AUTHORING_PUBLICATION_INVALID"
    assert sql_store.reads.ir_rows == 0


def test_detail_reads_one_ir_and_canonicalizes_once(reader, sql_store):
    service, principal, _ = reader
    with patch.object(pg, "_publication_ir_payload", wraps=pg._publication_ir_payload) as canonical:
        result = service.get_authoring_version(principal, "project", "v17")
    assert canonical.call_count == sql_store.reads.ir_rows == 1
    assert result["version"]["id"] == "v17"
    assert result["version"]["semantic"]["name"] == "model-17"
    assert sql_store.quota == ["tenant"]
    sql = sql_store.reads.statements[-1]
    assert "tenant_id=%s AND project_id=%s AND id=%s" in sql
    assert all(key not in sql for key in ("datasets", "render_plan", "runtime_results"))


@pytest.mark.parametrize("assignment", ["semantic_model='{}'", "interaction_ir=NULL", "checksum='corrupt'"])
def test_corrupt_history_lists_metadata_but_detail_fails_closed(reader, sql_store, assignment):
    service, principal, _ = reader
    sql_store.connection.execute(f"UPDATE versions SET {assignment} WHERE id='v999'")
    assert service.list_versions_page(principal, "project")["versions"][1]["id"] == "v999"
    with pytest.raises(AuthoringReadError) as error:
        service.get_authoring_version(principal, "project", "v999")
    assert error.value.error_code == "AUTHORING_VERSION_INVALID"


def test_exact_version_grant_cannot_list_or_read_siblings(reader, sql_store):
    service, principal, auth = reader
    auth.revoke(principal_id=principal.id, tenant_id="tenant",
                scope=ResourceScope.PROJECT, resource_id="project")
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.VERSION, resource_id="v17"))
    assert service.get_authoring_version(principal, "project", "v17")["version"]["id"] == "v17"
    before = len(sql_store.reads.statements)
    with pytest.raises(AccessDeniedError):
        service.list_versions_page(principal, "project")
    with pytest.raises(AccessDeniedError):
        service.get_authoring_version(principal, "project", "v18")
    assert len(sql_store.reads.statements) == before
    with pytest.raises(ResourceNotFoundError):
        service.get_authoring_version(principal, "wrong-project", "v17")


def test_organization_inherits_and_other_tenant_cannot_read(reader, sql_store):
    service, principal, auth = reader
    auth.revoke(principal_id=principal.id, tenant_id="tenant",
                scope=ResourceScope.PROJECT, resource_id="project")
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.ORGANIZATION, resource_id="tenant"))
    assert service.list_versions_page(principal, "project")["versions"]
    assert service.get_authoring_version(principal, "project", "v1")["version"]["id"] == "v1"
    foreign = principal.model_copy(update={"tenant_id": "other"})
    with pytest.raises(AccessDeniedError):
        service.list_versions_page(foreign, "project")


@pytest.mark.parametrize("detail", [False, True])
def test_scope_expiry_and_revocation_during_io(reader, sql_store, monkeypatch, detail):
    service, principal, auth = reader
    def read(subject):
        return (service.get_authoring_version(subject, "project", "v1") if detail
                else service.list_versions_page(subject, "project"))
    for subject in (
        principal.model_copy(update={"scopes": frozenset()}),
        principal.model_copy(update={"expires_at": datetime.now(UTC) - timedelta(seconds=1)}),
    ):
        with pytest.raises(AccessDeniedError):
            read(subject)
    assert sql_store.reads.statements == []
    method = "get_authoring_version_detail" if detail else "list_authoring_version_metadata"
    original = getattr(sql_store, method)
    def revoke(*args, **kwargs):
        result = original(*args, **kwargs)
        auth.revoke(principal_id=principal.id, tenant_id="tenant",
                    scope=ResourceScope.PROJECT, resource_id="project")
        return result
    monkeypatch.setattr(sql_store, method, revoke)
    with pytest.raises(AccessDeniedError):
        read(principal)
    assert sql_store.quota == ["tenant"]


@pytest.mark.parametrize("detail", [False, True])
def test_expiry_during_io_is_rechecked_without_charging_quota_again(reader, sql_store, monkeypatch, detail):
    from apps.dataviz_service import authoring_read as module
    service, principal, _ = reader
    method = "get_authoring_version_detail" if detail else "list_authoring_version_metadata"
    original = getattr(sql_store, method)
    class ExpiredClock(datetime):
        @classmethod
        def now(cls, tz=None):
            return principal.expires_at + timedelta(seconds=1)
    def expire(*args, **kwargs):
        result = original(*args, **kwargs)
        monkeypatch.setattr(module, "datetime", ExpiredClock)
        return result
    monkeypatch.setattr(sql_store, method, expire)
    with pytest.raises(AccessDeniedError, match="expired"):
        if detail:
            service.get_authoring_version(principal, "project", "v1")
        else:
            service.list_versions_page(principal, "project")
    assert sql_store.quota == ["tenant"]


def make_history_adapter(*, message="", count=80):
    connection = sqlite3.connect(":memory:", check_same_thread=False)
    connection.row_factory = sqlite3.Row
    connection.execute("""CREATE TABLE projects (tenant_id TEXT, id TEXT, published_version INTEGER,
        PRIMARY KEY (tenant_id, id))""")
    connection.execute("""CREATE TABLE versions (tenant_id TEXT, project_id TEXT, id TEXT,
        version_number INTEGER, checksum TEXT, semantic_model TEXT, presentation_ir TEXT,
        interaction_ir TEXT, parent_version_id TEXT, created_by TEXT, message TEXT, created_at TEXT,
        UNIQUE (tenant_id, project_id, version_number))""")
    connection.execute("INSERT INTO projects VALUES ('tenant', 'project', 1)")
    for number in range(1, count + 1):
        row = version(number, number)
        connection.execute("INSERT INTO versions VALUES (?,?,?,?,?,?,?,?,?,?,?,?)", (
            "tenant", "project", row["id"], number, row["checksum"],
            json.dumps(row["semantic_model"]), json.dumps(row["presentation_ir"]),
            json.dumps(row["interaction_ir"]), None, "author", message,
            row["created_at"].isoformat(),
        ))
    store = SQLStore(connection)
    store.quota = []
    store.consume_api_request = store.quota.append
    principal = Principal(id="reader", tenant_id="tenant", issuer="https://synthetic.test",
                          audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ}),
                          expires_at=datetime.now(UTC) + timedelta(hours=1))
    auth = AuthorizationService(InMemoryAuthorizationRepository())
    auth.grant(RoleAssignment(principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.PROJECT, resource_id="project"))
    return DataVizMCPAdapter(principal=principal, store=store, authorization=auth,
                             knowledge=None, knowledge_repository=None, connector_registry=lambda: {})


def test_new_api_requires_capabilities_without_legacy_fallback(reader, sql_store, monkeypatch):
    service, principal, _ = reader
    monkeypatch.setattr(sql_store, "get_authoring_history_context", None)
    monkeypatch.setattr(sql_store, "get_authoring_version_detail", None)
    for call in (lambda: service.list_versions_page(principal, "project"),
                 lambda: service.get_authoring_version(principal, "project", "v1")):
        with pytest.raises(AuthoringReadError) as error:
            call()
        assert error.value.error_code == "AUTHORING_READ_UNAVAILABLE"
    assert sql_store.reads.statements == []


def test_mcp_rechecks_after_budget_sizing_and_only_charges_once(monkeypatch):
    adapter = make_history_adapter(message="界" * 400)
    try:
        page = adapter.call("list_versions_page", project_id="project", limit=50)
        assert 0 < len(page["versions"]) < 50
        selector = HistoryCursor.decode(page["next_cursor"], "tenant", "project")
        assert selector.before_number == page["versions"][-1]["version_number"]
        assert adapter._store.quota == ["tenant"]
        from apps.dataviz_service.mcp import adapter as module
        original = module._sdk_result_fits
        def revoke(candidate):
            adapter._authorization.revoke(principal_id="reader", tenant_id="tenant",
                                         scope=ResourceScope.PROJECT, resource_id="project")
            return original(candidate)
        monkeypatch.setattr(module, "_sdk_result_fits", revoke)
        with pytest.raises(MCPToolError) as error:
            adapter.call("list_versions_page", project_id="project")
        assert error.value.error_code == "MCP_ACCESS_DENIED"
    finally:
        adapter._store.connection.close()


@pytest.mark.parametrize("tool,code", [("list_versions_page", "MCP_HISTORY_TOO_LARGE"),
                                      ("get_authoring_version", "MCP_VERSION_TOO_LARGE")])
def test_mcp_never_truncates_one_oversized_row_or_detail(tool, code):
    adapter = make_history_adapter(message="界" * 20_000, count=1)
    try:
        args = {"project_id": "project"}
        if tool == "get_authoring_version":
            args["version_id"] = "v1"
        with pytest.raises(MCPToolError) as error:
            adapter.call(tool, **args)
        assert error.value.error_code == code
    finally:
        adapter._store.connection.close()


def _runtime_app(adapter):
    store = SimpleNamespace(
        authorization_grants=adapter._authorization._repository.authorization_grants,
        consume_api_request=adapter._store.consume_api_request,
        get_authoring_history_context=adapter._store.get_authoring_history_context,
        list_authoring_version_metadata=adapter._store.list_authoring_version_metadata,
        get_authoring_version_detail=adapter._store.get_authoring_version_detail,
    )
    verifier = SimpleNamespace(verify=lambda _: adapter.principal)
    return create_app(store=store, verifier=verifier, allowed_origins=("https://synthetic.test",),
                      allowed_hosts=("testserver",))


def test_http_pages_detail_private_errors_and_exact_grant():
    adapter = make_history_adapter()
    async def exercise():
        async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=_runtime_app(adapter)),
                                     base_url="http://testserver") as client:
            path = "/api/projects/project/authoring/versions"
            headers = {"Authorization": "Bearer synthetic"}
            first = await client.get(path, headers=headers)
            assert first.status_code == 200
            page = first.json()
            assert len(page["versions"]) == 50 and page["published_version_id"] == "v1"
            second = await client.get(path, params={"cursor": page["next_cursor"]}, headers=headers)
            assert second.status_code == 200 and len(second.json()["versions"]) == 30
            detail = await client.get(path + "/v17", headers=headers)
            assert detail.json()["version"]["semantic"]["name"] == "model-17"
            for query in ("limit=true", "limit=1.5", "limit=0", "limit=101", "limit=2&limit=3",
                          "cursor=invalid", "cursor=", "unexpected=x"):
                invalid = await client.get(path + "?" + query, headers=headers)
                assert invalid.status_code == 400
                assert invalid.headers["cache-control"] == "private, no-store"
            missing = await client.get(path + "/missing", headers=headers)
            assert missing.status_code == 404 and "missing" not in missing.text
            anonymous = await client.get(path)
            assert anonymous.status_code == 401
            for response in (first, second, detail, missing, anonymous):
                assert response.headers["cache-control"] == "private, no-store"
                assert "Authorization" in response.headers["vary"].split(", ")
            adapter._authorization.revoke(principal_id="reader", tenant_id="tenant",
                                          scope=ResourceScope.PROJECT, resource_id="project")
            adapter._authorization.grant(RoleAssignment(
                principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
                scope=ResourceScope.VERSION, resource_id="v17",
            ))
            assert (await client.get(path + "/v17", headers=headers)).status_code == 200
            assert (await client.get(path, headers=headers)).status_code == 403
            assert (await client.get(path + "/v18", headers=headers)).status_code == 403
            adapter._store.connection.execute("UPDATE versions SET semantic_model='{}' WHERE id='v17'")
            corrupt = await client.get(path + "/v17", headers=headers)
            assert corrupt.status_code == 409 and corrupt.json() == {"error": "AUTHORING_VERSION_INVALID"}
    try:
        asyncio.run(exercise())
    finally:
        adapter._store.connection.close()


@pytest.mark.parametrize("detail", [False, True])
def test_http_revocation_after_read_and_after_serialization_suppresses_payload(monkeypatch, detail):
    from apps.dataviz_service.server import JsonModelEncoder
    adapter = make_history_adapter(count=2)
    original_encoder = JsonModelEncoder.encode
    def revoke(value):
        payload = original_encoder(value)
        adapter._authorization.revoke(principal_id="reader", tenant_id="tenant",
                                     scope=ResourceScope.PROJECT, resource_id="project")
        return payload
    async def exercise():
        async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=_runtime_app(adapter)),
                                     base_url="http://testserver") as client:
            path = "/api/projects/project/authoring/versions" + ("/v1" if detail else "")
            response = await client.get(path, headers={"Authorization": "Bearer synthetic"})
            assert response.status_code == 403
            assert response.json() == {"error": "ACCESS_DENIED"}
            assert response.headers["cache-control"] == "private, no-store"
            assert adapter._store.quota == ["tenant"]
    monkeypatch.setattr(JsonModelEncoder, "encode", revoke)
    try:
        asyncio.run(exercise())
    finally:
        adapter._store.connection.close()


def _assert_sdk_wire_bound(result):
    wire = json.dumps(result.model_dump(mode="json", by_alias=True, exclude_none=True),
                      ensure_ascii=True).encode("utf-8")
    assert len(wire) <= 65_536
    assert json.loads(result.content[0].text) == result.structured_content

async def _exercise_official_history_client(client):
    listed = await client.list_tools()
    tools = {tool.name: tool for tool in listed.tools}
    page_tool = tools["list_versions_page"]
    assert page_tool.annotations.read_only_hint is True
    assert page_tool.input_schema["additionalProperties"] is False
    assert set(page_tool.input_schema["properties"]) == {"project_id", "limit", "cursor"}
    assert page_tool.input_schema["properties"]["limit"]["maximum"] == 100
    assert page_tool.input_schema["properties"]["limit"]["default"] == 50
    assert tools["get_authoring_version"].input_schema["required"] == ["project_id", "version_id"]
    first = await client.call_tool("list_versions_page", {"project_id": "project"})
    assert not first.is_error
    _assert_sdk_wire_bound(first)
    page = first.structured_content
    assert 0 < len(page["versions"]) < 50
    assert page["published_version_id"] == "v1"
    second = await client.call_tool("list_versions_page", {
        "project_id": "project", "cursor": page["next_cursor"],
    })
    assert not second.is_error
    _assert_sdk_wire_bound(second)
    assert second.structured_content["versions"][0]["version_number"] == page["versions"][-1]["version_number"] - 1
    detail = await client.call_tool("get_authoring_version", {"project_id": "project", "version_id": "v17"})
    assert not detail.is_error and detail.structured_content["version"]["id"] == "v17"
    _assert_sdk_wire_bound(detail)
    for args in ({"limit": True}, {"limit": 1.5}, {"limit": 101}, {"cursor": "invalid"},
                 {"cursor": "a" * 4097}, {"tenant_id": "foreign"}):
        result = await client.call_tool("list_versions_page", {"project_id": "project", **args})
        assert result.is_error
    denied = await client.call_tool("list_versions_page", {"project_id": "foreign"})
    assert denied.is_error and "MCP_ACCESS_DENIED" in denied.content[0].text
    missing = await client.call_tool("get_authoring_version", {"project_id": "project", "version_id": "missing"})
    assert missing.is_error and "MCP_RESOURCE_UNAVAILABLE" in missing.content[0].text


def test_official_oversized_metadata_and_detail_are_small_explicit_errors():
    adapter = make_history_adapter(message="界" * 20000, count=1)
    async def exercise():
        app = build_http_app(verifier=SimpleNamespace(verify=lambda _: adapter.principal),
                             adapter_factory=lambda _: adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                         headers={"Authorization": "Bearer synthetic"}) as http:
                async with streamable_http_client("http://testserver/mcp", http_client=http) as streams:
                    async with ClientSession(*streams) as client:
                        await client.initialize()
                        for name, args, error_code in (
                            ("list_versions_page", {"project_id": "project"}, "MCP_HISTORY_TOO_LARGE"),
                            ("get_authoring_version", {"project_id": "project", "version_id": "v1"},
                             "MCP_VERSION_TOO_LARGE"),
                        ):
                            result = await client.call_tool(name, args)
                            assert result.is_error and error_code in result.content[0].text
                            assert result.structured_content is None
                            assert len(result.model_dump_json(by_alias=True).encode()) < 1000
    try:
        asyncio.run(exercise())
    finally:
        adapter._store.connection.close()


def test_official_inprocess_http_history_schema_page_detail_errors_and_wire_budget():
    adapter = make_history_adapter(message="界" * 400)
    async def exercise():
        app = build_http_app(verifier=SimpleNamespace(verify=lambda _: adapter.principal),
                             adapter_factory=lambda _: adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                         headers={"Authorization": "Bearer synthetic"}) as http:
                async with streamable_http_client("http://testserver/mcp", http_client=http) as streams:
                    async with ClientSession(*streams) as client:
                        await client.initialize()
                        await _exercise_official_history_client(client)
    try:
        asyncio.run(exercise())
    finally:
        adapter._store.connection.close()


@pytest.mark.parametrize("tool", ["list_versions_page", "get_authoring_version"])
def test_official_mcp_revocation_during_sdk_conversion_suppresses_result(monkeypatch, tool):
    from mcp.server.mcpserver.utilities import func_metadata

    adapter = make_history_adapter(count=2)
    original = func_metadata._convert_to_content

    def revoke(value):
        if isinstance(value, dict) and value.get("project_id") == "project":
            adapter._authorization.revoke(principal_id="reader", tenant_id="tenant",
                                         scope=ResourceScope.PROJECT, resource_id="project")
        return original(value)

    monkeypatch.setattr(func_metadata, "_convert_to_content", revoke)

    async def exercise():
        app = build_http_app(verifier=SimpleNamespace(verify=lambda _: adapter.principal),
                             adapter_factory=lambda _: adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                         headers={"Authorization": "Bearer synthetic"}) as http:
                async with streamable_http_client("http://testserver/mcp", http_client=http) as streams:
                    async with ClientSession(*streams) as client:
                        await client.initialize()
                        args = {"project_id": "project"}
                        if tool == "get_authoring_version":
                            args["version_id"] = "v1"
                        result = await client.call_tool(tool, args)
                        assert result.is_error
                        assert result.structured_content is None
                        assert "MCP_ACCESS_DENIED" in result.content[0].text
    try:
        asyncio.run(exercise())
    finally:
        adapter._store.connection.close()


@pytest.mark.parametrize("mode", ["revoked", "expired"])
@pytest.mark.parametrize(("tool", "args_factory"), [
    ("analysis_context", lambda: {"project_id": "project"}),
    ("analysis_query", lambda: {"project_id": "project", "query": sum_query().to_dict()}),
    ("knowledge_search", lambda: {"project_id": "project", "search": "confidential"}),
])
def test_official_mcp_analysis_delivery_denial_during_sdk_conversion(monkeypatch, tool, args_factory, mode):
    from mcp.server.mcpserver.utilities import func_metadata

    from apps.dataviz_service.analysis.service import AnalysisService

    store = FixtureStore()
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.PROJECT, resource_id="project"))
    adapter = DataVizMCPAdapter(
        principal=Principal(id="reader", tenant_id="tenant", issuer="https://synthetic.test",
                            audiences=frozenset({"dataviz"}), scopes=frozenset({Scope.READ}),
                            expires_at=datetime.now(UTC) + timedelta(hours=1)),
        store=store, authorization=auth,
        knowledge=None, knowledge_repository=None, connector_registry=lambda: {},
        analysis=AnalysisService(authorization=auth, store=store),
        knowledge_search=lambda principal, project_id, search, limit: {
            "project_id": project_id, "search": search,
            "items": [{"id": "doc-1", "content": "RESTRICTED BUSINESS RULE"}]},
    )
    original = func_metadata._convert_to_content

    fired = [False]

    def tamper(value):
        if not fired[0]:
            fired[0] = True
            if mode == "revoked":
                auth.revoke(principal_id="reader", tenant_id="tenant",
                            scope=ResourceScope.PROJECT, resource_id="project")
            else:
                adapter._principal = adapter._principal.model_copy(
                    update={"expires_at": datetime.now(UTC) - timedelta(seconds=1)})
        return original(value)

    monkeypatch.setattr(func_metadata, "_convert_to_content", tamper)

    async def exercise():
        app = build_http_app(verifier=SimpleNamespace(verify=lambda _: adapter.principal),
                             adapter_factory=lambda _: adapter, allowed_hosts=("testserver",))
        async with app.app.router.lifespan_context(app.app):
            async with httpx2.AsyncClient(transport=httpx2.ASGITransport(app=app),
                                         headers={"Authorization": "Bearer synthetic"}) as http:
                async with streamable_http_client("http://testserver/mcp", http_client=http) as streams:
                    async with ClientSession(*streams) as client:
                        await client.initialize()
                        result = await client.call_tool(tool, args_factory())
                        assert result.is_error
                        assert result.structured_content is None
                        assert "MCP_ACCESS_DENIED" in result.content[0].text
    asyncio.run(exercise())


@pytest.mark.parametrize("detail", [False, True])
def test_history_expiry_inside_final_rbac_lookup_is_denied(reader, sql_store, monkeypatch, detail):
    from apps.dataviz_service import authoring_read

    service, principal, auth = reader
    clock = {"now": datetime.now(UTC), "calls": 0}
    original = auth._repository.authorization_grants

    class Clock:
        @classmethod
        def now(cls, tz):
            return clock["now"]

    def grants(*args, **kwargs):
        clock["calls"] += 1
        result = original(*args, **kwargs)
        if clock["calls"] == 2:
            clock["now"] = principal.expires_at + timedelta(seconds=1)
        return result

    monkeypatch.setattr(authoring_read, "datetime", Clock)
    monkeypatch.setattr(auth._repository, "authorization_grants", grants)
    with pytest.raises(AccessDeniedError):
        if detail:
            service.get_authoring_version(principal, "project", "v1")
        else:
            service.list_versions_page(principal, "project")
