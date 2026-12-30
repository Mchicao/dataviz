use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_server::adapters::{
    AdvancedAnalyticsAdapter, AuthorizationAdapter, EnterpriseKnowledgeServiceAdapter,
    KnowledgeReadServiceAdapter, ProposalRepositoryAdapter, ProposalReviewStore, metric_context,
    validate_metric,
};
use dataviz_service_core::{Principal, Scope, ServiceResult, Version};
use dataviz_service_http::{
    AdvancedAnalytics as HttpAdvancedAnalytics, AnalysisQueries, Assignment,
    AuthorizationRepository, AuthorizationService, DocumentWindow,
    EnterpriseKnowledgeService as HttpEnterpriseKnowledgeService, InMemoryAuthorizationRepository,
    KnowledgeReadService as HttpKnowledgeReadService, ProposalRepository as HttpProposalRepository,
    ResourceRef as HttpResourceRef, ResourceScope, Role, Search,
};
use dataviz_service_insight::{
    AgentProposalApprovalRepository, AnalysisDecision, AssetKind, AssetState, DocumentRepository,
    EnterpriseDocument, EnterpriseKnowledgeService as InsightEnterpriseKnowledgeService,
    GovernedMetricContextPort, KnowledgeAsset, KnowledgeReadRepository,
    KnowledgeReadService as InsightKnowledgeReadService, MemoryDocumentRepository,
    ProjectVersionAuthority, VersionRecord, knowledge::models::KNOWLEDGE_SCHEMA_VERSION,
};
use serde_json::{Map, Value, json};

fn fixed_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap()
}

struct FixedClock;

impl dataviz_service_insight::Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        fixed_time()
    }
}

fn principal(tenant: &str, id: &str, scopes: &[Scope]) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://issuer.example".to_owned(),
        audiences: BTreeSet::new(),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: fixed_time() + Duration::hours(2),
    }
}

fn key_order(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

struct StubKnowledgeRepo {
    assets: Vec<KnowledgeAsset>,
    metric: Map<String, Value>,
}

#[async_trait]
impl KnowledgeReadRepository for StubKnowledgeRepo {
    async fn get_asset(
        &self,
        tenant_id: &str,
        asset_id: &str,
    ) -> ServiceResult<Option<KnowledgeAsset>> {
        Ok(self
            .assets
            .iter()
            .find(|a| a.tenant_id == tenant_id && a.asset_id == asset_id)
            .cloned())
    }

    async fn get_asset_version_ref(
        &self,
        _tenant_id: &str,
        _asset_id: &str,
    ) -> ServiceResult<Option<String>> {
        Ok(Some("ver-1".to_owned()))
    }

    async fn list_assets(
        &self,
        tenant_id: &str,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        let filtered: Vec<KnowledgeAsset> = self
            .assets
            .iter()
            .filter(|a| a.tenant_id == tenant_id && asset_kind.is_none_or(|k| a.asset_kind == k))
            .cloned()
            .collect();
        let has_more = filtered.len() > offset + limit;
        let page = filtered.into_iter().skip(offset).take(limit).collect();
        Ok((page, has_more))
    }

    async fn list_assets_for_scope(
        &self,
        tenant_id: &str,
        _project_id: &str,
        _version_id: Option<&str>,
        asset_kind: Option<AssetKind>,
        limit: usize,
        offset: usize,
    ) -> ServiceResult<(Vec<KnowledgeAsset>, bool)> {
        self.list_assets(tenant_id, asset_kind, limit, offset).await
    }

    async fn describe_metric_for_scope(
        &self,
        _tenant_id: &str,
        _metric_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
        _lineage_limit: usize,
    ) -> ServiceResult<Map<String, Value>> {
        Ok(self.metric.clone())
    }
}

struct StubVersionAuthority;

#[async_trait]
impl ProjectVersionAuthority for StubVersionAuthority {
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
}

async fn setup_auth() -> (Arc<AuthorizationAdapter>, Principal) {
    let repo = Arc::new(InMemoryAuthorizationRepository::default());
    let repo_trait: Arc<dyn AuthorizationRepository> = repo.clone();
    let svc = Arc::new(AuthorizationService::new(repo_trait.clone(), false));
    svc.grant(
        &Assignment {
            principal_id: "alice".to_owned(),
            tenant_id: "tenant-a".to_owned(),
            scope: ResourceScope::Project,
            resource_id: "proj-1".to_owned(),
            issuer: None,
        },
        Role::Owner,
    )
    .await
    .unwrap();
    let adapter = Arc::new(AuthorizationAdapter::new(svc, repo_trait));
    let alice = principal("tenant-a", "alice", &[Scope::Read, Scope::Write]);
    (adapter, alice)
}

#[tokio::test]
async fn knowledge_read_and_metric_context_match_python_envelopes_and_hash() {
    let (auth, alice) = setup_auth().await;
    let asset = KnowledgeAsset {
        schema_version: KNOWLEDGE_SCHEMA_VERSION.to_owned(),
        asset_id: "11111111-1111-1111-1111-111111111111".to_owned(),
        tenant_id: "tenant-a".to_owned(),
        asset_kind: AssetKind::Metric,
        natural_key: "11111111-1111-1111-1111-111111111111:metrics/m1".to_owned(),
        display_name: "Revenue".to_owned(),
        description: None,
        content_fingerprint: "b".repeat(64),
        origin_kind: "native".to_owned(),
        first_seen_at: fixed_time(),
        last_seen_at: fixed_time(),
        state: AssetState::Active,
        created_by: "alice".to_owned(),
    };
    let mut metric = Map::new();
    metric.insert(
        "metric".to_owned(),
        json!({
            "metric_id": "m1",
            "name": "Revenue",
            "canonical_version_id": "ver-1"
        }),
    );
    metric.insert("used_by".to_owned(), json!([]));
    metric.insert("business_rules".to_owned(), json!([]));
    metric.insert("insights".to_owned(), json!([]));

    let repo = Arc::new(StubKnowledgeRepo {
        assets: vec![asset.clone()],
        metric,
    });
    let inner = Arc::new(InsightKnowledgeReadService::with_clock(
        auth,
        repo,
        Some(Arc::new(StubVersionAuthority)),
        Arc::new(FixedClock),
    ));
    let adapter = KnowledgeReadServiceAdapter::new(inner.clone());
    let resource = HttpResourceRef::project(&alice, "proj-1");

    let list = adapter
        .list_assets(&alice, &resource, Some("metric"), 10, 0)
        .await
        .unwrap();
    assert_eq!(
        key_order(&list),
        vec![
            "schema_version",
            "as_of",
            "tenant_id",
            "asset_kind",
            "limit",
            "offset",
            "has_more",
            "items"
        ]
    );
    assert_eq!(list["as_of"], "2026-05-01T12:00:00Z");
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    let single = adapter
        .get_asset(&alice, &resource, &asset.asset_id)
        .await
        .unwrap();
    assert_eq!(
        key_order(&single),
        vec!["schema_version", "as_of", "tenant_id", "asset"]
    );

    let metric_env = adapter.get_metric(&alice, &resource, "m1").await.unwrap();
    assert_eq!(
        key_order(&metric_env),
        vec![
            "schema_version",
            "as_of",
            "tenant_id",
            "metric",
            "used_by",
            "business_rules",
            "insights",
            "lineage_depth",
            "lineage_truncated"
        ]
    );

    let port = GovernedMetricContextPort::new(inner);
    let decision = AnalysisDecision {
        action: "knowledge".to_owned(),
        query: None,
        metric_id: Some("m1".to_owned()),
        search: None,
        answer: None,
        citations: Vec::new(),
        snapshot_id: None,
        title: None,
    };
    let ctx = metric_context(&port, &alice, "proj-1", &decision)
        .await
        .unwrap();
    assert_eq!(ctx["kind"], "governed_metric");
    assert_eq!(ctx["metric_id"], "m1");
    assert_eq!(
        ctx["reference"],
        "metric:2a4e856c11f3ae1b9530045af724f43587d4da3033e1c66c5d5cd7820f10186d"
    );
    validate_metric(&port, &alice, "proj-1", &ctx)
        .await
        .unwrap();
}

#[tokio::test]
async fn enterprise_knowledge_adapter_indexes_searches_and_windows_private_docs() {
    let (auth, alice) = setup_auth().await;
    let docs = Arc::new(MemoryDocumentRepository::default());
    let inner = Arc::new(InsightEnterpriseKnowledgeService::with_clock(
        auth,
        docs,
        Arc::new(FixedClock),
    ));
    let adapter = EnterpriseKnowledgeServiceAdapter::new(inner);
    let resource = HttpResourceRef::project(&alice, "proj-1");

    let indexed = adapter
        .index_private(
            &alice,
            &resource,
            json!({
                "document_id": "notes-1",
                "title": "Revenue Notes",
                "text": "Quarterly revenue grew strongly in West region.",
                "source_url": "https://docs.example.com/revenue-notes",
                "content_checksum": null
            }),
        )
        .await
        .unwrap();
    let source_id = indexed["source_id"].as_str().unwrap().to_owned();
    assert_eq!(indexed["document_id"], "notes-1");

    let passages = adapter
        .search_passages(
            &alice,
            &resource,
            Search {
                query: "revenue",
                limit: 5,
                source_ids: None,
                kinds: None,
                include_context: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(passages["items"].as_array().unwrap().len(), 1);

    let window = adapter
        .get_document_window(
            &alice,
            &resource,
            DocumentWindow {
                source_id: &source_id,
                document_id: "notes-1",
                chunk_id: None,
                neighbor_chunks: 1,
                char_start: 0,
                max_chars: 200,
            },
        )
        .await
        .unwrap();
    assert_eq!(window["document_id"], "notes-1");
    assert_eq!(window["char_start"], 0);
}

fn issue(text: &str) -> EnterpriseDocument {
    EnterpriseDocument {
        id: "OPS-1".to_owned(),
        source_id: "jira".to_owned(),
        title: "Incident".to_owned(),
        text: text.to_owned(),
        source_url: "https://docs.example.com/ops-1".to_owned(),
        kind: "issue".to_owned(),
        updated_at: None,
        observed_at: fixed_time(),
        expires_at: None,
        readers: vec!["alice".to_owned()],
    }
}

#[tokio::test]
async fn enterprise_knowledge_adapter_revokes_one_source_for_its_connection_managers() {
    let (auth, alice) = setup_auth().await;
    let docs = Arc::new(MemoryDocumentRepository::default());
    for (tenant, project) in [
        ("tenant-a", "proj-1"),
        ("tenant-a", "proj-2"),
        ("tenant-b", "proj-1"),
    ] {
        docs.replace_source(tenant, project, "jira", &[issue("Outage in West region.")])
            .await
            .unwrap();
    }
    let adapter = EnterpriseKnowledgeServiceAdapter::new(Arc::new(
        InsightEnterpriseKnowledgeService::with_clock(auth, docs.clone(), Arc::new(FixedClock)),
    ));
    let resource = HttpResourceRef::project(&alice, "proj-1");
    let private = adapter
        .index_private(
            &alice,
            &resource,
            json!({
                "document_id": "notes-1",
                "title": "Notes",
                "text": "Outage follow-up.",
                "source_url": "https://docs.example.com/notes",
                "content_checksum": null
            }),
        )
        .await
        .unwrap();
    let private_source = private["source_id"].as_str().unwrap();
    let stored = async |tenant: &str, project: &str, source: &str, document: &str| {
        docs.get_document(tenant, project, "alice", source, document)
            .await
            .unwrap()
            .is_some()
    };

    let both = [Scope::Read, Scope::Write];
    let foreign = principal("tenant-b", "alice", &both);
    for (caller, target) in [
        (principal("tenant-a", "mallory", &both), resource.clone()),
        (
            principal("tenant-a", "alice", &[Scope::Read]),
            resource.clone(),
        ),
        (foreign.clone(), resource.clone()),
        (
            foreign.clone(),
            HttpResourceRef::project(&foreign, "proj-1"),
        ),
        (alice.clone(), HttpResourceRef::project(&alice, "proj-2")),
    ] {
        let refused = adapter
            .revoke_source(&caller, &target, "jira")
            .await
            .unwrap_err();
        assert_eq!(refused.status, 403);
    }
    for invalid in ["", " ", "a\0b", private_source] {
        let refused = adapter
            .revoke_source(&alice, &resource, invalid)
            .await
            .unwrap_err();
        assert_eq!(refused.status, 400);
    }
    assert!(stored("tenant-a", "proj-1", "jira", "OPS-1").await);

    adapter
        .revoke_source(&alice, &resource, "jira")
        .await
        .unwrap();
    assert!(!stored("tenant-a", "proj-1", "jira", "OPS-1").await);
    assert!(stored("tenant-a", "proj-2", "jira", "OPS-1").await);
    assert!(stored("tenant-b", "proj-1", "jira", "OPS-1").await);
    assert!(stored("tenant-a", "proj-1", private_source, "notes-1").await);
}

struct StubProposalStore;

#[async_trait]
impl ProposalReviewStore for StubProposalStore {
    async fn list_agent_proposals(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        Ok(vec![json!({"tenant": tenant, "project": project})])
    }

    async fn agent_proposal_detail(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        Ok(json!({"tenant": tenant, "project": project, "proposal_id": proposal_id}))
    }

    async fn review_agent_proposal(
        &self,
        _tenant: &str,
        _project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        Ok(json!({
            "proposal_id": proposal_id,
            "proposal_sha256": "c".repeat(64),
            "base_checksum": "d".repeat(64)
        }))
    }

    async fn reject_agent_proposal(
        &self,
        _tenant: &str,
        _project: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<Value> {
        Ok(json!({
            "proposal_id": proposal_id,
            "rejected_by": principal_id,
            "proposal_sha256": expected_sha256
        }))
    }
}

struct StubApprovalRepo;

#[async_trait]
impl AgentProposalApprovalRepository for StubApprovalRepo {
    async fn approve_agent_proposal_to_draft(
        &self,
        _tenant_id: &str,
        _proposal_id: &str,
        _approver_id: &str,
        _confirm_destructive: bool,
        _confirm_high_cost: bool,
    ) -> ServiceResult<Version> {
        Ok(Version {
            id: "ver-2".to_owned(),
            project_id: "proj-1".to_owned(),
            version_number: 2,
            checksum: "e".repeat(64),
            is_active: true,
            created_at: fixed_time(),
        })
    }
}

#[tokio::test]
async fn proposal_adapter_approves_human_and_rejects_agent_principal() {
    let adapter =
        ProposalRepositoryAdapter::new(Arc::new(StubProposalStore), Arc::new(StubApprovalRepo));
    assert_eq!(
        adapter
            .list_agent_proposals("tenant-a", "proj-1")
            .await
            .unwrap(),
        [json!({"tenant": "tenant-a", "project": "proj-1"})]
    );
    let human = principal("tenant-a", "alice", &[Scope::Write]);
    let approved = adapter
        .approve_proposal(
            &human,
            "proj-1",
            "prop-1",
            json!({"confirm_destructive": false, "confirm_high_cost": true}),
        )
        .await
        .unwrap();
    assert_eq!(approved["id"], "ver-2");
    assert_eq!(approved["version_number"], 2);
    assert_eq!(approved["created_at"], "2026-05-01T12:00:00Z");

    let agent = principal("tenant-a", "agent:bot", &[Scope::Write]);
    let err = adapter
        .approve_proposal(&agent, "proj-1", "prop-1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "APPROVAL_REJECTED");
}

struct StubAnalysisQueries {
    calls: Mutex<usize>,
}

#[async_trait]
impl AnalysisQueries for StubAnalysisQueries {
    async fn run(&self, queries: Vec<Value>) -> ServiceResult<Vec<Value>> {
        *self.calls.lock().unwrap() += queries.len();
        let mut out = Vec::with_capacity(queries.len());
        for _ in queries {
            let mut rows = Vec::new();
            for (region, yes, no) in [("West", 80, 20), ("East", 40, 60)] {
                rows.push(json!({"outcome": "Yes", "region": region, "cnt": yes}));
                rows.push(json!({"outcome": "No", "region": region, "cnt": no}));
            }
            out.push(json!({
                "name": "sales",
                "columns": ["outcome", "region", "cnt"],
                "rows": rows,
                "has_more": false
            }));
        }
        Ok(out)
    }

    async fn model(&self) -> ServiceResult<Value> {
        Ok(json!({
            "metrics": [],
            "entities": [
                {
                    "name": "sales",
                    "fields": [
                        {"name": "outcome", "data_type": "string", "expression": null},
                        {"name": "region", "data_type": "string", "expression": null},
                        {"name": "cnt", "data_type": "integer", "expression": null}
                    ]
                }
            ]
        }))
    }
}

#[tokio::test]
async fn advanced_analytics_adapter_bridges_borrowed_queries_to_rust_engine() {
    let adapter = AdvancedAnalyticsAdapter::new();
    let queries = StubAnalysisQueries {
        calls: Mutex::new(0),
    };
    let outcome = json!({"kind": "field_ref", "name": "outcome", "entity": "sales"});
    let region = json!({"kind": "field_ref", "name": "region", "entity": "sales"});
    let request = json!({
        "operation": "key_influencers",
        "query": {
            "from_datasource": "sales",
            "select": [
                {"expression": outcome, "alias": "outcome"},
                {"expression": region, "alias": "region"},
                {"expression": {"kind": "agg", "name": "count", "children": [outcome]}, "alias": "cnt"}
            ],
            "filters": [],
            "group_by": [outcome, region],
            "sort_by": [],
            "parameters": {},
            "selections": []
        },
        "outcome": "outcome",
        "target": "Yes",
        "factors": ["region"],
        "count": "cnt"
    });
    let payload = adapter.execute(request, &queries).await.unwrap();
    assert_eq!(payload["operation"], "key_influencers");
    assert_eq!(payload["input_rows"], 4);
    assert_eq!(payload["result"]["total"], 200.0);
    assert_eq!(payload["result"]["hits"], 120.0);
    assert_eq!(*queries.calls.lock().unwrap(), 1);
}
