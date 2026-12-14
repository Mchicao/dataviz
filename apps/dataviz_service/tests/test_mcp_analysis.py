from __future__ import annotations

import asyncio
from datetime import UTC, datetime
from typing import Any

import pytest

from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.contracts import IdempotencyConflictError, Scope, Version
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter, MCPToolError
from apps.dataviz_service.mcp.stdio import build_server
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    AuthorizationService,
)
from apps.dataviz_service.tests.test_analysis_dashboard import dashboard_fixture
from apps.dataviz_service.tests.test_analysis_service import (
    analysis_fixture,
    publish_head_model,
    sum_query,
)
from core.authoring.interaction_operations import materialize_interactions
from core.authoring.operations import materialize
from core.authoring.presentation_operations import materialize_presentation
from core.contracts.interaction_ir import FilterCondition, FilterOperator, InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import DataType, Entity, Expression, Field, Metric, SemanticModel


def dashboard_adapter(*, apply_grant: bool = False):
    store, principal, service, state, _ = dashboard_fixture()
    if apply_grant:
        store.upsert_permission_assignment(
            principal.tenant_id, principal.id, "project", "project", APPLY_AUTHORING_PERMISSION)

        def apply_authoring_operations_to_draft(
            tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
            base_version: int, base_checksum: str, semantic_ops: list[Any],
            presentation_ops: list[Any], interaction_ops: list[Any], message: str = "",
            can_manage_rls: bool = False,
            applied_proposal_id: str | None = None,
        ) -> Version:
            head = state["head"]
            if base_version != head["version_number"] or base_checksum != head["checksum"]:
                raise IdempotencyConflictError("The authoring base is stale.")
            semantic = materialize(SemanticModel.from_dict(head["semantic"]), semantic_ops)
            presentation = materialize_presentation(
                PresentationIR.from_dict(head["presentation"]), presentation_ops)
            interaction = materialize_interactions(
                InteractionIR.from_dict(head["interaction"]), interaction_ops)
            checksum = publication_version_checksum(
                semantic.to_dict(), presentation.to_dict(), interaction.to_dict())
            state["head"] = {
                "id": f"author-{idempotency_key}", "version_number": base_version + 1,
                "checksum": checksum, "semantic": semantic.to_dict(),
                "presentation": presentation.to_dict(), "interaction": interaction.to_dict(),
            }
            return Version(id=state["head"]["id"], project_id=project_id,
                           version_number=base_version + 1, checksum=checksum, is_active=True,
                           created_at=datetime.now(UTC))

        store.apply_authoring_operations_to_draft = apply_authoring_operations_to_draft
    return DataVizMCPAdapter(
        principal=principal, store=store, authorization=AuthorizationService(store),
        knowledge=None, knowledge_repository=None, connector_registry=lambda: {}, analysis=service,
    ), store, state


def test_external_agent_can_query_and_propose_dashboard_with_canonical_evidence():
    adapter, store, state = dashboard_adapter()
    original = state["head"]["checksum"]
    result = adapter.call("analysis_propose_dashboard", project_id="project",
                          query=sum_query().to_dict(), title="Visible total")
    assert result["snapshot"]["rows"] == [{"total": 20}]
    assert result["snapshot"]["freshness"] == "unknown"
    assert result["proposal"]["status"] == "pending"
    assert len(store.proposals) == 1
    assert state["head"]["checksum"] == original
    visual = store.proposals[0].candidate_presentation.pages[0].visuals[0]
    assert visual.properties["analysis_snapshot_id"] == result["snapshot"]["snapshot_id"]
    assert visual.properties["analysis_query_hash"] == result["snapshot"]["query_hash"]
    assert result["preview"]["base_checksum"] == original
    second = adapter.call("analysis_propose_dashboard", project_id="project",
                          query=sum_query().to_dict(), title="Visible total")
    assert second["proposal"]["proposal_id"] != result["proposal"]["proposal_id"]
    assert state["head"]["checksum"] == original


def test_dashboard_proposal_requires_read_and_write_scope_before_query():
    for scopes in ({Scope.READ}, {Scope.WRITE}):
        adapter, store, _ = dashboard_adapter()
        adapter._principal = adapter.principal.model_copy(update={"scopes": frozenset(scopes)})
        with pytest.raises(MCPToolError) as rejection:
            adapter.call("analysis_propose_dashboard", project_id="project",
                         query=sum_query().to_dict(), title="Visible total")
        assert rejection.value.error_code == "MCP_ACCESS_DENIED"
        assert store.executions == 0
        assert store.proposals == []


def test_secret_bearing_dashboard_title_is_rejected_before_query_or_proposal():
    adapter, store, state = dashboard_adapter()
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project",
                     query=sum_query().to_dict(), title="password=hunter2")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert store.proposals == []


def test_dashboard_proposal_rejects_unsupported_query_without_pending_proposal():
    adapter, store, state = dashboard_adapter()
    query = sum_query().to_dict()
    query["parameters"] = {"unused": "unsupported"}
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project", query=query, title="Unsupported")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert store.proposals == []
    assert state["head"]["presentation"]["pages"] == []


@pytest.mark.parametrize("shape", ["group_only", "aggregate_measure"])
def test_dashboard_proposal_rejects_unrepresentable_grouping_and_aggregation_before_query(shape):
    adapter, store, _ = dashboard_adapter()
    query = sum_query().to_dict()
    if shape == "group_only":
        owner = {"kind": "field_ref", "entity": "orders", "name": "owner", "data_type": "string"}
        query["select"] = [{"expression": owner, "alias": "owner"}]
        query["group_by"] = [owner]
    else:
        store.model.metrics.append(Metric(
            name="RawAmount", data_type=DataType.INTEGER,
            expression=Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER),
        ))
        query["select"][0]["expression"]["children"] = [
            {"kind": "measure_ref", "name": "RawAmount", "data_type": "integer"}
        ]
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project", query=query, title="Unsupported")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert store.proposals == []


def test_inherited_workbook_filter_rejects_the_proposal_before_persisting():
    store, principal, service, state, _ = dashboard_fixture()
    state["head"]["interaction"] = InteractionIR(
        doc_id="project",
        global_filters=(FilterCondition(filter_id="workbook-amount", name="Monto", target_field="orders.amount",
                                        operator=FilterOperator.GREATER_THAN, values=[10]),),
    ).to_dict()
    state["head"]["checksum"] = publication_version_checksum(
        state["head"]["semantic"], state["head"]["presentation"], state["head"]["interaction"])
    adapter = DataVizMCPAdapter(
        principal=principal, store=store, authorization=AuthorizationService(store),
        knowledge=None, knowledge_repository=None, connector_registry=lambda: {}, analysis=service)
    bridge = DashboardProposalBridge(lambda actor: adapter)
    snapshot = service.run(principal, "project", sum_query())
    assert snapshot.rows == ({"total": 20},)
    with pytest.raises(ValueError, match="difiere"):
        bridge(principal, "project", snapshot, service.plan_query(sum_query()), "Total con filtro heredado")
    assert store.proposals == []


def test_metric_named_like_a_field_breaks_predicate_and_aggregation_compilation():
    adapter, store, state = dashboard_adapter()
    store.model.metrics.append(Metric(
        name="orders.amount", data_type=DataType.INTEGER,
        expression=Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER),
    ))
    publish_head_model(store, state)
    amount = {"kind": "field_ref", "entity": "orders", "name": "amount", "data_type": "integer"}
    sum_amount = {"kind": "agg", "name": "sum", "children": [amount], "data_type": "integer"}
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project",
                     query={"from_datasource": "orders", "select": [{"expression": sum_amount, "alias": "total"}],
                            "filters": [{"op": "gt", "expression": amount, "values": [10]}]},
                     title="Filtrado por monto")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.proposals == []
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project",
                     query={"from_datasource": "orders", "select": [{"expression": sum_amount, "alias": "total"}]},
                     title="Total simple")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.proposals == []


def test_cross_entity_reference_is_rejected_before_any_query_execution():
    adapter, store, state = dashboard_adapter()
    store.model.entities.append(Entity(name="second", fields=[Field("amount", DataType.INTEGER)]))
    publish_head_model(store, state)
    second_amount = {"kind": "field_ref", "entity": "second", "name": "amount", "data_type": "integer"}
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project",
                     query={"from_datasource": "orders",
                            "select": [{"expression": {"kind": "agg", "name": "sum", "children": [second_amount],
                                                       "data_type": "integer"}, "alias": "total"}]},
                     title="Cruzado")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert store.proposals == []


def test_constant_metric_without_executable_entity_in_two_entity_model_is_rejected():
    adapter, store, state = dashboard_adapter()
    store.model.entities.append(Entity(name="second", fields=[Field("amount", DataType.INTEGER)]))
    store.model.metrics.append(Metric(
        name="Constante", data_type=DataType.INTEGER,
        expression=Expression(kind="agg", name="sum", children=(
            Expression(kind="literal", value=1, data_type=DataType.INTEGER),), data_type=DataType.INTEGER),
    ))
    publish_head_model(store, state)
    with pytest.raises(MCPToolError) as rejection:
        adapter.call("analysis_propose_dashboard", project_id="project",
                     query={"from_datasource": "orders",
                            "select": [{"expression": {"kind": "measure_ref", "name": "Constante",
                                                       "data_type": "integer"}, "alias": "total"}]},
                     title="Constante")
    assert rejection.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.proposals == []


def test_granted_agent_applies_dashboard_proposal_and_advances_head():
    adapter, store, state = dashboard_adapter(apply_grant=True)
    original_checksum = state["head"]["checksum"]
    result = adapter.call("analysis_propose_dashboard", project_id="project",
                          query=sum_query().to_dict(), title="Applied total")
    proposal = result["proposal"]
    assert proposal["status"] == "applied"
    assert proposal["applied_version_number"] == 2
    assert proposal["applied_checksum"] != original_checksum
    assert proposal["base_checksum"] == original_checksum
    assert len(store.proposals) == 1
    assert store.proposals[0].status == "pending"
    assert store.proposals[0].base_checksum == original_checksum
    assert state["head"]["checksum"] == proposal["applied_checksum"]
    inspection = adapter.call("inspect_project", project_id="project")
    assert inspection["head"]["version_number"] == 2
    assert inspection["presentation"]["pages"][0]["visual_count"] == 1


def fixture_adapter():
    store, auth, principal, service = analysis_fixture()
    adapter = DataVizMCPAdapter(
        principal=principal, store=store, authorization=auth,
        knowledge=None, knowledge_repository=None, connector_registry=lambda: {},
        analysis=service,
    )
    return adapter, service, principal


def test_external_agent_query_matches_internal_api_result():
    adapter, service, principal = fixture_adapter()
    direct = service.run(principal, "project", sum_query())
    external = adapter.call("analysis_query", project_id="project", query=sum_query().to_dict())
    assert external["rows"] == list(direct.rows)
    assert external["query_hash"] == direct.query_hash
    assert external["evidence"][0]["content_hash"] == direct.evidence[0].content_hash
    assert external["policy_ref"] == direct.policy_ref
    assert external["freshness"] == "unknown"


def test_mcp_blocks_forged_identity_sql_and_foreign_project():
    adapter, _, _ = fixture_adapter()
    cases = [
        ({"project_id": "project", "query": sum_query().to_dict(), "tenant_id": "other"}, "MCP_IDENTITY_SPOOF_REJECTED"),
        ({"project_id": "other", "query": sum_query().to_dict()}, "MCP_ACCESS_DENIED"),
        ({"project_id": "project", "query": {"from_datasource": "orders", "raw_sql": "select secret"}}, "MCP_INVALID_ARGUMENT"),
    ]
    for arguments, expected in cases:
        with pytest.raises(MCPToolError) as error:
            adapter.call("analysis_query", **arguments)
        assert error.value.error_code == expected


def test_unconfigured_agent_and_search_fail_closed():
    adapter, _, _ = fixture_adapter()
    with pytest.raises(MCPToolError, match="not configured"):
        adapter.call("analysis_answer", project_id="project", question="total")
    with pytest.raises(MCPToolError, match="not configured"):
        adapter.call("knowledge_search", project_id="project", search="incident")


def test_official_sdk_exposes_analysis_query_schema_without_identity_fields():
    adapter, _, _ = fixture_adapter()
    server = build_server(adapter)
    tools = asyncio.run(server.list_tools())
    tool = next(tool for tool in tools if tool.name == "analysis_query")
    assert set(tool.input_schema["properties"]) == {"project_id", "query", "version_id"}
    assert tool.annotations.read_only_hint is True
    assert tool.annotations.destructive_hint is False
