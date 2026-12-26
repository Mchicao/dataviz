use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_authoring as mcp;
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use dataviz_service_insight as insight;
use dataviz_service_store as store;
use serde_json::{Map, Value, json};

pub(super) struct Analysis(pub(super) Arc<insight::AnalysisService>);

pub(super) struct PlanRoundTripVerifier;

impl insight::RoundTripVerifier for PlanRoundTripVerifier {
    fn compile_visual_query(
        &self,
        semantic: &Value,
        inherited_interaction: &Value,
        project_id: &str,
        page: &Value,
        visual_id: &str,
        filters: &[Value],
    ) -> ServiceResult<Option<insight::QuerySpec>> {
        let page_id = page
            .get("page_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let presentation = json!({
            "schema_version": "1.0.0",
            "doc_id": project_id,
            "title": page.get("name").and_then(Value::as_str).unwrap_or(project_id),
            "pages": [page],
        });
        let mut interaction = inherited_interaction.clone();
        if let Some(obj) = interaction.as_object_mut() {
            obj.entry("schema_version".to_owned())
                .or_insert_with(|| json!("1.1.0"));
            obj.entry("doc_id".to_owned())
                .or_insert_with(|| json!(project_id));
            let pages = obj.entry("pages".to_owned()).or_insert_with(|| json!([]));
            if let Some(arr) = pages.as_array_mut() {
                if let Some(existing) = arr
                    .iter_mut()
                    .find(|item| item.get("page_id").and_then(Value::as_str) == Some(page_id))
                    && let Some(existing_obj) = existing.as_object_mut()
                {
                    existing_obj.insert("filters".to_owned(), json!(filters));
                } else {
                    arr.push(json!({
                        "page_id": page_id,
                        "filters": filters,
                    }));
                }
            }
        }
        let ir = store::CanonicalIr::parse(semantic, &presentation, &interaction)
            .map_err(ServiceError::bad_request)?;
        let plan = store::compile_render_plan(&ir)?;
        let Some(visuals) = plan.get("visuals").and_then(Value::as_array) else {
            return Ok(None);
        };
        let Some(visual) = visuals.iter().find(|item| {
            item.get("name").and_then(Value::as_str) == Some(visual_id)
                || item.get("visual_id").and_then(Value::as_str) == Some(visual_id)
        }) else {
            return Ok(None);
        };
        let Some(query) = visual.get("query").filter(|q| q.is_object()) else {
            return Ok(None);
        };
        Ok(Some(insight::QuerySpec::from_value(query)?))
    }
}

struct Query<'a> {
    service: &'a insight::AnalysisService,
    spec: insight::QuerySpec,
}

#[async_trait]
impl mcp::AnalysisQuery for Query<'_> {
    async fn plan_query(&self) -> ServiceResult<Value> {
        let planned = self.service.plan_query(&self.spec)?;
        Ok(planned.to_value())
    }

    async fn run(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Value> {
        let snapshot = self
            .service
            .run(principal, project_id, &self.spec, version_id, None)
            .await?;
        serde_json::to_value(snapshot).map_err(ServiceError::internal)
    }
}

#[async_trait]
impl mcp::AnalysisService for Analysis {
    async fn persistence_enabled(&self) -> bool {
        self.0.persistence_enabled()
    }

    async fn parse_query<'a>(
        &'a self,
        query: &Value,
    ) -> ServiceResult<Box<dyn mcp::AnalysisQuery + 'a>> {
        let spec = insight::QuerySpec::from_value(query)?;
        Ok(Box::new(Query {
            service: self.0.as_ref(),
            spec,
        }))
    }

    async fn validate_snapshot(
        &self,
        principal: &Principal,
        snapshot: &Value,
    ) -> ServiceResult<()> {
        let parsed: insight::AnalysisSnapshot = serde_json::from_value(snapshot.clone())
            .map_err(|_| ServiceError::bad_request("Invalid analysis snapshot payload."))?;
        self.0.validate_snapshot(principal, &parsed).await
    }

    async fn get_snapshot(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value> {
        let snapshot = self
            .0
            .get_snapshot(principal, project_id, snapshot_id)
            .await?;
        serde_json::to_value(snapshot).map_err(ServiceError::internal)
    }

    async fn replay(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value> {
        let snapshot = self.0.replay(principal, project_id, snapshot_id).await?;
        serde_json::to_value(snapshot).map_err(ServiceError::internal)
    }

    async fn context(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Value> {
        let context = self.0.context(principal, project_id, version_id).await?;
        Ok(Value::Object(context))
    }
}

struct SessionAdapter {
    session: mcp::McpSession,
}

fn object(value: Value) -> ServiceResult<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ServiceError::internal("Expected JSON object response.")),
    }
}

fn ops_field(map: &mut Map<String, Value>, key: &str, ops: Option<&[Value]>) {
    if let Some(items) = ops {
        map.insert(key.to_owned(), Value::Array(items.to_vec()));
    }
}

fn base_fields(
    map: &mut Map<String, Value>,
    expected_base_version_id: Option<&str>,
    expected_base_version: Option<i64>,
    expected_base_checksum: Option<&str>,
) {
    if let Some(id) = expected_base_version_id {
        map.insert(
            "expected_base_version_id".to_owned(),
            Value::String(id.to_owned()),
        );
    }
    if let Some(version) = expected_base_version {
        map.insert("expected_base_version".to_owned(), Value::from(version));
    }
    if let Some(checksum) = expected_base_checksum {
        map.insert(
            "expected_base_checksum".to_owned(),
            Value::String(checksum.to_owned()),
        );
    }
}

#[async_trait]
impl insight::AuthoringAdapterPort for SessionAdapter {
    async fn inspect_project(&self, project_id: &str) -> ServiceResult<Map<String, Value>> {
        object(self.session.inspect_project(project_id).await?)
    }

    async fn authoring_head_context(&self, project_id: &str) -> ServiceResult<Map<String, Value>> {
        object(self.session.authoring_head_context(project_id).await?)
    }

    async fn preview_operations(
        &self,
        request: &insight::OperationsPreviewRequest<'_>,
    ) -> ServiceResult<Map<String, Value>> {
        let mut args = Map::new();
        ops_field(&mut args, "semantic_ops", request.semantic_ops);
        ops_field(&mut args, "presentation_ops", request.presentation_ops);
        ops_field(&mut args, "interaction_ops", request.interaction_ops);
        base_fields(
            &mut args,
            request.expected_base_version_id,
            request.expected_base_version,
            request.expected_base_checksum,
        );
        object(
            self.session
                .preview_operations(request.project_id, Value::Object(args))
                .await?,
        )
    }

    async fn request_authoring_proposal(
        &self,
        request: &insight::AuthoringProposalRequest<'_>,
    ) -> ServiceResult<Map<String, Value>> {
        let mut args = Map::new();
        args.insert(
            "message".to_owned(),
            Value::String(request.message.to_owned()),
        );
        ops_field(&mut args, "semantic_ops", request.semantic_ops);
        ops_field(&mut args, "presentation_ops", request.presentation_ops);
        ops_field(&mut args, "interaction_ops", request.interaction_ops);
        base_fields(
            &mut args,
            request.expected_base_version_id,
            request.expected_base_version,
            request.expected_base_checksum,
        );
        let snapshot = request
            .analysis_snapshot
            .map(serde_json::to_value)
            .transpose()
            .map_err(ServiceError::internal)?;
        object(
            self.session
                .request_authoring_proposal(
                    request.project_id,
                    Value::Object(args),
                    snapshot.as_ref(),
                )
                .await?,
        )
    }
}

struct SessionFactory {
    session: mcp::McpSession,
}

impl insight::AuthoringAdapterFactory for SessionFactory {
    fn create(&self, _principal: &Principal) -> Arc<dyn insight::AuthoringAdapterPort> {
        Arc::new(SessionAdapter {
            session: self.session.clone(),
        })
    }
}

struct McpFactory {
    adapter: mcp::DataVizMcpAdapter,
}

impl insight::AuthoringAdapterFactory for McpFactory {
    fn create(&self, principal: &Principal) -> Arc<dyn insight::AuthoringAdapterPort> {
        let session = self.adapter.session(principal);
        Arc::new(SessionAdapter { session })
    }
}

pub(super) struct Bridge;

struct Prepared {
    bridge: insight::DashboardProposalBridge,
    principal: Principal,
    project_id: String,
    title: String,
    prepared: insight::PreparedDashboard,
}

#[async_trait]
impl mcp::PreparedDashboard for Prepared {
    fn version_id(&self) -> &str {
        &self.prepared.version_id
    }

    async fn submit(self: Box<Self>, snapshot: &Value) -> ServiceResult<Value> {
        let parsed: insight::AnalysisSnapshot = serde_json::from_value(snapshot.clone())
            .map_err(|_| ServiceError::bad_request("Invalid analysis snapshot payload."))?;
        let query = self.prepared.query.clone();
        self.bridge
            .submit(
                &self.principal,
                &self.project_id,
                &parsed,
                &query,
                &self.title,
                Some(self.prepared),
            )
            .await
    }
}

#[async_trait]
impl mcp::DashboardBridge for Bridge {
    async fn prepare(
        &self,
        session: mcp::McpSession,
        project_id: &str,
        planned: &Value,
        title: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<Box<dyn mcp::PreparedDashboard>> {
        let query = insight::QuerySpec::from_value(planned)?;
        let principal = session.principal().clone();
        let bridge = insight::DashboardProposalBridge::new(
            Arc::new(SessionFactory { session }),
            Some(Arc::new(PlanRoundTripVerifier)),
        );
        let prepared = bridge
            .prepare(&principal, project_id, &query, title, version_id)
            .await?;
        Ok(Box::new(Prepared {
            bridge,
            principal,
            project_id: project_id.to_owned(),
            title: title.to_owned(),
            prepared,
        }))
    }
}

pub(super) fn native_bridge(adapter: mcp::DataVizMcpAdapter) -> insight::DashboardProposalBridge {
    insight::DashboardProposalBridge::new(
        Arc::new(McpFactory { adapter }),
        Some(Arc::new(PlanRoundTripVerifier)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Head;

    fn accept(
        presentation: Option<&[Value]>,
        interaction: Option<&[Value]>,
    ) -> ServiceResult<Map<String, Value>> {
        mcp::Operations::decode(&json!({
            "presentation_ops": presentation,
            "interaction_ops": interaction,
        }))?;
        object(json!({"base_version": 1, "base_checksum": "a".repeat(64)}))
    }

    #[async_trait]
    impl insight::AuthoringAdapterPort for Head {
        async fn inspect_project(&self, _: &str) -> ServiceResult<Map<String, Value>> {
            object(json!({"head": {"id": "v1", "version_number": 1, "checksum": "a".repeat(64)}}))
        }

        async fn authoring_head_context(&self, _: &str) -> ServiceResult<Map<String, Value>> {
            object(json!({
                "semantic": {"schema_version": "2.0.0", "name": "Model", "entities": [{
                    "name": "Sample - Orders",
                    "fields": [
                        {"name": "Region", "data_type": "string"},
                        {"name": "Sales", "data_type": "decimal"},
                    ],
                }]},
                "interaction": {"schema_version": "1.1.0", "doc_id": "p", "pages": []},
            }))
        }

        async fn preview_operations(
            &self,
            request: &insight::OperationsPreviewRequest<'_>,
        ) -> ServiceResult<Map<String, Value>> {
            accept(request.presentation_ops, request.interaction_ops)
        }

        async fn request_authoring_proposal(
            &self,
            request: &insight::AuthoringProposalRequest<'_>,
        ) -> ServiceResult<Map<String, Value>> {
            accept(request.presentation_ops, request.interaction_ops)
        }
    }

    impl insight::AuthoringAdapterFactory for Head {
        fn create(&self, _: &Principal) -> Arc<dyn insight::AuthoringAdapterPort> {
            Arc::new(Head)
        }
    }

    #[tokio::test]
    async fn aggregate_analyses_become_valid_dashboard_proposals() {
        let bridge = insight::DashboardProposalBridge::new(
            Arc::new(Head),
            Some(Arc::new(PlanRoundTripVerifier)),
        );
        let principal = Principal {
            id: "editor".into(),
            tenant_id: "tenant".into(),
            issuer: String::new(),
            audiences: Default::default(),
            scopes: Default::default(),
            roles: Default::default(),
            email: None,
            expires_at: chrono::DateTime::<chrono::Utc>::MAX_UTC,
        };
        let field =
            |name: &str| json!({"kind": "field_ref", "name": name, "entity": "Sample - Orders"});
        let total = json!({"kind": "agg", "name": "sum", "children": [field("Sales")]});
        for query in [
            json!({"from_datasource": "Sample - Orders",
                "select": [{"alias": "Sales", "expression": total}]}),
            json!({"from_datasource": "Sample - Orders",
                "select": [{"alias": "Region", "expression": field("Region")},
                    {"alias": "Sales", "expression": total}],
                "group_by": [field("Region")]}),
            json!({"from_datasource": "Sample - Orders",
                "select": [{"alias": "Region", "expression": field("Region")},
                    {"alias": "Sales", "expression": total}],
                "group_by": [field("Region")],
                "filters": [{"op": "in", "expression": field("Region"), "values": ["West"]}],
                "limit": 5}),
        ] {
            let spec = insight::QuerySpec::from_value(&query).unwrap();
            let hash = insight::analysis_checksum(&spec.to_value()).unwrap();
            let snapshot: insight::AnalysisSnapshot = serde_json::from_value(json!({
                "snapshot_id": "s1", "tenant_id": "tenant", "project_id": "p",
                "query_hash": hash, "version_ref": "v1",
                "created_at": "2026-01-01T00:00:00Z", "expires_at": "2026-01-01T01:00:00Z",
                "source_refs": ["version:v1/datasource:Sample - Orders"], "policy_ref": "policy",
                "columns": ["Sales"], "rows": [{"Sales": 1}],
                "evidence": [{
                    "evidence_id": "query:1", "source_ref": "version:v1/datasource:Sample - Orders",
                    "observed_at": "2026-01-01T00:00:00Z", "content_hash": "b".repeat(64),
                    "query_ref": hash,
                }],
                "freshness": "unknown",
            }))
            .unwrap();
            let proposed = bridge
                .submit(&principal, "p", &snapshot, &spec, "Sales", None)
                .await;
            assert!(proposed.is_ok(), "{query}: {:?}", proposed.err());
        }
    }
}
