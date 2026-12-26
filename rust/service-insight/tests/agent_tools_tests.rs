use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult, Version};
use dataviz_service_insight::{
    AgentProposalApprovalRepository, AnalysisDecision, AnalysisProvider, AnalysisService,
    AssistantRequest, AuthoringAdapterFactory, AuthoringAdapterPort, AuthoringProposalRequest,
    AuthoringStore, AuthorizationPort, DashboardProposalBridge, DatasetResult,
    KnowledgeContextPort, ModelProvider, NativeAnalysisAgent, OperationsPreviewRequest, QuerySpec,
    ResourceRef, VersionRecord, ZaiAnalysisProvider, ZaiSettings, approve_proposal, propose,
};
use serde_json::{Map, Value, json};

#[derive(Default)]
struct AllowAllAuth {
    revoked: Mutex<bool>,
}

#[async_trait]
impl AuthorizationPort for AllowAllAuth {
    async fn authorize(
        &self,
        principal: &Principal,
        _permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()> {
        if principal.tenant_id != resource.tenant_id
            || *self.revoked.lock().unwrap_or_else(PoisonError::into_inner)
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
        Ok((BTreeSet::new(), BTreeSet::new()))
    }
}

struct StubStore {
    model_name: Mutex<String>,
    rows: Mutex<Vec<Map<String, Value>>>,
    executions: Mutex<usize>,
}

#[async_trait]
impl AuthoringStore for StubStore {
    async fn get_authoring_state(
        &self,
        _tenant_id: &str,
        _project_id: &str,
    ) -> ServiceResult<Map<String, Value>> {
        let name = self
            .model_name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut head = Map::new();
        head.insert("id".to_owned(), json!("v1"));
        head.insert("semantic".to_owned(), json!({"name": name, "entities": []}));
        let mut state = Map::new();
        state.insert("head".to_owned(), Value::Object(head));
        Ok(state)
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
        let rows = self
            .rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let columns = rows
            .first()
            .map(|r| r.keys().cloned().collect())
            .unwrap_or_else(|| vec!["total".to_owned()]);
        Ok(DatasetResult {
            name: "orders".to_owned(),
            columns,
            rows,
            has_more: false,
        })
    }

    async fn authorization_grants(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(BTreeSet<String>, BTreeSet<String>)> {
        Ok((BTreeSet::new(), BTreeSet::new()))
    }
}

fn principal(scopes: &[Scope]) -> Principal {
    Principal {
        id: "reader".to_owned(),
        tenant_id: "tenant".to_owned(),
        issuer: "https://issuer.test".to_owned(),
        audiences: BTreeSet::new(),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc.with_ymd_and_hms(2035, 1, 1, 0, 0, 0).unwrap(),
    }
}

fn sample_sum_query() -> Value {
    json!({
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
    })
}

#[test]
fn dashboard_query_rejects_only_non_zero_offsets() {
    let mut query = QuerySpec::from_value(&sample_sum_query()).unwrap();
    assert!(query.offset.is_none());
    DashboardProposalBridge::validate_query(&query).unwrap();
    query.offset = Some(0);
    DashboardProposalBridge::validate_query(&query).unwrap();
    query.offset = Some(10);
    query.limit = Some(5);
    let error = DashboardProposalBridge::validate_query(&query).unwrap_err();
    assert_eq!(error.status, 400);
    assert_eq!(
        error.message,
        "La propuesta no admite un desplazamiento de filas distinto de cero."
    );
}

struct FakeApprovalRepo;

#[async_trait]
impl AgentProposalApprovalRepository for FakeApprovalRepo {
    async fn approve_agent_proposal_to_draft(
        &self,
        _tenant_id: &str,
        _proposal_id: &str,
        _approver_id: &str,
        _confirm_destructive: bool,
        _confirm_high_cost: bool,
    ) -> ServiceResult<Version> {
        Ok(Version {
            id: "v2".to_owned(),
            project_id: "project".to_owned(),
            version_number: 2,
            checksum: "b".repeat(64),
            is_active: true,
            created_at: Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap(),
        })
    }
}

#[tokio::test]
async fn approval_requires_human_and_non_empty_ids() {
    let repo = FakeApprovalRepo;
    assert_eq!(
        approve_proposal(&repo, "p1", "", "alice", false, false)
            .await
            .unwrap_err()
            .status,
        409
    );
    assert_eq!(
        approve_proposal(&repo, "p1", "tenant", "agent:bot", false, false)
            .await
            .unwrap_err()
            .status,
        409
    );
    let version = approve_proposal(&repo, "p1", "tenant", "alice", false, false)
        .await
        .unwrap();
    assert_eq!(version.version_number, 2);
}

#[test]
fn zai_settings_rejects_paid_endpoint_and_redacts_key() {
    let err = ZaiSettings::from_values(Some("https://evil.example/v1"), "sk-secret", None, None)
        .unwrap_err();
    assert_eq!(err.status, 400);
    let settings = ZaiSettings::from_values(None, "sk-super-secret", None, None).unwrap();
    let debug = format!("{settings:?}");
    assert!(!debug.contains("sk-super-secret"));
    assert_eq!(settings.public_config()["configured"], true);
}

struct FakeModelProvider {
    content: String,
    calls: Mutex<usize>,
}

#[async_trait]
impl ModelProvider for FakeModelProvider {
    async fn complete(&self, _settings: &ZaiSettings, _payload: &Value) -> ServiceResult<Value> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": self.content}
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
        }))
    }
}

#[tokio::test]
async fn zai_propose_cleans_editor_props_and_validates_bounds() {
    let reply = json!({
        "reply": "Propuesta lista",
        "presentation_ops": [{
            "kind": "add",
            "target": "visual",
            "name": "v1",
            "page_id": "p1",
            "payload": {
                "visual_id": "v1",
                "intent": "kpi_card",
                "title": "Ventas",
                "geometry": {"x": 20, "y": 20, "width": 200, "height": 120},
                "bindings": [{"binding_id": "b1", "field_name": "Sales", "role": "value"}],
                "properties": {"editor_name": "spoofed", "custom": true}
            }
        }]
    });
    let provider: Arc<dyn ModelProvider> = Arc::new(FakeModelProvider {
        content: serde_json::to_string(&reply).unwrap(),
        calls: Mutex::new(0),
    });
    let request = AssistantRequest {
        prompt: "Agrega KPI de ventas".to_owned(),
        model: "glm-5.3".to_owned(),
        thinking: "high".to_owned(),
        base_version: 1,
        page_id: "p1".to_owned(),
        selected_visual_id: None,
        semantic_model: json!({
            "entities": [{"name": "Orders", "fields": [{"name": "Sales", "data_type": "decimal"}]}],
            "metrics": []
        }),
        presentation: json!({
            "doc_id": "doc-1",
            "pages": [{"page_id": "p1", "width": 1280, "height": 720, "visuals": []}]
        }),
        history: Vec::new(),
    };
    let result = propose(&request, &ZaiSettings::default(), &provider)
        .await
        .unwrap();
    let props = &result["presentation"]["pages"][0]["visuals"][0]["properties"];
    assert_eq!(props["editor_name"], "v1");
    assert_eq!(props["custom"], true);
    assert_eq!(result["usage"]["source"], "provider_reported");
}

struct ScriptedAnalysisProvider {
    name: String,
    calls: Mutex<usize>,
    mode: &'static str,
}

#[async_trait]
impl AnalysisProvider for ScriptedAnalysisProvider {
    fn name(&self) -> String {
        self.name.clone()
    }

    async fn decide(&self, context: &Value) -> ServiceResult<AnalysisDecision> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let obs = context["observations"].as_array().unwrap();
        match self.mode {
            "query_then_answer" => {
                if obs.is_empty() {
                    return Ok(AnalysisDecision {
                        action: "query".to_owned(),
                        query: Some(sample_sum_query()),
                        metric_id: None,
                        search: None,
                        answer: None,
                        citations: Vec::new(),
                        snapshot_id: None,
                        title: None,
                    });
                }
                let ev_id = obs[0]["payload"]["evidence"][0]["evidence_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                Ok(AnalysisDecision {
                    action: "answer".to_owned(),
                    query: None,
                    metric_id: None,
                    search: None,
                    answer: Some("Total visible: 20.".to_owned()),
                    citations: vec![ev_id],
                    snapshot_id: None,
                    title: None,
                })
            }
            "bad_citation" => {
                if obs.is_empty() {
                    return Ok(AnalysisDecision {
                        action: "query".to_owned(),
                        query: Some(sample_sum_query()),
                        metric_id: None,
                        search: None,
                        answer: None,
                        citations: Vec::new(),
                        snapshot_id: None,
                        title: None,
                    });
                }
                Ok(AnalysisDecision {
                    action: "answer".to_owned(),
                    query: None,
                    metric_id: None,
                    search: None,
                    answer: Some("Total inventado".to_owned()),
                    citations: vec!["proposal:fake".to_owned()],
                    snapshot_id: None,
                    title: None,
                })
            }
            _ => Ok(AnalysisDecision {
                action: "query".to_owned(),
                query: Some(sample_sum_query()),
                metric_id: None,
                search: None,
                answer: None,
                citations: Vec::new(),
                snapshot_id: None,
                title: None,
            }),
        }
    }
}

struct RevokingKnowledgePort(Arc<AllowAllAuth>);

#[async_trait]
impl KnowledgeContextPort for RevokingKnowledgePort {
    async fn read_context(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _decision: &AnalysisDecision,
    ) -> ServiceResult<Value> {
        *self
            .0
            .revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        Ok(json!({"reference": "document:1", "payload": {"text": "private"}}))
    }

    async fn validate_context(
        &self,
        _principal: &Principal,
        _project_id: &str,
        _context: &Value,
    ) -> ServiceResult<()> {
        Ok(())
    }
}

struct KnowledgeOnceProvider;

#[async_trait]
impl AnalysisProvider for KnowledgeOnceProvider {
    fn name(&self) -> String {
        "fixture:knowledge".to_owned()
    }

    async fn decide(&self, _context: &Value) -> ServiceResult<AnalysisDecision> {
        Ok(AnalysisDecision {
            action: "knowledge".to_owned(),
            query: None,
            metric_id: None,
            search: Some("incident".to_owned()),
            answer: None,
            citations: Vec::new(),
            snapshot_id: None,
            title: None,
        })
    }
}

#[tokio::test]
async fn native_agent_checks_citations_budget_and_revocation() {
    let auth = Arc::new(AllowAllAuth::default());
    let mut row = Map::new();
    row.insert("total".to_owned(), json!(20));
    let store = Arc::new(StubStore {
        model_name: Mutex::new("Orders".to_owned()),
        rows: Mutex::new(vec![row]),
        executions: Mutex::new(0),
    });
    let analysis =
        Arc::new(AnalysisService::new(auth.clone(), store.clone(), None, 300, None, None).unwrap());
    let p = principal(&[Scope::Read]);

    let ok_agent = NativeAnalysisAgent::new(
        analysis.clone(),
        Arc::new(ScriptedAnalysisProvider {
            name: "fixture:ok".to_owned(),
            calls: Mutex::new(0),
            mode: "query_then_answer",
        }),
        None,
        None,
        None,
        6,
    )
    .unwrap();
    let answer = ok_agent
        .answer(&p, "project", "Total?", None)
        .await
        .unwrap();
    assert_eq!(answer["status"], "answered");
    assert_eq!(answer["steps"], 2);
    assert_eq!(answer["text_validation"], "citations_checked");

    let bad_agent = NativeAnalysisAgent::new(
        analysis.clone(),
        Arc::new(ScriptedAnalysisProvider {
            name: "fixture:bad".to_owned(),
            calls: Mutex::new(0),
            mode: "bad_citation",
        }),
        None,
        None,
        None,
        6,
    )
    .unwrap();
    assert_eq!(
        bad_agent
            .answer(&p, "project", "Total?", None)
            .await
            .unwrap_err()
            .status,
        502
    );

    let loop_agent = NativeAnalysisAgent::new(
        analysis.clone(),
        Arc::new(ScriptedAnalysisProvider {
            name: "fixture:loop".to_owned(),
            calls: Mutex::new(0),
            mode: "loop",
        }),
        None,
        None,
        None,
        2,
    )
    .unwrap();
    assert_eq!(
        loop_agent
            .answer(&p, "project", "Total?", None)
            .await
            .unwrap_err()
            .status,
        409
    );

    let fake_model: Arc<dyn ModelProvider> = Arc::new(FakeModelProvider {
        content: r#"{"action":"answer","answer":"No tengo evidencia","citations":[]}"#.to_owned(),
        calls: Mutex::new(0),
    });
    let zai_agent = NativeAnalysisAgent::new(
        analysis.clone(),
        Arc::new(ZaiAnalysisProvider::new(ZaiSettings::default(), fake_model)),
        None,
        None,
        None,
        6,
    )
    .unwrap();
    let empty_ans = zai_agent
        .answer(&p, "project", "Total?", None)
        .await
        .unwrap();
    assert_eq!(empty_ans["status"], "insufficient_evidence");

    *store.model_name.lock().unwrap() = "x".repeat(300_000);
    let oversized_provider = Arc::new(ScriptedAnalysisProvider {
        name: "fixture:uncalled".to_owned(),
        calls: Mutex::new(0),
        mode: "query_then_answer",
    });
    let oversized_agent = NativeAnalysisAgent::new(
        analysis.clone(),
        oversized_provider.clone(),
        None,
        None,
        None,
        6,
    )
    .unwrap();
    assert_eq!(
        oversized_agent
            .answer(&p, "project", "Total?", None)
            .await
            .unwrap_err()
            .status,
        413
    );
    assert_eq!(*oversized_provider.calls.lock().unwrap(), 0);

    *store.model_name.lock().unwrap() = "Orders".to_owned();
    let revoke_agent = NativeAnalysisAgent::new(
        analysis,
        Arc::new(KnowledgeOnceProvider),
        Some(Arc::new(RevokingKnowledgePort(auth))),
        None,
        None,
        6,
    )
    .unwrap();
    assert_eq!(
        revoke_agent
            .answer(&p, "project", "Incident?", None)
            .await
            .unwrap_err()
            .status,
        403
    );
}

struct RacingAdapter {
    checksum: Mutex<String>,
}

#[async_trait]
impl AuthoringAdapterPort for RacingAdapter {
    async fn inspect_project(&self, _project_id: &str) -> ServiceResult<Map<String, Value>> {
        let checksum = self
            .checksum
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut head = Map::new();
        head.insert("id".to_owned(), json!("v1"));
        head.insert("version_number".to_owned(), json!(1));
        head.insert("checksum".to_owned(), json!(checksum));
        let mut out = Map::new();
        out.insert("head".to_owned(), Value::Object(head));
        Ok(out)
    }

    async fn authoring_head_context(&self, _project_id: &str) -> ServiceResult<Map<String, Value>> {
        let mut out = Map::new();
        out.insert("semantic".to_owned(), json!({"name": "Orders"}));
        out.insert("interaction".to_owned(), json!({"doc_id": "project"}));
        Ok(out)
    }

    async fn preview_operations(
        &self,
        _request: &OperationsPreviewRequest<'_>,
    ) -> ServiceResult<Map<String, Value>> {
        let current = self
            .checksum
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        *self.checksum.lock().unwrap_or_else(PoisonError::into_inner) = "b".repeat(64);
        let mut out = Map::new();
        out.insert("base_checksum".to_owned(), json!(current));
        out.insert("base_version".to_owned(), json!(1));
        Ok(out)
    }

    async fn request_authoring_proposal(
        &self,
        _request: &AuthoringProposalRequest<'_>,
    ) -> ServiceResult<Map<String, Value>> {
        let current = self
            .checksum
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut out = Map::new();
        out.insert("base_checksum".to_owned(), json!(current));
        Ok(out)
    }
}

struct RacingFactory(Arc<RacingAdapter>);

impl AuthoringAdapterFactory for RacingFactory {
    fn create(&self, _principal: &Principal) -> Arc<dyn AuthoringAdapterPort> {
        self.0.clone()
    }
}

#[tokio::test]
async fn dashboard_bridge_rejects_head_change_between_preview_and_proposal() {
    let auth = Arc::new(AllowAllAuth::default());
    let mut row = Map::new();
    row.insert("total".to_owned(), json!(20));
    let store = Arc::new(StubStore {
        model_name: Mutex::new("Orders".to_owned()),
        rows: Mutex::new(vec![row]),
        executions: Mutex::new(0),
    });
    let analysis = AnalysisService::new(auth, store, None, 300, None, None).unwrap();
    let p = principal(&[Scope::Read, Scope::Write]);
    let query = QuerySpec::from_value(&sample_sum_query()).unwrap();
    let snapshot = analysis
        .run(&p, "project", &query, None, None)
        .await
        .unwrap();
    let adapter = Arc::new(RacingAdapter {
        checksum: Mutex::new("a".repeat(64)),
    });
    let bridge = DashboardProposalBridge::new(Arc::new(RacingFactory(adapter)), None);
    let err = bridge
        .submit(&p, "project", &snapshot, &query, "Total", None)
        .await
        .unwrap_err();
    assert_eq!(err.status, 409);
}
