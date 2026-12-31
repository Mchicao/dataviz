use reqwest::{Method, StatusCode};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Map, Value, json};
use std::fmt;
use std::sync::{Arc, LazyLock};

use crate::client::BackendClient;
use crate::config::{HttpServerConfig, ServiceConfig, ToolsMode};
use crate::discovery;
use crate::safety::{
    DEFAULT_HISTORY_LIMIT, MAX_DISCOVERY_ITEMS_BYTES, MAX_HISTORY_CURSOR_LENGTH, MAX_HISTORY_LIMIT,
    MAX_TOOL_ARGUMENT_BYTES, ToolFailure, assert_output_safe, contains_sensitive_text,
    filter_unsafe_knowledge_items, reject_reserved_top_level_keys, scan_authoring_carriers,
    scan_forbidden_carriers, sdk_result_fits, trim_document_window_budget,
    trim_knowledge_search_budget, validate_path_id,
};

mod analysis_context;
pub(crate) mod chain;
mod operation_schema;

use operation_schema::operation_properties;

pub const MCP_SERVER_VERSION: &str = "1.0.0";
const DEFAULT_SEARCH_LIMIT: i64 = 10;
const DEFAULT_KNOWLEDGE_LIMIT: i64 = 5;

static BUSINESS_TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(DataVizMcpService::tools);
static COMPACT_TOOLS: LazyLock<Vec<Tool>> =
    LazyLock::new(|| discovery::compact_tools(&BUSINESS_TOOLS));
static ADAPTIVE_TOOLS: LazyLock<Vec<Tool>> =
    LazyLock::new(|| discovery::profile_tools(&BUSINESS_TOOLS, ToolsMode::Adaptive));
static CODE_TOOLS: LazyLock<Vec<Tool>> =
    LazyLock::new(|| discovery::profile_tools(&BUSINESS_TOOLS, ToolsMode::Code));

static CUSTOM_VISUAL_CAPABILITIES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../custom-visual/src/capabilities.json"))
        .expect("valid embedded custom visual capabilities")
});

const SUPPORTED_TOOL_NAMES: &[&str] = &[
    "inspect_project",
    "inspect_semantic_element",
    "search_semantic_elements",
    "list_versions",
    "list_versions_page",
    "get_authoring_version",
    "connector_capabilities",
    "search_visual_capabilities",
    "knowledge_list_assets",
    "knowledge_get_asset",
    "knowledge_get_metric",
    "knowledge_search",
    "knowledge_get_document",
    "analysis_context",
    "analysis_query",
    "analysis_get_snapshot",
    "analysis_replay",
    "analysis_answer",
    "validate_operations",
    "preview_operations",
    "request_authoring_proposal",
    "analysis_propose_dashboard",
];

#[derive(Clone)]
pub struct VerifiedBearerToken(String);

impl VerifiedBearerToken {
    pub fn new(token: String) -> Self {
        Self(token)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for VerifiedBearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VerifiedBearerToken([REDACTED])")
    }
}

#[derive(Clone)]
enum IdentityMode {
    StaticToken(String),
    PerRequestHttp,
}

#[derive(Clone)]
pub struct DataVizMcpService {
    tools_mode: ToolsMode,
    client: BackendClient,
    identity: IdentityMode,
}

impl DataVizMcpService {
    pub fn from_config(config: ServiceConfig) -> Result<Self, String> {
        Ok(Self {
            tools_mode: config.tools_mode,
            client: BackendClient::new(
                config.service_url,
                config.timeout,
                config.max_upstream_bytes,
            )?,
            identity: IdentityMode::StaticToken(config.oidc_token),
        })
    }

    pub fn for_http(config: &HttpServerConfig) -> Result<Self, String> {
        Ok(Self {
            tools_mode: config.tools_mode,
            client: BackendClient::new(
                config.service_url.clone(),
                config.timeout,
                config.max_upstream_bytes,
            )?,
            identity: IdentityMode::PerRequestHttp,
        })
    }

    pub fn client(&self) -> &BackendClient {
        &self.client
    }

    fn resolve_token(&self, extensions: &Extensions) -> Result<String, ToolFailure> {
        match &self.identity {
            IdentityMode::StaticToken(token) => Ok(token.clone()),
            IdentityMode::PerRequestHttp => extensions
                .get::<http::request::Parts>()
                .and_then(|parts| parts.extensions.get::<VerifiedBearerToken>())
                .or_else(|| extensions.get::<VerifiedBearerToken>())
                .map(|tok| tok.as_str().to_string())
                .filter(|tok| !tok.is_empty())
                .ok_or_else(|| {
                    ToolFailure::new(
                        "MCP_AUTH_EXPIRED",
                        "Authentication has expired or was rejected.",
                    )
                }),
        }
    }

    fn advertised_tools(&self) -> &'static [Tool] {
        match self.tools_mode {
            ToolsMode::Compact => &COMPACT_TOOLS,
            ToolsMode::Adaptive => &ADAPTIVE_TOOLS,
            ToolsMode::Code => &CODE_TOOLS,
            ToolsMode::Full => &BUSINESS_TOOLS,
        }
    }

    pub fn tools() -> Vec<Tool> {
        let mut tools = vec![
            crate::tasks::batch::tool(),
            analysis_context::tool(),
            make_tool(
                "analysis_answer",
                "Ask the DataVIZ analysis agent",
                "Ask a question for a cited answer. Use analysis_query for a prepared QuerySpec.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."},
                    "question": {"type": "string", "description": "Analytical question."},
                    "idempotency_key": {"type":"string","minLength":1,"maxLength":255,"description":"Reuse this key only for retries of this request."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional version ID."}
                }),
                &["project_id", "question", "idempotency_key"],
                false,
            ),
            make_tool(
                "knowledge_search",
                "Search enterprise knowledge",
                "Find authorized passages on business rules or documents. Use knowledge_get_document for more text.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."},
                    "search": {"type": "string", "description": "Search query (1-500 chars)."},
                    "limit": {"type": "integer", "default": DEFAULT_KNOWLEDGE_LIMIT, "minimum": 1, "maximum": 100, "description": "Max results (1-100)."},
                    "source_ids": {"anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "null"}], "default": null, "description": "Optional source ID filter."},
                    "kinds": {"anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "null"}], "default": null, "description": "Optional document kind filter."},
                    "top_k": {"anyOf": [{"type": "integer", "minimum": 1, "maximum": 25}, {"type": "null"}], "default": null, "description": "Max passages (1-25)."},
                    "include_context": {"type": "boolean", "default": false, "description": "Include neighbor passage context."}
                }),
                &["project_id", "search"],
                true,
            ),
            make_tool(
                "knowledge_get_document",
                "Get knowledge document",
                "Read a bounded text window of an authorized enterprise document by source_id and document_id, optionally centered on chunk_id, within the 64 KiB wire budget.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."},
                    "source_id": {"type": "string", "description": "Knowledge source ID."},
                    "document_id": {"type": "string", "description": "Document ID."},
                    "chunk_id": {"anyOf": [{"type": "string", "maxLength": 512}, {"type": "null"}], "default": null, "description": "Chunk ID to center window."},
                    "neighbor_chunks": {"type": "integer", "default": 1, "minimum": 0, "maximum": 2, "description": "Neighbor chunks (0-2)."},
                    "char_start": {"type": "integer", "default": 0, "minimum": 0, "description": "Start char offset."},
                    "max_chars": {"type": "integer", "default": 8000, "minimum": 200, "maximum": 16000, "description": "Max chars (200-16000)."}
                }),
                &["project_id", "source_id", "document_id"],
                true,
            ),
            make_tool(
                "inspect_project",
                "Inspect project",
                "Inspect current project head, component counts and custom_visual_capabilities.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "connector_capabilities",
                "Connector capabilities",
                "Discover supported connector capabilities; roadmap sources remain unsupported.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "search_visual_capabilities",
                "Search visual capabilities",
                "Search visual intents by query/category or inspect exact roles, properties, and examples by intent before authoring presentation_ops.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."},
                    "query": {"anyOf": [{"type": "string", "maxLength": 100}, {"type": "null"}], "default": null, "description": "Keyword search."},
                    "category": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Visual category filter."},
                    "intent": {"anyOf": [{"type": "string", "maxLength": 64}, {"type": "null"}], "default": null, "description": "Exact visual intent or alias for detail, such as bar. Use query for free text."},
                    "limit": {"type": "integer", "default": 15, "minimum": 1, "maximum": 50, "description": "Max visuals (1-50)."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "validate_operations",
                "Validate authoring operations",
                "Validate a closed batch of typed Semantic/Presentation/Interaction operations.",
                operation_properties(&[]),
                &["project_id"],
                true,
            ),
            make_tool(
                "preview_operations",
                "Preview authoring operations",
                "Preview typed operations against the current head without applying them. Send new metrics and the visuals that use them in one call.",
                operation_properties(&[]),
                &["project_id"],
                true,
            ),
            make_write_tool(
                "request_authoring_proposal",
                "Request authoring proposal",
                "Submit after validation and preview. Direct changes require the apply_authoring permission. High-cost changes always await approval.",
                operation_properties(&[
                    (
                        "message",
                        json!({"type": "string", "default": "", "description": "Proposal message."}),
                    ),
                    (
                        "expected_base_checksum",
                        json!({"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Expected head SHA-256 checksum."}),
                    ),
                ]),
                &["project_id"],
            ),
            make_write_tool(
                "analysis_propose_dashboard",
                "Propose dashboard from analysis",
                "Create a dashboard proposal from a tested aggregate QuerySpec with up to 8 columns and one grouping field. Requires read and author access.",
                json!({
                    "project_id": {"type": "string", "description": "Project ID."},
                    "query": {"type": "object", "description": "Typed QuerySpec for the dashboard proposal."},
                    "title": {"type": "string", "description": "Dashboard title (1-200 chars)."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional version ID."}
                }),
                &["project_id", "query", "title"],
            ),
        ];
        tools.extend(crate::advanced::tools());
        tools.extend(crate::tasks::tools());
        tools.push(crate::motion::tool());
        tools
    }

    pub async fn call_by_name(
        &self,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<CallToolResult, ErrorData> {
        let token = match &self.identity {
            IdentityMode::StaticToken(tok) => tok.as_str(),
            IdentityMode::PerRequestHttp => {
                return Ok(failure_result(ToolFailure::new(
                    "MCP_AUTH_EXPIRED",
                    "Authentication has expired or was rejected.",
                )));
            }
        };
        self.call_by_name_with_token(name, args, token).await
    }

    pub async fn call_by_name_with_token(
        &self,
        name: &str,
        args: Map<String, Value>,
        token: &str,
    ) -> Result<CallToolResult, ErrorData> {
        let meta = self.tools_mode != ToolsMode::Full
            && matches!(name, "tool_search" | "tool_call" | "tool_chain")
            && self.advertised_tools().iter().any(|tool| tool.name == name);
        if !meta && !is_business_tool(name) {
            return Err(unknown_tool(name, token, self.tools_mode));
        }

        let wire_size = serde_json::to_vec(&args)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if wire_size.saturating_sub(crate::tasks::upload_allowance(name, &args))
            > MAX_TOOL_ARGUMENT_BYTES
        {
            let csv = name == "manage_data_sources"
                || (name == "tool_call"
                    && args.get("name").and_then(Value::as_str) == Some("manage_data_sources"));
            return Ok(failure_result(ToolFailure::invalid_argument(if csv {
                "MCP accepts at most 65,536 bytes of arguments and 60,000 CSV characters. Use Connections in the web app for up to 64 MiB and 1,000,000 rows."
            } else {
                "Tool arguments exceed the maximum byte budget."
            })));
        }

        if let Err(failure) = reject_reserved_top_level_keys(&args) {
            return Ok(failure_result(failure));
        }

        let mut operation = name;
        let result = match name {
            "tool_search" => discovery::search(&BUSINESS_TOOLS, &args, self.tools_mode),
            "tool_chain" | "tool_call"
                if name == "tool_chain"
                    || (self.tools_mode == ToolsMode::Code && args.contains_key("steps")) =>
            {
                operation = "tool_chain";
                tokio::time::timeout(self.client.timeout(), self.chain(&args, token))
                    .await
                    .unwrap_or_else(|_| {
                        Err(ToolFailure::new(
                            "MCP_TIMEOUT",
                            "Chain deadline exceeded. Use fewer steps.",
                        ))
                    })
            }
            "tool_call" => match unpack_tool_call(&args) {
                Ok((target, arguments)) => {
                    operation = target;
                    self.dispatch_tool(target, arguments, token)
                        .await
                        .map_err(|failure| failure.with_usage(usage(target)).with_hint(target))
                }
                Err(failure) => Err(failure),
            },
            _ => self
                .dispatch_tool(name, &args, token)
                .await
                .map_err(|failure| failure.with_usage(usage(name)).with_hint(name)),
        };
        match result {
            Ok(payload) => {
                if let Err(failure) = assert_output_safe(&payload, Some(token)) {
                    return Ok(failure_result(failure));
                }
                match sdk_result_fits(&payload) {
                    Ok(true) => Ok(CallToolResult::structured(payload)),
                    Ok(false) => Ok(failure_result(ToolFailure::new(
                        "MCP_RESPONSE_TOO_LARGE",
                        "The tool result exceeds the 64 KiB response budget.",
                    ))),
                    Err(failure) => Ok(failure_result(failure)),
                }
            }
            Err(failure) => {
                let retryable = matches!(
                    failure.code,
                    "MCP_TIMEOUT" | "MCP_SERVICE_UNAVAILABLE" | "MCP_RATE_LIMITED"
                ) && can_repeat(operation);
                Ok(tool_error(failure, retryable))
            }
        }
    }

    async fn dispatch_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        if name == "manage_motion" {
            return crate::motion::execute(&self.client, token, args).await;
        }
        let mut fields;
        let (name, args) = if crate::tasks::recognizes(name) {
            fields = args.clone();
            if name == "manage_data_sources" {
                crate::tasks::normalize_csv(&mut fields)?;
            }
            if !token.is_empty()
                && fields
                    .values()
                    .any(|v| v.as_str().is_some_and(|s| s.contains(token)))
            {
                return Err(ToolFailure::invalid_argument(
                    "Do not include credentials in arguments.",
                ));
            }
            let operation = crate::tasks::resolve(name, &fields)?;
            fields.remove("action");
            if !is_existing_operation(operation) {
                return crate::tasks::execute(&self.client, token, operation, &fields).await;
            }
            (operation, &fields)
        } else {
            (name, args)
        };
        let allowed = allowed_keys(name);
        for key in args.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(ToolFailure::invalid_argument("Unknown tool arguments."));
            }
        }
        match name {
            "inspect_project" => self.inspect_project(args, token).await,
            "inspect_semantic_element" => self.inspect_semantic_element(args, token).await,
            "search_semantic_elements" => self.search_semantic_elements(args, token).await,
            "list_versions" => self.list_versions(args, token).await,
            "list_versions_page" => self.list_versions_page(args, token).await,
            "get_authoring_version" => self.get_authoring_version(args, token).await,
            "connector_capabilities" => self.connector_capabilities(args, token).await,
            "search_visual_capabilities" => self.search_visual_capabilities(args, token).await,
            "knowledge_list_assets" => self.knowledge_list_assets(args, token).await,
            "knowledge_get_asset" => self.knowledge_get_asset(args, token).await,
            "knowledge_get_metric" => self.knowledge_get_metric(args, token).await,
            "knowledge_search" => self.knowledge_search(args, token).await,
            "knowledge_get_document" => self.knowledge_get_document(args, token).await,
            "analysis_context" => self.analysis_context(args, token).await,
            "analysis_query" => self.analysis_query(args, token).await,
            "analysis_get_snapshot" => self.analysis_get_snapshot(args, token).await,
            "analysis_replay" => self.analysis_replay(args, token).await,
            "analysis_answer" => self.analysis_answer(args, token).await,
            "validate_operations" | "preview_operations" | "request_authoring_proposal" => {
                self.authoring_operations(name, args, token).await
            }
            "analysis_propose_dashboard" => self.analysis_propose_dashboard(args, token).await,
            "tabular_sources_list" => {
                let include = match args.get("include_connectors") {
                    None => self.tools_mode == ToolsMode::Full,
                    Some(Value::Bool(include)) => *include,
                    _ => {
                        return Err(ToolFailure::invalid_argument(
                            "include_connectors must be boolean.",
                        ));
                    }
                };
                let mut sources =
                    crate::advanced::dispatch(&self.client, name, args, token).await?;
                if !include && let Some(fields) = sources.as_object_mut() {
                    fields.remove("connectors");
                }
                Ok(sources)
            }
            name if crate::advanced::TOOL_NAMES.contains(&name) => {
                crate::advanced::dispatch(&self.client, name, args, token).await
            }
            _ => Err(ToolFailure::new("MCP_INTERNAL_ERROR", "Unsupported tool.")),
        }
    }

    async fn fetch_authoring_state(
        &self,
        project_id: &str,
        token: &str,
        query: &[(&str, &str)],
    ) -> Result<Value, ToolFailure> {
        self.client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", project_id, "authoring"],
                query,
                None,
            )
            .await
    }

    async fn inspect_project(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let state = self.fetch_authoring_state(&project_id, token, &[]).await?;
        let head = require_head(&state)?;
        let semantic = head
            .get("semantic")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ToolFailure::new("MCP_INTERNAL_ERROR", "Canonical semantic model is missing.")
            })?;
        let presentation = head
            .get("presentation")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ToolFailure::new(
                    "MCP_INTERNAL_ERROR",
                    "Canonical presentation IR is missing.",
                )
            })?;
        let interaction = head
            .get("interaction")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ToolFailure::new("MCP_INTERNAL_ERROR", "Canonical interaction IR is missing.")
            })?;

        let raw_pages = presentation
            .get("pages")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                ToolFailure::new(
                    "MCP_INTERNAL_ERROR",
                    "Canonical presentation pages invalid.",
                )
            })?;
        let pages: Vec<Value> = raw_pages
            .iter()
            .map(|page| {
                let visual_count = page
                    .get("visuals")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                json!({
                    "page_id": page.get("page_id").cloned().unwrap_or(Value::Null),
                    "name": page.get("name").cloned().unwrap_or(Value::Null),
                    "visual_count": visual_count,
                })
            })
            .collect();

        let counts = json!({
            "entities": semantic.get("entities").and_then(Value::as_array).map_or(0, Vec::len),
            "metrics": semantic.get("metrics").and_then(Value::as_array).map_or(0, Vec::len),
            "parameters": semantic.get("parameters").and_then(Value::as_array).map_or(0, Vec::len),
            "filters": semantic.get("filters").and_then(Value::as_array).map_or(0, Vec::len),
            "relationships": semantic.get("relationships").and_then(Value::as_array).map_or(0, Vec::len),
            "rls_intents": semantic.get("rls_intents").and_then(Value::as_array).map_or(0, Vec::len),
        });

        Ok(json!({
            "project_id": project_id,
            "doc_id": presentation.get("doc_id").cloned().unwrap_or(Value::Null),
            "custom_visual_capabilities": LazyLock::force(&CUSTOM_VISUAL_CAPABILITIES),
            "editing": "See search_visual_capabilities(intent=bar).editing for page, visual and cross-filter operations.",
            "head": {
                "id": head.get("id").cloned().unwrap_or(Value::Null),
                "version_number": head.get("version_number").cloned().unwrap_or(Value::Null),
                "checksum": head.get("checksum").cloned().unwrap_or(Value::Null),
            },
            "semantic": {
                "name": semantic.get("name").cloned().unwrap_or(Value::Null),
                "schema_version": semantic.get("schema_version").cloned().unwrap_or(Value::Null),
                "counts": counts,
            },
            "presentation": {
                "schema_version": presentation.get("schema_version").cloned().unwrap_or(Value::Null),
                "page_count": pages.len(),
                "pages": pages,
            },
            "interaction": {
                "schema_version": interaction.get("schema_version").cloned().unwrap_or(Value::Null),
                "page_count": interaction.get("pages").and_then(Value::as_array).map_or(0, Vec::len),
                "global_filter_count": interaction.get("global_filters").and_then(Value::as_array).map_or(0, Vec::len),
            }
        }))
    }

    async fn inspect_semantic_element(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let target = req_str(args, "target")?;
        let section_key = match target.as_str() {
            "entity" => "entities",
            "metric" => "metrics",
            "parameter" => "parameters",
            "filter" => "filters",
            "relationship" => "relationships",
            "rls_intent" => "rls_intents",
            _ => return Err(ToolFailure::invalid_argument("Unknown semantic target.")),
        };
        let element_name = req_nonempty_trimmed(args, "name")?;
        let state = self
            .fetch_authoring_state(&project_id, token, &[("part", "semantic")])
            .await?;
        let head = require_head(&state)?;
        let version_number = head.get("version_number").cloned().ok_or_else(|| {
            ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head version number.")
        })?;
        let items = head
            .get("semantic")
            .and_then(|s| s.get(section_key))
            .and_then(Value::as_array)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing semantic section."))?;
        let found = items
            .iter()
            .find(|item| item.get("name").and_then(Value::as_str) == Some(element_name.as_str()))
            .cloned()
            .ok_or_else(|| {
                ToolFailure::new("MCP_RESOURCE_UNAVAILABLE", "Resource is not available.")
            })?;

        Ok(json!({
            "project_id": project_id,
            "version_number": version_number,
            "target": target,
            "name": element_name,
            "data": found,
        }))
    }

    async fn search_semantic_elements(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let search = opt_str(args, "search")?.unwrap_or_default();
        if search.chars().count() > 200 {
            return Err(ToolFailure::invalid_argument(
                "search must contain at most 200 characters.",
            ));
        }
        let target = opt_nullable_str(args, "target")?;
        if let Some(ref t) = target
            && !matches!(t.as_str(), "entity" | "field" | "metric")
        {
            return Err(ToolFailure::invalid_argument("Unknown discovery target."));
        }
        let entity_filter = match opt_nullable_str(args, "entity")? {
            Some(raw) => {
                let trimmed = dataviz_pycompat::strip(&raw).to_string();
                if trimmed.is_empty() || raw.chars().count() > 512 {
                    return Err(ToolFailure::invalid_argument(
                        "entity must contain between 1 and 512 characters.",
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        let limit = opt_int(args, "limit", DEFAULT_SEARCH_LIMIT)?;
        if !(1..=100).contains(&limit) {
            return Err(ToolFailure::invalid_argument(
                "limit must be between 1 and 100.",
            ));
        }
        let limit = limit as usize;
        let offset = opt_int(args, "offset", 0)?;
        if offset < 0 {
            return Err(ToolFailure::invalid_argument(
                "offset must be a nonnegative integer.",
            ));
        }
        let offset = offset as usize;
        let version_id = match opt_nullable_str(args, "version_id")? {
            Some(raw) => Some(validate_path_id(&raw, "version_id")?),
            None => None,
        };

        let state = self
            .fetch_authoring_state(&project_id, token, &[("part", "semantic")])
            .await?;
        let head = require_head(&state)?;
        let head_id = head
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head id."))?;
        let head_version_number = head.get("version_number").cloned().ok_or_else(|| {
            ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head version_number.")
        })?;
        let head_checksum = head
            .get("checksum")
            .cloned()
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head checksum."))?;

        if let Some(ref req_ver) = version_id
            && req_ver != head_id
        {
            let probe = self
                .client
                .probe_status(
                    token,
                    Method::GET,
                    &[
                        "api",
                        "projects",
                        &project_id,
                        "authoring",
                        "versions",
                        req_ver,
                    ],
                )
                .await?;
            if matches!(probe, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN) {
                return Err(ToolFailure::new(
                    "MCP_RESOURCE_UNAVAILABLE",
                    "Resource is not available.",
                ));
            }
            return Err(ToolFailure::new(
                "MCP_STATE_CONFLICT",
                "Discovery requires the current canonical head; restart pagination.",
            ));
        }

        let semantic = head
            .get("semantic")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ToolFailure::new("MCP_INTERNAL_ERROR", "Canonical semantic model missing.")
            })?;
        let needle = dataviz_pycompat::casefold(dataviz_pycompat::strip(&search));

        let entities = semantic
            .get("entities")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let metrics = semantic
            .get("metrics")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut candidates: Vec<(&'static str, &str, &Value)> = Vec::new();
        for ent in entities {
            let ent_name = ent.get("name").and_then(Value::as_str).unwrap_or("");
            candidates.push(("entity", ent_name, ent));
        }
        for ent in entities {
            let ent_name = ent.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(fields) = ent.get("fields").and_then(Value::as_array) {
                for field in fields {
                    candidates.push(("field", ent_name, field));
                }
            }
        }
        for metric in metrics {
            let ent_name = metric.get("entity").and_then(Value::as_str).unwrap_or("");
            candidates.push(("metric", ent_name, metric));
        }

        let mut items: Vec<Value> = Vec::new();
        let mut total = 0usize;
        let mut used_bytes = 0usize;
        let mut truncated_by_budget = false;

        for (kind, owner, item) in candidates {
            if target.as_deref().is_some_and(|t| t != kind) {
                continue;
            }
            if entity_filter.as_deref().is_some_and(|e| e != owner) {
                continue;
            }
            let item_name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let desc = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !needle.is_empty()
                && !dataviz_pycompat::casefold(item_name).contains(&needle)
                && !dataviz_pycompat::casefold(owner).contains(&needle)
                && !dataviz_pycompat::casefold(desc).contains(&needle)
            {
                continue;
            }
            total += 1;
            if total <= offset || items.len() == limit || truncated_by_budget {
                continue;
            }
            let truncated_desc: String = desc.chars().take(256).collect();
            let desc_truncated = desc.chars().count() > 256;
            let hidden = item.get("hidden").and_then(Value::as_bool).unwrap_or(false);
            let mut summary = Map::new();
            summary.insert("target".into(), Value::String(kind.into()));
            summary.insert("name".into(), Value::String(item_name.into()));
            summary.insert("entity".into(), Value::String(owner.into()));
            summary.insert("hidden".into(), Value::Bool(hidden));
            summary.insert("description".into(), Value::String(truncated_desc));
            summary.insert("description_truncated".into(), Value::Bool(desc_truncated));
            if kind == "entity" {
                let fc = item
                    .get("fields")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                summary.insert("field_count".into(), json!(fc));
            } else {
                let dt = item
                    .get("data_type")
                    .cloned()
                    .unwrap_or(Value::String("unknown".into()));
                summary.insert("data_type".into(), dt);
            }
            let summary_val = Value::Object(summary);
            let encoded_len = serde_json::to_vec(&summary_val)
                .map(|b| b.len() + 2)
                .unwrap_or(usize::MAX);
            if used_bytes.saturating_add(encoded_len) > MAX_DISCOVERY_ITEMS_BYTES {
                if items.is_empty() {
                    return Err(ToolFailure::new(
                        "MCP_DISCOVERY_TOO_LARGE",
                        "A semantic identity exceeds the discovery response budget.",
                    ));
                }
                truncated_by_budget = true;
                continue;
            }
            used_bytes += encoded_len;
            items.push(summary_val);
        }

        let build_page = |count: usize| -> Value {
            let sliced = &items[..count];
            let has_more = offset + count < total;
            json!({
                "project_id": project_id,
                "version_id": head_id,
                "version_number": head_version_number,
                "checksum": head_checksum,
                "search": dataviz_pycompat::strip(&search),
                "target": target,
                "entity": entity_filter,
                "limit": limit,
                "offset": offset,
                "total": total,
                "items": sliced,
                "has_more": has_more,
                "next_offset": if has_more { json!(offset + count) } else { Value::Null },
                "truncated_by_budget": truncated_by_budget || count < items.len(),
            })
        };

        let mut result = build_page(items.len());
        if !sdk_result_fits(&result)? {
            let mut lower = 0usize;
            let mut upper = items.len();
            while lower < upper {
                let mid = (lower + upper).div_ceil(2);
                if sdk_result_fits(&build_page(mid))? {
                    lower = mid;
                } else {
                    upper = mid - 1;
                }
            }
            if lower == 0 {
                return Err(ToolFailure::new(
                    "MCP_DISCOVERY_TOO_LARGE",
                    "Semantic discovery exceeds the response budget.",
                ));
            }
            result = build_page(lower);
        }
        Ok(result)
    }

    async fn list_versions(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let state = self.fetch_authoring_state(&project_id, token, &[]).await?;
        let history = state
            .get("history")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Version history is invalid."))?;
        let versions: Vec<Value> = history
            .iter()
            .filter_map(|row| {
                let obj = row.as_object()?;
                Some(json!({
                    "id": obj.get("id").cloned().unwrap_or(Value::Null),
                    "version_number": obj.get("version_number").cloned().unwrap_or(Value::Null),
                    "checksum": obj.get("checksum").cloned().unwrap_or(Value::Null),
                    "parent_version_id": obj.get("parent_version_id").cloned().unwrap_or(Value::Null),
                    "created_by": obj.get("created_by").cloned().unwrap_or(Value::Null),
                    "message": obj.get("message").cloned().unwrap_or(Value::Null),
                    "created_at": obj.get("created_at").cloned().unwrap_or(Value::Null),
                }))
            })
            .collect();
        let result = json!({
            "project_id": project_id,
            "published_version": state.get("published_version").cloned().unwrap_or(Value::Null),
            "versions": versions,
        });
        if !sdk_result_fits(&result)? {
            return Err(ToolFailure::new(
                "MCP_HISTORY_TOO_LARGE",
                "Version list exceeds the 64 KiB response budget. Use versions with action list.",
            ));
        }
        Ok(result)
    }

    async fn list_versions_page(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let limit = opt_int(args, "limit", DEFAULT_HISTORY_LIMIT as i64)?;
        if !(1..=MAX_HISTORY_LIMIT as i64).contains(&limit) {
            return Err(ToolFailure::invalid_argument(
                "limit must be an integer between 1 and 100.",
            ));
        }
        let cursor = opt_nullable_str(args, "cursor")?;
        if let Some(ref cur) = cursor
            && (cur.is_empty() || cur.len() > MAX_HISTORY_CURSOR_LENGTH)
        {
            return Err(ToolFailure::invalid_argument("Invalid history cursor."));
        }

        let limit_str = limit.to_string();
        let result = self
            .fetch_versions_page_http(&project_id, &limit_str, cursor.as_deref(), token)
            .await?;
        if sdk_result_fits(&result)? {
            return Ok(result);
        }

        let count = result
            .get("versions")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if count <= 1 {
            return Err(ToolFailure::new(
                "MCP_HISTORY_TOO_LARGE",
                "A history identity exceeds the response budget.",
            ));
        }

        let mut lower = 1usize;
        let mut upper = count - 1;
        let mut best: Option<Value> = None;
        while lower <= upper {
            let mid = (lower + upper) / 2;
            let mid_str = mid.to_string();
            let candidate = self
                .fetch_versions_page_http(&project_id, &mid_str, cursor.as_deref(), token)
                .await?;
            if sdk_result_fits(&candidate)? {
                best = Some(candidate);
                lower = mid + 1;
            } else {
                if mid == 1 {
                    break;
                }
                upper = mid - 1;
            }
        }
        best.ok_or_else(|| {
            ToolFailure::new(
                "MCP_HISTORY_TOO_LARGE",
                "A history identity exceeds the response budget.",
            )
        })
    }

    async fn fetch_versions_page_http(
        &self,
        project_id: &str,
        limit_str: &str,
        cursor: Option<&str>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let mut query: Vec<(&str, &str)> = vec![("limit", limit_str)];
        if let Some(c) = cursor {
            query.push(("cursor", c));
        }
        self.client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", project_id, "authoring", "versions"],
                &query,
                None,
            )
            .await
    }

    async fn get_authoring_version(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let version_id = req_id(args, "version_id")?;
        let result = self
            .client
            .request_json(
                token,
                Method::GET,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "authoring",
                    "versions",
                    &version_id,
                ],
                &[],
                None,
            )
            .await?;
        if !sdk_result_fits(&result)? {
            return Err(ToolFailure::new(
                "MCP_VERSION_TOO_LARGE",
                "The complete version exceeds the response budget. Read its model with analysis_context sections and its values with runtime_state_get and visual.",
            ));
        }
        Ok(result)
    }

    async fn connector_capabilities(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let _ = self
            .client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", &project_id, "access"],
                &[],
                None,
            )
            .await?;
        self.client
            .request_json(token, Method::GET, &["api", "connectors"], &[], None)
            .await
    }

    async fn search_visual_capabilities(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let query = opt_nullable_str(args, "query")?;
        if let Some(ref q) = query
            && q.chars().count() > 100
        {
            return Err(ToolFailure::invalid_argument(
                "query must be at most 100 characters.",
            ));
        }
        let category = opt_nullable_str(args, "category")?;
        let intent = opt_nullable_str(args, "intent")?;
        if let Some(ref i) = intent
            && i.chars().count() > 64
        {
            return Err(ToolFailure::invalid_argument(
                "intent must be at most 64 characters.",
            ));
        }
        let limit = opt_int(args, "limit", 15)?;
        if !(1..=50).contains(&limit) {
            return Err(ToolFailure::invalid_argument(
                "limit must be between 1 and 50.",
            ));
        }
        let _ = self
            .client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", &project_id, "access"],
                &[],
                None,
            )
            .await?;
        dataviz_custom_visual::search_visual_capabilities(
            query.as_deref(),
            category.as_deref(),
            intent.as_deref(),
            limit as usize,
        )
        .map_err(ToolFailure::invalid_argument)
    }

    async fn knowledge_list_assets(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let asset_kind = opt_nullable_str(args, "asset_kind")?;
        let limit = opt_int(args, "limit", DEFAULT_SEARCH_LIMIT)?;
        let offset = opt_int(args, "offset", 0)?;
        if offset < 0 {
            return Err(ToolFailure::invalid_argument(
                "offset must be non-negative.",
            ));
        }
        let effective_limit = limit.clamp(1, 100);
        let limit_str = effective_limit.to_string();
        let offset_str = offset.to_string();
        let mut query: Vec<(&str, &str)> = vec![("limit", &limit_str), ("offset", &offset_str)];
        if let Some(ref kind) = asset_kind {
            query.push(("asset_kind", kind));
        }
        let mut envelope = self
            .client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", &project_id, "knowledge", "assets"],
                &query,
                None,
            )
            .await?;
        if let Some(obj) = envelope.as_object_mut() {
            obj.remove("tenant_id");
            obj.insert("project_id".into(), Value::String(project_id));
        }
        Ok(envelope)
    }

    async fn knowledge_get_asset(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let asset_id = req_id(args, "asset_id")?;
        let mut envelope = self
            .client
            .request_json(
                token,
                Method::GET,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "knowledge",
                    "assets",
                    &asset_id,
                ],
                &[],
                None,
            )
            .await?;
        if let Some(obj) = envelope.as_object_mut() {
            obj.remove("tenant_id");
            obj.insert("project_id".into(), Value::String(project_id));
        }
        Ok(envelope)
    }

    async fn knowledge_get_metric(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let metric_id = req_id(args, "metric_id")?;
        let mut envelope = self
            .client
            .request_json(
                token,
                Method::GET,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "knowledge",
                    "metrics",
                    &metric_id,
                ],
                &[],
                None,
            )
            .await?;
        if let Some(obj) = envelope.as_object_mut() {
            obj.remove("tenant_id");
            obj.insert("project_id".into(), Value::String(project_id));
        }
        Ok(envelope)
    }

    async fn knowledge_search(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let search = req_nonempty_trimmed(args, "search")?;
        if search.chars().count() > 500 {
            return Err(ToolFailure::invalid_argument(
                "search must contain 1 to 500 characters.",
            ));
        }
        let limit = opt_int(args, "limit", DEFAULT_KNOWLEDGE_LIMIT)?;
        if !(1..=100).contains(&limit) {
            return Err(ToolFailure::invalid_argument(
                "limit must be between 1 and 100.",
            ));
        }
        let top_k = opt_nullable_int(args, "top_k")?;
        if let Some(k) = top_k
            && !(1..=25).contains(&k)
        {
            return Err(ToolFailure::invalid_argument(
                "top_k must be between 1 and 25.",
            ));
        }
        let source_ids = opt_nullable_str_list(args, "source_ids", 20, 200)?;
        let kinds = opt_nullable_str_list(args, "kinds", 10, 64)?;
        let include_context = opt_bool(args, "include_context", false)?;

        let limit_str = limit.to_string();
        let top_k_str = top_k.map(|k| k.to_string());
        let mut query: Vec<(&str, &str)> = vec![("q", &search), ("limit", &limit_str)];
        if let Some(ref k) = top_k_str {
            query.push(("top_k", k));
        }
        if let Some(ref ids) = source_ids {
            for id in ids {
                query.push(("source_ids", id));
            }
        }
        if let Some(ref ks) = kinds {
            for kind in ks {
                query.push(("kinds", kind));
            }
        }
        if include_context {
            query.push(("include_context", "true"));
        }
        self.client
            .get_projected(
                token,
                &["api", "projects", &project_id, "knowledge", "search"],
                &query,
                |payload| {
                    let mut payload = payload.clone();
                    filter_unsafe_knowledge_items(&mut payload, Some(token));
                    assert_output_safe(&payload, Some(token))?;
                    trim_knowledge_search_budget(payload)
                },
            )
            .await
    }

    async fn knowledge_get_document(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let source_id = req_id(args, "source_id")?;
        if source_id.chars().count() > 200 {
            return Err(ToolFailure::invalid_argument(
                "source_id must contain 1 to 200 characters.",
            ));
        }
        let document_id = req_id(args, "document_id")?;
        let chunk_id = match opt_nullable_str(args, "chunk_id")? {
            Some(raw) => {
                let trimmed = dataviz_pycompat::strip(&raw).to_string();
                if trimmed.is_empty() || raw.chars().count() > 512 {
                    return Err(ToolFailure::invalid_argument(
                        "chunk_id must contain 1 to 512 characters.",
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };
        let neighbor_chunks = opt_int(args, "neighbor_chunks", 1)?;
        if !(0..=2).contains(&neighbor_chunks) {
            return Err(ToolFailure::invalid_argument(
                "neighbor_chunks must be between 0 and 2.",
            ));
        }
        let char_start = opt_int(args, "char_start", 0)?;
        if char_start < 0 {
            return Err(ToolFailure::invalid_argument(
                "char_start must be a non-negative integer.",
            ));
        }
        let max_chars = opt_int(args, "max_chars", 8000)?;
        if !(200..=16000).contains(&max_chars) {
            return Err(ToolFailure::invalid_argument(
                "max_chars must be between 200 and 16000.",
            ));
        }
        let neighbor_str = neighbor_chunks.to_string();
        let start_str = char_start.to_string();
        let max_str = max_chars.to_string();
        let mut query: Vec<(&str, &str)> = vec![
            ("neighbor_chunks", &neighbor_str),
            ("char_start", &start_str),
            ("max_chars", &max_str),
        ];
        if let Some(ref cid) = chunk_id {
            query.push(("chunk_id", cid));
        }
        let payload = self
            .client
            .request_json(
                token,
                Method::GET,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "knowledge",
                    "documents",
                    &source_id,
                    &document_id,
                ],
                &query,
                None,
            )
            .await
            .map_err(|err| {
                if err.code == "MCP_RESOURCE_UNAVAILABLE" {
                    ToolFailure::new("MCP_NOT_FOUND", "Document is not available.")
                } else {
                    err
                }
            })?;
        trim_document_window_budget(payload)
    }

    async fn analysis_query(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        if args.contains_key("queries") {
            return crate::tasks::batch::execute(&self.client, token, args).await;
        }
        let project_id = req_id(args, "project_id")?;
        let query = args
            .get("query")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| ToolFailure::invalid_argument("query must be a QuerySpec object."))?;
        scan_forbidden_carriers(&query, "query")?;
        if !crate::tasks::batch::typed_query(&query) {
            return Err(ToolFailure::invalid_argument(format!(
                "query must be a valid QuerySpec with from_datasource and typed expression clauses. Example: {}",
                crate::tasks::batch::QUERY_EXAMPLE
            )));
        }
        let version_id = match opt_nullable_str(args, "version_id")? {
            Some(raw) => Some(validate_path_id(&raw, "version_id")?),
            None => None,
        };
        let mut body = Map::new();
        body.insert("query".into(), query);
        if let Some(vid) = version_id {
            body.insert("version_id".into(), Value::String(vid));
        }
        self.client
            .submit(
                token,
                &["api", "projects", &project_id, "analysis"],
                &Value::Object(body),
                &req_nonempty_trimmed(args, "idempotency_key")?,
            )
            .await
    }

    async fn analysis_get_snapshot(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let snapshot_id = req_id(args, "snapshot_id")?;
        self.client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", &project_id, "analysis", &snapshot_id],
                &[],
                None,
            )
            .await
    }

    async fn analysis_replay(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let snapshot_id = req_id(args, "snapshot_id")?;
        self.client
            .submit_empty(
                token,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "analysis",
                    &snapshot_id,
                    "replay",
                ],
                None,
                &req_nonempty_trimmed(args, "idempotency_key")?,
            )
            .await
    }

    async fn analysis_answer(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let question = req_nonempty_trimmed(args, "question")?;
        if contains_sensitive_text(&question) {
            return Err(ToolFailure::invalid_argument(
                "question contains prohibited secret-bearing material.",
            ));
        }
        let version_id = match opt_nullable_str(args, "version_id")? {
            Some(raw) => Some(validate_path_id(&raw, "version_id")?),
            None => None,
        };
        let mut body = Map::new();
        body.insert("question".into(), Value::String(question));
        if let Some(vid) = version_id {
            body.insert("version_id".into(), Value::String(vid));
        }
        self.client
            .submit(
                token,
                &["api", "projects", &project_id, "agent", "analysis"],
                &Value::Object(body),
                &req_nonempty_trimmed(args, "idempotency_key")?,
            )
            .await
    }

    async fn authoring_operations(
        &self,
        name: &str,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let mut body = Map::new();
        for key in [
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
            "message",
            "expected_base_checksum",
        ] {
            if let Some(value) = args.get(key) {
                scan_authoring_carriers(value, key)?;
                body.insert(key.into(), value.clone());
            }
        }
        let payload = Value::Object(body);
        if name == "request_authoring_proposal" {
            let mut proposal = self
                .client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", &project_id, "agent", "proposals"],
                    &[],
                    Some(&payload),
                )
                .await?;
            if proposal["status"] == "pending" {
                proposal["next"] = json!(
                    "Nothing changed yet. A person with editor access reviews and applies it in the web app, under Agent proposals. No tool can approve it."
                );
            }
            return Ok(proposal);
        }
        let operation = if name == "validate_operations" {
            "validate"
        } else {
            "preview"
        };
        self.client
            .request_json(
                token,
                Method::POST,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "authoring",
                    "operations",
                    operation,
                ],
                &[],
                Some(&payload),
            )
            .await
    }

    async fn analysis_propose_dashboard(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let query = args
            .get("query")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| ToolFailure::invalid_argument("query must be a QuerySpec object."))?;
        scan_forbidden_carriers(&query, "query")?;
        if !crate::tasks::batch::typed_query(&query) {
            return Err(ToolFailure::invalid_argument(format!(
                "query must be a valid QuerySpec with from_datasource and typed expression clauses. Example: {}",
                crate::tasks::batch::QUERY_EXAMPLE
            )));
        }
        let title = req_nonempty_trimmed(args, "title")?;
        if contains_sensitive_text(&title) {
            return Err(ToolFailure::invalid_argument(
                "title contains prohibited secret-bearing material.",
            ));
        }
        let version_id = match opt_nullable_str(args, "version_id")? {
            Some(raw) => Some(validate_path_id(&raw, "version_id")?),
            None => None,
        };
        let mut body = Map::new();
        body.insert("query".into(), query);
        body.insert("title".into(), Value::String(title));
        if let Some(vid) = version_id {
            body.insert("version_id".into(), Value::String(vid));
        }
        self.client
            .request_json(
                token,
                Method::POST,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "agent",
                    "dashboard-proposals",
                ],
                &[],
                Some(&Value::Object(body)),
            )
            .await
    }
}

impl ServerHandler for DataVizMcpService {
    fn get_info(&self) -> ServerConfig {
        let mut tools_cap = ToolsCapability::default();
        tools_cap.list_changed = Some(false);
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(tools_cap);
        let identity_source = match &self.identity {
            IdentityMode::StaticToken(_) => "the server-configured OIDC token",
            IdentityMode::PerRequestHttp => "the per-request OIDC bearer token",
        };
        let discovery = match self.tools_mode {
            ToolsMode::Code => {
                "Batch related reads in tool_call.steps, including independent ones. Use tool_search for brief signatures. Use tool_call with name and arguments for other actions. "
            }
            ToolsMode::Adaptive | ToolsMode::Compact => {
                "Prefer tool_chain for related reads. Use tool_search for other schemas, then tool_call with name and arguments. "
            }
            ToolsMode::Full => "",
        };
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new("dataviz", MCP_SERVER_VERSION).with_title("DataVIZ"),
            )
            .with_instructions(format!(
                "DataVIZ governed BI. {discovery}Identity comes from {identity_source}. Use a closed set of typed query ASTs only. Never send free-form SQL, secrets or identity. Cite project, version and snapshot. Read passages with knowledge_search and knowledge_get_document. Before editing, check search_visual_capabilities and inspect_project.custom_visual_capabilities (arc uses theta_role and color_role). Validate and preview against the current head. Submit pending proposals awaiting human approval. Direct edits require the apply_authoring permission and normal cost. Never publish, approve or roll back."
            ))
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        if let Err(failure) = self.resolve_token(&context.extensions) {
            return Err(ErrorData::invalid_request(failure.format_text(), None));
        }
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.advertised_tools()
            .iter()
            .chain(BUSINESS_TOOLS.iter())
            .find(|tool| tool.name.as_ref() == name)
            .cloned()
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if let Err(failure) = self.resolve_token(&context.extensions) {
            return Err(ErrorData::invalid_request(failure.format_text(), None));
        }
        Ok(ListToolsResult::with_all_items(
            self.advertised_tools().to_vec(),
        ))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Err(custom_request_error(request))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let token = match self.resolve_token(&context.extensions) {
            Ok(tok) => tok,
            Err(failure) => return Ok(failure_result(failure).into()),
        };
        let args = request.arguments.unwrap_or_default();
        tokio::select! {
            _ = context.ct.cancelled() => {
                Ok(failure_result(ToolFailure::new(
                    "MCP_CANCELLED",
                    "The MCP request was cancelled.",
                )).into())
            }
            res = self.call_by_name_with_token(&request.name, args, &token) => {
                res.map(Into::into)
            }
        }
    }
}

fn is_business_tool(name: &str) -> bool {
    name == "manage_motion" || crate::tasks::recognizes(name) || is_existing_operation(name)
}

fn is_existing_operation(name: &str) -> bool {
    SUPPORTED_TOOL_NAMES.contains(&name) || crate::advanced::TOOL_NAMES.contains(&name)
}

fn unpack_tool_call(args: &Map<String, Value>) -> Result<(&str, &Map<String, Value>), ToolFailure> {
    let name = args.get("name").and_then(Value::as_str);
    let arguments = args.get("arguments").and_then(Value::as_object);
    match (name, arguments) {
        (Some(name), Some(arguments)) if args.len() == 2 && is_business_tool(name) => {
            reject_reserved_top_level_keys(arguments)?;
            Ok((name, arguments))
        }
        (Some(name), Some(_)) if args.len() == 2 && !closest_tools(name).is_empty() => {
            Err(ToolFailure::invalid_argument(format!(
                "Unknown tool name. Closest: {}.",
                closest_tools(name).join(", ")
            )))
        }
        _ => Err(ToolFailure::invalid_argument(
            "Expected a DataVIZ tool name and an arguments object. Use tool_search to find a tool.",
        )),
    }
}

fn closest_tools(name: &str) -> Vec<String> {
    let query = json!({"query": name.replace('_', " "), "detail": "index"});
    let found = query
        .as_object()
        .and_then(|args| discovery::search(&BUSINESS_TOOLS, args, ToolsMode::Code).ok());
    found
        .as_ref()
        .and_then(|found| found["tools"].as_array())
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn usage(name: &str) -> Option<String> {
    crate::tasks::usage(name).or_else(|| {
        let keys = allowed_keys(name);
        (!keys.is_empty()).then(|| format!("{name}({})", keys.join(",")))
    })
}

pub(crate) fn make_tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&'static str],
    idempotent: bool,
) -> Tool {
    let schema = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
    .as_object()
    .expect("schema object")
    .clone();
    let output_schema = Arc::new(
        json!({"type": "object"})
            .as_object()
            .expect("output schema object")
            .clone(),
    );
    let mut tool = Tool::new(name, description, schema);
    tool.title = Some(title.into());
    tool.output_schema = Some(output_schema);
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(idempotent)
            .open_world(false),
    );
    tool
}

fn make_write_tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    properties: Value,
    required: &'static [&'static str],
) -> Tool {
    let mut tool = make_tool(name, title, description, properties, required, false);
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
    );
    tool
}

pub(crate) fn custom_request_error(request: CustomRequest) -> ErrorData {
    if request.method == "tools/call" {
        return ErrorData::invalid_params("Expected a tool name and an arguments object.", None);
    }
    ErrorData::new(ErrorCode::METHOD_NOT_FOUND, "Method not found", None)
}

pub(crate) fn unknown_tool(name: &str, token: &str, mode: ToolsMode) -> ErrorData {
    let hint = if mode == ToolsMode::Full {
        "tools/list"
    } else {
        "tool_search"
    };
    let safe = (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        && (token.is_empty() || !name.contains(token))
        && ![
            "token", "secret", "password", "bearer", "api_key", "sk_", "ghp_",
        ]
        .iter()
        .any(|marker| name.contains(marker));
    let label = if safe { name } else { "[redacted]" };
    ErrorData::new(
        ErrorCode::METHOD_NOT_FOUND,
        format!("Unknown tool '{label}'. Use {hint} to find available tools."),
        None,
    )
}

pub(crate) fn failure_result(failure: ToolFailure) -> CallToolResult {
    tool_error(failure, false)
}

fn can_repeat(operation: &str) -> bool {
    operation == "tool_chain"
        || BUSINESS_TOOLS
            .iter()
            .find(|tool| tool.name == operation)
            .and_then(|tool| tool.annotations.as_ref())
            .is_some_and(|hints| {
                hints.read_only_hint == Some(true) || hints.idempotent_hint == Some(true)
            })
}

fn tool_error(failure: ToolFailure, retryable: bool) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text(failure.format_text())]);
    result.structured_content =
        Some(json!({"code": failure.code, "message": failure.message, "retryable": retryable}));
    result
}

fn require_head(state: &Value) -> Result<&Map<String, Value>, ToolFailure> {
    state
        .get("head")
        .and_then(Value::as_object)
        .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Authoring head is missing."))
}

fn req_str(args: &Map<String, Value>, key: &str) -> Result<String, ToolFailure> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ToolFailure::invalid_argument(format!("{key} must be a string.")))
}

fn req_nonempty_trimmed(args: &Map<String, Value>, key: &str) -> Result<String, ToolFailure> {
    let raw = req_str(args, key)?;
    let trimmed = dataviz_pycompat::strip(&raw);
    if trimmed.is_empty() {
        return Err(ToolFailure::invalid_argument(format!(
            "{key} must not be empty."
        )));
    }
    Ok(trimmed.to_string())
}

fn req_id(args: &Map<String, Value>, key: &str) -> Result<String, ToolFailure> {
    let raw = req_str(args, key)?;
    validate_path_id(&raw, key)
}

fn opt_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, ToolFailure> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be a string."
        ))),
    }
}

fn opt_nullable_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be a string or null."
        ))),
    }
}

fn opt_int(args: &Map<String, Value>, key: &str, default: i64) -> Result<i64, ToolFailure> {
    match args.get(key) {
        None => Ok(default),
        Some(Value::Number(num)) => num
            .as_i64()
            .filter(|_| num.is_i64() || num.is_u64())
            .ok_or_else(|| ToolFailure::invalid_argument(format!("{key} must be an integer."))),
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be an integer."
        ))),
    }
}

fn opt_nullable_int(args: &Map<String, Value>, key: &str) -> Result<Option<i64>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num
            .as_i64()
            .filter(|_| num.is_i64() || num.is_u64())
            .map(Some)
            .ok_or_else(|| {
                ToolFailure::invalid_argument(format!("{key} must be an integer or null."))
            }),
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be an integer or null."
        ))),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str, default: bool) -> Result<bool, ToolFailure> {
    match args.get(key) {
        None => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be a boolean."
        ))),
    }
}

fn opt_nullable_str_list(
    args: &Map<String, Value>,
    key: &str,
    max_items: usize,
    max_len: usize,
) -> Result<Option<Vec<String>>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.len() > max_items {
                return Err(ToolFailure::invalid_argument(format!(
                    "{key} must contain at most {max_items} items."
                )));
            }
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_str().ok_or_else(|| {
                    ToolFailure::invalid_argument(format!("{key} entries must be strings."))
                })?;
                let trimmed = dataviz_pycompat::strip(raw);
                if trimmed.is_empty()
                    || trimmed.chars().count() > max_len
                    || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f || b == b',')
                {
                    return Err(ToolFailure::invalid_argument(format!(
                        "{key} contains an invalid entry."
                    )));
                }
                let owned = trimmed.to_string();
                if !result.contains(&owned) {
                    result.push(owned);
                }
            }
            if result.is_empty() {
                Ok(None)
            } else {
                Ok(Some(result))
            }
        }
        Some(_) => Err(ToolFailure::invalid_argument(format!(
            "{key} must be an array of strings or null."
        ))),
    }
}

fn allowed_keys(name: &str) -> &'static [&'static str] {
    match name {
        "inspect_project" | "list_versions" | "connector_capabilities" => &["project_id"],
        "search_visual_capabilities" => &["project_id", "query", "category", "intent", "limit"],
        "inspect_semantic_element" => &["project_id", "target", "name"],
        "search_semantic_elements" => &[
            "project_id",
            "search",
            "target",
            "entity",
            "limit",
            "offset",
            "version_id",
        ],
        "list_versions_page" => &["project_id", "limit", "cursor"],
        "get_authoring_version" => &["project_id", "version_id"],
        "knowledge_list_assets" => &["project_id", "asset_kind", "limit", "offset"],
        "knowledge_get_asset" => &["project_id", "asset_id"],
        "knowledge_get_metric" => &["project_id", "metric_id"],
        "knowledge_search" => &[
            "project_id",
            "search",
            "limit",
            "source_ids",
            "kinds",
            "top_k",
            "include_context",
        ],
        "knowledge_get_document" => &[
            "project_id",
            "source_id",
            "document_id",
            "chunk_id",
            "neighbor_chunks",
            "char_start",
            "max_chars",
        ],
        "analysis_context" => &[
            "project_id",
            "version_id",
            "section",
            "entity",
            "limit",
            "offset",
        ],
        "analysis_query" => &[
            "project_id",
            "query",
            "queries",
            "version_id",
            "idempotency_key",
        ],
        "analysis_get_snapshot" => &["project_id", "snapshot_id"],
        "analysis_replay" => &["project_id", "snapshot_id", "idempotency_key"],
        "analysis_answer" => &["project_id", "question", "version_id", "idempotency_key"],
        "validate_operations" | "preview_operations" => &[
            "project_id",
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
        ],
        "request_authoring_proposal" => &[
            "project_id",
            "message",
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
            "expected_base_checksum",
        ],
        "analysis_propose_dashboard" => &["project_id", "query", "title", "version_id"],
        name => crate::advanced::allowed_keys(name),
    }
}
