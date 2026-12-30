use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_server::adapters::{
    AnalysisSnapshotAuthorizer, MotionWorkerAdapter, ScopedRenderApproval, SourceFreshnessAdapter,
    with_approval, with_caller,
};
use dataviz_service_core::{
    MemoryObjects, Permission, Principal, Scope, ServiceError, ServiceResult, SharedObjects,
};
use dataviz_service_http::MotionWorker as HttpMotionWorker;
use dataviz_service_insight::{
    AnalysisRepository, AnalysisService, AnalysisSnapshot as InsightSnapshot,
    ArtifactAnalysisRepository, ArtifactSourceObservations, AuthoringStore, AuthorizationPort,
    Clock as InsightClock, DatasetResult, FreshnessStatus, QueryPolicy, QuerySpec,
    ResourceRef as InsightResourceRef, StoredAnalysis, VersionRecord, analysis_checksum,
};
use dataviz_service_motion::{
    AnalysisSnapshot as MotionSnapshot, MotionSpec, MotionWorker, MotionWorkerOptions,
    RenderApproval, SnapshotAuthorizer, snapshot_hash,
};
use serde_json::{Map, Value, json};

fn fixed_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 8, 0, 5, 0).unwrap()
}

struct FixedClock;

impl InsightClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        fixed_time()
    }
}

fn principal(tenant: &str, id: &str) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://issuer.example".to_owned(),
        audiences: BTreeSet::new(),
        scopes: [Scope::Read, Scope::Write].into_iter().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: fixed_time() + Duration::hours(2),
    }
}

struct AllowTenantAuth {
    tenant_id: String,
    principal_id: String,
}

#[async_trait]
impl AuthorizationPort for AllowTenantAuth {
    async fn authorize(
        &self,
        principal: &Principal,
        _permission: Permission,
        resource: &InsightResourceRef,
    ) -> ServiceResult<()> {
        if principal.tenant_id == self.tenant_id
            && resource.tenant_id == self.tenant_id
            && principal.id == self.principal_id
        {
            Ok(())
        } else {
            Err(ServiceError::access_denied())
        }
    }

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        if tenant_id == self.tenant_id && principal_id == self.principal_id {
            Ok((BTreeSet::from(["owner".to_owned()]), BTreeSet::new()))
        } else {
            Ok((BTreeSet::new(), BTreeSet::new()))
        }
    }
}

struct StubAuthoringStore;

#[async_trait]
impl AuthoringStore for StubAuthoringStore {
    async fn get_authoring_head(
        &self,
        _principal: &Principal,
        _project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        Err(ServiceError::access_denied())
    }

    async fn get_version(
        &self,
        _tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionRecord> {
        Ok(VersionRecord {
            id: version_id.to_owned(),
            project_id: "proj-1".to_owned(),
            version_number: 1,
            checksum: "a".repeat(64),
            semantic_model: None,
            presentation_ir: None,
            interaction_ir: None,
        })
    }

    async fn execute_query(
        &self,
        _tenant_id: &str,
        _version_id: &str,
        _query: &Value,
        _principal: &Principal,
    ) -> ServiceResult<DatasetResult> {
        Ok(DatasetResult {
            name: "orders".to_owned(),
            columns: vec!["total".to_owned()],
            rows: vec![Map::from_iter([("total".to_owned(), json!(12))])],
            has_more: false,
        })
    }

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        if tenant_id == "tenant-a" && principal_id == "alice" {
            Ok((BTreeSet::from(["owner".to_owned()]), BTreeSet::new()))
        } else {
            Ok((BTreeSet::new(), BTreeSet::new()))
        }
    }
}

struct StubAnalysisRepo {
    stored: StoredAnalysis,
}

#[async_trait]
impl AnalysisRepository for StubAnalysisRepo {
    async fn save(&self, _principal: &Principal, _record: &StoredAnalysis) -> ServiceResult<()> {
        Ok(())
    }

    async fn get(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<StoredAnalysis> {
        if principal.tenant_id == self.stored.snapshot.tenant_id
            && project_id == self.stored.snapshot.project_id
            && snapshot_id == self.stored.snapshot.snapshot_id
            && principal.id == self.stored.principal_id
        {
            Ok(self.stored.clone())
        } else {
            Err(ServiceError::access_denied())
        }
    }
}

fn vector_snapshot_json() -> Value {
    json!({
        "policy_decisions": ["ok"],
        "snapshot_id": "snap-vec",
        "tenant_id": "tenant-a",
        "project_id": "proj-1",
        "query_hash": "a".repeat(64),
        "version_ref": "v1",
        "created_at": "2026-10-08T00:00:00.123456+00:00",
        "expires_at": "2026-10-08T00:30:00Z",
        "source_refs": ["ds-1"],
        "policy_ref": "pol-1",
        "columns": ["label", "small", "tiny", "big_f", "neg_zero", "big_int"],
        "rows": [{
            "label": "Café — 日本語 😀",
            "small": 1e-5,
            "tiny": 1e-6,
            "big_f": 1e16,
            "neg_zero": -0.0,
            "big_int": 9007199254740993i64
        }],
        "evidence": [{
            "content_hash": "b".repeat(64),
            "evidence_id": "ev-1",
            "source_ref": "ds-1",
            "observed_at": "2026-10-08T00:00:00.123456+00:00"
        }],
        "freshness": "fresh",
        "source_checked_at": "2026-10-07T23:59:59.500000Z",
        "source_valid_until": "2026-10-08T00:30:00Z",
        "lineage_refs": ["lin-1"]
    })
}

async fn make_analysis(policy_ref: &str) -> (Arc<AnalysisService>, InsightSnapshot) {
    let auth = Arc::new(AllowTenantAuth {
        tenant_id: "tenant-a".to_owned(),
        principal_id: "alice".to_owned(),
    });
    let mut snapshot_value = vector_snapshot_json();
    snapshot_value["policy_ref"] = json!(policy_ref);
    let snapshot: InsightSnapshot = serde_json::from_value(snapshot_value).unwrap();
    let repo = Arc::new(StubAnalysisRepo {
        stored: StoredAnalysis {
            schema_version: "1.0.0".to_owned(),
            principal_id: "alice".to_owned(),
            query: json!({"from_datasource": "ds-1"}),
            snapshot: snapshot.clone(),
            replay_of: None,
        },
    });
    let analysis = Arc::new(
        AnalysisService::with_clock(
            auth,
            Arc::new(StubAuthoringStore),
            None,
            300,
            Some(repo),
            None,
            Arc::new(FixedClock),
        )
        .unwrap(),
    );
    (analysis, snapshot)
}

#[tokio::test]
async fn snapshot_authorizer_fails_closed_without_caller_for_other_tenant_and_on_tamper() {
    let alice = principal("tenant-a", "alice");
    let policy_ref = analysis_checksum(&json!({
        "principal": alice.id,
        "roles": ["owner"],
        "grants": [],
        "identity": {
            "tenant": alice.tenant_id,
            "issuer": alice.issuer,
            "email": alice.email,
        },
        "query_policy": QueryPolicy::default().to_value(),
    }))
    .unwrap();
    let (analysis, _snapshot) = make_analysis(&policy_ref).await;
    let mut snapshot_value = vector_snapshot_json();
    snapshot_value["policy_ref"] = json!(&policy_ref);
    let motion_snapshot = MotionSnapshot::from_value(&snapshot_value).unwrap();
    let authorizer = AnalysisSnapshotAuthorizer::new(analysis);

    assert!(with_caller(alice.clone(), authorizer.authorize(&motion_snapshot)).await);

    assert!(!authorizer.authorize(&motion_snapshot).await);

    let other_tenant = principal("tenant-b", "alice");
    assert!(!with_caller(other_tenant, authorizer.authorize(&motion_snapshot)).await);

    let revoked = principal("tenant-a", "bob");
    assert!(!with_caller(revoked, authorizer.authorize(&motion_snapshot)).await);

    let mut tampered = snapshot_value;
    tampered["rows"][0]["small"] = json!(0.00002);
    let tampered_snapshot = MotionSnapshot::from_value(&tampered).unwrap();
    assert!(!with_caller(alice, authorizer.authorize(&tampered_snapshot)).await);
}

#[tokio::test]
async fn scoped_render_approval_allows_only_bound_job_id() {
    let approval = ScopedRenderApproval;
    assert!(!approval.approve_render("job-1").await);
    assert!(with_approval("job-1".to_owned(), approval.approve_render("job-1")).await);
    assert!(!with_approval("job-1".to_owned(), approval.approve_render("job-2")).await);
}

#[tokio::test]
async fn motion_worker_adapter_snapshot_hash_matches_python_fixed_vector() {
    let expected = "3ae34eff8687f2e1d9174f6dfe6b2aeea70d31f4e419abed76c27b6534d2f4b2";
    let snapshot_value = vector_snapshot_json();
    let motion_snapshot = MotionSnapshot::from_value(&snapshot_value).unwrap();
    assert_eq!(snapshot_hash(&motion_snapshot), expected);

    let dir = std::env::temp_dir().join(format!("dv-motion-adapter-{}", uuid::Uuid::new_v4()));
    let (analysis, _) = make_analysis("pol-1").await;
    let worker = MotionWorker::new(
        MotionWorkerOptions {
            root: dir.clone(),
            font_file: dir.join("font.ttf"),
            font_family: "Inter".to_owned(),
            ..MotionWorkerOptions::default()
        },
        Arc::new(AnalysisSnapshotAuthorizer::new(analysis)),
        Arc::new(ScopedRenderApproval),
    )
    .await
    .unwrap();
    let adapter = MotionWorkerAdapter::from_worker(Arc::new(worker));
    assert_eq!(adapter.snapshot_hash(&snapshot_value).unwrap(), expected);
    let _ = std::fs::remove_dir_all(&dir);
}

fn one_scene(snapshot: &MotionSnapshot, evidence_id: &str) -> MotionSpec {
    MotionSpec::from_value(&json!({
        "schema_version": "1.0.0",
        "motion_id": "motion_orders",
        "snapshot_id": snapshot.snapshot_id,
        "snapshot_hash": snapshot_hash(snapshot),
        "title": "Orders",
        "scenes": [{
            "scene_id": "scene_0",
            "kind": "metric",
            "title": "total",
            "annotation": "",
            "duration_seconds": 4.0,
            "binding": {"row": 0, "column": "total", "evidence_id": evidence_id},
            "bar_maximum": null
        }]
    }))
    .unwrap()
}

#[tokio::test]
async fn motion_accepts_recorded_sources_and_refuses_stale_or_unknown_ones() {
    let objects: SharedObjects = Arc::new(MemoryObjects::default());
    let auth = Arc::new(AllowTenantAuth {
        tenant_id: "tenant-a".to_owned(),
        principal_id: "alice".to_owned(),
    });
    let analysis = Arc::new(
        AnalysisService::new(
            auth,
            Arc::new(StubAuthoringStore),
            None,
            300,
            Some(Arc::new(ArtifactAnalysisRepository::new(objects.clone()))),
            Some(Arc::new(ArtifactSourceObservations::new(objects.clone()))),
        )
        .unwrap(),
    );
    let folder = tempfile::tempdir().unwrap();
    let font_file = folder.path().join("font.ttf");
    std::fs::write(&font_file, b"fixture font").unwrap();
    let worker = MotionWorker::new(
        MotionWorkerOptions {
            root: folder.path().join("jobs"),
            font_file,
            ..MotionWorkerOptions::default()
        },
        Arc::new(AnalysisSnapshotAuthorizer::new(analysis.clone())),
        Arc::new(ScopedRenderApproval),
    )
    .await
    .unwrap();

    let now = Utc::now();
    let sources = ["orders".to_owned()];
    let freshness = SourceFreshnessAdapter::new(objects);
    freshness
        .record("tenant-a", "proj-1", "imported", &sources, now)
        .await;
    freshness
        .record(
            "tenant-a",
            "proj-1",
            "expired",
            &sources,
            now - Duration::days(2),
        )
        .await;
    freshness
        .record("tenant-b", "proj-1", "foreign", &sources, now)
        .await;

    let alice = Principal {
        expires_at: now + Duration::hours(1),
        ..principal("tenant-a", "alice")
    };
    let query = QuerySpec::from_value(&json!({
        "from_datasource": "orders",
        "select": [{"alias": "total", "expression": {
            "kind": "agg", "name": "sum",
            "children": [{"kind": "field_ref", "name": "units"}]
        }}]
    }))
    .unwrap();
    for (version, expected) in [
        ("imported", FreshnessStatus::Fresh),
        ("expired", FreshnessStatus::Stale),
        ("foreign", FreshnessStatus::Unknown),
    ] {
        let snapshot = analysis
            .run(&alice, "proj-1", &query, Some(version), None)
            .await
            .unwrap();
        assert_eq!(snapshot.freshness, expected, "{version}");
        let motion = MotionSnapshot::from_value(&serde_json::to_value(&snapshot).unwrap()).unwrap();
        let spec = one_scene(&motion, &snapshot.evidence[0].evidence_id);
        let prepared =
            with_caller(alice.clone(), worker.prepare(&spec, &motion, Some("alice"))).await;
        if expected == FreshnessStatus::Fresh {
            prepared.unwrap();
        } else {
            let Err(error) = prepared else {
                panic!("{version} was accepted");
            };
            assert_eq!(error.status, 403);
            assert_eq!(
                error.message,
                "Motion requiere snapshot vigente y frescura demostrada"
            );
        }
    }
}
