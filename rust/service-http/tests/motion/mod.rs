use super::*;
use tokio::sync::Notify;

#[derive(Default)]
struct Studio {
    claiming: Notify,
    persisted: Notify,
    released: Notify,
}

fn snapshot() -> Value {
    json!({"snapshot_id": "s1", "project_id": "p1", "tenant_id": "tenant-alpha"})
}

#[async_trait]
impl AnalysisService for Studio {
    async fn run(&self, _: &Principal, _: &str, _: Value, _: Option<&str>) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn replay(&self, _: &Principal, _: &str, _: &str) -> ServiceResult<Value> {
        dataviz_service_core::write_receipt::before_external_write().await?;
        Ok(json!({"snapshot_id":"s2"}))
    }
    async fn get_snapshot(&self, _: &Principal, _: &str, _: &str) -> ServiceResult<Value> {
        Ok(snapshot())
    }
    async fn authorize(&self, principal: &Principal, project: &str) -> ServiceResult<ResourceRef> {
        Ok(ResourceRef::project(principal, project))
    }
    async fn validate_snapshot(&self, _: &Principal, _: &Value) -> ServiceResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn write_receipts_cover_replay_without_requiring_keys_to_read_snapshots() {
    let (mut state, fake) = setup();
    state.analysis = Some(Arc::new(Studio::default()));
    let app = build_router(state);
    let path = "/api/projects/p1/analysis/s1";
    assert_eq!(get(&app, path, "reader").await.json(), snapshot());
    let replay = format!("{path}/replay");
    raw_send(&app, "POST", &replay, "reader", "", &[])
        .await
        .error(428, "IDEMPOTENCY_KEY_REQUIRED");
    let headers = [("idempotency-key", "replay-1")];
    raw_send(&app, "POST", &replay, "reader", "{}", &headers)
        .await
        .error(400, "INVALID_ANALYSIS_REQUEST");
    assert!(fake.receipts.lock().unwrap().is_empty());
    let perform = || raw_send(&app, "POST", &replay, "reader", "", &headers);
    assert_eq!(perform().await.json()["snapshot_id"], "s2");
    perform().await.error(409, "DUPLICATE_WRITE");
    assert_eq!(fake.receipts.lock().unwrap().len(), 1);
}

#[async_trait]
impl MotionWorker for Studio {
    fn snapshot_hash(&self, _: &Value) -> ServiceResult<String> {
        Ok("digest".into())
    }
    async fn get_snapshot(&self, _: &str, _: &Principal) -> ServiceResult<Value> {
        Ok(snapshot())
    }
    async fn metadata(&self, job: &str, principal: &Principal) -> ServiceResult<Value> {
        Ok(
            json!({"job_id": job, "principal_id": principal.id, "status": "prepared", "spec_hash": "h1"}),
        )
    }
    async fn get_spec(&self, _: &str, _: &Principal) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn get_output(&self, _: &str, _: &Principal) -> ServiceResult<Body> {
        Ok(Body::empty())
    }
    async fn get_captions(&self, _: &str, _: &Principal) -> ServiceResult<Body> {
        Ok(Body::empty())
    }
    async fn prepare(&self, _: Value, _: Value, _: &Principal) -> ServiceResult<String> {
        Ok("m1".into())
    }
    async fn retry(&self, job: &str, _: &Principal) -> ServiceResult<String> {
        Ok(job.into())
    }
    async fn cancel(&self, _: &str, _: &Principal) -> ServiceResult<()> {
        Ok(())
    }
    async fn claim(&self, _: &str, _: &Principal) -> ServiceResult<()> {
        self.claiming.notify_one();
        self.persisted.notified().await;
        Ok(())
    }
    async fn release_claim(&self, _: &str, _: &Principal) -> ServiceResult<()> {
        self.released.notify_one();
        Ok(())
    }
    async fn execute(&self, _: &str, _: bool, _: &Principal, _: &str) -> ServiceResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_client_that_leaves_during_the_claim_does_not_strand_the_render() {
    let studio = Arc::new(Studio::default());
    let (mut state, _) = setup();
    state.analysis = Some(studio.clone());
    state.motion_worker = Some(studio.clone());
    let app = build_router(state);
    let render = "/api/projects/p1/motion/m1/render";
    tokio::select! {
        reply = post(&app, render, "writer", json!({"spec_hash": "h1"})) => {
            panic!("answered {} before the claim ended", reply.status)
        }
        () = studio.claiming.notified() => {}
    }
    studio.persisted.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        studio.released.notified(),
    )
    .await
    .expect("the claimed render must run and be released");
}
