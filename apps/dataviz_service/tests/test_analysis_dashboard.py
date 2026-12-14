from __future__ import annotations

import hashlib
import json
from dataclasses import replace

import pytest

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisDecision, NativeAnalysisAgent
from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.agent_tools.proposal import proposal_identity_payload, proposal_sha256
from apps.dataviz_service.contracts import AccessDeniedError, IdempotencyConflictError, Scope
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.security.authorization import ResourceScope, Role, RoleAssignment
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.query_ast import SortKey


def dashboard_fixture(*, policy=None):
    store, auth, principal, service = analysis_fixture(policy=policy)
    principal = principal.model_copy(update={"scopes": frozenset({Scope.READ, Scope.WRITE})})
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id=principal.tenant_id,
                             role=Role.EDITOR, scope=ResourceScope.PROJECT, resource_id="project"))
    presentation, interaction = PresentationIR(doc_id="project"), InteractionIR(doc_id="project")
    state = {"head": {"id": "version", "version_number": 1, "semantic": store.model.to_dict(),
                      "presentation": presentation.to_dict(), "interaction": interaction.to_dict(),
                      "checksum": publication_version_checksum(store.model.to_dict(), presentation.to_dict(), interaction.to_dict())}}
    store.get_authoring_state = lambda tenant, project: state
    store.proposals = []
    def save(proposal):
        store.proposals.append(proposal)
        return proposal
    store.save_agent_proposal = save
    def adapter(actor):
        return DataVizMCPAdapter(principal=actor, store=store, authorization=auth,
                                 knowledge=None, knowledge_repository=None, connector_registry=lambda: {}, analysis=service)
    return store, principal, service, state, DashboardProposalBridge(adapter)


class DashboardProvider:
    name = "fixture:dashboard"
    def decide(self, context):
        observations = context["observations"]
        if not observations:
            return AnalysisDecision(action="query", query=sum_query().to_dict())
        snapshot = observations[0]["payload"]
        if len(observations) == 1:
            return AnalysisDecision(action="dashboard", snapshot_id=snapshot["snapshot_id"], title="Total visible")
        return AnalysisDecision(action="answer", answer="Total 20; la propuesta espera aprobación.",
                                citations=[snapshot["evidence"][0]["evidence_id"]])


def test_analysis_proposes_canonical_draft_without_mutating_project():
    store, principal, service, state, bridge = dashboard_fixture()
    original_checksum = state["head"]["checksum"]
    result = NativeAnalysisAgent(analysis=service, provider=DashboardProvider(), dashboard_proposer=bridge).answer(
        principal, "project", "Consulta y propón un dashboard")
    pending = store.proposals[0]
    assert result["snapshots"][0]["rows"] == [{"total": 20}]
    assert pending.status == "pending"
    assert pending.candidate_presentation.pages[0].visuals[0].bindings[0].field_name == "orders.amount"
    assert pending.candidate_presentation.pages[0].visuals[0].bindings[0].aggregation == "sum"
    assert result["dashboard_proposals"][0]["proposal"]["proposal_id"] == pending.proposal_id
    assert result["dashboard_proposals"][0]["preview"]["candidate_checksum"] != original_checksum
    assert state["head"]["checksum"] == original_checksum
    assert state["head"]["presentation"]["pages"] == []
    assert pending.candidate_presentation.pages[0].visuals[0].properties["analysis_freshness"] == "unknown"


def test_dashboard_rejects_foreign_snapshot_unsupported_semantics_and_stale_head():
    store, principal, service, state, bridge = dashboard_fixture()
    snapshot = service.run(principal, "project", sum_query())
    with pytest.raises(ValueError, match="pertenece"):
        bridge(principal, "project", snapshot.model_copy(update={"project_id": "foreign"}), sum_query(), "Total")
    query = sum_query()
    query = type(query)(from_datasource=query.from_datasource, select=query.select,
                       sort_by=[SortKey(expression=query.select[0].expression)])
    with pytest.raises(ValueError, match="orden"):
        bridge(principal, "project", snapshot, query, "Total")
    state["head"]["id"] = "new-version"
    with pytest.raises(IdempotencyConflictError):
        bridge(principal, "project", snapshot, sum_query(), "Total")
    assert store.proposals == []


def test_dashboard_needs_write_permission_and_observed_snapshot():
    store, principal, service, _, bridge = dashboard_fixture()
    reader = principal.model_copy(update={"scopes": frozenset({Scope.READ})})
    with pytest.raises(AccessDeniedError):
        NativeAnalysisAgent(analysis=service, provider=DashboardProvider(), dashboard_proposer=bridge).answer(reader, "project", "Dashboard")
    assert store.proposals == []
    class Invented:
        name = "fixture:invented"
        def decide(self, context):
            return AnalysisDecision(action="dashboard", snapshot_id="invented", title="Total")
    with pytest.raises(ValueError, match="observado"):
        NativeAnalysisAgent(analysis=service, provider=Invented(), dashboard_proposer=bridge).answer(principal, "project", "Dashboard")


def test_project_change_between_preview_and_proposal_cannot_persist():
    store, principal, service, state, bridge = dashboard_fixture()
    factory = bridge._adapter_factory
    def racing_factory(actor):
        adapter = factory(actor)
        preview = adapter.preview_operations
        def change_after_preview(**kwargs):
            result = preview(**kwargs)
            state["head"]["semantic"]["name"] = "new-model"
            state["head"]["checksum"] = publication_version_checksum(
                state["head"]["semantic"], state["head"]["presentation"], state["head"]["interaction"])
            return result
        adapter.preview_operations = change_after_preview
        return adapter
    snapshot = service.run(principal, "project", sum_query())
    with pytest.raises(IdempotencyConflictError):
        DashboardProposalBridge(racing_factory)(principal, "project", snapshot, sum_query(), "Total")
    assert store.proposals == []


def _durable_digest(proposal):
    identity = json.loads(json.dumps(proposal_identity_payload(proposal)))
    encoded = json.dumps(identity, ensure_ascii=False, sort_keys=True,
                         separators=(",", ":"), allow_nan=False).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def test_native_origin_is_signed_into_proposal_identity_and_survives_durable_roundtrip():
    store, principal, service, _, bridge = dashboard_fixture()
    snapshot = service.run(principal, "project", sum_query())
    external = bridge(principal, "project", snapshot, sum_query(), "Total")["proposal"]
    stored = store.proposals[0]
    assert external["origin"] == "external_agent"
    assert "origin" not in proposal_identity_payload(stored)
    assert _durable_digest(stored) == external["proposal_sha256"]

    native = replace(stored, origin="native_agent")
    native_view = {"persisted": True, **native.summary()}
    assert native_view["origin"] == "native_agent"
    assert proposal_identity_payload(native)["origin"] == "native_agent"
    assert _durable_digest(native) == proposal_sha256(native)
    assert proposal_sha256(native) != external["proposal_sha256"]

    tampered_identity = {**proposal_identity_payload(native), "origin": "external_agent"}
    forged = json.dumps(tampered_identity, ensure_ascii=False, sort_keys=True,
                        separators=(",", ":"), allow_nan=False).encode("utf-8")
    assert hashlib.sha256(forged).hexdigest() != proposal_sha256(native)
