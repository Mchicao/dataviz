from __future__ import annotations

import json
import threading
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from typing import Any

import pytest

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    IdempotencyConflictError,
    Scope,
    Version,
)
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter, MCPToolError
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    AuthorizationService,
    InMemoryAuthorizationRepository,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from core.authoring.interaction_operations import materialize_interactions
from core.authoring.operations import add_parameter, materialize
from core.authoring.presentation_operations import materialize_presentation
from core.contracts.custom_visual import custom_visual_capabilities
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)


@dataclass(frozen=True)
class FakeAsset:
    asset_id: str
    display_name: str


@dataclass(frozen=True)
class FakeAssetListEnvelope:
    schema_version: str
    as_of: datetime
    tenant_id: str
    asset_kind: Any
    limit: int
    offset: int
    has_more: bool
    items: list[FakeAsset]


@dataclass(frozen=True)
class FakeAssetEnvelope:
    schema_version: str
    as_of: datetime
    tenant_id: str
    asset: FakeAsset


@dataclass(frozen=True)
class FakeMetricEnvelope:
    schema_version: str
    as_of: datetime
    tenant_id: str
    metric: dict[str, Any]
    used_by: list[dict[str, Any]]
    business_rules: list[dict[str, Any]]
    insights: list[dict[str, Any]]
    lineage_depth: int = 1
    lineage_truncated: bool = False


class FakeKnowledgeRepository:
    def __init__(self) -> None:
        self.refs = {
            "asset-a": "project-a-v1",
            "asset-b": "project-b-v1",
            "asset-c": "project-a-v1",
        }

    def get_asset_version_ref(self, tenant_id: str, asset_id: str) -> str | None:
        assert tenant_id == "tenant-a"
        return self.refs.get(asset_id)


class FakeKnowledgeService:
    def __init__(self) -> None:
        self.assets = {
            "asset-b": FakeAsset("asset-b", "Foreign project asset"),
            "asset-a": FakeAsset("asset-a", "Allowed asset"),
            "asset-c": FakeAsset("asset-c", "Second allowed asset"),
        }

    def list_assets(self, principal: Principal, resource: Any, **kwargs: Any) -> FakeAssetListEnvelope:
        assert principal.tenant_id == resource.tenant_id == "tenant-a"
        assert kwargs.get("project_id") == resource.project_id
        requested_limit = kwargs.get("limit", 50)
        offset = kwargs.get("offset", 0)
        page_size = requested_limit
        refs = FakeKnowledgeRepository().refs
        all_assets = [asset for asset in self.assets.values()
                      if refs[asset.asset_id].startswith(resource.project_id + "-v")]
        items = all_assets[offset : offset + page_size]
        return FakeAssetListEnvelope(
            schema_version="1.0.0",
            as_of=datetime.now(UTC),
            tenant_id="tenant-a",
            asset_kind=kwargs.get("asset_kind"),
            limit=page_size,
            offset=offset,
            has_more=offset + len(items) < len(all_assets),
            items=items,
        )

    def get_asset(self, principal: Principal, resource: Any, *, asset_id: str) -> FakeAssetEnvelope:
        assert principal.tenant_id == resource.tenant_id == "tenant-a"
        return FakeAssetEnvelope(
            schema_version="1.0.0",
            as_of=datetime.now(UTC),
            tenant_id="tenant-a",
            asset=self.assets[asset_id],
        )

    def get_metric(self, principal: Principal, resource: Any, *, metric_id: str,
                   project_id: str | None = None) -> FakeMetricEnvelope:
        assert principal.tenant_id == resource.tenant_id == "tenant-a"
        assert project_id == resource.project_id
        version_id = "project-b-v1" if metric_id == "foreign" else "project-a-v1"
        return FakeMetricEnvelope(
            schema_version="1.0.0",
            as_of=datetime.now(UTC),
            tenant_id="tenant-a",
            metric={"metric_id": metric_id, "canonical_version_id": version_id},
            used_by=[],
            business_rules=[],
            insights=[],
        )


class FakeStore:
    def __init__(self, state: dict[str, Any]) -> None:
        self.state = state
        self.proposals: list[Any] = []
        self.requests = 0
        self.version_projects = {
            "project-a-v1": "project-a",
            "project-b-v1": "project-b",
        }

    def consume_api_request(self, tenant_id: str) -> None:
        assert tenant_id == "tenant-a"
        self.requests += 1

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        assert tenant_id == "tenant-a"
        if project_id != "project-a":
            raise AssertionError("authorization must run before state access")
        return self.state

    def get_version(self, tenant_id: str, version_id: str) -> Any:
        assert tenant_id == "tenant-a"
        project_id = self.version_projects.get(version_id)
        if project_id is None:
            from apps.dataviz_service.contracts import ResourceNotFoundError

            raise ResourceNotFoundError("Version", version_id)
        return SimpleNamespace(project_id=project_id)

    def save_agent_proposal(self, proposal: Any) -> Any:
        self.proposals.append(proposal)
        return proposal


class StaleStore(FakeStore):
    def save_agent_proposal(self, proposal: Any) -> Any:
        raise IdempotencyConflictError("stale head with database details that must not escape")


class ApplyingStore(FakeStore):

    def __init__(self, state: dict[str, Any]) -> None:
        super().__init__(state)
        self._cas_lock = threading.Lock()
        self.applied: list[dict[str, Any]] = []
        head = state["head"]
        self.versions: dict[int, dict[str, Any]] = {
            head["version_number"]: {
                "id": head["id"],
                "checksum": head["checksum"],
                "semantic": head["semantic"],
                "presentation": head["presentation"],
                "interaction": head["interaction"],
            }
        }

    def _record(self, head: dict[str, Any]) -> None:
        self.versions[head["version_number"]] = {
            "id": head["id"],
            "checksum": head["checksum"],
            "semantic": head["semantic"],
            "presentation": head["presentation"],
            "interaction": head["interaction"],
        }
        self.state["head"] = head
        self.state.setdefault("history", []).append(head)

    def _candidate(self, semantic_ops: list[Any], presentation_ops: list[Any],
                   interaction_ops: list[Any]) -> tuple[SemanticModel, PresentationIR, InteractionIR, str]:
        current = self.versions[max(self.versions)]
        semantic = materialize(SemanticModel.from_dict(current["semantic"]), semantic_ops)
        presentation = materialize_presentation(
            PresentationIR.from_dict(current["presentation"]), presentation_ops)
        interaction = materialize_interactions(
            InteractionIR.from_dict(current["interaction"]), interaction_ops)
        checksum = publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict())
        return semantic, presentation, interaction, checksum

    def apply_authoring_operations_to_draft(
        self, tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
        base_version: int, base_checksum: str, semantic_ops: list[Any],
        presentation_ops: list[Any], interaction_ops: list[Any], message: str = "",
        can_manage_rls: bool = False,
        applied_proposal_id: str | None = None,
    ) -> Version:
        with self._cas_lock:
            return self._apply_authoring_operations_to_draft(
                tenant_id, project_id, principal_id=principal_id, idempotency_key=idempotency_key,
                base_version=base_version, base_checksum=base_checksum, semantic_ops=semantic_ops,
                presentation_ops=presentation_ops, interaction_ops=interaction_ops, message=message,
                can_manage_rls=can_manage_rls)

    def _apply_authoring_operations_to_draft(
        self, tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
        base_version: int, base_checksum: str, semantic_ops: list[Any],
        presentation_ops: list[Any], interaction_ops: list[Any], message: str = "",
        can_manage_rls: bool = False,
        applied_proposal_id: str | None = None,
    ) -> Version:
        number = max(self.versions)
        parent = self.versions[number]
        if base_version != number or base_checksum != parent["checksum"]:
            raise IdempotencyConflictError("The authoring base is stale.")
        semantic, presentation, interaction, checksum = self._candidate(
            semantic_ops, presentation_ops, interaction_ops
        )
        version_id = f"author-{idempotency_key}"
        head = {
            "id": version_id, "version_number": number + 1, "checksum": checksum,
            "semantic": semantic.to_dict(), "presentation": presentation.to_dict(),
            "interaction": interaction.to_dict(), "parent_version_id": parent["id"],
            "created_by": principal_id, "message": message, "created_at": datetime.now(UTC),
        }
        self._record(head)
        self.applied.append({
            "idempotency_key": idempotency_key, "principal_id": principal_id,
            "base_version": base_version, "message": message,
            "can_manage_rls": can_manage_rls,
        })
        return Version(id=version_id, project_id=project_id, version_number=number + 1,
                       checksum=checksum, is_active=True, created_at=datetime.now(UTC))

    def rollback_authoring_to_draft(
        self, tenant_id: str, project_id: str, *, principal_id: str, idempotency_key: str,
        base_version: int, base_checksum: str, target_version: int, message: str = "",
        can_manage_rls: bool = False,
    ) -> Version:
        number = max(self.versions)
        parent = self.versions[number]
        if base_version != number or base_checksum != parent["checksum"]:
            raise IdempotencyConflictError("The authoring base is stale.")
        if target_version >= base_version:
            raise IdempotencyConflictError("Rollback target must precede the current base.")
        target = self.versions[target_version]
        head = {
            "id": f"rollback-{idempotency_key}", "version_number": number + 1,
            "checksum": target["checksum"], "semantic": target["semantic"],
            "presentation": target["presentation"], "interaction": target["interaction"],
            "parent_version_id": parent["id"], "created_by": principal_id,
            "message": message, "created_at": datetime.now(UTC),
        }
        self._record(head)
        return Version(id=head["id"], project_id=project_id, version_number=number + 1,
                       checksum=target["checksum"], is_active=True, created_at=datetime.now(UTC))


class ConflictingApplyStore(ApplyingStore):

    def apply_authoring_operations_to_draft(self, *args: Any, **kwargs: Any) -> Any:
        raise IdempotencyConflictError("the head moved after the proposal was saved")


class ExplodingStore(FakeStore):
    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        raise RuntimeError("postgresql://user:top-secret@db.internal/prod")


class TwoProjectStore(ApplyingStore):

    def __init__(self, states: dict[str, dict[str, Any]]) -> None:
        super().__init__(states["project-a"])
        self.states = states

    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        assert tenant_id == "tenant-a"
        if project_id not in self.states:
            raise AssertionError("authorization must run before state access")
        return self.states[project_id]


def _state() -> dict[str, Any]:
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="mcp-base")
    presentation = PresentationIR(
        doc_id="doc-project-a",
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id="doc-project-a",
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    head = {
        "id": "project-a-v1",
        "version_number": 1,
        "checksum": checksum,
        "semantic": semantic.to_dict(),
        "presentation": presentation.to_dict(),
        "interaction": interaction.to_dict(),
        "parent_version_id": None,
        "created_by": "human-seed",
        "message": "seed",
        "created_at": datetime.now(UTC),
    }
    return {
        "project_id": "project-a",
        "published_version": None,
        "head": head,
        "history": [head],
    }


def _second_project_state() -> dict[str, Any]:
    state = _state()
    state["project_id"] = "project-b"
    head = state["head"]
    head["id"] = "project-b-v1"
    head["semantic"]["name"] = "mcp-second"
    head["checksum"] = publication_version_checksum(
        head["semantic"], head["presentation"], head["interaction"]
    )
    state["history"] = [head]
    return state


def _principal(*, expires_at: datetime | None = None) -> Principal:
    return Principal(
        id="agent-a",
        tenant_id="tenant-a",
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=expires_at or datetime.now(UTC) + timedelta(hours=1),
    )


def _adapter(
    *,
    store: FakeStore | None = None,
    connector_registry: Any = to_registry_dict,
    principal: Principal | None = None,
    apply_grant: bool = False,
) -> DataVizMCPAdapter:
    effective_principal = principal or _principal()
    repository = InMemoryAuthorizationRepository()
    authorization = AuthorizationService(repository)
    authorization.grant(
        RoleAssignment(
            principal_id=effective_principal.id,
            tenant_id=effective_principal.tenant_id,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="project-a",
        )
    )
    if apply_grant:
        repository.upsert_permission_assignment(
            effective_principal.tenant_id,
            effective_principal.id,
            ResourceScope.PROJECT.value,
            "project-a",
            APPLY_AUTHORING_PERMISSION,
        )
    return DataVizMCPAdapter(
        principal=effective_principal,
        store=store or FakeStore(_state()),
        authorization=authorization,
        knowledge=FakeKnowledgeService(),
        knowledge_repository=FakeKnowledgeRepository(),
        connector_registry=connector_registry,
    )


def _parameter_op(name: str = "Region") -> dict[str, Any]:
    return add_parameter(Parameter(name=name, data_type=DataType.STRING)).to_dict()


def _discovery_adapter(*, field_names: list[str] | None = None) -> DataVizMCPAdapter:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="Sales model",
        entities=[Entity(name="Orders", fields=[
            Field(name, DataType.INTEGER, description="Sales amount " + "x" * 1000)
            for name in (field_names if field_names is not None else [f"Revenue {index:03}" for index in range(120)])
        ])],
        metrics=[Metric(name="Total revenue", entity="Orders", data_type=DataType.INTEGER,
                        expression=Expression(kind="literal", value=1, data_type=DataType.INTEGER))],
    )
    return _adapter(store=FakeStore(_state_with_semantic(model)))


def _state_with_semantic(model: SemanticModel) -> dict[str, Any]:
    state = _state()
    state["head"]["semantic"] = model.to_dict()
    state["head"]["checksum"] = publication_version_checksum(
        model.to_dict(), state["head"]["presentation"], state["head"]["interaction"],
    )
    return state


def _custom_visual_state() -> dict[str, Any]:
    return _state_with_semantic(SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="Sales model",
        entities=[Entity(name="Orders", fields=[
            Field("Region", DataType.STRING),
            Field("Sales", DataType.INTEGER),
        ])],
    ))


def test_semantic_discovery_searches_pages_canonical_fields_without_formulas():
    adapter = _discovery_adapter()
    first = adapter.call("search_semantic_elements", project_id="project-a", search="REVENUE", target="field", limit=25)
    assert first["total"] == 120
    assert first["version_id"] == "project-a-v1"
    assert first["next_offset"] == 25
    assert first["has_more"] is True
    assert [item["name"] for item in first["items"]] == [f"Revenue {index:03}" for index in range(25)]
    assert all(item["entity"] == "Orders" and item["data_type"] == "integer" for item in first["items"])
    assert all(len(item["description"]) == 256 and item["description_truncated"] for item in first["items"])
    second = adapter.call("search_semantic_elements", project_id="project-a", search="revenue", target="field",
                          limit=25, offset=first["next_offset"], version_id=first["version_id"])
    assert second["items"][0]["name"] == "Revenue 025"
    metric = adapter.call("search_semantic_elements", project_id="project-a", target="metric")
    assert metric["total"] == 1 and metric["items"][0]["name"] == "Total revenue"
    assert "expression" not in metric["items"][0]
    empty = adapter.call("search_semantic_elements", project_id="project-a", target="field", entity="Unknown")
    assert empty["total"] == 0 and empty["next_offset"] is None


def test_semantic_discovery_budget_paging_never_skips_matches():
    names = [f"Field {index:03} " + "界" * 1000 for index in range(40)]
    adapter = _discovery_adapter(field_names=names)
    first = adapter.call("search_semantic_elements", project_id="project-a", target="field", limit=100)
    assert len(json.dumps(first, ensure_ascii=False).encode("utf-8")) <= 65536
    assert first["total"] == 40 and first["truncated_by_budget"] is True
    assert first["next_offset"] == len(first["items"])
    seen = [item["name"] for item in first["items"]]
    offset = first["next_offset"]
    while offset is not None:
        page = adapter.call("search_semantic_elements", project_id="project-a", target="field", limit=100, offset=offset)
        seen.extend(item["name"] for item in page["items"])
        offset = page["next_offset"]
    assert seen == names


@pytest.mark.parametrize("kwargs,code", [
    ({"limit": True}, "MCP_INVALID_ARGUMENT"), ({"limit": 101}, "MCP_INVALID_ARGUMENT"),
    ({"offset": -1}, "MCP_INVALID_ARGUMENT"), ({"search": "x" * 201}, "MCP_INVALID_ARGUMENT"),
    ({"target": "datasource"}, "MCP_INVALID_ARGUMENT"),
    ({"version_id": "project-b-v1"}, "MCP_RESOURCE_UNAVAILABLE"),
    ({"version_id": "missing"}, "MCP_RESOURCE_UNAVAILABLE"),
])
def test_semantic_discovery_rejects_invalid_input_and_foreign_version(kwargs, code):
    with pytest.raises(MCPToolError) as rejected:
        _discovery_adapter().call("search_semantic_elements", project_id="project-a", **kwargs)
    assert rejected.value.error_code == code


def test_semantic_discovery_reauthorizes_after_model_load_and_denies_other_project():
    adapter = _discovery_adapter()
    original = adapter._store.get_authoring_state
    def revoke(tenant_id, project_id):
        result = original(tenant_id, project_id)
        adapter._authorization._repository.roles.clear()
        return result
    adapter._store.get_authoring_state = revoke
    with pytest.raises(MCPToolError) as rejected:
        adapter.call("search_semantic_elements", project_id="project-a")
    assert rejected.value.error_code == "MCP_ACCESS_DENIED"
    with pytest.raises(MCPToolError) as rejected:
        _discovery_adapter().call("search_semantic_elements", project_id="project-b")
    assert rejected.value.error_code == "MCP_ACCESS_DENIED"


def test_semantic_discovery_pins_current_head_and_handles_end_of_catalog():
    adapter = _discovery_adapter()
    adapter._store.version_projects["old-version"] = "project-a"
    with pytest.raises(MCPToolError) as rejected:
        adapter.call("search_semantic_elements", project_id="project-a", version_id="old-version")
    assert rejected.value.error_code == "MCP_STATE_CONFLICT"
    page = adapter.call("search_semantic_elements", project_id="project-a", target="field", offset=999)
    assert page["total"] == 120
    assert page["items"] == []
    assert page["has_more"] is False and page["next_offset"] is None


def test_semantic_discovery_rejects_identity_that_cannot_fit_without_truncation():
    adapter = _discovery_adapter(field_names=["x" * 70_000])
    with pytest.raises(MCPToolError) as rejected:
        adapter.call("search_semantic_elements", project_id="project-a", target="field")
    assert rejected.value.error_code == "MCP_DISCOVERY_TOO_LARGE"


def _custom_visual_op(*, max_data_points: int = 1000) -> dict[str, Any]:
    return {
        "kind": "add",
        "target": "visual",
        "name": "viz-custom-1",
        "page_id": "page-1",
        "payload": {
            "visual_id": "viz-custom-1",
            "intent": "custom_visual",
            "title": "Custom mixto",
            "geometry": {"x": 24, "y": 24, "width": 400, "height": 300},
            "bindings": [
                {"binding_id": "bx", "field_name": "Region", "role": "x_axis"},
                {"binding_id": "by", "field_name": "Sales", "role": "y_axis"},
            ],
            "properties": {
                "custom_visual_spec": {
                    "schema_version": "1.0.0",
                    "max_data_points": max_data_points,
                    "layers": [
                        {"mark": "bar", "x_role": "x_axis", "y_role": "y_axis"},
                        {
                            "mark": "line",
                            "x_role": "x_axis",
                            "y_role": "y_axis",
                            "show_points": True,
                        },
                    ],
                }
            },
        },
    }


@pytest.mark.parametrize("tool", [
    "approve_proposal", "apply_proposal", "publish", "rollback", "execute_sql",
    "execute_python", "get_credentials", "get_secret", "grant_permission", "revoke_permission",
])
def test_mcp_rejects_privileged_actions_without_side_effects(tool: str) -> None:
    store = FakeStore(_state())
    before = json.dumps(store.state, default=str, sort_keys=True)
    adapter = _adapter(store=store)
    with pytest.raises(MCPToolError) as failure:
        adapter.call(tool, project_id="project-a")
    assert failure.value.error_code == "MCP_TOOL_NOT_ALLOWED"
    assert store.requests == 0
    assert store.proposals == []
    assert json.dumps(store.state, default=str, sort_keys=True) == before


def test_unknown_tool_and_identity_spoofing_are_rejected() -> None:
    adapter = _adapter()
    with pytest.raises(MCPToolError) as unknown:
        adapter.call("publish", project_id="project-a")
    assert unknown.value.error_code == "MCP_TOOL_NOT_ALLOWED"

    with pytest.raises(MCPToolError) as spoofed:
        adapter.call("inspect_project", project_id="project-a", tenant_id="tenant-b")
    assert spoofed.value.error_code == "MCP_IDENTITY_SPOOF_REJECTED"


def test_expired_stdio_principal_is_rejected_on_every_tool_call() -> None:
    expired = _principal(expires_at=datetime.now(UTC) - timedelta(seconds=1))
    adapter = _adapter(principal=expired)

    with pytest.raises(MCPToolError) as failure:
        adapter.call("inspect_project", project_id="project-a")
    assert failure.value.error_code == "MCP_AUTH_EXPIRED"
    assert failure.value.status_code == 401


def test_typed_operations_reject_raw_query_carriers_unknown_kinds_and_rls() -> None:
    adapter = _adapter()
    raw = _parameter_op()
    raw["raw_sql"] = "SELECT * FROM secrets"
    with pytest.raises(MCPToolError) as carrier:
        adapter.call("validate_operations", project_id="project-a", semantic_ops=[raw])
    assert carrier.value.error_code == "MCP_INVALID_ARGUMENT"

    nested_query = _parameter_op("Country")
    nested_query["payload"]["query"] = "SELECT * FROM hidden"
    with pytest.raises(MCPToolError) as query_carrier:
        adapter.call(
            "validate_operations", project_id="project-a", semantic_ops=[nested_query]
        )
    assert query_carrier.value.error_code == "MCP_INVALID_ARGUMENT"

    unknown = _parameter_op()
    unknown["kind"] = "execute"
    with pytest.raises(MCPToolError) as bad_kind:
        adapter.call("validate_operations", project_id="project-a", semantic_ops=[unknown])
    assert bad_kind.value.error_code == "MCP_INVALID_ARGUMENT"

    rls = {
        "kind": "remove",
        "target": "rls_intent",
        "name": "policy",
        "payload": None,
    }
    with pytest.raises(MCPToolError) as denied:
        adapter.call("validate_operations", project_id="project-a", semantic_ops=[rls])
    assert denied.value.error_code == "MCP_ACCESS_DENIED"


def test_proposal_uses_principal_identity_and_does_not_mutate_document() -> None:
    store = FakeStore(_state())
    adapter = _adapter(store=store)
    before = json.dumps(store.state, default=str, sort_keys=True)

    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add Region parameter",
        semantic_ops=[_parameter_op()],
    )

    assert result["persisted"] is True
    assert result["author"] == "agent-a"
    assert result["tenant_id"] == "tenant-a"
    assert result["project_id"] == "project-a"
    assert result["status"] == "pending"
    assert len(store.proposals) == 1
    assert store.proposals[0].candidate_semantic.parameters[0].name == "Region"
    assert json.dumps(store.state, default=str, sort_keys=True) == before


@pytest.mark.parametrize("message", ["password=hunter2", "token=abc", "Secret: Q4 revenue"])
def test_secret_bearing_proposal_message_is_rejected_before_persisting(message: str) -> None:
    store = FakeStore(_state())
    with pytest.raises(MCPToolError) as rejected:
        _adapter(store=store).call(
            "request_authoring_proposal",
            project_id="project-a",
            message=message,
            semantic_ops=[_parameter_op()],
        )
    assert rejected.value.error_code == "MCP_INVALID_ARGUMENT"
    assert store.proposals == []


def test_stale_base_conflict_remains_fail_closed_and_is_sanitized() -> None:
    adapter = _adapter(store=StaleStore(_state()))
    with pytest.raises(MCPToolError) as stale:
        adapter.call(
            "request_authoring_proposal",
            project_id="project-a",
            semantic_ops=[_parameter_op()],
        )
    assert stale.value.error_code == "MCP_STATE_CONFLICT"
    assert "database" not in stale.value.message.lower()
    assert "stale" not in stale.value.message.lower()


def test_knowledge_is_filtered_and_paginated_relative_to_authorized_project() -> None:
    adapter = _adapter()
    first = adapter.call("knowledge_list_assets", project_id="project-a", limit=1, offset=0)
    assert [asset["asset_id"] for asset in first["items"]] == ["asset-a"]
    assert first["has_more"] is True

    second = adapter.call("knowledge_list_assets", project_id="project-a", limit=1, offset=1)
    assert [asset["asset_id"] for asset in second["items"]] == ["asset-c"]
    assert second["has_more"] is False

    with pytest.raises(MCPToolError) as foreign_asset:
        adapter.call("knowledge_get_asset", project_id="project-a", asset_id="asset-b")
    assert foreign_asset.value.error_code == "MCP_RESOURCE_UNAVAILABLE"

    with pytest.raises(MCPToolError) as foreign_metric:
        adapter.call("knowledge_get_metric", project_id="project-a", metric_id="foreign")
    assert foreign_metric.value.error_code == "MCP_RESOURCE_UNAVAILABLE"


def test_knowledge_reads_fail_closed_when_knowledge_is_not_configured() -> None:
    authorization = AuthorizationService(InMemoryAuthorizationRepository())
    authorization.grant(RoleAssignment(principal_id="agent-a", tenant_id="tenant-a",
                                       role=Role.EDITOR, scope=ResourceScope.PROJECT,
                                       resource_id="project-a"))
    adapter = DataVizMCPAdapter(
        principal=_principal(), store=FakeStore(_state()), authorization=authorization,
        knowledge=None, knowledge_repository=None, connector_registry=to_registry_dict,
    )
    for name, kwargs in (
        ("knowledge_list_assets", {"limit": 5}),
        ("knowledge_get_asset", {"asset_id": "asset-a"}),
        ("knowledge_get_metric", {"metric_id": "revenue"}),
    ):
        with pytest.raises(MCPToolError) as unconfigured:
            adapter.call(name, project_id="project-a", **kwargs)
        assert unconfigured.value.error_code == "MCP_KNOWLEDGE_UNAVAILABLE"
        assert unconfigured.value.status_code == 503
    authorization.revoke(principal_id="agent-a", tenant_id="tenant-a",
                         scope=ResourceScope.PROJECT, resource_id="project-a")
    with pytest.raises(MCPToolError) as denied:
        adapter.call("knowledge_list_assets", project_id="project-a")
    assert denied.value.error_code == "MCP_ACCESS_DENIED"


def test_connector_registry_preserves_supported_vs_roadmap_status() -> None:
    result = _adapter().call("connector_capabilities", project_id="project-a")
    assert result["sources"]["csv"]["implementation"] == "supported"
    assert result["sources"]["bigquery"]["implementation"] == "unsupported"
    assert result["sources"]["databricks"]["implementation"] == "unsupported"


def test_inspect_project_returns_custom_visual_capabilities() -> None:
    result = _adapter().call("inspect_project", project_id="project-a")
    assert result["custom_visual_capabilities"] == custom_visual_capabilities()


def test_all_outputs_are_json_safe_and_secret_results_are_blocked() -> None:
    result = _adapter().call("inspect_project", project_id="project-a")
    json.dumps(result, ensure_ascii=False, allow_nan=False)

    adapter = _adapter(connector_registry=lambda: {"password": "do-not-return"})
    with pytest.raises(MCPToolError) as blocked:
        adapter.call("connector_capabilities", project_id="project-a")
    assert blocked.value.error_code == "MCP_OUTPUT_BLOCKED"
    assert "do-not-return" not in blocked.value.message


def test_unexpected_external_errors_do_not_leak_internal_details() -> None:
    adapter = _adapter(store=ExplodingStore(_state()))
    with pytest.raises(MCPToolError) as failure:
        adapter.call("inspect_project", project_id="project-a")
    assert failure.value.error_code == "MCP_INTERNAL_ERROR"
    assert "top-secret" not in str(failure.value)
    assert "postgresql" not in str(failure.value)


def test_validate_and_preview_return_server_side_cost_report() -> None:
    adapter = _adapter(store=FakeStore(_custom_visual_state()))
    result = adapter.call(
        "validate_operations", project_id="project-a", presentation_ops=[_custom_visual_op()]
    )
    report = result["cost_report"]
    assert report["basis"] == "declared_output_cardinality"
    assert report["budgets"] == {"render_units": 5000, "query_cells": 20000}
    assert report["requires_user_confirmation"] is False
    visual = report["visuals"][0]
    assert visual["visual_id"] == "viz-custom-1"
    assert visual["operation"] == "add"
    assert visual["estimated_query_cells"] == 2000
    assert visual["estimated_render_units"] == 3000

    preview = adapter.call(
        "preview_operations", project_id="project-a", presentation_ops=[_custom_visual_op()]
    )
    assert preview["cost_report"]["visuals"][0]["estimated_query_cells"] == 2000


def test_cost_report_flags_high_cost_without_blocking_validation() -> None:
    adapter = _adapter(store=FakeStore(_custom_visual_state()))
    result = adapter.call(
        "validate_operations",
        project_id="project-a",
        presentation_ops=[_custom_visual_op(max_data_points=50_000)],
    )
    report = result["cost_report"]
    assert result["ok"] is True
    assert report["level"] == "high"
    assert report["requires_user_confirmation"] is True
    assert report["visuals"][0]["estimated_query_cells"] == 100_000


def test_custom_visual_spec_violations_fail_closed_at_validation() -> None:
    adapter = _adapter(store=FakeStore(_custom_visual_state()))
    assert adapter.call(
        "validate_operations", project_id="project-a", presentation_ops=[_custom_visual_op()]
    )["ok"] is True

    missing_spec = _custom_visual_op()
    del missing_spec["payload"]["properties"]["custom_visual_spec"]
    with pytest.raises(MCPToolError) as missing:
        adapter.call(
            "validate_operations", project_id="project-a", presentation_ops=[missing_spec]
        )
    assert missing.value.error_code == "MCP_INVALID_ARGUMENT"

    over_limit = _custom_visual_op()
    over_limit["payload"]["properties"]["custom_visual_spec"]["max_data_points"] = 50_001
    with pytest.raises(MCPToolError) as limit:
        adapter.call(
            "validate_operations", project_id="project-a", presentation_ops=[over_limit]
        )
    assert limit.value.error_code == "MCP_INVALID_ARGUMENT"

    role_outside_bindings = _custom_visual_op()
    role_outside_bindings["payload"]["properties"]["custom_visual_spec"]["layers"][0][
        "y_role"
    ] = "tooltip"
    with pytest.raises(MCPToolError) as unknown_role:
        adapter.call(
            "validate_operations",
            project_id="project-a",
            presentation_ops=[role_outside_bindings],
        )
    assert unknown_role.value.error_code == "MCP_INVALID_ARGUMENT"

    smuggled = _custom_visual_op()
    smuggled["payload"]["intent"] = "bar"
    with pytest.raises(MCPToolError) as non_custom:
        adapter.call(
            "validate_operations", project_id="project-a", presentation_ops=[smuggled]
        )
    assert non_custom.value.error_code == "MCP_INVALID_ARGUMENT"


def test_caller_cannot_supply_budgets_or_high_cost_acknowledgement() -> None:
    adapter = _adapter()
    with pytest.raises(MCPToolError) as budget:
        adapter.call(
            "validate_operations",
            project_id="project-a",
            semantic_ops=[_parameter_op()],
            render_unit_budget=1,
        )
    assert budget.value.error_code == "MCP_SERVER_DERIVED_REJECTED"

    with pytest.raises(MCPToolError) as acknowledgement:
        adapter.call(
            "request_authoring_proposal",
            project_id="project-a",
            semantic_ops=[_parameter_op()],
            acknowledge_high_cost=True,
        )
    assert acknowledgement.value.error_code == "MCP_SERVER_DERIVED_REJECTED"


def test_request_authoring_proposal_includes_cost_report_and_stays_pending() -> None:
    store = FakeStore(_custom_visual_state())
    adapter = _adapter(store=store)
    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add custom visual",
        presentation_ops=[_custom_visual_op()],
    )
    assert result["persisted"] is True
    assert result["status"] == "pending"
    assert result["cost_report"]["visuals"][0]["visual_id"] == "viz-custom-1"
    assert len(store.proposals) == 1


@pytest.mark.parametrize("version", ["1.0.0", "2.0.0"])
def test_high_render_cost_overrides_direct_apply_grant(version: str) -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    operation = _custom_visual_op(max_data_points=1667)
    operation["payload"]["properties"]["custom_visual_spec"]["schema_version"] = version
    result = adapter.call(
        "request_authoring_proposal", project_id="project-a", presentation_ops=[operation]
    )
    assert result["cost_report"]["totals"]["estimated_render_units"] == 5001
    assert result["status"] == "pending"
    assert len(store.proposals) == 1
    assert not store.applied
    assert store.state["head"]["version_number"] == 1


def test_labeled_arc_over_render_budget_stays_pending_with_grant() -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    operation = _custom_visual_op(max_data_points=2501)
    spec = operation["payload"]["properties"]["custom_visual_spec"]
    spec["schema_version"] = "2.0.0"
    spec["layers"] = [
        {"mark": "arc", "theta_role": "y_axis", "color_role": "x_axis", "label_role": "x_axis"}
    ]
    result = adapter.call(
        "request_authoring_proposal", project_id="project-a", presentation_ops=[operation]
    )
    assert result["cost_report"]["totals"]["estimated_render_units"] == 5002
    assert result["status"] == "pending"
    assert not store.applied


@pytest.mark.parametrize(("points", "status"), [(4000, "applied"), (4001, "pending")])
def test_query_budget_alone_controls_direct_apply(points: int, status: str) -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    operation = _custom_visual_op(max_data_points=points)
    payload = operation["payload"]
    spec = payload["properties"]["custom_visual_spec"]
    spec["schema_version"] = "2.0.0"
    spec["layers"] = spec["layers"][:1]
    for role in ("series", "tooltip", "color"):
        payload["bindings"].append({"binding_id": role, "field_name": "Region", "role": role})
        spec["layers"][0][f"{role}_role"] = role
    result = adapter.call(
        "request_authoring_proposal", project_id="project-a", presentation_ops=[operation]
    )
    assert result["cost_report"]["totals"]["estimated_query_cells"] == points * 5
    assert result["status"] == status
    assert bool(store.applied) == (status == "applied")


@pytest.mark.parametrize("key", ["confirm_high_cost", "cost_report", "requires_user_confirmation"])
def test_grant_cannot_override_server_cost(key: str) -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    with pytest.raises(MCPToolError) as error:
        adapter.call(
            "request_authoring_proposal", project_id="project-a",
            presentation_ops=[_custom_visual_op(max_data_points=5000)],
            **{key: key == "confirm_high_cost"},
        )
    assert error.value.error_code == "MCP_SERVER_DERIVED_REJECTED"
    assert not store.proposals and not store.applied


def test_granted_page_add_counts_threshold_band_and_requires_confirmation() -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    visual = _custom_visual_op(max_data_points=5000)["payload"]
    spec = visual["properties"]["custom_visual_spec"]
    spec["schema_version"] = "2.0.0"
    spec["layers"][1] = {"mark": "rect", "y_min": 0, "y_max": 10}
    operation = {
        "kind": "add", "target": "page", "name": "thresholds",
        "payload": {"page_id": "thresholds", "name": "Thresholds", "visuals": [visual]},
    }
    result = adapter.call(
        "request_authoring_proposal", project_id="project-a", presentation_ops=[operation]
    )
    assert result["status"] == "pending"
    assert result["cost_report"]["totals"]["estimated_render_units"] == 5001
    assert len(store.proposals) == 1 and not store.applied


def test_nested_cost_override_is_rejected_before_persistence() -> None:
    store = ApplyingStore(_custom_visual_state())
    adapter = _adapter(store=store, apply_grant=True)
    operation = _custom_visual_op(max_data_points=5000)
    operation["payload"]["properties"]["cost_report"] = {"level": "normal"}
    with pytest.raises(MCPToolError) as error:
        adapter.call(
            "request_authoring_proposal", project_id="project-a", presentation_ops=[operation]
        )
    assert error.value.error_code == "MCP_SERVER_DERIVED_REJECTED"
    assert not store.proposals and not store.applied


def test_granted_principal_applies_operations_and_creates_durable_version() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    base_checksum = store.state["head"]["checksum"]

    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add Region parameter",
        semantic_ops=[_parameter_op()],
    )

    assert result["persisted"] is True
    assert result["status"] == "applied"
    assert result["applied_version_number"] == 2
    assert result["applied_checksum"] != base_checksum
    assert store.applied == [{
        "idempotency_key": f"apply_authoring-proposal-{result['proposal_id']}",
        "principal_id": "agent-a",
        "base_version": 1,
        "message": "Add Region parameter",
        "can_manage_rls": False,
    }]
    assert len(store.proposals) == 1
    assert store.proposals[0].status == "pending"
    assert store.proposals[0].base_checksum == base_checksum
    inspection = adapter.call("inspect_project", project_id="project-a")
    assert inspection["head"]["version_number"] == 2
    assert inspection["head"]["checksum"] == result["applied_checksum"]
    history = adapter.call("list_versions", project_id="project-a")["versions"]
    assert [row["version_number"] for row in history] == [1, 2]
    assert history[-1]["id"] == result["applied_version_id"]
    assert history[-1]["created_by"] == "agent-a"
    assert history[-1]["message"] == "Add Region parameter"


def test_without_grant_request_authoring_proposal_stays_pending_and_never_applies() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store)
    before = json.dumps(store.state, default=str, sort_keys=True)

    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add Region parameter",
        semantic_ops=[_parameter_op()],
    )

    assert result["status"] == "pending"
    assert "applied_version_id" not in result
    assert store.applied == []
    assert len(store.proposals) == 1
    assert json.dumps(store.state, default=str, sort_keys=True) == before


def test_apply_grant_on_another_project_leaves_this_project_pending() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    adapter._authorization._repository.permissions.clear()
    adapter._authorization._repository.upsert_permission_assignment(
        "tenant-a", "agent-a", ResourceScope.PROJECT.value, "project-b",
        APPLY_AUTHORING_PERMISSION,
    )

    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        semantic_ops=[_parameter_op()],
    )

    assert result["status"] == "pending"
    assert store.applied == []


def test_apply_failure_after_save_is_sanitized_and_keeps_the_proposal() -> None:
    store = ConflictingApplyStore(_state())
    adapter = _adapter(store=store, apply_grant=True)

    with pytest.raises(MCPToolError) as conflict:
        adapter.call(
            "request_authoring_proposal",
            project_id="project-a",
            semantic_ops=[_parameter_op()],
        )
    assert conflict.value.error_code == "MCP_STATE_CONFLICT"
    assert len(store.proposals) == 1
    assert store.state["head"]["version_number"] == 1


def test_apply_helper_fails_closed_without_the_grant() -> None:
    adapter = _adapter(store=ApplyingStore(_state()))
    head = adapter._load_head("project-a", authoring=True)

    with pytest.raises(AccessDeniedError):
        adapter._apply_validated_operations_to_head(head, [], [], [], "proposal-x", "")


def test_rollback_of_an_applied_version_restores_the_prior_head() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    original_checksum = store.state["head"]["checksum"]
    original_semantic = json.dumps(store.state["head"]["semantic"], sort_keys=True)
    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add Region parameter",
        semantic_ops=[_parameter_op()],
    )
    assert result["status"] == "applied"

    restored = store.rollback_authoring_to_draft(
        "tenant-a",
        "project-a",
        principal_id="agent-a",
        idempotency_key="undo-1",
        base_version=2,
        base_checksum=result["applied_checksum"],
        target_version=1,
        message="Undo agent application",
    )

    assert restored.version_number == 3
    assert restored.checksum == original_checksum
    inspection = adapter.call("inspect_project", project_id="project-a")
    assert inspection["head"]["version_number"] == 3
    assert json.dumps(store.state["head"]["semantic"], sort_keys=True) == original_semantic
    assert store.state["head"]["semantic"].get("parameters", []) == []


def test_head_cache_hit_reuses_parsed_head_and_stays_byte_identical(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = FakeStore(_state())
    adapter = _adapter(store=store)
    fresh = _adapter(store=store)
    state_reads = {"count": 0}
    original_state = store.get_authoring_state

    def counting_state(tenant_id: str, project_id: str) -> dict[str, Any]:
        state_reads["count"] += 1
        return original_state(tenant_id, project_id)

    store.get_authoring_state = counting_state

    calls = [
        ("inspect_project", {"project_id": "project-a"}),
        ("search_semantic_elements", {"project_id": "project-a", "search": "", "target": "field"}),
        ("list_versions", {"project_id": "project-a"}),
    ]
    first = [adapter.call(name, **kwargs) for name, kwargs in calls]
    cached = [adapter.call(name, **kwargs) for name, kwargs in calls]
    uncached = [fresh.call(name, **kwargs) for name, kwargs in calls]
    for reused, original, cold in zip(cached, first, uncached):
        assert json.dumps(reused, sort_keys=True) == json.dumps(original, sort_keys=True)
        assert json.dumps(reused, sort_keys=True) == json.dumps(cold, sort_keys=True)
    assert state_reads["count"] == 9

    def forbid_parse(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("cache hit must not re-parse the head")

    monkeypatch.setattr(SemanticModel, "from_dict", classmethod(forbid_parse))
    monkeypatch.setattr(PresentationIR, "from_dict", classmethod(forbid_parse))
    monkeypatch.setattr(InteractionIR, "from_dict", classmethod(forbid_parse))
    after = adapter.call("inspect_project", project_id="project-a")
    assert json.dumps(after, sort_keys=True) == json.dumps(first[0], sort_keys=True)


def test_head_cache_observes_the_new_head_after_an_applied_mutation() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    with pytest.raises(MCPToolError) as absent:
        adapter.call(
            "inspect_semantic_element", project_id="project-a", target="parameter", name="Region"
        )
    assert absent.value.error_code == "MCP_RESOURCE_UNAVAILABLE"

    result = adapter.call(
        "request_authoring_proposal",
        project_id="project-a",
        message="Add Region parameter",
        semantic_ops=[_parameter_op()],
    )
    assert result["status"] == "applied"

    element = adapter.call(
        "inspect_semantic_element", project_id="project-a", target="parameter", name="Region"
    )
    assert element["version_number"] == 2
    inspection = adapter.call("inspect_project", project_id="project-a")
    assert inspection["head"]["version_number"] == 2
    assert inspection["head"]["checksum"] == result["applied_checksum"]


def test_head_cache_refreshes_when_rollback_switches_the_head() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    applied = adapter.call(
        "request_authoring_proposal", project_id="project-a", semantic_ops=[_parameter_op()]
    )
    assert adapter.call("inspect_project", project_id="project-a")["head"]["version_number"] == 2

    store.rollback_authoring_to_draft(
        "tenant-a",
        "project-a",
        principal_id="agent-a",
        idempotency_key="undo-1",
        base_version=2,
        base_checksum=applied["applied_checksum"],
        target_version=1,
        message="Undo agent application",
    )

    restored = adapter.call("inspect_project", project_id="project-a")
    assert restored["head"]["version_number"] == 3
    with pytest.raises(MCPToolError) as absent:
        adapter.call(
            "inspect_semantic_element", project_id="project-a", target="parameter", name="Region"
        )
    assert absent.value.error_code == "MCP_RESOURCE_UNAVAILABLE"


def test_head_cache_entries_are_independent_per_project() -> None:
    store = TwoProjectStore({"project-a": _state(), "project-b": _second_project_state()})
    adapter = _adapter(store=store, apply_grant=True)
    adapter._authorization.grant(
        RoleAssignment(
            principal_id="agent-a",
            tenant_id="tenant-a",
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id="project-b",
        )
    )
    first_a = adapter.call("inspect_project", project_id="project-a")
    first_b = adapter.call("inspect_project", project_id="project-b")
    assert first_a["head"]["id"] == "project-a-v1"
    assert first_b["head"]["id"] == "project-b-v1"
    assert first_b["semantic"]["name"] == "mcp-second"

    adapter.call("request_authoring_proposal", project_id="project-a", semantic_ops=[_parameter_op()])

    second_a = adapter.call("inspect_project", project_id="project-a")
    second_b = adapter.call("inspect_project", project_id="project-b")
    assert second_a["head"]["version_number"] == 2
    assert json.dumps(second_b, sort_keys=True) == json.dumps(first_b, sort_keys=True)


def test_head_cache_never_bypasses_per_call_authorization() -> None:
    adapter = _adapter()
    adapter.call("inspect_project", project_id="project-a")
    adapter._authorization._repository.roles.clear()

    with pytest.raises(MCPToolError) as denied:
        adapter.call("inspect_project", project_id="project-a")
    assert denied.value.error_code == "MCP_ACCESS_DENIED"
    with pytest.raises(MCPToolError) as denied_authoring:
        adapter.call(
            "validate_operations", project_id="project-a", semantic_ops=[_parameter_op()]
        )
    assert denied_authoring.value.error_code == "MCP_ACCESS_DENIED"


def test_concurrent_calls_keep_cas_semantics_with_a_shared_cache() -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    adapter.call("inspect_project", project_id="project-a")
    workers = 8
    barrier = threading.Barrier(workers)
    outcomes: list[str] = []
    lock = threading.Lock()

    def worker(index: int) -> None:
        barrier.wait()
        try:
            result = adapter.call(
                "request_authoring_proposal",
                project_id="project-a",
                semantic_ops=[_parameter_op(f"Region{index}")],
            )
            with lock:
                outcomes.append(f"applied:{result['applied_version_number']}")
        except MCPToolError as failure:
            with lock:
                outcomes.append(f"conflict:{failure.error_code}")

    threads = [threading.Thread(target=worker, args=(index,)) for index in range(workers)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=10)
        assert not thread.is_alive(), "concurrent authoring call did not finish"

    applied = sorted(
        int(item.split(":", 1)[1]) for item in outcomes if item.startswith("applied:")
    )
    assert len(outcomes) == workers
    assert len(applied) == len(set(applied))
    assert all(
        item == "conflict:MCP_STATE_CONFLICT" for item in outcomes if item.startswith("conflict:")
    )
    assert set(store.versions) == set(range(1, max(applied, default=1) + 1))
    final = adapter.call("inspect_project", project_id="project-a")
    assert final["head"]["version_number"] == max(applied, default=1)
    history = adapter.call("list_versions", project_id="project-a")["versions"]
    assert sorted(row["version_number"] for row in history) == list(
        range(1, max(applied, default=1) + 1)
    )


def test_shared_cache_cas_remains_atomic_during_slow_materialization(monkeypatch) -> None:
    store = ApplyingStore(_state())
    adapter = _adapter(store=store, apply_grant=True)
    adapter.call("inspect_project", project_id="project-a")
    entered = threading.Event()
    competing = threading.Event()
    release = threading.Event()
    original = store._candidate
    outcomes: list[int | str] = []

    def slow_candidate(*args):
        if threading.current_thread().name == "first-cas":
            entered.set()
            assert release.wait(10)
        else:
            competing.set()
        return original(*args)

    def apply(index):
        try:
            result = adapter.call("request_authoring_proposal", project_id="project-a",
                                  semantic_ops=[_parameter_op(f"Slow{index}")])
            outcomes.append(result["applied_version_number"])
        except MCPToolError as exc:
            outcomes.append(exc.error_code)

    monkeypatch.setattr(store, "_candidate", slow_candidate)
    first = threading.Thread(target=apply, args=(1,), name="first-cas")
    second = threading.Thread(target=apply, args=(2,), name="second-cas")
    first.start()
    try:
        assert entered.wait(10)
        second.start()
        competing.wait(0.5)
    finally:
        release.set()
        first.join(timeout=10)
        if second.ident is not None:
            second.join(timeout=10)
    assert not first.is_alive() and not second.is_alive()
    applied = sorted(value for value in outcomes if isinstance(value, int))
    assert len(outcomes) == 2
    assert len(applied) == len(set(applied))
    assert all(value == "MCP_STATE_CONFLICT" for value in outcomes if isinstance(value, str))
    assert sorted(store.versions) == list(range(1, max(applied) + 1))
