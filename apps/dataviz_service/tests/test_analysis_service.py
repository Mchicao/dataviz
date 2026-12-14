from __future__ import annotations

import hashlib
import json
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace

import pytest

from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, Scope
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.query_planner import PolicyViolationError
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.query_ast import QueryPolicy, QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    RLSIntent,
    SemanticModel,
)


class FixtureStore(InMemoryAuthorizationRepository):

    def __init__(self):
        super().__init__()
        self.executions = 0
        self.requests = 0
        self.revoke_on_execution = False
        owner = Expression(kind="field_ref", entity="orders", name="owner", data_type=DataType.STRING)
        identity = Expression(kind="principal", name="id", data_type=DataType.STRING)
        restriction = Expression(kind="binary", op="eq", children=(owner, identity), data_type=DataType.BOOLEAN)
        self.model = SemanticModel(
            schema_version=MODEL_SCHEMA_VERSION, name="fixture",
            entities=[Entity(name="orders", fields=[Field("owner", DataType.STRING), Field("amount", DataType.INTEGER)])],
            rls_intents=[RLSIntent(name="owner_only", entity="orders", expression=restriction)],
        )
        self.dataset = Dataset.from_records("orders", [
            {"owner": "reader", "amount": 12}, {"owner": "other", "amount": 900},
            {"owner": "reader", "amount": 8},
        ])

    def consume_api_request(self, tenant_id):
        self.requests += 1

    def get_authoring_state(self, tenant_id, project_id):
        assert tenant_id == "tenant" and project_id == "project"
        return {"head": {"id": "version", "semantic": self.model.to_dict()}}

    def get_version(self, tenant_id, version_id):
        assert tenant_id == "tenant"
        return SimpleNamespace(project_id="other-project" if version_id == "foreign" else "project")

    def execute_query(self, tenant_id, version_id, query, *, principal):
        assert tenant_id == principal.tenant_id == "tenant"
        self.executions += 1
        if self.revoke_on_execution:
            self.roles.clear()
        return QueryExecutor(self.model, principal=principal).execute(query, self.dataset)


def analysis_fixture(*, policy=None):
    store = FixtureStore()
    auth = AuthorizationService(store)
    auth.grant(RoleAssignment(
        principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
        scope=ResourceScope.PROJECT, resource_id="project",
    ))
    principal = Principal(
        id="reader", tenant_id="tenant", issuer="https://issuer.invalid", audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ}), expires_at=datetime.now(UTC) + timedelta(hours=1),
    )
    return store, auth, principal, AnalysisService(authorization=auth, store=store, policy=policy)


def sum_query():
    amount = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
    return QuerySpec(from_datasource="orders", select=[SelectItem(
        Expression(kind="agg", name="sum", children=(amount,), data_type=DataType.INTEGER), alias="total",
    )])


class HeadContextAdapter:

    def __init__(self, inner: DataVizMCPAdapter, store) -> None:
        self._inner = inner
        self._store = store

    def inspect_project(self, *, project_id):
        return self._inner.inspect_project(project_id=project_id)

    def preview_operations(self, **kwargs):
        return self._inner.preview_operations(**kwargs)

    def request_authoring_proposal(self, **kwargs):
        return self._inner.request_authoring_proposal(**kwargs)

    def authoring_head_context(self, *, project_id):
        head = self._store.get_authoring_state(self._inner.principal.tenant_id, project_id)["head"]
        return {"semantic": head["semantic"], "interaction": head["interaction"]}


def publish_head_model(store, state) -> None:
    state["head"]["semantic"] = store.model.to_dict()
    state["head"]["checksum"] = publication_version_checksum(
        state["head"]["semantic"], state["head"]["presentation"], state["head"]["interaction"])


def verified_dashboard_fixture():
    principal_scopes = frozenset({Scope.READ, Scope.WRITE})
    store, auth, reader, service = analysis_fixture()
    principal = reader.model_copy(update={"scopes": principal_scopes})
    auth.grant(RoleAssignment(principal_id=principal.id, tenant_id=principal.tenant_id,
                              role=Role.EDITOR, scope=ResourceScope.PROJECT, resource_id="project"))
    state = {"head": {"id": "version", "version_number": 1, "semantic": store.model.to_dict(),
                      "presentation": PresentationIR(doc_id="project").to_dict(),
                      "interaction": InteractionIR(doc_id="project").to_dict(),
                      "checksum": publication_version_checksum(
                          store.model.to_dict(), PresentationIR(doc_id="project").to_dict(),
                          InteractionIR(doc_id="project").to_dict())}}
    store.get_authoring_state = lambda tenant, project: state
    store.proposals = []
    def save(proposal):
        store.proposals.append(proposal)
        return proposal
    store.save_agent_proposal = save
    def adapter_factory(actor):
        inner = DataVizMCPAdapter(principal=actor, store=store, authorization=auth,
                                  knowledge=None, knowledge_repository=None, connector_registry=lambda: {},
                                  analysis=service)
        return HeadContextAdapter(inner, store)
    return store, principal, service, state, DashboardProposalBridge(adapter_factory)


def grouped_owner_query() -> QuerySpec:
    owner = Expression(kind="field_ref", entity="orders", name="owner", data_type=DataType.STRING)
    amount = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
    return QuerySpec(
        from_datasource="orders",
        select=[SelectItem(owner, alias="owner"),
                SelectItem(Expression(kind="agg", name="sum", children=(amount,), data_type=DataType.INTEGER), alias="total")],
        group_by=[owner],
    )


def test_bridge_rejects_grouped_measure_that_the_visual_would_compile_ungrouped():
    store, principal, service, state, bridge = verified_dashboard_fixture()
    from core.contracts.semantic_ir import Metric

    store.model.metrics.append(Metric(
        name="RawAmount", data_type=DataType.INTEGER,
        expression=Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER),
    ))
    publish_head_model(store, state)
    query = grouped_owner_query()
    query.select[1] = SelectItem(
        Expression(kind="measure_ref", name="RawAmount", data_type=DataType.INTEGER), alias="total")
    snapshot = service.run(principal, "project", query)
    assert snapshot.rows == ({"owner": "reader", "total": 12},)
    with pytest.raises(ValueError, match="difiere"):
        bridge(principal, "project", snapshot, service.plan_query(query), "Por owner")
    assert store.proposals == []


def test_bridge_rejects_grouping_by_the_selected_aggregate():
    store, principal, service, state, bridge = verified_dashboard_fixture()
    amount = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
    total = Expression(kind="agg", name="sum", children=(amount,), data_type=DataType.INTEGER)
    query = QuerySpec(from_datasource="orders", select=[SelectItem(total, alias="total")], group_by=[total])
    snapshot = service.run(principal, "project", query)
    assert snapshot.rows == ({"total": 12}, {"total": 8})
    with pytest.raises(ValueError, match="dimensión de agrupación"):
        bridge(principal, "project", snapshot, service.plan_query(query), "Total agrupado")
    assert store.proposals == []


def test_bridge_rejects_repeated_selected_expressions():
    amount = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
    total = Expression(kind="agg", name="sum", children=(amount,), data_type=DataType.INTEGER)
    query = QuerySpec(from_datasource="orders",
                      select=[SelectItem(total, alias="primero"), SelectItem(total, alias="segundo")])
    with pytest.raises(ValueError, match="misma expresión"):
        DashboardProposalBridge.validate_query(query)


def test_bridge_accepts_faithful_grouped_and_scalar_proposals_with_verification_active():
    store, principal, service, state, bridge = verified_dashboard_fixture()
    grouped = grouped_owner_query()
    snapshot = service.run(principal, "project", grouped)
    result = bridge(principal, "project", snapshot, service.plan_query(grouped), "Por owner")
    assert store.proposals[0].status == "pending"
    assert result["proposal"]["proposal_id"] == store.proposals[0].proposal_id
    scalar = sum_query()
    scalar_snapshot = service.run(principal, "project", scalar)
    bridge(principal, "project", scalar_snapshot, service.plan_query(scalar), "Total visible")
    assert len(store.proposals) == 2
    assert store.proposals[1].candidate_presentation.pages[0].visuals[0].bindings[0].field_name == "orders.amount"


def test_snapshot_matches_rls_result_and_citable_hash():
    store, _, principal, service = analysis_fixture()
    snapshot = service.run(principal, "project", sum_query())
    assert snapshot.rows == ({"total": 20},)
    assert snapshot.columns == ("total",)
    assert snapshot.freshness == "unknown"
    payload = {"columns": snapshot.columns, "rows": snapshot.rows}
    expected = hashlib.sha256(json.dumps(payload, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    assert snapshot.evidence[0].content_hash == expected
    assert snapshot.version_ref == "version"
    assert snapshot.created_at < snapshot.expires_at
    assert store.executions == 1


def test_foreign_project_and_foreign_version_never_execute():
    store, _, principal, service = analysis_fixture()
    for project, version in [("other-project", None), ("project", "foreign")]:
        with pytest.raises(AccessDeniedError):
            service.run(principal, project, sum_query(), version_id=version)
    assert store.executions == 0


def test_expiry_scope_and_revocation_deny_result():
    store, _, principal, service = analysis_fixture()
    with pytest.raises(AccessDeniedError):
        service.run(principal.model_copy(update={"expires_at": datetime.now(UTC) - timedelta(seconds=1)}), "project", sum_query())
    with pytest.raises(AccessDeniedError):
        service.run(principal.model_copy(update={"scopes": frozenset()}), "project", sum_query())
    store.revoke_on_execution = True
    with pytest.raises(AccessDeniedError):
        service.run(principal, "project", sum_query())


def test_policy_denied_field_and_limit_are_observable():
    store, _, principal, service = analysis_fixture(policy=QueryPolicy(
        denied_fields=frozenset({"amount"}), max_limit=1, require_non_empty_select=True,
    ))
    with pytest.raises(PolicyViolationError):
        service.run(principal, "project", sum_query())
    assert store.executions == 0
    _, _, principal, service = analysis_fixture(policy=QueryPolicy(max_limit=1, default_limit=1))
    query = QuerySpec(from_datasource="orders", select=[SelectItem(Expression(kind="field_ref", name="amount"))], limit=100)
    snapshot = service.run(principal, "project", query)
    assert snapshot.rows == ({"amount": 12},)
    assert snapshot.policy_decisions


def test_empty_dataset_keeps_columns_and_implicit_select_is_denied():
    store, _, principal, service = analysis_fixture()
    store.dataset = Dataset.from_records("orders", [], columns=("owner", "amount"))
    query = QuerySpec(from_datasource="orders", select=[SelectItem(Expression(kind="field_ref", name="amount"))])
    assert service.run(principal, "project", query).columns == ("amount",)
    with pytest.raises(PolicyViolationError):
        service.run(principal, "project", QuerySpec(from_datasource="orders"))


def test_typed_boundary_rejects_sql_and_historical_context_schema():
    _, _, principal, service = analysis_fixture()
    with pytest.raises(TypeError):
        QuerySpec.from_dict({"from_datasource": "orders", "raw_sql": "select *"})
    with pytest.raises(ValueError):
        service.context(principal, "project", version_id="old-version")


def test_snapshot_reuse_rejects_expiry_identity_and_changed_policy():
    store, auth, principal, service = analysis_fixture()
    snapshot = service.run(principal, "project", sum_query())
    service.validate_snapshot(principal, snapshot)
    with pytest.raises(AccessDeniedError):
        service.validate_snapshot(principal, snapshot.model_copy(update={"expires_at": datetime.now(UTC) - timedelta(seconds=1)}))
    auth.grant(RoleAssignment(principal_id="reader", tenant_id="tenant", role=Role.EDITOR,
                             scope=ResourceScope.PROJECT, resource_id="project"))
    with pytest.raises(AccessDeniedError):
        service.validate_snapshot(principal, snapshot)
    assert store.executions == 1


@pytest.mark.parametrize("revoke", [True, False], ids=["revoked", "policy-changed"])
def test_freshness_lookup_cannot_return_rows_after_access_changes(revoke):
    store, auth, principal, _ = analysis_fixture()

    def observe(identity, project_id, version_id, datasource):
        assert (identity, project_id, version_id, datasource) == (
            principal, "project", "version", "orders",
        )
        if revoke:
            store.roles.clear()
        else:
            auth.grant(RoleAssignment(
                principal_id="reader", tenant_id="tenant", role=Role.EDITOR,
                scope=ResourceScope.PROJECT, resource_id="project",
            ))
        return None

    service = AnalysisService(authorization=auth, store=store, source_observer=observe)
    with pytest.raises(AccessDeniedError):
        service.run(principal, "project", sum_query())
    assert store.executions == 1
