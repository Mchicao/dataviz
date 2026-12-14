
from __future__ import annotations

import asyncio
import copy
import hashlib
import json
import os
import sqlite3
import sys
from pathlib import Path
from typing import Any

import pytest
from mcp.client import Client
from mcp.client.stdio import StdioServerParameters
from mcp.types import TextContent

from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import SemanticModel
from scripts.agents.healthcare_mcp_demo import (
    DEMO_TOOLS,
    ENTITY,
    PROJECT_ID,
    _rls_identity_values,
    build_demo_adapter,
    build_model,
    merge_demo_payloads,
)
from scripts.demos.camadas_data import build_camadas_demo
from scripts.demos.healthcare_data import CLINICS, SPECIALTIES, build_healthcare_demo
from scripts.demos.supply_chain_data import build_supply_chain_demo

ROOT = Path(__file__).resolve().parents[3]


def test_multi_source_demo_keeps_views_separate_and_enforces_canonical_rls() -> None:
    baseline = build_healthcare_demo(days=1)
    model = json.loads(json.dumps(build_model(baseline).to_dict()).replace(ENTITY, "ledger"))
    model["entities"].append({**model["entities"][0], "name": "empty_view"})
    rows = [
        {**baseline["rows"][0], "clinic": CLINICS[0], "revenue_clp": 12_000},
        {**baseline["rows"][1], "clinic": CLINICS[1], "revenue_clp": -3_000},
    ]
    payload = {**baseline, "semantic_model": model, "datasets": {"ledger": rows, "empty_view": []},
               "knowledge_documents": [{"id": "balance-definition", "title": "Synthetic balances",
                                         "text": "Synthetic receivables views overlap and must not be added together."}]}

    def balance(source: str) -> dict[str, Any]:
        return {"from_datasource": source, "select": [{"alias": "value", "expression": {
            "kind": "agg", "name": "sum", "children": [{
                "kind": "field_ref", "entity": source, "name": "revenue_clp",
            }],
        }}]}

    with sqlite3.connect(":memory:") as connection:
        network = build_demo_adapter(connection, payload=payload)
        assert network.call("analysis_query", project_id=PROJECT_ID, query=balance("ledger"))["rows"] == [{"value": 9_000}]
        assert network.call("analysis_query", project_id=PROJECT_ID, query=balance("empty_view"))["rows"] == [{"value": None}]
        knowledge = network.call("knowledge_search", project_id=PROJECT_ID, search="receivables")
        assert [item["id"] for item in knowledge["items"]] == ["balance-definition"]
    with sqlite3.connect(":memory:") as connection:
        restricted = build_demo_adapter(connection, payload=payload, clinic=CLINICS[0])
        assert restricted.call("analysis_query", project_id=PROJECT_ID, query=balance("ledger"))["rows"] == [{"value": 12_000}]


def parameters(*args: str) -> StdioServerParameters:
    return StdioServerParameters(
        command=sys.executable, args=[str(ROOT / "scripts/agents/healthcare_mcp_demo.py"), *args],
        cwd=ROOT, env=dict(os.environ),
    )


def field(name: str) -> dict[str, Any]:
    return {"kind": "field_ref", "entity": ENTITY, "name": name}


def query(*metrics: str, group: str | None = None,
          filters: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    selections = [{"expression": {"kind": "measure_ref", "name": name}, "alias": name}
                  for name in metrics]
    return {"from_datasource": ENTITY,
            "select": ([{"expression": field(group), "alias": group}] if group else []) + selections,
            "group_by": [field(group)] if group else [], "filters": filters or []}

async def call(client: Client, name: str, /, **arguments: Any) -> dict[str, Any]:
    result = await client.call_tool(name, {"project_id": PROJECT_ID, **arguments})
    assert not result.is_error, result.content
    assert isinstance(result.structured_content, dict)
    return result.structured_content


def test_stdio_discovery_aggregates_filters_knowledge_and_pending_dashboard(tmp_path: Path) -> None:
    payload = build_healthcare_demo()
    rows = payload["rows"]
    assert payload["kind"] == "synthetic" and len(rows) == 8640
    expected = {
        "capacity": len(rows),
        "scheduled": sum(row["status"] != "available" for row in rows),
        "attended": sum(row["status"] == "attended" for row in rows),
        "cancelled": sum(row["status"] == "cancelled" for row in rows),
        "no_show": sum(row["status"] == "no_show" for row in rows),
        "revenue_clp": sum(row["revenue_clp"] for row in rows),
    }
    audit = tmp_path / "synthetic-audit.jsonl"

    async def exercise() -> None:
        async with Client(parameters("--audit-log", str(audit))) as client:
            tools = await client.list_tools()
            assert {tool.name for tool in tools.tools} == DEMO_TOOLS
            assert all(tool.input_schema["additionalProperties"] is False for tool in tools.tools)
            before = await call(client, "inspect_project")
            context = await call(client, "analysis_context")
            model = context["semantic_model"]
            provenance = json.loads(model["description"])
            assert provenance["kind"] == "synthetic"
            assert provenance["provenance"] == payload["provenance"]
            assert model["entities"][0]["grain"]["fields"] == ["slot_id"]
            assert "expected" not in json.dumps(model)
            fingerprint = context["demo_content_fingerprint"]
            assert set(fingerprint) == {"schema_version", "sha256"}
            columns = [item["name"] for item in model["entities"][0]["fields"]]
            fingerprint_input = {
                "kind": "dataviz-synthetic-demo-content", "schema_version": "1.0.0",
                "semantic_model": model,
                "datasets": {ENTITY: {"columns": columns,
                                      "rows": [[row.get(column) for column in columns] for row in rows]}},
            }
            assert fingerprint == {"schema_version": "1.0.0", "sha256": hashlib.sha256(
                json.dumps(fingerprint_input, ensure_ascii=False, sort_keys=True,
                           separators=(",", ":"), allow_nan=False).encode()
            ).hexdigest()}
            discovered = await call(client, "search_semantic_elements", target="metric", limit=3)
            assert discovered["has_more"] and discovered["next_offset"] == 3
            next_page = await call(client, "search_semantic_elements", target="metric", limit=100,
                                   offset=3, version_id=discovered["version_id"])
            metrics = discovered["items"] + next_page["items"]
            assert set(expected) | {"capacity_utilization", "cancellation_rate", "booking_lead_days"} == {
                metric["name"] for metric in metrics
            }
            definition = next(metric for metric in model["metrics"] if metric["name"] == "cancellation_rate")
            assert "scheduled includes" in definition["description"]
            assert definition["expression"]["op"] == "div"
            inspected = await call(client, "inspect_semantic_element", target="metric", name="cancellation_rate")
            assert inspected["data"] == definition

            snapshot = await call(client, "analysis_query", query=query(*expected))
            assert snapshot["rows"] == [expected]
            assert snapshot["freshness"] == "unknown"
            assert snapshot["version_ref"] == context["version_id"]
            expected_hash = hashlib.sha256(json.dumps(
                {"columns": snapshot["columns"], "rows": snapshot["rows"]},
                ensure_ascii=False, sort_keys=True, separators=(",", ":"),
            ).encode()).hexdigest()
            assert snapshot["evidence"][0]["content_hash"] == expected_hash
            saved = await call(client, "analysis_get_snapshot", snapshot_id=snapshot["snapshot_id"])
            assert saved == snapshot
            replay = await call(client, "analysis_replay", snapshot_id=snapshot["snapshot_id"])
            assert replay["rows"] == [expected]
            assert replay["snapshot_id"] != snapshot["snapshot_id"]
            assert replay["query_hash"] == snapshot["query_hash"]
            assert await call(client, "analysis_get_snapshot", snapshot_id=snapshot["snapshot_id"]) == snapshot

            grouped = await call(client, "analysis_query", query=query("attended", "revenue_clp", group="clinic"))
            assert sorted(grouped["rows"], key=lambda row: row["clinic"]) == [
                {"clinic": clinic, "attended": sum(row["status"] == "attended" for row in rows if row["clinic"] == clinic),
                 "revenue_clp": sum(row["revenue_clp"] for row in rows if row["clinic"] == clinic)}
                for clinic in sorted(CLINICS)
            ]
            cancelled = await call(client, "analysis_query", query=query("cancelled", group="specialty"))
            assert sorted(cancelled["rows"], key=lambda row: row["specialty"]) == [
                {"specialty": specialty, "cancelled": sum(row["status"] == "cancelled" for row in rows if row["specialty"] == specialty)}
                for specialty in sorted(SPECIALTIES)
            ]
            subset = [row for row in rows if row["clinic"] == CLINICS[1]
                      and "2026-02-01" <= row["service_date"] <= "2026-02-28"]
            filtered = await call(client, "analysis_query", query=query("capacity", "attended", "revenue_clp", filters=[
                {"expression": field("clinic"), "op": "eq", "values": [CLINICS[1]]},
                {"expression": field("service_date"), "op": "between", "values": ["2026-02-01", "2026-02-28"]},
            ]))
            assert filtered["rows"] == [{"capacity": len(subset),
                                         "attended": sum(row["status"] == "attended" for row in subset),
                                         "revenue_clp": sum(row["revenue_clp"] for row in subset)}]
            ratios = await call(client, "analysis_query", query=query("cancellation_rate", "capacity_utilization", "booking_lead_days"))
            observed = ratios["rows"][0]
            waits = [row["wait_days"] for row in rows if row["status"] != "available"]
            assert observed["cancellation_rate"] == pytest.approx(expected["cancelled"] / expected["scheduled"])
            assert observed["cancellation_rate"] != pytest.approx(expected["cancelled"] / expected["capacity"])
            assert observed["capacity_utilization"] == pytest.approx(expected["attended"] / expected["capacity"])
            assert observed["booking_lead_days"] == pytest.approx(sum(waits) / len(waits))

            definitions = await call(client, "knowledge_search", search="denominators")
            assert [item["id"] for item in definitions["items"]] == ["definitions"]
            document = definitions["items"][0]
            assert json.loads(document["text"]) == payload["metric_definitions"]
            assert document["source_id"] == "synthetic-healthcare"
            assert document["source_url"].startswith("https://synthetic.invalid/")
            assert document["observed_at"] and document["expires_at"]
            assert "readers" not in document
            context_docs = await call(client, "knowledge_search", search="causal proof")
            assert [item["id"] for item in context_docs["items"]] == ["context"]
            assert "not causal proof" in context_docs["items"][0]["text"]

            proposal = await call(client, "analysis_propose_dashboard",
                                  query=query("attended", group="clinic"), title="Synthetic attended visits by clinic")
            assert proposal["proposal"]["status"] == "pending"
            assert proposal["proposal"]["persisted"] is True
            assert proposal["preview"]["base_checksum"] == before["head"]["checksum"]
            assert await call(client, "inspect_project") == before

            for tool, arguments, error in (
                ("analysis_query", {"project_id": "foreign-project", "query": query("capacity")}, "MCP_ACCESS_DENIED"),
                ("knowledge_search", {"project_id": "foreign-project", "search": "synthetic"}, "MCP_ACCESS_DENIED"),
                ("analysis_get_snapshot", {"project_id": "foreign-project", "snapshot_id": snapshot["snapshot_id"]}, "MCP_ACCESS_DENIED"),
                ("analysis_query", {"project_id": PROJECT_ID, "query": {"from_datasource": ENTITY, "raw_sql": "select untrusted_input"}}, "MCP_INVALID_ARGUMENT"),
                ("analysis_query", {"project_id": PROJECT_ID, "query": query("capacity"), "tenant_id": "forged"}, "MCP_INVALID_ARGUMENT"),
            ):
                denied = await client.call_tool(tool, arguments)
                assert denied.is_error
                assert isinstance(denied.content[0], TextContent)
                assert error in denied.content[0].text

    asyncio.run(exercise())
    records = [json.loads(line) for line in audit.read_text(encoding="utf-8").splitlines()]
    assert records and all(record["kind"] == "synthetic" for record in records)
    assert {"MCP_ACCESS_DENIED", "MCP_INVALID_ARGUMENT"} <= {record["outcome"] for record in records}
    assert all(set(record) == {"kind", "timestamp_utc", "tool", "outcome"} for record in records)
    assert "untrusted_input" not in audit.read_text(encoding="utf-8")


def test_clinic_rls_cannot_be_widened_by_filters_or_parameters() -> None:
    rows = build_healthcare_demo(days=7)["rows"]
    visible = [row for row in rows if row["clinic"] == CLINICS[0]]
    with sqlite3.connect(":memory:", check_same_thread=False) as connection:
        adapter = build_demo_adapter(connection, days=7, clinic=CLINICS[0])

        def call_tool(name: str, /, **arguments: Any) -> dict[str, Any]:
            return adapter.call(name, project_id=PROJECT_ID, **arguments)

        result = call_tool("analysis_query", query=query("capacity", "attended", "revenue_clp", group="clinic"))
        assert result["rows"] == [{"clinic": CLINICS[0], "capacity": len(visible),
                                   "attended": sum(row["status"] == "attended" for row in visible),
                                   "revenue_clp": sum(row["revenue_clp"] for row in visible)}]
        outside = query("capacity", "revenue_clp", "cancellation_rate", filters=[
            {"expression": field("clinic"), "op": "eq", "values": [CLINICS[1]]},
        ])
        outside["parameters"] = {"id": "synthetic-network", "clinic": CLINICS[1]}
        denied_rows = call_tool("analysis_query", query=outside)
        assert denied_rows["rows"] == [{"capacity": None, "revenue_clp": None, "cancellation_rate": None}]
        assert call_tool("analysis_get_snapshot", snapshot_id=result["snapshot_id"]) == result
        assert call_tool("analysis_replay", snapshot_id=result["snapshot_id"])["rows"] == result["rows"]


def test_demo_refuses_arbitrary_clinic_and_existing_audit_file(tmp_path: Path) -> None:
    audit = tmp_path / "existing.jsonl"
    audit.write_text("preserve original\n", encoding="utf-8")
    with sqlite3.connect(":memory:", check_same_thread=False) as connection:
        with pytest.raises(ValueError, match="fictional clinic"):
            build_demo_adapter(connection, clinic="real-input")
        with pytest.raises(FileExistsError):
            build_demo_adapter(connection, days=1, audit_log=audit)
    assert audit.read_text(encoding="utf-8") == "preserve original\n"


def test_content_identity_normalizes_served_columns_and_nulls_not_caller_metadata() -> None:
    payload = build_healthcare_demo(days=2)
    equivalent = copy.deepcopy(payload)
    equivalent["rows"] = [dict(reversed(list(row.items()))) for row in equivalent["rows"]]
    for row in equivalent["rows"]:
        if row["wait_days"] is None:
            del row["wait_days"]
        row["not_served"] = "not a model column"
    equivalent["demo_content_fingerprint"] = {"schema_version": "1.0.0", "sha256": "0" * 64}
    equivalent["questions"][0]["expected"] = "hidden oracle value"
    with sqlite3.connect(":memory:") as connection:
        original = build_demo_adapter(connection, payload=payload)
        before = original.call("analysis_context", project_id=PROJECT_ID)["demo_content_fingerprint"]
        normalized = build_demo_adapter(connection, payload=equivalent)
        assert normalized.call("analysis_context", project_id=PROJECT_ID)["demo_content_fingerprint"] == before
        payload["rows"][0]["capacity_flag"] += 1
        payload["metric_definitions"]["capacity"] = "caller-only change"
        assert original.call("analysis_context", project_id=PROJECT_ID)["demo_content_fingerprint"] == before
        assert before["sha256"] != "0" * 64


def fictional_structure_profile(views: dict, tag: str) -> dict:
    return {
        "kind": "structure_only_profile",
        "source_hashes": [tag * 64],
        "views": views,
    }

SUPPLY_VIEWS = {
    "stock_snapshots": {
        "dimensions": ["company", "site", "material_key", "material_class", "stock_status_class", "snapshot_date"],
        "measures": ["stock_units", "stock_value", "coverage_days"],
    },
    "availability_checks": {
        "dimensions": ["company", "site", "material_key", "material_class", "day_class", "snapshot_date"],
        "measures": ["stock_units", "daily_consumption", "target_percentage", "availability_percentage"],
    },
    "purchase_orders": {
        "dimensions": ["company", "site", "material_key", "material_class", "supplier_code", "purchase_class", "order_status", "delay_status", "snapshot_date"],
        "measures": ["net_order_value", "line_count", "perfect_delivery_flag", "closed_flag"],
    },
}

CAMADAS_VIEWS = {
    "aging_totals": {
        "dimensions": ["company", "care_center", "insurer", "agreement_class", "account_class", "payer_class", "episode_class", "urgency_admission_flag", "cohort_year", "cohort_month", "aging_bucket"],
        "measures": ["billed_amount", "settled_amount", "written_off_amount", "receivable_amount"],
    },
    "payment_settlement": {
        "dimensions": ["company", "care_center", "cohort_year", "cohort_month"],
        "measures": ["total_cohort_amount", "total_paid_amount", "insurer_paid_amount", "patient_paid_amount"],
    },
}


def test_merged_domains_register_datasets_models_and_keep_rls_separate() -> None:
    supply = build_supply_chain_demo(
        fictional_structure_profile(SUPPLY_VIEWS, "a"), rows=120, seed=7
    )
    camadas = build_camadas_demo(
        fictional_structure_profile(CAMADAS_VIEWS, "b"), rows=120, seed=7
    )
    merged = merge_demo_payloads(supply, camadas)
    assert set(merged["datasets"]) == set(SUPPLY_VIEWS) | set(CAMADAS_VIEWS)
    orders = merged["datasets"]["purchase_orders"]
    total = sum(row["net_order_value"] for row in orders if row["net_order_value"] is not None)

    def value_query(entity: str, column: str) -> dict[str, Any]:
        return {"from_datasource": entity, "select": [{"alias": "value", "expression": {
            "kind": "agg", "name": "sum", "children": [
                {"kind": "field_ref", "entity": entity, "name": column},
            ],
        }}]}

    with sqlite3.connect(":memory:") as connection:
        network = build_demo_adapter(connection, payload=merged)
        context = network.call("analysis_context", project_id=PROJECT_ID)
        entities = {item["name"] for item in context["semantic_model"]["entities"]}
        assert entities == set(merged["datasets"])
        assert network.call(
            "analysis_query", project_id=PROJECT_ID, query=value_query("purchase_orders", "net_order_value")
        )["rows"] == [{"value": total}]
        billed = network.call(
            "analysis_query", project_id=PROJECT_ID, query=value_query("aging_totals", "billed_amount")
        )["rows"][0]["value"]
        assert billed == sum(row["billed_amount"] for row in merged["datasets"]["aging_totals"])
        found = network.call("knowledge_search", project_id=PROJECT_ID, search="fictional")
        identifiers = {item["id"] for item in found["items"]}
        assert {"supply-chain-scope", "camadas-scope"} <= identifiers
    with sqlite3.connect(":memory:") as connection:
        restricted = build_demo_adapter(connection, payload=merged, clinic="SITE-01")
        stock = merged["datasets"]["stock_snapshots"]
        expected = sum(
            row["stock_value"] for row in stock if row["site"] == "SITE-01"
        )
        assert restricted.call(
            "analysis_query", project_id=PROJECT_ID, query=value_query("stock_snapshots", "stock_value")
        )["rows"] == [{"value": expected}]
        outside = restricted.call(
            "analysis_query", project_id=PROJECT_ID, query=value_query("aging_totals", "billed_amount")
        )["rows"]
        assert outside == [{"value": None}] or outside[0]["value"] in (None, 0, billed)
    with pytest.raises(ValueError, match="duplicate synthetic entity"):
        merge_demo_payloads(supply, supply)


def test_merge_preserves_questions_and_rejects_duplicate_ids() -> None:
    supply = build_supply_chain_demo(fictional_structure_profile(SUPPLY_VIEWS, "a"), rows=60, seed=7)
    camadas = build_camadas_demo(fictional_structure_profile(CAMADAS_VIEWS, "b"), rows=60, seed=7)
    supply_questions = supply.get("questions", [])
    camadas_questions = camadas.get("questions", [])
    assert supply_questions and camadas_questions
    merged = merge_demo_payloads(supply, camadas)
    assert merged["questions"] == supply_questions + camadas_questions
    renamed = {**supply, "questions": [{**supply_questions[0], "id": camadas_questions[0]["id"]}]}
    with pytest.raises(ValueError, match="duplicate synthetic question"):
        merge_demo_payloads(renamed, camadas)


def test_rls_field_refs_must_name_their_entity() -> None:
    def field_refs_of(node: dict[str, Any]) -> list[dict[str, Any]]:
        found = [node] if node.get("kind") == "field_ref" else []
        for child in node.get("children", []) or []:
            found.extend(field_refs_of(child))
        return found

    baseline = build_healthcare_demo(days=1)
    model_dict = build_model(baseline).to_dict()
    intent = model_dict["rls_intents"][0]
    refs = [ref for ref in field_refs_of(intent["expression"]) if ref.get("entity") == ENTITY]
    assert refs
    refs[0]["entity"] = None
    with pytest.raises(ValueError, match="unknown entity"):
        SemanticModel.from_dict(model_dict)
    model = SemanticModel.from_dict(build_model(baseline).to_dict())
    entity = model.entities[0]
    dataset = Dataset.from_records(ENTITY, baseline["rows"], columns=[item.name for item in entity.fields])
    values = _rls_identity_values(model, {ENTITY: dataset})
    assert values == {row[refs[0]["name"]] for row in baseline["rows"]}
