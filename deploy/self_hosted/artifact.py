
from __future__ import annotations

import logging
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from deploy.self_hosted.contracts import (
    ArtifactDescriptor,
    ArtifactValidationError,
    VersionCompatibility,
)
from ops.recovery import build_manifest, load_manifest, verify_restore, write_manifest

logger = logging.getLogger("deploy.self_hosted.artifact")

DEFAULT_MANIFEST_FILENAME = "contents-manifest.json"


def describe_artifact(
    tree_dir: Path,
    metadata_dir: Path,
    *,
    app_version: str,
    schema_version: int,
    image_digest: str,
    ctx: RequestContext,
    compatibility: VersionCompatibility | None = None,
    manifest_filename: str = DEFAULT_MANIFEST_FILENAME,
) -> ArtifactDescriptor:
    check_authorization(ctx, {Scope.WRITE, Scope.ADMIN}, ctx.tenant_id)
    if not tree_dir.exists() or not tree_dir.is_dir():
        raise ArtifactValidationError(
            f"Artifact tree does not exist or is not a directory: {tree_dir}",
            status_code=404,
            error_code="ARTIFACT_TREE_MISSING",
        )
    metadata_dir.mkdir(parents=True, exist_ok=True)

    manifest = build_manifest(tree_dir, ctx)
    write_manifest(manifest, metadata_dir / manifest_filename)

    descriptor = ArtifactDescriptor(
        app_version=app_version,
        schema_version=schema_version,
        image_digest=image_digest,
        compatibility=compatibility or VersionCompatibility(),
        contents_manifest_path=manifest_filename,
    )
    logger.info(
        "Described artifact %s: app=%s schema=%d files=%d",
        descriptor.artifact_id,
        descriptor.app_version,
        descriptor.schema_version,
        manifest.total_files,
    )
    return descriptor


def write_descriptor(descriptor: ArtifactDescriptor, path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(descriptor.model_dump_json(indent=2), encoding="utf-8")
    return path


def load_descriptor(path: Path) -> ArtifactDescriptor:
    if not path.is_file():
        raise ArtifactValidationError(
            f"Artifact descriptor not found: {path}",
            status_code=404,
            error_code="DESCRIPTOR_NOT_FOUND",
        )
    try:
        return ArtifactDescriptor.model_validate_json(path.read_text(encoding="utf-8"))
    except ValueError as err:
        raise ArtifactValidationError(
            f"Invalid artifact descriptor at {path}: {err}",
            status_code=400,
            error_code="DESCRIPTOR_INVALID",
        ) from err


def verify_artifact(
    descriptor: ArtifactDescriptor,
    tree_dir: Path,
    metadata_dir: Path,
    ctx: RequestContext,
) -> None:
    check_authorization(ctx, {Scope.READ, Scope.ADMIN}, ctx.tenant_id)
    if not tree_dir.exists() or not tree_dir.is_dir():
        raise ArtifactValidationError(
            f"Artifact tree does not exist or is not a directory: {tree_dir}",
            status_code=404,
            error_code="ARTIFACT_TREE_MISSING",
        )

    manifest = load_manifest(metadata_dir / descriptor.contents_manifest_path)
    if manifest.tenant_id != ctx.tenant_id:
        raise ArtifactValidationError(
            "Contents manifest tenant does not match caller tenant",
            status_code=403,
            error_code="MANIFEST_TENANT_MISMATCH",
        )
    result = verify_restore(manifest, tree_dir, ctx)
    if result.status.value != "verified":
        raise ArtifactValidationError(
            f"Artifact contents verification failed: status={result.status.value} "
            f"ok={result.ok_count}/{result.checked} extra={len(result.extra_files)}",
            status_code=409,
            error_code="ARTIFACT_CONTENTS_MISMATCH",
        )
    logger.info(
        "Verified artifact contents: %d files, %d bytes",
        manifest.total_files,
        manifest.total_bytes,
    )
