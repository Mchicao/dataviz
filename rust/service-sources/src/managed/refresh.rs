use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, TenantTransaction, Version};
use uuid::Uuid;

use crate::managed::refresh_store::authorize_tabular_refresh;
pub use crate::managed::refresh_store::{
    BASE_BACKOFF_SECONDS, DEFAULT_LEASE_SECONDS, DEFAULT_MAX_ATTEMPTS, HEARTBEAT_RENEW_THRESHOLD,
    InsertRunOutcome, MAX_BACKOFF_SECONDS, MAX_INTERVAL_SECONDS, MAX_RUN_ATTEMPTS,
    MIN_INTERVAL_SECONDS, MissedRunPolicy, NON_RETRYABLE_ERROR_CODES, PgTabularRefreshRepository,
    RefreshTickPlan, RunFailure, TabularRefreshRepository, TabularRefreshRun,
    TabularRefreshRunStatus, TabularRefreshSchedule, backoff_delay, failure_transition,
    import_idempotency_key, lease_valid, plan_refresh_tick, python_isoformat, refresh_run_id,
};
use crate::managed::traits::{
    Authorizer, Clock, ImportFinalizer, PrincipalResolver, RefreshImportCall, SourceDirectory,
    SystemClock, TabularImportExecutor,
};
use crate::types::{AuthorizeGuard, CancelGuard, uuid_v5_url};

pub struct SaveScheduleParams<'a> {
    pub project_id: &'a str,
    pub profile_id: &'a str,
    pub interval_seconds: i64,
    pub next_due_at: Option<DateTime<Utc>>,
    pub enabled: bool,
    pub missed_run_policy: MissedRunPolicy,
    pub max_attempts: i64,
}

pub struct TabularRefreshScheduler {
    repository: Arc<dyn TabularRefreshRepository>,
    directory: Arc<dyn SourceDirectory>,
    authorization: Arc<dyn Authorizer>,
    clock: Arc<dyn Clock>,
}

impl TabularRefreshScheduler {
    pub fn new(
        repository: Arc<dyn TabularRefreshRepository>,
        directory: Arc<dyn SourceDirectory>,
        authorization: Arc<dyn Authorizer>,
    ) -> Self {
        Self {
            repository,
            directory,
            authorization,
            clock: Arc::new(SystemClock),
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub async fn save(
        &self,
        principal: &Principal,
        params: SaveScheduleParams<'_>,
    ) -> ServiceResult<TabularRefreshSchedule> {
        let now = self.clock.now();
        authorize_tabular_refresh(
            self.authorization.as_ref(),
            principal,
            params.project_id,
            now,
        )
        .await?;
        let profile = self.directory.resolve(
            &principal.tenant_id,
            params.project_id,
            &principal.id,
            params.profile_id,
        )?;
        if self
            .repository
            .project_head(&principal.tenant_id, params.project_id)
            .await?
            .is_none()
        {
            return Err(ServiceError::not_found("Project", params.project_id));
        }
        let schedule = TabularRefreshSchedule {
            tenant_id: principal.tenant_id.clone(),
            id: uuid_v5_url(&format!(
                "{}:{}:{}",
                principal.tenant_id, params.project_id, params.profile_id
            )),
            project_id: params.project_id.to_owned(),
            profile_id: params.profile_id.to_owned(),
            expected_source_id: profile.source_id()?,
            principal_id: principal.id.clone(),
            generation: Uuid::new_v4().simple().to_string(),
            interval_seconds: params.interval_seconds,
            missed_run_policy: params.missed_run_policy,
            max_attempts: params.max_attempts,
            next_due_at: params.next_due_at.unwrap_or(now),
            enabled: params.enabled,
            last_success_at: None,
            last_success_run_id: None,
            last_success_version_id: None,
            last_success_rows: None,
            last_failure_at: None,
            last_failure_code: None,
            last_failure_message: None,
            created_at: now,
        };
        schedule.validate()?;
        self.repository.upsert_schedule(&schedule).await?;
        Ok(schedule)
    }

    pub async fn get(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<TabularRefreshSchedule>> {
        self.repository.get_schedule(tenant_id, schedule_id).await
    }

    pub async fn list(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        self.repository
            .list_schedules(tenant_id, project_id, 50)
            .await
    }

    pub async fn cancel(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        now: Option<DateTime<Utc>>,
    ) -> ServiceResult<Option<TabularRefreshSchedule>> {
        let moment = now.unwrap_or_else(|| self.clock.now());
        let Some(mut schedule) = self.repository.get_schedule(tenant_id, schedule_id).await? else {
            return Ok(None);
        };
        while schedule.enabled {
            let new_gen = Uuid::new_v4().simple().to_string();
            if self
                .repository
                .disable_schedule(tenant_id, schedule_id, &schedule.generation, &new_gen)
                .await?
            {
                break;
            }
            match self.repository.get_schedule(tenant_id, schedule_id).await? {
                Some(refreshed) => schedule = refreshed,
                None => return Ok(None),
            }
        }
        let runs = self
            .repository
            .list_runs(tenant_id, Some(schedule_id), 200)
            .await?;
        for run in runs {
            if matches!(
                run.status,
                TabularRefreshRunStatus::Pending | TabularRefreshRunStatus::Running
            ) {
                let _ = self
                    .repository
                    .cancel_run(tenant_id, &run.id, moment)
                    .await?;
            }
        }
        self.repository.get_schedule(tenant_id, schedule_id).await
    }

    pub async fn enqueue_due(
        &self,
        tenant_id: &str,
        as_of: Option<DateTime<Utc>>,
        limit: usize,
    ) -> ServiceResult<Vec<String>> {
        let now = as_of.unwrap_or_else(|| self.clock.now());
        let mut created = Vec::new();
        for schedule in self.repository.due_schedules(tenant_id, now, limit).await? {
            let plan = plan_refresh_tick(
                schedule.next_due_at,
                schedule.interval_seconds,
                schedule.missed_run_policy,
                now,
            )?;
            let run = TabularRefreshRun {
                tenant_id: tenant_id.to_owned(),
                id: refresh_run_id(tenant_id, &schedule.id, plan.slot),
                schedule_id: schedule.id.clone(),
                project_id: schedule.project_id.clone(),
                profile_id: schedule.profile_id.clone(),
                generation: schedule.generation.clone(),
                scheduled_for: plan.slot,
                status: if plan.skip {
                    TabularRefreshRunStatus::Skipped
                } else {
                    TabularRefreshRunStatus::Pending
                },
                attempt: 0,
                max_attempts: schedule.max_attempts,
                next_attempt_at: now,
                cancel_requested: false,
                draft_version_id: None,
                source_rows: None,
                error_code: plan.skip.then(|| "MISSED_WINDOW_SKIPPED".into()),
                error_message: plan
                    .skip
                    .then(|| "Missed cadence window skipped by policy.".into()),
                created_at: now,
                started_at: None,
                finished_at: plan.skip.then_some(now),
            };
            let outcome = match self.repository.insert_run(&run).await {
                Ok(outcome) => outcome,
                Err(err) => {
                    tracing::error!(
                        tenant_id = %tenant_id,
                        schedule_id = %schedule.id,
                        run_id = %run.id,
                        code = %err.code,
                        correlation_id = %err.correlation_id,
                        "tabular_refresh_enqueue_failed"
                    );
                    continue;
                }
            };
            if outcome == InsertRunOutcome::Coalesced {
                continue;
            }
            self.repository
                .advance_next_due(
                    tenant_id,
                    &schedule.id,
                    plan.next_due_at,
                    &schedule.generation,
                    schedule.next_due_at,
                )
                .await?;
            if outcome == InsertRunOutcome::Inserted && !plan.skip {
                created.push(run.id);
            }
        }
        Ok(created)
    }
}

struct RefreshAuthorizeGuard {
    repository: Arc<dyn TabularRefreshRepository>,
    directory: Arc<dyn SourceDirectory>,
    authorization: Arc<dyn Authorizer>,
    principal_resolver: Arc<dyn PrincipalResolver>,
    clock: Arc<dyn Clock>,
    tenant_id: String,
    project_id: String,
    principal_id: String,
    profile_id: String,
    expected_source_id: String,
    run_id: String,
    lease_token: String,
    lock_lease: bool,
}

#[async_trait]
impl AuthorizeGuard for RefreshAuthorizeGuard {
    async fn authorize(&self) -> ServiceResult<()> {
        let current = self
            .principal_resolver
            .resolve(&self.tenant_id, &self.principal_id)
            .await?;
        authorize_tabular_refresh(
            self.authorization.as_ref(),
            &current,
            &self.project_id,
            self.clock.now(),
        )
        .await?;
        let current_profile = self.directory.resolve(
            &self.tenant_id,
            &self.project_id,
            &current.id,
            &self.profile_id,
        )?;
        if current_profile.source_id()? != self.expected_source_id {
            return Err(ServiceError::new(
                "Configured source identity changed during refresh.",
                403,
                "ACCESS_DENIED",
            ));
        }
        let (inactive, _) = self
            .repository
            .lease_state(
                &self.tenant_id,
                &self.run_id,
                &self.lease_token,
                self.clock.now(),
                self.lock_lease,
            )
            .await?;
        if inactive {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        }
        Ok(())
    }
}

struct RefreshCancelGuard {
    repository: Arc<dyn TabularRefreshRepository>,
    clock: Arc<dyn Clock>,
    tenant_id: String,
    run_id: String,
    lease_token: String,
    lease_seconds: i64,
}

#[async_trait]
impl CancelGuard for RefreshCancelGuard {
    async fn is_cancelled(&self) -> bool {
        let moment = self.clock.now();
        let Ok((cancelled, expires_at)) = self
            .repository
            .lease_state(
                &self.tenant_id,
                &self.run_id,
                &self.lease_token,
                moment,
                false,
            )
            .await
        else {
            return true;
        };
        if cancelled {
            return true;
        }
        let Some(expires) = expires_at else {
            return true;
        };
        let remaining_secs = (expires - moment).num_milliseconds() as f64 / 1000.0;
        if remaining_secs <= (self.lease_seconds as f64) * (1.0 - HEARTBEAT_RENEW_THRESHOLD) {
            return !self
                .repository
                .heartbeat_run(
                    &self.tenant_id,
                    &self.run_id,
                    &self.lease_token,
                    moment,
                    self.lease_seconds,
                )
                .await
                .unwrap_or(false);
        }
        false
    }
}

struct AtomicRunFinalizer {
    run: TabularRefreshRun,
    lease_token: String,
}

#[async_trait]
impl ImportFinalizer for AtomicRunFinalizer {
    async fn finalize(
        &self,
        tx: &TenantTransaction,
        version: &Version,
        source_rows: Option<usize>,
    ) -> ServiceResult<()> {
        PgTabularRefreshRepository::finalize_import(
            tx,
            &self.run,
            &self.lease_token,
            version,
            source_rows,
        )
        .await
    }
}

pub struct TabularRefreshRunner {
    repository: Arc<dyn TabularRefreshRepository>,
    directory: Arc<dyn SourceDirectory>,
    authorization: Arc<dyn Authorizer>,
    principal_resolver: Arc<dyn PrincipalResolver>,
    importer: Arc<dyn TabularImportExecutor>,
    atomic_import: bool,
    lease_seconds: i64,
    clock: Arc<dyn Clock>,
}

impl TabularRefreshRunner {
    pub fn new(
        repository: Arc<dyn TabularRefreshRepository>,
        directory: Arc<dyn SourceDirectory>,
        authorization: Arc<dyn Authorizer>,
        principal_resolver: Arc<dyn PrincipalResolver>,
        importer: Arc<dyn TabularImportExecutor>,
        atomic_import: bool,
    ) -> Self {
        Self {
            repository,
            directory,
            authorization,
            principal_resolver,
            importer,
            atomic_import,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            clock: Arc::new(SystemClock),
        }
    }

    pub fn with_lease_seconds(mut self, lease_seconds: i64) -> Self {
        self.lease_seconds = lease_seconds;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub async fn run_once(&self, tenant_id: &str) -> ServiceResult<Option<TabularRefreshRun>> {
        let Some((run, token)) = self
            .repository
            .claim_run(tenant_id, self.clock.now(), self.lease_seconds)
            .await?
        else {
            return Ok(None);
        };
        if let Err(err) = self.execute(tenant_id, &run, &token).await {
            tracing::error!(
                tenant_id = %tenant_id,
                run_id = %run.id,
                code = %err.code,
                "tabular_refresh_run_failed"
            );
        }
        self.repository.get_run(tenant_id, &run.id).await
    }

    async fn fail(
        &self,
        tenant_id: &str,
        run: &TabularRefreshRun,
        token: &str,
        failure: RunFailure<'_>,
    ) {
        if self
            .repository
            .cancel_claimed_run(tenant_id, &run.id, token, failure.now)
            .await
            .unwrap_or(false)
        {
            return;
        }
        let code = failure.code;
        match self
            .repository
            .fail_run(tenant_id, &run.id, token, failure)
            .await
        {
            Ok(true) => {}
            _ => {
                tracing::warn!(
                    tenant_id = %tenant_id,
                    run_id = %run.id,
                    code = %code,
                    "tabular_refresh_lease_lost"
                );
            }
        }
    }

    async fn execute(
        &self,
        tenant_id: &str,
        run: &TabularRefreshRun,
        token: &str,
    ) -> ServiceResult<()> {
        let now = self.clock.now();
        let Some(schedule) = self
            .repository
            .get_schedule(tenant_id, &run.schedule_id)
            .await?
        else {
            let _ = self
                .repository
                .cancel_claimed_run(tenant_id, &run.id, token, now)
                .await?;
            return Ok(());
        };
        if !schedule.enabled || schedule.generation != run.generation {
            let _ = self
                .repository
                .cancel_claimed_run(tenant_id, &run.id, token, now)
                .await?;
            return Ok(());
        }

        let outcome = self
            .execute_inner(tenant_id, run, token, &schedule, now)
            .await;
        match outcome {
            Ok(Some(import)) => {
                if self.atomic_import {
                    return Ok(());
                }
                if import.version.id.is_empty() {
                    self.fail(
                        tenant_id,
                        run,
                        token,
                        RunFailure {
                            code: "TABULAR_REFRESH_INTERNAL",
                            message: "The import result did not expose a version identity.",
                            retryable: true,
                            now: self.clock.now(),
                        },
                    )
                    .await;
                    return Ok(());
                }
                let rows = import.source_rows.and_then(|n| i64::try_from(n).ok());
                let completed = self
                    .repository
                    .complete_run(
                        tenant_id,
                        &run.id,
                        token,
                        self.clock.now(),
                        &import.version.id,
                        rows,
                    )
                    .await?;
                if !completed {
                    tracing::warn!(
                        tenant_id = %tenant_id,
                        run_id = %run.id,
                        version_id = %import.version.id,
                        "tabular_refresh_commit_lease_lost"
                    );
                }
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(err) => {
                let moment = self.clock.now();
                if err.code == "TABULAR_BUDGET_EXCEEDED" {
                    let (cancelled, _) = self
                        .repository
                        .lease_state(tenant_id, &run.id, token, moment, false)
                        .await
                        .unwrap_or((true, None));
                    if cancelled {
                        let _ = self
                            .repository
                            .cancel_claimed_run(tenant_id, &run.id, token, moment)
                            .await;
                    } else {
                        self.fail(
                            tenant_id,
                            run,
                            token,
                            RunFailure {
                                code: "TABULAR_REFRESH_BUDGET",
                                message: "Source extraction exceeded its budgets.",
                                retryable: true,
                                now: moment,
                            },
                        )
                        .await;
                    }
                    return Ok(());
                }
                if err.code == "ACCESS_DENIED" {
                    self.fail(
                        tenant_id,
                        run,
                        token,
                        RunFailure {
                            code: &err.code,
                            message: &err.message,
                            retryable: false,
                            now: moment,
                        },
                    )
                    .await;
                    return Ok(());
                }
                if err.code == "BAD_REQUEST" {
                    self.fail(
                        tenant_id,
                        run,
                        token,
                        RunFailure {
                            code: "TABULAR_REFRESH_SOURCE_INVALID",
                            message: "Configured source schema or binding is invalid for refresh.",
                            retryable: false,
                            now: moment,
                        },
                    )
                    .await;
                    return Ok(());
                }
                let retryable = !NON_RETRYABLE_ERROR_CODES.contains(&err.code.as_str());
                self.fail(
                    tenant_id,
                    run,
                    token,
                    RunFailure {
                        code: &err.code,
                        message: &err.message,
                        retryable,
                        now: moment,
                    },
                )
                .await;
                Ok(())
            }
        }
    }

    async fn execute_inner(
        &self,
        tenant_id: &str,
        run: &TabularRefreshRun,
        token: &str,
        schedule: &TabularRefreshSchedule,
        now: DateTime<Utc>,
    ) -> ServiceResult<Option<crate::managed::traits::RefreshImportOutcome>> {
        let principal = self
            .principal_resolver
            .resolve(tenant_id, &schedule.principal_id)
            .await?;
        if principal.tenant_id != tenant_id || principal.id != schedule.principal_id {
            return Err(ServiceError::new(
                "Refresh identity does not match the schedule.",
                403,
                "ACCESS_DENIED",
            ));
        }
        authorize_tabular_refresh(
            self.authorization.as_ref(),
            &principal,
            &run.project_id,
            self.clock.now(),
        )
        .await?;
        let profile = self.directory.resolve(
            tenant_id,
            &run.project_id,
            &principal.id,
            &schedule.profile_id,
        )?;
        if profile.source_id()? != schedule.expected_source_id {
            self.fail(
                tenant_id,
                run,
                token,
                RunFailure {
                    code: "TABULAR_REFRESH_PROFILE_CHANGED",
                    message: "Configured source identity changed; review and recreate the schedule.",
                    retryable: false,
                    now,
                },
            )
            .await;
            return Ok(None);
        }
        let (inactive, expires_at) = self
            .repository
            .lease_state(
                tenant_id,
                &run.id,
                token,
                self.clock.now(),
                !self.atomic_import,
            )
            .await?;
        if inactive {
            return Err(crate::types::budget_error("Source extraction cancelled."));
        }
        if let Some(expires) = expires_at {
            let moment = self.clock.now();
            let remaining = (expires - moment).num_seconds() as f64;
            if remaining <= (self.lease_seconds as f64) * (1.0 - HEARTBEAT_RENEW_THRESHOLD) {
                let renewed = self
                    .repository
                    .heartbeat_run(tenant_id, &run.id, token, moment, self.lease_seconds)
                    .await?;
                if !renewed {
                    return Err(crate::types::budget_error("Source extraction cancelled."));
                }
            }
        }
        let idem_key = import_idempotency_key(&run.id)?;
        let Some(head) = self
            .repository
            .import_base(tenant_id, &run.project_id, &idem_key)
            .await?
        else {
            self.fail(
                tenant_id,
                run,
                token,
                RunFailure {
                    code: "TABULAR_REFRESH_NO_PROJECT_HEAD",
                    message: "Project has no version head to refresh from.",
                    retryable: false,
                    now,
                },
            )
            .await;
            return Ok(None);
        };

        let authorize: Arc<dyn AuthorizeGuard> = Arc::new(RefreshAuthorizeGuard {
            repository: Arc::clone(&self.repository),
            directory: Arc::clone(&self.directory),
            authorization: Arc::clone(&self.authorization),
            principal_resolver: Arc::clone(&self.principal_resolver),
            clock: Arc::clone(&self.clock),
            tenant_id: tenant_id.to_owned(),
            project_id: run.project_id.clone(),
            principal_id: schedule.principal_id.clone(),
            profile_id: schedule.profile_id.clone(),
            expected_source_id: schedule.expected_source_id.clone(),
            run_id: run.id.clone(),
            lease_token: token.to_owned(),
            lock_lease: !self.atomic_import,
        });
        let cancel: Arc<dyn CancelGuard> = Arc::new(RefreshCancelGuard {
            repository: Arc::clone(&self.repository),
            clock: Arc::clone(&self.clock),
            tenant_id: tenant_id.to_owned(),
            run_id: run.id.clone(),
            lease_token: token.to_owned(),
            lease_seconds: self.lease_seconds,
        });
        let finalizer: Option<Arc<dyn ImportFinalizer>> = self.atomic_import.then(|| {
            Arc::new(AtomicRunFinalizer {
                run: run.clone(),
                lease_token: token.to_owned(),
            }) as Arc<dyn ImportFinalizer>
        });

        let result = self
            .importer
            .execute_import(RefreshImportCall {
                tenant_id: tenant_id.to_owned(),
                project_id: run.project_id.clone(),
                profile_id: schedule.profile_id.clone(),
                mode: "refresh".into(),
                principal_id: schedule.principal_id.clone(),
                base_version: head.0,
                base_checksum: head.1,
                idempotency_key: idem_key,
                authorize,
                cancel,
                finalizer,
            })
            .await?;

        Ok(Some(result))
    }
}

pub struct TabularRefreshService {
    pub repository: Arc<dyn TabularRefreshRepository>,
    pub scheduler: TabularRefreshScheduler,
    pub runner: TabularRefreshRunner,
}

impl TabularRefreshService {
    pub fn new(
        repository: Arc<dyn TabularRefreshRepository>,
        directory: Arc<dyn SourceDirectory>,
        authorization: Arc<dyn Authorizer>,
        principal_resolver: Arc<dyn PrincipalResolver>,
        importer: Arc<dyn TabularImportExecutor>,
        atomic_import: bool,
    ) -> Self {
        let scheduler = TabularRefreshScheduler::new(
            Arc::clone(&repository),
            Arc::clone(&directory),
            Arc::clone(&authorization),
        );
        let runner = TabularRefreshRunner::new(
            Arc::clone(&repository),
            directory,
            authorization,
            principal_resolver,
            importer,
            atomic_import,
        );
        Self {
            repository,
            scheduler,
            runner,
        }
    }
}

pub struct TabularRefreshPoller {
    service: Arc<TabularRefreshService>,
    runs_per_poll: usize,
    enqueue_limit: usize,
}

impl TabularRefreshPoller {
    pub fn new(
        service: Arc<TabularRefreshService>,
        runs_per_poll: usize,
        enqueue_limit: usize,
    ) -> ServiceResult<Self> {
        if !(1..=5).contains(&runs_per_poll) {
            return Err(ServiceError::bad_request(
                "runs_per_poll must stay within 1..5",
            ));
        }
        if !(1..=100).contains(&enqueue_limit) {
            return Err(ServiceError::bad_request(
                "enqueue_limit must stay within 1..100",
            ));
        }
        Ok(Self {
            service,
            runs_per_poll,
            enqueue_limit,
        })
    }

    pub async fn poll(&self, tenant_id: &str) -> (usize, usize) {
        let enqueued = match self
            .service
            .scheduler
            .enqueue_due(tenant_id, None, self.enqueue_limit)
            .await
        {
            Ok(ids) => ids.len(),
            Err(err) => {
                tracing::error!(
                    tenant_id = %tenant_id,
                    code = %err.code,
                    "tabular_refresh_tick_failed"
                );
                0
            }
        };
        let mut executed = 0usize;
        while executed < self.runs_per_poll {
            match self.service.runner.run_once(tenant_id).await {
                Ok(Some(_)) => executed += 1,
                Ok(None) => break,
                Err(err) => {
                    tracing::error!(
                        tenant_id = %tenant_id,
                        code = %err.code,
                        "tabular_refresh_poll_failed"
                    );
                    break;
                }
            }
        }
        if enqueued > 0 || executed > 0 {
            tracing::info!(
                tenant_id = %tenant_id,
                enqueued,
                executed,
                "tabular_refresh_poll"
            );
        }
        (enqueued, executed)
    }
}
