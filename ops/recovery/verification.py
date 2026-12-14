
from __future__ import annotations

import hashlib
import logging
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from ops.recovery.contracts import (
    BackupManifest,
    FileCheck,
    FileCheckStatus,
    ManifestStatus,
    RestoreVerificationResult,
    VerificationError,
)

logger = logging.getLogger("ops.recovery.verification")


def _hash_file(path: Path) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
            size += len(chunk)
    return size, digest.hexdigest()


def _is_within(target_dir: Path, relative: str) -> bool:
    from deploy.compose.restore import is_safe_path

    return is_safe_path(target_dir, Path(relative))


def verify_restore(
    manifest: BackupManifest,
    target_dir: Path,
    ctx: RequestContext,
) -> RestoreVerificationResult:
    check_authorization(ctx, {Scope.READ, Scope.ADMIN}, manifest.tenant_id)
    if not target_dir.exists() or not target_dir.is_dir():
        raise VerificationError(
            f"Restore target does not exist or is not a directory: {target_dir}",
            status_code=404,
            error_code="RESTORE_TARGET_MISSING",
        )

    checks: list[FileCheck] = []
    ok_count = 0
    missing = False
    mismatch = False

    for entry in manifest.entries:
        candidate = target_dir / entry.path
        if not _is_within(target_dir, entry.path):
            checks.append(
                FileCheck(
                    path=entry.path,
                    status=FileCheckStatus.UNSAFE_PATH,
                    expected_size=entry.size,
                    expected_sha256=entry.sha256,
                )
            )
            mismatch = True
            continue
        if not candidate.exists():
            checks.append(
                FileCheck(
                    path=entry.path,
                    status=FileCheckStatus.MISSING,
                    expected_size=entry.size,
                    expected_sha256=entry.sha256,
                )
            )
            missing = True
            continue
        actual_size = candidate.stat().st_size
        if actual_size != entry.size:
            checks.append(
                FileCheck(
                    path=entry.path,
                    status=FileCheckStatus.SIZE_MISMATCH,
                    expected_size=entry.size,
                    actual_size=actual_size,
                    expected_sha256=entry.sha256,
                )
            )
            mismatch = True
            continue
        _, actual_digest = _hash_file(candidate)
        if actual_digest != entry.sha256:
            checks.append(
                FileCheck(
                    path=entry.path,
                    status=FileCheckStatus.HASH_MISMATCH,
                    expected_size=entry.size,
                    actual_size=actual_size,
                    expected_sha256=entry.sha256,
                    actual_sha256=actual_digest,
                )
            )
            mismatch = True
            continue
        checks.append(
            FileCheck(
                path=entry.path,
                status=FileCheckStatus.OK,
                expected_size=entry.size,
                actual_size=actual_size,
                expected_sha256=entry.sha256,
                actual_sha256=actual_digest,
            )
        )
        ok_count += 1

    expected_paths = {entry.path for entry in manifest.entries}
    extra_files: list[str] = []
    for path in sorted(target_dir.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(target_dir).as_posix()
        if rel not in expected_paths:
            extra_files.append(rel)

    if missing:
        status = ManifestStatus.MISSING_FILES
    elif mismatch:
        status = ManifestStatus.MISMATCH
    elif extra_files:
        status = ManifestStatus.EXTRA_FILES
    else:
        status = ManifestStatus.VERIFIED

    result = RestoreVerificationResult(
        manifest_id=manifest.manifest_id,
        tenant_id=manifest.tenant_id,
        target_root=str(target_dir),
        status=status,
        checked=len(manifest.entries),
        ok_count=ok_count,
        checks=checks,
        extra_files=extra_files,
    )
    logger.info(
        "Verified manifest %s for tenant %s: status=%s ok=%d/%d extra=%d",
        manifest.manifest_id,
        manifest.tenant_id,
        status.value,
        ok_count,
        len(manifest.entries),
        len(extra_files),
    )
    return result
