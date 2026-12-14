from __future__ import annotations

import asyncio
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

import pytest
from mcp.client import Client
from mcp.client.stdio import StdioServerParameters
from mcp.shared.exceptions import MCPError
from mcp.types import METHOD_NOT_FOUND

from apps.dataviz_service.mcp.adapter import MCP_TOOL_NAMES
from apps.dataviz_service.mcp.stdio import MCP_SERVER_VERSION, MCPSettings, build_server


class DummyAdapter:

    def call(self, name: str, /, **kwargs: Any) -> dict[str, Any]:
        return {"tool": name, "arguments": kwargs}

    def authorize_read_delivery(self, project_id: str, version_id: str | None = None) -> None:
        pass


def test_generated_mcp_schemas_expose_no_caller_identity_or_privileged_tools() -> None:
    async def inspect() -> list[Any]:
        return await build_server(DummyAdapter()).list_tools()

    tools = asyncio.run(inspect())
    assert {tool.name for tool in tools} == MCP_TOOL_NAMES
    forbidden_args = {
        "tenant_id",
        "organization_id",
        "actor",
        "author",
        "approver",
        "approver_id",
        "role",
        "roles",
        "scope",
        "scopes",
        "capability",
        "capabilities",
    }
    forbidden_names = {
        "approve_proposal",
        "apply_proposal",
        "publish",
        "activate_publication",
        "rollback",
        "execute_sql",
        "execute_python",
        "get_credentials",
        "grant_role",
        "revoke_role",
    }
    assert not ({tool.name for tool in tools} & forbidden_names)
    for tool in tools:
        assert re.fullmatch(r"[A-Za-z0-9_-]+", tool.name)
        assert tool.title
        assert tool.input_schema.get("type") == "object", tool.name
        assert not ({"oneOf", "anyOf", "allOf"} & set(tool.input_schema)), tool.name
        properties = set((tool.input_schema.get("properties") or {}).keys())
        assert not (properties & forbidden_args), (tool.name, properties & forbidden_args)
        assert tool.annotations is not None
        assert tool.annotations.open_world_hint is False
        assert tool.annotations.destructive_hint is False
        if tool.name in {"request_authoring_proposal", "analysis_propose_dashboard"}:
            assert tool.annotations.read_only_hint is False
            assert tool.annotations.idempotent_hint is False
        else:
            assert tool.annotations.read_only_hint is True
            expected_idempotent = tool.name not in {
                "analysis_query", "analysis_replay", "analysis_answer",
            }
            assert tool.annotations.idempotent_hint is expected_idempotent
        assert tool.output_schema is not None
        assert tool.output_schema.get("type") == "object", tool.name
        for prop_name, prop_meta in (tool.input_schema.get("properties") or {}).items():
            assert prop_meta.get("description"), f"Tool {tool.name} property {prop_name} missing description"


def test_official_sdk_stdio_transport_contract_capabilities_and_error_semantics() -> None:
    repo = Path(__file__).resolve().parents[3]
    code = (
        "from apps.dataviz_service.mcp.adapter import MCPToolError\n"
        "from apps.dataviz_service.mcp.stdio import build_server\n"
        "class A:\n"
        "    def call(self, name, /, **kwargs):\n"
        "        if kwargs.get('project_id') == 'denied':\n"
        "            raise MCPToolError('Access denied.', 'MCP_ACCESS_DENIED', 403)\n"
        "        return {'tool': name, 'project_id': kwargs.get('project_id')}\n"
        "    def authorize_read_delivery(self, project_id, version_id=None):\n"
        "        pass\n"
        "build_server(A()).run(transport='stdio')\n"
    )

    async def exercise() -> None:
        params = StdioServerParameters(
            command=sys.executable,
            args=["-c", code],
            cwd=repo,
            env=dict(os.environ),
        )
        async with Client(params) as client:
            assert client.server_info is not None
            assert client.server_info.name == "dataviz"
            assert client.server_info.title == "DataVIZ"
            assert client.server_info.version == MCP_SERVER_VERSION
            listed = await client.list_tools()
            assert {tool.name for tool in listed.tools} == MCP_TOOL_NAMES
            assert all(tool.input_schema.get("additionalProperties") is False for tool in listed.tools)
            result = await client.call_tool(
                "inspect_project",
                {"project_id": "project-a"},
                meta={"sessionID": "opencode-v2-session"},
            )
            assert result.is_error is False
            assert result.structured_content == {
                "tool": "inspect_project",
                "project_id": "project-a",
            }
            named = await client.call_tool("inspect_semantic_element", {
                "project_id": "project-a", "target": "metric", "name": "Visible total",
            })
            assert not named.is_error
            assert named.structured_content["tool"] == "inspect_semantic_element"
            for extra in ("tenant_id", "acknowledge_high_cost", "unexpected"):
                rejected = await client.call_tool(
                    "inspect_project", {"project_id": "project-a", extra: "private-value"},
                )
                assert rejected.is_error
                assert "MCP_INVALID_ARGUMENT" in rejected.content[0].text
                assert "private-value" not in rejected.content[0].text
            assert client.instructions is not None
            assert "human approval" in client.instructions
            assert "free-form SQL" in client.instructions
            capabilities = client.server_capabilities
            assert capabilities.prompts is None
            assert capabilities.resources is None
            assert capabilities.tools is not None
            assert capabilities.tools.list_changed is False
            annotations = {tool.name: tool.annotations for tool in listed.tools}
            assert annotations["inspect_project"].read_only_hint is True
            assert annotations["inspect_project"].idempotent_hint is True
            assert annotations["request_authoring_proposal"].read_only_hint is False
            assert annotations["request_authoring_proposal"].idempotent_hint is False
            denied = await client.call_tool("inspect_project", {"project_id": "denied"})
            assert denied.is_error is True
            assert denied.structured_content is None
            assert denied.content[0].type == "text"
            assert "MCP_ACCESS_DENIED" in denied.content[0].text
            assert "Traceback" not in denied.content[0].text
            with pytest.raises(MCPError) as protocol_error:
                await client.call_tool("not_a_registered_tool", {})
            assert protocol_error.value.code == METHOD_NOT_FOUND

    asyncio.run(exercise())


def test_mcp_settings_repr_never_exposes_database_or_bearer_secret() -> None:
    settings = MCPSettings(
        database_url="postgresql://user:db-secret@db.invalid/dataviz",
        jwks_by_issuer={"https://issuer.example": {"keys": []}},
        audiences=("dataviz",),
        oidc_token="bearer-top-secret",
    )

    rendered = repr(settings)
    assert "db-secret" not in rendered
    assert "bearer-top-secret" not in rendered
    assert "jwks_by_issuer" in rendered


def test_mcp_settings_require_a_process_oidc_token(monkeypatch: Any) -> None:
    for name in (
        "DATAVIZ_DATABASE_URL",
        "DATAVIZ_DATABASE_URL_FILE",
        "DATAVIZ_JWKS_JSON",
        "DATAVIZ_JWKS_JSON_FILE",
        "DATAVIZ_OIDC_AUDIENCES",
        "DATAVIZ_OIDC_AUDIENCES_FILE",
        "DATAVIZ_MCP_OIDC_TOKEN",
        "DATAVIZ_MCP_OIDC_TOKEN_FILE",
    ):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("DATAVIZ_DATABASE_URL", "postgresql://runtime.invalid/dataviz")
    monkeypatch.setenv("DATAVIZ_JWKS_JSON", '{"https://issuer.example":{"keys":[]}}')
    monkeypatch.setenv("DATAVIZ_OIDC_AUDIENCES", "dataviz")

    try:
        MCPSettings.from_environment()
    except ValueError as exc:
        assert "DATAVIZ_MCP_OIDC_TOKEN" in str(exc)
    else:
        raise AssertionError("MCP settings accepted a missing OIDC token")


def test_mcp_server_instructions_declare_closed_ast_and_human_approval() -> None:
    server = build_server(DummyAdapter())

    instructions = server.instructions
    assert instructions is not None
    lowered = instructions.lower()
    assert "closed set of typed query asts" in lowered
    assert "free-form sql" in lowered and "secrets" in lowered
    assert "provenance" in lowered
    assert "pending proposals awaiting human approval" in lowered
    assert "apply_authoring grant" in lowered
    assert "never publishes, approves, or rolls back" in lowered
    assert "aprobación" not in lowered and "procedencia" not in lowered


def test_official_stdio_client_discovers_canonical_semantics_with_bounded_pages() -> None:
    code = (
        "from apps.dataviz_service.tests.test_mcp_adapter import _discovery_adapter\n"
        "from apps.dataviz_service.mcp.stdio import build_server\n"
        "build_server(_discovery_adapter()).run(transport='stdio')\n"
    )

    async def exercise() -> None:
        params = StdioServerParameters(command=sys.executable, args=["-c", code],
                                       cwd=Path(__file__).resolve().parents[3], env=dict(os.environ))
        async with Client(params) as client:
            catalog = await client.list_tools()
            tool = next(tool for tool in catalog.tools if tool.name == "search_semantic_elements")
            assert tool.annotations.read_only_hint is True
            assert tool.input_schema["properties"]["limit"]["maximum"] == 100
            arguments = {"project_id": "project-a", "target": "field", "search": "revenue", "limit": 7}
            first = await client.call_tool("search_semantic_elements", arguments)
            assert not first.is_error
            page = first.structured_content
            assert page["total"] == 120 and page["next_offset"] == 7
            assert len(page["items"]) == 7
            assert all("expression" not in item for item in page["items"])
            second = await client.call_tool("search_semantic_elements", {
                **arguments, "version_id": page["version_id"], "offset": page["next_offset"],
            })
            assert not second.is_error
            assert second.structured_content["items"][0]["name"] == "Revenue 007"
            invalid = await client.call_tool("search_semantic_elements", {**arguments, "limit": True})
            assert invalid.is_error
            forbidden = await client.call_tool("search_semantic_elements", {**arguments, "tenant_id": "other"})
            assert forbidden.is_error

    asyncio.run(exercise())


def test_discovery_budget_covers_serialized_sdk_content_and_structured_output() -> None:
    code = (
        "from apps.dataviz_service.tests.test_mcp_adapter import _discovery_adapter\n"
        "from apps.dataviz_service.mcp.stdio import build_server\n"
        "names = [f'Field {i:03} ' + '\u754c' * 1000 for i in range(40)]\n"
        "build_server(_discovery_adapter(field_names=names)).run(transport='stdio')\n"
    )

    async def exercise() -> None:
        params = StdioServerParameters(command=sys.executable, args=["-c", code],
                                       cwd=Path(__file__).resolve().parents[3], env=dict(os.environ))
        async with Client(params) as client:
            result = await client.call_tool("search_semantic_elements", {
                "project_id": "project-a", "target": "field", "limit": 100,
            })
            assert not result.is_error
            assert result.structured_content["has_more"]
            assert result.structured_content["items"]
            wire = json.dumps(result.model_dump(mode="json", by_alias=True, exclude_none=True),
                              ensure_ascii=True).encode("utf-8")
            assert len(wire) <= 65_536

    asyncio.run(exercise())

EXPECTED_CANONICAL_SCHEMAS: dict[str, tuple[set[str], set[str]]] = {
    "analysis_query": ({"project_id", "query", "version_id"}, {"project_id", "query"}),
    "analysis_propose_dashboard": (
        {"project_id", "query", "title", "version_id"}, {"project_id", "query", "title"},
    ),
    "analysis_get_snapshot": ({"project_id", "snapshot_id"}, {"project_id", "snapshot_id"}),
    "analysis_replay": ({"project_id", "snapshot_id"}, {"project_id", "snapshot_id"}),
    "analysis_context": ({"project_id", "version_id"}, {"project_id"}),
    "analysis_answer": ({"project_id", "question", "version_id"}, {"project_id", "question"}),
    "knowledge_search": ({"project_id", "search", "limit"}, {"project_id", "search"}),
    "inspect_project": ({"project_id"}, {"project_id"}),
    "inspect_semantic_element": ({"project_id", "target", "name"}, {"project_id", "target", "name"}),
    "search_semantic_elements": (
        {"project_id", "search", "target", "entity", "limit", "offset", "version_id"}, {"project_id"},
    ),
    "list_versions": ({"project_id"}, {"project_id"}),
    "list_versions_page": ({"project_id", "limit", "cursor"}, {"project_id"}),
    "get_authoring_version": ({"project_id", "version_id"}, {"project_id", "version_id"}),
    "knowledge_list_assets": (
        {"project_id", "asset_kind", "limit", "offset"}, {"project_id"},
    ),
    "knowledge_get_asset": ({"project_id", "asset_id"}, {"project_id", "asset_id"}),
    "knowledge_get_metric": ({"project_id", "metric_id"}, {"project_id", "metric_id"}),
    "connector_capabilities": ({"project_id"}, {"project_id"}),
    "validate_operations": (
        {"project_id", "semantic_ops", "presentation_ops", "interaction_ops"}, {"project_id"},
    ),
    "preview_operations": (
        {"project_id", "semantic_ops", "presentation_ops", "interaction_ops"}, {"project_id"},
    ),
    "request_authoring_proposal": (
        {
            "project_id",
            "message",
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
            "expected_base_checksum",
        },
        {"project_id"},
    ),
}


def _listed_tools() -> dict[str, Any]:
    async def inspect() -> list[Any]:
        return await build_server(DummyAdapter()).list_tools()

    return {tool.name: tool for tool in asyncio.run(inspect())}


def test_analysis_query_description_embeds_a_parseable_queryspec_example() -> None:
    description = _listed_tools()["analysis_query"].description
    assert description is not None
    match = re.search(r"\{.*\}", description, re.DOTALL)
    assert match, description
    example = json.loads(match.group(0))
    assert set(example) == {"from_datasource", "select", "group_by", "limit"}
    assert isinstance(example["from_datasource"], str) and example["from_datasource"]
    assert isinstance(example["limit"], int)
    grouping, aggregate = example["select"]
    assert grouping["alias"] and grouping["expression"]["kind"] == "field_ref"
    assert grouping["expression"]["entity"]
    assert aggregate["alias"] and aggregate["expression"]["kind"] == "agg"
    aggregated_field = aggregate["expression"]["children"][0]
    assert aggregated_field["kind"] == "field_ref" and aggregated_field["entity"]
    group_expression = example["group_by"][0]
    assert group_expression["kind"] == "field_ref" and group_expression["entity"]


def test_tool_descriptions_carry_small_model_workflow_hints() -> None:
    tools = _listed_tools()

    query_description = tools["analysis_query"].description or ""
    assert "analysis_context" in query_description
    assert "analysis_get_snapshot" in query_description
    assert "fields/entities" in query_description

    propose = tools["analysis_propose_dashboard"].description or ""
    assert "analysis_context" in propose and "analysis_query" in propose
    assert "apply_authoring" in propose and "stays" in propose and "pending" in propose

    request = tools["request_authoring_proposal"].description or ""
    assert "validate_operations" in request and "preview_operations" in request
    assert "apply_authoring" in request and "pending" in request

    search = tools["knowledge_search"].description or ""
    assert "business rules" in search

    answer = tools["analysis_answer"].description or ""
    assert "knowledge_search" in answer and "evidence ids" in answer


def test_mcp_input_schemas_stay_canonical() -> None:
    tools = _listed_tools()
    assert set(tools) == set(EXPECTED_CANONICAL_SCHEMAS)
    for name, (properties, required) in EXPECTED_CANONICAL_SCHEMAS.items():
        schema = tools[name].input_schema
        assert set(schema.get("properties") or {}) == properties, name
        assert set(schema.get("required") or []) == required, name
