use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use dataviz_service_core::{Database, Permission, Principal, Scope, ServiceError, ServiceResult};
use dataviz_service_insight::{
    AssetKind, AuthorizationPort, DocumentRepository, EnterpriseDocument, JobEnqueuer, JobRequest,
    PostgresDocumentRepository, PostgresKnowledgeRegistry, PostgresRefreshScheduler,
    ProjectVersionAuthority, RefreshSchedule, ResourceRef, SaveRefreshScheduleRequest,
    VersionRecord, publication_version_checksum,
};
use serde_json::json;

fn test_db() -> Database {
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL")
        .expect("DATAVIZ_TEST_DATABASE_URL must be set for live postgres tests");
    Database::new(&dsn, 4).expect("database pool initializes")
}

async fn seed_knowledge_version() -> (Database, String, &'static str, &'static str, String) {
    let db = test_db();
    let tenant = format!("t_insight_{}", uuid::Uuid::new_v4().simple());
    let project = "project-1";
    let version = "version-1";
    let semantic = json!({
        "schema_version": "2.0.0",
        "name": "Create Date",
        "description": "",
        "entities": [{
            "name": "Sales",
            "description": "",
            "grain": {"fields": ["Market"], "description": ""},
            "hidden": false,
            "fields": [{
                "name": "Secretaría",
                "data_type": "decimal",
                "is_key": false,
                "nullable": true,
                "hidden": false,
                "description": "",
                "source_column": "Secretaría",
                "expression": null
            }]
        }],
        "relationships": [],
        "metrics": [{
            "name": "Token count/total",
            "expression": {"kind": "agg", "name": "sum", "children": [
                {"kind": "field_ref", "name": "Secretaría", "entity": "Sales"}
            ]},
            "entity": "Sales",
            "data_type": "decimal"
        }],
        "parameters": [],
        "filters": [],
        "rls_intents": []
    });
    let presentation = json!({
        "schema_version": "1.0.0",
        "doc_id": "doc-1",
        "title": "Sales",
        "theme": {
            "font_family": "Inter",
            "font_size_pt": 11,
            "primary_color": "#126ca8",
            "background_color": "#ffffff",
            "card_background_color": "#ffffff",
            "text_color": "#172536",
            "color_palette": [],
            "border_color": "#d0d7de",
            "border_width_px": 1,
            "border_radius_px": 4,
            "shadow_enabled": false
        },
        "pages": [],
        "metadata": {}
    });
    let interaction = json!({
        "schema_version": "1.0.0",
        "doc_id": "doc-1",
        "global_filters": [],
        "pages": [],
        "metadata": {}
    });
    let checksum = publication_version_checksum(&semantic, &presentation, &interaction).unwrap();
    let tx = db.transaction(&tenant).await.unwrap();
    tx.execute(
        "INSERT INTO tenants(id,name) VALUES ($1::text,$2::text) ON CONFLICT (id) DO NOTHING",
        &[&tenant, &"Insight Test"],
    )
    .await
    .unwrap();
    tx.execute(
        "INSERT INTO projects(tenant_id,id,name) VALUES ($1::text,$2::text,$3::text) ON CONFLICT DO NOTHING",
        &[&tenant, &project, &"Insight Project"],
    )
    .await
    .unwrap();
    tx.execute(
        "INSERT INTO versions(tenant_id,project_id,id,version_number,checksum,semantic_model,presentation_ir,interaction_ir) \
         VALUES ($1::text,$2::text,$3::text,1,$4::text,$5::jsonb,$6::jsonb,$7::jsonb)",
        &[
            &tenant,
            &project,
            &version,
            &checksum,
            &tokio_postgres::types::Json(semantic),
            &tokio_postgres::types::Json(presentation),
            &tokio_postgres::types::Json(interaction),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (db, tenant, project, version, checksum)
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn repair_recovers_a_publication_outside_the_current_pointer_once() {
    let (db, tenant, project, _, checksum) = seed_knowledge_version().await;
    let registry = PostgresKnowledgeRegistry::new(db.clone());
    assert_eq!(registry.project_missing_versions(&tenant).await.unwrap(), 0);
    let tx = db.transaction(&tenant).await.unwrap();
    tx.execute(
        "INSERT INTO publication_candidates(id,tenant_id,organization_id,project_id,target_version,kind,target_checksum,diff_sha256,requested_by)
         VALUES ('c',$1,$1,$2,1,'publish',$3,$3,'requester')",
        &[&tenant, &project, &checksum],
    ).await.unwrap();
    tx.execute(
        "INSERT INTO publication_approvals(id,candidate_id,tenant_id,organization_id,project_id,target_version,kind,target_checksum,diff_sha256,approved_by)
         VALUES ('a','c',$1,$1,$2,1,'publish',$3,$3,'approver')",
        &[&tenant, &project, &checksum],
    ).await.unwrap();
    tx.execute(
        "INSERT INTO publication_records(id,candidate_id,approval_id,tenant_id,organization_id,project_id,target_version,kind,target_checksum,diff_sha256,approved_by,approved_at,published_by)
         VALUES ('r','c','a',$1,$1,$2,1,'publish',$3,$3,'approver',now(),'publisher')",
        &[&tenant, &project, &checksum],
    ).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(registry.project_missing_versions(&tenant).await.unwrap(), 1);
    assert_eq!(registry.project_missing_versions(&tenant).await.unwrap(), 0);
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn knowledge_registry_and_documents_round_trip() {
    let (db, tenant, project, version, checksum) = seed_knowledge_version().await;
    let registry = PostgresKnowledgeRegistry::new(db.clone());
    let projected = registry
        .project_canonical_version(
            &tenant,
            version,
            "tableau",
            "user:author",
            Some("user:owner"),
        )
        .await
        .unwrap();
    assert_eq!(projected.ir_checksum, checksum);
    assert_eq!(
        projected.semantic_asset.asset_kind,
        AssetKind::SemanticModel
    );
    let (assets, has_more) = PostgresKnowledgeRegistry::list_assets_for_scope(
        &registry,
        &tenant,
        Some(project),
        Some(version),
        None,
        100,
        0,
    )
    .await
    .unwrap();
    let names: std::collections::BTreeSet<_> = assets
        .iter()
        .map(|asset| asset.display_name.as_str())
        .collect();
    assert_eq!(
        names,
        ["Create Date", "Sales", "Secretaría", "Token count/total"].into()
    );
    assert!(!has_more);
    let unpublished = registry
        .project_published_version(&tenant, project, 1)
        .await
        .unwrap_err();
    assert_eq!(unpublished.status, 400);

    let docs = PostgresDocumentRepository::new(db.clone(), None);
    let doc = EnterpriseDocument {
        id: "OPS-1".to_owned(),
        source_id: "jira".to_owned(),
        title: "CPU".to_owned(),
        text: "CPU spike investigation".to_owned(),
        source_url: "https://example.test/ops-1".to_owned(),
        kind: "issue".to_owned(),
        updated_at: None,
        observed_at: Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap(),
        expires_at: None,
        readers: vec!["reader".to_owned()],
    };
    docs.replace_source_with_generation(&tenant, project, "jira", std::slice::from_ref(&doc), None)
        .await
        .unwrap();
    let terms = ["spike".to_owned()];
    let query = dataviz_service_insight::CandidateQuery {
        as_of: Utc::now(),
        terms: &terms,
        identifier: "@spike",
        source_ids: None,
        kinds: None,
        require_all: true,
    };
    let indexed = docs
        .candidates(&tenant, project, "reader", &query)
        .await
        .unwrap();
    assert_eq!(indexed.len(), 1);
    let tx = db.transaction(&tenant).await.unwrap();
    tx.execute(
        "DELETE FROM enterprise_document_chunks WHERE tenant_id=$1 AND project_id=$2 AND source_id='jira'",
        &[&tenant, &project],
    ).await.unwrap();
    tx.commit().await.unwrap();
    let legacy = docs
        .candidates(&tenant, project, "reader", &query)
        .await
        .unwrap();
    assert_eq!(legacy.len(), 1);
    assert_eq!(legacy[0].chunk_id, indexed[0].chunk_id);
    assert!(
        docs.candidates(&tenant, project, "outsider", &query)
            .await
            .unwrap()
            .is_empty()
    );
    let tx = db.transaction(&tenant).await.unwrap();
    tx.execute(
        "INSERT INTO enterprise_source_bindings (tenant_id,project_id,source_id,generation,binding_kind,active)
         VALUES ($1,$2,'jira',2,'managed',true)",
        &[&tenant,&project],
    ).await.unwrap();
    tx.execute(
        "INSERT INTO enterprise_refresh_schedules(tenant_id,id,project_id,version_id,source_id,principal_id,generation,interval_seconds,next_due_at)
         VALUES ($1,'schedule',$2,$3,'jira','owner','g',3600,now())",
        &[&tenant,&project,&version],
    ).await.unwrap();
    tx.commit().await.unwrap();
    let enabled = async || {
        let tx = db.transaction(&tenant).await.unwrap();
        let row = tx.query_one("SELECT enabled FROM enterprise_refresh_schedules WHERE tenant_id=$1 AND id='schedule'", &[&tenant]).await.unwrap();
        tx.commit().await.unwrap();
        row.get::<_, bool>("enabled")
    };
    assert_eq!(
        docs.revoke_source_if_generation(&tenant, project, "jira", Some(1))
            .await
            .unwrap_err()
            .code,
        "CONNECTOR_BINDING_STALE"
    );
    assert!(enabled().await);
    let references = [("jira".to_owned(), doc.id.clone())];
    assert_eq!(
        docs.get_documents(&tenant, project, "reader", &references)
            .await
            .unwrap()
            .len(),
        1
    );
    docs.revoke_source(&tenant, project, "jira").await.unwrap();
    assert!(!enabled().await);
    docs.revoke_source(&tenant, project, "jira").await.unwrap();
    let tx = db.transaction(&tenant).await.unwrap();
    let row = tx.query_one(
        "SELECT generation,active FROM enterprise_source_bindings WHERE tenant_id=$1 AND project_id=$2 AND source_id='jira'",
        &[&tenant,&project],
    ).await.unwrap();
    assert_eq!(row.get::<_, i64>("generation"), 3);
    assert!(!row.get::<_, bool>("active"));
    tx.commit().await.unwrap();
    assert_eq!(
        docs.replace_source(&tenant, project, "jira", &[doc])
            .await
            .unwrap_err()
            .code,
        "CONNECTOR_BINDING_STALE"
    );
    assert!(
        docs.get_documents(&tenant, project, "reader", &references)
            .await
            .unwrap()
            .is_empty()
    );
}

struct Allowed;

#[async_trait]
impl AuthorizationPort for Allowed {
    async fn authorize(&self, _: &Principal, _: Permission, _: &ResourceRef) -> ServiceResult<()> {
        Ok(())
    }

    async fn authorization_grants(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        Ok(Default::default())
    }
}

#[async_trait]
impl ProjectVersionAuthority for Allowed {
    async fn get_version(&self, _: &str, version_id: &str) -> ServiceResult<VersionRecord> {
        Ok(VersionRecord {
            id: version_id.to_owned(),
            project_id: "project-1".to_owned(),
            version_number: 1,
            checksum: "0".repeat(64),
            semantic_model: None,
            presentation_ir: None,
            interaction_ir: None,
        })
    }
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<HashMap<String, String>>,
    refused_schedule: Mutex<Option<String>>,
}

#[async_trait]
impl JobEnqueuer for Queue {
    async fn enqueue_job(&self, _: &str, request: JobRequest<'_>) -> ServiceResult<Option<String>> {
        let refused = self.refused_schedule.lock().unwrap().clone();
        if refused.is_some_and(|id| request.input_payload["schedule_id"] == id) {
            return Err(ServiceError::idempotency_conflict("refused"));
        }
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.contains_key(request.idempotency_key) {
            return Ok(None);
        }
        jobs.insert(request.idempotency_key.into(), request.job_id.into());
        Ok(Some(request.job_id.into()))
    }
}

struct Ticks {
    db: Database,
    tenant: String,
    scheduler: PostgresRefreshScheduler,
    queue: Arc<Queue>,
}

impl Ticks {
    async fn new() -> Self {
        let db = test_db();
        let tenant = format!("t_refresh_{}", uuid::Uuid::new_v4().simple());
        let tx = db.transaction(&tenant).await.unwrap();
        for statement in [
            "INSERT INTO tenants(id,name) VALUES ($1::text,'Refresh Test')",
            "INSERT INTO projects(tenant_id,id,name) VALUES ($1::text,'project-1','Refresh')",
            "INSERT INTO versions(tenant_id,project_id,id,version_number,checksum) \
             VALUES ($1::text,'project-1','version-1',1,repeat('0',64))",
        ] {
            tx.execute(statement, &[&tenant]).await.unwrap();
        }
        tx.commit().await.unwrap();
        let authority = Arc::new(Allowed);
        Self {
            scheduler: PostgresRefreshScheduler::new(db.clone(), authority.clone(), authority),
            db,
            tenant,
            queue: Arc::default(),
        }
    }

    async fn save(
        &self,
        source_id: &str,
        interval_seconds: i32,
        next_due_at: Option<DateTime<Utc>>,
    ) -> RefreshSchedule {
        let owner = Principal {
            id: "owner".to_owned(),
            tenant_id: self.tenant.clone(),
            issuer: "https://issuer.test".to_owned(),
            audiences: BTreeSet::new(),
            scopes: [Scope::Write].into(),
            roles: BTreeSet::new(),
            email: None,
            expires_at: Utc.with_ymd_and_hms(2035, 1, 1, 0, 0, 0).unwrap(),
        };
        let request = SaveRefreshScheduleRequest {
            project_id: "project-1",
            version_id: "version-1",
            source_id,
            interval_seconds,
            next_due_at,
            enabled: true,
        };
        self.scheduler.save(&owner, &request).await.unwrap()
    }

    async fn due(&self, source_id: &str, seconds_ago: i64) -> RefreshSchedule {
        let due_at = Utc::now() - TimeDelta::seconds(seconds_ago);
        self.save(source_id, 3600, Some(due_at)).await
    }

    async fn stored(&self, id: &str) -> RefreshSchedule {
        self.scheduler.get(&self.tenant, id).await.unwrap().unwrap()
    }

    async fn tick(&self) -> Vec<String> {
        let queue: Arc<dyn JobEnqueuer> = self.queue.clone();
        self.scheduler
            .enqueue_due(&self.tenant, &queue, None, 10)
            .await
            .unwrap()
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn refresh_tick_advances_a_schedule_whose_job_already_exists() {
    let ticks = Ticks::new().await;
    let schedule = ticks.due("jira", 10).await;
    assert_eq!(ticks.tick().await.len(), 1);

    let tx = ticks.db.transaction(&ticks.tenant).await.unwrap();
    tx.execute(
        "UPDATE enterprise_refresh_schedules SET next_due_at=$1::timestamptz \
         WHERE tenant_id=$2::text AND id=$3::text",
        &[&schedule.next_due_at, &ticks.tenant, &schedule.id],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert!(ticks.tick().await.is_empty());
    assert!(ticks.stored(&schedule.id).await.next_due_at > Utc::now());
    assert_eq!(ticks.queue.jobs.lock().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn refresh_tick_isolates_a_failing_schedule_from_a_healthy_one() {
    let ticks = Ticks::new().await;
    let failing = ticks.due("jira", 20).await;
    let healthy = ticks.due("wiki", 10).await;
    *ticks.queue.refused_schedule.lock().unwrap() = Some(failing.id.clone());

    assert_eq!(ticks.tick().await.len(), 1);
    assert_eq!(
        ticks.stored(&failing.id).await.next_due_at,
        failing.next_due_at
    );
    assert!(ticks.stored(&healthy.id).await.next_due_at > Utc::now());

    *ticks.queue.refused_schedule.lock().unwrap() = None;
    assert_eq!(ticks.tick().await.len(), 1);
    assert!(ticks.stored(&failing.id).await.next_due_at > Utc::now());
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn repeated_refresh_schedules_keep_their_generation() {
    let ticks = Ticks::new().await;
    let due_at = Some(Utc::now() - TimeDelta::seconds(10));
    let (first, simultaneous) = tokio::join!(
        ticks.save("jira", 3600, due_at),
        ticks.save("jira", 3600, due_at),
    );
    assert_eq!(first, simultaneous);
    assert_eq!(ticks.tick().await.len(), 1);

    let repeated = ticks.save("jira", 3600, due_at).await;
    assert_eq!(repeated.generation, first.generation);
    assert!(repeated.next_due_at > Utc::now());
    assert_eq!(ticks.stored(&first.id).await, repeated);
    assert!(ticks.tick().await.is_empty());

    let changed = ticks.save("jira", 7200, due_at).await;
    assert_ne!(changed.generation, first.generation);
    assert_eq!(ticks.tick().await.len(), 1);

    let unspecified = ticks.save("wiki", 3600, None).await;
    assert_eq!(ticks.save("wiki", 3600, None).await, unspecified);
}
