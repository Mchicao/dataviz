use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use dataviz_service_core::{
    Database, Permission, Principal, Scope, ServiceError, ServiceResult, TenantTransaction, Version,
};
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::managed::integer;
use crate::managed::traits::{Authorizer, ResourceRef};
use crate::types::{is_pgsrc_id, uuid_v5_url};

pub const MIN_INTERVAL_SECONDS: i64 = 60;
pub const MAX_INTERVAL_SECONDS: i64 = 604_800;
pub const DEFAULT_MAX_ATTEMPTS: i64 = 3;
pub const MAX_RUN_ATTEMPTS: i64 = 5;
pub const DEFAULT_LEASE_SECONDS: i64 = 600;
pub const BASE_BACKOFF_SECONDS: i64 = 30;
pub const MAX_BACKOFF_SECONDS: i64 = 900;
pub const HEARTBEAT_RENEW_THRESHOLD: f64 = 0.5;

pub const NON_RETRYABLE_ERROR_CODES: &[&str] = &[
    "ACCESS_DENIED",
    "REFRESH_IDENTITY_REVOKED",
    "TABULAR_REFRESH_PROFILE_CHANGED",
    "TABULAR_REFRESH_SCHEDULE_CHANGED",
    "TABULAR_REFRESH_CANCELLED",
    "TABULAR_REFRESH_NO_PROJECT_HEAD",
    "TABULAR_REFRESH_SOURCE_INVALID",
];

const SCHEDULE_COLUMNS: &str = "tenant_id,id,project_id,profile_id,expected_source_id,principal_id,\
generation,interval_seconds,missed_run_policy,max_attempts,next_due_at,enabled,\
last_success_at,last_success_run_id,last_success_version_id,last_success_rows,\
last_failure_at,last_failure_code,last_failure_message,created_at";

const RUN_COLUMNS: &str = "tenant_id,id,schedule_id,project_id,profile_id,generation,scheduled_for,\
status,attempt,max_attempts,next_attempt_at,cancel_requested,draft_version_id,source_rows,\
error_code,error_message,created_at,started_at,finished_at";

pub fn backoff_delay(attempt: i64) -> ServiceResult<Duration> {
    if attempt < 1 {
        return Err(ServiceError::bad_request("attempt must be >= 1"));
    }
    let exp = u32::try_from((attempt - 1).min(5)).unwrap_or(5);
    let factor = 1_i64.checked_shl(exp).unwrap_or(32);
    let seconds = BASE_BACKOFF_SECONDS
        .saturating_mul(factor)
        .min(MAX_BACKOFF_SECONDS);
    Ok(Duration::seconds(seconds))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissedRunPolicy {
    Coalesce,
    Skip,
}

impl MissedRunPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coalesce => "coalesce",
            Self::Skip => "skip",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "coalesce" => Some(Self::Coalesce),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabularRefreshRunStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
}

impl TabularRefreshRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsertRunOutcome {
    Inserted,
    Exists,
    Coalesced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabularRefreshSchedule {
    pub tenant_id: String,
    pub id: String,
    pub project_id: String,
    pub profile_id: String,
    pub expected_source_id: String,
    pub principal_id: String,
    pub generation: String,
    pub interval_seconds: i64,
    pub missed_run_policy: MissedRunPolicy,
    pub max_attempts: i64,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub next_due_at: DateTime<Utc>,
    pub enabled: bool,
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub last_success_at: Option<DateTime<Utc>>,
    pub last_success_run_id: Option<String>,
    pub last_success_version_id: Option<String>,
    pub last_success_rows: Option<i64>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub last_failure_at: Option<DateTime<Utc>>,
    pub last_failure_code: Option<String>,
    pub last_failure_message: Option<String>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
}

impl TabularRefreshSchedule {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.profile_id.is_empty() || self.profile_id.len() > 128 {
            return Err(ServiceError::bad_request("Invalid profile_id."));
        }
        if !is_pgsrc_id(&self.expected_source_id) {
            return Err(ServiceError::bad_request("Invalid expected_source_id."));
        }
        if self.principal_id.is_empty() || self.principal_id.len() > 200 {
            return Err(ServiceError::bad_request("Invalid principal_id."));
        }
        if self.generation.is_empty() || self.generation.len() > 64 {
            return Err(ServiceError::bad_request("Invalid generation."));
        }
        if !(MIN_INTERVAL_SECONDS..=MAX_INTERVAL_SECONDS).contains(&self.interval_seconds) {
            return Err(ServiceError::bad_request("interval_seconds out of bounds."));
        }
        if !(1..=MAX_RUN_ATTEMPTS).contains(&self.max_attempts) {
            return Err(ServiceError::bad_request("max_attempts out of bounds."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabularRefreshRun {
    pub tenant_id: String,
    pub id: String,
    pub schedule_id: String,
    pub project_id: String,
    pub profile_id: String,
    pub generation: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub scheduled_for: DateTime<Utc>,
    pub status: TabularRefreshRunStatus,
    pub attempt: i64,
    pub max_attempts: i64,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub next_attempt_at: DateTime<Utc>,
    pub cancel_requested: bool,
    pub draft_version_id: Option<String>,
    pub source_rows: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshTickPlan {
    pub slot: DateTime<Utc>,
    pub next_due_at: DateTime<Utc>,
    pub missed_slots: i64,
    pub skip: bool,
}

pub use dataviz_service_core::time::isoformat as python_isoformat;

pub fn refresh_run_id(tenant_id: &str, schedule_id: &str, scheduled_for: DateTime<Utc>) -> String {
    let scheduled = python_isoformat(scheduled_for);
    uuid_v5_url(&format!(
        "tabular-refresh:{tenant_id}:{schedule_id}:{scheduled}"
    ))
}

pub fn import_idempotency_key(run_id: &str) -> ServiceResult<String> {
    let key = format!("tabular-refresh:{run_id}");
    if key.len() > 255 {
        return Err(ServiceError::bad_request(
            "idempotency key must stay within 255 characters",
        ));
    }
    Ok(key)
}

pub fn lease_valid(
    status: &str,
    cancel_requested: bool,
    lease_expires_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    status == "running"
        && !cancel_requested
        && lease_expires_at.is_some_and(|expires| expires > now)
}

pub fn failure_transition(
    status: &str,
    retryable: bool,
    attempt: i64,
    max_attempts: i64,
) -> &'static str {
    if status != "running" {
        return "unchanged";
    }
    if retryable && attempt < max_attempts {
        "pending"
    } else {
        "failed"
    }
}

pub fn plan_refresh_tick(
    next_due_at: DateTime<Utc>,
    interval_seconds: i64,
    missed_run_policy: MissedRunPolicy,
    now: DateTime<Utc>,
) -> ServiceResult<RefreshTickPlan> {
    if interval_seconds < MIN_INTERVAL_SECONDS {
        return Err(ServiceError::bad_request(
            "interval_seconds below the minimum",
        ));
    }
    if next_due_at > now {
        return Err(ServiceError::bad_request(
            "tick requires timezone-aware timestamps and a due schedule",
        ));
    }
    let elapsed_secs = (now - next_due_at).num_seconds();
    let missed = elapsed_secs.div_euclid(interval_seconds) + 1;
    let last_slot = next_due_at + Duration::seconds(interval_seconds.saturating_mul(missed - 1));
    Ok(RefreshTickPlan {
        slot: last_slot,
        next_due_at: last_slot + Duration::seconds(interval_seconds),
        missed_slots: missed,
        skip: missed >= 2 && missed_run_policy == MissedRunPolicy::Skip,
    })
}

pub(crate) async fn authorize_tabular_refresh(
    authorizer: &dyn Authorizer,
    principal: &Principal,
    project_id: &str,
    now: DateTime<Utc>,
) -> ServiceResult<()> {
    let has_scope =
        principal.scopes.contains(&Scope::Write) || principal.scopes.contains(&Scope::Admin);
    if principal.is_expired(now) || !has_scope {
        return Err(ServiceError::new(
            "An unexpired write scope is required.",
            403,
            "ACCESS_DENIED",
        ));
    }
    let resource = ResourceRef::project(&principal.tenant_id, project_id);
    authorizer
        .authorize(principal, Permission::Author, &resource)
        .await?;
    authorizer
        .authorize(principal, Permission::Write, &resource)
        .await
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

pub struct RunFailure<'a> {
    pub code: &'a str,
    pub message: &'a str,
    pub retryable: bool,
    pub now: DateTime<Utc>,
}

#[async_trait]
pub trait TabularRefreshRepository: Send + Sync {
    async fn upsert_schedule(&self, schedule: &TabularRefreshSchedule) -> ServiceResult<()>;
    async fn save_schedule(
        &self,
        schedule: &TabularRefreshSchedule,
        _requested_due_at: Option<DateTime<Utc>>,
    ) -> ServiceResult<TabularRefreshSchedule> {
        self.upsert_schedule(schedule).await?;
        self.get_schedule(&schedule.tenant_id, &schedule.id)
            .await?
            .ok_or_else(|| ServiceError::internal("the saved schedule was not stored"))
    }
    async fn get_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<TabularRefreshSchedule>>;
    async fn list_schedules(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>>;
    async fn disable_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        expected_generation: &str,
        new_generation: &str,
    ) -> ServiceResult<bool>;
    async fn due_schedules(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>>;
    async fn advance_next_due(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        next_due_at: DateTime<Utc>,
        expected_generation: &str,
        expected_due_at: DateTime<Utc>,
    ) -> ServiceResult<()>;
    async fn insert_run(&self, run: &TabularRefreshRun) -> ServiceResult<InsertRunOutcome>;
    async fn get_run(
        &self,
        tenant_id: &str,
        run_id: &str,
    ) -> ServiceResult<Option<TabularRefreshRun>>;
    async fn list_runs(
        &self,
        tenant_id: &str,
        schedule_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshRun>>;
    async fn sweep_stale_runs(&self, tenant_id: &str, now: DateTime<Utc>) -> ServiceResult<usize>;
    async fn claim_run(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<Option<(TabularRefreshRun, String)>>;
    async fn lease_state(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        lock: bool,
    ) -> ServiceResult<(bool, Option<DateTime<Utc>>)>;
    async fn heartbeat_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<bool>;
    async fn complete_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        draft_version_id: &str,
        source_rows: Option<i64>,
    ) -> ServiceResult<bool>;
    async fn fail_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        failure: RunFailure<'_>,
    ) -> ServiceResult<bool>;
    async fn cancel_claimed_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool>;
    async fn cancel_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool>;
    async fn project_head(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<(i64, String)>>;
    async fn import_base(
        &self,
        tenant_id: &str,
        project_id: &str,
        idempotency_key: &str,
    ) -> ServiceResult<Option<(i64, String)>>;
}

struct FinishedRun<'a> {
    tenant_id: &'a str,
    id: String,
    schedule_id: String,
    generation: String,
    finished_at: DateTime<Utc>,
}

impl<'a> FinishedRun<'a> {
    fn from_row(tenant_id: &'a str, row: &Row) -> ServiceResult<Self> {
        Ok(Self {
            tenant_id,
            id: row.try_get("id").map_err(ServiceError::internal)?,
            schedule_id: row.try_get("schedule_id").map_err(ServiceError::internal)?,
            generation: row.try_get("generation").map_err(ServiceError::internal)?,
            finished_at: row.try_get("finished_at").map_err(ServiceError::internal)?,
        })
    }

    async fn record_success(
        &self,
        tx: &TenantTransaction,
        version_id: &str,
        source_rows: Option<i64>,
    ) -> ServiceResult<()> {
        tx.execute(
            "UPDATE tabular_refresh_schedules SET last_success_at=$1, last_success_run_id=$2::text, \
             last_success_version_id=$3::text, last_success_rows=$4::bigint, \
             last_failure_at=NULL, last_failure_code=NULL, last_failure_message=NULL \
             WHERE tenant_id=$5::text AND id=$6::text AND generation=$7::text",
            &[
                &self.finished_at,
                &self.id,
                &version_id,
                &source_rows,
                &self.tenant_id,
                &self.schedule_id,
                &self.generation,
            ],
        )
        .await?;
        Ok(())
    }

    async fn record_failure(
        &self,
        tx: &TenantTransaction,
        code: &str,
        message: &str,
    ) -> ServiceResult<()> {
        tx.execute(
            "UPDATE tabular_refresh_schedules SET last_failure_at=$1, \
             last_failure_code=$2::text, last_failure_message=$3::text \
             WHERE tenant_id=$4::text AND id=$5::text AND generation=$6::text",
            &[
                &self.finished_at,
                &code,
                &message,
                &self.tenant_id,
                &self.schedule_id,
                &self.generation,
            ],
        )
        .await?;
        Ok(())
    }
}

pub struct PgTabularRefreshRepository {
    db: Database,
}

impl PgTabularRefreshRepository {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn active_tenant(tx: &TenantTransaction, tenant_id: &str) -> ServiceResult<bool> {
        let row = tx
            .query_opt(
                "SELECT id FROM tenants WHERE id=$1::text AND status='active' FOR SHARE",
                &[&tenant_id],
            )
            .await?;
        Ok(row.is_some())
    }

    pub async fn finalize_import(
        tx: &TenantTransaction,
        run: &TabularRefreshRun,
        lease_token: &str,
        version: &Version,
        source_rows: Option<usize>,
    ) -> ServiceResult<()> {
        if !Self::active_tenant(tx, &run.tenant_id).await? {
            return Err(ServiceError::new(
                "Access denied. Tenant is suspended.",
                403,
                "ACCESS_DENIED",
            ));
        }
        let locked_run = tx
            .query_opt(
                "SELECT id FROM tabular_refresh_runs WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&run.tenant_id, &run.id],
            )
            .await?;
        if locked_run.is_none() {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        }
        let locked_schedule = tx
            .query_opt(
                "SELECT id FROM tabular_refresh_schedules \
                 WHERE tenant_id=$1::text AND id=$2::text AND enabled AND generation=$3::text FOR UPDATE",
                &[&run.tenant_id, &run.schedule_id, &run.generation],
            )
            .await?;
        if locked_schedule.is_none() {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        }
        let rows_i64 = source_rows.and_then(|n| i64::try_from(n).ok());
        let finished = tx
            .query_opt(
                "UPDATE tabular_refresh_runs SET status='succeeded', \
                 draft_version_id=$1::text, source_rows=$2::bigint, finished_at=clock_timestamp(), \
                 lease_token=NULL, lease_expires_at=NULL, error_code=NULL, error_message=NULL \
                 WHERE tenant_id=$3::text AND id=$4::text AND schedule_id=$5::text \
                 AND generation=$6::text AND status='running' AND lease_token=$7::text \
                 AND NOT cancel_requested AND lease_expires_at>clock_timestamp() \
                 RETURNING id,schedule_id,generation,finished_at",
                &[
                    &version.id,
                    &rows_i64,
                    &run.tenant_id,
                    &run.id,
                    &run.schedule_id,
                    &run.generation,
                    &lease_token,
                ],
            )
            .await?;
        let Some(finished) = finished else {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        };
        FinishedRun::from_row(&run.tenant_id, &finished)?
            .record_success(tx, &version.id, rows_i64)
            .await
    }
}

#[async_trait]
impl TabularRefreshRepository for PgTabularRefreshRepository {
    async fn upsert_schedule(&self, schedule: &TabularRefreshSchedule) -> ServiceResult<()> {
        self.save_schedule(schedule, Some(schedule.next_due_at))
            .await?;
        Ok(())
    }

    async fn save_schedule(
        &self,
        schedule: &TabularRefreshSchedule,
        requested_due_at: Option<DateTime<Utc>>,
    ) -> ServiceResult<TabularRefreshSchedule> {
        schedule.validate()?;
        let tx = self.db.transaction(&schedule.tenant_id).await?;
        let policy = schedule.missed_run_policy.as_str();
        let save = format!(
            "INSERT INTO tabular_refresh_schedules AS s \
             (tenant_id,id,project_id,profile_id,expected_source_id,principal_id,\
              generation,interval_seconds,missed_run_policy,max_attempts,next_due_at,enabled,\
              requested_due_at) \
             VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7::text,$8::bigint,$9::text,$10::bigint,$11,$12::bool,$13::timestamptz) \
             ON CONFLICT (tenant_id,id) DO UPDATE SET \
               project_id=EXCLUDED.project_id, profile_id=EXCLUDED.profile_id, \
               expected_source_id=EXCLUDED.expected_source_id, \
               principal_id=EXCLUDED.principal_id, generation=EXCLUDED.generation, \
               interval_seconds=EXCLUDED.interval_seconds, \
               missed_run_policy=EXCLUDED.missed_run_policy, \
               max_attempts=EXCLUDED.max_attempts, next_due_at=EXCLUDED.next_due_at, \
               enabled=EXCLUDED.enabled, requested_due_at=EXCLUDED.requested_due_at \
             WHERE (s.project_id,s.profile_id,s.expected_source_id,s.principal_id,\
               s.interval_seconds,s.missed_run_policy,s.max_attempts,s.enabled,s.requested_due_at) \
               IS DISTINCT FROM (EXCLUDED.project_id,EXCLUDED.profile_id,\
               EXCLUDED.expected_source_id,EXCLUDED.principal_id,EXCLUDED.interval_seconds,\
               EXCLUDED.missed_run_policy,EXCLUDED.max_attempts,EXCLUDED.enabled,\
               EXCLUDED.requested_due_at) \
             RETURNING {SCHEDULE_COLUMNS}"
        );
        let written = tx
            .query_opt(
                &save,
                &[
                    &schedule.tenant_id,
                    &schedule.id,
                    &schedule.project_id,
                    &schedule.profile_id,
                    &schedule.expected_source_id,
                    &schedule.principal_id,
                    &schedule.generation,
                    &schedule.interval_seconds,
                    &policy,
                    &schedule.max_attempts,
                    &schedule.next_due_at,
                    &schedule.enabled,
                    &requested_due_at,
                ],
            )
            .await?;
        let row = match written {
            Some(row) => row,
            None => {
                let sql = format!(
                    "SELECT {SCHEDULE_COLUMNS} FROM tabular_refresh_schedules \
                     WHERE tenant_id=$1::text AND id=$2::text"
                );
                tx.query_one(&sql, &[&schedule.tenant_id, &schedule.id])
                    .await?
            }
        };
        let stored = row_to_schedule(&row)?;
        tx.commit().await?;
        Ok(stored)
    }

    async fn get_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<TabularRefreshSchedule>> {
        let tx = self.db.transaction(tenant_id).await?;
        let sql = format!(
            "SELECT {SCHEDULE_COLUMNS} FROM tabular_refresh_schedules \
             WHERE tenant_id=$1::text AND id=$2::text"
        );
        let row = tx.query_opt(&sql, &[&tenant_id, &schedule_id]).await?;
        tx.commit().await?;
        row.as_ref().map(row_to_schedule).transpose()
    }

    async fn list_schedules(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        if !(1..=200).contains(&limit) {
            return Err(ServiceError::bad_request("limit must stay within 1..200"));
        }
        let limit_i64 = limit as i64;
        let tx = self.db.transaction(tenant_id).await?;
        let rows = if let Some(pid) = project_id {
            let sql = format!(
                "SELECT {SCHEDULE_COLUMNS} FROM tabular_refresh_schedules \
                 WHERE tenant_id=$1::text AND project_id=$2::text \
                 ORDER BY next_due_at, id LIMIT $3::bigint"
            );
            tx.query(&sql, &[&tenant_id, &pid, &limit_i64]).await?
        } else {
            let sql = format!(
                "SELECT {SCHEDULE_COLUMNS} FROM tabular_refresh_schedules \
                 WHERE tenant_id=$1::text \
                 ORDER BY next_due_at, id LIMIT $2::bigint"
            );
            tx.query(&sql, &[&tenant_id, &limit_i64]).await?
        };
        tx.commit().await?;
        rows.iter().map(row_to_schedule).collect()
    }

    async fn disable_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        expected_generation: &str,
        new_generation: &str,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let affected = tx
            .execute(
                "UPDATE tabular_refresh_schedules SET enabled=false, generation=$1::text \
                 WHERE tenant_id=$2::text AND id=$3::text AND enabled AND generation=$4::text",
                &[
                    &new_generation,
                    &tenant_id,
                    &schedule_id,
                    &expected_generation,
                ],
            )
            .await?;
        tx.commit().await?;
        Ok(affected == 1)
    }

    async fn due_schedules(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        if !(1..=100).contains(&limit) {
            return Err(ServiceError::bad_request("limit must stay within 1..100"));
        }
        let limit_i64 = limit as i64;
        let tx = self.db.transaction(tenant_id).await?;
        let sql = format!(
            "SELECT {SCHEDULE_COLUMNS} FROM tabular_refresh_schedules s \
             WHERE tenant_id=$1::text AND enabled AND next_due_at<=$2 AND NOT EXISTS ( \
               SELECT 1 FROM tabular_refresh_runs r WHERE r.tenant_id=s.tenant_id \
               AND r.schedule_id=s.id AND r.status IN ('pending','running')) \
             ORDER BY next_due_at, id LIMIT $3::bigint FOR UPDATE SKIP LOCKED"
        );
        let rows = tx.query(&sql, &[&tenant_id, &now, &limit_i64]).await?;
        tx.commit().await?;
        rows.iter().map(row_to_schedule).collect()
    }

    async fn advance_next_due(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        next_due_at: DateTime<Utc>,
        expected_generation: &str,
        expected_due_at: DateTime<Utc>,
    ) -> ServiceResult<()> {
        let tx = self.db.transaction(tenant_id).await?;
        tx.execute(
            "UPDATE tabular_refresh_schedules SET next_due_at=$1 \
             WHERE tenant_id=$2::text AND id=$3::text AND enabled AND generation=$4::text \
             AND next_due_at=$5",
            &[
                &next_due_at,
                &tenant_id,
                &schedule_id,
                &expected_generation,
                &expected_due_at,
            ],
        )
        .await?;
        tx.commit().await
    }

    async fn insert_run(&self, run: &TabularRefreshRun) -> ServiceResult<InsertRunOutcome> {
        let status = run.status.as_str();
        let tx = self.db.transaction(&run.tenant_id).await?;
        let result = tx
            .execute(
                "INSERT INTO tabular_refresh_runs \
                 (tenant_id,id,schedule_id,project_id,profile_id,generation,scheduled_for,\
                  status,max_attempts,next_attempt_at,error_code,error_message,finished_at) \
                 VALUES ($1::text,$2::text,$3::text,$4::text,$5::text,$6::text,$7,$8::text,$9::bigint,$10,$11::text,$12::text,$13) \
                 ON CONFLICT (tenant_id,schedule_id,generation,scheduled_for) DO NOTHING",
                &[
                    &run.tenant_id,
                    &run.id,
                    &run.schedule_id,
                    &run.project_id,
                    &run.profile_id,
                    &run.generation,
                    &run.scheduled_for,
                    &status,
                    &run.max_attempts,
                    &run.next_attempt_at,
                    &run.error_code,
                    &run.error_message,
                    &run.finished_at,
                ],
            )
            .await;
        match result {
            Ok(1) => {
                tx.commit().await?;
                return Ok(InsertRunOutcome::Inserted);
            }
            Ok(_) => {
                tx.commit().await?;
            }
            Err(err) => {
                if err.as_db_error().is_some_and(|db| {
                    db.code().code() == "23505"
                        && db.constraint() == Some("tabular_refresh_one_active")
                }) {
                    return Ok(InsertRunOutcome::Coalesced);
                }
                return Err(err.into());
            }
        }
        let check_tx = self.db.transaction(&run.tenant_id).await?;
        let exists = check_tx
            .query_opt(
                "SELECT 1 FROM tabular_refresh_runs \
                 WHERE tenant_id=$1::text AND schedule_id=$2::text AND scheduled_for=$3 \
                 AND generation=$4::text",
                &[
                    &run.tenant_id,
                    &run.schedule_id,
                    &run.scheduled_for,
                    &run.generation,
                ],
            )
            .await?;
        check_tx.commit().await?;
        Ok(if exists.is_some() {
            InsertRunOutcome::Exists
        } else {
            InsertRunOutcome::Coalesced
        })
    }

    async fn get_run(
        &self,
        tenant_id: &str,
        run_id: &str,
    ) -> ServiceResult<Option<TabularRefreshRun>> {
        let tx = self.db.transaction(tenant_id).await?;
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM tabular_refresh_runs \
             WHERE tenant_id=$1::text AND id=$2::text"
        );
        let row = tx.query_opt(&sql, &[&tenant_id, &run_id]).await?;
        tx.commit().await?;
        row.as_ref().map(row_to_run).transpose()
    }

    async fn list_runs(
        &self,
        tenant_id: &str,
        schedule_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshRun>> {
        if !(1..=200).contains(&limit) {
            return Err(ServiceError::bad_request("limit must stay within 1..200"));
        }
        let limit_i64 = limit as i64;
        let tx = self.db.transaction(tenant_id).await?;
        let rows = if let Some(sid) = schedule_id {
            let sql = format!(
                "SELECT {RUN_COLUMNS} FROM tabular_refresh_runs \
                 WHERE tenant_id=$1::text AND schedule_id=$2::text \
                 ORDER BY scheduled_for DESC, id DESC LIMIT $3::bigint"
            );
            tx.query(&sql, &[&tenant_id, &sid, &limit_i64]).await?
        } else {
            let sql = format!(
                "SELECT {RUN_COLUMNS} FROM tabular_refresh_runs \
                 WHERE tenant_id=$1::text \
                 ORDER BY scheduled_for DESC, id DESC LIMIT $2::bigint"
            );
            tx.query(&sql, &[&tenant_id, &limit_i64]).await?
        };
        tx.commit().await?;
        rows.iter().map(row_to_run).collect()
    }

    async fn sweep_stale_runs(&self, tenant_id: &str, now: DateTime<Utc>) -> ServiceResult<usize> {
        let tx = self.db.transaction(tenant_id).await?;
        tx.execute(
            "UPDATE tabular_refresh_runs SET status='cancelled', error_code='CANCELLED', \
             error_message='Cancelled before completion.', finished_at=$1, \
             lease_token=NULL, lease_expires_at=NULL \
             WHERE tenant_id=$2::text AND cancel_requested AND \
               (status='pending' OR (status='running' AND lease_expires_at<=$1))",
            &[&now, &tenant_id],
        )
        .await?;
        tx.execute(
            "UPDATE tabular_refresh_runs r SET status='cancelled', \
             error_code='TABULAR_REFRESH_SCHEDULE_CHANGED', \
             error_message='Schedule changed or was disabled.', finished_at=$1, \
             lease_token=NULL, lease_expires_at=NULL \
             WHERE r.tenant_id=$2::text AND r.status IN ('pending','running') AND NOT EXISTS ( \
               SELECT 1 FROM tabular_refresh_schedules s WHERE s.tenant_id=r.tenant_id \
               AND s.id=r.schedule_id AND s.enabled AND s.generation=r.generation)",
            &[&now, &tenant_id],
        )
        .await?;
        let exhausted = tx
            .query(
                "UPDATE tabular_refresh_runs SET status='failed', error_code='LEASE_EXPIRED', \
                 error_message='Run lease expired before completion.', finished_at=$1, \
                 lease_token=NULL, lease_expires_at=NULL \
                 WHERE tenant_id=$2::text AND status='running' AND lease_expires_at<=$1 \
                 AND attempt>=max_attempts RETURNING id,schedule_id,generation,finished_at",
                &[&now, &tenant_id],
            )
            .await?;
        for row in &exhausted {
            FinishedRun::from_row(tenant_id, row)?
                .record_failure(&tx, "LEASE_EXPIRED", "Run lease expired before completion.")
                .await?;
        }
        tx.commit().await?;
        Ok(exhausted.len())
    }

    async fn claim_run(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<Option<(TabularRefreshRun, String)>> {
        if lease_seconds <= 0 {
            return Err(ServiceError::bad_request("lease_seconds must be positive"));
        }
        let _ = self.sweep_stale_runs(tenant_id, now).await?;
        let token = Uuid::new_v4().simple().to_string();
        let lease_f64 = lease_seconds as f64;
        let tx = self.db.transaction(tenant_id).await?;
        if !Self::active_tenant(&tx, tenant_id).await? {
            tx.commit().await?;
            return Ok(None);
        }
        let sql = format!(
            "UPDATE tabular_refresh_runs SET status='running', lease_token=$1::text, \
             lease_expires_at=GREATEST($2, clock_timestamp()) + $3::double precision * interval '1 second', \
             attempt=attempt+1, started_at=COALESCE(started_at,$2) \
             WHERE tenant_id=$4::text AND id=( \
               SELECT id FROM tabular_refresh_runs \
               WHERE tenant_id=$4::text AND NOT cancel_requested AND ( \
                 (status='pending' AND next_attempt_at<=$2) \
                 OR (status='running' AND lease_expires_at<=$2 AND attempt<max_attempts)) \
               ORDER BY next_attempt_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING {RUN_COLUMNS}"
        );
        let row = tx
            .query_opt(&sql, &[&token, &now, &lease_f64, &tenant_id])
            .await?;
        let run = row.as_ref().map(row_to_run).transpose()?;
        tx.commit().await?;
        Ok(run.map(|run| (run, token)))
    }

    async fn lease_state(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        lock: bool,
    ) -> ServiceResult<(bool, Option<DateTime<Utc>>)> {
        let locking = if lock {
            " FOR SHARE OF s FOR UPDATE OF r"
        } else {
            ""
        };
        let sql = format!(
            "SELECT r.status, r.lease_token, r.lease_expires_at, r.cancel_requested \
             FROM tabular_refresh_runs r JOIN tabular_refresh_schedules s \
               ON s.tenant_id=r.tenant_id AND s.id=r.schedule_id \
             JOIN tenants t ON t.id=r.tenant_id \
             WHERE r.tenant_id=$1::text AND r.id=$2::text AND t.status='active' \
               AND s.enabled AND s.generation=r.generation{locking}"
        );
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx.query_opt(&sql, &[&tenant_id, &run_id]).await?;
        let effective_now = if lock && row.is_some() {
            let clock_row = tx
                .query_one("SELECT clock_timestamp() AS checked_at", &[])
                .await?;
            let checked_at: DateTime<Utc> = clock_row
                .try_get("checked_at")
                .map_err(ServiceError::internal)?;
            now.max(checked_at)
        } else {
            now
        };
        tx.commit().await?;
        let Some(row) = row else {
            return Ok((true, None));
        };
        let status: String = row.try_get("status").map_err(ServiceError::internal)?;
        let stored_token: Option<String> =
            row.try_get("lease_token").map_err(ServiceError::internal)?;
        let lease_expires_at: Option<DateTime<Utc>> = row
            .try_get("lease_expires_at")
            .map_err(ServiceError::internal)?;
        let cancel_requested: bool = row
            .try_get("cancel_requested")
            .map_err(ServiceError::internal)?;
        if stored_token.as_deref() != Some(lease_token)
            || !lease_valid(&status, cancel_requested, lease_expires_at, effective_now)
        {
            return Ok((true, None));
        }
        Ok((false, lease_expires_at))
    }

    async fn heartbeat_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        lease_seconds: i64,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let exists = tx
            .query_opt(
                "SELECT id FROM tabular_refresh_runs WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&tenant_id, &run_id],
            )
            .await?;
        if exists.is_none() {
            tx.commit().await?;
            return Ok(false);
        }
        let lease_f64 = lease_seconds as f64;
        let affected = tx
            .execute(
                "UPDATE tabular_refresh_runs \
                 SET lease_expires_at=GREATEST($1, clock_timestamp()) + $2::double precision * interval '1 second' \
                 WHERE tenant_id=$3::text AND id=$4::text AND status='running' \
                 AND lease_token=$5::text AND lease_expires_at>GREATEST($1, clock_timestamp()) \
                 AND NOT cancel_requested",
                &[&now, &lease_f64, &tenant_id, &run_id, &lease_token],
            )
            .await?;
        tx.commit().await?;
        Ok(affected == 1)
    }

    async fn complete_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
        draft_version_id: &str,
        source_rows: Option<i64>,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "UPDATE tabular_refresh_runs SET status='succeeded', \
                 draft_version_id=$1::text, source_rows=$2::bigint, finished_at=$3, \
                 lease_token=NULL, lease_expires_at=NULL, error_code=NULL, error_message=NULL, \
                 cancel_requested=false \
                 WHERE tenant_id=$4::text AND id=$5::text AND status='running' \
                 AND lease_token=$6::text AND lease_expires_at>$3 AND NOT cancel_requested \
                 RETURNING id,schedule_id,generation,finished_at",
                &[
                    &draft_version_id,
                    &source_rows,
                    &now,
                    &tenant_id,
                    &run_id,
                    &lease_token,
                ],
            )
            .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(false);
        };
        FinishedRun::from_row(tenant_id, &row)?
            .record_success(&tx, draft_version_id, source_rows)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn fail_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        failure: RunFailure<'_>,
    ) -> ServiceResult<bool> {
        let now = failure.now;
        let code = truncate_chars(failure.code, 64);
        let message = truncate_chars(failure.message, 300);
        let tx = self.db.transaction(tenant_id).await?;
        let Some(row) = tx
            .query_opt(
                "SELECT attempt, max_attempts, status FROM tabular_refresh_runs \
                 WHERE tenant_id=$1::text AND id=$2::text FOR UPDATE",
                &[&tenant_id, &run_id],
            )
            .await?
        else {
            tx.commit().await?;
            return Ok(false);
        };
        let attempt: i64 = integer(&row, "attempt")?;
        let max_attempts: i64 = integer(&row, "max_attempts")?;
        let status: String = row.try_get("status").map_err(ServiceError::internal)?;
        let transition = failure_transition(&status, failure.retryable, attempt, max_attempts);
        if transition == "unchanged" {
            tx.commit().await?;
            return Ok(false);
        }
        if transition == "pending" {
            let next_attempt_at = now + backoff_delay(attempt)?;
            let affected = tx
                .execute(
                    "UPDATE tabular_refresh_runs SET status='pending', lease_token=NULL, \
                     lease_expires_at=NULL, next_attempt_at=$1, error_code=$2::text, error_message=$3::text \
                     WHERE tenant_id=$4::text AND id=$5::text AND status='running' \
                     AND lease_token=$6::text AND lease_expires_at>$7 AND NOT cancel_requested",
                    &[
                        &next_attempt_at,
                        &code,
                        &message,
                        &tenant_id,
                        &run_id,
                        &lease_token,
                        &now,
                    ],
                )
                .await?;
            tx.commit().await?;
            return Ok(affected == 1);
        }
        let terminal = tx
            .query_opt(
                "UPDATE tabular_refresh_runs SET status='failed', finished_at=$1, \
                 lease_token=NULL, lease_expires_at=NULL, error_code=$2::text, error_message=$3::text \
                 WHERE tenant_id=$4::text AND id=$5::text AND status='running' \
                 AND lease_token=$6::text AND lease_expires_at>$1 AND NOT cancel_requested \
                 RETURNING id,schedule_id,generation,finished_at",
                &[&now, &code, &message, &tenant_id, &run_id, &lease_token],
            )
            .await?;
        let Some(terminal) = terminal else {
            tx.commit().await?;
            return Ok(false);
        };
        FinishedRun::from_row(tenant_id, &terminal)?
            .record_failure(&tx, &code, &message)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn cancel_claimed_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        lease_token: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let affected = tx
            .execute(
                "UPDATE tabular_refresh_runs r SET status='cancelled', finished_at=$1, \
                 lease_token=NULL, lease_expires_at=NULL, error_code='TABULAR_REFRESH_CANCELLED', \
                 error_message='Run was cancelled before completion.' \
                 WHERE r.tenant_id=$2::text AND r.id=$3::text AND r.status='running' \
                 AND r.lease_token=$4::text AND r.lease_expires_at>$1 \
                 AND (r.cancel_requested OR NOT EXISTS ( \
                   SELECT 1 FROM tabular_refresh_schedules s WHERE s.tenant_id=r.tenant_id \
                   AND s.id=r.schedule_id AND s.enabled AND s.generation=r.generation))",
                &[&now, &tenant_id, &run_id, &lease_token],
            )
            .await?;
        tx.commit().await?;
        Ok(affected == 1)
    }

    async fn cancel_run(
        &self,
        tenant_id: &str,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        let tx = self.db.transaction(tenant_id).await?;
        let cancelled = tx
            .execute(
                "UPDATE tabular_refresh_runs SET status='cancelled', error_code='CANCELLED', \
                 error_message='Cancelled before execution.', finished_at=$1, \
                 lease_token=NULL, lease_expires_at=NULL \
                 WHERE tenant_id=$2::text AND id=$3::text AND status='pending'",
                &[&now, &tenant_id, &run_id],
            )
            .await?;
        if cancelled == 1 {
            tx.commit().await?;
            return Ok(true);
        }
        let flagged = tx
            .execute(
                "UPDATE tabular_refresh_runs SET cancel_requested=true \
                 WHERE tenant_id=$1::text AND id=$2::text AND status='running'",
                &[&tenant_id, &run_id],
            )
            .await?;
        tx.commit().await?;
        Ok(flagged == 1)
    }

    async fn project_head(
        &self,
        tenant_id: &str,
        project_id: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT version_number, checksum FROM versions \
                 WHERE tenant_id=$1::text AND project_id=$2::text \
                 ORDER BY version_number DESC LIMIT 1",
                &[&tenant_id, &project_id],
            )
            .await?;
        tx.commit().await?;
        match row {
            Some(row) => Ok(Some((
                integer(&row, "version_number")?,
                row.try_get("checksum").map_err(ServiceError::internal)?,
            ))),
            None => Ok(None),
        }
    }

    async fn import_base(
        &self,
        tenant_id: &str,
        project_id: &str,
        idempotency_key: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        let tx = self.db.transaction(tenant_id).await?;
        let row = tx
            .query_opt(
                "SELECT base_version, base_checksum FROM authoring_mutations \
                 WHERE tenant_id=$1::text AND project_id=$2::text AND idempotency_key=$3::text",
                &[&tenant_id, &project_id, &idempotency_key],
            )
            .await?;
        tx.commit().await?;
        if let Some(row) = row {
            Ok(Some((
                integer(&row, "base_version")?,
                row.try_get("base_checksum")
                    .map_err(ServiceError::internal)?,
            )))
        } else {
            self.project_head(tenant_id, project_id).await
        }
    }
}

fn row_to_schedule(row: &Row) -> ServiceResult<TabularRefreshSchedule> {
    let policy_str: String = row
        .try_get("missed_run_policy")
        .map_err(ServiceError::internal)?;
    let missed_run_policy = MissedRunPolicy::parse(&policy_str)
        .ok_or_else(|| ServiceError::internal("invalid missed_run_policy"))?;
    Ok(TabularRefreshSchedule {
        tenant_id: row.try_get("tenant_id").map_err(ServiceError::internal)?,
        id: row.try_get("id").map_err(ServiceError::internal)?,
        project_id: row.try_get("project_id").map_err(ServiceError::internal)?,
        profile_id: row.try_get("profile_id").map_err(ServiceError::internal)?,
        expected_source_id: row
            .try_get("expected_source_id")
            .map_err(ServiceError::internal)?,
        principal_id: row
            .try_get("principal_id")
            .map_err(ServiceError::internal)?,
        generation: row.try_get("generation").map_err(ServiceError::internal)?,
        interval_seconds: integer(row, "interval_seconds")?,
        missed_run_policy,
        max_attempts: integer(row, "max_attempts")?,
        next_due_at: row.try_get("next_due_at").map_err(ServiceError::internal)?,
        enabled: row.try_get("enabled").map_err(ServiceError::internal)?,
        last_success_at: row
            .try_get("last_success_at")
            .map_err(ServiceError::internal)?,
        last_success_run_id: row
            .try_get("last_success_run_id")
            .map_err(ServiceError::internal)?,
        last_success_version_id: row
            .try_get("last_success_version_id")
            .map_err(ServiceError::internal)?,
        last_success_rows: row
            .try_get("last_success_rows")
            .map_err(ServiceError::internal)?,
        last_failure_at: row
            .try_get("last_failure_at")
            .map_err(ServiceError::internal)?,
        last_failure_code: row
            .try_get("last_failure_code")
            .map_err(ServiceError::internal)?,
        last_failure_message: row
            .try_get("last_failure_message")
            .map_err(ServiceError::internal)?,
        created_at: row.try_get("created_at").map_err(ServiceError::internal)?,
    })
}

fn row_to_run(row: &Row) -> ServiceResult<TabularRefreshRun> {
    let status_str: String = row.try_get("status").map_err(ServiceError::internal)?;
    let status = TabularRefreshRunStatus::parse(&status_str)
        .ok_or_else(|| ServiceError::internal("invalid tabular refresh run status"))?;
    Ok(TabularRefreshRun {
        tenant_id: row.try_get("tenant_id").map_err(ServiceError::internal)?,
        id: row.try_get("id").map_err(ServiceError::internal)?,
        schedule_id: row.try_get("schedule_id").map_err(ServiceError::internal)?,
        project_id: row.try_get("project_id").map_err(ServiceError::internal)?,
        profile_id: row.try_get("profile_id").map_err(ServiceError::internal)?,
        generation: row.try_get("generation").map_err(ServiceError::internal)?,
        scheduled_for: row
            .try_get("scheduled_for")
            .map_err(ServiceError::internal)?,
        status,
        attempt: integer(row, "attempt")?,
        max_attempts: integer(row, "max_attempts")?,
        next_attempt_at: row
            .try_get("next_attempt_at")
            .map_err(ServiceError::internal)?,
        cancel_requested: row
            .try_get("cancel_requested")
            .map_err(ServiceError::internal)?,
        draft_version_id: row
            .try_get("draft_version_id")
            .map_err(ServiceError::internal)?,
        source_rows: row.try_get("source_rows").map_err(ServiceError::internal)?,
        error_code: row.try_get("error_code").map_err(ServiceError::internal)?,
        error_message: row
            .try_get("error_message")
            .map_err(ServiceError::internal)?,
        created_at: row.try_get("created_at").map_err(ServiceError::internal)?,
        started_at: row.try_get("started_at").map_err(ServiceError::internal)?,
        finished_at: row.try_get("finished_at").map_err(ServiceError::internal)?,
    })
}
