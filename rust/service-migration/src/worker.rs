use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dataviz_service_core::external_source::EntitySource;
use dataviz_service_core::{Job, ServiceError, ServiceResult};
use serde_json::{Map, Value};
use tempfile::TempDir;
use tokio::sync::{Notify, oneshot};

use crate::dataset::Datasets;
use crate::errors::{JobFailure, is_unexpected};

pub const DEFAULT_LEASE_SECONDS: u32 = 300;
pub const DEFAULT_HEARTBEAT_SECONDS: u32 = 30;

#[derive(Debug, Clone)]
pub struct VersionMaterialization {
    pub render_plan: Value,
    pub runtime_results: Value,
    pub datasets: Datasets,
    pub semantic_model: Value,
    pub presentation_ir: Value,
    pub interaction_ir: Value,
    pub credential_scan: Value,
    pub sources: Vec<EntitySource>,
    pub dataset_files: Arc<TempDir>,
}

#[derive(Debug, Clone)]
pub struct VersionJobCompletion {
    pub images: std::collections::BTreeMap<String, Vec<u8>>,
    pub result: Value,
    pub materialization: VersionMaterialization,
}

#[async_trait]
pub trait EnterpriseRefreshCommit: Send + Sync {
    async fn commit(&self, lease_token: &str) -> ServiceResult<bool>;
}

pub enum JobCompletion {
    Result(Value),
    Version(Box<VersionJobCompletion>),
    EnterpriseRefresh(Box<dyn EnterpriseRefreshCommit>),
}

#[async_trait]
pub trait CheckpointWriter: Send + Sync {
    async fn checkpoint(&self, payload: Value) -> Result<(), JobFailure>;
}

#[async_trait]
pub trait JobHandler: Send + Sync {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure>;
}

#[async_trait]
pub trait DurableJobStore: Send + Sync {
    async fn recover_expired_jobs(&self, tenant_id: &str) -> ServiceResult<(u64, u64)>;

    async fn claim_job(
        &self,
        tenant_id: &str,
        lease_seconds: u32,
    ) -> ServiceResult<Option<(Job, String)>>;

    async fn get_job_input(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Map<String, Value>>;

    async fn get_job_checkpoint(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Option<Value>>;

    async fn heartbeat_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        lease_seconds: u32,
    ) -> ServiceResult<bool>;

    async fn checkpoint_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        checkpoint: &Value,
    ) -> ServiceResult<bool>;

    async fn complete_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        result: &Value,
    ) -> ServiceResult<bool>;

    async fn complete_version_job(
        &self,
        job: &Job,
        lease_token: &str,
        completion: &VersionJobCompletion,
    ) -> ServiceResult<bool>;

    async fn fail_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        error_code: &str,
        error_message: &str,
        retryable: bool,
    ) -> ServiceResult<bool>;
}

#[derive(Default)]
struct Lease {
    lost: AtomicBool,
    ended: Notify,
}

impl Lease {
    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    fn end(&self) {
        self.lost.store(true, Ordering::SeqCst);
        self.ended.notify_one();
    }
}

struct LeasedCheckpoint<'a> {
    store: &'a dyn DurableJobStore,
    job: &'a Job,
    token: &'a str,
    lease: &'a Lease,
}

#[async_trait]
impl CheckpointWriter for LeasedCheckpoint<'_> {
    async fn checkpoint(&self, payload: Value) -> Result<(), JobFailure> {
        if !self.lease.is_lost()
            && self
                .store
                .checkpoint_job(&self.job.tenant_id, &self.job.id, self.token, &payload)
                .await?
        {
            return Ok(());
        }
        self.lease.end();
        Err(JobFailure::LeaseLost(
            "Job lease was lost while checkpointing",
        ))
    }
}

fn report_expired_jobs((_, failed): (u64, u64), report: impl FnOnce(u64)) {
    if failed > 0 {
        report(failed);
    }
}

#[test]
fn only_expired_final_attempts_raise_an_alert() {
    let mut counts = Vec::new();
    for recovered in [(0, 0), (3, 0), (3, 2)] {
        report_expired_jobs(recovered, |failed| counts.push(failed));
    }
    assert_eq!(counts, [2]);
}

pub struct ProductionWorker {
    store: Arc<dyn DurableJobStore>,
    handler: Arc<dyn JobHandler>,
    lease_seconds: u32,
    heartbeat_seconds: u32,
    maintenance_pause: Duration,
    maintenance_wait: Duration,
}

impl ProductionWorker {
    pub fn new(
        store: Arc<dyn DurableJobStore>,
        handler: Arc<dyn JobHandler>,
        lease_seconds: u32,
        heartbeat_seconds: u32,
    ) -> Result<Self, String> {
        if heartbeat_seconds == 0 || heartbeat_seconds >= lease_seconds {
            return Err("heartbeat_seconds must be within the lease interval".into());
        }
        Ok(Self {
            store,
            handler,
            lease_seconds,
            heartbeat_seconds,
            maintenance_pause: Duration::from_secs(5),
            maintenance_wait: Duration::from_secs(600),
        })
    }

    pub fn with_maintenance_wait(mut self, pause: Duration, wait: Duration) -> Self {
        self.maintenance_pause = pause;
        self.maintenance_wait = wait;
        self
    }

    pub async fn run_once(&self, tenant_id: &str) -> Result<Option<Job>, JobFailure> {
        report_expired_jobs(
            self.store.recover_expired_jobs(tenant_id).await?,
            |failed| {
                tracing::error!(failed, "job_retry_budget_exhausted");
            },
        );
        let Some((job, token)) = self.store.claim_job(tenant_id, self.lease_seconds).await? else {
            return Ok(None);
        };
        let lease = Arc::new(Lease::default());
        let (stop, stopped) = oneshot::channel();
        let mut heartbeat = tokio::spawn(heartbeat(
            Arc::clone(&self.store),
            job.clone(),
            token.clone(),
            self.lease_seconds,
            self.heartbeat_seconds,
            Arc::clone(&lease),
            stopped,
        ));
        let outcome = catch_panic(self.execute(tenant_id, &job, &token, &lease)).await;
        let settled = match outcome {
            Ok(()) => Ok(()),
            Err(failure) => self.settle_failure(tenant_id, &job, &token, failure).await,
        };
        drop(stop);
        let grace = Duration::from_secs(u64::from(self.heartbeat_seconds) + 1);
        if tokio::time::timeout(grace, &mut heartbeat).await.is_err() {
            heartbeat.abort();
        }
        settled.map(|()| Some(job))
    }

    async fn execute(
        &self,
        tenant_id: &str,
        job: &Job,
        token: &str,
        lease: &Lease,
    ) -> Result<(), JobFailure> {
        let input = self.store.get_job_input(tenant_id, &job.id).await?;
        let resume = self.store.get_job_checkpoint(tenant_id, &job.id).await?;
        let checkpoint = LeasedCheckpoint {
            store: self.store.as_ref(),
            job,
            token,
            lease,
        };
        let completion = tokio::select! {
            biased;
            completion = self.handler.handle(job, &input, &checkpoint, resume.as_ref()) => completion?,
            () = lease.ended.notified() => {
                return Err(JobFailure::LeaseLost("Job lease was lost while running"));
            }
        };
        let lost = JobFailure::LeaseLost("Job lease was lost before completion");
        if lease.is_lost() {
            return Err(lost);
        }
        let completed = match &completion {
            JobCompletion::EnterpriseRefresh(refresh) => refresh.commit(token).await?,
            JobCompletion::Version(version) => {
                self.complete_version(job, token, lease, version).await?
            }
            JobCompletion::Result(result) => {
                self.store
                    .complete_job(tenant_id, &job.id, token, result)
                    .await?
            }
        };
        if completed { Ok(()) } else { Err(lost) }
    }

    async fn complete_version(
        &self,
        job: &Job,
        token: &str,
        lease: &Lease,
        version: &VersionJobCompletion,
    ) -> ServiceResult<bool> {
        let started = Instant::now();
        loop {
            match self.store.complete_version_job(job, token, version).await {
                Err(error)
                    if error.is_dataset_maintenance()
                        && started.elapsed() < self.maintenance_wait => {}
                outcome => return outcome,
            }
            tracing::info!(tenant = %job.tenant_id, job = %job.id, "job_waiting_for_maintenance");
            tokio::select! {
                () = lease.ended.notified() => return Ok(false),
                () = tokio::time::sleep(self.maintenance_pause) => {}
            }
        }
    }

    async fn settle_failure(
        &self,
        tenant_id: &str,
        job: &Job,
        token: &str,
        failure: JobFailure,
    ) -> Result<(), JobFailure> {
        let error = match failure {
            JobFailure::LeaseLost(message) => {
                tracing::warn!(tenant = tenant_id, job = %job.id, "job_lease_lost");
                return Err(JobFailure::LeaseLost(message));
            }
            JobFailure::Service(error) => error,
        };
        let unexpected = is_unexpected(&error);
        if unexpected {
            tracing::error!(
                tenant = tenant_id,
                job = %job.id,
                correlation_id = %error.correlation_id,
                "job_failed"
            );
        } else if error.status >= 500 {
            tracing::error!(
                tenant = tenant_id,
                job = %job.id,
                job_type = %job.job_type,
                error_code = %error.code,
                status = error.status,
                "job_failed_sanitized"
            );
        } else {
            tracing::warn!(
                tenant = tenant_id,
                job = %job.id,
                job_type = %job.job_type,
                error_code = %error.code,
                status = error.status,
                "job_failed_sanitized"
            );
        }
        let (code, message): (&str, &str) = if unexpected {
            ("INTERNAL_JOB_ERROR", "The job failed unexpectedly.")
        } else {
            (&error.code, &error.message)
        };
        let retryable = unexpected || error.is_dataset_maintenance();
        if !self
            .store
            .fail_job(tenant_id, &job.id, token, code, message, retryable)
            .await?
        {
            return Err(JobFailure::LeaseLost(
                "Job lease was lost while recording failure",
            ));
        }
        Ok(())
    }
}

async fn heartbeat(
    store: Arc<dyn DurableJobStore>,
    job: Job,
    token: String,
    lease_seconds: u32,
    heartbeat_seconds: u32,
    lease: Arc<Lease>,
    mut stopped: oneshot::Receiver<()>,
) {
    let interval = Duration::from_secs(u64::from(heartbeat_seconds));
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => return,
            () = tokio::time::sleep(interval) => {}
        }
        match store
            .heartbeat_job(&job.tenant_id, &job.id, &token, lease_seconds)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                lease.end();
                return;
            }
            Err(error) => tracing::warn!(
                tenant = %job.tenant_id,
                job = %job.id,
                error_code = %error.code,
                "job_heartbeat_failed"
            ),
        }
    }
}

async fn catch_panic<F>(future: F) -> Result<(), JobFailure>
where
    F: Future<Output = Result<(), JobFailure>>,
{
    let mut future = pin!(future);
    std::future::poll_fn(move |context| {
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context))) {
            Ok(polled) => polled,
            Err(_) => Poll::Ready(Err(ServiceError::internal("job handler panicked").into())),
        }
    })
    .await
}
