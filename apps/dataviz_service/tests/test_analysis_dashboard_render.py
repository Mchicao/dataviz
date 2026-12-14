
from __future__ import annotations

import pytest

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisDecision, NativeAnalysisAgent
from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.materializer import materialize_runtime_results
from apps.dataviz_service.tests.test_analysis_corpus import _query
from apps.dataviz_service.tests.test_analysis_dashboard import dashboard_fixture
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.query_ast import QueryPolicy, QuerySpec, SelectItem
from core.contracts.semantic_ir import DataType, Entity, Expression, Field


@pytest.mark.parametrize("operation,expected", [("sum", 20), ("filtered", 12), ("grouped", [20])])
def test_canonical_analysis_dashboard_executes_same_value_after_compilation(operation, expected):
    store, principal, analysis, _, bridge = dashboard_fixture()
    query = _query(operation)
    snapshot = analysis.run(principal, "project", query)
    bridge(principal, "project", snapshot, query, "Resultado visible")
    proposal = store.proposals[0]
    envelope = DataVIZRenderPlanCompiler(origin="unknown").compile(
        proposal.candidate_semantic, proposal.candidate_presentation, proposal.candidate_interaction)
    plan = RenderPlan.from_dict(envelope.body)
    result = materialize_runtime_results(plan, store.model, {}, query_runner=lambda executable:
                                        QueryExecutor(store.model, principal=principal).execute(executable, store.dataset))
    visual = plan.visuals[0]
    assert result["visuals"][visual.name]["field:orders.amount"] == expected
    assert 900 not in [value for row in snapshot.rows for value in row.values()]
    with pytest.raises(SemanticRLSUnavailableError):
        materialize_runtime_results(plan, store.model, {"orders": store.dataset})


def test_distinct_aggregations_of_same_field_keep_distinct_executable_outputs():
    store, principal, _, _, _ = dashboard_fixture()
    presentation = PresentationIR(doc_id="project", pages=(PagePresentation(page_id="summary", name="Summary", visuals=(
        VisualPresentation(visual_id="comparison", intent=VisualIntentKind.TABLE, bindings=(
            DataBinding("total", "orders.amount", FieldRole.VALUE, aggregation="sum"),
            DataBinding("average", "orders.amount", FieldRole.VALUE, aggregation="avg"),
        )),
    )),))
    plan = RenderPlan.from_dict(DataVIZRenderPlanCompiler(origin="unknown").compile(store.model, presentation).body)
    result = materialize_runtime_results(plan, store.model, {}, query_runner=lambda query:
                                        QueryExecutor(store.model, principal=principal).execute(query, store.dataset))
    assert result["visuals"]["comparison"] == {"field:orders.amount": [20], "field:orders.amount__avg": [10.0]}


def test_ambiguous_fields_fail_before_any_runtime_result_is_exposed():
    store, principal, _, _, _ = dashboard_fixture()
    store.model.entities.append(Entity(name="second", fields=[Field("amount", DataType.INTEGER)]))
    presentation = PresentationIR(doc_id="project", pages=(PagePresentation(page_id="summary", name="Summary", visuals=(
        VisualPresentation(visual_id="ambiguous", intent=VisualIntentKind.KPI_CARD,
                           bindings=(DataBinding("value", "amount", FieldRole.VALUE, aggregation="sum"),)),
    )),))
    plan = RenderPlan.from_dict(DataVIZRenderPlanCompiler(origin="unknown").compile(store.model, presentation).body)
    with pytest.raises(RuntimeMaterializationError):
        materialize_runtime_results(plan, store.model, {}, query_runner=lambda query:
                                    QueryExecutor(store.model, principal=principal).execute(query, store.dataset))


def test_policy_clamped_group_limit_survives_agent_proposal_and_runtime():
    store, principal, analysis, state, bridge = dashboard_fixture(policy=QueryPolicy(default_limit=1, max_limit=1))
    store.model.entities[0].fields.append(Field("category", DataType.STRING))
    state["head"]["semantic"] = store.model.to_dict()
    from apps.dataviz_service.governance.publication import publication_version_checksum
    state["head"]["checksum"] = publication_version_checksum(
        state["head"]["semantic"], state["head"]["presentation"], state["head"]["interaction"])
    store.dataset = Dataset.from_records("orders", [
        {"owner": "reader", "amount": 12, "category": "A"},
        {"owner": "reader", "amount": 8, "category": "B"},
        {"owner": "other", "amount": 900, "category": "A"},
    ])
    category = Expression(kind="field_ref", entity="orders", name="category")
    query = QuerySpec(from_datasource="orders", select=[SelectItem(category, alias="category"), *_query("sum").select], group_by=[category])
    class Provider:
        name = "fixture:limited-dashboard"
        def decide(self, context):
            observations = context["observations"]
            if not observations:
                return AnalysisDecision(action="query", query=query.to_dict())
            snapshot = observations[0]["payload"]
            if len(observations) == 1:
                return AnalysisDecision(action="dashboard", snapshot_id=snapshot["snapshot_id"], title="Por categoría")
            return AnalysisDecision(action="answer", answer="Una categoría visible.", citations=[snapshot["evidence"][0]["evidence_id"]])
    result = NativeAnalysisAgent(analysis=analysis, provider=Provider(), dashboard_proposer=bridge).answer(principal, "project", "Resumen limitado")
    proposal = store.proposals[0]
    plan = RenderPlan.from_dict(DataVIZRenderPlanCompiler().compile(
        proposal.candidate_semantic, proposal.candidate_presentation, proposal.candidate_interaction).body)
    runtime = materialize_runtime_results(plan, store.model, {}, query_runner=lambda executable:
                                         QueryExecutor(store.model, principal=principal).execute(executable, store.dataset))
    assert result["snapshots"][0]["rows"] == [{"category": "A", "result": 12}]
    assert result["snapshots"][0]["policy_decisions"] == ["default_limit applied: 1"]
    assert runtime["visuals"][plan.visuals[0].name]["field:orders.amount"] == [12]

