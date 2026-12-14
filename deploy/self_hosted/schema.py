
from __future__ import annotations

import logging
import sqlite3
from collections.abc import Sequence
from datetime import UTC, datetime
from pathlib import Path

from apps.dataviz_service.contracts import RequestContext, Scope, check_authorization
from deploy.self_hosted.contracts import (
    MigrationStepStatus,
    PlannedStep,
    SchemaMigration,
    SchemaMigrationError,
    UpgradePlan,
)

logger = logging.getLogger("deploy.self_hosted.schema")


def _utc_now_iso() -> str:
    return datetime.now(UTC).isoformat()


class SchemaMigrator:

    def __init__(
        self,
        database: Path,
        registry: Sequence[SchemaMigration],
        ctx: RequestContext,
    ) -> None:
        self._database = Path(database)
        self._registry = self._validate_registry(registry)
        self._ctx = ctx

    @staticmethod
    def _validate_registry(registry: Sequence[SchemaMigration]) -> dict[int, SchemaMigration]:
        if not registry:
            raise SchemaMigrationError(
                "Migration registry must not be empty",
                status_code=400,
                error_code="EMPTY_REGISTRY",
            )
        index: dict[int, SchemaMigration] = {}
        expected_next = 0
        for step in registry:
            if step.from_version != expected_next:
                raise SchemaMigrationError(
                    f"Registry is non-contiguous: expected from_version={expected_next}, "
                    f"got {step.from_version}",
                    status_code=400,
                    error_code="REGISTRY_GAP",
                )
            if step.from_version in index:
                raise SchemaMigrationError(
                    f"Duplicate migration for from_version={step.from_version}",
                    status_code=400,
                    error_code="DUPLICATE_MIGRATION",
                )
            index[step.from_version] = step
            expected_next = step.to_version
        return index

    @property
    def latest_version(self) -> int:
        return max(self._registry) + 1

    def _connect(self) -> sqlite3.Connection:
        self._database.parent.mkdir(parents=True, exist_ok=True)
        connection = sqlite3.connect(self._database, timeout=5, isolation_level=None)
        connection.row_factory = sqlite3.Row
        connection.execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations ("
            "  version INTEGER PRIMARY KEY,"
            "  applied_at TEXT NOT NULL"
            ")"
        )
        return connection

    def current_version(self) -> int:
        check_authorization(self._ctx, {Scope.READ, Scope.ADMIN}, self._ctx.tenant_id)
        return self._current_version()

    def _current_version(self) -> int:
        connection = self._connect()
        try:
            row = connection.execute("SELECT MAX(version) AS v FROM schema_migrations").fetchone()
            return int(row["v"]) if row and row["v"] is not None else 0
        finally:
            connection.close()

    def plan_upgrade(self, target_version: int) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.READ, Scope.ADMIN}, self._ctx.tenant_id)
        return self._compute_plan(target_version, direction="forward")

    def plan_rollback(self, target_version: int) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.READ, Scope.ADMIN}, self._ctx.tenant_id)
        return self._compute_plan(target_version, direction="reverse")

    def _compute_plan(self, target_version: int, *, direction: str) -> UpgradePlan:
        current = self._current_version()

        if direction == "forward":
            if target_version <= current:
                raise SchemaMigrationError(
                    f"Forward target {target_version} must exceed current {current}",
                    status_code=400,
                    error_code="INVALID_TARGET",
                )
            if target_version > self.latest_version:
                raise SchemaMigrationError(
                    f"Target {target_version} exceeds registry latest {self.latest_version}",
                    status_code=400,
                    error_code="TARGET_BEYOND_REGISTRY",
                )
            steps: list[PlannedStep] = []
            reversible_chain = True
            for v in range(current, target_version):
                step = self._registry.get(v)
                if step is None:
                    raise SchemaMigrationError(
                        f"No migration registered for from_version={v}",
                        status_code=500,
                        error_code="REGISTRY_HOLE",
                    )
                steps.append(
                    PlannedStep(
                        migration=step, direction="forward", status=MigrationStepStatus.APPLICABLE
                    )
                )
                if not step.reversible:
                    reversible_chain = False
            return UpgradePlan(
                current_version=current,
                target_version=target_version,
                direction="forward",
                steps=steps,
                reversible=reversible_chain,
            )

        if target_version >= current:
            raise SchemaMigrationError(
                f"Rollback target {target_version} must be below current {current}",
                status_code=400,
                error_code="INVALID_TARGET",
            )
        if target_version < 0:
            raise SchemaMigrationError(
                f"Rollback target {target_version} must be >= 0",
                status_code=400,
                error_code="INVALID_TARGET",
            )
        steps = []
        blocked = False
        for v in range(current - 1, target_version - 1, -1):
            step = self._registry.get(v)
            if step is None or not step.reversible:
                blocked = True
                if step is not None:
                    steps.append(
                        PlannedStep(
                            migration=step,
                            direction="reverse",
                            status=MigrationStepStatus.BLOCKED,
                        )
                    )
                continue
            steps.append(
                PlannedStep(
                    migration=step, direction="reverse", status=MigrationStepStatus.APPLICABLE
                )
            )
        return UpgradePlan(
            current_version=current,
            target_version=target_version,
            direction="reverse",
            steps=steps,
            reversible=not blocked,
        )

    def migrate(self, target_version: int) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.WRITE, Scope.ADMIN}, self._ctx.tenant_id)
        plan = self._compute_plan(target_version, direction="forward")
        for step in plan.steps:
            self._apply(step.migration, forward=True)
        logger.info("Migrated %s forward to schema v%d", self._database, target_version)
        return plan

    def rollback(self, target_version: int) -> UpgradePlan:
        check_authorization(self._ctx, {Scope.WRITE, Scope.ADMIN}, self._ctx.tenant_id)
        plan = self._compute_plan(target_version, direction="reverse")
        if not plan.reversible:
            raise SchemaMigrationError(
                f"Rollback to {target_version} blocked: irreversible step in chain",
                status_code=409,
                error_code="IRREVERSIBLE_CHAIN",
            )
        for step in plan.steps:
            self._apply(step.migration, forward=False)
        logger.info("Rolled back %s to schema v%d", self._database, target_version)
        return plan

    def _apply(self, migration: SchemaMigration, *, forward: bool) -> None:
        sql = migration.forward_sql if forward else migration.reverse_sql
        display_from = migration.from_version if forward else migration.to_version
        display_to = migration.to_version if forward else migration.from_version
        connection = self._connect()
        try:
            connection.execute("BEGIN IMMEDIATE")
            for stmt in (s.strip() for s in sql.split(";")):
                if stmt:
                    connection.execute(stmt)
            if forward:
                connection.execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?, ?)",
                    (migration.to_version, _utc_now_iso()),
                )
            else:
                connection.execute(
                    "DELETE FROM schema_migrations WHERE version = ?",
                    (migration.to_version,),
                )
            connection.commit()
        except Exception as err:
            connection.rollback()
            raise SchemaMigrationError(
                f"Migration {display_from}->{display_to} failed: {err}",
                status_code=500,
                error_code="MIGRATION_FAILED",
            ) from err
        finally:
            connection.close()
