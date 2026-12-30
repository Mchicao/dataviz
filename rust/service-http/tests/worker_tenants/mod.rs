use super::*;

const CODE: &str = "WORKER_TENANT_UNSERVED";
const SCHEDULES: &str = "/api/projects/p3/refresh-schedules";
const DATASET: &str = "/api/projects/p3/dataset-refresh-schedules";

fn unserved(reply: Reply) {
    assert_eq!(reply.status, 503);
    assert_eq!(
        reply.json(),
        json!({"error":CODE,"detail":"No worker is configured for this organization."})
    );
}

#[tokio::test]
async fn unserved_imports_require_authorization_and_never_consume_body_or_quota() {
    let (mut state, fake) = setup();
    state.worker_tenants = Some(vec!["tenant-beta".into()]);
    let staging = tempfile::tempdir().unwrap();
    let objects = Arc::new(MemoryObjects::default());
    state.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: staging.path().join("uploads"),
    });
    let app = build_router(state);
    let upload = "/api/projects/p1/uploads?name=sales.twb";
    let links = "/api/projects/p1/upload-links";
    assert_eq!(post(&app, SUBMIT, "", json!({})).await.status, 401);
    for path in [SUBMIT, upload, links] {
        post(&app, path, "reader", json!({}))
            .await
            .error(403, "ACCESS_DENIED");
        post(&app, &path.replace("/p1/", "/p2/"), "admin", json!({}))
            .await
            .error(403, "ACCESS_DENIED");
        let body = Body::from_stream(stream::poll_fn::<
            Result<axum::body::Bytes, std::io::Error>,
            _,
        >(|_| panic!("body was consumed")));
        unserved(send(&app, "POST", path, "admin", body, &[]).await);
    }
    for kind in ["tableau", "power_bi"] {
        let input = json!({"source_key":"tenant-alpha/uploads/p1/demo","source_name":"demo","source_kind":kind});
        unserved(post(&app, SUBMIT, "runner", input).await);
    }
    assert!(fake.quota.lock().unwrap().is_empty());
    assert!(fake.links.lock().unwrap().is_empty());
    assert_eq!(fake.writes.load(SeqCst), 0);
    assert!(objects.list("").await.unwrap().is_empty());
    assert!(!staging.path().join("uploads").exists());
    assert_eq!(get(&app, "/api/jobs/job-1", "reader").await.status, 200);
    assert_eq!(
        post(&app, "/api/jobs/job-1/cancel", "runner", json!({}))
            .await
            .json()["status"],
        "CANCELLED"
    );
}

#[tokio::test]
async fn inactive_tenants_are_denied_before_disclosing_worker_coverage() {
    let (mut state, fake) = setup();
    state.worker_tenants = Some(vec!["tenant-beta".into()]);
    *fake.tenant_failure.lock().unwrap() = Some(ServiceError::access_denied());
    post(&build_router(state), SUBMIT, "runner", json!({}))
        .await
        .error(403, "ACCESS_DENIED");
    assert!(fake.quota.lock().unwrap().is_empty());
}

#[tokio::test]
async fn served_imports_charge_once() {
    let (mut state, fake) = setup();
    state.worker_tenants = Some(vec!["tenant-alpha".into()]);
    let app = build_router(state);
    for path in [
        SUBMIT,
        "/api/projects/p1/uploads",
        "/api/projects/p1/upload-links",
    ] {
        post(&app, path, "reader", json!({}))
            .await
            .error(403, "ACCESS_DENIED");
    }
    assert!(fake.quota.lock().unwrap().is_empty());
    let body = json!({"source_key":"tenant-alpha/uploads/p1/demo.pbix","source_name":"demo.pbix","source_kind":"power_bi"});
    assert_eq!(post(&app, SUBMIT, "runner", body).await.status, 201);
    assert_eq!(*fake.quota.lock().unwrap(), vec![1]);
}

#[async_trait]
impl TabularRefreshService for Fake {
    async fn save(&self, _: &Principal, _: &str, payload: Value) -> ServiceResult<Value> {
        Ok(payload)
    }
    async fn list(&self, _: &str, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(vec![])
    }
    async fn get(&self, _: &str, _: &str) -> ServiceResult<Option<Value>> {
        Ok(None)
    }
    async fn cancel(&self, _: &str, _: &str) -> ServiceResult<Option<Value>> {
        Ok(None)
    }
    async fn list_runs(&self, _: &str, _: &str, _: usize) -> ServiceResult<Vec<Value>> {
        Ok(vec![])
    }
}

#[tokio::test]
async fn unserved_schedules_reject_enabling_but_can_be_disabled() {
    let (mut state, fake) = setup();
    state.worker_tenants = Some(vec!["tenant-beta".into()]);
    state.refresh = Some(fake.clone());
    state.tabular_refresh = Some(fake.clone());
    let app = build_router(state);
    for (path, mut payload) in [
        (
            SCHEDULES,
            json!({"version_id":"v1","source_id":"s1","interval_seconds":300}),
        ),
        (DATASET, json!({"profile_id":"p","interval_seconds":300})),
    ] {
        fake.quota.lock().unwrap().clear();
        post(
            &app,
            &path.replace("/p3/", "/p2/"),
            "writer",
            payload.clone(),
        )
        .await
        .error(403, "ACCESS_DENIED");
        unserved(post(&app, path, "writer", payload.clone()).await);
        assert!(fake.quota.lock().unwrap().is_empty());
        payload["enabled"] = json!(false);
        assert!(matches!(
            post(&app, path, "writer", payload).await.status,
            200 | 201
        ));
        assert_eq!(*fake.quota.lock().unwrap(), vec![1]);
    }
}
