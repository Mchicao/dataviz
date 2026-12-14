
from __future__ import annotations

import hashlib
import json
import uuid
from collections.abc import Mapping
from datetime import UTC, datetime
from enum import StrEnum
from typing import Any, Protocol

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    ResourceNotFoundError,
    SanitizedServiceError,
)
from apps.dataviz_service.governance import rust_publication
from apps.dataviz_service.governance.rust_publication import (
    CanonicalPayload,
    mapping_result,
    none_result,
    text_result,
)
from apps.dataviz_service.security.authorization import AuthorizationService, ResourceRef
from apps.dataviz_service.security.identity import Principal
from core.contracts.permissions import ACTION_PERMISSION, AuthoringAction, Permission


class PublicationKind(StrEnum):
    PUBLISH = "publish"
    ROLLBACK = "rollback"


class PublicationApprovalError(SanitizedServiceError):

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=412, error_code="PUBLICATION_APPROVAL_REQUIRED")


class PublicationConflictError(SanitizedServiceError):

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=409, error_code="PUBLICATION_CONFLICT")


def _py_validate_sha256(value: str, *, field_name: str) -> str:
    normalized = value.strip().lower()
    if len(normalized) != 64 or any(ch not in "0123456789abcdef" for ch in normalized):
        raise ValueError(f"{field_name} must be a lowercase SHA-256 hex digest")
    return normalized


def _validate_sha256(value: str, *, field_name: str) -> str:
    return rust_publication.dispatch(
        "validate_sha256",
        lambda: {"value": value, "field_name": field_name},
        lambda: _py_validate_sha256(value, field_name=field_name),
        text_result,
    )


def _py_identifier(value: str) -> str:
    if not value or not value.strip():
        raise ValueError("identifier must not be empty")
    return value.strip()


def _identifier(value: str) -> str:
    return rust_publication.dispatch(
        "validate_identifier",
        lambda: {"value": value},
        lambda: _py_identifier(value),
        text_result,
    )


class PublicationSnapshot(BaseModel):

    model_config = ConfigDict(frozen=True)

    tenant_id: str
    organization_id: str
    project_id: str
    target_version: int = Field(ge=1)
    checksum: str
    diff_payload: Any

    @field_validator("tenant_id", "organization_id", "project_id")
    @classmethod
    def _non_empty(cls, value: str) -> str:
        return _identifier(value)

    @field_validator("checksum")
    @classmethod
    def _valid_checksum(cls, value: str) -> str:
        return _validate_sha256(value, field_name="checksum")


class PublicationVersionResolver(Protocol):

    def resolve_publication_snapshot(
        self,
        resource: ResourceRef,
        target_version: int,
        *,
        base_version: int | None,
    ) -> PublicationSnapshot: ...


class PublicationRepository(Protocol):

    def save_publication_candidate(
        self, candidate: PublicationCandidate
    ) -> PublicationCandidate: ...

    def get_publication_candidate(
        self, tenant_id: str, candidate_id: str
    ) -> PublicationCandidate: ...

    def save_publication_approval(self, approval: ApprovalRecord) -> ApprovalRecord: ...

    def get_publication_approval(self, tenant_id: str, approval_id: str) -> ApprovalRecord: ...

    def activate_publication(
        self,
        tenant_id: str,
        *,
        candidate_id: str,
        approval_id: str,
        published_by: str,
    ) -> PublicationRecord:
        ...

    def get_published_version(self, tenant_id: str, project_id: str) -> int | None: ...

    def get_publication_history(
        self, tenant_id: str, project_id: str
    ) -> tuple[PublicationRecord, ...]: ...


class PublicationCandidate(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    tenant_id: str
    organization_id: str
    project_id: str
    target_version: int = Field(ge=1)
    expected_published_version: int | None = Field(default=None, ge=1)
    kind: PublicationKind = PublicationKind.PUBLISH
    target_checksum: str
    diff_sha256: str
    requested_by: str
    requested_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("id", "tenant_id", "organization_id", "project_id", "requested_by")
    @classmethod
    def _non_empty(cls, value: str) -> str:
        return _identifier(value)

    @field_validator("target_checksum")
    @classmethod
    def _valid_target_checksum(cls, value: str) -> str:
        return _validate_sha256(value, field_name="target_checksum")

    @field_validator("diff_sha256")
    @classmethod
    def _valid_diff_sha256(cls, value: str) -> str:
        return _validate_sha256(value, field_name="diff_sha256")


class ApprovalRecord(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    candidate_id: str
    tenant_id: str
    organization_id: str
    project_id: str
    target_version: int = Field(ge=1)
    kind: PublicationKind
    target_checksum: str
    diff_sha256: str
    approved_by: str
    approved_at: datetime = Field(default_factory=lambda: datetime.now(UTC))


class PublicationCandidateReview(BaseModel):

    model_config = ConfigDict(frozen=True)

    candidate: PublicationCandidate
    published_version: int | None
    diff_sha256: str
    diff: Any


class PublicationRecord(BaseModel):

    model_config = ConfigDict(frozen=True)

    id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    candidate_id: str
    approval_id: str
    tenant_id: str
    organization_id: str
    project_id: str
    previous_version: int | None = Field(default=None, ge=1)
    target_version: int = Field(ge=1)
    kind: PublicationKind
    target_checksum: str
    diff_sha256: str
    approved_by: str
    approved_at: datetime
    published_by: str
    published_at: datetime = Field(default_factory=lambda: datetime.now(UTC))


def _canonical_sha256(payload: Any, *, label: str) -> str:
    return rust_publication.dispatch(
        "canonical_sha256",
        lambda: {"label": label, "payload": CanonicalPayload(payload)},
        lambda: _py_canonical_sha256(payload, label=label),
        text_result,
    )


def _py_canonical_sha256(payload: Any, *, label: str) -> str:
    try:
        encoded = json.dumps(
            payload,
            ensure_ascii=False,
            separators=(",", ":"),
            sort_keys=True,
            allow_nan=False,
        ).encode("utf-8")
    except (TypeError, ValueError) as exc:
        raise ValueError(f"{label} must be finite JSON data") from exc
    return hashlib.sha256(encoded).hexdigest()


def publication_diff_sha256(diff_payload: Any) -> str:
    return _canonical_sha256(diff_payload, label="publication diff")


def publication_version_payload(
    semantic_model: Any, presentation_ir: Any, interaction_ir: Any
) -> dict[str, Any]:
    return {
        "semantic": semantic_model,
        "presentation": presentation_ir,
        "interaction": interaction_ir,
    }


def publication_version_checksum(
    semantic_model: Any, presentation_ir: Any, interaction_ir: Any
) -> str:
    return _canonical_sha256(
        publication_version_payload(semantic_model, presentation_ir, interaction_ir),
        label="publication version",
    )

PUBLICATION_REVIEW_VERSION = 2
PUBLICATION_DATA_EVIDENCE_VERSION = 1


class PublicationDataStatus(StrEnum):

    MANAGED = "managed"
    LEGACY_UNBOUND = "legacy_unbound"
    ABSENT = "absent"

_PHYSICAL_FIELD_KEYS = frozenset(
    {"name", "physical_type", "nullable", "precision", "scale", "time_unit", "timezone"}
)
_SOURCE_COMPARED_FIELDS = (
    "dataset_name",
    "manifest_sha256",
    "logical_content_sha256",
    "total_rows",
    "schema_sha256",
)
_EVIDENCE_SOURCE_KEYS = ("datasource", *_SOURCE_COMPARED_FIELDS)


def publication_schema_sha256(fields: Any) -> str:
    return rust_publication.dispatch(
        "schema_sha256",
        lambda: {"fields": CanonicalPayload(fields)},
        lambda: _py_schema_sha256(fields),
        text_result,
    )


def _py_schema_sha256(fields: Any) -> str:
    if not isinstance(fields, (list, tuple)):
        raise ValueError("physical schema must be an ordered sequence")
    canonical: list[dict[str, Any]] = []
    for field in fields:
        if not isinstance(field, dict) or not _PHYSICAL_FIELD_KEYS <= field.keys():
            raise ValueError("physical schema field is incomplete")
        canonical.append(dict(field))
    return _py_canonical_sha256(canonical, label="physical schema")


def _evidence_source_fields(source: Any) -> Any:
    if isinstance(source, Mapping):
        return {key: source[key] for key in _EVIDENCE_SOURCE_KEYS if key in source}
    return source


def _evidence_request(
    dataset_binding_sha256: str | None, has_legacy_data: bool, sources: Any
) -> dict[str, Any]:
    if dataset_binding_sha256 is None:
        return {
            "dataset_binding_sha256": None,
            "has_legacy_data": bool(has_legacy_data),
            "sources_present": bool(sources),
            "sources": None,
        }
    return {
        "dataset_binding_sha256": dataset_binding_sha256,
        "has_legacy_data": bool(has_legacy_data),
        "sources_present": True,
        "sources": [_evidence_source_fields(source) for source in sources],
    }


def publication_data_evidence(
    *,
    dataset_binding_sha256: str | None,
    has_legacy_data: bool,
    sources: Any,
) -> dict[str, Any]:
    return rust_publication.dispatch(
        "data_evidence",
        lambda: _evidence_request(dataset_binding_sha256, has_legacy_data, sources),
        lambda: _py_data_evidence(
            dataset_binding_sha256=dataset_binding_sha256,
            has_legacy_data=has_legacy_data,
            sources=sources,
        ),
        mapping_result,
    )


def _py_data_evidence(
    *,
    dataset_binding_sha256: str | None,
    has_legacy_data: bool,
    sources: Any,
) -> dict[str, Any]:
    if dataset_binding_sha256 is None:
        if sources:
            raise ValueError("unbound data evidence cannot list managed sources")
        status = PublicationDataStatus.LEGACY_UNBOUND if has_legacy_data else PublicationDataStatus.ABSENT
        return {
            "evidence_version": PUBLICATION_DATA_EVIDENCE_VERSION,
            "status": status.value,
            "immutable": False,
            "dataset_binding_sha256": None,
            "sources": [],
        }
    binding = _py_validate_sha256(dataset_binding_sha256, field_name="dataset_binding_sha256")
    normalized: list[dict[str, Any]] = []
    for source in sources:
        total_rows = source["total_rows"]
        if type(total_rows) is not int or total_rows < 0:
            raise ValueError("total_rows must be a non-negative integer")
        datasource = source["datasource"]
        dataset_name = source["dataset_name"]
        if not isinstance(datasource, str) or not datasource or not isinstance(dataset_name, str) or not dataset_name:
            raise ValueError("datasource and dataset_name must be non-empty strings")
        normalized.append({
            "datasource": datasource,
            "dataset_name": dataset_name,
            "manifest_sha256": _py_validate_sha256(source["manifest_sha256"], field_name="manifest_sha256"),
            "logical_content_sha256": _py_validate_sha256(
                source["logical_content_sha256"], field_name="logical_content_sha256"
            ),
            "total_rows": total_rows,
            "schema_sha256": _py_validate_sha256(source["schema_sha256"], field_name="schema_sha256"),
        })
    normalized.sort(key=lambda item: item["datasource"])
    names = [item["datasource"] for item in normalized]
    if len(names) != len(set(names)):
        raise ValueError("duplicate datasource in data evidence")
    return {
        "evidence_version": PUBLICATION_DATA_EVIDENCE_VERSION,
        "status": PublicationDataStatus.MANAGED.value,
        "immutable": True,
        "dataset_binding_sha256": binding,
        "sources": normalized,
    }


def _publication_data_changes(
    base_data: dict[str, Any] | None, target_data: dict[str, Any]
) -> dict[str, Any]:
    managed = PublicationDataStatus.MANAGED.value
    if target_data["status"] != managed or (base_data is not None and base_data["status"] != managed):
        return {"comparison": "unverifiable", "sources": []}
    base_sources = {} if base_data is None else {s["datasource"]: s for s in base_data["sources"]}
    target_sources = {s["datasource"]: s for s in target_data["sources"]}
    changes: list[dict[str, Any]] = []
    for name in sorted(base_sources.keys() | target_sources.keys()):
        before, after = base_sources.get(name), target_sources.get(name)
        if before is None:
            changes.append({"datasource": name, "change": "added", "changed_fields": []})
        elif after is None:
            changes.append({"datasource": name, "change": "removed", "changed_fields": []})
        else:
            changed = [field for field in _SOURCE_COMPARED_FIELDS if before[field] != after[field]]
            changes.append({
                "datasource": name,
                "change": "modified" if changed else "unchanged",
                "changed_fields": changed,
            })
    return {"comparison": "initial" if base_data is None else "verified", "sources": changes}


def publication_version_diff_payload(
    base_payload: dict[str, Any] | None,
    target_payload: dict[str, Any],
    *,
    base_version: int | None,
    target_version: int,
    base_data: dict[str, Any] | None,
    target_data: dict[str, Any],
) -> dict[str, Any]:
    plan = rust_publication.dispatch(
        "version_diff",
        lambda: {
            "base_ir_present": base_payload is not None,
            "base_version_present": base_version is not None,
            "base_data": base_data,
            "target_data": target_data,
        },
        lambda: _py_version_diff_plan(
            base_payload, base_version=base_version, base_data=base_data, target_data=target_data
        ),
        mapping_result,
    )
    base = None if base_version is None else {
        "version": base_version,
        "ir": base_payload,
        "data": base_data,
    }
    return {
        "review_version": plan["review_version"],
        "base": base,
        "target": {"version": target_version, "ir": target_payload, "data": target_data},
        "data_changes": plan["data_changes"],
    }


def _py_version_diff_plan(
    base_payload: dict[str, Any] | None,
    *,
    base_version: int | None,
    base_data: dict[str, Any] | None,
    target_data: dict[str, Any],
) -> dict[str, Any]:
    if (base_payload is None) != (base_version is None) or (base_version is None) != (base_data is None):
        raise ValueError("base IR, version and data evidence must be all present or all absent")
    return {
        "review_version": PUBLICATION_REVIEW_VERSION,
        "data_changes": _publication_data_changes(base_data, target_data),
    }


_SNAPSHOT_CHANGED = (
    "The authoritative target version or reviewed diff changed after the candidate "
    "was created; recreate the publication candidate."
)
_PUBLISHED_VERSION_CHANGED = (
    "Publication candidate is stale because the published version changed after review."
)


def _py_require_project(project_id: str | None) -> str:
    if project_id is None:
        raise ValueError("publication resource must identify a project")
    return project_id


def _require_project(resource: ResourceRef) -> str:
    project_id = resource.project_id
    return rust_publication.dispatch(
        "require_project",
        lambda: {"project_id": project_id},
        lambda: _py_require_project(project_id),
        text_result,
    )


def _py_snapshot_decision(
    resource: ResourceRef,
    target_version: int,
    snapshot: PublicationSnapshot,
    details: dict[str, Any],
) -> dict[str, Any]:
    if (
        snapshot.tenant_id != resource.tenant_id
        or snapshot.organization_id != resource.organization_id
        or snapshot.project_id != resource.project_id
        or snapshot.target_version != target_version
    ):
        raise PublicationConflictError(
            "Publication version resolver returned a snapshot for a different resource/version."
        )
    diff_sha256 = _py_canonical_sha256(snapshot.diff_payload, label="publication diff")
    expected = details.get("expected")
    if expected is not None:
        if (
            expected["snapshot_checksum"] != expected["target_checksum"]
            or diff_sha256 != expected["diff_sha256"]
        ):
            raise PublicationConflictError(_SNAPSHOT_CHANGED)
        return {"diff_sha256": diff_sha256}
    draft = details["candidate"]
    return {
        "diff_sha256": diff_sha256,
        "candidate": {
            "tenant_id": resource.tenant_id,
            "organization_id": resource.organization_id,
            "project_id": resource.project_id,
            "target_version": target_version,
            "expected_published_version": draft["expected_published_version"],
            "kind": draft["kind"],
            "target_checksum": draft["snapshot_checksum"],
            "diff_sha256": diff_sha256,
            "requested_by": draft["requested_by"],
        },
    }


def _snapshot_decision(
    resource: ResourceRef,
    target_version: int,
    snapshot: PublicationSnapshot,
    *,
    purpose: str,
    details: dict[str, Any],
) -> dict[str, Any]:
    return rust_publication.dispatch(
        "resolve_snapshot",
        lambda: {
            "purpose": purpose,
            "resource": {
                "tenant_id": resource.tenant_id,
                "organization_id": resource.organization_id,
                "project_id": resource.project_id,
            },
            "target_version": target_version,
            "snapshot": {
                "tenant_id": snapshot.tenant_id,
                "organization_id": snapshot.organization_id,
                "project_id": snapshot.project_id,
                "target_version": snapshot.target_version,
            },
            "diff_payload": CanonicalPayload(snapshot.diff_payload),
            **details,
        },
        lambda: _py_snapshot_decision(resource, target_version, snapshot, details),
        mapping_result,
    )


def _py_activation_plan(operation: str, kind: PublicationKind) -> dict[str, Any]:
    if operation == "publish" and kind is not PublicationKind.PUBLISH:
        raise PublicationConflictError("Rollback candidates must use rollback().")
    if operation == "rollback" and kind is not PublicationKind.ROLLBACK:
        raise PublicationConflictError("Publication candidates must use publish().")
    if operation == "review":
        actions = [AuthoringAction.REQUEST_PUBLISH.value, AuthoringAction.PUBLISH.value]
        if kind is PublicationKind.ROLLBACK:
            actions.append(AuthoringAction.REVERT.value)
        return {"actions": actions}
    if operation not in {"approve", "publish", "rollback", "activate"}:
        raise ValueError("Unsupported publication operation.")
    action = AuthoringAction.REVERT if kind is PublicationKind.ROLLBACK else AuthoringAction.PUBLISH
    return {"action": action.value}


def _activation_plan(operation: str, kind: PublicationKind) -> dict[str, Any]:
    return rust_publication.dispatch(
        "activation_plan",
        lambda: {"operation": operation, "kind": kind.value},
        lambda: _py_activation_plan(operation, kind),
        mapping_result,
    )


def _py_approval_request(approver_id: str, candidate: PublicationCandidate) -> dict[str, Any]:
    if approver_id == candidate.requested_by:
        raise PublicationApprovalError(
            "The publication requester cannot approve the same candidate."
        )
    return {
        "candidate_id": candidate.id,
        "tenant_id": candidate.tenant_id,
        "organization_id": candidate.organization_id,
        "project_id": candidate.project_id,
        "target_version": candidate.target_version,
        "kind": candidate.kind.value,
        "target_checksum": candidate.target_checksum,
        "diff_sha256": candidate.diff_sha256,
        "approved_by": approver_id,
    }


def _approval_request(approver_id: str, candidate: PublicationCandidate) -> dict[str, Any]:
    return rust_publication.dispatch(
        "approval_request",
        lambda: {
            "approver_id": approver_id,
            "candidate": {
                "id": candidate.id,
                "tenant_id": candidate.tenant_id,
                "organization_id": candidate.organization_id,
                "project_id": candidate.project_id,
                "target_version": candidate.target_version,
                "kind": candidate.kind.value,
                "target_checksum": candidate.target_checksum,
                "diff_sha256": candidate.diff_sha256,
                "requested_by": candidate.requested_by,
            },
        },
        lambda: _py_approval_request(approver_id, candidate),
        mapping_result,
    )


def _py_approval_validation(
    candidate: PublicationCandidate, approval: ApprovalRecord | None
) -> None:
    if approval is None:
        raise PublicationApprovalError("Human approval is required before publication.")
    if approval.candidate_id != candidate.id:
        raise PublicationApprovalError("Approval belongs to a different publication candidate.")
    if approval.target_checksum != candidate.target_checksum:
        raise PublicationApprovalError("Approval version checksum does not match the candidate.")
    if approval.diff_sha256 != candidate.diff_sha256:
        raise PublicationApprovalError("Approval diff hash does not match the candidate.")


def _checked_approval(
    candidate: PublicationCandidate, approval: ApprovalRecord | None
) -> ApprovalRecord:
    rust_publication.dispatch(
        "approval_validation",
        lambda: {
            "candidate": {
                "id": candidate.id,
                "target_checksum": candidate.target_checksum,
                "diff_sha256": candidate.diff_sha256,
            },
            "approval": None if approval is None else {
                "candidate_id": approval.candidate_id,
                "target_checksum": approval.target_checksum,
                "diff_sha256": approval.diff_sha256,
            },
        },
        lambda: _py_approval_validation(candidate, approval),
        none_result,
    )
    if approval is None:
        raise rust_publication.RustGovernancePublicationError(
            "Governance publication approval gate returned without a decision."
        )
    return approval


def _py_replay_fence(
    stage: str,
    actor_id: str,
    candidate: PublicationCandidate,
    record: ApprovalRecord | PublicationRecord,
    *,
    approval_id: str | None = None,
) -> None:
    if record.candidate_id != candidate.id:
        raise PublicationApprovalError("Approval belongs to a different publication candidate.")
    if (
        record.target_checksum != candidate.target_checksum
        or record.diff_sha256 != candidate.diff_sha256
        or record.target_version != candidate.target_version
        or record.kind is not candidate.kind
    ):
        raise PublicationApprovalError(
            "Approval immutable identity does not match the publication candidate."
        )
    if record.approved_by == candidate.requested_by:
        raise PublicationApprovalError(
            "The publication requester cannot approve the same candidate."
        )
    if stage == "approve":
        if record.approved_by != actor_id:
            raise PublicationConflictError(
                "Publication candidate was already approved by a different actor."
            )
        return
    if stage == "activate":
        assert isinstance(record, PublicationRecord)
        if approval_id is not None and record.approval_id != approval_id:
            raise PublicationConflictError(
                "Publication approval was already consumed by a different activation."
            )
        if record.published_by != actor_id:
            raise PublicationConflictError(
                "Publication approval was already consumed by a different activation."
            )
        return
    raise ValueError("Unsupported publication replay stage.")


def _verify_approval_replay(
    candidate: PublicationCandidate, approval: ApprovalRecord, *, actor_id: str
) -> None:
    rust_publication.dispatch(
        "replay_fence",
        lambda: {
            "stage": "approve",
            "actor_id": actor_id,
            "candidate": {
                "id": candidate.id,
                "target_version": candidate.target_version,
                "kind": candidate.kind.value,
                "target_checksum": candidate.target_checksum,
                "diff_sha256": candidate.diff_sha256,
                "requested_by": candidate.requested_by,
                "approval_id": None,
            },
            "record": {
                "candidate_id": approval.candidate_id,
                "target_version": approval.target_version,
                "kind": approval.kind.value,
                "target_checksum": approval.target_checksum,
                "diff_sha256": approval.diff_sha256,
                "approved_by": approval.approved_by,
                "approval_id": None,
                "published_by": None,
            },
        },
        lambda: _py_replay_fence("approve", actor_id, candidate, approval),
        none_result,
    )


def _verify_activation_replay(
    candidate: PublicationCandidate,
    approval: ApprovalRecord,
    record: PublicationRecord,
    *,
    actor_id: str,
) -> None:
    rust_publication.dispatch(
        "replay_fence",
        lambda: {
            "stage": "activate",
            "actor_id": actor_id,
            "candidate": {
                "id": candidate.id,
                "target_version": candidate.target_version,
                "kind": candidate.kind.value,
                "target_checksum": candidate.target_checksum,
                "diff_sha256": candidate.diff_sha256,
                "requested_by": candidate.requested_by,
                "approval_id": approval.id,
            },
            "record": {
                "candidate_id": record.candidate_id,
                "target_version": record.target_version,
                "kind": record.kind.value,
                "target_checksum": record.target_checksum,
                "diff_sha256": record.diff_sha256,
                "approved_by": record.approved_by,
                "approval_id": record.approval_id,
                "published_by": record.published_by,
            },
        },
        lambda: _py_replay_fence(
            "activate", actor_id, candidate, record, approval_id=approval.id
        ),
        none_result,
    )


def _py_rollback_eligibility(
    current: int | None, target_version: int, published_targets: list[int] | None
) -> None:
    if current is None:
        raise PublicationConflictError("Cannot roll back a project with no published version.")
    if target_version == current:
        raise PublicationConflictError("Rollback target is already the published version.")
    if published_targets is not None and target_version not in set(published_targets):
        raise PublicationConflictError("Rollback target was never published by this authority.")


def _rollback_eligibility(
    current: int | None, target_version: int, published_targets: list[int] | None
) -> None:
    rust_publication.dispatch(
        "rollback_eligibility",
        lambda: {
            "current_version": current,
            "target_version": target_version,
            "published_targets": published_targets,
        },
        lambda: _py_rollback_eligibility(current, target_version, published_targets),
        none_result,
    )


class PublicationService:

    def __init__(
        self,
        authorization: AuthorizationService,
        versions: PublicationVersionResolver,
        repository: PublicationRepository,
    ) -> None:
        self._authorization = authorization
        self._versions = versions
        self._repository = repository

    def request_publication(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        target_version: int,
    ) -> PublicationCandidate:
        self._authorization.authorize_action(principal, AuthoringAction.REQUEST_PUBLISH, resource)
        return self._create_candidate(
            principal,
            resource,
            target_version=target_version,
            kind=PublicationKind.PUBLISH,
        )

    def request_rollback(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        target_version: int,
    ) -> PublicationCandidate:
        self._authorization.authorize_action(principal, AuthoringAction.REVERT, resource)
        project_id = _require_project(resource)
        current = self._repository.get_published_version(resource.tenant_id, project_id)
        _rollback_eligibility(current, target_version, None)
        published_targets = [
            record.target_version
            for record in self._repository.get_publication_history(resource.tenant_id, project_id)
        ]
        _rollback_eligibility(current, target_version, published_targets)
        return self._create_candidate(
            principal,
            resource,
            target_version=target_version,
            kind=PublicationKind.ROLLBACK,
        )

    def approve(self, principal: Principal, candidate_id: str) -> ApprovalRecord:
        candidate = self._get_candidate(principal.tenant_id, candidate_id)
        resource = self._candidate_resource(candidate)
        action = AuthoringAction(_activation_plan("approve", candidate.kind)["action"])
        self._authorization.authorize_action(principal, action, resource)
        draft = _approval_request(principal.id, candidate)
        current = self._repository.get_published_version(candidate.tenant_id, candidate.project_id)
        if current != candidate.expected_published_version:
            raise PublicationConflictError(_PUBLISHED_VERSION_CHANGED)
        self._assert_candidate_snapshot_current(candidate)
        self._authorization.authorize_action(principal, action, resource)
        approval = ApprovalRecord.model_validate(draft)
        saved = self._repository.save_publication_approval(approval)
        _verify_approval_replay(candidate, saved, actor_id=principal.id)
        self._authorization.authorize_action(principal, action, resource)
        return saved

    def publish(
        self,
        principal: Principal,
        candidate_id: str,
        *,
        approval_id: str | None,
    ) -> PublicationRecord:
        candidate = self._get_candidate(principal.tenant_id, candidate_id)
        return self._activate(principal, candidate, approval_id, operation="publish")

    def rollback(
        self,
        principal: Principal,
        candidate_id: str,
        *,
        approval_id: str | None,
    ) -> PublicationRecord:
        candidate = self._get_candidate(principal.tenant_id, candidate_id)
        return self._activate(principal, candidate, approval_id, operation="rollback")

    def activate(
        self, principal: Principal, candidate_id: str, *, approval_id: str | None
    ) -> PublicationRecord:
        return self._activate(
            principal,
            self._get_candidate(principal.tenant_id, candidate_id),
            approval_id,
            operation="activate",
        )

    def _activate(
        self,
        principal: Principal,
        candidate: PublicationCandidate,
        approval_id: str | None,
        *,
        operation: str,
    ) -> PublicationRecord:
        action = AuthoringAction(_activation_plan(operation, candidate.kind)["action"])
        resource = self._candidate_resource(candidate)
        self._authorization.authorize_action(principal, action, resource)
        approval = self._validated_approval(candidate, approval_id)
        self._authorization.authorize_action(principal, action, resource)
        record = self._repository.activate_publication(
            candidate.tenant_id,
            candidate_id=candidate.id,
            approval_id=approval.id,
            published_by=principal.id,
        )
        _verify_activation_replay(candidate, approval, record, actor_id=principal.id)
        self._authorization.authorize_action(principal, action, resource)
        return record

    def review_candidate(
        self, principal: Principal, candidate_id: str
    ) -> PublicationCandidateReview:
        candidate = self._get_candidate(principal.tenant_id, candidate_id)
        resource = self._candidate_resource(candidate)
        self._authorization.authorize(principal, Permission.READ, resource)
        actions = [
            AuthoringAction(action)
            for action in _activation_plan("review", candidate.kind)["actions"]
        ]
        if not any(
            self._authorization.is_authorized(principal, ACTION_PERMISSION[action], resource)
            for action in actions
        ):
            raise AccessDeniedError()
        snapshot = self._assert_candidate_snapshot_current(candidate)
        return PublicationCandidateReview(
            candidate=candidate,
            published_version=self._repository.get_published_version(
                candidate.tenant_id, candidate.project_id
            ),
            diff_sha256=candidate.diff_sha256,
            diff=snapshot.diff_payload,
        )

    def published_version(self, resource: ResourceRef) -> int | None:
        project_id = _require_project(resource)
        return self._repository.get_published_version(resource.tenant_id, project_id)

    def history(self, resource: ResourceRef) -> tuple[PublicationRecord, ...]:
        project_id = _require_project(resource)
        return self._repository.get_publication_history(resource.tenant_id, project_id)

    def _create_candidate(
        self,
        principal: Principal,
        resource: ResourceRef,
        *,
        target_version: int,
        kind: PublicationKind,
    ) -> PublicationCandidate:
        project_id = _require_project(resource)
        expected = self._repository.get_published_version(resource.tenant_id, project_id)
        if kind is PublicationKind.PUBLISH and target_version != expected and any(
            record.target_version == target_version
            for record in self._repository.get_publication_history(resource.tenant_id, project_id)
        ):
            raise PublicationConflictError(
                "Previously published versions can only be restored through rollback."
            )
        snapshot = self._resolve_snapshot(resource, target_version, base_version=expected)
        decision = _snapshot_decision(
            resource,
            target_version,
            snapshot,
            purpose="create",
            details={
                "candidate": {
                    "expected_published_version": expected,
                    "kind": kind.value,
                    "snapshot_checksum": snapshot.checksum,
                    "requested_by": principal.id,
                }
            },
        )
        candidate = PublicationCandidate.model_validate(decision["candidate"])
        return self._repository.save_publication_candidate(candidate)

    def _assert_candidate_snapshot_current(
        self, candidate: PublicationCandidate
    ) -> PublicationSnapshot:
        resource = self._candidate_resource(candidate)
        snapshot = self._resolve_snapshot(
            resource,
            candidate.target_version,
            base_version=candidate.expected_published_version,
        )
        _snapshot_decision(
            resource,
            candidate.target_version,
            snapshot,
            purpose="verify",
            details={
                "expected": {
                    "snapshot_checksum": snapshot.checksum,
                    "target_checksum": candidate.target_checksum,
                    "diff_sha256": candidate.diff_sha256,
                }
            },
        )
        return snapshot

    def _validated_approval(
        self,
        candidate: PublicationCandidate,
        approval_id: str | None,
    ) -> ApprovalRecord:
        approval: ApprovalRecord | None = None
        if approval_id is not None:
            try:
                approval = self._repository.get_publication_approval(
                    candidate.tenant_id, approval_id
                )
            except ResourceNotFoundError as exc:
                raise PublicationApprovalError("Publication approval does not exist.") from exc
        return _checked_approval(candidate, approval)

    def _resolve_snapshot(
        self,
        resource: ResourceRef,
        target_version: int,
        *,
        base_version: int | None,
    ) -> PublicationSnapshot:
        snapshot = self._versions.resolve_publication_snapshot(
            resource,
            target_version,
            base_version=base_version,
        )
        if not isinstance(snapshot, PublicationSnapshot):
            raise TypeError("publication version resolver must return PublicationSnapshot")
        return snapshot

    def _get_candidate(self, tenant_id: str, candidate_id: str) -> PublicationCandidate:
        return self._repository.get_publication_candidate(tenant_id, candidate_id)

    @staticmethod
    def _candidate_resource(candidate: PublicationCandidate) -> ResourceRef:
        return ResourceRef(
            tenant_id=candidate.tenant_id,
            organization_id=candidate.organization_id,
            project_id=candidate.project_id,
        )

__all__ = [
    "ApprovalRecord",
    "PublicationApprovalError",
    "PUBLICATION_DATA_EVIDENCE_VERSION",
    "PUBLICATION_REVIEW_VERSION",
    "PublicationCandidate",
    "PublicationCandidateReview",
    "PublicationConflictError",
    "PublicationDataStatus",
    "PublicationKind",
    "PublicationRecord",
    "PublicationRepository",
    "PublicationService",
    "PublicationSnapshot",
    "PublicationVersionResolver",
    "publication_data_evidence",
    "publication_diff_sha256",
    "publication_schema_sha256",
    "publication_version_checksum",
    "publication_version_diff_payload",
    "publication_version_payload",
]
