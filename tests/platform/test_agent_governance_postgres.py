from __future__ import annotations

import uuid
from dataclasses import replace
from datetime import UTC, datetime
from threading import Barrier, Thread

import pytest
from psycopg2.extras import Json

from apps.dataviz_service.agent_tools.proposal import Proposal
from apps.dataviz_service.contracts import IdempotencyConflictError
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.security.authorization import (
    APPLY_AUTHORING_PERMISSION,
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.storage.postgres import PostgresStore
from core.authoring.diff import preview
from core.authoring.operations import add_entity, add_parameter, materialize
from core.authoring.presentation_operations import add_visual, materialize_presentation
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Field,
    Parameter,
    SemanticModel,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


def _seed(store: PostgresStore, tenant_id: str, project_id: str) -> tuple[str, str]:
    store.migrate()
    doc_id = f"doc-{project_id}"
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="agent-base")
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
            (tenant_id, "Agent Governance Test"),
        )
        cursor.execute(
            """INSERT INTO projects(tenant_id,id,name) VALUES (%s,%s,%s)
               ON CONFLICT (tenant_id,id) DO NOTHING""",
            (tenant_id, project_id, "Agent Project"),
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


def _grant_editor(store: PostgresStore, tenant_id: str, project_id: str, *principal_ids: str) -> None:
    for principal_id in principal_ids:
        AuthorizationService(store).grant(
            RoleAssignment(
                principal_id=principal_id,
                tenant_id=tenant_id,
                role=Role.EDITOR,
                scope=ResourceScope.PROJECT,
                resource_id=project_id,
            )
        )


def _proposal(
    tenant_id: str,
    project_id: str,
    doc_id: str,
    checksum: str,
    *,
    proposal_id: str | None = None,
    author: str = "agent-1",
) -> Proposal:
    base_semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="agent-base")
    presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    op = add_parameter(Parameter(name="Region", data_type=DataType.STRING))
    return Proposal(
        proposal_id=proposal_id or uuid.uuid4().hex,
        doc_id=doc_id,
        tenant_id=tenant_id,
        project_id=project_id,
        base_version=1,
        base_checksum=checksum,
        head_checksum=checksum,
        message="add Region parameter",
        ops=(op,),
        diff=preview(base_semantic, [op]),
        created_at=datetime.now(UTC).isoformat(),
        author=author,
        candidate_semantic=materialize(base_semantic, [op]),
        candidate_presentation=presentation,
        candidate_interaction=interaction,
    )


def _high_cost_proposal(
    tenant_id: str,
    project_id: str,
    doc_id: str,
    checksum: str,
) -> Proposal:
    base_semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="agent-base")
    base_presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    base_interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    visual = VisualPresentation(
        visual_id="viz-high-cost",
        intent=VisualIntentKind.CUSTOM_VISUAL,
        bindings=(
            DataBinding(binding_id="bx", field_name="Region", role=FieldRole.X_AXIS),
            DataBinding(binding_id="by", field_name="Sales", role=FieldRole.Y_AXIS),
        ),
        properties={
            "custom_visual_spec": {
                "schema_version": "1.0.0",
                "max_data_points": 50_000,
                "layers": [{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis"}],
            }
        },
    )
    presentation_op = add_visual("page-1", visual)
    sales_entity = Entity(
        name="sales",
        fields=(
            Field(name="Region", data_type=DataType.STRING),
            Field(name="Sales", data_type=DataType.DECIMAL),
        ),
    )
    op = add_parameter(Parameter(name="Region", data_type=DataType.STRING))
    entity_op = add_entity(sales_entity)
    ops = (entity_op, op)
    return Proposal(
        proposal_id=uuid.uuid4().hex,
        doc_id=doc_id,
        tenant_id=tenant_id,
        project_id=project_id,
        base_version=1,
        base_checksum=checksum,
        head_checksum=checksum,
        message="high cost custom visual",
        ops=ops,
        diff=preview(base_semantic, list(ops)),
        created_at=datetime.now(UTC).isoformat(),
        author="agent-1",
        candidate_semantic=materialize(base_semantic, list(ops)),
        candidate_presentation=materialize_presentation(base_presentation, [presentation_op]),
        candidate_interaction=base_interaction,
        presentation_ops=(presentation_op,),
    )


@pytest.mark.usefixtures("s04_listener")
def test_agent_proposal_high_cost_custom_visual_requires_confirmation() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_agh_{run}"
    project_id = f"p_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        doc_id, checksum = _seed(store, tenant_id, project_id)
        _grant_editor(store, tenant_id, project_id, "human-1")
        proposal = _high_cost_proposal(tenant_id, project_id, doc_id, checksum)
        store.save_agent_proposal(proposal)

        with pytest.raises(IdempotencyConflictError, match="confirm_high_cost"):
            store.approve_agent_proposal_to_draft(
                tenant_id, proposal.proposal_id, approver_id="human-1"
            )

        approved = store.approve_agent_proposal_to_draft(
            tenant_id, proposal.proposal_id, approver_id="human-1", confirm_high_cost=True
        )
        replay = store.approve_agent_proposal_to_draft(
            tenant_id, proposal.proposal_id, approver_id="human-1", confirm_high_cost=True
        )
        assert approved.id == replay.id == f"agent-{proposal.proposal_id}"
        assert approved.version_number == 2
    finally:
        store.close()


@pytest.mark.usefixtures("s04_listener")
def test_agent_proposal_approval_is_atomic_and_replay_idempotent() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_ag_{run}"
    project_id = f"p_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        doc_id, checksum = _seed(store, tenant_id, project_id)
        _grant_editor(store, tenant_id, project_id, "human-1")
        proposal = _proposal(tenant_id, project_id, doc_id, checksum)
        store.save_agent_proposal(proposal)

        created = store.approve_agent_proposal_to_draft(
            tenant_id, proposal.proposal_id, approver_id="human-1"
        )
        replay = store.approve_agent_proposal_to_draft(
            tenant_id, proposal.proposal_id, approver_id="human-1"
        )

        assert created.id == replay.id == f"agent-{proposal.proposal_id}"
        assert created.version_number == replay.version_number == 2
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                "SELECT status, decided_by, draft_version_id FROM agent_proposals WHERE proposal_id=%s",
                (proposal.proposal_id,),
            )
            decision = cursor.fetchone()
            cursor.execute(
                "SELECT count(*) AS count FROM versions WHERE project_id=%s",
                (project_id,),
            )
            count = cursor.fetchone()["count"]
        assert decision == {
            "status": "approved",
            "decided_by": "human-1",
            "draft_version_id": created.id,
        }
        assert count == 2
    finally:
        store.close()


@pytest.mark.usefixtures("s04_listener")
def test_authoring_draft_settles_applied_proposal_and_replays() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id = f"t_ag_{run}", f"p_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        doc_id, checksum = _seed(store, tenant_id, project_id)
        _grant_editor(store, tenant_id, project_id, "human-1")
        store.upsert_permission_assignment(
            tenant_id, "human-1", ResourceScope.PROJECT.value, project_id, APPLY_AUTHORING_PERMISSION
        )
        proposal = _proposal(tenant_id, project_id, doc_id, checksum)
        store.save_agent_proposal(proposal)
        params = dict(principal_id="human-1", idempotency_key="applied", base_version=1,
                      base_checksum=checksum, semantic_ops=list(proposal.ops),
                      presentation_ops=list(proposal.presentation_ops),
                      interaction_ops=list(proposal.interaction_ops),
                      applied_proposal_id=proposal.proposal_id)

        draft = store.apply_authoring_operations_to_draft(tenant_id, project_id, **params)
        replay = store.apply_authoring_operations_to_draft(tenant_id, project_id, **params)

        assert draft.id == replay.id and draft.version_number == 2
        with store.transaction(tenant_id) as cursor:
            cursor.execute("""SELECT status, decided_by, draft_version_id FROM agent_proposals
                              WHERE tenant_id=%s AND proposal_id=%s""",
                           (tenant_id, proposal.proposal_id))
            assert cursor.fetchone() == {
                "status": "approved", "decided_by": "human-1", "draft_version_id": draft.id,
            }
    finally:
        store.close()


@pytest.mark.usefixtures("s04_listener")
def test_agent_proposal_rejects_self_approval_identity_conflict_and_tampering() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_agx_{run}"
    project_id = f"p_{run}"
    store = PostgresStore(S04_DSN, max_connections=4)
    try:
        doc_id, checksum = _seed(store, tenant_id, project_id)
        proposal = _proposal(tenant_id, project_id, doc_id, checksum)
        _grant_editor(store, tenant_id, project_id, proposal.author, "human-1")
        store.save_agent_proposal(proposal)

        with pytest.raises(IdempotencyConflictError, match="cannot approve"):
            store.approve_agent_proposal_to_draft(
                tenant_id, proposal.proposal_id, approver_id=proposal.author
            )

        forged = replace(proposal, author="different-agent")
        with pytest.raises(IdempotencyConflictError, match="different immutable content"):
            store.save_agent_proposal(forged)

        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE agent_proposals
                   SET proposal_payload=jsonb_set(proposal_payload, '{identity,message}', %s)
                   WHERE proposal_id=%s""",
                (Json("tampered"), proposal.proposal_id),
            )
        with pytest.raises(IdempotencyConflictError, match="tampered"):
            store.approve_agent_proposal_to_draft(
                tenant_id, proposal.proposal_id, approver_id="human-1"
            )
    finally:
        store.close()


@pytest.mark.usefixtures("s04_listener")
def test_agent_proposal_two_approvers_create_only_one_draft() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_agc_{run}"
    project_id = f"p_{run}"
    seed = PostgresStore(S04_DSN, max_connections=4)
    try:
        doc_id, checksum = _seed(seed, tenant_id, project_id)
        _grant_editor(seed, tenant_id, project_id, "human-a", "human-b")
        proposal = _proposal(tenant_id, project_id, doc_id, checksum)
        seed.save_agent_proposal(proposal)
    finally:
        seed.close()

    barrier = Barrier(2)
    results: list[tuple[str, object]] = []

    def approve(approver: str) -> None:
        store = PostgresStore(S04_DSN, max_connections=2)
        try:
            barrier.wait()
            try:
                results.append(
                    (
                        "ok",
                        store.approve_agent_proposal_to_draft(
                            tenant_id, proposal.proposal_id, approver_id=approver
                        ),
                    )
                )
            except Exception as exc:
                results.append(("error", exc))
        finally:
            store.close()

    threads = [Thread(target=approve, args=("human-a",)), Thread(target=approve, args=("human-b",))]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=10)

    assert [kind for kind, _ in results].count("ok") == 1
    errors = [value for kind, value in results if kind == "error"]
    assert len(errors) == 1 and isinstance(errors[0], IdempotencyConflictError)
    verify = PostgresStore(S04_DSN)
    try:
        with verify.transaction(tenant_id) as cursor:
            cursor.execute("SELECT count(*) AS count FROM versions WHERE project_id=%s", (project_id,))
            assert cursor.fetchone()["count"] == 2
    finally:
        verify.close()
