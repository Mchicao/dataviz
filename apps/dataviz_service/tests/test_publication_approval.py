from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from dataclasses import asdict
from datetime import datetime
from threading import Barrier, RLock, Thread
from typing import Any

import pytest

from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError, Scope
from apps.dataviz_service.governance.publication import (
    ApprovalRecord,
    PublicationApprovalError,
    PublicationCandidate,
    PublicationConflictError,
    PublicationDataStatus,
    PublicationKind,
    PublicationRecord,
    PublicationService,
    PublicationSnapshot,
    publication_diff_sha256,
    publication_version_diff_payload,
)
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    InMemoryAuthorizationRepository,
    Permission,
    PermissionAssignment,
    ResourceRef,
    ResourceScope,
)
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.postgres import (
    DatasetFileReference,
    DatasetManifest,
    DatasetPhysicalField,
    PostgresStore,
    _publication_data_evidence,
)
from apps.dataviz_service.storage.snapshots import PreparedSnapshot, canonical_json

TENANT = "tenant-a"
ORG = "org-a"
PROJECT = "project-a"


def principal(user_id: str, tenant_id: str = TENANT) -> Principal:
    return Principal(
        id=user_id,
        tenant_id=tenant_id,
        issuer="https://issuer.example",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ, Scope.WRITE}),
        expires_at=datetime(2030, 1, 1),
    )


def resource(tenant_id: str = TENANT) -> ResourceRef:
    return ResourceRef(tenant_id=tenant_id, organization_id=ORG, project_id=PROJECT)


def grant(authz: AuthorizationService, user_id: str, *permissions: Permission) -> None:
    for permission in permissions:
        authz.grant_permission(
            PermissionAssignment(
                principal_id=user_id,
                tenant_id=TENANT,
                permission=permission,
                scope=ResourceScope.PROJECT,
                resource_id=PROJECT,
            )
        )


def checksum(label: str) -> str:
    return hashlib.sha256(label.encode("utf-8")).hexdigest()


class FakePublicationVersions:
    def __init__(self) -> None:
        self.snapshots: dict[tuple[str, str, str, int, int | None], PublicationSnapshot] = {}
        self.resolve_barrier: Barrier | None = None
        self.candidates: dict[tuple[str, str], PublicationCandidate] = {}
        self.approvals: dict[tuple[str, str], ApprovalRecord] = {}
        self.approval_by_candidate: dict[tuple[str, str], str] = {}
        self.published: dict[tuple[str, str], int] = {}
        self.records: dict[tuple[str, str], PublicationRecord] = {}
        self.history_by_project: dict[tuple[str, str], list[PublicationRecord]] = {}
        self.lock = RLock()

    def put(
        self,
        project: ResourceRef,
        target_version: int,
        *,
        base_version: int | None,
        diff: object,
        version_checksum: str | None = None,
    ) -> None:
        assert project.project_id is not None
        key = (
            project.tenant_id,
            project.organization_id,
            project.project_id,
            target_version,
            base_version,
        )
        self.snapshots[key] = PublicationSnapshot(
            tenant_id=project.tenant_id,
            organization_id=project.organization_id,
            project_id=project.project_id,
            target_version=target_version,
            checksum=version_checksum or checksum(f"v{target_version}:{base_version}"),
            diff_payload=diff,
        )

    def save_publication_candidate(self, candidate: PublicationCandidate) -> PublicationCandidate:
        key = (candidate.tenant_id, candidate.id)
        with self.lock:
            existing = self.candidates.get(key)
            if existing is not None:
                assert existing == candidate
                return existing
            self.candidates[key] = candidate
            return candidate

    def get_publication_candidate(self, tenant_id: str, candidate_id: str) -> PublicationCandidate:
        try:
            return self.candidates[(tenant_id, candidate_id)]
        except KeyError as exc:
            from apps.dataviz_service.contracts import ResourceNotFoundError

            raise ResourceNotFoundError("publication_candidate", candidate_id) from exc

    def save_publication_approval(self, approval: ApprovalRecord) -> ApprovalRecord:
        candidate_key = (approval.tenant_id, approval.candidate_id)
        with self.lock:
            existing_id = self.approval_by_candidate.get(candidate_key)
            if existing_id is not None:
                return self.approvals[(approval.tenant_id, existing_id)]
            self.approvals[(approval.tenant_id, approval.id)] = approval
            self.approval_by_candidate[candidate_key] = approval.id
            return approval

    def get_publication_approval(self, tenant_id: str, approval_id: str) -> ApprovalRecord:
        try:
            return self.approvals[(tenant_id, approval_id)]
        except KeyError as exc:
            from apps.dataviz_service.contracts import ResourceNotFoundError

            raise ResourceNotFoundError("publication_approval", approval_id) from exc

    def activate_publication(
        self, tenant_id: str, *, candidate_id: str, approval_id: str, published_by: str
    ) -> PublicationRecord:
        with self.lock:
            replay = self.records.get((tenant_id, approval_id))
            if replay is not None:
                if replay.candidate_id != candidate_id or replay.published_by != published_by:
                    raise PublicationConflictError("Publication approval has already been consumed.")
                return replay
            candidate = self.get_publication_candidate(tenant_id, candidate_id)
            approval = self.get_publication_approval(tenant_id, approval_id)
            if approval.candidate_id != candidate.id:
                raise PublicationApprovalError("Approval belongs to a different publication candidate.")
            project_key = (tenant_id, candidate.project_id)
            current = self.published.get(project_key)
            if current != candidate.expected_published_version:
                raise PublicationConflictError(
                    "Publication candidate is stale because the published version changed after review."
                )
            snapshot = self.snapshots[(tenant_id, candidate.organization_id, candidate.project_id,
                                       candidate.target_version, candidate.expected_published_version)]
            if (snapshot.checksum != candidate.target_checksum
                    or publication_diff_sha256(snapshot.diff_payload) != candidate.diff_sha256):
                raise PublicationConflictError(
                    "The authoritative target version or reviewed diff changed; recreate the candidate."
                )
            record = PublicationRecord(
                candidate_id=candidate.id,
                approval_id=approval.id,
                tenant_id=candidate.tenant_id,
                organization_id=candidate.organization_id,
                project_id=candidate.project_id,
                previous_version=current,
                target_version=candidate.target_version,
                kind=candidate.kind,
                target_checksum=candidate.target_checksum,
                diff_sha256=candidate.diff_sha256,
                approved_by=approval.approved_by,
                approved_at=approval.approved_at,
                published_by=published_by,
            )
            self.published[project_key] = candidate.target_version
            self.records[(tenant_id, approval_id)] = record
            self.history_by_project.setdefault(project_key, []).append(record)
            return record

    def get_published_version(self, tenant_id: str, project_id: str) -> int | None:
        return self.published.get((tenant_id, project_id))

    def get_publication_history(
        self, tenant_id: str, project_id: str
    ) -> tuple[PublicationRecord, ...]:
        return tuple(self.history_by_project.get((tenant_id, project_id), []))

    def resolve_publication_snapshot(
        self,
        project: ResourceRef,
        target_version: int,
        *,
        base_version: int | None,
    ) -> PublicationSnapshot:
        if self.resolve_barrier is not None:
            self.resolve_barrier.wait(timeout=5)
        assert project.project_id is not None
        key = (
            project.tenant_id,
            project.organization_id,
            project.project_id,
            target_version,
            base_version,
        )
        try:
            return self.snapshots[key]
        except KeyError as exc:
            raise PublicationConflictError("Authoritative target version/diff does not exist.") from exc


def configured_service() -> tuple[
    PublicationService,
    AuthorizationService,
    FakePublicationVersions,
    Principal,
    Principal,
    Principal,
    ResourceRef,
]:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    versions = FakePublicationVersions()
    requester = principal("requester")
    approver = principal("approver")
    reverter = principal("reverter")
    grant(authz, requester.id, Permission.REQUEST_PUBLISH)
    grant(authz, approver.id, Permission.PUBLISH)
    grant(authz, reverter.id, Permission.REVERT, Permission.REQUEST_PUBLISH)
    return PublicationService(authz, versions, versions), authz, versions, requester, approver, reverter, resource()


def request_candidate(
    service: PublicationService,
    versions: FakePublicationVersions,
    requester: Principal,
    project: ResourceRef,
    *,
    target_version: int,
    diff: object,
    base_version: int | None = None,
    version_checksum: str | None = None,
):
    versions.put(
        project,
        target_version,
        base_version=base_version,
        diff=diff,
        version_checksum=version_checksum,
    )
    return service.request_publication(requester, project, target_version=target_version)


def run_concurrently(*calls: Callable[[], object]) -> tuple[list[object], list[Exception]]:
    start = Barrier(len(calls) + 1)
    results: list[object] = []
    errors: list[Exception] = []

    def run(call: Callable[[], object]) -> None:
        start.wait(timeout=5)
        try:
            results.append(call())
        except Exception as exc:
            errors.append(exc)

    threads = [Thread(target=run, args=(call,)) for call in calls]
    for thread in threads:
        thread.start()
    start.wait(timeout=5)
    for thread in threads:
        thread.join(timeout=5)
    assert all(not thread.is_alive() for thread in threads)
    return results, errors


def test_diff_hash_is_canonical_sha256() -> None:
    left = {"presentation": {"x": 1, "y": 2}, "semantic": ["a", "b"]}
    right = {"semantic": ["a", "b"], "presentation": {"y": 2, "x": 1}}
    digest = publication_diff_sha256(left)
    assert digest == publication_diff_sha256(right)
    assert len(digest) == 64
    assert digest != publication_diff_sha256({"semantic": ["a"]})
    with pytest.raises(ValueError, match="finite JSON"):
        publication_diff_sha256({"bad": float("nan")})


def test_publish_is_impossible_without_human_approval() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    candidate = request_candidate(
        service,
        versions,
        requester,
        project,
        target_version=2,
        diff={"changes": [{"kind": "metric", "name": "Revenue"}]},
    )

    with pytest.raises(PublicationApprovalError, match="Human approval"):
        service.publish(approver, candidate.id, approval_id=None)
    assert service.published_version(project) is None
    assert service.history(project) == ()


def test_approval_records_authoritative_version_checksum_and_diff_hash() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    diff = {
        "semantic": [{"op": "update_metric", "target": "Revenue"}],
        "presentation": [{"op": "update_visual", "target": "kpi-revenue"}],
    }
    version_checksum = checksum("authoritative-v3")
    candidate = request_candidate(
        service,
        versions,
        requester,
        project,
        target_version=3,
        diff=diff,
        version_checksum=version_checksum,
    )
    approval = service.approve(approver, candidate.id)
    published = service.publish(approver, candidate.id, approval_id=approval.id)

    assert approval.approved_by == approver.id
    assert approval.target_version == 3
    assert approval.target_checksum == version_checksum
    assert approval.diff_sha256 == publication_diff_sha256(diff)
    assert approval.approved_at.tzinfo is not None
    assert published.approval_id == approval.id
    assert published.target_checksum == version_checksum
    assert published.diff_sha256 == approval.diff_sha256
    assert published.target_version == 3
    assert service.published_version(project) == 3
    assert service.history(project) == (published,)


def test_authoritative_diff_change_after_approval_is_rejected() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    reviewed = {"changes": [{"op": "update_metric", "value": 10}]}
    candidate = request_candidate(
        service, versions, requester, project, target_version=2, diff=reviewed
    )
    approval = service.approve(approver, candidate.id)
    versions.put(
        project,
        2,
        base_version=None,
        diff={"changes": [{"op": "update_metric", "value": 11}]},
        version_checksum=candidate.target_checksum,
    )

    with pytest.raises(PublicationConflictError, match="authoritative target version"):
        service.publish(approver, candidate.id, approval_id=approval.id)
    assert service.published_version(project) is None


def test_authoritative_version_checksum_change_after_approval_is_rejected() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    diff = {"changes": ["same-visible-diff"]}
    candidate = request_candidate(
        service, versions, requester, project, target_version=2, diff=diff
    )
    approval = service.approve(approver, candidate.id)
    versions.put(
        project,
        2,
        base_version=None,
        diff=diff,
        version_checksum=checksum("replacement-v2"),
    )

    with pytest.raises(PublicationConflictError, match="authoritative target version"):
        service.publish(approver, candidate.id, approval_id=approval.id)


def test_approval_cannot_be_replayed() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["v1"]}
    )
    approval = service.approve(approver, candidate.id)
    service.publish(approver, candidate.id, approval_id=approval.id)

    replay = service.publish(approver, candidate.id, approval_id=approval.id)
    assert replay == service.history(project)[0]


@pytest.mark.parametrize("rollback", [False, True])
def test_completed_activation_replays_after_review_encoding_upgrade(rollback):
    service, authz, versions, requester, approver, reverter, project = configured_service()
    candidate = request_candidate(service, versions, requester, project, target_version=1,
                                  diff={"legacy": "first"})
    approval = service.approve(approver, candidate.id)
    record = service.publish(approver, candidate.id, approval_id=approval.id)
    action, publisher = service.publish, approver
    if rollback:
        second = request_candidate(service, versions, requester, project, target_version=2,
                                   base_version=1, diff={"legacy": "second"})
        second_approval = service.approve(approver, second.id)
        service.publish(approver, second.id, approval_id=second_approval.id)
        versions.put(project, 1, base_version=2, diff={"legacy": "rollback"},
                     version_checksum=candidate.target_checksum)
        grant(authz, approver.id, Permission.REVERT)
        candidate = service.request_rollback(reverter, project, target_version=1)
        approval = service.approve(approver, candidate.id)
        record = service.rollback(reverter, candidate.id, approval_id=approval.id)
        action, publisher = service.rollback, reverter
    key = (project.tenant_id, project.organization_id, project.project_id,
           candidate.target_version, candidate.expected_published_version)
    versions.snapshots[key] = versions.snapshots[key].model_copy(update={
        "diff_payload": {"review_version": 2, "upgraded": "data evidence"},
    })
    before = service.history(project)
    assert action(publisher, candidate.id, approval_id=approval.id) == record
    assert service.history(project) == before
    grant(authz, requester.id, Permission.PUBLISH if not rollback else Permission.REVERT)
    with pytest.raises(PublicationConflictError):
        action(requester, candidate.id, approval_id=approval.id)
    with pytest.raises(PublicationApprovalError):
        action(publisher, candidate.id, approval_id=None)
    authz.revoke_permission(
        principal_id=publisher.id, tenant_id=TENANT,
        permission=Permission.REVERT if rollback else Permission.PUBLISH,
        scope=ResourceScope.PROJECT, resource_id=PROJECT,
    )
    with pytest.raises(AccessDeniedError):
        action(publisher, candidate.id, approval_id=approval.id)


def test_unconsumed_candidate_cannot_activate_after_review_encoding_upgrade() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    candidate = request_candidate(service, versions, requester, project, target_version=1,
                                  diff={"legacy": "first"})
    approval = service.approve(approver, candidate.id)
    versions.put(project, 1, base_version=None,
                 diff={"review_version": 2, "upgraded": "data evidence"},
                 version_checksum=candidate.target_checksum)
    with pytest.raises(PublicationConflictError, match="authoritative"):
        service.publish(approver, candidate.id, approval_id=approval.id)
    assert service.history(project) == ()
    assert service.published_version(project) is None


def test_concurrent_publish_consumes_same_approval_once() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["v1"]}
    )
    approval = service.approve(approver, candidate.id)
    versions.resolve_barrier = Barrier(2)

    results, errors = run_concurrently(
        lambda: service.publish(approver, candidate.id, approval_id=approval.id),
        lambda: service.publish(approver, candidate.id, approval_id=approval.id),
    )

    assert len(results) == 2
    assert errors == []
    assert results[0] == results[1]
    assert service.published_version(project) == 1
    assert len(service.history(project)) == 1


def test_concurrent_same_base_candidates_activate_at_most_once() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    first = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["first"]}
    )
    second = request_candidate(
        service, versions, requester, project, target_version=2, diff={"changes": ["second"]}
    )
    first_approval = service.approve(approver, first.id)
    second_approval = service.approve(approver, second.id)
    versions.resolve_barrier = Barrier(2)

    results, errors = run_concurrently(
        lambda: service.publish(approver, first.id, approval_id=first_approval.id),
        lambda: service.publish(approver, second.id, approval_id=second_approval.id),
    )

    assert len(results) == 1
    assert len(errors) == 1
    assert isinstance(errors[0], PublicationConflictError)
    assert "published version changed" in str(errors[0])
    history = service.history(project)
    assert len(history) == 1
    assert service.published_version(project) == history[0].target_version


def test_approval_for_another_candidate_is_rejected_without_consumption() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    first = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["first"]}
    )
    second = request_candidate(
        service, versions, requester, project, target_version=2, diff={"changes": ["second"]}
    )
    first_approval = service.approve(approver, first.id)

    with pytest.raises(PublicationApprovalError, match="different publication candidate"):
        service.publish(approver, second.id, approval_id=first_approval.id)

    published = service.publish(approver, first.id, approval_id=first_approval.id)
    assert published.candidate_id == first.id
    assert service.history(project) == (published,)


def test_stale_candidate_cannot_publish_after_live_version_changes() -> None:
    service, _, versions, requester, approver, _, project = configured_service()
    stale = request_candidate(
        service,
        versions,
        requester,
        project,
        target_version=2,
        diff={"changes": ["candidate-a"]},
    )
    winner = request_candidate(
        service,
        versions,
        requester,
        project,
        target_version=3,
        diff={"changes": ["candidate-b"]},
    )
    stale_approval = service.approve(approver, stale.id)
    winner_approval = service.approve(approver, winner.id)
    service.publish(approver, winner.id, approval_id=winner_approval.id)

    with pytest.raises(PublicationConflictError, match="published version changed"):
        service.approve(approver, stale.id)
    with pytest.raises(PublicationConflictError, match="published version changed"):
        service.publish(approver, stale.id, approval_id=stale_approval.id)
    assert service.published_version(project) == 3


def test_rollback_requires_fresh_approval_and_preserves_history() -> None:
    service, authz, versions, requester, approver, reverter, project = configured_service()
    v1 = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["initial"]}
    )
    v1_approval = service.approve(approver, v1.id)
    service.publish(approver, v1.id, approval_id=v1_approval.id)

    v2 = request_candidate(
        service,
        versions,
        requester,
        project,
        target_version=2,
        diff={"changes": ["second"]},
        base_version=1,
    )
    v2_approval = service.approve(approver, v2.id)
    service.publish(approver, v2.id, approval_id=v2_approval.id)

    rollback_diff = {"changes": [{"restore": 1, "from": 2}]}
    versions.put(project, 1, base_version=2, diff=rollback_diff, version_checksum=v1.target_checksum)
    rollback = service.request_rollback(reverter, project, target_version=1)
    assert rollback.kind is PublicationKind.ROLLBACK
    assert rollback.expected_published_version == 2

    with pytest.raises(PublicationApprovalError):
        service.rollback(reverter, rollback.id, approval_id=None)

    with pytest.raises(AccessDeniedError):
        service.approve(approver, rollback.id)
    grant(authz, approver.id, Permission.REVERT)
    rollback_approval = service.approve(approver, rollback.id)
    record = service.rollback(reverter, rollback.id, approval_id=rollback_approval.id)

    assert record.kind is PublicationKind.ROLLBACK
    assert record.previous_version == 2
    assert record.target_version == 1
    assert record.target_checksum == v1.target_checksum
    assert record.published_by == reverter.id
    assert record.approved_by == approver.id
    assert service.published_version(project) == 1
    assert [item.target_version for item in service.history(project)] == [1, 2, 1]


def test_requester_cannot_self_approve() -> None:
    service, authz, versions, requester, _, _, project = configured_service()
    grant(authz, requester.id, Permission.PUBLISH)
    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["x"]}
    )

    with pytest.raises(PublicationApprovalError, match="requester cannot approve"):
        service.approve(requester, candidate.id)


def test_permission_boundaries_remain_separate() -> None:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    versions = FakePublicationVersions()
    requester = principal("requester")
    publisher = principal("publisher")
    project = resource()
    grant(authz, requester.id, Permission.REQUEST_PUBLISH)
    grant(authz, publisher.id, Permission.PUBLISH)
    service = PublicationService(authz, versions, versions)
    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["x"]}
    )

    with pytest.raises(AccessDeniedError):
        service.approve(requester, candidate.id)
    approval = service.approve(publisher, candidate.id)
    with pytest.raises(AccessDeniedError):
        service.publish(requester, candidate.id, approval_id=approval.id)


def test_cross_tenant_principal_cannot_approve_candidate() -> None:
    service, authz, versions, requester, _, _, project = configured_service()
    candidate = request_candidate(
        service, versions, requester, project, target_version=1, diff={"changes": ["x"]}
    )
    outsider = principal("outsider", tenant_id="tenant-b")
    grant(authz, outsider.id, Permission.PUBLISH)

    with pytest.raises(ResourceNotFoundError):
        service.approve(outsider, candidate.id)


def test_resolver_cannot_return_cross_resource_snapshot() -> None:
    service, _, versions, requester, _, _, project = configured_service()
    versions.put(project, 1, base_version=None, diff={"changes": ["x"]})
    key = (TENANT, ORG, PROJECT, 1, None)
    original = versions.snapshots[key]
    versions.snapshots[key] = original.model_copy(update={"tenant_id": "tenant-b"})

    with pytest.raises(PublicationConflictError, match="different resource/version"):
        service.request_publication(requester, project, target_version=1)

SECRET_OBJECT_KEY = "tenants/tenant-a/snapshots/do-not-leak-object-key.parquet"
SECRET_PROVENANCE = "postgresql://svc:do-not-leak-password@db.internal/sales"
SAME_IR = {"semantic": {"name": "model"}, "presentation": {"title": "R"}, "interaction": {}}
IR_CHECKSUM = checksum("same-three-ir")


def physical(name: str, physical_type: str = "int64", **extra: object) -> DatasetPhysicalField:
    return DatasetPhysicalField(name=name, physical_type=physical_type, nullable=False, **extra)


def snapshot_manifest(
    datasource: str,
    *,
    content: str,
    rows: int,
    schema: tuple[DatasetPhysicalField, ...] | None = None,
    tenant_id: str = TENANT,
) -> DatasetManifest:
    return DatasetManifest(
        tenant_id=tenant_id,
        datasource=datasource,
        schema=schema or (physical("amount", "decimal", precision=12, scale=2),),
        logical_content_sha256=checksum(content),
        files=(DatasetFileReference(reference=SECRET_OBJECT_KEY, sha256=checksum(f"f{content}"),
                                    bytes=128, rows=rows),),
        total_rows=rows,
        provenance_references=(SECRET_PROVENANCE,),
    )


def manifest_sha256(manifest: DatasetManifest) -> str:
    return hashlib.sha256(canonical_json(asdict(manifest))).hexdigest()


def binding_rows(manifests: dict[str, DatasetManifest]) -> list[dict[str, object]]:
    return [
        {
            "datasource": name,
            "manifest_sha256": manifest_sha256(item),
            "dataset_name": f"ds-{name}",
            "manifest": json.loads(canonical_json(asdict(item))),
            "logical_content_sha256": item.logical_content_sha256,
            "total_rows": item.total_rows,
        }
        for name, item in manifests.items()
    ]


def prepared_snapshots(manifests: dict[str, DatasetManifest]) -> dict[str, PreparedSnapshot]:
    return {
        name: PreparedSnapshot(manifest=item, manifest_sha256=manifest_sha256(item),
                               manifest_key=SECRET_OBJECT_KEY, dataset_name=f"ds-{name}")
        for name, item in manifests.items()
    }


def write_path_digest(manifests: dict[str, DatasetManifest]) -> str:
    return PostgresStore._snapshot_binding_digest(prepared_snapshots(manifests))


def managed_evidence(manifests: dict[str, DatasetManifest]) -> dict[str, Any]:
    return _publication_data_evidence(
        TENANT, write_path_digest(manifests), False, binding_rows(manifests)
    )


def unbound_evidence(*, legacy: bool) -> dict[str, Any]:
    return _publication_data_evidence(TENANT, None, legacy, [])


def review_diff(
    target_version: int,
    target_data: dict[str, Any],
    *,
    base_version: int | None = None,
    base_data: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return publication_version_diff_payload(
        None if base_version is None else SAME_IR,
        SAME_IR,
        base_version=base_version,
        target_version=target_version,
        base_data=base_data,
        target_data=target_data,
    )

ORDERS_V1 = snapshot_manifest("orders", content="orders-v1", rows=2)
ORDERS_V2 = snapshot_manifest("orders", content="orders-v2", rows=1)
REGIONS = snapshot_manifest("regions", content="regions", rows=4)


def reviewable_service():
    service, authz, versions, requester, approver, _, project = configured_service()
    grant(authz, requester.id, Permission.READ)
    grant(authz, approver.id, Permission.READ)
    return service, authz, versions, requester, approver, project


def publish_v1(service, versions, requester, approver, project) -> None:
    v1 = request_candidate(
        service, versions, requester, project, target_version=1,
        diff=review_diff(1, managed_evidence({"orders": ORDERS_V1, "regions": REGIONS})),
        version_checksum=IR_CHECKSUM,
    )
    service.publish(approver, v1.id, approval_id=service.approve(approver, v1.id).id)


def test_verifier_matches_write_path_digest_and_distinguishes_empty_from_unbound() -> None:
    evidence = managed_evidence({"regions": REGIONS, "orders": ORDERS_V1})
    assert evidence["status"] == PublicationDataStatus.MANAGED
    assert evidence["immutable"] is True
    assert [s["datasource"] for s in evidence["sources"]] == ["orders", "regions"]

    assert write_path_digest({}) == hashlib.sha256(b"[]").hexdigest()
    empty = _publication_data_evidence(TENANT, write_path_digest({}), False, [])
    assert (empty["status"], empty["immutable"], empty["sources"]) == ("managed", True, [])

    legacy, absent = unbound_evidence(legacy=True), unbound_evidence(legacy=False)
    assert (legacy["status"], legacy["immutable"]) == ("legacy_unbound", False)
    assert (absent["status"], absent["immutable"]) == ("absent", False)
    assert legacy["dataset_binding_sha256"] is None and legacy["sources"] == []


@pytest.mark.parametrize("tamper", [
    "binding_digest", "manifest_tenant", "manifest_digest", "catalog_rows",
    "missing_manifest", "rows_without_digest",
])
def test_verifier_fails_closed_on_inconsistent_binding_or_manifest(tamper: str) -> None:
    manifests = {"orders": ORDERS_V1}
    digest: str | None = write_path_digest(manifests)
    rows = binding_rows(manifests)
    if tamper == "binding_digest":
        digest = write_path_digest({"orders": ORDERS_V2})
    elif tamper == "manifest_tenant":
        foreign = snapshot_manifest("orders", content="orders-v1", rows=2, tenant_id="tenant-b")
        rows[0]["manifest"] = json.loads(canonical_json(asdict(foreign)))
    elif tamper == "manifest_digest":
        rows[0]["manifest"] = json.loads(canonical_json(asdict(ORDERS_V2)))
    elif tamper == "catalog_rows":
        rows[0]["total_rows"] = 999
    elif tamper == "missing_manifest":
        rows[0]["manifest"] = None
    else:
        digest = None
    with pytest.raises(PublicationConflictError):
        _publication_data_evidence(TENANT, digest, False, rows)


def test_evidence_is_metadata_allowlist_without_rows_keys_or_secrets() -> None:
    evidence = managed_evidence({"orders": ORDERS_V1})
    encoded = json.dumps(evidence)
    for forbidden in (SECRET_OBJECT_KEY, SECRET_PROVENANCE, "do-not-leak", "files",
                      "provenance", "manifest_key", TENANT):
        assert forbidden not in encoded
    assert set(evidence) == {"evidence_version", "status", "immutable",
                             "dataset_binding_sha256", "sources"}
    assert set(evidence["sources"][0]) == {"datasource", "dataset_name", "manifest_sha256",
                                           "logical_content_sha256", "total_rows", "schema_sha256"}


@pytest.mark.parametrize(("left", "right"), [
    (physical("amount", "decimal", precision=12, scale=2),
     physical("amount", "decimal", precision=12, scale=3)),
    (physical("amount", "decimal", precision=12, scale=2),
     physical("amount", "decimal", precision=18, scale=2)),
    (physical("at", "timestamp", time_unit="us"), physical("at", "timestamp", time_unit="ns")),
    (physical("at", "timestamp", time_unit="us"),
     physical("at", "timestamp", time_unit="us", timezone="UTC")),
    (physical("n"), DatasetPhysicalField(name="n", physical_type="int64", nullable=True)),
])
def test_schema_hash_covers_complete_physical_schema(left, right) -> None:
    hashes = {
        managed_evidence({"orders": snapshot_manifest("orders", content="x", rows=1,
                                                      schema=(field,))})["sources"][0]["schema_sha256"]
        for field in (left, right)
    }
    assert len(hashes) == 2


def test_same_ir_changed_data_yields_new_diff_hash_and_explicit_changes() -> None:
    service, _, versions, requester, approver, project = reviewable_service()
    publish_v1(service, versions, requester, approver, project)
    base = managed_evidence({"orders": ORDERS_V1, "regions": REGIONS})
    unchanged = review_diff(2, base, base_version=1, base_data=base)
    refreshed = review_diff(2, managed_evidence({"orders": ORDERS_V2, "regions": REGIONS}),
                            base_version=1, base_data=base)
    candidate = request_candidate(service, versions, requester, project, target_version=2,
                                  base_version=1, diff=refreshed, version_checksum=IR_CHECKSUM)

    assert candidate.target_checksum == IR_CHECKSUM
    assert candidate.diff_sha256 == publication_diff_sha256(refreshed)
    assert candidate.diff_sha256 != publication_diff_sha256(unchanged)
    review = service.review_candidate(requester, candidate.id)
    assert review.diff["data_changes"] == {
        "comparison": "verified",
        "sources": [
            {"datasource": "orders", "change": "modified",
             "changed_fields": ["manifest_sha256", "logical_content_sha256", "total_rows"]},
            {"datasource": "regions", "change": "unchanged", "changed_fields": []},
        ],
    }
    assert [s["change"] for s in unchanged["data_changes"]["sources"]] == ["unchanged"] * 2


def test_data_change_after_approval_cannot_be_activated() -> None:
    service, _, versions, requester, approver, project = reviewable_service()
    publish_v1(service, versions, requester, approver, project)
    base = managed_evidence({"orders": ORDERS_V1, "regions": REGIONS})
    candidate = request_candidate(
        service, versions, requester, project, target_version=2, base_version=1,
        diff=review_diff(2, managed_evidence({"orders": ORDERS_V2}), base_version=1, base_data=base),
        version_checksum=IR_CHECKSUM,
    )
    approval = service.approve(approver, candidate.id)
    swapped = snapshot_manifest("orders", content="orders-v3", rows=1)
    versions.put(project, 2, base_version=1, version_checksum=IR_CHECKSUM,
                 diff=review_diff(2, managed_evidence({"orders": swapped}),
                                  base_version=1, base_data=base))

    with pytest.raises(PublicationConflictError, match="recreate"):
        service.publish(approver, candidate.id, approval_id=approval.id)
    with pytest.raises(PublicationConflictError, match="recreate"):
        service.review_candidate(requester, candidate.id)
    assert service.published_version(project) == 1


def test_candidate_with_pre_evidence_diff_hash_fails_closed() -> None:
    service, _, versions, requester, approver, project = reviewable_service()
    versions.put(project, 1, base_version=None, version_checksum=IR_CHECKSUM,
                 diff=review_diff(1, managed_evidence({"orders": ORDERS_V1})))
    legacy = versions.save_publication_candidate(PublicationCandidate(
        tenant_id=TENANT, organization_id=ORG, project_id=PROJECT, target_version=1,
        target_checksum=IR_CHECKSUM, requested_by=requester.id,
        diff_sha256=publication_diff_sha256({"base": None, "target": SAME_IR}),
    ))

    with pytest.raises(PublicationConflictError):
        service.approve(approver, legacy.id)
    with pytest.raises(PublicationConflictError):
        service.review_candidate(requester, legacy.id)
    assert versions.approvals == {}


def test_unbound_data_is_never_reported_as_a_verified_comparison() -> None:
    managed = managed_evidence({"orders": ORDERS_V1})
    legacy_base = review_diff(2, managed, base_version=1, base_data=unbound_evidence(legacy=True))
    absent_target = review_diff(1, unbound_evidence(legacy=False))
    assert legacy_base["data_changes"] == {"comparison": "unverifiable", "sources": []}
    assert absent_target["data_changes"] == {"comparison": "unverifiable", "sources": []}
    assert review_diff(1, managed)["data_changes"] == {
        "comparison": "initial",
        "sources": [{"datasource": "orders", "change": "added", "changed_fields": []}],
    }
    emptied = review_diff(2, managed_evidence({}), base_version=1, base_data=managed)
    assert emptied["data_changes"]["sources"] == [
        {"datasource": "orders", "change": "removed", "changed_fields": []}]
    assert publication_diff_sha256(emptied) != publication_diff_sha256(
        review_diff(2, unbound_evidence(legacy=False), base_version=1, base_data=managed))


def test_review_identity_is_order_independent_and_side_sensitive() -> None:
    forward = managed_evidence({"orders": ORDERS_V1, "regions": REGIONS})
    reordered = _publication_data_evidence(
        TENANT, write_path_digest({"orders": ORDERS_V1, "regions": REGIONS}), False,
        list(reversed(binding_rows({"orders": ORDERS_V1, "regions": REGIONS}))),
    )
    assert forward == reordered
    other = managed_evidence({"orders": ORDERS_V2, "regions": REGIONS})
    diff = review_diff(2, other, base_version=1, base_data=forward)
    assert (diff["review_version"], diff["base"]["version"], diff["target"]["version"]) == (2, 1, 2)
    assert publication_diff_sha256(diff) == publication_diff_sha256(
        review_diff(2, other, base_version=1, base_data=reordered))
    assert publication_diff_sha256(diff) != publication_diff_sha256(
        review_diff(2, forward, base_version=1, base_data=other))
    assert publication_diff_sha256(diff) != publication_diff_sha256(
        review_diff(3, other, base_version=1, base_data=forward))


def test_review_is_read_only_and_requires_read_plus_publication_permission() -> None:
    service, authz, versions, requester, approver, project = reviewable_service()
    diff = review_diff(1, managed_evidence({"orders": ORDERS_V1}))
    candidate = request_candidate(service, versions, requester, project, target_version=1,
                                  diff=diff, version_checksum=IR_CHECKSUM)

    for reader in (requester, approver):
        review = service.review_candidate(reader, candidate.id)
        assert review.candidate == candidate
        assert review.diff == diff
        assert review.diff_sha256 == candidate.diff_sha256 == publication_diff_sha256(diff)
        assert review.published_version is None
    assert versions.approvals == {} and service.history(project) == ()

    read_only, no_read, other_project = (principal("read-only"), principal("no-read"),
                                         principal("other-project"))
    grant(authz, read_only.id, Permission.READ)
    grant(authz, no_read.id, Permission.REQUEST_PUBLISH)
    for permission in (Permission.READ, Permission.PUBLISH):
        authz.grant_permission(PermissionAssignment(
            principal_id=other_project.id, tenant_id=TENANT, permission=permission,
            scope=ResourceScope.PROJECT, resource_id="project-b"))
    for denied in (read_only, no_read, other_project):
        with pytest.raises(AccessDeniedError):
            service.review_candidate(denied, candidate.id)
    with pytest.raises(ResourceNotFoundError):
        service.review_candidate(principal("outsider", tenant_id="tenant-b"), candidate.id)

    approval = service.approve(approver, candidate.id)
    with pytest.raises(AccessDeniedError):
        service.publish(requester, candidate.id, approval_id=approval.id)
    assert service.published_version(project) is None


class ReviewApiStore(FakePublicationVersions, InMemoryAuthorizationRepository):
    def __init__(self) -> None:
        FakePublicationVersions.__init__(self)
        InMemoryAuthorizationRepository.__init__(self)

    def consume_api_request(self, tenant_id: str) -> None:
        return None


def test_review_endpoint_returns_canonical_diff_without_side_effects() -> None:
    from starlette.testclient import TestClient

    from apps.dataviz_service.server import create_app
    from apps.dataviz_service.tests.test_tenant_adversarial import StaticVerifier

    store = ReviewApiStore()
    authz = AuthorizationService(store)
    requester, approver, reader = principal("requester"), principal("approver"), principal("reader")
    outsider = principal("outsider", tenant_id="tenant-b")
    grant(authz, requester.id, Permission.READ, Permission.REQUEST_PUBLISH)
    grant(authz, approver.id, Permission.READ, Permission.PUBLISH)
    grant(authz, reader.id, Permission.READ)
    service = PublicationService(authz, store, store)
    diff = review_diff(1, managed_evidence({"orders": ORDERS_V1}))
    candidate = request_candidate(service, store, requester, resource(), target_version=1,
                                  diff=diff, version_checksum=IR_CHECKSUM)
    client = TestClient(create_app(
        store=store, verifier=StaticVerifier(requester, approver, reader, outsider),
        allowed_origins=["http://localhost"], allowed_hosts=["testserver"],
    ))
    path = f"/api/publication-candidates/{candidate.id}"

    def get(user: Principal, url: str = path):
        return client.get(url, headers={"Authorization": f"Bearer {user.id}"})

    response = get(approver)
    assert response.status_code == 200, response.text
    assert response.headers["cache-control"] == "private, no-store"
    body = response.json()
    assert set(body) == {"candidate", "published_version", "diff_sha256", "diff"}
    assert body["candidate"]["id"] == candidate.id
    assert body["diff_sha256"] == candidate.diff_sha256 == publication_diff_sha256(body["diff"])
    assert body["diff"]["data_changes"]["comparison"] == "initial"
    assert SECRET_OBJECT_KEY not in response.text and SECRET_PROVENANCE not in response.text

    for denied in (reader, outsider):
        denied_response = get(denied)
        assert denied_response.status_code == 403
        assert candidate.id not in denied_response.text
    assert get(approver, "/api/publication-candidates/unknown").status_code == 403
    assert get(approver, f"{path}?approve=1").status_code == 400
    assert client.post(path, headers={"Authorization": f"Bearer {approver.id}"}).status_code == 405
    assert store.approvals == {} and store.published == {}


@pytest.mark.parametrize("rollback", [False, True])
def test_activation_endpoint_dispatches_stored_kind_and_preserves_exact_replay(rollback):
    from starlette.testclient import TestClient

    from apps.dataviz_service.server import create_app
    from apps.dataviz_service.tests.test_tenant_adversarial import StaticVerifier

    store = ReviewApiStore()
    authz = AuthorizationService(store)
    requester, approver, reverter = principal("requester"), principal("approver"), principal("reverter")
    grant(authz, requester.id, Permission.REQUEST_PUBLISH, Permission.REVERT)
    grant(authz, approver.id, Permission.PUBLISH)
    grant(authz, reverter.id, Permission.REVERT)
    service = PublicationService(authz, store, store)
    project = resource()
    candidate = request_candidate(service, store, requester, project, target_version=1, diff={"initial": True})
    approval = service.approve(approver, candidate.id)
    if rollback:
        service.activate(approver, candidate.id, approval_id=approval.id)
        second = request_candidate(service, store, requester, project, target_version=2,
                                   base_version=1, diff={"second": True})
        second_approval = service.approve(approver, second.id)
        service.activate(approver, second.id, approval_id=second_approval.id)
        store.put(project, 1, base_version=2, diff={"rollback": True})
        candidate = service.request_rollback(requester, project, target_version=1)
        approval = service.approve(reverter, candidate.id)
    actor = reverter if rollback else approver
    client = TestClient(create_app(store=store, verifier=StaticVerifier(requester, approver, reverter),
                                  allowed_origins=["http://localhost"], allowed_hosts=["testserver"]))
    path = f"/api/publication-candidates/{candidate.id}/activate"
    headers = {"Authorization": f"Bearer {actor.id}"}
    response = client.post(path, headers=headers, json={"approval_id": approval.id})
    assert response.status_code == 200, response.text
    assert response.json()["kind"] == ("rollback" if rollback else "publish")
    assert response.json()["published_by"] == actor.id
    assert response.headers["cache-control"] == "private, no-store"
    store.put(project, 1, base_version=2 if rollback else None, diff={"changed encoding": True},
              version_checksum=candidate.target_checksum)
    assert client.post(path, headers=headers, json={"approval_id": approval.id}).json() == response.json()
    denied = requester if not rollback else approver
    assert client.post(path, headers={"Authorization": f"Bearer {denied.id}"},
                       json={"approval_id": approval.id}).status_code == 403
