
from __future__ import annotations

import hashlib
from datetime import UTC, datetime
from typing import Literal

from pydantic import BaseModel, ConfigDict, field_validator, model_validator

from apps.dataviz_service.contracts import ResourceNotFoundError
from apps.dataviz_service.rust_ops_engine import dispatch, microseconds_between, result_as
from apps.dataviz_service.security.authorization import ResourceRef
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.artifacts import (
    ArtifactImmutableError,
    ArtifactRef,
    ArtifactService,
)


class SourceObservation(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")
    version_id: str
    datasource: str
    checked_at: datetime
    valid_until: datetime
    source_updated_at: datetime | None = None

    @field_validator("checked_at", "valid_until", "source_updated_at")
    @classmethod
    def aware(cls, value: datetime | None) -> datetime | None:
        if value is not None and (value.tzinfo is None or value.utcoffset() is None):
            raise ValueError("La observación requiere zona horaria.")
        return value

    @model_validator(mode="after")
    def coherent(self) -> SourceObservation:
        def validate() -> None:
            if self.valid_until <= self.checked_at:
                raise ValueError("La vigencia debe seguir a la comprobación del origen.")
            if self.source_updated_at is not None and self.source_updated_at > self.checked_at:
                raise ValueError("El origen no puede declarar una actualización futura.")

        def decode(value: object) -> None:
            if value is not None:
                raise ValueError("Invalid source observation response.")

        dispatch(
            "freshness_coherence",
            lambda: {
                "valid_after_checked": microseconds_between(self.valid_until, self.checked_at),
                "updated_after_checked": microseconds_between(self.source_updated_at, self.checked_at)
                if self.source_updated_at is not None else None,
            },
            validate,
            decode,
        )
        return self


def evaluate_freshness(
    observation: SourceObservation | None, now: datetime,
) -> Literal["unknown", "fresh", "stale"]:
    def evaluate() -> Literal["unknown", "fresh", "stale"]:
        if observation is None:
            return "unknown"
        return "fresh" if now < observation.valid_until else "stale"

    def decode(value: object) -> Literal["unknown", "fresh", "stale"]:
        if value == "unknown":
            return "unknown"
        if value == "fresh":
            return "fresh"
        if value == "stale":
            return "stale"
        raise ValueError("Invalid freshness status.")

    return dispatch(
        "freshness_status",
        lambda: {"remaining": microseconds_between(observation.valid_until, now)
                 if observation is not None else None},
        evaluate,
        decode,
    )


class ArtifactSourceObservations:

    def __init__(self, artifacts: ArtifactService) -> None:
        self._artifacts = artifacts

    @staticmethod
    def _ref(principal: Principal, project_id: str, version_id: str, datasource: str) -> ArtifactRef:
        return ArtifactRef(resource=ResourceRef(tenant_id=principal.tenant_id,
            organization_id=principal.tenant_id, project_id=project_id, version_id=version_id),
            name=f"source-observation-{hashlib.sha256(datasource.encode()).hexdigest()}.json")

    def record(self, principal: Principal, project_id: str, observation: SourceObservation) -> None:
        base = self._ref(principal, project_id, observation.version_id, observation.datasource)
        ref = ArtifactRef(resource=base.resource, name=f"{base.name}-{self._order(observation)}")
        try:
            self._artifacts.put(principal, ref, observation.model_dump_json().encode())
        except ArtifactImmutableError:
            if SourceObservation.model_validate_json(self._artifacts.get(principal, ref)) != observation:
                raise

    @staticmethod
    def _order(observation: SourceObservation) -> str:
        moment = observation.checked_at.astimezone(UTC)
        return (f"{moment.year:04d}{moment.month:02d}{moment.day:02d}"
                f"{moment.hour:02d}{moment.minute:02d}{moment.second:02d}{moment.microsecond:06d}")

    def read(self, principal: Principal, project_id: str, version_id: str,
             datasource: str) -> SourceObservation | None:
        base = self._ref(principal, project_id, version_id, datasource)
        latest = self._artifacts.latest(principal, ArtifactRef(resource=base.resource, name=f"{base.name}-"))
        try:
            raw = self._artifacts.get(principal, latest or base)
        except ResourceNotFoundError:
            if latest is not None:
                raise
            return None
        observation = SourceObservation.model_validate_json(raw)
        if (observation.version_id != version_id or observation.datasource != datasource
                or latest is not None and latest.name != f"{base.name}-{self._order(observation)}"):
            raise ValueError("Atestación ajena a la versión o al datasource.")
        if latest is not None:
            try:
                legacy = SourceObservation.model_validate_json(self._artifacts.get(principal, base))
            except ResourceNotFoundError:
                return observation
            if legacy.version_id != version_id or legacy.datasource != datasource:
                raise ValueError("Atestación ajena a la versión o al datasource.")
            if not dispatch(
                "observation_renewal",
                lambda: {"latest_after_legacy": microseconds_between(
                    observation.checked_at, legacy.checked_at
                )},
                lambda: observation.checked_at > legacy.checked_at,
                lambda value: result_as(value, bool),
            ):
                return legacy
        return observation
