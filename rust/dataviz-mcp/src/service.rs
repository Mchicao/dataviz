use reqwest::{Method, StatusCode};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, LazyLock};

use crate::client::BackendClient;
use crate::config::{HttpServerConfig, ServiceConfig};
use crate::safety::{
    DEFAULT_HISTORY_LIMIT, MAX_DISCOVERY_ITEMS_BYTES, MAX_HISTORY_CURSOR_LENGTH, MAX_HISTORY_LIMIT,
    MAX_TOOL_ARGUMENT_BYTES, ToolFailure, assert_output_safe, contains_sensitive_text,
    json_ascii_wire_len, reject_reserved_top_level_keys, scan_authoring_carriers,
    scan_forbidden_carriers, sdk_result_fits, validate_path_id,
};

pub const MCP_SERVER_VERSION: &str = "1.0.0";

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
    "knowledge_list_assets",
    "knowledge_get_asset",
    "knowledge_get_metric",
    "knowledge_search",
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
    client: BackendClient,
    identity: IdentityMode,
}

impl DataVizMcpService {
    pub fn from_config(config: ServiceConfig) -> Result<Self, String> {
        let client = BackendClient::from_service_config(&config)?;
        Ok(Self {
            client,
            identity: IdentityMode::StaticToken(config.oidc_token),
        })
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_config(ServiceConfig::from_env()?)
    }

    pub fn for_http(config: &HttpServerConfig) -> Result<Self, String> {
        Ok(Self {
            client: BackendClient::from_http_config(config)?,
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

    pub fn tools() -> Vec<Tool> {
        let mut tools = vec![
            make_tool(
                "analysis_query",
                "Run typed analysis",
                "Run a closed typed QuerySpec against the authorized DataVIZ service API with RLS; returns rows plus an evidence snapshot id (persisted when configured). Workflow: call analysis_context first to inspect the authorized semantic model and version; reference only entities, fields, and metrics from it; then call analysis_query; use analysis_get_snapshot with snapshot_id to cite evidence. Example query: {\"from_datasource\":\"telemetry_events\",\"select\":[{\"alias\":\"service_tier\",\"expression\":{\"kind\":\"field_ref\",\"entity\":\"telemetry_events\",\"name\":\"service_tier\"}},{\"alias\":\"total_latency\",\"expression\":{\"kind\":\"agg\",\"name\":\"sum\",\"children\":[{\"kind\":\"field_ref\",\"entity\":\"telemetry_events\",\"name\":\"latency_ms\"}]}}],\"group_by\":[{\"kind\":\"field_ref\",\"entity\":\"telemetry_events\",\"name\":\"service_tier\"}],\"limit\":100}.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "query": {"type": "object", "description": "Typed QuerySpec object containing from_datasource, select, and optional filters, group_by, and limit."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional target version identifier; defaults to current canonical head."}
                }),
                &["project_id", "query"],
                false,
            ),
            make_tool(
                "analysis_get_snapshot",
                "Read saved analysis",
                "Recover an immutable analysis snapshot after current authorization, policy, and expiry checks.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "snapshot_id": {"type": "string", "description": "Immutable analysis snapshot identifier."}
                }),
                &["project_id", "snapshot_id"],
                true,
            ),
            make_tool(
                "analysis_replay",
                "Replay saved analysis",
                "Rerun a saved typed query under current RLS policy; retains the original snapshot and creates a new snapshot.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "snapshot_id": {"type": "string", "description": "Identifier of the saved analysis snapshot to replay."}
                }),
                &["project_id", "snapshot_id"],
                false,
            ),
            make_tool(
                "analysis_context",
                "Inspect analysis schema",
                "Read the authorized canonical semantic schema before planning a typed query.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional target version identifier; must match current canonical head if provided."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "analysis_answer",
                "Ask the DataVIZ analysis agent",
                "Ask the configured native agent for a cited natural-language answer; returns checked citations and snapshots. Use knowledge_search first for business rules or docs.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "question": {"type": "string", "description": "Natural-language analytical question for the agent."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional target version identifier; defaults to current canonical head."}
                }),
                &["project_id", "question"],
                false,
            ),
            make_tool(
                "knowledge_search",
                "Search enterprise knowledge",
                "Search project knowledge (business rules, metric definitions, documentation) through the configured source ACL boundary with a bounded page.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "search": {"type": "string", "description": "Search text query (1 to 500 characters)."},
                    "limit": {"type": "integer", "default": 20, "minimum": 1, "maximum": 100, "description": "Maximum number of search results to return (1 to 100)."}
                }),
                &["project_id", "search"],
                true,
            ),
            make_tool(
                "inspect_project",
                "Inspect project",
                "Inspect the authorized project head, component counts and custom_visual_capabilities.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "inspect_semantic_element",
                "Inspect semantic element",
                "Inspect one semantic entity, metric, parameter, filter, relationship, or rls_intent by stable name.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "target": {"type": "string", "description": "Target semantic section kind: entity, metric, parameter, filter, relationship, or rls_intent."},
                    "name": {"type": "string", "description": "Stable name of the semantic element to inspect."}
                }),
                &["project_id", "target", "name"],
                true,
            ),
            make_tool(
                "search_semantic_elements",
                "Discover semantic fields and metrics",
                "Search canonical entity, field, and metric names and descriptions without returning formulas or data. Follows 64 KiB MCP result budget and head-pinned pagination.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "search": {"type": "string", "default": "", "maxLength": 200, "description": "Substring search filter matched against element names and descriptions."},
                    "target": {"anyOf": [{"type": "string", "enum": ["entity", "field", "metric"]}, {"type": "null"}], "default": null, "description": "Optional filter to restrict results to entities, fields, or metrics."},
                    "entity": {"anyOf": [{"type": "string", "minLength": 1, "maxLength": 512}, {"type": "null"}], "default": null, "description": "Optional entity name to scope field searches."},
                    "limit": {"type": "integer", "default": 50, "minimum": 1, "maximum": 100, "description": "Maximum number of items to return (1 to 100)."},
                    "offset": {"type": "integer", "default": 0, "minimum": 0, "description": "Zero-based index of the first item to return."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional version identifier to anchor pagination to a specific head."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "list_versions",
                "List versions",
                "List authorized durable version metadata for a project.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "list_versions_page",
                "Read version history page",
                "Read bounded version metadata without IR or datasets using an anchored history cursor.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "limit": {"type": "integer", "default": DEFAULT_HISTORY_LIMIT, "minimum": 1, "maximum": MAX_HISTORY_LIMIT, "description": "Maximum number of version records to return."},
                    "cursor": {"anyOf": [{"type": "string", "minLength": 1, "maxLength": MAX_HISTORY_CURSOR_LENGTH}, {"type": "null"}], "default": null, "description": "Opaque pagination cursor from a previous page's next_cursor."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "get_authoring_version",
                "Read exact authoring version",
                "Read and verify the complete canonical three-IR snapshot of one exact version within the 64 KiB response budget.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "version_id": {"type": "string", "description": "Exact version identifier to retrieve."}
                }),
                &["project_id", "version_id"],
                true,
            ),
            make_tool(
                "knowledge_list_assets",
                "List Knowledge assets",
                "List authorized durable Knowledge assets bound to this project.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "asset_kind": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional Knowledge asset kind filter (e.g., metric, document)."},
                    "limit": {"type": "integer", "default": 50, "description": "Maximum number of assets to return (1 to 100)."},
                    "offset": {"type": "integer", "default": 0, "description": "Zero-based index offset for pagination."}
                }),
                &["project_id"],
                true,
            ),
            make_tool(
                "knowledge_get_asset",
                "Get Knowledge asset",
                "Read one authorized durable Knowledge asset bound to this project.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "asset_id": {"type": "string", "description": "Unique Knowledge asset identifier."}
                }),
                &["project_id", "asset_id"],
                true,
            ),
            make_tool(
                "knowledge_get_metric",
                "Get governed metric",
                "Read authorized metric governance, bounded lineage, and prior insights.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "metric_id": {"type": "string", "description": "Governed metric identifier."}
                }),
                &["project_id", "metric_id"],
                true,
            ),
            make_tool(
                "connector_capabilities",
                "Connector capabilities",
                "Discover actual connector capabilities after verifying project read access; roadmap sources remain unsupported.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."}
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
                "Preview typed operations against the current canonical head without applying them.",
                operation_properties(&[]),
                &["project_id"],
                true,
            ),
            make_write_tool(
                "request_authoring_proposal",
                "Request authoring proposal",
                "Persist a typed authoring proposal. Workflow: run validate_operations and preview_operations first, then submit here. Applies directly to the head only with the explicit apply_authoring grant and normal cost. High-cost proposals always stay pending for human review. Never publishes.",
                operation_properties(&[
                    (
                        "message",
                        json!({"type": "string", "default": "", "description": "Descriptive commit or proposal message for the authoring change."}),
                    ),
                    (
                        "expected_base_checksum",
                        json!({"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Expected SHA-256 checksum of current head for optimistic concurrency control."}),
                    ),
                ]),
                &["project_id"],
            ),
            make_write_tool(
                "analysis_propose_dashboard",
                "Propose dashboard from analysis",
                "Run an authorized typed QuerySpec and create a dashboard preview and pending proposal for human review. Workflow: confirm field/entity names with analysis_context and test the query with analysis_query first, then propose. Requires read and authoring permissions. Use simple aggregates with explicit field entities, at most eight columns and one selected grouping dimension; no parameters, selections or sort. Filter ops must be eq, ne, in, not_in, gt, lt, between; other analysis filters cannot be translated to a dashboard proposal. Applies directly only with the explicit apply_authoring grant; otherwise the proposal stays pending. Each successful call creates a new proposal; retrying may create duplicates.",
                json!({
                    "project_id": {"type": "string", "description": "Unique project identifier."},
                    "query": {"type": "object", "description": "Typed QuerySpec object defining the analysis to convert into a dashboard proposal."},
                    "title": {"type": "string", "description": "Title for the proposed dashboard (1 to 200 characters)."},
                    "version_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "description": "Optional target version identifier; defaults to current canonical head."}
                }),
                &["project_id", "query", "title"],
            ),
        ];
        tools.extend(crate::advanced::tools());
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
        if !SUPPORTED_TOOL_NAMES.contains(&name) && !crate::advanced::TOOL_NAMES.contains(&name) {
            return Err(ErrorData::method_not_found::<CallToolRequestMethod>());
        }

        let wire_size = serde_json::to_vec(&args)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if wire_size > MAX_TOOL_ARGUMENT_BYTES {
            return Ok(failure_result(ToolFailure::invalid_argument(
                "Tool arguments exceed the maximum byte budget.",
            )));
        }

        if let Err(failure) = reject_reserved_top_level_keys(&args) {
            return Ok(failure_result(failure));
        }

        match self.dispatch_tool(name, &args, token).await {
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
            Err(failure) => Ok(failure_result(failure)),
        }
    }

    async fn dispatch_tool(
        &self,
        name: &str,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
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
            "knowledge_list_assets" => self.knowledge_list_assets(args, token).await,
            "knowledge_get_asset" => self.knowledge_get_asset(args, token).await,
            "knowledge_get_metric" => self.knowledge_get_metric(args, token).await,
            "knowledge_search" => self.knowledge_search(args, token).await,
            "analysis_context" => self.analysis_context(args, token).await,
            "analysis_query" => self.analysis_query(args, token).await,
            "analysis_get_snapshot" => self.analysis_get_snapshot(args, token).await,
            "analysis_replay" => self.analysis_replay(args, token).await,
            "analysis_answer" => self.analysis_answer(args, token).await,
            "validate_operations" | "preview_operations" | "request_authoring_proposal" => {
                self.authoring_operations(name, args, token).await
            }
            "analysis_propose_dashboard" => self.analysis_propose_dashboard(args, token).await,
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
    ) -> Result<Value, ToolFailure> {
        self.client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", project_id, "authoring"],
                &[],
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
        let state = self.fetch_authoring_state(&project_id, token).await?;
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
        let state = self.fetch_authoring_state(&project_id, token).await?;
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
        let limit = opt_int(args, "limit", 50)?;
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

        let state = self.fetch_authoring_state(&project_id, token).await?;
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
        let state = self.fetch_authoring_state(&project_id, token).await?;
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
                "Version list exceeds the 64 KiB response budget; use list_versions_page.",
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
                "The complete version exceeds the response budget.",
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

    async fn knowledge_list_assets(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let asset_kind = opt_nullable_str(args, "asset_kind")?;
        let limit = opt_int(args, "limit", 50)?;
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
        let limit = opt_int(args, "limit", 20)?;
        if !(1..=100).contains(&limit) {
            return Err(ToolFailure::invalid_argument(
                "limit must be between 1 and 100.",
            ));
        }
        let limit_str = limit.to_string();
        self.client
            .request_json(
                token,
                Method::GET,
                &["api", "projects", &project_id, "knowledge", "search"],
                &[("q", &search), ("limit", &limit_str)],
                None,
            )
            .await
    }

    async fn analysis_context(
        &self,
        args: &Map<String, Value>,
        token: &str,
    ) -> Result<Value, ToolFailure> {
        let project_id = req_id(args, "project_id")?;
        let version_id = match opt_nullable_str(args, "version_id")? {
            Some(raw) => Some(validate_path_id(&raw, "version_id")?),
            None => None,
        };
        let state = self.fetch_authoring_state(&project_id, token).await?;
        let head = require_head(&state)?;
        let head_id = head
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing head version id."))?;
        if let Some(ref req_ver) = version_id
            && req_ver != head_id
        {
            return Err(ToolFailure::invalid_argument(
                "Analysis context requires the current canonical head version.",
            ));
        }
        let semantic = head
            .get("semantic")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Missing semantic model."))?;
        Ok(json!({
            "version_id": head_id,
            "semantic_model": semantic,
        }))
    }

    async fn analysis_query(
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
            .request_json(
                token,
                Method::POST,
                &["api", "projects", &project_id, "analysis"],
                &[],
                Some(&Value::Object(body)),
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
            .request_json(
                token,
                Method::POST,
                &[
                    "api",
                    "projects",
                    &project_id,
                    "analysis",
                    &snapshot_id,
                    "replay",
                ],
                &[],
                None,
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
            .request_json(
                token,
                Method::POST,
                &["api", "projects", &project_id, "agent", "analysis"],
                &[],
                Some(&Value::Object(body)),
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
            return self
                .client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", &project_id, "agent", "proposals"],
                    &[],
                    Some(&payload),
                )
                .await;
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
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new("dataviz", MCP_SERVER_VERSION).with_title("DataVIZ"),
            )
            .with_instructions(format!(
                "DataVIZ governed BI access. Analytical queries run through a closed set of typed query ASTs only: free-form SQL, secrets, and caller identity are never accepted (identity comes from {identity_source}). Read the canonical semantic model, Knowledge, and immutable analysis snapshots; returned evidence keeps provenance (source project, version, and snapshot). Validate and preview authoring operations against the current head, and record mutations as pending proposals awaiting human approval. Direct draft changes require the explicit apply_authoring grant. inspect_project returns custom_visual_capabilities. For custom_visual_spec 2.0.0, declare max_data_points (1–50000) and 1–6 layers. Use Cartesian marks (bar, line, area, point, text, rect or rule) with left/right axes, or only arc layers with theta_role and color_role. For arcs, inner_radius is 0 for pie or up to 0.9 for donut. Optional label_role adds one render unit per row. Bind canonical roles and set optional selection.role to a layer role. Above 5000 render units or 20000 query cells per visual, human confirmation is mandatory even with a grant. This server never publishes, approves, or rolls back changes."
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
        Self::tools()
            .into_iter()
            .find(|tool| tool.name.as_ref() == name)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if let Err(failure) = self.resolve_token(&context.extensions) {
            return Err(ErrorData::invalid_request(failure.format_text(), None));
        }
        Ok(ListToolsResult::with_all_items(Self::tools()))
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

fn make_tool(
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

fn operation_properties(extra: &[(&str, Value)]) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "project_id".into(),
        json!({"type": "string", "description": "Unique project identifier."}),
    );
    for (key, description) in [
        ("semantic_ops", "Batch of typed Semantic operations."),
        (
            "presentation_ops",
            "Batch of typed Presentation operations.",
        ),
        ("interaction_ops", "Batch of typed Interaction operations."),
    ] {
        properties.insert(
            key.into(),
            json!({
                "anyOf": [{"type": "array", "items": {"type": "object"}}, {"type": "null"}],
                "default": null,
                "description": description
            }),
        );
    }
    for (key, value) in extra {
        properties.insert((*key).into(), value.clone());
    }
    Value::Object(properties)
}

fn failure_result(failure: ToolFailure) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(failure.format_text())])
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

fn allowed_keys(name: &str) -> &'static [&'static str] {
    match name {
        "inspect_project" | "list_versions" | "connector_capabilities" => &["project_id"],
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
        "knowledge_search" => &["project_id", "search", "limit"],
        "analysis_context" => &["project_id", "version_id"],
        "analysis_query" => &["project_id", "query", "version_id"],
        "analysis_get_snapshot" | "analysis_replay" => &["project_id", "snapshot_id"],
        "analysis_answer" => &["project_id", "question", "version_id"],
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

pub fn check_tool_names_unique() -> bool {
    let tools = DataVizMcpService::tools();
    let unique: BTreeSet<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    unique.len() == tools.len() && json_ascii_wire_len(&json!({"ok": true})).is_ok()
}
