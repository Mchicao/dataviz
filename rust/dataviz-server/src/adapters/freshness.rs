use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Job, Principal, ServiceResult, SharedObjects};
use dataviz_service_insight::{ArtifactSourceObservations, SourceObservation};
use dataviz_service_migration::{DurableJobStore, VersionJobCompletion};
use dataviz_service_sources::SourceFreshness;
use dataviz_service_store::PostgresStore;
use serde_json::{Map, Value};

use crate::runtime::Runtime;

const RECORDER: &str = "dataviz://source-freshness";

fn recorder(tenant_id: &str, expires_at: DateTime<Utc>) -> Principal {
    Principal {
        id: RECORDER.to_owned(),
        tenant_id: tenant_id.to_owned(),
        issuer: RECORDER.to_owned(),
        audiences: BTreeSet::new(),
        scopes: BTreeSet::new(),
        roles: BTreeSet::new(),
        email: None,
        expires_at,
    }
}

pub struct SourceFreshnessAdapter {
    observations: ArtifactSourceObservations,
}

impl SourceFreshnessAdapter {
    pub async fn drain(
        &self,
        store: &PostgresStore,
        tenant: &str,
        version: Option<&str>,
    ) -> ServiceResult<()> {
        let tx = store.transaction(tenant).await?;
        let rows = tx
            .query(
                "WITH due AS (
                SELECT tenant_id,version_id,datasource,checked_at FROM pending_source_observations
                WHERE tenant_id=$1 AND retry_at<=now() AND ($2::text IS NULL OR version_id=$2)
                ORDER BY retry_at,checked_at LIMIT 100 FOR UPDATE SKIP LOCKED
             )
             UPDATE pending_source_observations o SET retry_at=now()+interval '1 minute'
             FROM due d JOIN versions v ON v.tenant_id=d.tenant_id AND v.id=d.version_id
             WHERE (o.tenant_id,o.version_id,o.datasource,o.checked_at) =
                   (d.tenant_id,d.version_id,d.datasource,d.checked_at)
             RETURNING v.project_id,o.version_id,o.datasource,o.checked_at",
                &[&tenant, &version],
            )
            .await?;
        tx.commit().await?;
        for row in rows {
            let project: &str = row.try_get(0)?;
            let version: &str = row.try_get(1)?;
            let source: &str = row.try_get(2)?;
            let checked = row.try_get(3)?;
            let observation = SourceObservation::materialized(version, source, checked);
            let principal = recorder(tenant, observation.valid_until);
            if let Err(error) = self
                .observations
                .record(&principal, project, &observation)
                .await
            {
                tracing::warn!(tenant_id=tenant, version_id=version, code=%error.code, "source_freshness_retry_pending");
                continue;
            }
            let tx = store.transaction(tenant).await?;
            tx.execute(
                "DELETE FROM pending_source_observations
                        WHERE tenant_id=$1 AND version_id=$2 AND datasource=$3 AND checked_at=$4",
                &[&tenant, &version, &source, &checked],
            )
            .await?;
            tx.commit().await?;
        }
        Ok(())
    }

    pub fn new(objects: SharedObjects) -> Self {
        Self {
            observations: ArtifactSourceObservations::new(objects),
        }
    }

    pub async fn record(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: &str,
        datasources: &[String],
        observed_at: DateTime<Utc>,
    ) {
        let checked_at = observed_at.min(Utc::now());
        for datasource in datasources {
            let observation = SourceObservation::materialized(version_id, datasource, checked_at);
            let principal = recorder(tenant_id, observation.valid_until);
            if let Err(error) = self
                .observations
                .record(&principal, project_id, &observation)
                .await
            {
                tracing::warn!(
                    tenant_id = %tenant_id,
                    version_id = %version_id,
                    code = %error.code,
                    "source_freshness_not_recorded"
                );
            }
        }
    }
}

#[async_trait]
impl SourceFreshness for SourceFreshnessAdapter {
    async fn materialized(
        &self,
        tenant_id: &str,
        project_id: &str,
        version_id: &str,
        checked_at: DateTime<Utc>,
        datasources: &[String],
    ) {
        self.record(tenant_id, project_id, version_id, datasources, checked_at)
            .await;
    }
}

pub struct FreshnessJobStore {
    jobs: Arc<dyn DurableJobStore>,
    store: Arc<PostgresStore>,
    freshness: SourceFreshnessAdapter,
}

impl FreshnessJobStore {
    pub fn new(runtime: Arc<Runtime>, objects: SharedObjects) -> Self {
        Self {
            store: runtime.store.clone(),
            jobs: runtime,
            freshness: SourceFreshnessAdapter::new(objects),
        }
    }
}

#[async_trait]
impl DurableJobStore for FreshnessJobStore {
    async fn recover_expired_jobs(&self, tenant_id: &str) -> ServiceResult<(u64, u64)> {
        self.jobs.recover_expired_jobs(tenant_id).await
    }

    async fn claim_job(
        &self,
        tenant_id: &str,
        lease_seconds: u32,
    ) -> ServiceResult<Option<(Job, String)>> {
        self.jobs.claim_job(tenant_id, lease_seconds).await
    }

    async fn get_job_input(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        self.jobs.get_job_input(tenant_id, job_id).await
    }

    async fn get_job_checkpoint(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Option<Value>> {
        self.jobs.get_job_checkpoint(tenant_id, job_id).await
    }

    async fn heartbeat_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        lease_seconds: u32,
    ) -> ServiceResult<bool> {
        self.jobs
            .heartbeat_job(tenant_id, job_id, lease_token, lease_seconds)
            .await
    }

    async fn checkpoint_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        checkpoint: &Value,
    ) -> ServiceResult<bool> {
        self.jobs
            .checkpoint_job(tenant_id, job_id, lease_token, checkpoint)
            .await
    }

    async fn complete_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        result: &Value,
    ) -> ServiceResult<bool> {
        self.jobs
            .complete_job(tenant_id, job_id, lease_token, result)
            .await
    }

    async fn complete_version_job(
        &self,
        job: &Job,
        lease_token: &str,
        completion: &VersionJobCompletion,
    ) -> ServiceResult<bool> {
        let completed = self
            .jobs
            .complete_version_job(job, lease_token, completion)
            .await?;
        if !completed || completion.materialization.datasets.is_empty() {
            return Ok(completed);
        }
        match self.store.get_job(&job.tenant_id, &job.id).await {
            Ok(stored) => {
                if let Err(error) = self
                    .freshness
                    .drain(&self.store, &stored.tenant_id, Some(&stored.version_id))
                    .await
                {
                    tracing::warn!(tenant_id=%job.tenant_id, code=%error.code, "source_freshness_retry_pending");
                }
            }
            Err(error) => tracing::warn!(
                tenant_id = %job.tenant_id,
                job_id = %job.id,
                code = %error.code,
                "source_freshness_not_recorded"
            ),
        }
        Ok(completed)
    }

    async fn fail_job(
        &self,
        tenant_id: &str,
        job_id: &str,
        lease_token: &str,
        error_code: &str,
        error_message: &str,
        retryable: bool,
    ) -> ServiceResult<bool> {
        self.jobs
            .fail_job(
                tenant_id,
                job_id,
                lease_token,
                error_code,
                error_message,
                retryable,
            )
            .await
    }
}
