
from __future__ import annotations

import re
import uuid
from datetime import datetime
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, Field, ValidationInfo, field_validator

from apps.dataviz_service.contracts import SanitizedServiceError


class SelfHostedError(SanitizedServiceError):
    pass


class ArtifactValidationError(SelfHostedError):
    pass


class VersionIncompatibilityError(SelfHostedError):
    pass


class SchemaMigrationError(SelfHostedError):
    pass


class ConfigValidationError(SelfHostedError):
    pass

SEMVER_RE = re.compile(r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)$")


class CompatibilityPolicy(StrEnum):

    EXACT = "exact"
    PATCH_ONLY = "patch_only"
    MINOR_AND_PATCH = "minor_and_patch"
    ANY = "any"


class VersionCompatibility(BaseModel):

    model_config = ConfigDict(frozen=True)

    min_version: str | None = Field(default=None, description="Minimum current version (inclusive)")
    max_version: str | None = Field(default=None, description="Maximum current version (inclusive)")
    policy: CompatibilityPolicy = Field(
        default=CompatibilityPolicy.MINOR_AND_PATCH,
        description="Allowed SemVer distance between current and artifact versions",
    )

    @field_validator("min_version", "max_version")
    @classmethod
    def _semver_bound(cls, v: str | None) -> str | None:
        if v is None:
            return None
        if not SEMVER_RE.match(v.strip()):
            raise ValueError(f"Bound must be SemVer MAJOR.MINOR.PATCH (got {v!r})")
        return v.strip()

SchemaVersion = int


class SchemaMigration(BaseModel):

    model_config = ConfigDict(frozen=True)

    from_version: SchemaVersion = Field(..., ge=0)
    to_version: SchemaVersion = Field(..., ge=1)
    description: str = Field(..., min_length=1)
    forward_sql: str = Field(default="")
    reverse_sql: str = Field(default="")
    reversible: bool = Field(default=True)

    @field_validator("to_version")
    @classmethod
    def _step_is_one(cls, v: int, info: ValidationInfo) -> int:
        frm = info.data.get("from_version")
        if frm is not None and v != frm + 1:
            raise ValueError(f"to_version must be exactly from_version+1 (got {v} for {frm})")
        return v

    @field_validator("description")
    @classmethod
    def _non_empty_desc(cls, v: str) -> str:
        if not v.strip():
            raise ValueError("description must not be empty")
        return v.strip()

    @field_validator("reversible")
    @classmethod
    def _reversible_implies_reverse_sql(cls, v: bool, info: ValidationInfo) -> bool:
        if v and not (info.data.get("reverse_sql") or "").strip():
            raise ValueError("reversible=True requires non-empty reverse_sql")
        return v


class MigrationStepStatus(StrEnum):

    APPLICABLE = "applicable"
    BLOCKED = "blocked"


class PlannedStep(BaseModel):

    model_config = ConfigDict(frozen=True)

    migration: SchemaMigration
    direction: str = Field(..., description="'forward' or 'reverse'")
    status: MigrationStepStatus


class UpgradePlan(BaseModel):

    model_config = ConfigDict(frozen=True)

    plan_id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    current_version: SchemaVersion
    target_version: SchemaVersion
    direction: str = Field(..., description="'forward' or 'reverse'")
    steps: list[PlannedStep] = Field(default_factory=list)
    reversible: bool = Field(default=True)
    created_at: datetime = Field(default_factory=datetime.utcnow)


class ArtifactDescriptor(BaseModel):

    model_config = ConfigDict(frozen=True)

    artifact_id: str = Field(default_factory=lambda: str(uuid.uuid4()))
    app_version: str = Field(..., description="SemVer version of the application")
    schema_version: SchemaVersion = Field(
        ..., ge=0, description="Schema version carried by the artifact"
    )
    image_digest: str = Field(
        ..., description="Lowercase hex SHA-256 digest of the OCI image (bare or sha256:<hex>)"
    )
    compatibility: VersionCompatibility = Field(default_factory=VersionCompatibility)
    contents_manifest_path: str = Field(
        ..., description="Path to the contents manifest (relative to the descriptor directory)"
    )
    produced_at: datetime = Field(default_factory=datetime.utcnow)

    @field_validator("app_version")
    @classmethod
    def _semver(cls, v: str) -> str:
        if not SEMVER_RE.match(v.strip()):
            raise ValueError(f"app_version must be SemVer MAJOR.MINOR.PATCH (got {v!r})")
        return v.strip()

    @field_validator("image_digest")
    @classmethod
    def _digest(cls, v: str) -> str:
        v = v.strip().lower()
        ref = v.split(":", 1)[1] if v.startswith("sha256:") else v
        if len(ref) != 64 or any(c not in "0123456789abcdef" for c in ref):
            raise ValueError("image_digest must be a 64-character lowercase hex SHA-256")
        return v

    @field_validator("contents_manifest_path")
    @classmethod
    def _non_empty_path(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("contents_manifest_path must not be empty")
        return v.strip()


class InstallConfig(BaseModel):

    model_config = ConfigDict(frozen=True)

    data_dir: str = Field(..., description="Absolute path to persistent data directory")
    port: int = Field(default=8000, ge=1, le=65535)
    env: str = Field(default="production")
    database_path: str = Field(..., description="Absolute path to the SQLite database file")
    artifact_descriptor_path: str = Field(
        ..., description="Path to the artifact descriptor JSON shipped with the image"
    )

    @field_validator("data_dir", "database_path", "artifact_descriptor_path")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("path fields must not be empty")
        return v.strip()

    @field_validator("env")
    @classmethod
    def _env(cls, v: str) -> str:
        if v not in {"production", "staging", "development"}:
            raise ValueError("env must be one of: production, staging, development")
        return v
