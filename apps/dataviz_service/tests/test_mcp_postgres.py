from __future__ import annotations

import uuid
from datetime import UTC, datetime, timedelta
from typing import Any

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.read import KnowledgeReadService
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter, MCPToolError
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    PermissionAssignment,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from core.authoring.operations import add_parameter
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.permissions import Permission
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, DataType, Parameter, SemanticModel

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


def _principal(tenant_id: str) -> Principal:
    return Principal(
        id="mcp-agent",
        tenant_id=tenant_id,
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )


def _seed_project(store: PostgresStore, tenant_id: str, project_id: str) -> tuple[str, str]:
    doc_id = f"doc-{project_id}"
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name=f"model-{project_id}")
    presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    with store.transaction(tenant_id) as cursor:
        cursor.execute(
            "INSERT INTO tenants(id, name) VALUES (%s,%s) ON CONFLICT (id) DO NOTHING",
            (tenant_id, "MCP S04"),
        )
        cursor.execute(
            """INSERT INTO projects(tenant_id,id,name) VALUES (%s,%s,%s)
               ON CONFLICT (tenant_id,id) DO NOTHING""",
            (tenant_id, project_id, project_id),
        )
        cursor.execute(
            """INSERT INTO versions(
                   tenant_id,project_id,id,version_number,checksum,
                   semantic_model,presentation_ir,interaction_ir
               ) VALUES (%s,%s,%s,1,%s,%s,%s,%s)""",
            (
                tenant_id,
                project_id,
                f"{project_id}-v1",
                checksum,
                Json(semantic.to_dict()),
                Json(presentation.to_dict()),
                Json(interaction.to_dict()),
            ),
        )
    return doc_id, checksum


def _adapter(store: Any, authority_store: PostgresStore, tenant_id: str, project_id: str) -> DataVizMCPAdapter:
    authorization = AuthorizationService(authority_store)
    authorization.grant(
        RoleAssignment(
            principal_id="mcp-agent",
            tenant_id=tenant_id,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id=project_id,
        )
    )
    knowledge_repository = PostgresKnowledgeRegistry(authority_store)
    knowledge = KnowledgeReadService(
        authorization=authorization,
        repository=knowledge_repository,
    )
    return DataVizMCPAdapter(
        principal=_principal(tenant_id),
        store=store,
        authorization=authorization,
        knowledge=knowledge,
        knowledge_repository=knowledge_repository,
        connector_registry=to_registry_dict,
    )


def _parameter_op(name: str) -> dict[str, Any]:
    return add_parameter(Parameter(name=name, data_type=DataType.STRING)).to_dict()


@pytest.mark.usefixtures("s04_listener")
def test_mcp_productive_adapter_persists_pending_proposal_without_mutating_version() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_mcp_{run}"
    project_id = f"p_mcp_{run}"
    foreign_project_id = f"p_foreign_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        store.migrate()
        _seed_project(store, tenant_id, project_id)
        _seed_project(store, tenant_id, foreign_project_id)
        adapter = _adapter(store, store, tenant_id, project_id)

        result = adapter.call(
            "request_authoring_proposal",
            project_id=project_id,
            message="MCP durable proposal",
            semantic_ops=[_parameter_op("Region")],
        )

        assert result["persisted"] is True
        assert result["status"] == "pending"
        assert result["author"] == "mcp-agent"
        assert result["tenant_id"] == tenant_id
        assert result["project_id"] == project_id
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT status, author, tenant_id, project_id, draft_version_id
                   FROM agent_proposals WHERE tenant_id=%s AND proposal_id=%s""",
                (tenant_id, result["proposal_id"]),
            )
            proposal_row = cursor.fetchone()
            cursor.execute(
                "SELECT count(*) AS count FROM versions WHERE tenant_id=%s AND project_id=%s",
                (tenant_id, project_id),
            )
            version_count = cursor.fetchone()["count"]
        assert proposal_row == {
            "status": "pending",
            "author": "mcp-agent",
            "tenant_id": tenant_id,
            "project_id": project_id,
            "draft_version_id": None,
        }
        assert version_count == 1

        with pytest.raises(MCPToolError) as foreign_project:
            adapter.call("inspect_project", project_id=foreign_project_id)
        assert foreign_project.value.error_code == "MCP_ACCESS_DENIED"
        with pytest.raises(MCPToolError) as foreign_knowledge:
            adapter.call("knowledge_list_assets", project_id=foreign_project_id)
        assert foreign_knowledge.value.error_code == "MCP_ACCESS_DENIED"
    finally:
        store.close()


class _RacingStore:

    def __init__(self, store: Any, tenant_id: str, project_id: str) -> None:
        self._store = store
        self._tenant_id = tenant_id
        self._project_id = project_id
        self._advanced = False

    def __getattr__(self, name: str) -> Any:
        return getattr(self._store, name)

    def get_authoring_head(self, tenant_id: str, project_id: str) -> dict[str, Any]:
        head = self._store.get_authoring_head(tenant_id, project_id)
        if not self._advanced:
            self._advanced = True
            self._store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id="human-racer",
                idempotency_key=f"race-{uuid.uuid4().hex}",
                base_version=head["version_number"],
                base_checksum=head["checksum"],
                semantic_ops=[
                    add_parameter(Parameter(name="HumanRace", data_type=DataType.STRING))
                ],
                presentation_ops=[],
                interaction_ops=[],
                message="advance head between MCP read and proposal save",
            )
        return head


def test_bounded_head_race_fixture_rejects_stale_proposals_without_postgres(monkeypatch) -> None:
    from apps.dataviz_service.contracts import IdempotencyConflictError
    from apps.dataviz_service.tests.test_mcp_adapter import (
        ApplyingStore,
        _state,
    )
    from apps.dataviz_service.tests.test_mcp_adapter import (
        _adapter as offline_adapter,
    )

    class CASStore(ApplyingStore):
        def get_authoring_head(self, tenant_id: str, project_id: str) -> dict[str, Any]:
            return self.get_authoring_state(tenant_id, project_id)["head"]

        def save_agent_proposal(self, proposal: Any) -> Any:
            head = self.state["head"]
            if (proposal.base_version, proposal.base_checksum) != (
                head["version_number"], head["checksum"],
            ):
                raise IdempotencyConflictError("The authoring base is stale.")
            return super().save_agent_proposal(proposal)

    store = CASStore(_state())
    adapter = offline_adapter()
    monkeypatch.setattr(adapter, "_store", _RacingStore(store, "tenant-a", "project-a"))
    with pytest.raises(MCPToolError) as stale:
        adapter.call(
            "request_authoring_proposal", project_id="project-a",
            semantic_ops=[_parameter_op("AgentRace")],
        )
    assert stale.value.error_code == "MCP_STATE_CONFLICT"
    assert len(store.versions) == 2
    assert store.proposals == []
    assert store.applied[0]["principal_id"] == "human-racer"


@pytest.mark.usefixtures("s04_listener")
def test_mcp_proposal_stale_head_cas_rejects_real_postgres_race() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_mcpr_{run}"
    project_id = f"p_mcpr_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        store.migrate()
        _seed_project(store, tenant_id, project_id)
        AuthorizationService(store).grant_permission(
            PermissionAssignment(
                principal_id="human-racer",
                tenant_id=tenant_id,
                permission=Permission.AUTHOR,
                scope=ResourceScope.PROJECT,
                resource_id=project_id,
            )
        )
        racing = _RacingStore(store, tenant_id, project_id)
        adapter = _adapter(racing, store, tenant_id, project_id)

        with pytest.raises(MCPToolError) as stale:
            adapter.call(
                "request_authoring_proposal",
                project_id=project_id,
                semantic_ops=[_parameter_op("AgentRace")],
            )
        assert stale.value.error_code == "MCP_STATE_CONFLICT"

        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT count(*) AS count FROM agent_proposals WHERE tenant_id=%s AND project_id=%s",
                (tenant_id, project_id),
            )
            proposal_count = cursor.fetchone()["count"]
            cursor.execute(
                "SELECT count(*) AS count FROM versions WHERE tenant_id=%s AND project_id=%s",
                (tenant_id, project_id),
            )
            version_count = cursor.fetchone()["count"]
        assert proposal_count == 0
        assert version_count == 2
    finally:
        store.close()
