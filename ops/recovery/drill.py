
from __future__ import annotations

import logging
import tempfile
from collections.abc import Callable
from datetime import datetime
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from ops.recovery.contracts import (
    DrillOutcome,
    DrillReport,
    ManifestStatus,
    RecoveryError,
)
from ops.recovery.manifest import build_manifest
from ops.recovery.verification import verify_restore

logger = logging.getLogger("ops.recovery.drill")

BackupRunner = Callable[[Path, Path], Path]
RestoreRunner = Callable[[Path, Path], int]


def _default_backup_runner() -> BackupRunner:
    def _run(source: Path, dest: Path) -> Path:
        from deploy.compose.backup import create_backup

        return create_backup(source, dest, prefix="dr_drill")

    return _run


def _default_restore_runner() -> RestoreRunner:
    def _run(archive: Path, target: Path) -> int:
        from deploy.compose.restore import restore_backup

        return restore_backup(archive, target)

    return _run


def run_drill(
    source_dir: Path,
    ctx: RequestContext,
    *,
    backup_dir: Path | None = None,
    restore_dir: Path | None = None,
    backup_runner: BackupRunner | None = None,
    restore_runner: RestoreRunner | None = None,
    clock: Callable[[], datetime] | None = None,
) -> DrillReport:
    check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
    if not source_dir.exists() or not source_dir.is_dir():
        raise RecoveryError(
            f"Drill source directory does not exist or is not a directory: {source_dir}",
            status_code=404,
            error_code="SOURCE_DIR_MISSING",
        )

    now = clock or datetime.utcnow
    backup_runner = backup_runner or _default_backup_runner()
    restore_runner = restore_runner or _default_restore_runner()

    started_at = now()
    backup_dir = backup_dir or Path(tempfile.mkdtemp(prefix="dr_drill_backup_"))
    restore_dir = restore_dir or Path(tempfile.mkdtemp(prefix="dr_drill_restore_"))
    backup_dir.mkdir(parents=True, exist_ok=True)
    restore_dir.mkdir(parents=True, exist_ok=True)

    logger.info(
        "Starting DR drill for tenant %s: source=%s backup_dir=%s restore_dir=%s",
        ctx.tenant_id,
        source_dir,
        backup_dir,
        restore_dir,
    )

    manifest = build_manifest(source_dir, ctx)
    if manifest.total_files == 0:
        raise RecoveryError(
            f"Drill source directory is empty: {source_dir}",
            status_code=400,
            error_code="EMPTY_SOURCE",
        )

    archive = backup_runner(source_dir, backup_dir)
    restore_runner(archive, restore_dir)
    verification = verify_restore(manifest, restore_dir, ctx)

    finished_at = now()
    outcome = (
        DrillOutcome.PASSED
        if verification.status == ManifestStatus.VERIFIED
        else DrillOutcome.FAILED
    )

    report = DrillReport(
        drill_id=manifest.manifest_id,
        tenant_id=ctx.tenant_id,
        started_at=started_at,
        finished_at=finished_at,
        outcome=outcome,
        source_root=str(source_dir),
        archive_path=str(archive),
        restore_root=str(restore_dir),
        manifest_id=manifest.manifest_id,
        verification=verification,
    )
    logger.info(
        "DR drill %s for tenant %s: outcome=%s status=%s",
        report.drill_id,
        ctx.tenant_id,
        outcome.value,
        verification.status.value,
    )
    return report
