use std::sync::Arc;

use reqwest::Method;
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::client::BackendClient;
use crate::safety::{
    ToolFailure, contains_sensitive_text, scan_forbidden_carriers, sdk_result_fits,
    validate_path_id,
};

pub const TOOL_NAMES: &[&str] = &[
    "analysis_key_influencers",
    "analysis_decomposition",
    "analysis_ask",
    "manage_data_roles",
    "manage_bookmarks",
    "workspaces_list",
    "workspace_projects_list",
    "project_access_inspect",
    "tabular_sources_list",
    "refresh_schedules_list",
    "refresh_schedule_runs_list",
    "job_status_get",
    "runtime_state_get",
];

const VERSION: &str = "Report version identifier whose governed data the call uses.";
const PROJECT: &str = "Project identifier in the caller's tenant.";
const DEFAULT_PAGE_LIMIT: u64 = 10;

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

fn read_tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    properties: Value,
    required: &'static [&'static str],
) -> Tool {
    tool(Spec {
        name,
        title,
        description,
        properties,
        required,
        read_only: true,
        destructive: false,
        idempotent: true,
    })
}

fn limit_schema(default: u64) -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 100, "default": default})
}

fn state_schema() -> Value {
    json!({"type": "object", "required": ["target_page_id"], "properties": {"target_page_id": {"type": "string", "minLength": 1}}, "description": "Optional schema_version, active_filters, active_selections, parameter_states, active_drills, slicer_values, navigator_selections, navigator_mark_selections, analysis, map_views."})
}

pub fn tools() -> Vec<Tool> {
    let query = json!({"type": "object", "description": "Typed QuerySpec copied from the visual's governed query; never SQL."});
    let scalar = json!({"type": ["string", "number", "boolean", "null"]});
    vec![
        tool(Spec {
            name: "analysis_key_influencers",
            title: "Key influencers",
            description: "Compare an exact outcome with grouped logistic regression, or compare numeric means by direction. Up to 50,000 grouped rows and 256 parameters. Check constant_factors and numeric_factors for limitations. Avoid causal claims.",
            properties: json!({
                "version_id": {"type": "string", "description": VERSION},
                "query": query,
                "outcome": {"type": "string", "description": "Select alias of the outcome field."},
                "direction": {"enum":["increase","decrease"], "description":"For numeric outcomes, compare each group's mean with the remaining observations. Pass target as null and omit alpha and max_depth."},
                "factors": {"type": "array", "items": {"type": "string", "minLength": 1}, "minItems": 1, "maxItems": 12, "uniqueItems": true, "description": "Select aliases of grouped fields or simple avg/sum on a physical numeric field of the outcome table. These use observation values grouped by weighted quartiles, not aggregated totals."},
                "count": {"type": "string", "description": "Select alias of count(outcome), without distinct or aggregate filters."},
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
            description: "Interpret a question as a typed query and suggest a chart. Pass prior context for follow-ups. Ambiguous terms return candidates.",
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
            name: "manage_bookmarks",
            title: "Manage report bookmarks",
            description: "List, get, create, update, share or delete saved views. Create needs name and state. Other actions except list need bookmark_id. Only owners can change bookmarks.",
            properties: json!({
                "action": {"type": "string", "enum": ["list", "get", "create", "update", "share", "delete"]},
                "version_id": {"type": "string", "description": VERSION},
                "bookmark_id": {"type": "string"},
                "include_shared": {"type": "boolean", "default": true, "description": "List only."},
                "limit": limit_schema(100),
                "name": {"type": "string", "minLength": 1, "maxLength": 120},
                "description": {"type": ["string", "null"], "maxLength": 500},
                "state": state_schema(),
                "visibility": {"type": "string", "enum": ["private", "shared", "version"], "description": "Required for share. Create defaults to private."},
                "shared_with": {"type": "array", "items": {"type": "string"}, "maxItems": 50, "description": "Recipients for shared visibility only."}
            }),
            required: &["version_id", "action"],
            read_only: false,
            destructive: true,
            idempotent: false,
        }),
        tool(Spec {
            name: "manage_data_roles",
            title: "Manage row-level security roles",
            description: "List or change who belongs to the row-level security roles migrated from Tableau or Power BI. Needs permission to manage row-level security. People in no role see no protected rows. Use change only when the user names the people and the role.",
            properties: json!({
                "action": {"type": "string", "enum": ["list", "change"]},
                "project_id": {"type": "string", "description": PROJECT},
                "data_role": {"type": "string", "minLength": 1, "maxLength": 200, "description": "Role name from list. Change only."},
                "add": {"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 200}, "maxItems": 1000, "description": "User IDs to add."},
                "remove": {"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 200}, "maxItems": 1000, "description": "User IDs to remove."}
            }),
            required: &["project_id", "action"],
            read_only: false,
            destructive: true,
            idempotent: true,
        }),
        read_tool(
            "tabular_sources_list",
            "List tabular sources",
            "List loaded sources, row counts and refresh modes. For a migrated dashboard, compare model_tables[].entity with sources[].id. Send each missing entity to manage_data_sources action=bind with the returned base_version and base_checksum.",
            json!({"project_id": {"type": "string", "description": PROJECT},"include_connectors":{"type":"boolean"}}),
            &["project_id"],
        ),
        read_tool(
            "job_status_get",
            "Get job status",
            "Read import job status and version_id. Use runtime_state_get for rendered pages and values.",
            json!({"job_id": {"type": "string", "description": "Job identifier."}}),
            &["job_id"],
        ),
        read_tool(
            "runtime_state_get",
            "Get runtime state",
            "Read a report version's governed render plan and RLS-scoped visual results. Pass first_page or page to bound the payload. A page over the budget returns its list of visuals; add visual to read one.",
            json!({
                "version_id": {"type": "string", "description": VERSION},
                "first_page": {"type": "boolean", "description": "Return only the first page."},
                "page": {"type": "string", "description": "Return only this page identifier."},
                "visual": {"type": "string", "minLength": 1, "maxLength": 512, "description": "Return only this visual, by name or title."}
            }),
            &["version_id"],
        ),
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
            "direction",
            "alpha",
            "min_group",
            "max_depth",
        ],
        "analysis_decomposition" => &["version_id", "query", "value", "candidates", "path", "mode"],
        "analysis_ask" => &["version_id", "question", "datasource", "context"],
        "manage_bookmarks" => &[
            "action",
            "version_id",
            "include_shared",
            "limit",
            "bookmark_id",
            "name",
            "description",
            "state",
            "visibility",
            "shared_with",
        ],
        "manage_data_roles" => &["action", "project_id", "data_role", "add", "remove"],
        "workspaces_list" => &[],
        "workspace_projects_list" => &["workspace_id", "limit", "cursor"],
        "tabular_sources_list" => &["project_id", "include_connectors"],
        "project_access_inspect" | "refresh_schedules_list" => &["project_id"],
        "refresh_schedule_runs_list" => &["project_id", "schedule_id", "limit"],
        "job_status_get" => &["job_id"],
        "runtime_state_get" => &["version_id", "first_page", "page", "visual"],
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

fn page_limit(args: &Map<String, Value>, default: u64) -> Result<String, ToolFailure> {
    match args.get("limit") {
        None => Ok(default.to_string()),
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .map(|n| n.to_string())
            .ok_or_else(|| {
                ToolFailure::invalid_argument("limit must be an integer from 1 to 100.")
            }),
    }
}

pub(crate) fn page_cursor(args: &Map<String, Value>) -> Result<Option<String>, ToolFailure> {
    match args.get("cursor") {
        None => Ok(None),
        Some(Value::String(cursor))
            if (1..=600).contains(&cursor.len())
                && cursor
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=')) =>
        {
            Ok(Some(cursor.clone()))
        }
        Some(_) => Err(ToolFailure::invalid_argument(
            "cursor must be a next_cursor value.",
        )),
    }
}

fn runtime_selection(
    args: &Map<String, Value>,
) -> Result<Vec<(&'static str, String)>, ToolFailure> {
    let first = match args.get("first_page") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => {
            return Err(ToolFailure::invalid_argument(
                "first_page must be a boolean.",
            ));
        }
    };
    match (first, args.contains_key("page")) {
        (true, true) => Err(ToolFailure::invalid_argument(
            "Pass first_page or page, not both.",
        )),
        (true, false) => Ok(vec![("first_page", "true".into())]),
        (false, true) => match args.get("page") {
            Some(Value::String(page))
                if !page.trim().is_empty()
                    && page.len() <= 512
                    && !page.chars().any(char::is_control) =>
            {
                Ok(vec![("page", page.clone())])
            }
            _ => Err(ToolFailure::invalid_argument(
                "page must be a page identifier.",
            )),
        },
        (false, false) => Ok(Vec::new()),
    }
}

type ReadRoute = (Vec<String>, Vec<(&'static str, String)>);

fn read_route(name: &str, args: &Map<String, Value>) -> Result<Option<ReadRoute>, ToolFailure> {
    let route: ReadRoute = match name {
        "workspaces_list" => (vec!["workspaces".into()], Vec::new()),
        "workspace_projects_list" => {
            let mut query = vec![("limit", page_limit(args, DEFAULT_PAGE_LIMIT)?)];
            if let Some(cursor) = page_cursor(args)? {
                query.push(("cursor", cursor));
            }
            let workspace = path_id(args, "workspace_id")?;
            (
                vec!["workspaces".into(), workspace, "projects".into()],
                query,
            )
        }
        "project_access_inspect" | "tabular_sources_list" | "refresh_schedules_list" => {
            let leaf = match name {
                "project_access_inspect" => "access",
                "tabular_sources_list" => "tabular-sources",
                _ => "dataset-refresh-schedules",
            };
            let project = path_id(args, "project_id")?;
            (vec!["projects".into(), project, leaf.into()], Vec::new())
        }
        "refresh_schedule_runs_list" => {
            let query = vec![("limit", page_limit(args, 20)?)];
            let project = path_id(args, "project_id")?;
            let schedule = path_id(args, "schedule_id")?;
            (
                vec![
                    "projects".into(),
                    project,
                    "dataset-refresh-schedules".into(),
                    schedule,
                    "runs".into(),
                ],
                query,
            )
        }
        "job_status_get" => (vec!["jobs".into(), path_id(args, "job_id")?], Vec::new()),
        "runtime_state_get" => {
            let query = runtime_selection(args)?;
            let version = path_id(args, "version_id")?;
            (vec!["versions".into(), version, "runtime".into()], query)
        }
        _ => return Ok(None),
    };
    Ok(Some(route))
}

fn listed(plan: &Value) -> Vec<Value> {
    plan["visuals"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|visual| {
            json!({
                "name": visual["name"],
                "title": visual["title"],
                "kind": visual["kind"],
                "page": visual["page"],
            })
        })
        .collect()
}

fn bounded_runtime(runtime: Value, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
    let wanted = match args.get("visual") {
        None | Some(Value::Null) => {
            if sdk_result_fits(&runtime)? {
                return Ok(runtime);
            }
            return Ok(json!({
                "page_id": runtime["page_id"],
                "visuals": listed(&runtime["plan"]),
                "truncated": true,
                "next": "Call again with visual set to one of these names to read its values.",
            }));
        }
        Some(Value::String(wanted)) if !wanted.is_empty() && wanted.len() <= 512 => wanted,
        Some(_) => {
            return Err(ToolFailure::invalid_argument(
                "visual must be a visual name or title.",
            ));
        }
    };
    let visuals = runtime["plan"]["visuals"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let visual = ["name", "title"]
        .into_iter()
        .find_map(|key| visuals.iter().find(|v| v[key] == wanted.as_str()))
        .cloned()
        .ok_or_else(|| {
            ToolFailure::new(
                "MCP_NOT_FOUND",
                "That visual is not on this page. Call without visual to list them.",
            )
        })?;
    let name = visual["name"].as_str().unwrap_or_default();
    let values = runtime["results"]["visuals"][name].clone();
    let rows = values
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(|column| column.as_array().map(Vec::len))
        .max()
        .unwrap_or(1);
    let mut kept = rows;
    loop {
        let mut shown = values.clone();
        for column in shown
            .as_object_mut()
            .into_iter()
            .flat_map(Map::values_mut)
            .filter_map(Value::as_array_mut)
        {
            column.truncate(kept);
        }
        let result = json!({
            "page_id": runtime["page_id"],
            "visual": visual,
            "values": shown,
            "rows": rows,
            "rows_shown": kept,
        });
        if sdk_result_fits(&result)? {
            return Ok(result);
        }
        if kept == 0 {
            return Err(ToolFailure::new(
                "MCP_RESPONSE_TOO_LARGE",
                "This visual exceeds the response budget. Use analysis_query with a limit.",
            ));
        }
        kept /= 2;
    }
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
    if let Some((segments, query)) = read_route(name, args)? {
        let path: Vec<&str> = std::iter::once("api")
            .chain(segments.iter().map(String::as_str))
            .collect();
        let pairs: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let result = client
            .request_json(token, Method::GET, &path, &pairs, None)
            .await?;
        return if name == "runtime_state_get" {
            bounded_runtime(result, args)
        } else {
            Ok(result)
        };
    }
    if name == "manage_data_roles" {
        return manage_data_roles(client, args, token).await;
    }
    let version = path_id(args, "version_id")?;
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
        "manage_bookmarks" => manage_bookmarks(client, &version, args, token).await,
        _ => Err(ToolFailure::new("MCP_INTERNAL_ERROR", "Unsupported tool.")),
    }
}

async fn manage_data_roles(
    client: &BackendClient,
    args: &Map<String, Value>,
    token: &str,
) -> Result<Value, ToolFailure> {
    let invalid = ToolFailure::invalid_argument;
    let project = path_id(args, "project_id")?;
    let path = ["api", "projects", &project, "data-roles"];
    let changes = args
        .keys()
        .any(|key| matches!(key.as_str(), "data_role" | "add" | "remove"));
    match args.get("action").and_then(Value::as_str) {
        Some("list") if !changes => {
            client
                .request_json(token, Method::GET, &path, &[], None)
                .await
        }
        Some("list") => Err(invalid("list takes only project_id.")),
        Some("change") => {
            let role = args
                .get("data_role")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("change needs data_role."))?;
            let mut body = body_without(args, &["action", "project_id", "data_role"]);
            body["role"] = json!(role);
            client
                .request_json(token, Method::POST, &path, &[], Some(&body))
                .await
        }
        _ => Err(invalid("action must be list or change.")),
    }
}

async fn manage_bookmarks(
    client: &BackendClient,
    version: &str,
    args: &Map<String, Value>,
    token: &str,
) -> Result<Value, ToolFailure> {
    let invalid = ToolFailure::invalid_argument;
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("A bookmark action is required."))?;
    let (method, fields): (Method, &[&str]) = match action {
        "list" => (Method::GET, &["include_shared", "limit"]),
        "get" => (Method::GET, &["bookmark_id"]),
        "delete" => (Method::DELETE, &["bookmark_id"]),
        "create" => (
            Method::POST,
            &["name", "description", "state", "visibility", "shared_with"],
        ),
        "update" => (
            Method::PATCH,
            &["bookmark_id", "name", "description", "state"],
        ),
        "share" => (Method::POST, &["bookmark_id", "visibility", "shared_with"]),
        _ => return Err(invalid("Unknown bookmark action.")),
    };
    if args
        .keys()
        .any(|k| !matches!(k.as_str(), "version_id" | "action") && !fields.contains(&k.as_str()))
    {
        return Err(invalid("Unexpected field for this bookmark action."));
    }
    let mut path = vec!["api", "versions", version, "bookmarks"];
    if action == "list" {
        let include = match args.get("include_shared") {
            None | Some(Value::Bool(true)) => "true",
            Some(Value::Bool(false)) => "false",
            _ => return Err(invalid("include_shared must be a boolean.")),
        };
        let limit = page_limit(args, 100)?;
        return client
            .request_json(
                token,
                method,
                &path,
                &[("include_shared", include), ("limit", &limit)],
                None,
            )
            .await;
    }
    let id;
    if action != "create" {
        id = path_id(args, "bookmark_id")?;
        path.push(&id);
    }
    if action == "share" {
        path.push("share");
    }
    if matches!(action, "get" | "delete") {
        return client.request_json(token, method, &path, &[], None).await;
    }
    let body = bookmark_body(action, args)?;
    client
        .request_json(token, method, &path, &[], Some(&body))
        .await
}

fn bookmark_body(action: &str, args: &Map<String, Value>) -> Result<Value, ToolFailure> {
    let invalid = ToolFailure::invalid_argument;
    let body = body_without(args, &["action", "version_id", "bookmark_id"]);
    if action == "update" && body.as_object().is_none_or(Map::is_empty) {
        return Err(invalid("Update needs name, description or state."));
    }
    text_safe(args, &["name", "description"])?;
    if body["description"]
        .as_str()
        .is_some_and(|s| s.chars().count() > 500)
    {
        return Err(invalid("Description exceeds 500 characters."));
    }
    if (action == "create" || args.contains_key("name"))
        && args
            .get("name")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 120)
    {
        return Err(invalid("Expected a bookmark name of 1 to 120 characters."));
    }
    if action == "create" || args.contains_key("state") {
        let state = &body["state"];
        if state["target_page_id"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(invalid("state.target_page_id is required."));
        }
        scan_forbidden_carriers(state, "state")?;
    }
    if action == "share" || args.contains_key("visibility") || args.contains_key("shared_with") {
        let shared = match body["visibility"].as_str() {
            Some("shared") => true,
            Some("private" | "version") => false,
            None if action == "create" && !args.contains_key("visibility") => false,
            _ => return Err(invalid("Expected private, shared or version visibility.")),
        };
        let recipients = match args.get("shared_with") {
            Some(Value::Array(values)) => values.as_slice(),
            None => &[],
            _ => return Err(invalid("shared_with must be an array.")),
        };
        if shared == recipients.is_empty()
            || recipients.len() > 50
            || recipients.iter().any(|v| {
                v.as_str()
                    .is_none_or(|s| s.trim().is_empty() || contains_sensitive_text(s))
            })
        {
            return Err(invalid(
                "Only shared visibility requires 1 to 50 recipients.",
            ));
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_over_the_budget_lists_its_visuals_and_reads_them_one_by_one() {
        let long: Vec<String> = (0..20_000).map(|i| format!("row {i}")).collect();
        let runtime = json!({
            "page_id": "Overview",
            "plan": {"visuals": [
                {"name": "p::a", "title": "A", "kind": "bar", "page": "Overview"},
                {"name": "p::b", "title": "B", "kind": "kpi", "page": "Overview"},
            ]},
            "results": {"visuals": {"p::a": {"field:x": long}, "p::b": {"measure:y": 5}}},
        });
        let read = |visual: Value| {
            let args = json!({"version_id": "v", "visual": visual});
            bounded_runtime(runtime.clone(), args.as_object().unwrap())
        };
        let listed = read(Value::Null).unwrap();
        assert_eq!(listed["visuals"][1]["name"], "p::b");
        assert_eq!(listed["truncated"], true);
        assert_eq!(read(json!("B")).unwrap()["values"]["measure:y"], 5);
        let cut = read(json!("p::a")).unwrap();
        assert_eq!(cut["rows"], 20_000);
        let shown = cut["rows_shown"].as_u64().unwrap() as usize;
        assert!(shown > 0 && shown < 20_000);
        assert_eq!(cut["values"]["field:x"].as_array().unwrap().len(), shown);
        assert_eq!(read(json!("nope")).unwrap_err().code, "MCP_NOT_FOUND");
    }

    #[test]
    fn results_with_an_unexpected_shape_read_as_missing_values() {
        let args = json!({"version_id": "v", "visual": "A"});
        for results in [
            json!([]),
            json!("x"),
            json!(1),
            json!({"visuals": []}),
            json!({"visuals": "x"}),
            Value::Null,
        ] {
            let runtime = json!({
                "page_id": "p",
                "plan": {"visuals": [{"name": "a", "title": "A"}]},
                "results": results,
            });
            let read = bounded_runtime(runtime, args.as_object().unwrap()).unwrap();
            assert_eq!(read["values"], Value::Null);
            assert_eq!(read["rows_shown"], 1);
        }
    }
}
