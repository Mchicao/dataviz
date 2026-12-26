use std::sync::Arc;

use dataviz_pycompat::strip;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::head::HeadCache;
use crate::safety::{assert_output_safe, contains_sensitive_text, reject_reserved_top_level_keys};
use crate::{ProposalOrigin, ResourceRef, Services};

pub const MCP_TOOL_NAMES: &[&str] = &[
    "inspect_project",
    "inspect_semantic_element",
    "search_semantic_elements",
    "list_versions",
    "list_versions_page",
    "get_authoring_version",
    "knowledge_list_assets",
    "knowledge_get_asset",
    "knowledge_get_metric",
    "connector_capabilities",
    "search_visual_capabilities",
    "validate_operations",
    "preview_operations",
    "request_authoring_proposal",
    "analysis_query",
    "analysis_propose_dashboard",
    "analysis_get_snapshot",
    "analysis_replay",
    "analysis_context",
    "analysis_answer",
    "knowledge_search",
    "knowledge_get_document",
];
pub const MCP_DURABLE_WRITE_TOOLS: &[&str] =
    &["analysis_propose_dashboard", "request_authoring_proposal"];
pub const MCP_AUTHORING_PREVIEW_TOOLS: &[&str] = &["validate_operations", "preview_operations"];
pub(crate) const OP_KEYS: [&str; 3] = ["semantic_ops", "presentation_ops", "interaction_ops"];

pub(crate) fn invalid() -> ServiceError {
    ServiceError::new("Invalid tool arguments.", 400, "MCP_INVALID_ARGUMENT")
}

pub(crate) fn rejected(reason: String) -> ServiceError {
    if contains_sensitive_text(&reason) {
        return invalid();
    }
    ServiceError::new(reason, 400, "MCP_OPERATION_REJECTED")
}

pub(crate) fn missing() -> ServiceError {
    ServiceError::new(
        "Resource is not available.",
        404,
        "MCP_RESOURCE_UNAVAILABLE",
    )
}

pub(crate) fn conflict() -> ServiceError {
    ServiceError::new(
        "The request conflicts with the current durable state.",
        409,
        "MCP_STATE_CONFLICT",
    )
}

pub(crate) fn sanitize(e: ServiceError) -> ServiceError {
    let (message, status, code) = match e.code.as_str() {
        "MCP_INVALID_ARGUMENT" | "BAD_REQUEST" => return invalid(),
        "MCP_OPERATION_REJECTED" => return e,
        "MCP_STATE_CONFLICT" | "IDEMPOTENCY_CONFLICT" => return conflict(),
        "MCP_RESOURCE_UNAVAILABLE" | "RESOURCE_NOT_FOUND" => return missing(),
        "MCP_ACCESS_DENIED" | "ACCESS_DENIED" => ("Access denied.", 403, "MCP_ACCESS_DENIED"),
        "MCP_AUTH_EXPIRED" => ("Authentication has expired.", 401, "MCP_AUTH_EXPIRED"),
        "MCP_OUTPUT_BLOCKED" => (
            "The tool result was blocked by the output safety policy.",
            500,
            "MCP_OUTPUT_BLOCKED",
        ),
        "MCP_SERVER_DERIVED_REJECTED" => (
            "Server-derived cost or confirmation parameters are not accepted.",
            400,
            "MCP_SERVER_DERIVED_REJECTED",
        ),
        "MCP_NOT_FOUND" => ("Document is not available.", 404, "MCP_NOT_FOUND"),
        "MCP_ANALYSIS_UNAVAILABLE" if e.message == "Analysis persistence is not configured." => (
            "Analysis persistence is not configured.",
            503,
            "MCP_ANALYSIS_UNAVAILABLE",
        ),
        "MCP_ANALYSIS_UNAVAILABLE" => (
            "Analysis is not configured.",
            503,
            "MCP_ANALYSIS_UNAVAILABLE",
        ),
        "MCP_AGENT_UNAVAILABLE" => (
            "Analysis agent is not configured.",
            503,
            "MCP_AGENT_UNAVAILABLE",
        ),
        "MCP_KNOWLEDGE_UNAVAILABLE" if e.message == "Knowledge search is not configured." => (
            "Knowledge search is not configured.",
            503,
            "MCP_KNOWLEDGE_UNAVAILABLE",
        ),
        "MCP_KNOWLEDGE_UNAVAILABLE" => (
            "Knowledge is not configured.",
            503,
            "MCP_KNOWLEDGE_UNAVAILABLE",
        ),
        "MCP_DISCOVERY_TOO_LARGE"
            if e.message == "A semantic identity exceeds the discovery response budget." =>
        {
            (
                "A semantic identity exceeds the discovery response budget.",
                413,
                "MCP_DISCOVERY_TOO_LARGE",
            )
        }
        "MCP_DISCOVERY_TOO_LARGE" => (
            "Semantic discovery exceeds the response budget.",
            413,
            "MCP_DISCOVERY_TOO_LARGE",
        ),
        "MCP_HISTORY_TOO_LARGE" => (
            "A history identity exceeds the response budget.",
            413,
            "MCP_HISTORY_TOO_LARGE",
        ),
        "MCP_VERSION_TOO_LARGE" => (
            "The complete version exceeds the response budget.",
            413,
            "MCP_VERSION_TOO_LARGE",
        ),
        "AUTHORING_READ_UNAVAILABLE" => (
            "Bounded authoring reads are not supported by this store.",
            503,
            "AUTHORING_READ_UNAVAILABLE",
        ),
        "AUTHORING_VERSION_INVALID" => (
            "The requested version has no valid canonical snapshot.",
            409,
            "AUTHORING_VERSION_INVALID",
        ),
        "INTERNAL_ERROR" | "MCP_INTERNAL_ERROR" => {
            ("The MCP tool failed.", 500, "MCP_INTERNAL_ERROR")
        }
        _ if e.status == 429 => ("Request rate limit exceeded.", 429, "MCP_RATE_LIMITED"),
        _ if e.status >= 500 => ("The MCP tool failed.", e.status, "MCP_INTERNAL_ERROR"),
        _ => ("The request was rejected.", 400, "MCP_REQUEST_REJECTED"),
    };
    ServiceError::new(message, status, code)
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ServiceError::internal("MCP worker failure"))?
}

pub(crate) fn domain(op: &str, mut args: Value) -> ServiceResult<Value> {
    use dataviz_service_domain_core as engine;
    args["protocol"] = json!(engine::PROTOCOL);
    args["op"] = json!(op);
    let bytes = serde_json::to_vec(&args).map_err(|_| invalid())?;
    let mut response: Value =
        serde_json::from_slice(&engine::run(&bytes)).map_err(|_| invalid())?;
    if response["status"] != "ok" {
        return Err(invalid());
    }
    Ok(response["result"].take())
}

pub(crate) fn string(value: &Value) -> ServiceResult<&str> {
    value.as_str().ok_or_else(invalid)
}
pub(crate) fn optional(value: &Value) -> ServiceResult<Option<&str>> {
    if value.is_null() {
        Ok(None)
    } else {
        string(value).map(Some)
    }
}
pub(crate) fn bounded(value: &Value, max: usize) -> ServiceResult<&str> {
    let text = string(value)?;
    let cleaned = strip(text);
    if cleaned.is_empty() || text.chars().count() > max {
        return Err(invalid());
    }
    Ok(cleaned)
}
pub(crate) fn number(
    args: &Value,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> ServiceResult<usize> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    value
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(invalid)
}

fn check_arguments(name: &str, args: &Value) -> ServiceResult<()> {
    let (required, extra): (&[&str], &[&str]) = match name {
        "inspect_semantic_element" => (&["target", "name"], &[]),
        "search_semantic_elements" => (
            &[],
            &[
                "search",
                "target",
                "entity",
                "limit",
                "offset",
                "version_id",
            ],
        ),
        "list_versions_page" => (&[], &["limit", "cursor"]),
        "get_authoring_version" => (&["version_id"], &[]),
        "knowledge_list_assets" => (&[], &["asset_kind", "limit", "offset"]),
        "knowledge_get_asset" => (&["asset_id"], &[]),
        "knowledge_get_metric" => (&["metric_id"], &[]),
        "search_visual_capabilities" => (&[], &["query", "category", "intent", "limit"]),
        "validate_operations" => (&[], &OP_KEYS),
        "preview_operations" => (
            &[],
            &[
                "semantic_ops",
                "presentation_ops",
                "interaction_ops",
                "expected_base_version_id",
                "expected_base_version",
                "expected_base_checksum",
            ],
        ),
        "request_authoring_proposal" => (
            &[],
            &[
                "semantic_ops",
                "presentation_ops",
                "interaction_ops",
                "message",
                "expected_base_version_id",
                "expected_base_version",
                "expected_base_checksum",
            ],
        ),
        "analysis_query" => (&["query"], &["version_id"]),
        "analysis_propose_dashboard" => (&["query", "title"], &["version_id"]),
        "analysis_get_snapshot" | "analysis_replay" => (&["snapshot_id"], &[]),
        "analysis_answer" => (&["question"], &["version_id"]),
        "analysis_context" => (&[], &["version_id"]),
        "knowledge_search" => (
            &["search"],
            &["limit", "source_ids", "kinds", "top_k", "include_context"],
        ),
        "knowledge_get_document" => (
            &["source_id", "document_id"],
            &["chunk_id", "neighbor_chunks", "char_start", "max_chars"],
        ),
        _ => (&[], &[]),
    };
    let fields = args.as_object().ok_or_else(invalid)?;
    if required.iter().any(|key| !fields.contains_key(*key))
        || fields
            .keys()
            .any(|k| !required.contains(&k.as_str()) && !extra.contains(&k.as_str()))
    {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Clone)]
pub struct DataVizMcpAdapter {
    services: Arc<Services>,
    cache: Arc<HeadCache>,
    origin: ProposalOrigin,
    quota_charged: bool,
}

impl DataVizMcpAdapter {
    pub fn new(services: Services) -> Self {
        Self {
            services: Arc::new(services),
            cache: Arc::default(),
            origin: ProposalOrigin::ExternalAgent,
            quota_charged: false,
        }
    }

    pub fn with_quota_charged(mut self) -> Self {
        self.quota_charged = true;
        self
    }

    pub fn with_origin(mut self, origin: ProposalOrigin) -> Self {
        self.origin = origin;
        self
    }

    pub fn session(&self, principal: &Principal) -> McpSession {
        McpSession {
            principal: Arc::new(principal.clone()),
            services: self.services.clone(),
            cache: self.cache.clone(),
            origin: self.origin,
            quota_charged: self.quota_charged,
        }
    }

    pub async fn call(
        &self,
        principal: &Principal,
        project_id: &str,
        name: &str,
        arguments: Value,
    ) -> ServiceResult<Value> {
        self.session(principal)
            .call(project_id, name, arguments)
            .await
    }

    pub async fn authorize_authoring_delivery(
        &self,
        principal: &Principal,
        project_id: &str,
    ) -> ServiceResult<()> {
        self.session(principal)
            .authorize_authoring_delivery(project_id)
            .await
    }
}

#[derive(Clone)]
pub struct McpSession {
    pub(crate) principal: Arc<Principal>,
    pub(crate) services: Arc<Services>,
    pub(crate) cache: Arc<HeadCache>,
    pub(crate) origin: ProposalOrigin,
    pub(crate) quota_charged: bool,
}

impl McpSession {
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    pub(crate) async fn active(&self) -> ServiceResult<()> {
        if self.principal.is_expired(self.services.clock.now().await) {
            return Err(ServiceError::new(
                "Authentication has expired.",
                401,
                "MCP_AUTH_EXPIRED",
            ));
        }
        Ok(())
    }

    pub(crate) fn resource(&self, project: &str) -> ServiceResult<ResourceRef> {
        let project = strip(project);
        if project.is_empty() {
            return Err(invalid());
        }
        Ok(ResourceRef {
            tenant_id: self.principal.tenant_id.clone(),
            organization_id: self.principal.tenant_id.clone(),
            project_id: project.to_owned(),
            version_id: None,
        })
    }

    pub(crate) async fn authorize(
        &self,
        project: &str,
        permission: Permission,
        charge: bool,
    ) -> ServiceResult<ResourceRef> {
        if charge && self.origin != ProposalOrigin::NativeAgent && !self.quota_charged {
            self.services
                .store
                .consume_api_request(&self.principal.tenant_id, &self.principal.id)
                .await?;
        }
        let scope = if permission == Permission::Author {
            Scope::Write
        } else {
            Scope::Read
        };
        self.principal
            .authorize(&[scope], &self.principal.tenant_id)?;
        let resource = self.resource(project)?;
        self.services
            .authorization
            .authorize(&self.principal, permission, &resource)
            .await?;
        Ok(resource)
    }

    pub async fn authorize_authoring_delivery(&self, project: &str) -> ServiceResult<()> {
        self.active()
            .await
            .map_err(|_| ServiceError::access_denied())?;
        self.authorize(project, Permission::Author, false)
            .await
            .map(|_| ())
            .map_err(sanitize)
    }

    pub(crate) async fn version_belongs(
        &self,
        id: Option<&str>,
        project: &str,
    ) -> ServiceResult<bool> {
        let Some(id) = id.filter(|s| !s.is_empty()) else {
            return Ok(false);
        };
        match self
            .services
            .store
            .get_version(&self.principal.tenant_id, id)
            .await
        {
            Ok(v) => Ok(v.project_id == project),
            Err(e) if e.code == "RESOURCE_NOT_FOUND" => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn call(&self, project: &str, name: &str, args: Value) -> ServiceResult<Value> {
        if !MCP_TOOL_NAMES.contains(&name) {
            return Err(ServiceError::new(
                "Tool is not available.",
                404,
                "MCP_TOOL_NOT_ALLOWED",
            ));
        }
        reject_reserved_top_level_keys(args.as_object().ok_or_else(invalid)?)?;
        self.active().await?;
        check_arguments(name, &args)?;
        let result = self.dispatch(project, name, args).await.map_err(sanitize)?;
        let result = blocking(move || {
            assert_output_safe(&result)?;
            Ok(result)
        })
        .await
        .map_err(sanitize)?;
        if matches!(name, "list_versions_page" | "get_authoring_version") {
            let version = if name == "get_authoring_version" {
                Some(string(&result["version"]["id"])?)
            } else {
                None
            };
            self.authorize_read_delivery(string(&result["project_id"])?, version)
                .await
                .map_err(sanitize)?;
        }
        Ok(result)
    }

    async fn dispatch(&self, project: &str, name: &str, args: Value) -> ServiceResult<Value> {
        match name {
            "inspect_project" => self.inspect_project(project).await,
            "inspect_semantic_element" => self.inspect_semantic_element(project, &args).await,
            "search_semantic_elements" => self.search_semantic_elements(project, args).await,
            "list_versions" => self.list_versions(project).await,
            "list_versions_page" => self.list_versions_page(project, &args).await,
            "get_authoring_version" => {
                self.get_authoring_version(project, string(&args["version_id"])?)
                    .await
            }
            "knowledge_search" => self.knowledge_search(project, &args).await,
            "knowledge_get_document" => self.knowledge_get_document(project, &args).await,
            "knowledge_list_assets" | "knowledge_get_metric" | "knowledge_get_asset" => {
                self.knowledge_read(project, name, &args).await
            }
            "connector_capabilities" => {
                self.authorize(project, Permission::Read, true).await?;
                self.services.connector_registry.to_registry_dict().await
            }
            "search_visual_capabilities" => self.search_visual_capabilities(project, args).await,
            "validate_operations" => self.validate_operations(project, args).await,
            "preview_operations" => self.preview_operations(project, args).await,
            "request_authoring_proposal" => {
                self.request_authoring_proposal(project, args, None).await
            }
            _ => self.analysis_tool(project, name, &args).await,
        }
    }
}
