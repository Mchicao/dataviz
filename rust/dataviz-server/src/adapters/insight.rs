use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use dataviz_service_http::{
    AdvancedAnalytics as HttpAdvancedAnalytics, AnalysisQueries,
    AnalysisService as HttpAnalysisService, DocumentWindow,
    EnterpriseKnowledgeService as HttpEnterpriseKnowledgeService,
    KnowledgeReadService as HttpKnowledgeReadService,
    NativeAnalysisAgent as HttpNativeAnalysisAgent, ProposalRepository as HttpProposalRepository,
    RefreshScheduleDirectory as HttpRefreshScheduleDirectory, ResourceRef as HttpResourceRef,
    Search,
};
use dataviz_service_insight::{
    AgentProposalApprovalRepository, AnalysisDecision, AnalysisService as InsightAnalysisService,
    AnalysisSnapshot, AssetKind, BatchQueryExecutor, DatasetResult, DocumentWindowParams,
    EnterpriseKnowledgeService as InsightEnterpriseKnowledgeService, GovernedMetricContextPort,
    KnowledgeContextPort, KnowledgeReadService as InsightKnowledgeReadService,
    NativeAnalysisAgent as InsightNativeAnalysisAgent, PassageSearchParams,
    PostgresRefreshScheduler, PrivateDocumentInput, QuerySpec, ResourceRef as InsightResourceRef,
    SaveRefreshScheduleRequest, analysis::advanced, approve_proposal,
};
use futures_util::FutureExt;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot};

const INVALID_SCHEDULE: &str = "INVALID_REFRESH_SCHEDULE";
const INVALID_PAGINATION: &str = "INVALID_PAGINATION";
const INVALID_ASSET_KIND: &str = "INVALID_ASSET_KIND";
const INVALID_DOCUMENT: &str = "INVALID_KNOWLEDGE_DOCUMENT";
const INVALID_SEARCH: &str = "INVALID_KNOWLEDGE_SEARCH";
const INVALID_PROPOSAL: &str = "INVALID_PROPOSAL_DECISION";

fn bad_request(code: &str, message: &str) -> ServiceError {
    ServiceError::new(message, 400, code)
}

fn to_json<T: Serialize>(value: T) -> ServiceResult<Value> {
    serde_json::to_value(value).map_err(ServiceError::internal)
}

fn to_json_vec<T: Serialize>(items: Vec<T>) -> ServiceResult<Vec<Value>> {
    items.into_iter().map(to_json).collect()
}

fn to_insight_resource(resource: &HttpResourceRef) -> InsightResourceRef {
    InsightResourceRef {
        tenant_id: resource.tenant_id.clone(),
        organization_id: resource.organization_id.clone(),
        project_id: resource.project_id.clone(),
        version_id: resource.version_id.clone(),
    }
}

fn to_http_resource(resource: InsightResourceRef) -> HttpResourceRef {
    HttpResourceRef {
        tenant_id: resource.tenant_id,
        organization_id: resource.organization_id,
        project_id: resource.project_id,
        version_id: resource.version_id,
    }
}

fn to_usize(value: u64, code: &str, field: &str) -> ServiceResult<usize> {
    usize::try_from(value).map_err(|_| bad_request(code, &format!("Invalid {field}.")))
}

pub struct KnowledgeReadServiceAdapter {
    service: Arc<InsightKnowledgeReadService>,
}

impl KnowledgeReadServiceAdapter {
    pub fn new(service: Arc<InsightKnowledgeReadService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpKnowledgeReadService for KnowledgeReadServiceAdapter {
    async fn list_assets(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        kind: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> ServiceResult<Value> {
        let asset_kind = match kind {
            None => None,
            Some(raw) => Some(
                AssetKind::parse(raw)
                    .ok_or_else(|| bad_request(INVALID_ASSET_KIND, "Invalid asset_kind."))?,
            ),
        };
        let limit = usize::try_from(limit)
            .map_err(|_| bad_request(INVALID_PAGINATION, "Invalid limit."))?;
        let offset = usize::try_from(offset)
            .map_err(|_| bad_request(INVALID_PAGINATION, "Invalid offset."))?;
        let insight_resource = to_insight_resource(resource);
        let project_id = insight_resource.project_id.as_deref();
        let envelope = self
            .service
            .list_assets(
                principal,
                &insight_resource,
                asset_kind,
                limit,
                offset,
                project_id,
            )
            .await?;
        to_json(envelope)
    }

    async fn get_asset(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        asset_id: &str,
    ) -> ServiceResult<Value> {
        let insight_resource = to_insight_resource(resource);
        let project_id = insight_resource.project_id.as_deref();
        let envelope = self
            .service
            .get_asset(principal, &insight_resource, asset_id, project_id)
            .await?;
        to_json(envelope)
    }

    async fn get_metric(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        metric_id: &str,
    ) -> ServiceResult<Value> {
        let insight_resource = to_insight_resource(resource);
        let project_id = insight_resource.project_id.as_deref();
        let envelope = self
            .service
            .get_metric(principal, &insight_resource, metric_id, project_id)
            .await?;
        to_json(envelope)
    }
}

pub struct EnterpriseKnowledgeServiceAdapter {
    service: Arc<InsightEnterpriseKnowledgeService>,
}

impl EnterpriseKnowledgeServiceAdapter {
    pub fn new(service: Arc<InsightEnterpriseKnowledgeService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpEnterpriseKnowledgeService for EnterpriseKnowledgeServiceAdapter {
    async fn search_passages(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        search: Search<'_>,
    ) -> ServiceResult<Value> {
        let insight_resource = to_insight_resource(resource);
        let limit = to_usize(search.limit, INVALID_SEARCH, "limit")?;
        let params = PassageSearchParams {
            query: search.query,
            limit,
            source_ids: search.source_ids.as_deref(),
            kinds: search.kinds.as_deref(),
            include_context: search.include_context,
        };
        self.service
            .search_passages(principal, &insight_resource, &params)
            .await
    }

    async fn index_private(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        document: Value,
    ) -> ServiceResult<Value> {
        let insight_resource = to_insight_resource(resource);
        let payload: PrivateDocumentInput = serde_json::from_value(document)
            .map_err(|_| bad_request(INVALID_DOCUMENT, "Invalid private document."))?;
        let metadata = self
            .service
            .index_private(principal, &insight_resource, &payload)
            .await?;
        Ok(Value::Object(metadata))
    }

    async fn revoke_source(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        source_id: &str,
    ) -> ServiceResult<()> {
        self.service
            .revoke_source(principal, &to_insight_resource(resource), source_id)
            .await
    }

    async fn revoke_source_if_generation(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        source_id: &str,
        expected: Option<i64>,
    ) -> ServiceResult<()> {
        self.service
            .revoke_source_if_generation(
                principal,
                &to_insight_resource(resource),
                source_id,
                expected,
            )
            .await
    }

    async fn get_document_window(
        &self,
        principal: &Principal,
        resource: &HttpResourceRef,
        window: DocumentWindow<'_>,
    ) -> ServiceResult<Value> {
        let insight_resource = to_insight_resource(resource);
        let params = DocumentWindowParams {
            source_id: window.source_id,
            document_id: window.document_id,
            chunk_id: window.chunk_id,
            neighbor_chunks: to_usize(window.neighbor_chunks, INVALID_DOCUMENT, "neighbor_chunks")?,
            char_start: to_usize(window.char_start, INVALID_DOCUMENT, "char_start")?,
            max_chars: to_usize(window.max_chars, INVALID_DOCUMENT, "max_chars")?,
        };
        self.service
            .get_document_window(principal, &insight_resource, &params)
            .await
    }
}

pub struct AnalysisServiceAdapter {
    service: Arc<InsightAnalysisService>,
}

impl AnalysisServiceAdapter {
    pub fn new(service: Arc<InsightAnalysisService>) -> Self {
        Self { service }
    }
}

#[async_trait]
impl HttpAnalysisService for AnalysisServiceAdapter {
    async fn run(
        &self,
        principal: &Principal,
        project: &str,
        specification: Value,
        version: Option<&str>,
    ) -> ServiceResult<Value> {
        let query = QuerySpec::from_value(&specification)?;
        let snapshot = self
            .service
            .run(principal, project, &query, version, None)
            .await?;
        to_json(snapshot)
    }

    async fn replay(
        &self,
        principal: &Principal,
        project: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value> {
        let snapshot = self.service.replay(principal, project, snapshot_id).await?;
        to_json(snapshot)
    }

    async fn get_snapshot(
        &self,
        principal: &Principal,
        project: &str,
        snapshot_id: &str,
    ) -> ServiceResult<Value> {
        let snapshot = self
            .service
            .get_snapshot(principal, project, snapshot_id)
            .await?;
        to_json(snapshot)
    }

    async fn authorize(
        &self,
        principal: &Principal,
        project: &str,
    ) -> ServiceResult<HttpResourceRef> {
        let resource = self.service.authorize(principal, project, None).await?;
        Ok(to_http_resource(resource))
    }

    async fn validate_snapshot(
        &self,
        principal: &Principal,
        snapshot: &Value,
    ) -> ServiceResult<()> {
        let parsed: AnalysisSnapshot = serde_json::from_value(snapshot.clone())
            .map_err(|_| ServiceError::bad_request("Invalid analysis snapshot."))?;
        self.service.validate_snapshot(principal, &parsed).await
    }
}

pub struct NativeAnalysisAgentAdapter {
    agent: Arc<InsightNativeAnalysisAgent>,
}

impl NativeAnalysisAgentAdapter {
    pub fn new(agent: Arc<InsightNativeAnalysisAgent>) -> Self {
        Self { agent }
    }
}

#[async_trait]
impl HttpNativeAnalysisAgent for NativeAnalysisAgentAdapter {
    async fn answer(
        &self,
        principal: &Principal,
        project: &str,
        question: &str,
        version: Option<&str>,
    ) -> ServiceResult<Value> {
        self.agent
            .answer(principal, project, question, version)
            .await
    }
}

pub struct RefreshScheduleDirectoryAdapter {
    scheduler: Arc<PostgresRefreshScheduler>,
}

impl RefreshScheduleDirectoryAdapter {
    pub fn new(scheduler: Arc<PostgresRefreshScheduler>) -> Self {
        Self { scheduler }
    }
}

fn parse_required_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    code: &str,
) -> ServiceResult<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| bad_request(code, &format!("Invalid {field}.")))
}

fn parse_optional_utc(value: Option<&Value>, code: &str) -> ServiceResult<Option<DateTime<Utc>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let parsed = DateTime::parse_from_rfc3339(raw)
                .map_err(|_| bad_request(code, "Invalid next_due_at."))?;
            Ok(Some(parsed.with_timezone(&Utc)))
        }
        Some(_) => Err(bad_request(code, "Invalid next_due_at.")),
    }
}

#[async_trait]
impl HttpRefreshScheduleDirectory for RefreshScheduleDirectoryAdapter {
    async fn save(&self, p: &Principal, project: &str, payload: Value) -> ServiceResult<Value> {
        let obj = payload
            .as_object()
            .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Expected a JSON object."))?;
        let version_id = parse_required_str(obj, "version_id", INVALID_SCHEDULE)?;
        let source_id = parse_required_str(obj, "source_id", INVALID_SCHEDULE)?;
        let interval_raw = obj
            .get("interval_seconds")
            .and_then(Value::as_u64)
            .ok_or_else(|| bad_request(INVALID_SCHEDULE, "Invalid interval_seconds."))?;
        let interval_seconds = i32::try_from(interval_raw)
            .map_err(|_| bad_request(INVALID_SCHEDULE, "Invalid interval_seconds."))?;
        let enabled = match obj.get("enabled") {
            None => true,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(bad_request(INVALID_SCHEDULE, "Invalid enabled.")),
        };
        let next_due_at = parse_optional_utc(obj.get("next_due_at"), INVALID_SCHEDULE)?;
        let saved = self
            .scheduler
            .save(
                p,
                &SaveRefreshScheduleRequest {
                    project_id: project,
                    version_id,
                    source_id,
                    interval_seconds,
                    next_due_at,
                    enabled,
                },
            )
            .await?;
        to_json(saved)
    }

    async fn list(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        let schedules = self.scheduler.list(tenant, project).await?;
        to_json_vec(schedules)
    }

    async fn get(&self, tenant: &str, schedule: &str) -> ServiceResult<Option<Value>> {
        let item = self.scheduler.get(tenant, schedule).await?;
        item.map(to_json).transpose()
    }
}

#[async_trait]
pub trait ProposalReviewStore: Send + Sync {
    async fn list_agent_proposals(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>>;

    async fn agent_proposal_detail(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value>;

    async fn review_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value>;

    async fn reject_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<Value>;
}

pub struct ProposalRepositoryAdapter {
    review_store: Arc<dyn ProposalReviewStore>,
    approval_repo: Arc<dyn AgentProposalApprovalRepository>,
}

impl ProposalRepositoryAdapter {
    pub fn new(
        review_store: Arc<dyn ProposalReviewStore>,
        approval_repo: Arc<dyn AgentProposalApprovalRepository>,
    ) -> Self {
        Self {
            review_store,
            approval_repo,
        }
    }
}

fn parse_bool_default(obj: &Map<String, Value>, field: &str) -> ServiceResult<bool> {
    match obj.get(field) {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(bad_request(INVALID_PROPOSAL, &format!("Invalid {field}."))),
    }
}

#[async_trait]
impl HttpProposalRepository for ProposalRepositoryAdapter {
    async fn list_agent_proposals(&self, tenant: &str, project: &str) -> ServiceResult<Vec<Value>> {
        self.review_store
            .list_agent_proposals(tenant, project)
            .await
    }

    async fn agent_proposal_detail(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        self.review_store
            .agent_proposal_detail(tenant, project, proposal_id)
            .await
    }

    async fn review_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
    ) -> ServiceResult<Value> {
        self.review_store
            .review_agent_proposal(tenant, project, proposal_id)
            .await
    }

    async fn reject_agent_proposal(
        &self,
        tenant: &str,
        project: &str,
        proposal_id: &str,
        principal_id: &str,
        expected_sha256: &str,
    ) -> ServiceResult<Value> {
        self.review_store
            .reject_agent_proposal(tenant, project, proposal_id, principal_id, expected_sha256)
            .await
    }

    async fn approve_proposal(
        &self,
        principal: &Principal,
        _project: &str,
        proposal_id: &str,
        decision: Value,
    ) -> ServiceResult<Value> {
        let obj = decision
            .as_object()
            .ok_or_else(|| bad_request(INVALID_PROPOSAL, "Expected a JSON object."))?;
        let confirm_destructive = parse_bool_default(obj, "confirm_destructive")?;
        let confirm_high_cost = parse_bool_default(obj, "confirm_high_cost")?;
        let version = approve_proposal(
            self.approval_repo.as_ref(),
            proposal_id,
            &principal.tenant_id,
            &principal.id,
            confirm_destructive,
            confirm_high_cost,
        )
        .await?;
        to_json(version)
    }
}

type BatchRequest = (
    Vec<Value>,
    oneshot::Sender<ServiceResult<Vec<DatasetResult>>>,
);

struct ChannelBatchExecutor {
    sender: mpsc::Sender<BatchRequest>,
}

#[async_trait]
impl BatchQueryExecutor for ChannelBatchExecutor {
    async fn execute_query_batch(&self, queries: &[Value]) -> ServiceResult<Vec<DatasetResult>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.sender
            .send((queries.to_vec(), reply_tx))
            .await
            .map_err(|_| ServiceError::internal("advanced analytics query channel closed"))?;
        reply_rx
            .await
            .map_err(|_| ServiceError::internal("advanced analytics query reply dropped"))?
    }
}

fn parse_datasets(values: Vec<Value>) -> ServiceResult<Vec<DatasetResult>> {
    values
        .into_iter()
        .map(|item| {
            serde_json::from_value(item).map_err(|_| {
                ServiceError::new("ANALYSIS_QUERY_FAILED", 502, "ANALYSIS_QUERY_FAILED")
            })
        })
        .collect()
}

pub struct AdvancedAnalyticsAdapter;

impl Default for AdvancedAnalyticsAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl AdvancedAnalyticsAdapter {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl HttpAdvancedAnalytics for AdvancedAnalyticsAdapter {
    async fn execute(&self, raw: Value, queries: &dyn AnalysisQueries) -> ServiceResult<Value> {
        let needs_model = matches!(
            raw.get("operation").and_then(Value::as_str),
            Some("key_influencers" | "ask")
        );
        let model = if needs_model {
            match queries.model().await? {
                Value::Null => None,
                other => Some(other),
            }
        } else {
            None
        };
        let (sender, mut receiver) = mpsc::channel::<BatchRequest>(1);
        let executor: Arc<dyn BatchQueryExecutor> = Arc::new(ChannelBatchExecutor { sender });
        let exec_fut = advanced::execute(&raw, &executor, model.as_ref()).fuse();
        futures_util::pin_mut!(exec_fut);
        let mut channel_open = true;
        loop {
            tokio::select! {
                result = &mut exec_fut => return result,
                maybe_req = receiver.recv(), if channel_open => {
                    match maybe_req {
                        Some((batch, reply_tx)) => {
                            let response = queries.run(batch).await.and_then(parse_datasets);
                            let _ = reply_tx.send(response);
                        }
                        None => channel_open = false,
                    }
                }
            }
        }
    }
}

pub async fn metric_context(
    port: &GovernedMetricContextPort,
    principal: &Principal,
    project_id: &str,
    decision: &AnalysisDecision,
) -> ServiceResult<Value> {
    port.read_context(principal, project_id, decision).await
}

pub async fn validate_metric(
    port: &GovernedMetricContextPort,
    principal: &Principal,
    project_id: &str,
    result: &Value,
) -> ServiceResult<()> {
    port.validate_context(principal, project_id, result).await
}
