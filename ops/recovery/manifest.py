
from __future__ import annotations

import hashlib
import json
import logging
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from ops.recovery.contracts import (
    MANIFEST_VERSION,
    BackupManifest,
    FileEntry,
    ManifestBuildError,
    ManifestLoadError,
)

logger = logging.getLogger("ops.recovery.manifest")

_IGNORED_NAMES = frozenset({".ds_store", "thumbs.db"})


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


def build_manifest(data_dir: Path, ctx: RequestContext) -> BackupManifest:
    check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
    if not data_dir.exists() or not data_dir.is_dir():
        raise ManifestBuildError(
            f"Source directory does not exist or is not a directory: {data_dir}",
            status_code=404,
            error_code="SOURCE_DIR_MISSING",
        )

    entries: list[FileEntry] = []
    for path in sorted(data_dir.rglob("*")):
        if not path.is_file():
            continue
        if path.name.lower() in _IGNORED_NAMES:
            continue
        rel = path.relative_to(data_dir).as_posix()
        try:
            size, digest = _hash_file(path)
        except OSError as err:
            raise ManifestBuildError(
                f"Failed to read file '{rel}': {err}",
                status_code=500,
                error_code="FILE_READ_FAILED",
            ) from err
        entries.append(FileEntry(path=rel, size=size, sha256=digest))

    manifest = BackupManifest(
        manifest_version=MANIFEST_VERSION,
        tenant_id=ctx.tenant_id,
        source_root=str(data_dir),
        total_files=len(entries),
        total_bytes=sum(entry.size for entry in entries),
        entries=entries,
    )
    logger.info(
        "Built manifest %s for tenant %s: %d files, %d bytes",
        manifest.manifest_id,
        manifest.tenant_id,
        manifest.total_files,
        manifest.total_bytes,
    )
    return manifest


def manifest_to_json(manifest: BackupManifest) -> str:
    return json.dumps(manifest.model_dump(mode="json"), sort_keys=True, separators=(",", ":"))


def write_manifest(manifest: BackupManifest, path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(manifest_to_json(manifest), encoding="utf-8")
    return path


def load_manifest(path: Path) -> BackupManifest:
    if not path.is_file():
        raise ManifestLoadError(
            f"Manifest file not found: {path}",
            status_code=404,
            error_code="MANIFEST_NOT_FOUND",
        )
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise ManifestLoadError(
            f"Failed to parse manifest at {path}: {err}",
            status_code=400,
            error_code="MANIFEST_MALFORMED",
        ) from err
    try:
        manifest = BackupManifest.model_validate(raw)
    except Exception as err:
        raise ManifestLoadError(
            f"Manifest at {path} failed validation: {err}",
            status_code=400,
            error_code="MANIFEST_INVALID",
        ) from err
    if manifest.manifest_version != MANIFEST_VERSION:
        raise ManifestLoadError(
            f"Unsupported manifest version {manifest.manifest_version} (expected {MANIFEST_VERSION})",
            status_code=400,
            error_code="MANIFEST_VERSION_UNSUPPORTED",
        )
    return manifest
