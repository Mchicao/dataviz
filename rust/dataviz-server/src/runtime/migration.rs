use super::*;
use crate::local_tables::to_parquet;
use chrono::{DateTime, TimeDelta, Utc};
use dataviz_service_core::Job;
use migration_api::dataset::Datasets;
use serde_json::Map;
use uuid::Uuid;

struct Pending<'a> {
    storage: &'a Storage,
    keys: Vec<String>,
}
impl Pending<'_> {
    fn register(&mut self, datasets: &Datasets) -> ServiceResult<Value> {
        let mut out = Map::new();
        let mut pending = self
            .storage
            .pending
            .lock()
            .map_err(|_| ServiceError::internal("Snapshot registry unavailable"))?;
        for (source, dataset) in datasets {
            let key = Uuid::new_v4().to_string();
            pending.insert(key.clone(), to_parquet(dataset)?);
            out.insert(source.clone(), json!({"pending_parquet":key}));
            self.keys.push(key);
        }
        Ok(Value::Object(out))
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.storage.pending.lock() {
            for key in &self.keys {
                pending.remove(key);
            }
        }
    }
}

#[async_trait]
impl migration_api::DurableJobStore for Runtime {
    async fn recover_expired_jobs(&self, t: &str) -> ServiceResult<(u64, u64)> {
        self.store.recover_expired_jobs(t).await
    }
    async fn claim_job(&self, t: &str, s: u32) -> ServiceResult<Option<(Job, String)>> {
        self.store.claim_job(t, s.into()).await
    }
    async fn get_job_input(&self, t: &str, j: &str) -> ServiceResult<Map<String, Value>> {
        self.store.get_job_input(t, j).await
    }
    async fn get_job_checkpoint(&self, t: &str, j: &str) -> ServiceResult<Option<Value>> {
        Ok(self
            .store
            .get_job_checkpoint(t, j)
            .await?
            .map(Value::Object))
    }
    async fn heartbeat_job(&self, t: &str, j: &str, token: &str, s: u32) -> ServiceResult<bool> {
        self.store.heartbeat_job(t, j, token, s.into()).await
    }
    async fn checkpoint_job(
        &self,
        t: &str,
        j: &str,
        token: &str,
        checkpoint: &Value,
    ) -> ServiceResult<bool> {
        self.store.checkpoint_job(t, j, token, checkpoint).await
    }
    async fn complete_job(
        &self,
        t: &str,
        j: &str,
        token: &str,
        result: &Value,
    ) -> ServiceResult<bool> {
        self.store.complete_job(t, j, token, result).await
    }
    async fn fail_job(
        &self,
        t: &str,
        j: &str,
        token: &str,
        code: &str,
        message: &str,
        retryable: bool,
    ) -> ServiceResult<bool> {
        self.store
            .fail_job(t, j, token, code, message, retryable)
            .await
    }
    async fn complete_version_job(
        &self,
        job: &Job,
        token: &str,
        completion: &migration_api::VersionJobCompletion,
    ) -> ServiceResult<bool> {
        let m = &completion.materialization;
        let images = &completion.images;
        let mut pending = Pending {
            storage: &self.bridge,
            keys: Vec::new(),
        };
        let datasets = pending.register(&m.datasets)?;
        let completion = st::VersionJobCompletion {
            job_id: job.id.clone(),
            lease_token: token.into(),
            project_id: job.project_id.clone(),
            version_id: job.version_id.clone(),
            result: completion.result.clone(),
            materialization: st::Materialization {
                render_plan: m.render_plan.clone(),
                runtime_results: Some(m.runtime_results.clone()),
                datasets: Some(datasets),
                semantic_model: Some(m.semantic_model.clone()),
                presentation_ir: Some(m.presentation_ir.clone()),
                interaction_ir: Some(m.interaction_ir.clone()),
                credential_scan: Some(m.credential_scan.clone()),
            },
            sources: m.sources.clone(),
        };
        self.store
            .complete_version_job_with_images(&job.tenant_id, &completion, images)
            .await
    }
}

#[async_trait]
impl migration_api::maintenance::MaintenanceStore for Runtime {
    async fn prune_terminal_jobs(
        &self,
        t: &str,
        older: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        Ok(self.store.prune_terminal_jobs(t, older, now).await? as u64)
    }
    async fn prune_settled_proposals(
        &self,
        t: &str,
        older: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        Ok(self.store.prune_settled_proposals(t, older, now).await? as u64)
    }
    async fn prune_api_usage(
        &self,
        t: &str,
        older: TimeDelta,
        now: DateTime<Utc>,
    ) -> ServiceResult<u64> {
        self.store.prune_api_usage(t, older, now).await
    }
    async fn collect_snapshot_garbage(&self, t: &str, now: DateTime<Utc>) -> ServiceResult<()> {
        self.store
            .collect_snapshot_garbage(t, now)
            .await
            .map(|_| ())
    }
}
