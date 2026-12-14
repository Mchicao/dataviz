
from __future__ import annotations

import json
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from unittest.mock import patch

import pytest

from apps.dataviz_service.mcp.adapter import MCPToolError
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.security.authorization import Permission
from apps.dataviz_service.tests.test_analysis_service import publish_head_model, sum_query
from apps.dataviz_service.tests.test_mcp_analysis import dashboard_adapter
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.analysis import StoredAnalysis, analysis_checksum
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)


class RecordingRepository:
    def __init__(self):
        self.records = []

    def save(self, principal, record):
        self.records.append(StoredAnalysis.model_validate_json(record.model_dump_json()))


def fixture():
    adapter, store, state = dashboard_adapter()
    repository = RecordingRepository()
    adapter._analysis._repository = repository
    return adapter, store, state, repository


def field(name="amount", data_type=DataType.INTEGER, entity="orders"):
    return Expression(kind="field_ref", entity=entity, name=name, data_type=data_type)


def aggregate(name="sum", entity="orders"):
    return Expression(kind="agg", name=name, children=(field(entity=entity),), data_type=DataType.INTEGER)


def propose(adapter, query):
    return adapter.call("analysis_propose_dashboard", project_id="project", query=query.to_dict(), title="Synthetic")


@pytest.mark.parametrize("apply_grant", [False, True])
@pytest.mark.parametrize("expiry_kind", ["principal", "snapshot"])
@pytest.mark.parametrize("stage", ["preview", "request-prepare"])
def test_expired_evidence_never_persists_or_applies(apply_grant, expiry_kind, stage):
    adapter, store, state = dashboard_adapter(apply_grant=apply_grant)
    original = state["head"]["checksum"]
    future = (adapter.principal.expires_at + timedelta(seconds=1)
              if expiry_kind == "principal" else datetime.now(UTC) + timedelta(minutes=6))
    method = "preview_operations" if stage == "preview" else "_prepare_operations"
    original_method = getattr(adapter, method)
    with patch("apps.dataviz_service.mcp.adapter.datetime", wraps=datetime) as clock, patch(
        "apps.dataviz_service.analysis.service.datetime", wraps=datetime,
    ) as analysis_clock:
        clock.now.side_effect = analysis_clock.now.side_effect = lambda tz=UTC: datetime.now(tz)
        calls = 0

        def expire(*args, **kwargs):
            nonlocal calls
            result = original_method(*args, **kwargs)
            calls += 1
            if stage == "preview" or calls == 2:
                clock.now.side_effect = analysis_clock.now.side_effect = lambda tz=UTC: future.astimezone(tz)
            return result

        setattr(adapter, method, expire)
        with pytest.raises(MCPToolError) as error:
            propose(adapter, sum_query())
    assert error.value.error_code == "MCP_ACCESS_DENIED"
    assert store.proposals == []
    assert state["head"]["checksum"] == original


@pytest.mark.parametrize("apply_grant", [False, True])
def test_version_editor_does_not_preserve_revoked_project_write_authority(apply_grant):
    adapter, store, state = dashboard_adapter(apply_grant=apply_grant)
    principal = adapter.principal
    store.upsert_role_assignment("tenant", principal.id, "version", "version", "editor")
    original = state["head"]["checksum"]
    prepare = adapter._prepare_operations
    calls = 0

    def revoke(*args, **kwargs):
        nonlocal calls
        result = prepare(*args, **kwargs)
        calls += 1
        if calls == 2:
            store.delete_role_assignment("tenant", principal.id, "project", "project")
        return result

    adapter._prepare_operations = revoke
    with pytest.raises(MCPToolError) as error:
        propose(adapter, sum_query())
    assert error.value.error_code == "MCP_ACCESS_DENIED"
    assert not adapter._authorization.is_authorized(principal, Permission.AUTHOR, adapter._resource("project"))
    assert store.proposals == []
    assert state["head"]["checksum"] == original


def test_version_apply_grant_does_not_preserve_revoked_project_apply_authority():
    adapter, store, state = dashboard_adapter(apply_grant=True)
    principal = adapter.principal
    store.upsert_permission_assignment("tenant", principal.id, "version", "version", "apply_authoring")
    original = state["head"]["checksum"]
    authorize = adapter._authorization.authorize_apply_authoring
    get_version = store.get_version
    armed = False

    def arm(*args, **kwargs):
        nonlocal armed
        authorize(*args, **kwargs)
        armed = True

    def revoke(*args, **kwargs):
        version = get_version(*args, **kwargs)
        if armed:
            store.delete_permission_assignment("tenant", principal.id, "project", "project", "apply_authoring")
        return version

    adapter._authorization.authorize_apply_authoring = arm
    store.get_version = revoke
    with pytest.raises(MCPToolError) as error:
        propose(adapter, sum_query())
    assert error.value.error_code == "MCP_ACCESS_DENIED"
    assert not adapter._authorization.is_apply_authoring_authorized(principal, adapter._resource("project"))
    assert len(store.proposals) == 1
    assert state["head"]["checksum"] == original


@pytest.mark.parametrize("scope", ["global", "page-workbook"])
def test_inherited_filters_reject_before_execution_or_artifact_persistence(scope):
    adapter, store, state, repository = fixture()
    condition = FilterCondition(
        filter_id="threshold", name="Threshold", target_field="orders.amount",
        operator=FilterOperator.GREATER_THAN, values=(10,), scope=FilterScope.WORKBOOK,
    )
    if scope == "global":
        interaction = InteractionIR(doc_id="project", global_filters=(condition,))
    else:
        state["head"]["presentation"] = PresentationIR(doc_id="project", pages=(
            PagePresentation(page_id="existing", name="Existing"),)).to_dict()
        interaction = InteractionIR(doc_id="project", pages=(
            PageInteractionSpec(page_id="existing", filters=(condition,)),))
    state["head"]["interaction"] = interaction.to_dict()
    publish_head_model(store, state)
    with pytest.raises(MCPToolError) as error:
        propose(adapter, sum_query())
    assert error.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert repository.records == store.proposals == []


@pytest.mark.parametrize("stage", ["before-preview", "after-preview", "request-reload"])
@pytest.mark.parametrize("change", ["metric", "same-checksum-version", "version-id-only", "version-number-only"])
def test_original_head_is_bound_through_preview_and_request_reload(stage, change):
    adapter, store, state, repository = fixture()
    store.model.metrics.append(Metric(name="GovernedTotal", expression=aggregate(), data_type=DataType.INTEGER))
    publish_head_model(store, state)
    query = QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="measure_ref", name="GovernedTotal"), alias="total")])
    original_checksum = state["head"]["checksum"]

    def advance():
        if change != "version-number-only":
            state["head"]["id"] = "version-2"
        if change != "version-id-only":
            state["head"]["version_number"] = 2
        if change == "metric":
            store.model.metrics[0] = Metric(name="GovernedTotal", expression=aggregate("max"), data_type=DataType.INTEGER)
            publish_head_model(store, state)
        else:
            store.dataset = Dataset.from_records("orders", [{"owner": "reader", "amount": 99}])
            assert state["head"]["checksum"] == original_checksum

    if stage == "request-reload":
        request = adapter.request_authoring_proposal

        def racing_request(**kwargs):
            load = adapter._load_head

            def racing_load(*args, **options):
                advance()
                return load(*args, **options)

            adapter._load_head = racing_load
            return request(**kwargs)

        adapter.request_authoring_proposal = racing_request
    else:
        preview = adapter.preview_operations

        def racing_preview(**kwargs):
            if stage == "before-preview":
                advance()
            result = preview(**kwargs)
            if stage == "after-preview":
                advance()
            return result

        adapter.preview_operations = racing_preview
    with pytest.raises(MCPToolError) as error:
        propose(adapter, query)
    assert error.value.error_code == "MCP_STATE_CONFLICT"
    assert store.executions == 1
    assert len(repository.records) == 1
    assert repository.records[0].snapshot.version_ref == "version"
    assert repository.records[0].snapshot.rows == ({"total": 20},)
    assert store.proposals == []


@pytest.mark.parametrize("kind", ["raw-grouped", "foreign-metric"])
def test_model_dependent_unsupported_shape_has_no_query_or_artifact_side_effects(kind):
    adapter, store, state, repository = fixture()
    if kind == "raw-grouped":
        store.model.metrics.append(Metric(name="RawAmount", expression=field(), data_type=DataType.INTEGER))
        owner = field("owner", DataType.STRING)
        query = QuerySpec(from_datasource="orders", select=[SelectItem(owner, alias="owner"), SelectItem(
            Expression(kind="measure_ref", name="RawAmount"), alias="amount")], group_by=[owner])
    else:
        store.model.entities.append(Entity(name="second", fields=[Field("amount", DataType.INTEGER)]))
        store.model.metrics.append(Metric(name="Foreign", expression=aggregate(entity="second"), data_type=DataType.INTEGER))
        query = QuerySpec(from_datasource="orders", select=[SelectItem(
            Expression(kind="measure_ref", name="Foreign"), alias="total")])
    publish_head_model(store, state)
    with pytest.raises(MCPToolError) as error:
        propose(adapter, query)
    assert error.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert repository.records == store.proposals == []


@pytest.mark.parametrize("missing", ["method", "semantic", "interaction"])
def test_incomplete_canonical_context_never_silently_trusts_analysis_context(missing):
    adapter, store, _, repository = fixture()
    context = adapter.authoring_head_context
    if missing == "method":
        adapter.authoring_head_context = None
    else:
        def incomplete(**kwargs):
            head = context(**kwargs)
            del head[missing]
            return head
        adapter.authoring_head_context = incomplete
    with pytest.raises(MCPToolError) as error:
        propose(adapter, sum_query())
    assert error.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.executions == 0
    assert repository.records == store.proposals == []


def test_query_execution_uses_the_preflight_version_even_if_head_advances():
    adapter, store, state, repository = fixture()
    run = adapter.analysis_query
    execute = store.execute_query
    executed_versions = []

    def advance_before_run(**kwargs):
        state["head"]["id"] = "version-2"
        state["head"]["version_number"] = 2
        return run(**kwargs)

    def record_version(tenant_id, version_id, query, *, principal):
        executed_versions.append(version_id)
        return execute(tenant_id, version_id, query, principal=principal)

    adapter.analysis_query = advance_before_run
    store.execute_query = record_version
    with pytest.raises(MCPToolError) as error:
        propose(adapter, sum_query())
    assert error.value.error_code == "MCP_STATE_CONFLICT"
    assert executed_versions == ["version"]
    assert repository.records[0].snapshot.version_ref == "version"
    assert store.proposals == []


def test_filters_targeting_existing_visuals_do_not_change_the_new_visual_query():
    adapter, store, state, repository = fixture()
    state["head"]["presentation"] = PresentationIR(doc_id="project", pages=(
        PagePresentation(page_id="existing", name="Existing", visuals=(
            VisualPresentation(visual_id="other-visual", intent=VisualIntentKind.TABLE),)),)).to_dict()
    state["head"]["interaction"] = InteractionIR(doc_id="project", global_filters=(
        FilterCondition(filter_id="targeted", name="Targeted", target_field="orders.amount",
                        operator=FilterOperator.GREATER_THAN, values=(10,),
                        target_visual_ids=("other-visual",)),)).to_dict()
    publish_head_model(store, state)
    result = propose(adapter, sum_query())
    assert result["snapshot"]["rows"] == [{"total": 20}]
    executable = assert_runtime_matches(adapter, store, repository, result)
    assert executable.filters == []


def test_preflight_does_not_drop_query_policy_decisions_or_change_observed_query_identity():
    adapter, store, _, repository = fixture()
    query = replace(sum_query(), limit=1001)
    expected = adapter._analysis.plan_query(query)
    result = propose(adapter, query)
    assert result["snapshot"]["policy_decisions"] == ["limit clamped: 1001 -> 1000"]
    assert result["snapshot"]["columns"] == ["total"]
    assert result["snapshot"]["query_hash"] == analysis_checksum(expected.to_dict())
    assert_runtime_matches(adapter, store, repository, result)


def assert_runtime_matches(adapter, store, repository, result):
    pending = store.proposals[-1]
    semantic = SemanticModel.from_dict(json.loads(json.dumps(pending.candidate_semantic.to_dict())))
    presentation = PresentationIR.from_dict(json.loads(json.dumps(pending.candidate_presentation.to_dict())))
    interaction = InteractionIR.from_dict(json.loads(json.dumps(pending.candidate_interaction.to_dict())))
    plan = RenderPlan.from_dict(DataVIZRenderPlanCompiler(origin="unknown").compile(semantic, presentation, interaction).body)
    visual = next(item for item in plan.visuals if item.name.startswith("analysis-"))
    executable = adapter._analysis.plan_query(visual.query)
    actual = QueryExecutor(semantic, principal=adapter.principal).execute(executable, store.dataset)
    snapshot = result["snapshot"]
    assert [tuple(row.values()) for row in snapshot["rows"]] == [tuple(row.values()) for row in actual.rows]
    assert snapshot["version_ref"] == "version"
    assert snapshot["source_refs"] == ["version:version/datasource:orders"]
    assert snapshot["evidence"][0]["content_hash"] == analysis_checksum({"columns": snapshot["columns"], "rows": snapshot["rows"]})
    proposed = presentation.pages[-1].visuals[0]
    assert proposed.properties["source_version_ref"] == snapshot["version_ref"]
    assert proposed.properties["analysis_query_hash"] == snapshot["query_hash"]
    assert repository.records[0].snapshot.query_hash == analysis_checksum(repository.records[0].query)
    return executable


@pytest.mark.parametrize("op,values,expected", [("eq", [None], 9), ("eq", [True], 12), ("in", [False, None], 17)])
def test_supported_null_boolean_filters_keep_observed_evidence(op, values, expected):
    adapter, store, state, repository = fixture()
    store.model.entities[0].fields.append(Field("flag", DataType.BOOLEAN))
    store.dataset = Dataset.from_records("orders", [
        {"owner": "reader", "amount": 12, "flag": True},
        {"owner": "reader", "amount": 8, "flag": False},
        {"owner": "reader", "amount": 9, "flag": None},
        {"owner": "other", "amount": 900, "flag": True},
    ])
    publish_head_model(store, state)
    query = sum_query()
    query.filters.append(Predicate(op=op, expression=field("flag", DataType.BOOLEAN), values=values))
    result = propose(adapter, query)
    assert result["snapshot"]["rows"] == [{"total": expected}]
    executable = assert_runtime_matches(adapter, store, repository, result)
    assert executable.filters[0].values == values


@pytest.mark.parametrize("limit", [1, 2, 1001])
def test_supported_nested_window_defaults_grouping_and_limit_keep_observed_evidence(limit):
    adapter, store, state, repository = fixture()
    store.model.entities[0].fields.append(Field("category", DataType.STRING))
    store.dataset = Dataset.from_records("orders", [
        {"owner": "reader", "amount": 12, "category": "a"},
        {"owner": "reader", "amount": 8, "category": "b"},
        {"owner": "reader", "amount": 9, "category": "b"},
        {"owner": "other", "amount": 900, "category": "c"},
    ])
    store.model.parameters.append(Parameter(name="multiplier", data_type=DataType.INTEGER, default_value=2))
    store.model.metrics.extend([
        Metric(name="Base", expression=aggregate(), data_type=DataType.INTEGER),
        Metric(name="Window", expression=Expression(kind="window", name="sum", children=(
            Expression(kind="measure_ref", name="Base"),)), data_type=DataType.INTEGER),
        Metric(name="Nested", expression=Expression(kind="binary", op="mul", children=(
            Expression(kind="measure_ref", name="Window"), Expression(kind="parameter_ref", name="multiplier"),)), data_type=DataType.INTEGER),
    ])
    publish_head_model(store, state)
    category = field("category", DataType.STRING)
    query = QuerySpec(from_datasource="orders", select=[SelectItem(category, alias="category"), SelectItem(
        Expression(kind="measure_ref", name="Nested"), alias="metric")], group_by=[category], limit=limit)
    result = propose(adapter, query)
    assert [tuple(row.values()) for row in result["snapshot"]["rows"]] == [("a", 58), ("b", 58)][:limit]
    executable = assert_runtime_matches(adapter, store, repository, result)
    assert executable.limit == min(limit, 1000)
    assert len(executable.group_by) == 1
    assert executable.parameters == {}
