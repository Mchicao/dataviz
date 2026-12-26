pub mod refresh;
pub mod refresh_store;
pub mod repository;
pub mod traits;

pub use refresh::{
    BASE_BACKOFF_SECONDS, DEFAULT_LEASE_SECONDS, DEFAULT_MAX_ATTEMPTS, HEARTBEAT_RENEW_THRESHOLD,
    InsertRunOutcome, MAX_BACKOFF_SECONDS, MAX_INTERVAL_SECONDS, MAX_RUN_ATTEMPTS,
    MIN_INTERVAL_SECONDS, MissedRunPolicy, NON_RETRYABLE_ERROR_CODES, PgTabularRefreshRepository,
    RefreshTickPlan, RunFailure, SaveScheduleParams, TabularRefreshPoller,
    TabularRefreshRepository, TabularRefreshRun, TabularRefreshRunStatus, TabularRefreshRunner,
    TabularRefreshSchedule, TabularRefreshScheduler, TabularRefreshService, backoff_delay,
    failure_transition, import_idempotency_key, lease_valid, plan_refresh_tick, refresh_run_id,
};
pub use repository::{
    CsvCommitParams, CsvCreateParams, CsvReimportParams, ImportRequest, ImportResult,
    ImportSourceKind, ManagedSourcesService, PostgresImportParams, SourceDescriptor, SourceState,
    bind_prepared_snapshots,
};
pub use traits::{
    Authorizer, Clock, DerivedVersionPayload, ImportFinalizer, LifecycleGuard, LifecycleLease,
    NoopLifecycleLease, PrincipalResolver, RefreshImportCall, RefreshImportOutcome, ResourceRef,
    SnapshotStorage, SourceDirectory, SourceFreshness, SystemClock, TabularImportExecutor,
    UnrecordedFreshness, VersionRuntimeAdapter,
};

use dataviz_service_core::{ServiceError, ServiceResult};

fn integer(row: &tokio_postgres::Row, column: &str) -> ServiceResult<i64> {
    row.try_get::<_, i32>(column)
        .map(i64::from)
        .map_err(ServiceError::internal)
}
