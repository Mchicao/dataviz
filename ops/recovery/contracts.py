
from __future__ import annotations

import uuid
from datetime import datetime
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, Field, field_validator

from apps.dataviz_service.contracts import SanitizedServiceError


class RecoveryError(SanitizedServiceError):
    pass


class ManifestBuildError(RecoveryError):
    pass


class ManifestLoadError(RecoveryError):
    pass


class VerificationError(RecoveryError):
    pass

MANIFEST_VERSION = "1"


class FileEntry(BaseModel):

    model_config = ConfigDict(frozen=True)

    path: str = Field(..., description="Forward-slash relative path within the backup root")
    size: int = Field(..., ge=0, description="File size in bytes")
    sha256: str = Field(..., description="Lowercase hex SHA-256 digest of file contents")

    @field_validator("path")
    @classmethod
    def _validate_path(cls, v: str) -> str:
        v = v.replace("\\", "/").strip()
        if not v:
            raise ValueError("File entry path must not be empty")
        if v.startswith("/") or ".." in v.split("/"):
            raise ValueError(f"Unsafe file entry path: {v}")
        return v

    @field_validator("sha256")
    @classmethod
    def _validate_digest(cls, v: str) -> str:
        v = v.strip().lower()
        if len(v) != 64 or any(c not in "0123456789abcdef" for c in v):
            raise ValueError("sha256 must be a 64-character lowercase hex digest")
        return v


class BackupManifest(BaseModel):

    model_config = ConfigDict(frozen=True)

    manifest_version: str = Field(default=MANIFEST_VERSION, description="Manifest schema version")
    manifest_id: str = Field(
        default_factory=lambda: str(uuid.uuid4()), description="Opaque manifest identifier"
    )
    tenant_id: str = Field(..., description="Owning tenant")
    created_at: datetime = Field(default_factory=datetime.utcnow, description="Creation timestamp")
    source_root: str = Field(..., description="Logical/absolute source path captured for audit")
    total_files: int = Field(default=0, ge=0, description="Number of files in the manifest")
    total_bytes: int = Field(default=0, ge=0, description="Sum of file sizes in bytes")
    entries: list[FileEntry] = Field(default_factory=list, description="File entries")

    @field_validator("tenant_id", "source_root")
    @classmethod
    def _non_empty(cls, v: str) -> str:
        if not v or not v.strip():
            raise ValueError("tenant_id and source_root must not be empty")
        return v.strip()


class ManifestStatus(StrEnum):

    VERIFIED = "verified"
    MISMATCH = "mismatch"
    MISSING_FILES = "missing_files"
    EXTRA_FILES = "extra_files"


class FileCheckStatus(StrEnum):

    OK = "ok"
    MISSING = "missing"
    SIZE_MISMATCH = "size_mismatch"
    HASH_MISMATCH = "hash_mismatch"
    UNSAFE_PATH = "unsafe_path"


class FileCheck(BaseModel):

    model_config = ConfigDict(frozen=True)

    path: str = Field(..., description="Manifest entry path")
    status: FileCheckStatus = Field(..., description="Verification outcome")
    expected_size: int | None = Field(default=None, description="Manifest size, if applicable")
    actual_size: int | None = Field(default=None, description="Restored size, if measured")
    expected_sha256: str | None = Field(default=None, description="Manifest digest, if applicable")
    actual_sha256: str | None = Field(default=None, description="Restored digest, if computed")


class RestoreVerificationResult(BaseModel):

    model_config = ConfigDict(frozen=True)

    manifest_id: str = Field(..., description="Manifest that was verified")
    tenant_id: str = Field(..., description="Owning tenant")
    target_root: str = Field(..., description="Restored tree root that was checked")
    status: ManifestStatus = Field(..., description="Aggregate verification status")
    checked: int = Field(..., ge=0, description="Manifest entries checked")
    ok_count: int = Field(..., ge=0, description="Manifest entries that matched")
    checks: list[FileCheck] = Field(default_factory=list, description="Per-file results")
    extra_files: list[str] = Field(
        default_factory=list, description="Restored files absent from the manifest"
    )
    verified_at: datetime = Field(default_factory=datetime.utcnow, description="Verification time")


class DrillOutcome(StrEnum):

    PASSED = "passed"
    FAILED = "failed"


class DrillReport(BaseModel):

    model_config = ConfigDict(frozen=True)

    drill_id: str = Field(
        default_factory=lambda: str(uuid.uuid4()), description="Opaque drill identifier"
    )
    tenant_id: str = Field(..., description="Owning tenant")
    started_at: datetime = Field(..., description="Drill start time")
    finished_at: datetime = Field(..., description="Drill finish time")
    outcome: DrillOutcome = Field(..., description="Pass/fail outcome")
    source_root: str = Field(..., description="Source tree that was backed up")
    archive_path: str = Field(..., description="Backup archive produced")
    restore_root: str = Field(..., description="Tree the archive was restored into")
    manifest_id: str = Field(..., description="Manifest used for verification")
    verification: RestoreVerificationResult = Field(..., description="Detailed verification result")
    notes: str = Field(default="", description="Free-form operator notes (sanitized by caller)")
