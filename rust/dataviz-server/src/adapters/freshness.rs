use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Job, Principal, ServiceResult, SharedObjects, Version};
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
        version: &Version,
        datasources: &[String],
    ) {
        self.record(
            tenant_id,
            project_id,
            &version.id,
            datasources,
            version.created_at,
        )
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
        let observed_at = Utc::now();
        let completed = self
            .jobs
            .complete_version_job(job, lease_token, completion)
            .await?;
        let datasources: Vec<String> = completion
            .materialization
            .datasets
            .keys()
            .cloned()
            .collect();
        if !completed || datasources.is_empty() {
            return Ok(completed);
        }
        match self.store.get_job(&job.tenant_id, &job.id).await {
            Ok(stored) => {
                self.freshness
                    .record(
                        &stored.tenant_id,
                        &stored.project_id,
                        &stored.version_id,
                        &datasources,
                        observed_at,
                    )
                    .await;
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
