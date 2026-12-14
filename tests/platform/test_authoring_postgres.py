from __future__ import annotations

import uuid
from concurrent.futures import ThreadPoolExecutor

import psycopg2
import pytest

from apps.dataviz_service.contracts import IdempotencyConflictError, Project, Tenant
from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    PermissionAssignment,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.storage.postgres import PostgresStore
from core.authoring.interaction_operations import InteractionOperation
from core.authoring.operations import Operation, add_metric, add_rls_intent
from core.authoring.presentation_operations import PresentationOperation
from core.contracts.interaction_ir import (
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.permissions import Permission
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    RLSIntent,
    SemanticModel,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


pytestmark = pytest.mark.usefixtures("s04_listener")


def _metric(name: str) -> Metric:
    return Metric(
        name=name,
        expression=Expression(
            kind="agg",
            name="sum",
            children=(Expression(kind="field_ref", entity="Sales", name="Amount"),),
        ),
        entity="Sales",
        data_type=DataType.DECIMAL,
    )


def _base_ir(doc_id: str) -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    semantic = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Authoring Test",
        entities=[
            Entity(
                name="Sales",
                fields=[Field(name="Amount", data_type=DataType.DECIMAL)],
            )
        ],
    )
    presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    return semantic, presentation, interaction


def _seed(store: PostgresStore, run: str) -> tuple[str, str, str]:
    tenant_id = f"author_t_{run}"
    project_id = f"author_p_{run}"
    version_id = f"author_v_{run}"
    store.create_tenant(Tenant(id=tenant_id, name="Authoring tenant"))
    store.create_project(Project(id=project_id, tenant_id=tenant_id, name="Authoring project"))
    semantic, presentation, interaction = _base_ir(project_id)
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    with store.transaction(tenant_id) as cursor:
        cursor.execute(
            """INSERT INTO versions(
                   tenant_id, project_id, id, version_number, checksum, is_active,
                   semantic_model, presentation_ir, interaction_ir, created_at
               ) VALUES (%s,%s,%s,1,%s,true,%s,%s,%s,now())""",
            (
                tenant_id,
                project_id,
                version_id,
                checksum,
                __import__("psycopg2").extras.Json(semantic.to_dict()),
                __import__("psycopg2").extras.Json(presentation.to_dict()),
                __import__("psycopg2").extras.Json(interaction.to_dict()),
            ),
        )
    return tenant_id, project_id, checksum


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


def test_human_authoring_is_durable_cas_and_lost_response_replay() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum = _seed(store, run)
        _grant_editor(store, tenant_id, project_id, "human:author")
        op = add_metric(_metric("Revenue"))
        created = store.apply_authoring_operations_to_draft(
            tenant_id,
            project_id,
            principal_id="human:author",
            idempotency_key="mutation-1",
            base_version=1,
            base_checksum=checksum,
            semantic_ops=[op],
            presentation_ops=[],
            interaction_ops=[],
            message="Add Revenue",
        )
        assert created.version_number == 2

        replay = store.apply_authoring_operations_to_draft(
            tenant_id,
            project_id,
            principal_id="human:author",
            idempotency_key="mutation-1",
            base_version=1,
            base_checksum=checksum,
            semantic_ops=[op],
            presentation_ops=[],
            interaction_ops=[],
            message="Add Revenue",
        )
        assert replay.id == created.id

        state = store.get_authoring_state(tenant_id, project_id)
        assert state["head"]["version_number"] == 2
        assert state["head"]["semantic"]["metrics"][0]["name"] == "Revenue"
        assert state["head"]["parent_version_id"].startswith("author_v_")
        assert state["head"]["created_by"] == "human:author"

        with pytest.raises(IdempotencyConflictError, match="different immutable content"):
            store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id="human:author",
                idempotency_key="mutation-1",
                base_version=1,
                base_checksum=checksum,
                semantic_ops=[op],
                presentation_ops=[],
                interaction_ops=[],
                message="Changed message",
            )
        with pytest.raises(IdempotencyConflictError, match="stale"):
            store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id="human:author",
                idempotency_key="mutation-stale",
                base_version=1,
                base_checksum=checksum,
                semantic_ops=[add_metric(_metric("Margin"))],
                presentation_ops=[],
                interaction_ops=[],
            )
    finally:
        store.close()


def test_human_authoring_two_writers_cannot_both_advance_same_head() -> None:
    seed_store = PostgresStore(S04_DSN)
    seed_store.migrate()
    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, checksum = _seed(seed_store, run)
    _grant_editor(seed_store, tenant_id, project_id, "human:writer-a", "human:writer-b")
    seed_store.close()

    def write(key: str, metric: str) -> str:
        store = PostgresStore(S04_DSN)
        try:
            return store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id=f"human:{key}",
                idempotency_key=key,
                base_version=1,
                base_checksum=checksum,
                semantic_ops=[add_metric(_metric(metric))],
                presentation_ops=[],
                interaction_ops=[],
            ).id
        finally:
            store.close()

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = [pool.submit(write, "writer-a", "Metric A"), pool.submit(write, "writer-b", "Metric B")]
        outcomes = []
        for future in futures:
            try:
                outcomes.append(("ok", future.result()))
            except IdempotencyConflictError:
                outcomes.append(("conflict", None))
    assert sorted(kind for kind, _ in outcomes) == ["conflict", "ok"]


def test_general_human_authoring_cannot_modify_semantic_rls() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum = _seed(store, run)
        rls = RLSIntent(
            name="OwnerOnly",
            entity="Sales",
            expression=Expression(kind="literal", value=True, data_type=DataType.BOOLEAN),
        )
        with pytest.raises(IdempotencyConflictError, match="dedicated security capability"):
            store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id="human:author",
                idempotency_key="rls-mutation",
                base_version=1,
                base_checksum=checksum,
                semantic_ops=[add_rls_intent(rls)],
                presentation_ops=[],
                interaction_ops=[],
            )
    finally:
        store.close()


def test_operation_json_roundtrip_remains_typed() -> None:
    original = add_metric(_metric("Revenue"))
    restored = Operation.from_dict(original.to_dict())
    assert restored == original


def test_real_postgresql_rls_isolation_with_non_superuser_role() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    tenant_1, project_1, _ = _seed(store, f"rls1_{run}")
    tenant_2, project_2, _ = _seed(store, f"rls2_{run}")

    with store.transaction(tenant_1) as cursor:
        cursor.execute(
            """DO $$
            BEGIN
                IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 's04_restricted_author') THEN
                    CREATE ROLE s04_restricted_author NOSUPERUSER NOBYPASSRLS;
                END IF;
                GRANT s04_restricted_author TO dataviz_s04;
                GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA public TO s04_restricted_author;
            END
            $$;"""
        )

    conn = psycopg2.connect(S04_DSN)
    try:
        with conn:
            with conn.cursor() as cur:
                cur.execute("SET ROLE s04_restricted_author")
                cur.execute("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
                super_flag, bypass_flag = cur.fetchone()
                assert not super_flag
                assert not bypass_flag

                cur.execute("SET app.tenant_id = %s", (tenant_1,))
                cur.execute("SELECT id FROM versions WHERE tenant_id = %s", (tenant_1,))
                t1_rows = cur.fetchall()
                assert len(t1_rows) >= 1

                cur.execute("SELECT id FROM versions WHERE tenant_id = %s", (tenant_2,))
                t2_rows = cur.fetchall()
                assert len(t2_rows) == 0

                cur.execute("SET app.tenant_id = %s", (tenant_2,))
                cur.execute("SELECT id FROM versions WHERE tenant_id = %s", (tenant_2,))
                assert len(cur.fetchall()) >= 1
                cur.execute("SELECT id FROM versions WHERE tenant_id = %s", (tenant_1,))
                assert len(cur.fetchall()) == 0
    finally:
        conn.close()
        store.close()


def test_canonical_version_cannot_be_overwritten_by_complete_or_materialize() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum = _seed(store, run)
        state = store.get_authoring_state(tenant_id, project_id)
        version_id = state["head"]["id"]

        semantic, presentation, interaction = _base_ir(project_id)

        with pytest.raises(IdempotencyConflictError, match="cannot be overwritten by materialization"):
            store.materialize_version(
                tenant_id,
                version_id,
                render_plan={"schema_version": "2.1.0", "visuals": [], "interactions": []},
                semantic_model=semantic,
                presentation_ir=presentation,
                interaction_ir=interaction,
            )

        with pytest.raises(IdempotencyConflictError, match="already populated or authored"):
            store.enqueue_job(
                tenant_id=tenant_id,
                job_id=f"job-{run}",
                project_id=project_id,
                version_id=version_id,
                job_type="TABLEAU_TO_PBIP",
                input_payload={"source_artifact": "demo.twbx"},
                idempotency_key=f"idem-{run}",
            )
    finally:
        store.close()


def test_rollback_blocks_rls_mutation_without_capability_and_succeeds_when_authorized() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum_1 = _seed(store, run)
        _grant_editor(store, tenant_id, project_id, "human:author")
        for permission in (Permission.REVERT, Permission.MANAGE_RLS):
            AuthorizationService(store).grant_permission(
                PermissionAssignment(
                    principal_id="human:author",
                    tenant_id=tenant_id,
                    permission=permission,
                    scope=ResourceScope.PROJECT,
                    resource_id=project_id,
                )
            )

        rls = RLSIntent(
            name="SalesPolicy",
            entity="Sales",
            expression=Expression(kind="literal", value=True, data_type=DataType.BOOLEAN),
        )
        v2 = store.apply_authoring_operations_to_draft(
            tenant_id,
            project_id,
            principal_id="human:author",
            idempotency_key=f"rls-add-{run}",
            base_version=1,
            base_checksum=checksum_1,
            semantic_ops=[add_rls_intent(rls)],
            presentation_ops=[],
            interaction_ops=[],
            can_manage_rls=True,
        )
        assert v2.version_number == 2

        with pytest.raises(IdempotencyConflictError, match="Rollback cannot mutate semantic RLS policy"):
            store.rollback_authoring_to_draft(
                tenant_id,
                project_id,
                principal_id="human:author",
                idempotency_key=f"rb-denied-{run}",
                base_version=2,
                base_checksum=v2.checksum,
                target_version=1,
                can_manage_rls=False,
            )

        v3 = store.rollback_authoring_to_draft(
            tenant_id,
            project_id,
            principal_id="human:author",
            idempotency_key=f"rb-allowed-{run}",
            base_version=2,
            base_checksum=v2.checksum,
            target_version=1,
            can_manage_rls=True,
        )
        assert v3.version_number == 3
    finally:
        store.close()


def test_cross_ir_consistency_validation_in_draft_mutation() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum = _seed(store, run)
        _grant_editor(store, tenant_id, project_id, "human:author")

        invalid_binding = DataBinding(
            binding_id="b1",
            field_name="NonExistentField",
            role=FieldRole.VALUE,
        )
        invalid_visual = VisualPresentation(
            visual_id="v1",
            intent="bar",
            bindings=(invalid_binding,),
        )
        op = PresentationOperation(
            kind="add",
            target="visual",
            name="v1",
            page_id="page-1",
            payload=invalid_visual,
        )
        with pytest.raises(ValueError, match="references nonexistent semantic field"):
            store.apply_authoring_operations_to_draft(
                tenant_id,
                project_id,
                principal_id="human:author",
                idempotency_key=f"bad-cross-ir-{run}",
                base_version=1,
                base_checksum=checksum,
                semantic_ops=[],
                presentation_ops=[op],
                interaction_ops=[],
            )
    finally:
        store.close()


def test_global_filter_interaction_operation_roundtrip() -> None:
    condition = FilterCondition(
        filter_id="gf_1",
        name="Global Filter 1",
        target_field="Sales.Amount",
        operator=FilterOperator.GREATER_THAN,
        values=(100,),
        scope=FilterScope.WORKBOOK,
    )
    op = InteractionOperation(
        kind="add",
        target="global_filter",
        name="gf_1",
        payload=condition,
    )
    serialized = {
        "kind": "add",
        "target": "global_filter",
        "name": "gf_1",
        "payload": condition.to_dict(),
    }
    restored = InteractionOperation.from_dict(serialized)
    assert restored.kind == op.kind
    assert restored.target == "global_filter"
    assert restored.name == op.name
    assert restored.payload is not None
    assert restored.payload.filter_id == "gf_1"


def test_expression_scalar_validation_rejects_query_dict() -> None:
    with pytest.raises(ValueError, match="literal value must be a scalar"):
        Expression(kind="literal", value={"query": "SELECT * FROM secrets"})


def test_authoring_rederives_render_plan_from_three_ir_and_drops_stale_runtime() -> None:
    store = PostgresStore(S04_DSN)
    store.migrate()
    run = uuid.uuid4().hex[:10]
    try:
        tenant_id, project_id, checksum = _seed(store, run)
        _grant_editor(store, tenant_id, project_id, "human:author")
        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                """UPDATE versions
                   SET render_plan=%s, runtime_results=%s
                   WHERE tenant_id=%s AND project_id=%s AND version_number=1""",
                (
                    __import__("psycopg2").extras.Json(
                        {
                            "schema_version": "2.1.0",
                            "visuals": [{"name": "stale-parent", "kind": "table"}],
                            "interactions": [],
                        }
                    ),
                    __import__("psycopg2").extras.Json(
                        {"schema_version": "2.0.0", "visuals": {"stale-parent": {}}}
                    ),
                    tenant_id,
                    project_id,
                ),
            )

        visual = VisualPresentation(
            visual_id="authored-bar",
            intent="bar",
            bindings=(
                DataBinding(
                    binding_id="amount-value",
                    field_name="Amount",
                    role=FieldRole.VALUE,
                ),
            ),
        )
        op = PresentationOperation(
            kind="add",
            target="visual",
            name="authored-bar",
            page_id="page-1",
            payload=visual,
        )
        created = store.apply_authoring_operations_to_draft(
            tenant_id,
            project_id,
            principal_id="human:author",
            idempotency_key=f"three-ir-plan-{run}",
            base_version=1,
            base_checksum=checksum,
            semantic_ops=[],
            presentation_ops=[op],
            interaction_ops=[],
        )

        with store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT render_plan, runtime_results
                   FROM versions WHERE tenant_id=%s AND id=%s""",
                (tenant_id, created.id),
            )
            row = cursor.fetchone()
        assert row is not None
        assert row["render_plan"]["metadata"]["derivation"] == "semantic+presentation+interaction"
        assert [visual["name"] for visual in row["render_plan"]["visuals"]] == ["authored-bar"]
        assert row["render_plan"]["visuals"][0]["page"] == "page-1"
        assert row["runtime_results"] is None
    finally:
        store.close()
