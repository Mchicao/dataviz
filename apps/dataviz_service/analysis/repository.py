
from __future__ import annotations

import hashlib
import logging
import re
from collections.abc import Callable
from contextlib import AbstractContextManager, nullcontext
from datetime import datetime
from typing import Any, Protocol

from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.artifacts import ArtifactRef, ArtifactService, _safe_segment
from core.contracts.analysis import StoredAnalysis

logger = logging.getLogger("dataviz_service.storage.lifecycle")


class AnalysisRepository(Protocol):
    def save(self, principal: Principal, record: StoredAnalysis) -> None: ...
    def get(self, principal: Principal, project_id: str, snapshot_id: str) -> StoredAnalysis: ...


class ArtifactAnalysisRepository:

    def __init__(self, artifacts: ArtifactService) -> None:
        self._artifacts = artifacts

    def purge_expired(
        self,
        tenant_id: str,
        as_of: datetime,
        *,
        exclusive: Callable[[], AbstractContextManager[bool]] | None = None,
    ) -> int:
        tenant_id = _safe_segment(tenant_id, "tenant_id")
        backend = self._artifacts._backend
        candidates: dict[str, str] = {}
        for key in backend.list(f"{tenant_id}/{tenant_id}/"):
            observed = self._expired_digest(backend, tenant_id, key, as_of)
            if observed is not None:
                candidates[key] = observed
        if not candidates:
            return 0
        with nullcontext(True) if exclusive is None else exclusive() as acquired:
            if not acquired:
                return 0
            count = 0
            for key, digest in candidates.items():
                if self._current_digest(backend, key) != digest:
                    continue
                backend.delete(key)
                count += 1
                logger.info("analysis_gc_deleted tenant=%s key=%s", tenant_id, key)
            return count

    @staticmethod
    def _current_digest(backend: Any, key: str) -> str | None:
        try:
            return hashlib.sha256(backend.get(key)).hexdigest()
        except Exception:
            return None

    @staticmethod
    def _expired_digest(backend: Any, tenant_id: str, key: str, as_of: datetime) -> str | None:
        parts = key.split("/")
        if len(parts) != 5 or not re.fullmatch(r"analysis-[0-9a-f]{64}\.json", parts[-1]):
            return None
        try:
            payload = backend.get(key)
            record = StoredAnalysis.model_validate_json(payload)
        except Exception as exc:
            logger.warning("analysis_gc_skipped tenant=%s key=%s error=%s",
                           tenant_id, key, type(exc).__name__)
            return None
        snapshot = record.snapshot
        expected_name = f"analysis-{hashlib.sha256(record.principal_id.encode()).hexdigest()}.json"
        if (snapshot.tenant_id != tenant_id or snapshot.project_id != parts[2]
                or snapshot.snapshot_id != parts[3] or parts[-1] != expected_name):
            logger.warning("analysis_gc_identity_mismatch tenant=%s key=%s", tenant_id, key)
            return None
        if snapshot.expires_at > as_of:
            return None
        return hashlib.sha256(payload).hexdigest()

    @staticmethod
    def _ref(principal: Principal, project_id: str, snapshot_id: str) -> ArtifactRef:
        return ArtifactRef(
            resource=ResourceRef(tenant_id=principal.tenant_id, organization_id=principal.tenant_id,
                                 project_id=project_id, version_id=snapshot_id),
            name=f"analysis-{hashlib.sha256(principal.id.encode()).hexdigest()}.json",
        )

    def save(self, principal: Principal, record: StoredAnalysis) -> None:
        record = StoredAnalysis.model_validate_json(record.model_dump_json())
        if record.principal_id != principal.id or record.snapshot.tenant_id != principal.tenant_id:
            raise AccessDeniedError()
        ref = self._ref(principal, record.snapshot.project_id, record.snapshot.snapshot_id)
        self._artifacts.put(principal, ref, record.model_dump_json().encode())

    def get(self, principal: Principal, project_id: str, snapshot_id: str) -> StoredAnalysis:
        ref = self._ref(principal, project_id, snapshot_id)
        record = StoredAnalysis.model_validate_json(self._artifacts.get(principal, ref))
        snapshot = record.snapshot
        if (record.principal_id != principal.id or snapshot.tenant_id != principal.tenant_id
                or snapshot.project_id != project_id or snapshot.snapshot_id != snapshot_id):
            raise AccessDeniedError()
        return record
