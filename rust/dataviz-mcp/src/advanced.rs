use std::sync::Arc;

use reqwest::Method;
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::client::BackendClient;
use crate::safety::{
    ToolFailure, contains_sensitive_text, scan_forbidden_carriers, validate_path_id,
};

pub const TOOL_NAMES: &[&str] = &[
    "analysis_key_influencers",
    "analysis_decomposition",
    "analysis_ask",
    "bookmarks_list",
    "bookmark_get",
    "bookmark_create",
    "bookmark_update",
    "bookmark_share",
    "bookmark_delete",
];

const VERSION: &str = "Report version identifier whose governed data the call uses.";

struct Spec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    properties: Value,
    required: &'static [&'static str],
    read_only: bool,
    destructive: bool,
    idempotent: bool,
}

fn tool(spec: Spec) -> Tool {
    let schema = json!({
        "type": "object",
        "properties": spec.properties,
        "required": spec.required,
        "additionalProperties": false
    });
    let mut tool = Tool::new(
        spec.name,
        spec.description,
        schema.as_object().cloned().unwrap_or_default(),
    );
    tool.title = Some(spec.title.into());
    tool.output_schema = Some(Arc::new(
        json!({"type": "object"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    ));
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(spec.read_only)
            .destructive(spec.destructive)
            .idempotent(spec.idempotent)
            .open_world(false),
    );
    tool
}

fn field_schema() -> Value {
    json!({"type": "object", "properties": {"name": {"type": "string"}, "entity": {"type": "string"}},
           "required": ["name"], "additionalProperties": false})
}

fn state_schema() -> Value {
    json!({"type": "object", "description": "Closed bookmark state: schema_version, target_page_id, active_filters, active_selections, parameter_states, active_drills, slicer_values, navigator_selections, navigator_mark_selections, analysis, map_views."})
}

pub fn tools() -> Vec<Tool> {
    let query = json!({"type": "object", "description": "Typed QuerySpec copied from the visual's governed query; never SQL."});
    let scalar = json!({"type": ["string", "number", "boolean", "null"]});
    vec![
        tool(Spec {
            name: "analysis_key_influencers",
            title: "Key influencers",
            description: "Fit a grouped binomial logistic regression over a governed contingency query (outcome and factor fields grouped, plus a count) and return adjusted odds ratios, Wald p-values with Benjamini-Hochberg correction, and significance-gated segments. Associations, not causation. RLS applies; inputs over the row budget fail instead of truncating.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "query": query,
                "outcome": {"type": "string", "description": "Select alias of the categorical outcome field."},
                "factors": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8, "description": "Select aliases of explanatory fields."},
                "count": {"type": "string", "description": "Select alias of the count aggregate."},
                "target": scalar,
                "alpha": {"type": "number", "description": "Significance level, default 0.05."},
                "min_group": {"type": "number", "description": "Minimum observations per reported group, default 10."},
                "max_depth": {"type": "integer", "description": "Segment tree depth 1-4, default 3."}
            }),
            required: &[
                "version_id",
                "query",
                "outcome",
                "factors",
                "count",
                "target",
            ],
            read_only: true,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "analysis_decomposition",
            title: "Decomposition branches",
            description: "Split a governed single-measure query by candidate fields under a branch path and rank the candidates by their highest or lowest member.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "query": query,
                "value": {"type": "string", "description": "Select alias of the measure."},
                "candidates": {"type": "array", "maxItems": 12, "items": {"type": "object", "properties": {"alias": {"type": "string"}, "field": field_schema()}, "required": ["alias", "field"], "additionalProperties": false}},
                "path": {"type": "array", "maxItems": 16, "items": {"type": "object", "properties": {"field": field_schema(), "value": scalar}, "required": ["field", "value"], "additionalProperties": false}},
                "mode": {"type": "string", "enum": ["high", "low"]}
            }),
            required: &["version_id", "query", "value", "candidates", "path"],
            read_only: true,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "analysis_ask",
            title: "Ask the report",
            description: "Resolve a natural-language question against the governed semantic model (names, synonyms and bounded member values) into a typed query, pick a chart intent, and return the RLS-scoped answer. Pass the previous interpretation as context for follow-ups. Ambiguous or unknown terms return candidates instead of guesses.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "question": {"type": "string", "maxLength": 500},
                "datasource": {"type": "string", "description": "Datasource of the report queries."},
                "context": {"type": ["object", "null"], "description": "Previous result.interpretation for follow-up questions."}
            }),
            required: &["version_id", "question", "datasource"],
            read_only: true,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "bookmarks_list",
            title: "List bookmarks",
            description: "List bookmarks the caller owns or that are shared with them for a report version.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "include_shared": {"type": "boolean", "default": true},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 100}
            }),
            required: &["version_id"],
            read_only: true,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "bookmark_get",
            title: "Get bookmark",
            description: "Read one visible bookmark.",
            properties: json!({"version_id": {"type": "string", "description": VERSION}, "bookmark_id": {"type": "string"}}),
            required: &["version_id", "bookmark_id"],
            read_only: true,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "bookmark_create",
            title: "Create bookmark",
            description: "Save a private bookmark of report state (filters, selections, drills, analysis and map views). Only the caller owns it.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "name": {"type": "string", "maxLength": 120},
                "description": {"type": ["string", "null"], "maxLength": 500},
                "state": state_schema(),
                "visibility": {"type": "string", "enum": ["private", "shared", "version"]},
                "shared_with": {"type": "array", "items": {"type": "string"}, "maxItems": 50}
            }),
            required: &["version_id", "name", "state"],
            read_only: false,
            destructive: false,
            idempotent: false,
        }),
        tool(Spec {
            name: "bookmark_update",
            title: "Update bookmark",
            description: "Partially update a bookmark the caller owns.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "bookmark_id": {"type": "string"},
                "name": {"type": "string", "maxLength": 120},
                "description": {"type": ["string", "null"], "maxLength": 500},
                "state": state_schema()
            }),
            required: &["version_id", "bookmark_id"],
            read_only: false,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "bookmark_share",
            title: "Share bookmark",
            description: "Change who can see a bookmark the caller owns: private, shared with up to 50 same-tenant principals, or everyone who can read the version.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "bookmark_id": {"type": "string"},
                "visibility": {"type": "string", "enum": ["private", "shared", "version"]},
                "shared_with": {"type": "array", "items": {"type": "string"}, "maxItems": 50}
            }),
            required: &["version_id", "bookmark_id", "visibility"],
            read_only: false,
            destructive: false,
            idempotent: true,
        }),
        tool(Spec {
            name: "bookmark_delete",
            title: "Delete bookmark",
            description: "Delete a bookmark the caller owns.",
            properties: json!({"version_id": {"type": "string", "description": VERSION}, "bookmark_id": {"type": "string"}}),
            required: &["version_id", "bookmark_id"],
            read_only: false,
            destructive: true,
            idempotent: true,
        }),
    ]
}

pub fn allowed_keys(name: &str) -> &'static [&'static str] {
    match name {
        "analysis_key_influencers" => &[
            "version_id",
            "query",
            "outcome",
            "factors",
            "count",
            "target",
            "alpha",
            "min_group",
            "max_depth",
        ],
        "analysis_decomposition" => &["version_id", "query", "value", "candidates", "path", "mode"],
        "analysis_ask" => &["version_id", "question", "datasource", "context"],
        "bookmarks_list" => &["version_id", "include_shared", "limit"],
        "bookmark_get" | "bookmark_delete" => &["version_id", "bookmark_id"],
        "bookmark_create" => &[
            "version_id",
            "name",
            "description",
            "state",
            "visibility",
            "shared_with",
        ],
        "bookmark_update" => &["version_id", "bookmark_id", "name", "description", "state"],
        "bookmark_share" => &["version_id", "bookmark_id", "visibility", "shared_with"],
        _ => &[],
    }
}

fn path_id(args: &Map<String, Value>, key: &str) -> Result<String, ToolFailure> {
    let raw = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolFailure::invalid_argument(format!("{key} must be a string.")))?;
    validate_path_id(raw, key)
}

fn text_safe(args: &Map<String, Value>, keys: &[&str]) -> Result<(), ToolFailure> {
    for key in keys {
        match args.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) if !contains_sensitive_text(text) => {}
            Some(Value::String(_)) => {
                return Err(ToolFailure::invalid_argument(format!(
                    "{key} contains prohibited secret-bearing material."
                )));
            }
            Some(_) => {
                return Err(ToolFailure::invalid_argument(format!(
                    "{key} must be a string."
                )));
            }
        }
    }
    Ok(())
}

fn body_without(args: &Map<String, Value>, skip: &[&str]) -> Value {
    Value::Object(
        args.iter()
            .filter(|(key, _)| !skip.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}

pub async fn dispatch(
    client: &BackendClient,
    name: &str,
    args: &Map<String, Value>,
    token: &str,
) -> Result<Value, ToolFailure> {
    let version = path_id(args, "version_id")?;
    let bookmarks = ["api", "versions", version.as_str(), "bookmarks"];
    match name {
        "analysis_key_influencers" | "analysis_decomposition" | "analysis_ask" => {
            if let Some(query) = args.get("query") {
                if !query.is_object() {
                    return Err(ToolFailure::invalid_argument(
                        "query must be a QuerySpec object.",
                    ));
                }
                scan_forbidden_carriers(query, "query")?;
            }
            if let Some(context) = args.get("context").filter(|c| !c.is_null()) {
                scan_forbidden_carriers(context, "context")?;
            }
            text_safe(args, &["question"])?;
            let operation = match name {
                "analysis_key_influencers" => "key_influencers",
                "analysis_decomposition" => "decomposition",
                _ => "ask",
            };
            let mut body = body_without(args, &["version_id", "context"]);
            body["operation"] = json!(operation);
            if let Some(context) = args.get("context").filter(|c| !c.is_null()) {
                body["context"] = context.clone();
            }
            client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "versions", &version, "analysis"],
                    &[],
                    Some(&body),
                )
                .await
        }
        "bookmarks_list" => {
            let include = match args.get("include_shared") {
                None | Some(Value::Bool(true)) => "true",
                Some(Value::Bool(false)) => "false",
                Some(_) => {
                    return Err(ToolFailure::invalid_argument(
                        "include_shared must be a boolean.",
                    ));
                }
            };
            let limit = match args.get("limit") {
                None => 100,
                Some(value) => value
                    .as_u64()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or_else(|| {
                        ToolFailure::invalid_argument("limit must be an integer from 1 to 100.")
                    })?,
            }
            .to_string();
            client
                .request_json(
                    token,
                    Method::GET,
                    &bookmarks,
                    &[("include_shared", include), ("limit", &limit)],
                    None,
                )
                .await
        }
        "bookmark_create" | "bookmark_update" | "bookmark_share" | "bookmark_get"
        | "bookmark_delete" => {
            text_safe(args, &["name", "description"])?;
            if let Some(state) = args.get("state") {
                if !state.is_object() {
                    return Err(ToolFailure::invalid_argument("state must be an object."));
                }
                scan_forbidden_carriers(state, "state")?;
            }
            if name == "bookmark_create" {
                let body = body_without(args, &["version_id"]);
                return client
                    .request_json(token, Method::POST, &bookmarks, &[], Some(&body))
                    .await;
            }
            let id = path_id(args, "bookmark_id")?;
            let item = [
                "api",
                "versions",
                version.as_str(),
                "bookmarks",
                id.as_str(),
            ];
            let body = body_without(args, &["version_id", "bookmark_id"]);
            match name {
                "bookmark_get" => {
                    client
                        .request_json(token, Method::GET, &item, &[], None)
                        .await
                }
                "bookmark_delete" => {
                    client
                        .request_json(token, Method::DELETE, &item, &[], None)
                        .await
                }
                "bookmark_update" => {
                    client
                        .request_json(token, Method::PATCH, &item, &[], Some(&body))
                        .await
                }
                _ => {
                    let share = [
                        "api",
                        "versions",
                        version.as_str(),
                        "bookmarks",
                        id.as_str(),
                        "share",
                    ];
                    client
                        .request_json(token, Method::POST, &share, &[], Some(&body))
                        .await
                }
            }
        }
        _ => Err(ToolFailure::new("MCP_INTERNAL_ERROR", "Unsupported tool.")),
    }
}
