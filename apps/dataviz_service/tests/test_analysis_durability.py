
from __future__ import annotations

import hashlib
import threading
from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest

from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError
from apps.dataviz_service.security.authorization import ResourceScope, Role, RoleAssignment
from apps.dataviz_service.storage.artifacts import ArtifactImmutableError, ArtifactService
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query


class FileSystemObjectBackend:

    def __init__(self, root: Path) -> None:
        self._root = root
        self._lock = threading.Lock()

    def _path(self, key: str) -> Path:
        return self._root / key

    def put_if_absent(self, key: str, data: bytes) -> bool:
        path = self._path(key)
        with self._lock:
            path.parent.mkdir(parents=True, exist_ok=True)
            try:
                with path.open("xb") as handle:
                    handle.write(bytes(data))
            except FileExistsError:
                return False
            return True

    def get(self, key: str) -> bytes:
        try:
            return self._path(key).read_bytes()
        except FileNotFoundError:
            raise ResourceNotFoundError("object", key) from None

    def delete(self, key: str) -> None:
        try:
            self._path(key).unlink()
        except FileNotFoundError:
            raise ResourceNotFoundError("object", key) from None

    def exists(self, key: str) -> bool:
        return self._path(key).is_file()

    def list(self, prefix: str) -> list[str]:
        base = self._root / prefix.rstrip("/")
        if not base.is_dir():
            return []
        return sorted(str(item.relative_to(self._root)).replace("\\", "/")
                      for item in base.rglob("*") if item.is_file())


def durable_stack(root: Path, auth, store) -> AnalysisService:
    return AnalysisService(
        authorization=auth, store=store,
        repository=ArtifactAnalysisRepository(ArtifactService(FileSystemObjectBackend(root))),
    )


def durable_repository(root: Path) -> ArtifactAnalysisRepository:
    return ArtifactAnalysisRepository(ArtifactService(FileSystemObjectBackend(root)))


def test_snapshot_survives_full_service_restart_on_disk(tmp_path):
    store, auth, principal, _ = analysis_fixture()
    service = durable_stack(tmp_path, auth, store)
    snapshot = service.run(principal, "project", sum_query())
    assert store.executions == 1

    blob = f"analysis-{hashlib.sha256(principal.id.encode()).hexdigest()}.json"
    assert FileSystemObjectBackend(tmp_path).list("") == [
        f"tenant/tenant/project/{snapshot.snapshot_id}/{blob}",
    ]

    restarted = durable_stack(tmp_path, auth, store)
    assert restarted.get_snapshot(principal, "project", snapshot.snapshot_id) == snapshot
    assert store.executions == 1

    recovered = durable_repository(tmp_path).get(principal, "project", snapshot.snapshot_id)
    assert recovered.snapshot == snapshot
    assert recovered.query["limit"] == 1000
    with pytest.raises(ArtifactImmutableError):
        durable_repository(tmp_path).save(principal, recovered)


def test_expired_evidence_stays_unreadable_after_restart_but_replay_recovers(tmp_path):
    store, auth, principal, _ = analysis_fixture()
    durable_stack(tmp_path, auth, store).run(principal, "project", sum_query())
    repository = durable_repository(tmp_path)
    original = repository.get(principal, "project", _only_snapshot_id(tmp_path))
    past = datetime.now(UTC) - timedelta(hours=2)
    expired = original.model_copy(update={
        "snapshot": original.snapshot.model_copy(update={
            "snapshot_id": "expired", "created_at": past,
            "expires_at": datetime.now(UTC) - timedelta(hours=1),
            "evidence": tuple(item.model_copy(update={"observed_at": past})
                              for item in original.snapshot.evidence),
        }),
    })
    repository.save(principal, expired)

    restarted = durable_stack(tmp_path, auth, store)
    with pytest.raises(AccessDeniedError):
        restarted.get_snapshot(principal, "project", "expired")
    replay = restarted.replay(principal, "project", "expired")
    assert replay.rows == ({"total": 20},)
    assert replay.snapshot_id != original.snapshot.snapshot_id
    assert replay.expires_at > datetime.now(UTC)
    assert store.executions == 2


def test_revocation_after_restart_blocks_evidence_and_recovery_restores_it(tmp_path):
    store, auth, principal, _ = analysis_fixture()
    durable_stack(tmp_path, auth, store).run(principal, "project", sum_query())

    store.roles.clear()
    restarted = durable_stack(tmp_path, auth, store)
    with pytest.raises(AccessDeniedError):
        restarted.get_snapshot(principal, "project", _only_snapshot_id(tmp_path))

    auth.grant(RoleAssignment(principal_id="reader", tenant_id="tenant", role=Role.VIEWER,
                              scope=ResourceScope.PROJECT, resource_id="project"))
    snapshot = restarted.get_snapshot(principal, "project", _only_snapshot_id(tmp_path))
    assert snapshot.rows == ({"total": 20},)
    assert store.executions == 1


def test_tampered_disk_bytes_are_never_trusted_after_restart(tmp_path):
    store, auth, principal, _ = analysis_fixture()
    durable_stack(tmp_path, auth, store).run(principal, "project", sum_query())
    blob = next(tmp_path.rglob("*.json"))
    blob.write_text(blob.read_text(encoding="utf-8").replace('"total":20', '"total":999'),
                    encoding="utf-8")

    restarted = durable_stack(tmp_path, auth, store)
    with pytest.raises(ValueError):
        restarted.get_snapshot(principal, "project", _only_snapshot_id(tmp_path))
    assert store.executions == 1


def _only_snapshot_id(root: Path) -> str:
    return FileSystemObjectBackend(root).list("")[0].split("/")[3]
