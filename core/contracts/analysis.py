
from __future__ import annotations

import hashlib
import json
from datetime import datetime
from typing import Annotated, Any, Literal

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StrictBool,
    StrictFloat,
    StrictInt,
    StrictStr,
    field_validator,
    model_validator,
)

from core import rust_core_contracts_engine as engine
from core.contracts.query_ast import QuerySpec

Reference = Annotated[str, Field(min_length=1, max_length=256)]
Sha256 = Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]
Scalar = StrictStr | StrictInt | StrictFloat | StrictBool | None


def analysis_checksum(value: Any) -> str:
    def canonical() -> str:
        return json.dumps(
            value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False,
        )

    def python() -> str:
        return hashlib.sha256(canonical().encode()).hexdigest()

    def native() -> str:
        try:
            result = engine.execute("analysis_checksum", {"value": value})
        except engine.RequestEncodingError:
            text = canonical()
            text.encode()
            result = engine.execute("analysis_checksum", {"canonical": text})
        return engine.result_as(result, str)

    return engine.dispatch("analysis_checksum", python, native)


class AnalysisEvidence(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False)

    evidence_id: Reference
    source_ref: Reference
    observed_at: datetime
    content_hash: Sha256
    query_ref: Reference | None = None

    @field_validator("observed_at")
    @classmethod
    def aware_observation(cls, value: datetime) -> datetime:
        if value.tzinfo is None or value.utcoffset() is None:
            raise ValueError("observed_at requiere zona horaria")
        return value


class AnalysisSnapshot(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid", allow_inf_nan=False)

    schema_version: Literal["1.0.0"] = "1.0.0"
    snapshot_id: Reference
    tenant_id: Reference
    project_id: Reference
    query_hash: Sha256
    version_ref: Reference
    created_at: datetime
    expires_at: datetime
    source_refs: tuple[Reference, ...] = Field(min_length=1)
    policy_ref: Reference
    columns: tuple[Reference, ...] = ()
    rows: tuple[dict[str, Scalar], ...] = Field(default=(), max_length=10000)
    evidence: tuple[AnalysisEvidence, ...] = Field(min_length=1)
    freshness: Literal["fresh", "stale", "unknown"] = "unknown"
    source_checked_at: datetime | None = None
    source_valid_until: datetime | None = None
    lineage_refs: tuple[Reference, ...] = ()
    policy_decisions: tuple[Reference, ...] = ()

    @field_validator("created_at", "expires_at")
    @classmethod
    def aware_time(cls, value: datetime) -> datetime:
        if value.tzinfo is None or value.utcoffset() is None:
            raise ValueError("timestamps requieren zona horaria")
        return value

    @model_validator(mode="after")
    def coherent_snapshot(self) -> AnalysisSnapshot:
        if (self.source_checked_at is None) != (self.source_valid_until is None):
            raise ValueError("La frescura requiere comprobación y vigencia juntas")
        if self.source_checked_at is not None:
            if (self.source_checked_at.tzinfo is None or self.source_valid_until.tzinfo is None
                    or self.source_checked_at > self.created_at
                    or self.source_valid_until <= self.source_checked_at):
                raise ValueError("Atestación de frescura inválida")
        if self.expires_at <= self.created_at:
            raise ValueError("expires_at debe ser posterior a created_at")
        if len(set(self.columns)) != len(self.columns):
            raise ValueError("columns contiene duplicados")
        if any(set(row) != set(self.columns) for row in self.rows):
            raise ValueError("cada fila debe conservar las columnas del snapshot")
        if any(item.source_ref not in self.source_refs for item in self.evidence):
            raise ValueError("evidence debe referenciar una fuente declarada")
        if any(item.observed_at > self.created_at for item in self.evidence):
            raise ValueError("evidence no puede observar datos futuros")
        return self


class StoredAnalysis(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid")

    schema_version: Literal["1.0.0"] = "1.0.0"
    principal_id: Reference
    query: dict[str, Any]
    snapshot: AnalysisSnapshot
    replay_of: Reference | None = None

    @model_validator(mode="after")
    def verified_result(self) -> StoredAnalysis:
        query = QuerySpec.from_dict(self.query)
        if analysis_checksum(query.to_dict()) != self.snapshot.query_hash:
            raise ValueError("La consulta persistida no coincide con su huella")
        content_hash = analysis_checksum({"columns": self.snapshot.columns, "rows": self.snapshot.rows})
        if any(item.content_hash != content_hash or item.query_ref != self.snapshot.query_hash
               for item in self.snapshot.evidence):
            raise ValueError("El resultado persistido no coincide con su evidencia")
        return self
