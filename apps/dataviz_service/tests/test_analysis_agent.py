from __future__ import annotations

from dataclasses import replace

import pytest

from apps.dataviz_service.agent_tools.analysis_agent import (
    AnalysisDecision,
    NativeAnalysisAgent,
    ZaiAnalysisProvider,
)
from apps.dataviz_service.agent_tools.zai import AssistantError, ZaiSettings
from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.tests.test_analysis_service import (
    analysis_fixture,
    grouped_owner_query,
    publish_head_model,
    sum_query,
    verified_dashboard_fixture,
)
from core.contracts.query_ast import SelectItem
from core.contracts.semantic_ir import DataType, Expression, Metric


class FixtureProvider:
    name = "fixture:no-network"

    def decide(self, context):
        observations = context["observations"]
        if not observations:
            return AnalysisDecision(action="query", query=sum_query().to_dict())
        reference = observations[0]["payload"]["evidence"][0]["evidence_id"]
        return AnalysisDecision(action="answer", answer="El total visible es 20.", citations=[reference])


def test_agent_multi_step_preserves_rls_evidence_and_citations():
    _, _, principal, service = analysis_fixture()
    agent = NativeAnalysisAgent(analysis=service, provider=FixtureProvider())
    result = agent.answer(principal, "project", "¿Cuál es mi total?")
    assert result["answer"] == "El total visible es 20."
    assert result["snapshots"][0]["rows"] == [{"total": 20}]
    assert result["citations"] == [result["snapshots"][0]["evidence"][0]["evidence_id"]]
    assert result["steps"] == 2
    assert result["provider"] == "fixture:no-network"


def test_agent_rejects_unknown_citation_and_missing_citation():
    class Uncited(FixtureProvider):
        def decide(self, context):
            if not context["observations"]:
                return super().decide(context)
            return AnalysisDecision(action="answer", answer="Cifra no verificable.", citations=self.refs)

    _, _, principal, service = analysis_fixture()
    for refs in ([], ["invented"]):
        provider = Uncited()
        provider.refs = refs
        with pytest.raises(AssistantError):
            NativeAnalysisAgent(analysis=service, provider=provider).answer(principal, "project", "Total")


def test_citation_outside_whitelist_is_provider_error_and_observed_citation_succeeds():
    class Cited(FixtureProvider):
        def decide(self, context):
            decision = super().decide(context)
            if self.synthetic is None or decision.action != "answer":
                return decision
            return AnalysisDecision(action="answer", answer=decision.answer or "", citations=[self.synthetic])

    def agent_with(service, synthetic):
        provider = Cited()
        provider.synthetic = synthetic
        return NativeAnalysisAgent(analysis=service, provider=provider)

    _, _, principal, service = analysis_fixture()
    with pytest.raises(AssistantError) as rejection:
        agent_with(service, "proposal:demo").answer(principal, "project", "Total")
    assert not isinstance(rejection.value, ValueError)

    result = agent_with(service, None).answer(principal, "project", "Total")
    assert result["status"] == "answered"
    assert result["text_validation"] == "citations_checked"
    assert result["citations"] == [result["snapshots"][0]["evidence"][0]["evidence_id"]]


def test_agent_bounds_iterations_and_requires_knowledge_configuration():
    class Loop:
        name = "fixture:loop"
        def decide(self, context):
            return AnalysisDecision(action="query", query=sum_query().to_dict())

    store, _, principal, service = analysis_fixture()
    with pytest.raises(AssistantError, match="límite"):
        NativeAnalysisAgent(analysis=service, provider=Loop(), max_steps=2).answer(principal, "project", "Total")
    assert store.executions == 2

    class Retrieval:
        name = "fixture:retrieval"
        def decide(self, context):
            return AnalysisDecision(action="knowledge", search="incidente")

    with pytest.raises(AssistantError, match="no está configurada"):
        NativeAnalysisAgent(analysis=service, provider=Retrieval()).answer(principal, "project", "Incidente")


def test_agent_rechecks_revocation_after_knowledge_retrieval():
    class Retrieval:
        name = "fixture:retrieval"
        def decide(self, context):
            return AnalysisDecision(action="knowledge", search="incidente")

    store, _, principal, service = analysis_fixture()
    def revoke(principal, project, decision):
        store.roles.clear()
        return {"reference": "document:1", "payload": {"text": "private"}}

    with pytest.raises(AccessDeniedError):
        NativeAnalysisAgent(analysis=service, provider=Retrieval(), context_reader=revoke).answer(principal, "project", "Incidente")


def test_zai_adapter_uses_existing_coding_transport_without_network(monkeypatch):
    from apps.dataviz_service.agent_tools import analysis_agent

    calls = []
    def fake_complete(settings, payload):
        calls.append(payload)
        return {"choices": [{"finish_reason": "stop", "message": {"content": '{"action":"answer","answer":"No tengo evidencia","citations":[]}'}}]}

    monkeypatch.setattr(analysis_agent, "complete", fake_complete)
    _, _, principal, service = analysis_fixture()
    provider = ZaiAnalysisProvider(ZaiSettings())
    result = NativeAnalysisAgent(analysis=service, provider=provider).answer(principal, "project", "Total")
    assert result["status"] == "insufficient_evidence"
    assert result["snapshots"] == []
    assert calls[0]["model"] == "glm-5.3"


def test_invalid_provider_actions_are_rejected():
    with pytest.raises(ValueError):
        AnalysisDecision(action="query", query=sum_query().to_dict(), answer="Already applied")
    with pytest.raises(ValueError):
        AnalysisDecision(action="knowledge", search="x", metric_id="m")


def test_empty_knowledge_cannot_support_answer_and_revalidates_before_finish():
    class KnowledgeProvider:
        name = "fixture:knowledge"
        def decide(self, context):
            if not context["observations"]:
                return AnalysisDecision(action="knowledge", search="missing")
            return AnalysisDecision(action="answer", answer="Invented company conclusion")

    _, _, principal, service = analysis_fixture()
    validations = []
    def empty(principal, project, decision):
        return {"reference": "search:empty", "evidence_available": False, "payload": {"items": []}}
    def validate(principal, project, result):
        validations.append(result["reference"])

    result = NativeAnalysisAgent(
        analysis=service, provider=KnowledgeProvider(), context_reader=empty, context_validator=validate,
    ).answer(principal, "project", "Missing knowledge")
    assert result["status"] == "insufficient_evidence"
    assert result["citations"] == []
    assert "Invented" not in result["answer"]
    assert validations == ["search:empty", "search:empty"]


def test_empty_query_cannot_support_an_invented_aggregate():
    from core.contracts.dataset import Dataset

    store, _, principal, service = analysis_fixture()
    store.dataset = Dataset.from_records("orders", [], columns=("owner", "amount"))
    class EmptyProvider:
        name = "fixture:empty"
        def decide(self, context):
            if not context["observations"]:
                return AnalysisDecision(action="query", query=sum_query().to_dict())
            return AnalysisDecision(action="answer", answer="Total inventado 1000.")

    result = NativeAnalysisAgent(analysis=service, provider=EmptyProvider()).answer(principal, "project", "Total")
    assert result["status"] == "insufficient_evidence"
    assert "1000" not in result["answer"]


def test_agent_rejects_oversized_schema_before_calling_provider():
    store, _, principal, service = analysis_fixture()
    store.model = replace(store.model, name="x" * 300_000)

    class Uncalled:
        name = "fixture:uncalled"
        calls = 0
        def decide(self, context):
            self.calls += 1
            return AnalysisDecision(action="answer", answer="No evidence")

    provider = Uncalled()
    with pytest.raises(AssistantError, match="contexto") as rejected:
        NativeAnalysisAgent(analysis=service, provider=provider).answer(principal, "project", "Total")
    assert rejected.value.status == 413
    assert provider.calls == 0
    assert store.executions == 0


@pytest.mark.parametrize("text", ["x" * 300_000, "界" * 90_000], ids=["ascii", "unicode"])
def test_agent_bounds_query_excerpt_in_utf8_bytes_before_next_provider_call(text):
    from core.contracts.dataset import Dataset
    from core.contracts.query_ast import QuerySpec, SelectItem
    from core.contracts.semantic_ir import DataType, Expression, Field

    store, _, principal, service = analysis_fixture()
    store.model.entities[0].fields.append(Field("note", DataType.STRING))
    store.dataset = Dataset.from_records("orders", [{"owner": "reader", "amount": 20, "note": text}])
    query = QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="field_ref", entity="orders", name="note", data_type=DataType.STRING), alias="note",
    )])

    class LargeResult:
        name = "fixture:large-result"
        calls = 0
        def decide(self, context):
            self.calls += 1
            if self.calls == 1:
                return AnalysisDecision(action="query", query=query.to_dict())
            return AnalysisDecision(action="answer", answer="Unexpected unbounded model call")

    provider = LargeResult()
    with pytest.raises(AssistantError, match="contexto") as rejected:
        NativeAnalysisAgent(analysis=service, provider=provider).answer(principal, "project", "Read note")
    assert rejected.value.status == 413
    assert provider.calls == 1
    assert store.executions == 1


def test_context_budget_applies_to_observed_excerpt_and_preserves_truncation_metadata():
    from core.contracts.dataset import Dataset
    from core.contracts.query_ast import QuerySpec, SelectItem
    from core.contracts.semantic_ir import DataType, Expression, Field

    store, _, principal, service = analysis_fixture()
    store.model.entities[0].fields.append(Field("note", DataType.STRING))
    store.dataset = Dataset.from_records("orders", [
        {"owner": "reader", "amount": 1, "note": "small" if index < 50 else "x" * 300_000}
        for index in range(51)
    ])
    query = QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="field_ref", entity="orders", name="note", data_type=DataType.STRING), alias="note",
    )])

    class ExcerptProvider:
        name = "fixture:excerpt"
        def decide(self, context):
            if not context["observations"]:
                return AnalysisDecision(action="query", query=query.to_dict())
            excerpt = context["observations"][0]["payload"]
            assert excerpt["rows"] == [{"note": "small"}] * 50
            assert excerpt["returned_rows"] == 51
            assert excerpt["excerpt_truncated"] is True
            return AnalysisDecision(action="answer", answer="The excerpt contains 50 small notes.",
                                    citations=[excerpt["evidence"][0]["evidence_id"]])

    result = NativeAnalysisAgent(analysis=service, provider=ExcerptProvider()).answer(principal, "project", "Notes")
    assert result["status"] == "answered"
    assert len(result["snapshots"][0]["rows"]) == 51


class DashboardRoundProvider:

    name = "fixture:dashboard-round-trip"

    def __init__(self, query) -> None:
        self.query = query

    def decide(self, context):
        observations = context["observations"]
        if not observations:
            return AnalysisDecision(action="query", query=self.query.to_dict())
        snapshot = observations[0]["payload"]
        if len(observations) == 1:
            return AnalysisDecision(action="dashboard", snapshot_id=snapshot["snapshot_id"], title="Por owner")
        return AnalysisDecision(action="answer", answer="La propuesta espera aprobación humana.",
                                citations=[snapshot["evidence"][0]["evidence_id"]])


def test_agent_dashboard_proposal_rejects_grouping_the_visual_cannot_reproduce():
    store, principal, service, state, bridge = verified_dashboard_fixture()
    store.model.metrics.append(Metric(
        name="RawAmount", data_type=DataType.INTEGER,
        expression=Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER),
    ))
    publish_head_model(store, state)
    query = grouped_owner_query()
    query.select[1] = SelectItem(
        Expression(kind="measure_ref", name="RawAmount", data_type=DataType.INTEGER), alias="total")
    agent = NativeAnalysisAgent(analysis=service, provider=DashboardRoundProvider(query), dashboard_proposer=bridge)
    with pytest.raises(ValueError, match="difiere"):
        agent.answer(principal, "project", "Total por owner")
    assert store.proposals == []


def test_agent_faithful_grouped_proposal_survives_round_trip_verification():
    store, principal, service, _, bridge = verified_dashboard_fixture()
    agent = NativeAnalysisAgent(
        analysis=service, provider=DashboardRoundProvider(grouped_owner_query()), dashboard_proposer=bridge,
    )
    result = agent.answer(principal, "project", "Total por owner")
    assert result["dashboard_proposals"][0]["proposal"]["proposal_id"] == store.proposals[0].proposal_id
    assert store.proposals[0].status == "pending"
    visual = store.proposals[0].candidate_presentation.pages[0].visuals[0]
    assert [binding.field_name for binding in visual.bindings] == ["orders.owner", "orders.amount"]
    assert store.proposals[0].candidate_interaction.pages[0].filters == ()
