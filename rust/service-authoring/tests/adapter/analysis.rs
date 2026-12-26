use super::*;

const DASHBOARD: &str = "analysis_propose_dashboard";

fn query() -> Value {
    json!({
        "from_datasource":"orders",
        "select":[{
            "expression":{
                "kind":"agg", "name":"sum", "data_type":"integer",
                "children":[{"kind":"field_ref", "name":"amount", "entity":"orders", "data_type":"integer"}]
            },
            "alias":"total"
        }]
    })
}

fn dashboard() -> Value {
    json!({"query":query(),"title":"Visible total"})
}

#[derive(Default)]
struct Analysis {
    runs: AtomicUsize,
    validations: AtomicUsize,
    empty: AtomicBool,
    expired: AtomicBool,
    persistence: AtomicBool,
    deny_validation: AtomicUsize,
}

struct ParsedQuery<'a> {
    analysis: &'a Analysis,
    spec: Value,
}

#[async_trait]
impl AnalysisQuery for ParsedQuery<'_> {
    async fn run(
        &self,
        p: &Principal,
        project: &str,
        version: Option<&str>,
    ) -> ServiceResult<Value> {
        assert_eq!(self.spec, query());
        assert_eq!(p.id, "agent-a");
        assert_eq!(project, PROJECT);
        assert!(version.is_none() || version == Some("project-a-v1"));
        self.analysis.runs.fetch_add(1, SeqCst);
        let rows = if self.analysis.empty.load(SeqCst) {
            json!([])
        } else {
            json!([{"total":20}])
        };
        let expires = if self.analysis.expired.load(SeqCst) {
            now()
        } else {
            p.expires_at
        };
        Ok(
            json!({"snapshot_id":"observed","version_ref":"project-a-v1","rows":rows,"freshness":"unknown","expires_at":expires,"query_hash":"synthetic-hash"}),
        )
    }

    async fn plan_query(&self) -> ServiceResult<Value> {
        Ok(self.spec.clone())
    }
}

#[async_trait]
impl AnalysisService for Analysis {
    async fn persistence_enabled(&self) -> bool {
        self.persistence.load(SeqCst)
    }

    async fn parse_query<'a>(&'a self, raw: &Value) -> ServiceResult<Box<dyn AnalysisQuery + 'a>> {
        if raw.get("raw_sql").is_some() || raw["select"] != query()["select"] {
            return Err(ServiceError::bad_request("private diagnostic"));
        }
        Ok(Box::new(ParsedQuery {
            analysis: self,
            spec: raw.clone(),
        }))
    }

    async fn validate_snapshot(&self, p: &Principal, snapshot: &Value) -> ServiceResult<()> {
        assert_eq!(p.id, "agent-a");
        assert_eq!(snapshot["snapshot_id"], "observed");
        let check = self.validations.fetch_add(1, SeqCst) + 1;
        if check == self.deny_validation.load(SeqCst) {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }
    async fn get_snapshot(&self, _: &Principal, _: &str, id: &str) -> ServiceResult<Value> {
        Ok(json!({"snapshot_id":id}))
    }
    async fn replay(&self, _: &Principal, _: &str, id: &str) -> ServiceResult<Value> {
        Ok(json!({"replayed":id}))
    }
    async fn context(&self, _: &Principal, _: &str, version: Option<&str>) -> ServiceResult<Value> {
        Ok(json!({"version_id":version}))
    }
}

#[async_trait]
impl AnalysisAgent for Analysis {
    async fn answer(
        &self,
        _: &Principal,
        _: &str,
        question: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        Ok(json!({"question":question}))
    }
}

struct Prepared {
    session: McpSession,
    head: Value,
}

#[async_trait]
impl DashboardBridge for Analysis {
    async fn prepare(
        &self,
        session: McpSession,
        project: &str,
        planned: &Value,
        title: &str,
        version: Option<&str>,
    ) -> ServiceResult<Box<dyn PreparedDashboard>> {
        if planned != &query() {
            return Err(ServiceError::bad_request("unsupported query"));
        }
        assert_eq!(title, "Visible total");
        let head = session.inspect_project(project).await?["head"].clone();
        if version.is_some_and(|id| head["id"] != id) {
            return Err(ServiceError::idempotency_conflict("private diagnostic"));
        }
        let context = session.authoring_head_context(project).await?;
        assert_eq!(head["checksum"], context["checksum"]);
        assert_eq!(session.inspect_project(project).await?["head"], head);
        Ok(Box::new(Prepared { session, head }))
    }
}

#[async_trait]
impl PreparedDashboard for Prepared {
    fn version_id(&self) -> &str {
        self.head["id"].as_str().unwrap()
    }
    async fn submit(self: Box<Self>, snapshot: &Value) -> ServiceResult<Value> {
        let visual = json!({
            "visual_id":"observed", "title":"Visible total", "intent":"kpi_card",
            "properties":{
                "analysis_snapshot_id":snapshot["snapshot_id"],
                "analysis_query_hash":snapshot["query_hash"]
            }
        });
        let ops = json!({
            "expected_base_version_id":self.head["id"],
            "expected_base_version":self.head["version_number"],
            "expected_base_checksum":self.head["checksum"],
            "presentation_ops":[{
                "kind":"add", "target":"page", "name":"analysis",
                "payload":{"page_id":"analysis", "name":"Visible total", "visuals":[visual]}
            }],
            "interaction_ops":[{
                "kind":"add", "target":"page", "name":"analysis",
                "payload":{"page_id":"analysis", "filters":[]}
            }]
        });
        let preview = self
            .session
            .preview_operations(PROJECT, ops.clone())
            .await?;
        let proposal = self
            .session
            .request_authoring_proposal(PROJECT, ops, Some(snapshot))
            .await?;
        Ok(json!({"preview":preview,"proposal":proposal}))
    }
}

fn adapter(store: &Arc<Fixture>, analysis: &Arc<Analysis>) -> DataVizMcpAdapter {
    let mut services = store.services();
    services.analysis = Some(analysis.clone());
    services.analysis_agent = Some(analysis.clone());
    services.dashboard_bridge = Some(analysis.clone());
    DataVizMcpAdapter::new(services)
}

#[tokio::test]
async fn observed_dashboard_is_pinned_revalidated_and_charged_once() {
    for granted in [false, true] {
        let store = fixture();
        store.grant.store(granted, SeqCst);
        let analysis = Arc::new(Analysis::default());
        let s = adapter(&store, &analysis).session(&principal());
        let result = s.call(PROJECT, DASHBOARD, dashboard()).await.unwrap();
        assert_eq!(result["snapshot"]["rows"], json!([{"total":20}]));
        assert_eq!(result["snapshot"]["freshness"], "unknown");
        assert_eq!(result["preview"]["base_checksum"], BASE);
        assert_eq!(
            result["proposal"]["status"],
            if granted { "applied" } else { "pending" }
        );
        assert_eq!(analysis.runs.load(SeqCst), 1);
        assert_eq!(
            analysis.validations.load(SeqCst),
            if granted { 4 } else { 3 }
        );
        assert_eq!(store.quota.load(SeqCst), 1);
        let saved = store.saved.lock().await;
        assert_eq!(saved[0].status, "pending");
        let properties = &saved[0].candidate.presentation["pages"][1]["visuals"][0]["properties"];
        assert_eq!(
            properties["analysis_snapshot_id"],
            result["snapshot"]["snapshot_id"]
        );
        assert_eq!(
            properties["analysis_query_hash"],
            result["snapshot"]["query_hash"]
        );
        drop(saved);
        let checked = s.call(PROJECT, "inspect_project", json!({})).await.unwrap();
        assert_eq!(
            checked["head"]["version_number"],
            if granted { 2 } else { 1 }
        );
        assert_eq!(store.quota.load(SeqCst), 2);
    }
}

#[tokio::test]
async fn a_call_its_caller_already_charged_costs_nothing_more() {
    for (name, args) in [
        ("validate_operations", parameter()),
        ("preview_operations", parameter()),
        (PROPOSE, parameter()),
        (DASHBOARD, dashboard()),
    ] {
        for (charged, wanted) in [(false, 1), (true, 0)] {
            let store = fixture();
            let mut adapter = adapter(&store, &Arc::new(Analysis::default()));
            if charged {
                adapter = adapter.with_quota_charged();
            }
            adapter
                .call(&principal(), PROJECT, name, args.clone())
                .await
                .unwrap();
            assert_eq!(store.quota.load(SeqCst), wanted, "{name}");
        }
    }
}

#[tokio::test]
async fn title_identity_scope_and_preflight_failures_never_execute_queries() {
    let store = fixture();
    let analysis = Arc::new(Analysis::default());
    let adapter = adapter(&store, &analysis);
    for scopes in [[Scope::Read], [Scope::Write]] {
        let mut p = principal();
        p.scopes = scopes.into();
        failure(
            &adapter.session(&p),
            DASHBOARD,
            dashboard(),
            "MCP_ACCESS_DENIED",
        )
        .await;
    }
    let s = adapter.session(&principal());
    let mut args = dashboard();
    args["title"] = json!("password=synthetic");
    failure(&s, DASHBOARD, args, "MCP_INVALID_ARGUMENT").await;
    let mut args = dashboard();
    args["version_id"] = json!("old-version");
    failure(&s, DASHBOARD, args, "MCP_STATE_CONFLICT").await;
    let mut args = dashboard();
    args["query"]["parameters"] = json!({"unused":"unsupported"});
    failure(&s, DASHBOARD, args, "MCP_INVALID_ARGUMENT").await;
    failure(
        &s,
        "analysis_query",
        json!({"query":query(),"tenant_id":"other"}),
        "MCP_IDENTITY_SPOOF_REJECTED",
    )
    .await;
    failure(
        &s,
        "analysis_query",
        json!({"query":{"from_datasource":"orders","raw_sql":"SELECT 1"}}),
        "MCP_INVALID_ARGUMENT",
    )
    .await;
    let mut malformed = query();
    malformed["select"][0]["expression"]["raw_sql"] = json!("SELECT 1");
    failure(
        &s,
        "analysis_query",
        json!({"query":malformed}),
        "MCP_INVALID_ARGUMENT",
    )
    .await;
    failure(
        &s,
        DASHBOARD,
        json!({"query":malformed,"title":"Visible total"}),
        "MCP_INVALID_ARGUMENT",
    )
    .await;
    assert_eq!(analysis.runs.load(SeqCst), 0);
    assert!(store.saved.lock().await.is_empty());
}

#[tokio::test]
async fn evidence_is_checked_before_save_and_again_before_apply() {
    for (empty, expired, deny_at, saved) in [
        (true, false, 0, 0),
        (false, true, 0, 0),
        (false, false, 2, 0),
        (false, false, 3, 1),
    ] {
        let store = fixture();
        store.grant.store(true, SeqCst);
        let analysis = Arc::new(Analysis::default());
        analysis.empty.store(empty, SeqCst);
        analysis.expired.store(expired, SeqCst);
        analysis.deny_validation.store(deny_at, SeqCst);
        let s = adapter(&store, &analysis).session(&principal());
        failure(
            &s,
            DASHBOARD,
            dashboard(),
            if empty {
                "MCP_INVALID_ARGUMENT"
            } else {
                "MCP_ACCESS_DENIED"
            },
        )
        .await;
        assert_eq!(store.saved.lock().await.len(), saved);
        assert!(store.applied.lock().await.is_empty());
        assert_eq!(store.quota.load(SeqCst), 1);
    }
}

#[tokio::test]
async fn analysis_delegates_only_to_configured_services_and_native_origin_skips_quota() {
    let store = fixture();
    let s = store.session();
    failure(&s, DASHBOARD, dashboard(), "MCP_ANALYSIS_UNAVAILABLE").await;
    failure(
        &s,
        "analysis_answer",
        json!({"question":"total"}),
        "MCP_AGENT_UNAVAILABLE",
    )
    .await;
    failure(
        &s,
        "knowledge_search",
        json!({"search":"runbook"}),
        "MCP_KNOWLEDGE_UNAVAILABLE",
    )
    .await;
    let analysis = Arc::new(Analysis::default());
    let s = adapter(&store, &analysis)
        .with_origin(ProposalOrigin::NativeAgent)
        .session(&principal());
    let q = store.quota.load(SeqCst);
    for name in ["analysis_get_snapshot", "analysis_replay"] {
        failure(
            &s,
            name,
            json!({"snapshot_id":"observed"}),
            "MCP_ANALYSIS_UNAVAILABLE",
        )
        .await;
    }
    analysis.persistence.store(true, SeqCst);
    for (name, key) in [
        ("analysis_get_snapshot", "snapshot_id"),
        ("analysis_replay", "replayed"),
    ] {
        let result = s
            .call(PROJECT, name, json!({"snapshot_id":"observed"}))
            .await
            .unwrap();
        assert_eq!(result[key], "observed");
    }
    let result = s
        .call(PROJECT, "analysis_query", json!({"query":query()}))
        .await
        .unwrap();
    assert_eq!(result["rows"], json!([{"total":20}]));
    assert_eq!(
        s.call(PROJECT, "analysis_context", json!({"version_id":"v1"}))
            .await
            .unwrap()["version_id"],
        "v1"
    );
    assert_eq!(
        s.call(PROJECT, "analysis_answer", json!({"question":"total"}))
            .await
            .unwrap()["question"],
        "total"
    );
    assert_eq!(
        s.call(PROJECT, PROPOSE, parameter()).await.unwrap()["origin"],
        "native_agent"
    );
    assert_eq!(store.quota.load(SeqCst), q);
}
