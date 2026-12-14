from __future__ import annotations

import hashlib
import json
import os
import random
import struct
import subprocess
from collections.abc import Callable
from datetime import datetime
from pathlib import Path
from typing import Any

import pytest
from pydantic import ValidationError

from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError, Scope
from apps.dataviz_service.governance import publication
from apps.dataviz_service.governance import rust_publication as bridge
from apps.dataviz_service.governance.publication import (
    ApprovalRecord,
    PublicationApprovalError,
    PublicationCandidate,
    PublicationConflictError,
    PublicationRecord,
    PublicationService,
    PublicationSnapshot,
    publication_data_evidence,
    publication_diff_sha256,
    publication_schema_sha256,
    publication_version_checksum,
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
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[1]
BINARY = (
    workspace_binary("dataviz-service-governance-publication")
)
BRIDGE_LOGGER = "apps.dataviz_service.governance.rust_publication"
MODES = ("python", "shadow", "rust")
TENANT = "tenant-secret-7731"
ORG = "org-a"
PROJECT = "project-a"
SECRET = "postgresql://svc:do-not-leak-password@db.internal/sales"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file(), "Build the locked offline release governance publication worker first"
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def reference_sha256(payload: Any) -> str:
    encoded = json.dumps(
        payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True, allow_nan=False
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def outcome(call: Callable[[], Any]) -> tuple[str, Any]:
    try:
        return ("ok", call())
    except (ValueError, KeyError, PublicationConflictError, PublicationApprovalError) as exc:
        return (type(exc).__name__, str(exc))


def per_mode(
    monkeypatch: pytest.MonkeyPatch,
    call: Callable[[], Any],
    modes: tuple[str, ...] = ("python", "rust"),
) -> dict[str, Any]:
    results: dict[str, Any] = {}
    for mode in modes:
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        results[mode] = outcome(call)
    return results


def assert_parity(monkeypatch: pytest.MonkeyPatch, call: Callable[[], Any]) -> Any:
    results = per_mode(monkeypatch, call)
    assert results["rust"] == results["python"]
    return results["python"]


def digest(seed: str) -> str:
    return hashlib.sha256(seed.encode("utf-8")).hexdigest()


def test_canonical_hash_parity_on_random_floats_and_python_edge_encodings(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rng = random.Random(59)
    floats: list[float] = []
    while len(floats) < 200:
        value = struct.unpack("<d", rng.getrandbits(64).to_bytes(8, "little"))[0]
        if value == value and value not in (float("inf"), float("-inf")):
            floats.append(value)
    edges = [1e16, 1e15, 9999999999999998.0, 1e-4, 1e-5, 5e-324, 1.7976931348623157e308,
             -0.0, 0.0, 0.1, -2.5, 123456789.125]
    payload = {
        "floats": floats + edges,
        "ints": [0, -1, 2**64, -(2**200), 10**4000],
        "text": ["".join(chr(c) for c in range(32)), "\x7f  ", "\U0001f600", "\"\\/"],
        "￿": "bmp-last",
        "\U00010000": "astral-first",
        "nested": {"b": [True, False, None], "a": {"z": 1, "y": [1.0, 2]}},
        "tuple": (1, "two"),
    }
    expected = reference_sha256(payload)
    for mode in MODES:
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        assert publication_diff_sha256(payload) == expected
        assert publication_version_checksum(payload, [1.5], {"k": None}) == reference_sha256(
            {"semantic": payload, "presentation": [1.5], "interaction": {"k": None}}
        )
    for bad in ({"nan": float("nan")}, {"inf": [float("inf")]}, {"set": {1}}, {"lone": "\ud800"},
                {"huge": 10**5000}):
        assert assert_parity(monkeypatch, lambda bad=bad: publication_diff_sha256(bad)) == (
            "ValueError",
            "publication diff must be finite JSON data",
        )


def test_identifier_and_checksum_validation_parity_including_unicode_whitespace(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    upper = digest("x").upper()
    for value in (f" 　{upper}\x1c", digest("z")[:63], "g" * 64, ""):
        assert_parity(
            monkeypatch, lambda value=value: publication._validate_sha256(value, field_name="checksum")
        )
    assert assert_parity(
        monkeypatch, lambda: publication._validate_sha256(upper, field_name="checksum")
    ) == ("ok", upper.lower())
    for value in ("　\t", "\x1c\x1d\x1e\x1f", " tenant \x85", ""):
        assert_parity(monkeypatch, lambda value=value: publication._identifier(value))
    assert assert_parity(monkeypatch, lambda: publication._identifier("\x1f id 　")) == (
        "ok",
        "id",
    )

    def snapshot_error() -> Any:
        try:
            PublicationSnapshot(tenant_id=" ", organization_id=ORG, project_id=PROJECT,
                                target_version=1, checksum="bad", diff_payload={})
        except ValidationError as exc:
            return [(err["loc"], err["msg"]) for err in exc.errors()]
        return None

    errors = per_mode(monkeypatch, snapshot_error)
    assert errors["python"] == errors["rust"]
    assert errors["python"][1] == [
        (("tenant_id",), "Value error, identifier must not be empty"),
        (("checksum",), "Value error, checksum must be a lowercase SHA-256 hex digest"),
    ]


def source(name: str, rows: Any = 3, **override: Any) -> dict[str, Any]:
    item: dict[str, Any] = {
        "datasource": name,
        "dataset_name": f"ds-{name}",
        "manifest_sha256": digest(f"m-{name}").upper(),
        "logical_content_sha256": digest(f"l-{name}"),
        "total_rows": rows,
        "schema_sha256": digest(f"s-{name}"),
        "manifest": {"object_key": SECRET},
    }
    item.update(override)
    return item


def test_data_evidence_schema_and_review_diff_parity(monkeypatch: pytest.MonkeyPatch) -> None:
    binding = digest("binding")
    managed = assert_parity(monkeypatch, lambda: publication_data_evidence(
        dataset_binding_sha256=binding, has_legacy_data=False,
        sources=[source("zeta"), source("alpha", rows=0)]))
    assert managed[0] == "ok"
    assert [item["datasource"] for item in managed[1]["sources"]] == ["alpha", "zeta"]
    assert "manifest" not in managed[1]["sources"][0]
    assert managed[1]["sources"][1]["manifest_sha256"] == digest("m-zeta")

    cases: list[tuple[Any, tuple[str, str]]] = [
        ([source("a"), source("a", rows=9)], ("ValueError", "duplicate datasource in data evidence")),
        ([source("a", rows=True)], ("ValueError", "total_rows must be a non-negative integer")),
        ([source("a", rows=-1)], ("ValueError", "total_rows must be a non-negative integer")),
        ([source("a", rows=2.0)], ("ValueError", "total_rows must be a non-negative integer")),
        ([source("")], ("ValueError", "datasource and dataset_name must be non-empty strings")),
        ([source("a", schema_sha256="nope")],
         ("ValueError", "schema_sha256 must be a lowercase SHA-256 hex digest")),
        ([{"total_rows": 1, "datasource": "a"}], ("KeyError", "'dataset_name'")),
    ]
    for sources, expected in cases:
        assert assert_parity(monkeypatch, lambda s=sources: publication_data_evidence(
            dataset_binding_sha256=binding, has_legacy_data=False, sources=s)) == expected
    assert assert_parity(monkeypatch, lambda: publication_data_evidence(
        dataset_binding_sha256=None, has_legacy_data=True, sources=[source("a")])) == (
        "ValueError", "unbound data evidence cannot list managed sources")
    legacy = assert_parity(monkeypatch, lambda: publication_data_evidence(
        dataset_binding_sha256=None, has_legacy_data=True, sources=()))
    assert legacy[1]["status"] == "legacy_unbound"

    field = {"name": "amount", "physical_type": "decimal", "nullable": False, "precision": 12,
             "scale": 2, "time_unit": None, "timezone": None}
    assert assert_parity(monkeypatch, lambda: publication_schema_sha256((field,))) == (
        "ok", reference_sha256([field]))
    assert assert_parity(monkeypatch, lambda: publication_schema_sha256(
        [{"name": "x"}])) == ("ValueError", "physical schema field is incomplete")
    assert assert_parity(monkeypatch, lambda: publication_schema_sha256(
        {"name": "x"})) == ("ValueError", "physical schema must be an ordered sequence")

    base = managed[1]
    target = json.loads(json.dumps(base))
    target["sources"][0]["total_rows"] = 0.0
    target["sources"][1]["schema_sha256"] = digest("changed")
    target["sources"].append(dict(target["sources"][0], datasource="new"))
    diff = assert_parity(monkeypatch, lambda: publication_version_diff_payload(
        {"ir": 1}, {"ir": 2}, base_version=1, target_version=2, base_data=base, target_data=target))
    assert diff[1]["data_changes"] == {"comparison": "verified", "sources": [
        {"datasource": "alpha", "change": "unchanged", "changed_fields": []},
        {"datasource": "new", "change": "added", "changed_fields": []},
        {"datasource": "zeta", "change": "modified", "changed_fields": ["schema_sha256"]},
    ]}
    assert assert_parity(monkeypatch, lambda: publication_version_diff_payload(
        None, {"ir": 2}, base_version=1, target_version=2, base_data=base, target_data=target)) == (
        "ValueError", "base IR, version and data evidence must be all present or all absent")


class Store:
    def __init__(self) -> None:
        self.snapshots: dict[tuple[int, int | None], PublicationSnapshot] = {}
        self.candidates: dict[str, PublicationCandidate] = {}
        self.approvals: dict[str, ApprovalRecord] = {}
        self.history: list[PublicationRecord] = []
        self.published: int | None = None

    def put(self, target: int, base: int | None, diff: Any, checksum: str | None = None) -> None:
        self.snapshots[(target, base)] = PublicationSnapshot(
            tenant_id=TENANT, organization_id=ORG, project_id=PROJECT, target_version=target,
            checksum=checksum or digest(f"v{target}"), diff_payload=diff)

    def resolve_publication_snapshot(
        self, resource: ResourceRef, target_version: int, *, base_version: int | None
    ) -> PublicationSnapshot:
        return self.snapshots[(target_version, base_version)]

    def save_publication_candidate(self, candidate: PublicationCandidate) -> PublicationCandidate:
        self.candidates[candidate.id] = candidate
        return candidate

    def get_publication_candidate(self, tenant_id: str, candidate_id: str) -> PublicationCandidate:
        return self.candidates[candidate_id]

    def save_publication_approval(self, approval: ApprovalRecord) -> ApprovalRecord:
        self.approvals[approval.id] = approval
        return approval

    def get_publication_approval(self, tenant_id: str, approval_id: str) -> ApprovalRecord:
        if approval_id not in self.approvals:
            raise ResourceNotFoundError("publication_approval", approval_id)
        return self.approvals[approval_id]

    def activate_publication(
        self, tenant_id: str, *, candidate_id: str, approval_id: str, published_by: str
    ) -> PublicationRecord:
        candidate = self.candidates[candidate_id]
        approval = self.approvals[approval_id]
        record = PublicationRecord(
            candidate_id=candidate.id, approval_id=approval.id, tenant_id=candidate.tenant_id,
            organization_id=candidate.organization_id, project_id=candidate.project_id,
            previous_version=self.published, target_version=candidate.target_version,
            kind=candidate.kind, target_checksum=candidate.target_checksum,
            diff_sha256=candidate.diff_sha256, approved_by=approval.approved_by,
            approved_at=approval.approved_at, published_by=published_by)
        self.published = candidate.target_version
        self.history.append(record)
        return record

    def get_published_version(self, tenant_id: str, project_id: str) -> int | None:
        return self.published

    def get_publication_history(
        self, tenant_id: str, project_id: str
    ) -> tuple[PublicationRecord, ...]:
        return tuple(self.history)


def principal(user_id: str) -> Principal:
    return Principal(id=user_id, tenant_id=TENANT, issuer="https:\x2f\x2fissuer.example",
                     audiences=frozenset({"dataviz-api"}), scopes=frozenset({Scope.READ, Scope.WRITE}),
                     expires_at=datetime(2030, 1, 1))


def lifecycle_transcript() -> list[tuple[str, Any]]:
    authz = AuthorizationService(InMemoryAuthorizationRepository())
    store = Store()
    service = PublicationService(authz, store, store)
    requester, approver, reverter, reader = (principal(n) for n in ("req", "app", "rev", "reader"))
    for user, permissions in ((requester, (Permission.REQUEST_PUBLISH, Permission.PUBLISH)),
                              (approver, (Permission.PUBLISH, Permission.REVERT)),
                              (reverter, (Permission.REVERT, Permission.REQUEST_PUBLISH)),
                              (reader, (Permission.READ,))):
        for permission in permissions:
            authz.grant_permission(PermissionAssignment(
                principal_id=user.id, tenant_id=TENANT, permission=permission,
                scope=ResourceScope.PROJECT, resource_id=PROJECT))
    project = ResourceRef(tenant_id=TENANT, organization_id=ORG, project_id=PROJECT)
    transcript: list[tuple[str, Any]] = []

    def step(call: Callable[[], Any]) -> Any:
        try:
            value = call()
        except (ValueError, PublicationConflictError, PublicationApprovalError,
                AccessDeniedError) as exc:
            transcript.append((type(exc).__name__, str(exc)))
            return None
        summary = value
        if isinstance(value, (PublicationCandidate, ApprovalRecord, PublicationRecord)):
            summary = (type(value).__name__, value.kind.value, value.target_version,
                       value.target_checksum, value.diff_sha256)
        transcript.append(("ok", summary))
        return value

    step(lambda: service.request_rollback(reverter, project, target_version=1))
    store.put(1, None, {"changes": [1.5, {"b": 2, "a": SECRET}]})
    first = step(lambda: service.request_publication(requester, project, target_version=1))
    assert isinstance(first, PublicationCandidate)
    step(lambda: service.approve(requester, first.id))
    step(lambda: service.publish(approver, first.id, approval_id=None))
    step(lambda: service.publish(approver, first.id, approval_id="missing"))
    step(lambda: service.review_candidate(reader, first.id))
    approval = step(lambda: service.approve(approver, first.id))
    assert isinstance(approval, ApprovalRecord)
    step(lambda: service.rollback(reverter, first.id, approval_id=approval.id))
    step(lambda: service.publish(approver, first.id, approval_id=approval.id))
    step(lambda: service.request_rollback(reverter, project, target_version=1))
    store.put(2, 1, {"changes": ["second"]})
    second = step(lambda: service.request_publication(requester, project, target_version=2))
    assert isinstance(second, PublicationCandidate)
    step(lambda: service.publish(approver, second.id, approval_id=approval.id))
    store.put(2, 1, {"changes": ["tampered"]})
    step(lambda: service.approve(approver, second.id))
    store.put(2, 1, {"changes": ["second"]})
    second_approval = step(lambda: service.approve(approver, second.id))
    assert isinstance(second_approval, ApprovalRecord)
    step(lambda: service.publish(approver, second.id, approval_id=second_approval.id))
    step(lambda: service.request_rollback(reverter, project, target_version=7))
    store.put(1, 2, {"changes": ["restore"]}, checksum=first.target_checksum)
    rollback = step(lambda: service.request_rollback(reverter, project, target_version=1))
    assert isinstance(rollback, PublicationCandidate)
    rollback_approval = step(lambda: service.approve(approver, rollback.id))
    assert isinstance(rollback_approval, ApprovalRecord)
    step(lambda: service.publish(approver, rollback.id, approval_id=rollback_approval.id))
    step(lambda: service.rollback(reverter, rollback.id, approval_id=rollback_approval.id))
    step(lambda: [r.target_version for r in service.history(project)])
    step(lambda: service.history(ResourceRef(tenant_id=TENANT, organization_id=ORG)))
    store.snapshots[(3, 1)] = store.snapshots[(2, 1)]
    step(lambda: service.request_publication(requester, project, target_version=3))
    return transcript


def test_lifecycle_transitions_and_rejections_match_across_modes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    transcripts = {}
    for mode in ("python", "rust"):
        monkeypatch.setenv(bridge.MODE_ENV, mode)
        transcripts[mode] = lifecycle_transcript()
    assert transcripts["rust"] == transcripts["python"]
    errors = [entry for entry in transcripts["python"] if entry[0] != "ok"]
    assert errors == [
        ("PublicationConflictError", "Cannot roll back a project with no published version."),
        ("PublicationApprovalError", "The publication requester cannot approve the same candidate."),
        ("PublicationApprovalError", "Human approval is required before publication."),
        ("PublicationApprovalError", "Publication approval does not exist."),
        ("AccessDeniedError", "Access denied. Insufficient permissions."),
        ("PublicationConflictError", "Publication candidates must use publish()."),
        ("PublicationConflictError", "Rollback target is already the published version."),
        ("PublicationApprovalError", "Approval belongs to a different publication candidate."),
        ("PublicationConflictError", publication._SNAPSHOT_CHANGED),
        ("PublicationConflictError", "Rollback target was never published by this authority."),
        ("PublicationConflictError", "Rollback candidates must use rollback()."),
        ("ValueError", "publication resource must identify a project"),
        ("PublicationConflictError",
         "Publication version resolver returned a snapshot for a different resource/version."),
    ]
    assert ("ok", [1, 2, 1]) in transcripts["python"]


def run_worker(raw: bytes) -> dict[str, Any]:
    proc = subprocess.run([str(BINARY)], input=raw, capture_output=True, check=True, timeout=60,
                          env={}, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    return json.loads(proc.stdout.decode("utf-8"))


def test_worker_rejects_corrupt_duplicate_non_finite_and_over_budget_json() -> None:
    head = f'{{"protocol":"{bridge.PROTOCOL}","op":"canonical_sha256","label":"x",'
    deep = "[" * 1025 + "]" * 1025
    for raw, reason in (
        (head + '"payload":1,"payload":2}', "json_duplicate_key"),
        (head + '"payload":1} {}', "json_trailing_data"),
        (head + '"payload":NaN}', "json_unexpected_token"),
        (head + '"payload":1e400}', "json_non_finite_number"),
        (head + '"payload":' + deep + "}", "json_depth_budget"),
        (head + '"payload":"\\ud800"}', "json_lone_surrogate"),
        (head + '"payload":1,"extra":2}', "bad_request_keys"),
        (f'{{"protocol":"{bridge.PROTOCOL}","op":"drop_tables"}}', "unsupported_op"),
        ('{"protocol":"other","op":"canonical_sha256"}', "bad_protocol"),
    ):
        assert run_worker(raw.encode("utf-8")) == {
            "protocol": bridge.PROTOCOL, "status": "rejected", "reason": reason}
    oversized = b"[" + b" " * (bridge.MAX_REQUEST_BYTES + 8) + b"]"
    assert run_worker(oversized)["reason"] == "input_budget"
    wide = head + '"payload":[' + "0," * bridge.MAX_REQUEST_NODES + "0]}"
    assert run_worker(wide.encode("utf-8"))["reason"] == "json_node_budget"
    for bad in (
        f'{{"protocol":"{bridge.PROTOCOL}","status":"ok","result":1,"result":2}}',
        f'{{"protocol":"{bridge.PROTOCOL}","status":"ok","result":NaN}}',
        f'{{"protocol":"{bridge.PROTOCOL}","status":"ok","result":1e999}}',
        f'{{"protocol":"{bridge.PROTOCOL}","status":"ok","result":1}}x',
        "[" * (bridge.MAX_RESPONSE_DEPTH + 1) + "]" * (bridge.MAX_RESPONSE_DEPTH + 1),
    ):
        with pytest.raises(bridge.RustGovernancePublicationError):
            bridge.parse_response(bad.encode("utf-8"))


def test_rust_mode_fails_closed_without_python_fallback(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    assert not issubclass(bridge.RustGovernancePublicationError, ValueError)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    def forbidden(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("Python fallback must not run in rust mode")

    for name in ("_py_identifier", "_py_validate_sha256", "_py_canonical_sha256",
                 "_py_activation_plan", "_py_data_evidence"):
        monkeypatch.setattr(publication, name, forbidden)
    assert publication_diff_sha256({"a": 1}) == reference_sha256({"a": 1})

    for bad_env in ("", "relative/worker.exe", str(tmp_path / ".." / "escape.exe"),
                    str(tmp_path / "missing.exe")):
        monkeypatch.setenv(bridge.BINARY_ENV, bad_env)
        with pytest.raises(bridge.RustGovernancePublicationError):
            PublicationCandidate(tenant_id=TENANT, organization_id=ORG, project_id=PROJECT,
                                 target_version=1, target_checksum=digest("a"),
                                 diff_sha256=digest("b"), requested_by="req")
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "worker.exe").write_bytes(BINARY.read_bytes())
    linked = tmp_path / "linked"
    try:
        os.symlink(outside, linked, target_is_directory=True)
    except OSError:
        import _winapi

        _winapi.CreateJunction(str(outside), str(linked))
    monkeypatch.setenv(bridge.BINARY_ENV, str(linked / "worker.exe"))
    with pytest.raises(bridge.RustGovernancePublicationError, match="non-symlink"):
        publication_diff_sha256({"a": 1})

    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))
    with pytest.raises(bridge.RustGovernancePublicationError, match="non-string object key"):
        publication_diff_sha256({1: "int keys are not canonical JSON"})
    monkeypatch.setattr(bridge, "MAX_REQUEST_NODES", 16)
    with pytest.raises(bridge.RustGovernancePublicationError, match="node budget"):
        publication_diff_sha256({"a": [1] * 50})
    monkeypatch.setattr(bridge, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(bridge.RustGovernancePublicationError, match="request budget"):
        publication_diff_sha256({"a": "x" * 128})
    monkeypatch.setenv(bridge.MODE_ENV, "bogus")
    with pytest.raises(bridge.RustGovernancePublicationError):
        publication_diff_sha256({"a": 1})
