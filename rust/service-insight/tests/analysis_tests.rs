use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{Duration, TimeZone, Utc};
use dataviz_service_core::{
    MemoryObjects, Permission, Principal, Scope, ServiceError, ServiceResult,
};
use dataviz_service_insight::{
    AnalysisRepository, AnalysisService, ArtifactAnalysisRepository, ArtifactSourceObservations,
    AuthoringStore, AuthorizationPort, BatchQueryExecutor, DatasetResult, FreshnessStatus,
    QueryPlanner, QueryPolicy, QuerySpec, ResourceRef, SOURCE_VALIDITY_SECONDS, SourceObservation,
    VersionRecord, analysis::advanced, analysis_checksum, evaluate_freshness,
};
use serde_json::{Map, Value, json};

#[derive(Default)]
struct TestAuth {
    roles: Mutex<BTreeSet<String>>,
}

impl TestAuth {
    fn allow(&self, role: &str) {
        self.roles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(role.to_owned());
    }

    fn revoke_all(&self) {
        self.roles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[async_trait]
impl AuthorizationPort for TestAuth {
    async fn authorize(
        &self,
        principal: &Principal,
        _permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()> {
        if principal.tenant_id != resource.tenant_id {
            return Err(ServiceError::access_denied());
        }
        if self
            .roles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }

    async fn authorization_grants(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        let roles = self
            .roles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok((roles, BTreeSet::new()))
    }
}

struct TestStore {
    auth: Arc<TestAuth>,
    total: Mutex<i64>,
    executions: Mutex<usize>,
}

#[async_trait]
impl AuthoringStore for TestStore {
    async fn get_authoring_head(
        &self,
        _principal: &Principal,
        _project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let mut head = Map::new();
        head.insert("id".to_owned(), json!("v1"));
        head.insert(
            "semantic".to_owned(),
            json!({"name": "Orders", "entities": []}),
        );
        Ok(head)
    }

    async fn get_version(
        &self,
        _tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionRecord> {
        Ok(VersionRecord {
            id: version_id.to_owned(),
            project_id: "project".to_owned(),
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
        *self
            .executions
            .lock()
            .unwrap_or_else(PoisonError::into_inner) += 1;
        let total = *self.total.lock().unwrap_or_else(PoisonError::into_inner);
        let mut row = Map::new();
        row.insert("total".to_owned(), json!(total));
        Ok(DatasetResult {
            name: "orders".to_owned(),
            columns: vec!["total".to_owned()],
            rows: vec![row],
            has_more: false,
        })
    }

    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: Option<&str>,
        version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        self.auth
            .authorization_grants(
                tenant_id,
                principal_id,
                organization_id,
                project_id,
                version_id,
            )
            .await
    }
}

fn reader(id: &str, tenant: &str) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://issuer.test".to_owned(),
        audiences: BTreeSet::new(),
        scopes: [Scope::Read].into_iter().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc.with_ymd_and_hms(2035, 1, 1, 0, 0, 0).unwrap(),
    }
}

#[test]
fn blank_flags_survive_a_stored_query_and_are_absent_by_default() {
    let plain = QuerySpec::from_value(&json!({"from_datasource":"sales"})).unwrap();
    assert!(!plain.to_value().to_string().contains("blank"));
    let raw = json!({"from_datasource":"sales","omit_blank_rows":true,"blanks_as_zero":true});
    let written = QuerySpec::from_value(&raw).unwrap().to_value();
    let again = QuerySpec::from_value(&written).unwrap();
    assert!(again.omit_blank_rows && again.blanks_as_zero);
}

fn sum_query() -> QuerySpec {
    QuerySpec::from_value(&json!({
        "from_datasource": "orders",
        "select": [{
            "alias": "total",
            "expression": {
                "kind": "agg",
                "name": "sum",
                "children": [{"kind": "field_ref", "name": "amount", "entity": "orders"}]
            }
        }],
        "filters": [],
        "group_by": [],
        "sort_by": [],
        "limit": null,
        "parameters": {},
        "selections": []
    }))
    .unwrap()
}

#[test]
fn analysis_checksum_matches_python_canonical_json() {
    let payload = json!({"b": 1.0, "a": [2, true, null, "café"]});
    assert_eq!(
        analysis_checksum(&payload).unwrap(),
        "8c4f313356621ac14a58cd1f234fa3fa03de8e3ffc05eef194c87629ab9fda40"
    );
}

#[tokio::test]
async fn freshness_coherence_and_artifact_observations() {
    let now = Utc.with_ymd_and_hms(2026, 10, 10, 12, 0, 0).unwrap();
    assert_eq!(evaluate_freshness(None, now), FreshnessStatus::Unknown);
    let obs = SourceObservation {
        version_id: "v1".to_owned(),
        datasource: "orders".to_owned(),
        checked_at: now - Duration::minutes(5),
        valid_until: now + Duration::minutes(5),
        source_updated_at: Some(now - Duration::minutes(10)),
    };
    obs.validate().unwrap();
    assert_eq!(evaluate_freshness(Some(&obs), now), FreshnessStatus::Fresh);
    assert_eq!(
        evaluate_freshness(Some(&obs), now + Duration::minutes(10)),
        FreshnessStatus::Stale
    );
    let invalid = SourceObservation {
        valid_until: obs.checked_at,
        ..obs.clone()
    };
    assert!(invalid.validate().is_err());
    let objects = Arc::new(MemoryObjects::default());
    let observations = ArtifactSourceObservations::new(objects);
    let p = reader("alice", "tenant");
    observations.record(&p, "project", &obs).await.unwrap();
    observations.record(&p, "project", &obs).await.unwrap();
    let recovered = observations
        .read(&p, "project", "v1", "orders")
        .await
        .unwrap();
    assert_eq!(recovered.as_ref(), Some(&obs));
}

#[tokio::test]
async fn materialized_sources_are_fresh_for_one_version_of_one_tenant() {
    let auth = Arc::new(TestAuth::default());
    auth.allow("viewer");
    let store = Arc::new(TestStore {
        auth: auth.clone(),
        total: Mutex::new(20),
        executions: Mutex::new(0),
    });
    let objects = Arc::new(MemoryObjects::default());
    let observations = ArtifactSourceObservations::new(objects);
    let service = AnalysisService::new(
        auth,
        store,
        None,
        300,
        None,
        Some(Arc::new(observations.clone())),
    )
    .unwrap();
    let alice = reader("alice", "tenant");
    let now = Utc::now();
    let imported = SourceObservation::materialized("imported", "orders", now);
    let expired = SourceObservation::materialized(
        "expired",
        "orders",
        now - Duration::seconds(SOURCE_VALIDITY_SECONDS + 1),
    );
    for observation in [&imported, &expired] {
        observations
            .record(&alice, "project", observation)
            .await
            .unwrap();
    }
    for (principal, version, expected) in [
        (&alice, "imported", FreshnessStatus::Fresh),
        (&alice, "expired", FreshnessStatus::Stale),
        (&alice, "unrecorded", FreshnessStatus::Unknown),
        (
            &reader("alice", "other"),
            "imported",
            FreshnessStatus::Unknown,
        ),
    ] {
        let snapshot = service
            .run(principal, "project", &sum_query(), Some(version), None)
            .await
            .unwrap();
        assert_eq!(snapshot.freshness, expected, "{version}");
    }
}

#[tokio::test]
async fn persistence_replay_and_policy_invalidation() {
    let auth = Arc::new(TestAuth::default());
    auth.allow("viewer");
    let store = Arc::new(TestStore {
        auth: auth.clone(),
        total: Mutex::new(20),
        executions: Mutex::new(0),
    });
    let objects = Arc::new(MemoryObjects::default());
    let repo: Arc<dyn AnalysisRepository> = Arc::new(ArtifactAnalysisRepository::new(objects));
    let service = AnalysisService::new(
        auth.clone(),
        store.clone(),
        None,
        300,
        Some(repo.clone()),
        None,
    )
    .unwrap();
    let p = reader("reader", "tenant");
    let snapshot = service
        .run(&p, "project", &sum_query(), None, None)
        .await
        .unwrap();
    assert_eq!(snapshot.rows[0]["total"], json!(20));
    let recovered = service
        .get_snapshot(&p, "project", &snapshot.snapshot_id)
        .await
        .unwrap();
    assert_eq!(recovered, snapshot);
    assert_eq!(*store.executions.lock().unwrap(), 1);
    let record = repo
        .get(&p, "project", &snapshot.snapshot_id)
        .await
        .unwrap();
    assert_eq!(repo.save(&p, &record).await.unwrap_err().status, 409);

    *store.total.lock().unwrap() = 40;
    let replayed = service
        .replay(&p, "project", &snapshot.snapshot_id)
        .await
        .unwrap();
    assert_eq!(replayed.rows[0]["total"], json!(40));
    assert_ne!(replayed.snapshot_id, snapshot.snapshot_id);
    assert_eq!(replayed.query_hash, snapshot.query_hash);
    assert_eq!(
        repo.get(&p, "project", &replayed.snapshot_id)
            .await
            .unwrap()
            .replay_of
            .as_deref(),
        Some(snapshot.snapshot_id.as_str())
    );
    let other = reader("other", "tenant");
    assert_eq!(
        service
            .get_snapshot(&other, "project", &snapshot.snapshot_id)
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        service
            .get_snapshot(&p, "project", "../secret")
            .await
            .unwrap_err()
            .status,
        400
    );
    auth.allow("editor");
    assert_eq!(
        service
            .get_snapshot(&p, "project", &snapshot.snapshot_id)
            .await
            .unwrap_err()
            .status,
        403
    );
    auth.revoke_all();
    assert_eq!(
        service
            .replay(&p, "project", &snapshot.snapshot_id)
            .await
            .unwrap_err()
            .status,
        403
    );
}

#[test]
fn advanced_analytics_computes_key_influencers_in_process() {
    let mut rows = Vec::new();
    for (region, segment, yes, no) in [
        ("West", "Consumer", 80, 20),
        ("West", "Corporate", 60, 40),
        ("East", "Consumer", 40, 60),
        ("East", "Corporate", 20, 80),
        ("South", "Consumer", 41, 59),
        ("South", "Corporate", 19, 81),
    ] {
        rows.push(json!({"outcome": "Yes", "members": [region, segment], "count": yes}));
        rows.push(json!({"outcome": "No", "members": [region, segment], "count": no}));
    }
    let result = advanced::compute(&json!({
        "operation": "key_influencers",
        "factors": ["Region", "Segment"],
        "target": "Yes",
        "rows": rows,
    }))
    .unwrap();
    assert_eq!(result["model"]["converged"], true);
    assert_eq!(result["influencers"][0]["member"], "West");
    let rejected = advanced::compute(&json!({"operation": "sql"})).unwrap_err();
    assert_eq!(rejected.status, 400);
}

struct FakeBatchExecutor;

#[async_trait]
impl BatchQueryExecutor for FakeBatchExecutor {
    async fn execute_query_batch(&self, queries: &[Value]) -> ServiceResult<Vec<DatasetResult>> {
        let mut out = Vec::with_capacity(queries.len());
        for query in queries {
            let alias = query["select"][0]["alias"].as_str().unwrap_or("");
            let rows = if alias == "segment" {
                vec![
                    json!({"segment": "Consumer", "Revenue": 700})
                        .as_object()
                        .unwrap()
                        .clone(),
                    json!({"segment": "Corporate", "Revenue": 500})
                        .as_object()
                        .unwrap()
                        .clone(),
                ]
            } else {
                vec![
                    json!({"churn": "Yes", "Revenue": 840})
                        .as_object()
                        .unwrap()
                        .clone(),
                    json!({"churn": "No", "Revenue": 360})
                        .as_object()
                        .unwrap()
                        .clone(),
                ]
            };
            out.push(DatasetResult {
                name: "orders".to_owned(),
                columns: vec![alias.to_owned(), "Revenue".to_owned()],
                rows,
                has_more: false,
            });
        }
        Ok(out)
    }
}

#[tokio::test]
async fn decomposition_recommends_highest_branch() {
    let executor: Arc<dyn BatchQueryExecutor> = Arc::new(FakeBatchExecutor);
    let body = json!({
        "operation": "decomposition",
        "mode": "high",
        "value": "Revenue",
        "path": [{"field": {"name": "region"}, "value": "West"}],
        "candidates": [
            {"alias": "segment", "field": {"name": "segment"}},
            {"alias": "churn", "field": {"name": "churn"}}
        ],
        "query": {
            "from_datasource": "orders",
            "filters": [],
            "group_by": [],
            "sort_by": [],
            "select": [{"alias": "Revenue", "expression": {"kind": "measure_ref", "name": "Revenue"}}]
        }
    });
    let res = advanced::execute(&body, &executor, None).await.unwrap();
    let rec = &res["result"]["recommendation"];
    assert_eq!(rec["alias"], "churn");
    assert_eq!(rec["value"], "Yes");
    assert!((rec["metric"].as_f64().unwrap() - 840.0).abs() < 1e-9);
    assert!((rec["share"].as_f64().unwrap() - 0.7).abs() < 1e-9);
}

#[test]
fn query_specs_serialize_omitted_expression_fields_canonically() {
    let raw = json!({
        "from_datasource": "sales",
        "select": [{"alias": "n", "expression": {
            "kind": "agg", "name": "count",
            "children": [{"kind": "field_ref", "name": "region"}]
        }}]
    });
    let query = dataviz_service_insight::QuerySpec::from_value(&raw).unwrap();
    let expression = &query.to_value()["select"][0]["expression"];
    for node in [expression, &expression["children"][0]] {
        assert_eq!(node["data_type"], "unknown");
        assert_eq!(node["entity"], "");
        assert_eq!(node["op"], "");
    }
}

#[test]
fn context_filters_survive_a_query_round_trip() {
    let filter = |context: Value| {
        json!({"from_datasource": "sales", "filters": [{"op": "eq", "values": ["N"], "context": context,
            "expression": {"kind": "field_ref", "name": "region"}}]})
    };
    let read = |context: Value| dataviz_service_insight::QuerySpec::from_value(&filter(context));
    let marked = read(json!(true)).unwrap();
    let normal = read(json!(false)).unwrap();
    assert_eq!(marked.to_value()["filters"][0]["context"], true);
    assert!(normal.to_value()["filters"][0].get("context").is_none());
    let fingerprint = |query| dataviz_service_insight::query_fingerprint(query).unwrap();
    assert_ne!(fingerprint(&marked), fingerprint(&normal));
    assert!(read(json!("true")).is_err());
}

#[test]
fn planner_applies_max_limit_when_query_and_default_limits_are_omitted() {
    let planner = QueryPlanner::new(QueryPolicy {
        max_limit: Some(250),
        default_limit: None,
        ..QueryPolicy::default()
    });
    let planned = planner.plan(&sum_query()).unwrap();
    assert_eq!(planned.query.limit, Some(250));
    assert_eq!(planned.applied, vec!["max_limit applied: 250"]);
}
