use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, Bytes};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use dataviz_service_http::MotionWorker as HttpMotionWorker;
use dataviz_service_insight::{AnalysisService, AnalysisSnapshot as InsightAnalysisSnapshot};
use dataviz_service_motion::{
    AnalysisSnapshot as MotionSnapshot, MotionSpec, MotionWorker, MotionWorkerOptions,
    RenderApproval, SnapshotAuthorizer, snapshot_hash as motion_snapshot_hash,
};
use futures_util::stream;
use serde_json::Value;
use tokio::io::AsyncReadExt;

const CHUNK_SIZE: usize = 64 * 1024;

tokio::task_local! {
    static CALLER: Principal;
    static APPROVAL: String;
}

fn io_error(error: std::io::Error) -> ServiceError {
    if error.kind() == std::io::ErrorKind::NotFound {
        ServiceError::new("Motion artifact is unavailable.", 404, "RESOURCE_NOT_FOUND")
    } else {
        ServiceError::new("Motion artifact could not be read.", 503, "IO_ERROR")
    }
}

pub struct AnalysisSnapshotAuthorizer {
    analysis: Arc<AnalysisService>,
}

impl AnalysisSnapshotAuthorizer {
    pub fn new(analysis: Arc<AnalysisService>) -> Self {
        Self { analysis }
    }
}

#[async_trait]
impl SnapshotAuthorizer for AnalysisSnapshotAuthorizer {
    async fn authorize(&self, snapshot: &MotionSnapshot) -> bool {
        let Ok(principal) = CALLER.try_with(Clone::clone) else {
            return false;
        };
        let Ok(parsed) = serde_json::from_value::<InsightAnalysisSnapshot>(snapshot.to_value())
        else {
            return false;
        };
        if self
            .analysis
            .validate_snapshot(&principal, &parsed)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(stored) = self
            .analysis
            .get_snapshot(&principal, &snapshot.project_id, &snapshot.snapshot_id)
            .await
        else {
            return false;
        };
        let Ok(stored_value) = serde_json::to_value(&stored) else {
            return false;
        };
        let Ok(stored_motion) = MotionSnapshot::from_value(&stored_value) else {
            return false;
        };
        motion_snapshot_hash(&stored_motion) == motion_snapshot_hash(snapshot)
    }
}

pub struct ScopedRenderApproval;

#[async_trait]
impl RenderApproval for ScopedRenderApproval {
    async fn approve_render(&self, job_id: &str) -> bool {
        APPROVAL
            .try_with(|approved| approved == job_id)
            .unwrap_or(false)
    }
}

pub async fn with_caller<F, T>(principal: Principal, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    CALLER.scope(principal, future).await
}

pub async fn with_approval<F, T>(job_id: String, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    APPROVAL.scope(job_id, future).await
}

pub struct MotionWorkerAdapter {
    worker: Arc<MotionWorker>,
}

impl MotionWorkerAdapter {
    pub async fn new(
        root: PathBuf,
        font_file: PathBuf,
        font_family: String,
        cargo_lock: Option<PathBuf>,
        analysis: Arc<AnalysisService>,
    ) -> ServiceResult<Self> {
        let options = MotionWorkerOptions {
            root,
            font_file,
            font_family,
            cargo_lock,
            ..MotionWorkerOptions::default()
        };
        let authorize: Arc<dyn SnapshotAuthorizer> =
            Arc::new(AnalysisSnapshotAuthorizer::new(analysis));
        let approve: Arc<dyn RenderApproval> = Arc::new(ScopedRenderApproval);
        let worker = MotionWorker::new(options, authorize, approve).await?;
        Ok(Self {
            worker: Arc::new(worker),
        })
    }

    pub fn from_worker(worker: Arc<MotionWorker>) -> Self {
        Self { worker }
    }
}

async fn stream_file(path: PathBuf) -> ServiceResult<Body> {
    let file = tokio::fs::File::open(path).await.map_err(io_error)?;
    let chunks = stream::unfold(file, |mut file| async move {
        let mut buffer = vec![0u8; CHUNK_SIZE];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buffer)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    });
    Ok(Body::from_stream(chunks))
}

#[async_trait]
impl HttpMotionWorker for MotionWorkerAdapter {
    fn snapshot_hash(&self, snapshot: &Value) -> ServiceResult<String> {
        let parsed = MotionSnapshot::from_value(snapshot)?;
        Ok(motion_snapshot_hash(&parsed))
    }

    async fn get_snapshot(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let snapshot = worker.get_snapshot(&job).await?;
            Ok(snapshot.to_value())
        })
        .await
    }

    async fn metadata(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(
            principal.clone(),
            async move { worker.metadata(&job).await },
        )
        .await
    }

    async fn get_spec(&self, job_id: &str, principal: &Principal) -> ServiceResult<Value> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let spec = worker.get_spec(&job).await?;
            Ok(spec.to_value())
        })
        .await
    }

    async fn get_output(&self, job_id: &str, principal: &Principal) -> ServiceResult<Body> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let path = worker.get_output(&job).await?;
            stream_file(path).await
        })
        .await
    }

    async fn get_captions(&self, job_id: &str, principal: &Principal) -> ServiceResult<Body> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let path = worker.get_captions(&job).await?;
            let bytes = tokio::fs::read(path).await.map_err(io_error)?;
            Ok(Body::from(bytes))
        })
        .await
    }

    async fn prepare(
        &self,
        spec: Value,
        snapshot: Value,
        principal: &Principal,
    ) -> ServiceResult<String> {
        let worker = Arc::clone(&self.worker);
        let principal_id = principal.id.clone();
        with_caller(principal.clone(), async move {
            let spec = MotionSpec::from_value(&spec)?;
            let snapshot = MotionSnapshot::from_value(&snapshot)?;
            let prepared = worker
                .prepare(&spec, &snapshot, Some(&principal_id))
                .await?;
            Ok(prepared.job_id)
        })
        .await
    }

    async fn retry(&self, job_id: &str, principal: &Principal) -> ServiceResult<String> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let prepared = worker.retry(&job).await?;
            Ok(prepared.job_id)
        })
        .await
    }

    async fn cancel(&self, job_id: &str, principal: &Principal) -> ServiceResult<()> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            let _ = worker.cancel(&job).await?;
            Ok(())
        })
        .await
    }

    async fn claim(&self, job_id: &str, principal: &Principal) -> ServiceResult<()> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move { worker.claim(&job).await }).await
    }

    async fn release_claim(&self, job_id: &str, principal: &Principal) -> ServiceResult<()> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        with_caller(principal.clone(), async move {
            worker.release_claim(&job).await
        })
        .await
    }

    async fn execute(
        &self,
        job_id: &str,
        render: bool,
        principal: &Principal,
        approval: &str,
    ) -> ServiceResult<()> {
        let worker = Arc::clone(&self.worker);
        let job = job_id.to_owned();
        let approved = approval.to_owned();
        with_caller(principal.clone(), async move {
            with_approval(approved, async move {
                let _ = worker.execute(&job, render).await?;
                Ok(())
            })
            .await
        })
        .await
    }
}
