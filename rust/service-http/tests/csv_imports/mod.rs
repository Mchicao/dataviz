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
        _: &str,
        _: Bytes,
        _: Value,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
    }
    async fn reimport_tabular_csv(
        &self,
        _: TabularImport<'_>,
        _: &str,
        _: Bytes,
    ) -> ServiceResult<Value> {
        Err(ServiceError::access_denied())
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
