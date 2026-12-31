use crate::{
    AuthorizationService, MetricsRegistry, ResourceRef, TokenVerifier, Uploads,
    http::*,
    identity::authenticate,
    observability::{self, RouteLabel},
    services::*,
    uploads::{PREPARATIONS_AT_ONCE, TenantSlots},
};
use axum::{
    Router,
    body::Body,
    extract::{Path, Request, State as AxumState, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, Method, header},
    middleware,
    response::Response,
    routing::any,
};
use chrono::Utc;
use dataviz_service_core::write_receipt::{ExternalWrite, with_external_write};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Semaphore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Health,
    Database,
    Ready,
    Metrics,
    Connectors,
    Access,
    Runtime,
    Image,
    Query,
    Batch,
    Advanced,
    State,
    History,
    Detail,
    PowerBi,
    PowerBiFile,
    Draft,
    Rollback,
    Publish,
    PublishRollback,
    Review,
    Approve,
    Activate,
    Upload,
    WorkspaceUpload,
    UploadLinks,
    UploadLinkStatus,
    UploadLinkFile,
    SubmitJob,
    Job,
    CancelJob,
    Validate,
    Preview,
    Propose,
    ProposalDetail,
    DashboardProposal,
    Decision,
    Analysis,
    Snapshot,
    Replay,
    AgentAnalysis,
    KnowledgeSearch,
    PrivateDocument,
    RevokeSource,
    Document,
    Assets,
    Asset,
    Metric,
    Schedules,
    Schedule,
    Credentials,
    Credential,
    Tabular,
    Postgres,
    Prepare,
    CsvUpload,
    Csv,
    DatasetSchedules,
    DatasetCancel,
    DatasetRuns,
    Bookmarks,
    Bookmark,
    Share,
    DataRoles,
    DataSources,
    DataSourceLogin,
    DataSourceQueries,
    DataSourceTest,
    DataSourceLoad,
    Workspaces,
    Projects,
    Members,
    Role,
    Remove,
    Invitations,
    Revoke,
    Accept,
    MotionDraft,
    Motion,
    MotionJob,
    MotionAction,
}

use Endpoint::*;

pub const ROUTES: &[(&str, &str, Endpoint)] = &[
    ("/healthz", "GET", Health),
    ("/health", "GET", Database),
    ("/readyz", "GET", Ready),
    ("/metrics", "GET", Metrics),
    ("/api/connectors", "GET", Connectors),
    ("/api/projects/{project_id}/access", "GET", Access),
    ("/api/versions/{version_id}/runtime", "GET", Runtime),
    ("/api/versions/{version_id}/images/{digest}", "GET", Image),
    ("/api/versions/{version_id}/query", "POST", Query),
    ("/api/versions/{version_id}/queries", "POST", Batch),
    ("/api/versions/{version_id}/analysis", "POST", Advanced),
    ("/api/projects/{project_id}/authoring", "GET", State),
    (
        "/api/projects/{project_id}/authoring/versions",
        "GET",
        History,
    ),
    (
        "/api/projects/{project_id}/authoring/versions/{version_id}",
        "GET",
        Detail,
    ),
    (
        "/api/projects/{project_id}/versions/{version_id}/power-bi",
        "GET",
        PowerBi,
    ),
    (
        "/api/projects/{project_id}/versions/{version_id}/power-bi/file",
        "GET",
        PowerBiFile,
    ),
    ("/api/projects/{project_id}/authoring/drafts", "POST", Draft),
    (
        "/api/projects/{project_id}/authoring/rollback",
        "POST",
        Rollback,
    ),
    (
        "/api/projects/{project_id}/authoring/operations/validate",
        "POST",
        Validate,
    ),
    (
        "/api/projects/{project_id}/authoring/operations/preview",
        "POST",
        Preview,
    ),
    (
        "/api/projects/{project_id}/agent/proposals",
        "GET, POST",
        Propose,
    ),
    (
        "/api/projects/{project_id}/agent/dashboard-proposals",
        "POST",
        DashboardProposal,
    ),
    (
        "/api/projects/{project_id}/agent/proposals/{proposal_id}",
        "GET",
        ProposalDetail,
    ),
    (
        "/api/projects/{project_id}/agent/proposals/{proposal_id}/{decision}",
        "POST",
        Decision,
    ),
    (
        "/api/projects/{project_id}/publication-requests",
        "GET, POST",
        Publish,
    ),
    (
        "/api/projects/{project_id}/publication-rollback-requests",
        "POST",
        PublishRollback,
    ),
    ("/api/publication-candidates/{candidate_id}", "GET", Review),
    (
        "/api/publication-candidates/{candidate_id}/approve",
        "POST",
        Approve,
    ),
    (
        "/api/publication-candidates/{candidate_id}/activate",
        "POST",
        Activate,
    ),
    ("/api/projects/{project_id}/uploads", "POST, DELETE", Upload),
    (
        "/api/workspaces/{workspace_id}/uploads",
        "POST, DELETE",
        WorkspaceUpload,
    ),
    (
        "/api/projects/{project_id}/upload-links",
        "POST",
        UploadLinks,
    ),
    (
        "/api/projects/{project_id}/upload-links/{link_id}",
        "GET",
        UploadLinkStatus,
    ),
    ("/api/upload-links/file", "GET, POST", UploadLinkFile),
    (
        "/api/projects/{project_id}/versions/{version_id}/jobs",
        "POST",
        SubmitJob,
    ),
    ("/api/jobs/{job_id}", "GET", Job),
    ("/api/jobs/{job_id}/cancel", "POST", CancelJob),
    ("/api/projects/{project_id}/analysis", "POST", Analysis),
    (
        "/api/projects/{project_id}/analysis/{snapshot_id}",
        "GET",
        Snapshot,
    ),
    (
        "/api/projects/{project_id}/analysis/{snapshot_id}/replay",
        "POST",
        Replay,
    ),
    (
        "/api/projects/{project_id}/agent/analysis",
        "POST",
        AgentAnalysis,
    ),
    (
        "/api/projects/{project_id}/knowledge/search",
        "GET",
        KnowledgeSearch,
    ),
    (
        "/api/projects/{project_id}/knowledge/private-documents",
        "POST",
        PrivateDocument,
    ),
    (
        "/api/projects/{project_id}/knowledge/sources/{source_id}/revoke",
        "POST",
        RevokeSource,
    ),
    (
        "/api/projects/{project_id}/knowledge/documents/{source_id}/{document_id}",
        "GET",
        Document,
    ),
    ("/api/projects/{project_id}/knowledge/assets", "GET", Assets),
    (
        "/api/projects/{project_id}/knowledge/assets/{asset_id}",
        "GET",
        Asset,
    ),
    (
        "/api/projects/{project_id}/knowledge/metrics/{metric_id}",
        "GET",
        Metric,
    ),
    (
        "/api/projects/{project_id}/refresh-schedules",
        "GET, POST",
        Schedules,
    ),
    (
        "/api/projects/{project_id}/refresh-schedules/{schedule_id}",
        "GET",
        Schedule,
    ),
    (
        "/api/projects/{project_id}/connector-credentials",
        "GET",
        Credentials,
    ),
    (
        "/api/projects/{project_id}/connector-credentials/{source_id}",
        "GET, POST, DELETE",
        Credential,
    ),
    ("/api/projects/{project_id}/tabular-sources", "GET", Tabular),
    (
        "/api/projects/{project_id}/tabular-sources/postgres",
        "POST",
        Postgres,
    ),
    (
        "/api/projects/{project_id}/tabular-sources/prepare",
        "POST",
        Prepare,
    ),
    (
        "/api/projects/{project_id}/tabular-sources/uploads",
        "POST, DELETE",
        CsvUpload,
    ),
    (
        "/api/projects/{project_id}/tabular-sources/{operation}",
        "POST",
        Csv,
    ),
    (
        "/api/projects/{project_id}/tabular-sources/{source_id}/reimport",
        "POST",
        Csv,
    ),
    (
        "/api/projects/{project_id}/dataset-refresh-schedules",
        "GET, POST",
        DatasetSchedules,
    ),
    (
        "/api/projects/{project_id}/dataset-refresh-schedules/{schedule_id}/cancel",
        "POST",
        DatasetCancel,
    ),
    (
        "/api/projects/{project_id}/dataset-refresh-schedules/{schedule_id}/runs",
        "GET",
        DatasetRuns,
    ),
    (
        "/api/versions/{version_id}/bookmarks",
        "GET, POST",
        Bookmarks,
    ),
    (
        "/api/versions/{version_id}/bookmarks/{bookmark_id}",
        "GET, PATCH, DELETE",
        Bookmark,
    ),
    (
        "/api/versions/{version_id}/bookmarks/{bookmark_id}/share",
        "POST",
        Share,
    ),
    (
        "/api/projects/{project_id}/data-roles",
        "GET, POST",
        DataRoles,
    ),
    (
        "/api/projects/{project_id}/data-sources",
        "GET",
        DataSources,
    ),
    (
        "/api/projects/{project_id}/data-sources/credentials",
        "POST, DELETE",
        DataSourceLogin,
    ),
    (
        "/api/projects/{project_id}/data-sources/queries",
        "GET",
        DataSourceQueries,
    ),
    (
        "/api/projects/{project_id}/data-sources/test",
        "POST",
        DataSourceTest,
    ),
    (
        "/api/projects/{project_id}/data-sources/load",
        "POST",
        DataSourceLoad,
    ),
    ("/api/workspaces", "GET", Workspaces),
    (
        "/api/workspaces/{workspace_id}/projects",
        "GET, POST",
        Projects,
    ),
    ("/api/workspace-invitations/accept", "POST", Accept),
    ("/api/workspaces/{workspace_id}/members", "GET", Members),
    ("/api/workspaces/{workspace_id}/members/role", "POST", Role),
    (
        "/api/workspaces/{workspace_id}/members/remove",
        "POST",
        Remove,
    ),
    (
        "/api/workspaces/{workspace_id}/invitations",
        "GET, POST",
        Invitations,
    ),
    (
        "/api/workspaces/{workspace_id}/invitations/{invitation_id}/revoke",
        "POST",
        Revoke,
    ),
    (
        "/api/workspaces/{workspace_id}/projects/{project_id}/members",
        "GET",
        Members,
    ),
    (
        "/api/workspaces/{workspace_id}/projects/{project_id}/members/role",
        "POST",
        Role,
    ),
    (
        "/api/workspaces/{workspace_id}/projects/{project_id}/members/remove",
        "POST",
        Remove,
    ),
    (
        "/api/workspaces/{workspace_id}/projects/{project_id}/invitations",
        "GET, POST",
        Invitations,
    ),
    (
        "/api/workspaces/{workspace_id}/projects/{project_id}/invitations/{invitation_id}/revoke",
        "POST",
        Revoke,
    ),
    (
        "/api/projects/{project_id}/motion/draft",
        "POST",
        MotionDraft,
    ),
    ("/api/projects/{project_id}/motion", "POST", Motion),
    (
        "/api/projects/{project_id}/motion/{job_id}",
        "GET",
        MotionJob,
    ),
    (
        "/api/projects/{project_id}/motion/{job_id}/{action}",
        "GET, POST",
        MotionAction,
    ),
];

pub struct AppState {
    pub store: Arc<dyn RuntimeStore>,
    pub verifier: Arc<dyn TokenVerifier>,
    pub authorization: Arc<AuthorizationService>,
    pub readiness_checks: Vec<Arc<dyn ReadinessCheck>>,
    pub metrics: Arc<MetricsRegistry>,
    pub connectors: Value,
    pub planner: Option<Arc<dyn QueryPlanner>>,
    pub history: Option<Arc<dyn AuthoringReadStore>>,
    pub publication: Option<Arc<dyn PublicationService>>,
    pub mcp: Option<Arc<dyn McpStore>>,
    pub proposals: Option<Arc<dyn ProposalRepository>>,
    pub knowledge: Option<Arc<dyn KnowledgeReadService>>,
    pub enterprise_knowledge: Option<Arc<dyn EnterpriseKnowledgeService>>,
    pub analysis: Option<Arc<dyn AnalysisService>>,
    pub advanced: Option<Arc<dyn AdvancedAnalytics>>,
    pub analysis_agent: Option<Arc<dyn NativeAnalysisAgent>>,
    pub motion_worker: Option<Arc<dyn MotionWorker>>,
    pub refresh: Option<Arc<dyn RefreshScheduleDirectory>>,
    pub credentials: Option<Arc<dyn ConnectorCredentialService>>,
    pub tabular_store: Option<Arc<dyn TabularStore>>,
    pub postgres_sources: Option<Arc<dyn PostgresSourceDirectory>>,
    pub tabular_refresh: Option<Arc<dyn TabularRefreshService>>,
    pub external_sources: Option<Arc<dyn ExternalSourceService>>,
    pub workspaces: Option<Arc<dyn WorkspaceService>>,
    pub bookmarks: Option<Arc<dyn BookmarkService>>,
    pub uploads: Option<Uploads>,
    pub worker_tenants: Option<Vec<String>>,
    pub(crate) origins: Vec<String>,
    pub(crate) hosts: Vec<String>,
    pub(crate) preparation_slots: Semaphore,
    pub(crate) external_slots: Semaphore,
    pub(crate) export_slot: Arc<Semaphore>,
    pub(crate) upload_slots: TenantSlots,
    pub(crate) csv_slots: TenantSlots,
    pub(crate) motion_slots: Semaphore,
    pub(crate) motion_jobs: tokio::sync::Mutex<std::collections::HashSet<String>>,
}

impl AppState {
    pub fn new(
        store: Arc<dyn RuntimeStore>,
        verifier: Arc<dyn TokenVerifier>,
        allowed_origins: Vec<String>,
        allowed_hosts: Vec<String>,
    ) -> ServiceResult<Self> {
        let explicit = |values: Vec<String>| {
            values
                .into_iter()
                .filter(|s| !s.trim().is_empty() && s != "*")
                .collect::<Vec<_>>()
        };
        let origins = explicit(allowed_origins);
        let hosts = explicit(allowed_hosts);
        if origins.is_empty() {
            return Err(ServiceError::bad_request(
                "At least one explicit CORS origin is required",
            ));
        }
        if hosts.is_empty()
            || hosts
                .iter()
                .any(|h| h.strip_prefix("*.").unwrap_or(h).contains('*'))
        {
            return Err(ServiceError::bad_request(
                "At least one explicit trusted host is required",
            ));
        }
        let connectors = parse(
            include_bytes!("connectors.json"),
            "INVALID_CONNECTOR_REGISTRY",
        )?;
        Ok(Self {
            authorization: Arc::new(AuthorizationService::new(store.clone(), false)),
            store,
            verifier,
            origins,
            hosts,
            connectors,
            readiness_checks: Vec::new(),
            metrics: Arc::default(),
            planner: None,
            history: None,
            publication: None,
            mcp: None,
            proposals: None,
            knowledge: None,
            enterprise_knowledge: None,
            analysis: None,
            advanced: None,
            analysis_agent: None,
            motion_worker: None,
            refresh: None,
            credentials: None,
            tabular_store: None,
            postgres_sources: None,
            tabular_refresh: None,
            external_sources: None,
            workspaces: None,
            bookmarks: None,
            uploads: None,
            worker_tenants: None,
            preparation_slots: Semaphore::new(PREPARATIONS_AT_ONCE),
            external_slots: Semaphore::new(2),
            export_slot: Arc::new(Semaphore::new(1)),
            upload_slots: TenantSlots::uploads(),
            csv_slots: TenantSlots::csv_imports(),
            motion_slots: Semaphore::new(2),
            motion_jobs: Default::default(),
        })
    }
    fn registered(&self, endpoint: Endpoint) -> bool {
        match endpoint {
            Workspaces | Projects | WorkspaceUpload | Members | Role | Remove | Invitations
            | Revoke | Accept => self.workspaces.is_some(),
            Bookmarks | Bookmark | Share => self.bookmarks.is_some(),
            DatasetSchedules | DatasetCancel | DatasetRuns => self.tabular_refresh.is_some(),
            Assets | Asset | Metric => self.knowledge.is_some(),
            MotionDraft | Motion | MotionJob | MotionAction => self.analysis.is_some(),
            _ => true,
        }
    }
}

struct AnalysisWrite {
    store: Arc<dyn RuntimeStore>,
    receipt: WriteReceipt,
    attempt: tokio::sync::OnceCell<i64>,
}

#[async_trait::async_trait]
impl ExternalWrite for AnalysisWrite {
    async fn reserve(&self) -> ServiceResult<()> {
        self.attempt
            .get_or_try_init(|| self.store.reserve_write(&self.receipt))
            .await?;
        Ok(())
    }
}

pub(crate) struct Context {
    pub app: Arc<AppState>,
    pub p: Principal,
    pub endpoint: Endpoint,
    pub method: Method,
    pub headers: HeaderMap,
    pub path: HashMap<String, String>,
    pub params: HashMap<String, Vec<String>>,
}

impl Context {
    pub fn id(&self, key: &str) -> &str {
        self.path.get(key).map(String::as_str).unwrap_or_default()
    }
    pub fn project(&self) -> &str {
        self.id("project_id")
    }
    pub fn version(&self) -> &str {
        self.id("version_id")
    }
    pub fn resource(&self) -> ResourceRef {
        ResourceRef::project(&self.p, self.project())
    }
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params.get(key)?.last().map(String::as_str)
    }
    pub fn count(&self, key: &str) -> usize {
        self.params.get(key).map_or(0, Vec::len)
    }
    pub fn query_keys(&self, allowed: &[&str], code: &str) -> ServiceResult<()> {
        if self
            .params
            .iter()
            .any(|(k, v)| !allowed.contains(&k.as_str()) || v.len() != 1)
        {
            Err(invalid(code))
        } else {
            Ok(())
        }
    }
    pub fn scope(&self, required: &[Scope]) -> ServiceResult<()> {
        self.p
            .authorize(required, &self.p.tenant_id)
            .map_err(|_| denied())
    }
    pub fn unexpired(&self) -> ServiceResult<()> {
        if self.p.is_expired(Utc::now()) {
            Err(denied())
        } else {
            Ok(())
        }
    }
    pub async fn authorize(&self, permission: Permission) -> ServiceResult<()> {
        self.app
            .authorization
            .authorize(&self.p, permission, &self.resource())
            .await
    }
    pub async fn authorize_workspace(&self, permission: Permission) -> ServiceResult<()> {
        if self.id("workspace_id") != self.p.tenant_id {
            return Err(denied());
        }
        self.app
            .authorization
            .authorize(&self.p, permission, &ResourceRef::workspace(&self.p))
            .await
    }
    pub async fn consume(&self, units: usize) -> ServiceResult<()> {
        self.app
            .store
            .consume_api_request(&self.p.tenant_id, &self.p.id, units)
            .await
            .map_err(|e| {
                if self.endpoint != UploadLinkFile && self.app.verifier.oidc() {
                    crate::identity::tenant_error(e, &self.p.tenant_id)
                } else {
                    e
                }
            })
    }
    pub async fn json(&self, body: Body, code: &'static str) -> ServiceResult<Value> {
        read_json(&self.headers, body, MAX_JSON_BODY_BYTES, code).await
    }
    async fn access(&self) -> ServiceResult<Response> {
        self.scope(&[Scope::Read])?;
        self.query_keys(&[], "INVALID_PROJECT_ACCESS_REQUEST")?;
        let permissions = self
            .app
            .authorization
            .effective_permissions(&self.p, &self.resource())
            .await?;
        if !permissions.contains(&Permission::Read) {
            return Err(denied());
        }
        let project = self
            .app
            .store
            .get_project(&self.p.tenant_id, self.project())
            .await
            .map_err(hide_missing)?;
        if project.tenant_id != self.p.tenant_id || project.id != self.project() {
            return Err(denied());
        }
        let published = if permissions.contains(&Permission::Consume) {
            self.app
                .store
                .published_version_id(&self.p.tenant_id, self.project())
                .await?
        } else {
            None
        };
        let write = self.scope(&[Scope::Write]).is_ok();
        let mut permissions = permissions
            .into_iter()
            .filter(|p| write || matches!(p, Permission::Read | Permission::Consume))
            .map(Permission::as_str)
            .collect::<Vec<_>>();
        permissions.sort_unstable();
        let mut access = json!({
            "schema_version": "1.0",
            "project_id": project.id,
            "project_name": project.name,
            "principal": {"id": self.p.id, "tenant_id": self.p.tenant_id, "organization_id": self.p.tenant_id},
            "permissions": permissions
        });
        if let Some(version) = published {
            access["published_version_id"] = json!(version);
        }
        ok(access).await
    }
    pub(crate) fn worker_admission_required(&self) -> bool {
        self.method == Method::POST
            && self.app.worker_tenants.is_some()
            && matches!(
                self.endpoint,
                SubmitJob
                    | Upload
                    | WorkspaceUpload
                    | UploadLinks
                    | UploadLinkFile
                    | Schedules
                    | DatasetSchedules
            )
    }

    pub(crate) async fn admit_worker_request(&self, enabled: bool) -> ServiceResult<()> {
        let Some(tenants) = &self.app.worker_tenants else {
            return Ok(());
        };
        if !enabled {
            return self.consume(1).await;
        }
        self.unexpired()?;
        match self.endpoint {
            SubmitJob => {
                self.scope(&[Scope::Run])?;
                self.authorize_job_submission().await?;
            }
            Upload | UploadLinks | UploadLinkFile => {
                if self.endpoint != UploadLinkFile {
                    self.scope(&[Scope::Write, Scope::Run])?;
                }
                self.authorize(Permission::Write).await?;
            }
            WorkspaceUpload => {
                self.scope(&[Scope::Write, Scope::Run])?;
                self.authorize_workspace(Permission::Write).await?;
            }
            Schedules => {
                self.scope(&[Scope::Write])?;
                self.authorize(Permission::ManageConnections).await?;
            }
            DatasetSchedules => self.guard().authorize().await?,
            _ => return Err(denied()),
        }
        if tenants.contains(&self.p.tenant_id) {
            return self.consume(1).await;
        }
        if !self.app.store.tenant_active(&self.p.tenant_id).await? {
            return Err(
                if self.endpoint != UploadLinkFile && self.app.verifier.oidc() {
                    crate::identity::onboarding_error("OIDC_ACCESS_DENIED")
                } else {
                    denied()
                },
            );
        }
        Err(unavailable("WORKER_TENANT_UNSERVED"))
    }

    fn write_key(&self) -> ServiceResult<String> {
        if !self.headers.contains_key("idempotency-key") {
            return Err(error(428, "IDEMPOTENCY_KEY_REQUIRED"));
        }
        checked_key(&self.headers, "INVALID_IDEMPOTENCY_KEY")
    }

    pub(crate) async fn write_effect<T>(
        &self,
        action: impl Future<Output = ServiceResult<T>>,
    ) -> ServiceResult<T> {
        if self.endpoint == UploadLinkFile {
            return action.await;
        }
        let key = self.write_key()?;
        let path = self
            .path
            .iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        let identity = serde_json::to_vec(&(path, key)).map_err(ServiceError::internal)?;
        let receipt = WriteReceipt {
            tenant: self.p.tenant_id.clone(),
            principal: self.p.id.clone(),
            operation: format!("{}:{:?}", self.method, self.endpoint),
            key_digest: hex::encode(Sha256::digest(identity)),
        };
        let store = &self.app.store;
        let (attempt, result) = if !matches!(self.endpoint, Upload | WorkspaceUpload | CsvUpload)
            && store.check_scoped_write(&receipt).await?
        {
            if !matches!(self.endpoint, Analysis | AgentAnalysis | Replay) {
                return receipt.atomic(action).await;
            }
            let write = Arc::new(AnalysisWrite {
                store: store.clone(),
                receipt: receipt.clone(),
                attempt: Default::default(),
            });
            let result = with_external_write(write.clone(), action).await;
            let Some(&attempt) = write.attempt.get() else {
                return result;
            };
            (attempt, result)
        } else {
            (store.reserve_write(&receipt).await?, action.await)
        };
        if store
            .finish_write(&receipt, attempt, result.is_ok())
            .await
            .is_err()
        {
            receipt.report_unresolved(attempt, "settlement_failed");
            return Err(WriteReceipt::uncertain());
        }
        if result.is_err() {
            receipt.report_unresolved(attempt, "uncertain");
        }
        result
    }

    async fn handle(&self, body: Body) -> ServiceResult<Response> {
        if self.worker_admission_required() {
            if !matches!(self.endpoint, Schedules | DatasetSchedules) {
                self.admit_worker_request(true).await?;
            }
        } else if !matches!(self.endpoint, Batch | Advanced | History | Detail) {
            self.consume(1).await?;
        }
        if self.method == Method::POST
            && matches!(self.endpoint, Upload | WorkspaceUpload | CsvUpload)
        {
            self.write_key()?;
        }
        match self.endpoint {
            Connectors => {
                self.scope(&[Scope::Read])?;
                ok(self.app.connectors.clone()).await
            }
            Access => self.access().await,
            Runtime | Image | Query | Batch | Advanced => self.queries(body).await,
            State | History | Detail | Draft | Rollback | Publish | PublishRollback | Review
            | Approve | Activate | Validate | Preview | Propose | DashboardProposal
            | ProposalDetail | Decision => self.authoring(body).await,
            Upload => self.upload(body).await,
            WorkspaceUpload => self.workspace_upload(body).await,
            UploadLinks => self.create_link(body).await,
            UploadLinkStatus => self.link_status().await,
            SubmitJob | Job | CancelJob => self.jobs(body).await,
            PowerBi | PowerBiFile => self.power_bi().await,
            Analysis | Snapshot | Replay | AgentAnalysis | KnowledgeSearch | PrivateDocument
            | RevokeSource | Document | Assets | Asset | Metric => self.insight(body).await,
            Bookmarks | Bookmark | Share => self.bookmark(body).await,
            DataRoles => self.data_roles(body).await,
            DataSources | DataSourceQueries | DataSourceLogin | DataSourceTest | DataSourceLoad => {
                self.external_sources(body).await
            }
            Workspaces | Projects | Members | Role | Remove | Invitations | Revoke | Accept => {
                self.workspace(body).await
            }
            MotionDraft | Motion | MotionJob | MotionAction => self.motion(body).await,
            Schedules | Schedule | Credentials | Credential | Tabular | Postgres | Prepare
            | CsvUpload | Csv | DatasetSchedules | DatasetCancel | DatasetRuns => {
                self.sources(body).await
            }
            _ => Err(denied()),
        }
    }
}

fn route_error(endpoint: Endpoint, e: ServiceError) -> Response {
    if e.correlation_id.is_empty()
        && crate::identity::oidc_detail(&e.code) == Some(e.message.as_str())
    {
        return failure(e);
    }
    let family = match endpoint {
        Bookmarks | Bookmark | Share => {
            Some(("INVALID_BOOKMARK_REQUEST", "BOOKMARK_REQUEST_FAILED"))
        }
        Workspaces | Projects | Members | Role | Remove | Invitations | Revoke | Accept => {
            Some(("INVALID_WORKSPACE_REQUEST", "WORKSPACE_REQUEST_FAILED"))
        }
        DatasetSchedules | DatasetCancel | DatasetRuns => Some((
            "INVALID_REFRESH_SCHEDULE_REQUEST",
            "DATASET_REFRESH_REQUEST_FAILED",
        )),
        DataRoles => Some(("INVALID_DATA_ROLE_REQUEST", "DATA_ROLE_REQUEST_FAILED")),
        History | Detail => Some(("INVALID_AUTHORING_READ", "AUTHORING_READ_FAILED")),
        _ => None,
    };
    if let Some((bad, failed)) = family {
        return failure(match e.code.as_str() {
            "RESOURCE_NOT_FOUND" if !matches!(endpoint, History | Detail) => denied(),
            "BAD_REQUEST" => invalid(bad),
            "INTERNAL_ERROR" => error(500, failed),
            _ => error(e.status, &e.code),
        });
    }
    failure(e)
}

async fn dispatch(
    app: Arc<AppState>,
    endpoint: Endpoint,
    path: HashMap<String, String>,
    req: Request,
) -> ServiceResult<Response> {
    match endpoint {
        Health => return ok(json!({"status":"ok"})).await,
        Metrics => {
            return Ok(response(
                200,
                app.metrics.render(),
                "text/plain; version=0.0.4; charset=utf-8",
            ));
        }
        Database | Ready => {
            let mut healthy = app.store.ready().await.unwrap_or(false);
            if endpoint == Ready {
                for check in &app.readiness_checks {
                    if !healthy {
                        break;
                    }
                    healthy = check.check().await.unwrap_or(false);
                }
            }
            let status = match (endpoint, healthy) {
                (Ready, true) => "ready",
                (Ready, false) => "not_ready",
                (_, true) => "ok",
                _ => "db_unavailable",
            };
            return reply(if healthy { 200 } else { 503 }, json!({"status":status})).await;
        }
        UploadLinkFile => return crate::upload_links::file(app, req).await,
        _ => {}
    }
    let p = authenticate(req.headers(), app.verifier.as_ref())
        .await
        .map_err(|mut e| {
            if app.verifier.oidc() && e.code == "OIDC_TOKEN_INVALID" {
                e.correlation_id.clear();
            }
            e
        })?;
    let (parts, body) = req.into_parts();
    let mut params = HashMap::<String, Vec<String>>::new();
    for (key, value) in
        url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
    {
        params
            .entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    let context = Context {
        app,
        p,
        endpoint,
        method: parts.method,
        headers: parts.headers,
        path,
        params,
    };
    context.handle(body).await
}

async fn not_found() -> Response {
    response(404, "Not Found", "text/plain; charset=utf-8")
}

pub fn build_router(state: AppState) -> Router {
    let app = Arc::new(state);
    let mut router = Router::new();
    for &(template, methods, endpoint) in ROUTES {
        if !app.registered(endpoint) {
            continue;
        }
        let handler = move |AxumState(app): AxumState<Arc<AppState>>,
                            path: Result<Path<HashMap<String, String>>, PathRejection>,
                            req: Request| async move {
            let Ok(Path(path)) = path else {
                return not_found().await;
            };
            if path.values().any(|s| s.contains('/')) {
                return not_found().await;
            }
            let method = if req.method() == Method::HEAD {
                "GET"
            } else {
                req.method().as_str()
            };
            if !methods.split(", ").any(|m| m == method) {
                let mut res = response(405, "Method Not Allowed", "text/plain; charset=utf-8");
                res.headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static(methods));
                res.extensions_mut().insert(RouteLabel(template));
                return res;
            }
            let mut res = dispatch(app, endpoint, path, req)
                .await
                .unwrap_or_else(|e| route_error(endpoint, e));
            res.extensions_mut().insert(RouteLabel(template));
            res
        };
        router = router.route(template, any(handler));
    }
    router
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            app.clone(),
            observability::middleware,
        ))
        .with_state(app)
}

pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    axum::serve(listener, build_router(state)).await
}
