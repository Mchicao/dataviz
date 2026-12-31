use std::collections::BTreeSet;

use bytes::Bytes;
use tokio::sync::oneshot;

use super::*;

const PREVIEW: &str = "/api/projects/p1/tabular-sources/preview";
const CSV: &str = "a\n1\n";

#[async_trait]
impl TabularStore for Fake {
    async fn tabular_source_state(&self, _: &str, _: &str) -> ServiceResult<Value> {
        Ok(json!({"sources":[],"model_tables":[{"entity":"Private table"}]}))
    }
    async fn import_tabular_postgres(
        &self,
        _: TabularImport<'_>,
        _: &dyn PostgresSourceDirectory,
        _: &str,
        _: &str,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn create_tabular_csv(
        &self,
        _: TabularImport<'_>,
        datasource: &str,
        body: Bytes,
        _: Value,
    ) -> ServiceResult<Value> {
        assert_eq!(body, CSV);
        Ok(json!({
            "version": {"id": "v2", "project_id": "p1", "version_number": 2, "checksum": "a".repeat(64), "is_active": true, "created_at": "2026-12-01T00:00:00Z"},
            "replayed": false,
            "source_rows": 1,
            "target_rows": 1,
            "datasource": datasource
        }))
    }
    async fn reimport_tabular_csv(
        &self,
        _: TabularImport<'_>,
        _: &str,
        body: Bytes,
    ) -> ServiceResult<Value> {
        assert_eq!(body, CSV);
        Ok(json!({
            "version": {"id": "v2", "project_id": "p1", "version_number": 2, "checksum": "a".repeat(64), "is_active": true, "created_at": "2026-12-01T00:00:00Z"},
            "replayed": false,
            "source_rows": 1,
            "target_rows": 1
        }))
    }
    async fn preview_csv(&self, body: Bytes) -> ServiceResult<Value> {
        assert_eq!(body, CSV);
        Ok(json!({"columns":["a"]}))
    }
}

#[async_trait]
impl ExternalSourceService for Fake {
    async fn list(&self, _: &Principal, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(vec![json!({"entity":"Private table"})])
    }
    async fn warnings(&self, _: &Principal, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn advice(&self, _: &Principal, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn queries(
        &self,
        _: &Principal,
        _: &str,
        entity: Option<&str>,
    ) -> ServiceResult<Vec<Value>> {
        Ok(vec![json!({"entity": entity.unwrap_or("every table")})])
    }
    async fn review_count(&self, p: &Principal, project: &str) -> ServiceResult<i64> {
        assert_eq!((p.id.as_str(), project), ("user-1", "p1"));
        Ok(3)
    }
    async fn connect(
        &self,
        _: &Principal,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }
    async fn disconnect(&self, _: &Principal, _: &str, _: &str) -> ServiceResult<bool> {
        Err(ServiceError::access_denied())
    }
    async fn check(&self, _: &Principal, _: &str, _: &str) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn load(&self, _: TabularImport<'_>, _: BTreeSet<String>) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
}

#[tokio::test]
async fn an_editor_learns_only_how_much_an_import_left_to_review() {
    let (mut state, fake) = setup();
    state.tabular_store = Some(fake.clone());
    state.external_sources = Some(fake);
    let app = build_router(state);
    let editor = get(&app, "/api/projects/p1/tabular-sources", "admin").await;
    assert_eq!(editor.status, 200);
    let seen = editor.json();
    assert_eq!(seen["migration_review"], 3);
    assert!(seen.get("migrated_sources").is_none());
    assert!(!seen.to_string().contains("Private table"));
    let owner = get(&app, "/api/projects/p3/tabular-sources", "admin")
        .await
        .json();
    assert!(owner.get("migration_review").is_none());
    assert_eq!(owner["migrated_sources"], 1);
}

#[tokio::test]
async fn source_queries_are_only_for_people_who_manage_connections() {
    let (mut state, fake) = setup();
    state.external_sources = Some(fake);
    let app = build_router(state);
    let path =
        |project: &str, query: &str| format!("/api/projects/{project}/data-sources/queries{query}");
    get(&app, &path("p1", ""), "admin")
        .await
        .error(403, "ACCESS_DENIED");
    let every = get(&app, &path("p3", ""), "admin").await;
    assert_eq!(every.json()["items"][0]["entity"], "every table");
    let one = get(&app, &path("p3", "?entity=Sales%20%26%20tax"), "admin").await;
    assert_eq!(one.json()["items"][0]["entity"], "Sales & tax");
    for invalid in ["?entity=", "?other=1"] {
        get(&app, &path("p3", invalid), "admin")
            .await
            .error(400, "INVALID_DATA_SOURCE_REQUEST");
    }
}

async fn preview(app: &Router, who: &str, body: impl Into<Body>) -> Reply {
    send(
        app,
        "POST",
        PREVIEW,
        who,
        body,
        &[("content-type", "text/csv")],
    )
    .await
}

fn held() -> (Body, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (reading, started) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let body = Body::from_stream(stream::once(async move {
        reading.send(()).unwrap();
        released.await.unwrap();
        Ok::<_, std::io::Error>(Bytes::from_static(CSV.as_bytes()))
    }));
    (body, started, release)
}

#[tokio::test]
async fn a_slow_csv_only_blocks_its_own_tenant() {
    let (mut state, fake) = setup();
    state.tabular_store = Some(fake);
    let app = build_router(state);
    let (body, started, release) = held();
    let (first, ()) = tokio::join!(preview(&app, "writer", body), async {
        started.await.unwrap();
        preview(&app, "writer", CSV)
            .await
            .error(429, "DATA_SOURCES_BUSY");
        assert_eq!(preview(&app, "neighbor", CSV).await.status, 200);
        release.send(()).unwrap();
    });
    assert_eq!(first.status, 200);
    assert_eq!(preview(&app, "writer", CSV).await.status, 200);
}

#[tokio::test]
async fn an_abandoned_csv_frees_its_slot() {
    let (mut state, fake) = setup();
    state.tabular_store = Some(fake);
    let app = build_router(state);
    let (body, started, _release) = held();
    tokio::select! {
        _ = preview(&app, "writer", body) => panic!("the body never ended"),
        begun = started => begun.unwrap(),
    }
    assert_eq!(preview(&app, "writer", CSV).await.status, 200);
}

#[tokio::test]
async fn staged_csv_upload_stays_private_attaches_and_deletes() {
    let (mut state, fake) = setup();
    let objects = Arc::new(MemoryObjects::default());
    let staging = tempfile::tempdir().unwrap();
    state.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: staging.path().join("uploads"),
    });
    state.tabular_store = Some(fake);
    let app = build_router(state);
    let staged = send(
        &app,
        "POST",
        "/api/projects/p1/tabular-sources/uploads",
        "admin",
        CSV,
        &[("content-type", "text/csv")],
    )
    .await;
    assert_eq!(staged.status, 201);
    let key = staged.json()["upload_key"].as_str().unwrap().to_owned();
    assert!(key.starts_with("tenant-alpha/uploads/p1/csv/") && key.ends_with(".csv"));
    let preview_path = format!("{PREVIEW}?upload_key={key}");
    send(&app, "POST", &preview_path, "peer", "", &[])
        .await
        .error(403, "ACCESS_DENIED");
    let previewed = send(&app, "POST", &preview_path, "admin", "", &[]).await;
    assert_eq!(previewed.status, 200);
    let checksum = "a".repeat(64);
    let create_path = format!(
        "/api/projects/p1/tabular-sources/create?source_id=orders&schema=%5B%5D&base_version=1&base_checksum={checksum}&upload_key={key}"
    );
    send(
        &app,
        "POST",
        &create_path,
        "peer",
        "",
        &[("idempotency-key", "k1")],
    )
    .await
    .error(403, "ACCESS_DENIED");
    let created = send(
        &app,
        "POST",
        &create_path,
        "admin",
        "",
        &[("idempotency-key", "k1")],
    )
    .await;
    assert_eq!(created.status, 201);
    let reimport_path = format!(
        "/api/projects/p1/tabular-sources/orders/reimport?base_version=1&base_checksum={checksum}&upload_key={key}"
    );
    let reimported = send(
        &app,
        "POST",
        &reimport_path,
        "admin",
        "",
        &[("idempotency-key", "k2")],
    )
    .await;
    assert_eq!(reimported.status, 201);
    let delete_path = format!("/api/projects/p1/tabular-sources/uploads?key={key}");
    send(&app, "DELETE", &delete_path, "peer", "", &[])
        .await
        .error(403, "ACCESS_DENIED");
    assert!(objects.exists(&key).await.unwrap());
    let deleted = send(&app, "DELETE", &delete_path, "admin", "", &[]).await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["deleted"], true);
    assert!(!objects.exists(&key).await.unwrap());
    send(&app, "POST", &preview_path, "admin", "", &[])
        .await
        .error(404, "UPLOAD_NOT_FOUND");
}
