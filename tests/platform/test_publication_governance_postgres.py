from __future__ import annotations

import json
import os
import uuid
from datetime import datetime
from threading import Barrier, Thread

import psycopg2
import pytest
from psycopg2.extras import Json

from apps.dataviz_service.contracts import (
    IdempotencyConflictError,
    ResourceNotFoundError,
    Scope,
)
from apps.dataviz_service.governance.publication import (
    ApprovalRecord,
    PublicationCandidate,
    PublicationConflictError,
    PublicationKind,
    PublicationService,
    publication_version_checksum,
)
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    Permission,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, SemanticModel

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DSN = "postgresql://dataviz_s04:s04_local@127.0.0.1:54329/dataviz_s04"


def _principal(user_id: str, tenant_id: str) -> Principal:
    return Principal(
        id=user_id,
        tenant_id=tenant_id,
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime(2030, 1, 1),
    )


def _grant(
    authz: AuthorizationService,
    *,
    tenant_id: str,
    project_id: str,
    principal_id: str,
    permissions: tuple[Permission, ...],
) -> None:
    for permission in permissions:
        authz.grant_permission(
            PermissionAssignment(
                principal_id=principal_id,
                tenant_id=tenant_id,
                permission=permission,
                scope=ResourceScope.PROJECT,
                resource_id=project_id,
            )
        )


def _three_ir(doc_id: str, label: str) -> tuple[SemanticModel, PresentationIR, InteractionIR]:
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name=f"model-{label}")
    presentation = PresentationIR(
        doc_id=doc_id,
        title=f"Report {label}",
        pages=(PagePresentation(page_id="page-1", name=f"Page {label}"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
        metadata={"label": label},
    )
    return semantic, presentation, interaction


def _seed_project(
    store: PostgresStore,
    tenant_id: str,
    project_id: str,
    version_count: int,
) -> None:
    store.migrate()
    with store.transaction(tenant_id) as cursor:
        cursor.execute(
            "INSERT INTO tenants(id, name) VALUES (%s, %s) ON CONFLICT (id) DO NOTHING",
            (tenant_id, "Publication Test"),
        )
        cursor.execute(
            """INSERT INTO projects(tenant_id, id, name)
               VALUES (%s, %s, %s)
               ON CONFLICT (tenant_id, id) DO NOTHING""",
            (tenant_id, project_id, "Publication Project"),
        )
        for number in range(1, version_count + 1):
            semantic, presentation, interaction = _three_ir(f"doc-{project_id}", f"v{number}")
            checksum = publication_version_checksum(
                semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
            )
            cursor.execute(
                """INSERT INTO versions(
                       tenant_id, project_id, id, version_number, checksum,
                       semantic_model, presentation_ir, interaction_ir
                   ) VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
                (
                    tenant_id,
                    project_id,
                    f"{project_id}-v{number}",
                    number,
                    checksum,
                    Json(semantic.to_dict()),
                    Json(presentation.to_dict()),
                    Json(interaction.to_dict()),
                ),
            )


def _configured(
    store: PostgresStore,
    tenant_id: str,
    organization_id: str,
    project_id: str,
) -> tuple[PublicationService, AuthorizationService, Principal, Principal, Principal, ResourceRef]:
    authz = AuthorizationService(store)
    requester = _principal(f"requester-{project_id}", tenant_id)
    approver = _principal(f"approver-{project_id}", tenant_id)
    reverter = _principal(f"reverter-{project_id}", tenant_id)
    _grant(
        authz,
        tenant_id=tenant_id,
        project_id=project_id,
        principal_id=requester.id,
        permissions=(Permission.REQUEST_PUBLISH,),
    )
    _grant(
        authz,
        tenant_id=tenant_id,
        project_id=project_id,
        principal_id=approver.id,
        permissions=(Permission.PUBLISH,),
    )
    _grant(
        authz,
        tenant_id=tenant_id,
        project_id=project_id,
        principal_id=reverter.id,
        permissions=(Permission.REVERT, Permission.REQUEST_PUBLISH),
    )
    resource = ResourceRef(
        tenant_id=tenant_id,
        organization_id=organization_id,
        project_id=project_id,
    )
    return PublicationService(authz, store, store), authz, requester, approver, reverter, resource


@pytest.mark.usefixtures("s04_listener")
def test_publication_survives_restart_and_lost_response_replay() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_pub_{run}"
    project_id = f"p_{run}"
    organization_id = f"org_{run}"
    store = PostgresStore(S04_DSN)
    _seed_project(store, tenant_id, project_id, 1)
    service, authz, requester, approver, _, resource = _configured(
        store, tenant_id, organization_id, project_id
    )

    candidate = service.request_publication(requester, resource, target_version=1)
    approval = service.approve(approver, candidate.id)
    published = service.publish(approver, candidate.id, approval_id=approval.id)
    store.close()

    restarted = PostgresStore(S04_DSN)
    try:
        service_after_restart = PublicationService(
            AuthorizationService(restarted), restarted, restarted
        )
        assert service_after_restart.published_version(resource) == 1
        assert service_after_restart.history(resource) == (published,)
        replay = service_after_restart.publish(approver, candidate.id, approval_id=approval.id)
        assert replay == published
        assert service_after_restart.history(resource) == (published,)
        with pytest.raises(ResourceNotFoundError):
            restarted.get_publication_candidate(f"foreign_{run}", candidate.id)
    finally:
        restarted.close()


@pytest.mark.usefixtures("s04_listener")
def test_repository_rejects_forged_target_hash_and_candidate_identity_collision() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_forge_{run}"
    project_id = f"p_{run}"
    organization_id = f"org_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_project(store, tenant_id, project_id, 1)
        service, _, requester, approver, _, resource = _configured(
            store, tenant_id, organization_id, project_id
        )
        with pytest.raises(PublicationConflictError, match="does not exist"):
            service.request_publication(requester, resource, target_version=999)

        nonexistent = PublicationCandidate(
            tenant_id=tenant_id,
            organization_id=organization_id,
            project_id=project_id,
            target_version=999,
            target_checksum="a" * 64,
            diff_sha256="b" * 64,
            requested_by=requester.id,
        )
        with pytest.raises(PublicationConflictError, match="existing durable"):
            store.save_publication_candidate(nonexistent)

        forged = nonexistent.model_copy(
            update={
                "id": str(uuid.uuid4()),
                "target_version": 1,
            }
        )
        stored = store.save_publication_candidate(forged)
        with pytest.raises(IdempotencyConflictError, match="different immutable identity"):
            store.save_publication_candidate(
                stored.model_copy(update={"requested_by": f"other-{requester.id}"})
            )
        approval = ApprovalRecord(
            candidate_id=stored.id,
            tenant_id=tenant_id,
            organization_id=organization_id,
            project_id=project_id,
            target_version=1,
            kind=PublicationKind.PUBLISH,
            target_checksum=stored.target_checksum,
            diff_sha256=stored.diff_sha256,
            approved_by=approver.id,
        )
        stored_approval = store.save_publication_approval(approval)
        with pytest.raises(PublicationConflictError, match="authoritative target version"):
            store.activate_publication(
                tenant_id,
                candidate_id=stored.id,
                approval_id=stored_approval.id,
                published_by=approver.id,
            )
    finally:
        store.close()


@pytest.mark.usefixtures("s04_listener")
def test_two_replicas_same_base_publish_at_most_once() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_race_{run}"
    project_id = f"p_{run}"
    organization_id = f"org_{run}"
    first_store = PostgresStore(S04_DSN)
    second_store = PostgresStore(S04_DSN)
    try:
        _seed_project(first_store, tenant_id, project_id, 2)
        first, authz, requester, approver, _, resource = _configured(
            first_store, tenant_id, organization_id, project_id
        )
        second = PublicationService(authz, second_store, second_store)
        first_candidate = first.request_publication(requester, resource, target_version=1)
        second_candidate = first.request_publication(requester, resource, target_version=2)
        first_approval = first.approve(approver, first_candidate.id)
        second_approval = first.approve(approver, second_candidate.id)

        barrier = Barrier(3)
        results: list[object] = []
        errors: list[Exception] = []

        def invoke(call: object) -> None:
            barrier.wait(timeout=5)
            try:
                results.append(call())
            except Exception as exc:
                errors.append(exc)

        workers = [
            Thread(
                target=invoke,
                args=(lambda: first.publish(approver, first_candidate.id, approval_id=first_approval.id),),
            ),
            Thread(
                target=invoke,
                args=(lambda: second.publish(approver, second_candidate.id, approval_id=second_approval.id),),
            ),
        ]
        for worker in workers:
            worker.start()
        barrier.wait(timeout=5)
        for worker in workers:
            worker.join(timeout=10)
        assert all(not worker.is_alive() for worker in workers)
        assert len(results) == 1
        assert len(errors) == 1
        assert isinstance(errors[0], PublicationConflictError)
        assert len(first.history(resource)) == 1
        assert first.published_version(resource) in {1, 2}
    finally:
        first_store.close()
        second_store.close()


@pytest.mark.usefixtures("s04_listener")
def test_tampered_three_ir_is_rejected_and_rollback_uses_durable_history() -> None:
    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_tamper_{run}"
    project_id = f"p_{run}"
    organization_id = f"org_{run}"
    store = PostgresStore(S04_DSN)
    try:
        _seed_project(store, tenant_id, project_id, 3)
        service, authz, requester, approver, reverter, resource = _configured(
            store, tenant_id, organization_id, project_id
        )
        v1 = service.request_publication(requester, resource, target_version=1)
        v1_approval = service.approve(approver, v1.id)
        service.publish(approver, v1.id, approval_id=v1_approval.id)
        v2 = service.request_publication(requester, resource, target_version=2)
        v2_approval = service.approve(approver, v2.id)
        service.publish(approver, v2.id, approval_id=v2_approval.id)

        rollback = service.request_rollback(reverter, resource, target_version=1)
        _grant(
            authz,
            tenant_id=tenant_id,
            project_id=project_id,
            principal_id=approver.id,
            permissions=(Permission.REVERT,),
        )
        rollback_approval = service.approve(approver, rollback.id)
        record = service.rollback(reverter, rollback.id, approval_id=rollback_approval.id)
        assert record.previous_version == 2
        assert record.target_version == 1
        assert [item.target_version for item in service.history(resource)] == [1, 2, 1]

        with pytest.raises(PublicationConflictError, match="rollback"):
            service.request_publication(requester, resource, target_version=2)
        candidate = service.request_publication(requester, resource, target_version=3)
        approval = service.approve(approver, candidate.id)
        with pytest.raises(psycopg2.Error, match="write-once"):
            with store.transaction(tenant_id) as cursor:
                cursor.execute(
                    """UPDATE versions
                       SET presentation_ir = jsonb_set(presentation_ir, '{title}', to_jsonb(%s::text))
                       WHERE tenant_id=%s AND project_id=%s AND version_number=3""",
                    ("tampered", tenant_id, project_id),
                )
        admin = psycopg2.connect(S04_DSN)
        admin.autocommit = True
        try:
            with admin.cursor() as cursor:
                cursor.execute("ALTER TABLE versions DISABLE TRIGGER versions_write_once_fence")
                cursor.execute(
                    """UPDATE versions
                       SET presentation_ir = jsonb_set(presentation_ir, '{title}', to_jsonb(%s::text))
                       WHERE tenant_id=%s AND project_id=%s AND version_number=3""",
                    ("tampered", tenant_id, project_id),
                )
                cursor.execute("ALTER TABLE versions ENABLE TRIGGER versions_write_once_fence")
        finally:
            admin.close()
        with pytest.raises(PublicationConflictError, match="checksum"):
            service.publish(approver, candidate.id, approval_id=approval.id)
        with pytest.raises(PublicationConflictError, match="changed|checksum"):
            store.activate_publication(
                tenant_id,
                candidate_id=candidate.id,
                approval_id=approval.id,
                published_by=approver.id,
            )
        assert service.published_version(resource) == 1
    finally:
        store.close()

EVIDENCE_DSN_ENV = "DATAVIZ_PUBLICATION_EVIDENCE_PG_DSN"


@pytest.mark.skipif(not os.environ.get(EVIDENCE_DSN_ENV), reason=f"{EVIDENCE_DSN_ENV} not set")
def test_live_same_ir_refresh_binds_durable_data_evidence_into_reviewed_diff() -> None:
    from apps.dataviz_service.tests.test_publication_approval import (
        SECRET_OBJECT_KEY,
        SECRET_PROVENANCE,
        prepared_snapshots,
        snapshot_manifest,
    )

    run = uuid.uuid4().hex[:10]
    tenant_id, project_id, organization_id = f"t_pubdata_{run}", f"p_{run}", f"org_{run}"
    store = PostgresStore(os.environ[EVIDENCE_DSN_ENV])
    try:
        store.migrate()
        semantic, presentation, interaction = _three_ir(f"doc-{project_id}", "same")
        same_checksum = publication_version_checksum(
            semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
        )
        with store.transaction(tenant_id) as cursor:
            cursor.execute("INSERT INTO tenants(id, name) VALUES (%s, %s)", (tenant_id, "Evidence"))
            cursor.execute("INSERT INTO projects(tenant_id, id, name) VALUES (%s, %s, %s)",
                           (tenant_id, project_id, "Evidence Project"))
            for number in (1, 2):
                cursor.execute(
                    """INSERT INTO versions(tenant_id, project_id, id, version_number, checksum,
                           semantic_model, presentation_ir, interaction_ir)
                       VALUES (%s,%s,%s,%s,%s,%s,%s,%s)""",
                    (tenant_id, project_id, f"{project_id}-v{number}", number, same_checksum,
                     Json(semantic.to_dict()), Json(presentation.to_dict()),
                     Json(interaction.to_dict())),
                )
            for number, content in ((1, "orders-v1"), (2, "orders-v2")):
                manifest = snapshot_manifest("orders", content=content, rows=number,
                                             tenant_id=tenant_id)
                store._bind_prepared_snapshots(cursor, tenant_id, f"{project_id}-v{number}",
                                               prepared_snapshots({"orders": manifest}))
        service, authz, requester, approver, _, resource = _configured(
            store, tenant_id, organization_id, project_id
        )
        _grant(authz, tenant_id=tenant_id, project_id=project_id, principal_id=requester.id,
               permissions=(Permission.READ,))
        first = service.request_publication(requester, resource, target_version=1)
        service.publish(approver, first.id, approval_id=service.approve(approver, first.id).id)

        refresh = service.request_publication(requester, resource, target_version=2)
        assert refresh.target_checksum == first.target_checksum == same_checksum
        review = service.review_candidate(requester, refresh.id)
        assert review.diff_sha256 == refresh.diff_sha256
        assert review.diff["data_changes"]["comparison"] == "verified"
        assert review.diff["data_changes"]["sources"][0]["change"] == "modified"
        encoded = json.dumps(review.diff)
        assert SECRET_OBJECT_KEY not in encoded and SECRET_PROVENANCE not in encoded
        with pytest.raises(ResourceNotFoundError):
            service.review_candidate(_principal(requester.id, f"foreign_{run}"), refresh.id)

        record = service.publish(
            approver, refresh.id, approval_id=service.approve(approver, refresh.id).id
        )
        assert (record.target_version, record.diff_sha256) == (2, refresh.diff_sha256)
    finally:
        store.close()
