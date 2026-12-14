
from __future__ import annotations

import json
import logging
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from deploy.self_hosted.artifact import verify_artifact
from deploy.self_hosted.contracts import (
    ArtifactDescriptor,
    InstallConfig,
    SchemaMigration,
    SchemaVersion,
    SelfHostedError,
    UpgradePlan,
    VersionIncompatibilityError,
)
from deploy.self_hosted.schema import SchemaMigrator
from deploy.self_hosted.versioning import assert_compatible

logger = logging.getLogger("deploy.self_hosted.installer")

_DEPLOYED_VERSION_FILE = "deployed-version.json"


def _read_deployed(metadata_dir: Path) -> tuple[str, SchemaVersion] | None:
    path = metadata_dir / _DEPLOYED_VERSION_FILE
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return str(data["app_version"]), int(data["schema_version"])
    except (ValueError, KeyError, TypeError):
        return None


def _write_deployed(metadata_dir: Path, app_version: str, schema_version: SchemaVersion) -> None:
    metadata_dir.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(
        {"app_version": app_version, "schema_version": schema_version}, sort_keys=True
    )
    (metadata_dir / _DEPLOYED_VERSION_FILE).write_text(payload, encoding="utf-8")


class Installer:

    def __init__(
        self,
        config: InstallConfig,
        descriptor: ArtifactDescriptor,
        registry: list[SchemaMigration],
        ctx: RequestContext,
    ) -> None:
        check_authorization(ctx, {Scope.ADMIN}, ctx.tenant_id)
        self._config = config
        self._descriptor = descriptor
        self._ctx = ctx
        self._migrator = SchemaMigrator(Path(config.database_path), registry, ctx)
        self._metadata_dir = Path(config.artifact_descriptor_path).parent

    def install(self, tree_dir: Path) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.ADMIN}, self._ctx.tenant_id)
        if _read_deployed(self._metadata_dir) is not None:
            raise SelfHostedError(
                "Deployment already initialised; use upgrade() instead",
                status_code=409,
                error_code="ALREADY_INSTALLED",
            )
        verify_artifact(self._descriptor, tree_dir, self._metadata_dir, self._ctx)
        target = self._descriptor.schema_version
        plan = self._migrate_to(target)
        _write_deployed(self._metadata_dir, self._descriptor.app_version, target)
        logger.info("Installed artifact app=%s schema=%d", self._descriptor.app_version, target)
        return plan

    def upgrade(self, tree_dir: Path) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.ADMIN}, self._ctx.tenant_id)
        deployed = _read_deployed(self._metadata_dir)
        if deployed is None:
            raise SelfHostedError(
                "No prior deployment; use install() instead",
                status_code=409,
                error_code="NOT_INSTALLED",
            )
        deployed_app, deployed_schema = deployed
        verify_artifact(self._descriptor, tree_dir, self._metadata_dir, self._ctx)
        assert_compatible(
            deployed_app, self._descriptor.app_version, self._descriptor.compatibility
        )
        if self._descriptor.schema_version < deployed_schema:
            raise VersionIncompatibilityError(
                f"Artifact schema v{self._descriptor.schema_version} is older than "
                f"deployed v{deployed_schema}; use rollback() instead",
                status_code=409,
                error_code="SCHEMA_DOWNGRADE_VIA_UPGRADE",
            )
        plan = self._migrate_to(self._descriptor.schema_version)
        _write_deployed(
            self._metadata_dir, self._descriptor.app_version, self._descriptor.schema_version
        )
        logger.info(
            "Upgraded from app=%s schema=%d to app=%s schema=%d",
            deployed_app,
            deployed_schema,
            self._descriptor.app_version,
            self._descriptor.schema_version,
        )
        return plan

    def rollback(
        self, target_schema_version: SchemaVersion, *, tree_dir: Path | None = None
    ) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.ADMIN}, self._ctx.tenant_id)
        deployed = _read_deployed(self._metadata_dir)
        if deployed is None:
            raise SelfHostedError(
                "No prior deployment; cannot roll back",
                status_code=409,
                error_code="NOT_INSTALLED",
            )
        deployed_app, _ = deployed
        if tree_dir is not None:
            verify_artifact(self._descriptor, tree_dir, self._metadata_dir, self._ctx)
        plan = self._migrator.rollback(target_schema_version)
        _write_deployed(self._metadata_dir, deployed_app, target_schema_version)
        logger.info(
            "Rolled back schema to v%d (app stays at %s)",
            target_schema_version,
            deployed_app,
        )
        return plan

    def _migrate_to(self, target: SchemaVersion) -> UpgradePlan:
        current = self._migrator.current_version()
        if current == target:
            return UpgradePlan(
                current_version=current,
                target_version=target,
                direction="forward",
                steps=[],
                reversible=True,
            )
        if current < target:
            return self._migrator.migrate(target)
        return self._migrator.rollback(target)
