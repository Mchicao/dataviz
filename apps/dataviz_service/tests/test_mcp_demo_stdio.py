from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

from mcp.client import Client
from mcp.client.stdio import StdioServerParameters

from apps.dataviz_service.tests.test_analysis_service import sum_query
from scripts.agents.dataviz_intelligence_mcp_demo import DEMO_TOOLS


def test_synthetic_stdio_uses_real_rls_persistence_knowledge_and_denials(tmp_path):
    root = Path(__file__).resolve().parents[3]
    audit = tmp_path / "calls.jsonl"

    async def exercise():
        parameters = StdioServerParameters(command=sys.executable, args=[
            str(root / "scripts/agents/dataviz_intelligence_mcp_demo.py"), "--audit-log", str(audit),
        ], cwd=root)
        async with Client(parameters) as client:
            catalogue = await client.list_tools()
            assert {tool.name for tool in catalogue.tools} == DEMO_TOOLS
            context = await client.call_tool("analysis_context", {"project_id": "project"})
            assert not context.is_error
            assert context.structured_content["semantic_model"]["entities"][0]["name"] == "orders"
            result = await client.call_tool("analysis_query", {
                "project_id": "project", "query": sum_query().to_dict(),
            })
            assert not result.is_error
            snapshot = result.structured_content
            assert snapshot["rows"] == [{"total": 20}]
            recovered = await client.call_tool("analysis_get_snapshot", {
                "project_id": "project", "snapshot_id": snapshot["snapshot_id"],
            })
            assert recovered.structured_content == snapshot
            replay = await client.call_tool("analysis_replay", {
                "project_id": "project", "snapshot_id": snapshot["snapshot_id"],
            })
            assert not replay.is_error
            assert replay.structured_content["rows"] == snapshot["rows"]
            assert replay.structured_content["snapshot_id"] != snapshot["snapshot_id"]
            search = await client.call_tool("knowledge_search", {"project_id": "project", "search": "CPU"})
            assert not search.is_error
            assert {item["source_id"] for item in search.structured_content["items"]} == {"jira", "dynatrace"}
            denied = await client.call_tool("analysis_context", {"project_id": "forbidden"})
            assert denied.is_error
            assert "MCP_ACCESS_DENIED" in str(denied.content)
            invalid = await client.call_tool("analysis_query", {
                "project_id": "project", "query": {"from_datasource": "orders", "raw_sql": "SELECT 1"},
            })
            assert invalid.is_error
            assert "MCP_INVALID_ARGUMENT" in str(invalid.content)

    asyncio.run(exercise())
    calls = [json.loads(line) for line in audit.read_text(encoding="utf-8").splitlines()]
    assert len(calls) == 7
    assert [call["error_code"] for call in calls if "error_code" in call] == [
        "MCP_ACCESS_DENIED", "MCP_INVALID_ARGUMENT",
    ]
    assert next(call["result"]["rows"] for call in calls if call["tool"] == "analysis_query") == [{"total": 20}]
