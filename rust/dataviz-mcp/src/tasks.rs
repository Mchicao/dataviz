pub(crate) mod batch;
mod governance;
mod migrated;
mod preparation;

pub(crate) use migrated::MAX_LOAD;

use crate::client::BackendClient;
use crate::safety::{ToolFailure, contains_sensitive_text, validate_path_id};
use crate::service::make_tool;
use base64::{Engine, prelude::BASE64_STANDARD};
use reqwest::Method;
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

type Args = Map<String, Value>;
type Fields = &'static [&'static str];

struct Action {
    name: &'static str,
    operation: &'static str,
    required: Fields,
    optional: Fields,
}

const fn action(
    name: &'static str,
    operation: &'static str,
    required: Fields,
    optional: Fields,
) -> Action {
    Action {
        name,
        operation,
        required,
        optional,
    }
}

fn action_signature(action: &Action) -> String {
    let fields = action
        .required
        .iter()
        .map(|s| s.to_string())
        .chain(action.optional.iter().map(|s| format!("{s}?")))
        .collect::<Vec<_>>();
    format!("{}({})", action.name, fields.join(","))
}

pub(crate) fn action_schema(name: &str, action: &str) -> Result<Value, ToolFailure> {
    let selected = GROUPS
        .iter()
        .find(|group| group.name == name)
        .and_then(|group| group.actions.iter().find(|a| a.name == action))
        .ok_or_else(|| {
            ToolFailure::invalid_argument(
                "Unknown grouped action. Omit action to discover the tool.",
            )
        })?;
    let mut properties = json!({"action":{"type":"string","const":selected.name}});
    for &field in selected.required.iter().chain(selected.optional) {
        properties[field] = property(field, name);
    }
    let required = std::iter::once("action")
        .chain(selected.required.iter().copied())
        .collect::<Vec<_>>();
    Ok(
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    )
}

pub(crate) fn signatures(
    name: &str,
    action: Option<&str>,
    terms: &[&str],
) -> Result<Option<Value>, ToolFailure> {
    let Some(group) = GROUPS.iter().find(|g| g.name == name) else {
        if action.is_some() {
            return Err(ToolFailure::invalid_argument(
                "Use detail=full for this tool.",
            ));
        }
        return Ok(None);
    };
    let matching = group
        .actions
        .iter()
        .filter(|a| action.is_none_or(|key| key == a.name))
        .collect::<Vec<_>>();
    if matching.is_empty() {
        return Err(ToolFailure::invalid_argument(
            "Unknown action. Omit action to list available signatures.",
        ));
    }
    let mut view = json!({"required":"action","signatures":matching.iter().map(|a|action_signature(a)).collect::<Vec<_>>(),"optional":"?"});
    if name == "manage_data_sources"
        && matching
            .iter()
            .any(|a| a.optional.contains(&"steps") || a.required.contains(&"steps"))
    {
        let steps = preparation::matching_steps(terms);
        view["example_step"] = json!({"op":"rename","column":"old","to":"new"});
        if !steps.is_empty() {
            view["steps"] = json!(steps);
        }
    }
    Ok(Some(view))
}

pub(crate) fn usage(name: &str) -> Option<String> {
    let group = GROUPS.iter().find(|g| g.name == name)?;
    let all = group
        .actions
        .iter()
        .map(action_signature)
        .collect::<Vec<_>>();
    Some(format!("{name} action={}", all.join(" | ")))
}

enum Access {
    Read,
    Write,
    Replace,
}

struct Group {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    access: Access,
    actions: &'static [Action],
}

const GROUPS: &[Group] = &[
    Group {
        name: "manage_publication",
        title: "Publication candidates",
        access: Access::Write,
        description: "Request publication or rollback of a numbered version, list open requests, or review a candidate summary. Approval and activation stay separate.",
        actions: &[
            action(
                "request",
                "request_publication",
                &["project_id", "target_version"],
                &[],
            ),
            action(
                "request_rollback",
                "request_publication_rollback",
                &["project_id", "target_version"],
                &[],
            ),
            action("list", "list_publication_requests", &["project_id"], &[]),
            action("review", "review_publication", &["candidate_id"], &[]),
        ],
    },
    Group {
        name: "inspect_connections",
        title: "Connection metadata",
        access: Access::Read,
        description: "List project connections or get metadata by source_id. Requires manage_connections. Secrets are excluded.",
        actions: &[
            action(
                "list",
                "list_connections",
                &["project_id"],
                &["limit", "offset"],
            ),
            action("get", "get_connection", &["project_id", "source_id"], &[]),
        ],
    },
    Group {
        name: "versions",
        title: "Version history",
        access: Access::Read,
        description: "List versions by cursor, get one version_id or compare version_id with other_version_id across model, presentation and interaction. list_proposals returns submitted change proposals with their status and, once approved, the draft_version_id. get_proposal shows what one changes.",
        actions: &[
            action(
                "list",
                "list_versions_page",
                &["project_id"],
                &["limit", "cursor"],
            ),
            action(
                "get",
                "get_authoring_version",
                &["project_id", "version_id"],
                &[],
            ),
            action(
                "compare",
                "compare_versions",
                &["project_id", "version_id", "other_version_id"],
                &[],
            ),
            action(
                "list_proposals",
                "list_authoring_proposals",
                &["project_id"],
                &[],
            ),
            action(
                "get_proposal",
                "get_authoring_proposal",
                &["project_id", "proposal_id"],
                &[],
            ),
        ],
    },
    Group {
        name: "semantic_explorer",
        title: "Semantic fields and metrics",
        access: Access::Read,
        description: "Search entities, fields and metrics. Inspect by target and name for an entity, metric, parameter, filter, relationship or rls_intent.",
        actions: &[
            action(
                "search",
                "search_semantic_elements",
                &["project_id"],
                &[
                    "target",
                    "search",
                    "entity",
                    "offset",
                    "limit",
                    "version_id",
                ],
            ),
            action(
                "inspect",
                "inspect_semantic_element",
                &["project_id", "target", "name"],
                &[],
            ),
        ],
    },
    Group {
        name: "knowledge_assets",
        title: "Knowledge assets and metrics",
        access: Access::Read,
        description: "List project assets, get by asset_id or read governance and lineage by metric_id.",
        actions: &[
            action(
                "list",
                "knowledge_list_assets",
                &["project_id"],
                &["asset_kind", "limit", "offset"],
            ),
            action(
                "get",
                "knowledge_get_asset",
                &["project_id", "asset_id"],
                &[],
            ),
            action(
                "metric",
                "knowledge_get_metric",
                &["project_id", "metric_id"],
                &[],
            ),
        ],
    },
    Group {
        name: "analysis_snapshots",
        title: "Analysis snapshots",
        access: Access::Write,
        description: "Get a saved snapshot or replay its query with current row permissions to create a new snapshot.",
        actions: &[
            action(
                "get",
                "analysis_get_snapshot",
                &["project_id", "snapshot_id"],
                &[],
            ),
            action(
                "replay",
                "analysis_replay",
                &["project_id", "snapshot_id", "idempotency_key"],
                &[],
            ),
        ],
    },
    Group {
        name: "workspace_explorer",
        title: "Workspaces and projects",
        access: Access::Read,
        description: "List accessible workspaces or page through projects by workspace_id. An empty list means this identity belongs to no workspace; an owner must invite it in the web app.",
        actions: &[
            action("list", "workspaces_list", &[], &[]),
            action(
                "projects",
                "workspace_projects_list",
                &["workspace_id"],
                &["limit", "cursor"],
            ),
        ],
    },
    Group {
        name: "refresh_monitor",
        title: "Scheduled refresh history",
        access: Access::Read,
        description: "List dataset refresh schedules or read recent runs by schedule_id.",
        actions: &[
            action("list", "refresh_schedules_list", &["project_id"], &[]),
            action(
                "runs",
                "refresh_schedule_runs_list",
                &["project_id", "schedule_id"],
                &["limit"],
            ),
        ],
    },
    Group {
        name: "manage_projects",
        title: "Create workspace project",
        access: Access::Write,
        description: "Create a project in an existing workspace or inspect its current version and pages. A new project already has one empty page, page-1: add visuals to it instead of adding a page. Use workspace_explorer to list projects.",
        actions: &[
            action("inspect", "inspect_project", &["project_id"], &[]),
            action(
                "create",
                "create_project",
                &["workspace_id", "name", "idempotency_key"],
                &["description"],
            ),
        ],
    },
    Group {
        name: "inspect_permissions",
        title: "Inspect access and roles",
        access: Access::Read,
        description: "Check effective project permissions for this session (may be narrower than workspace role) or list members and invitations.",
        actions: &[
            action(
                "invitations",
                "list_invitations",
                &["workspace_id"],
                &["project_id", "limit"],
            ),
            action("access", "project_access_inspect", &["project_id"], &[]),
            action(
                "members",
                "list_members",
                &["workspace_id"],
                &["project_id", "limit", "cursor"],
            ),
        ],
    },
    Group {
        name: "manage_members",
        title: "Change members and access levels",
        access: Access::Replace,
        description: "Give a signed-in person viewer or editor access, change it, remove them or revoke an invitation. Omit project_id for the whole workspace. Takes effect immediately and requires manage rights. Read inspect_permissions members first: member_id is principal_id and current_access is their present role there, none if absent. Owners and new invitation links are handled by a person in the app.",
        actions: &[
            action(
                "set_access",
                "set_member_access",
                &[
                    "workspace_id",
                    "member_id",
                    "access_level",
                    "current_access",
                    "idempotency_key",
                ],
                &["project_id"],
            ),
            action(
                "remove",
                "remove_member",
                &[
                    "workspace_id",
                    "member_id",
                    "current_access",
                    "idempotency_key",
                ],
                &["project_id"],
            ),
            action(
                "revoke_invitation",
                "revoke_invitation",
                &["workspace_id", "invitation_id", "idempotency_key"],
                &["project_id"],
            ),
        ],
    },
    Group {
        name: "import_dashboard",
        title: "Import Tableau or Power BI",
        access: Access::Replace,
        description: "Upload a small file, validate an upload reference, submit, check or cancel a job. For files up to 1 GiB, upload_link returns a curl command and a browser_url, valid for 15 minutes. upload, that curl command and link_status return the source_key, source_name and source_kind that submit needs. A waiting job reports jobs_ahead. The result is a draft. validate_result checks only the completed version structure.",
        actions: &[
            action(
                "upload",
                "upload_source",
                &[
                    "project_id",
                    "source_name",
                    "content_base64",
                    "idempotency_key",
                ],
                &[],
            ),
            action(
                "upload_link",
                "create_upload_link",
                &["project_id", "source_name", "idempotency_key"],
                &[],
            ),
            action(
                "link_status",
                "upload_link_status",
                &["project_id", "link_id"],
                &[],
            ),
            action(
                "validate",
                "validate_import",
                &["project_id", "source_kind", "source_key", "source_name"],
                &[],
            ),
            action(
                "submit",
                "submit_import",
                &[
                    "project_id",
                    "version_id",
                    "source_kind",
                    "source_key",
                    "source_name",
                    "idempotency_key",
                ],
                &["display_name"],
            ),
            action("status", "job_status_get", &["job_id"], &[]),
            action("cancel", "cancel_job", &["job_id"], &[]),
            action(
                "validate_result",
                "validate_import_result",
                &["project_id", "job_id"],
                &[],
            ),
        ],
    },
    Group {
        name: "manage_data_sources",
        title: "Connect a data source",
        access: Access::Write,
        description: "For migrated reports call model_tables to find unloaded tables. Repeat with entity for column names and types. Use bind with that entity, base_version, base_checksum, a fresh idempotency_key and csv_text lines including headers. Bind replaces that table in a draft and requires manage_connections, author and write. Use create for a new table; number, date and boolean columns get their type unless a change_type step sets another. Use operations for CSV steps, inspect/import for PostgreSQL. Never send credentials.",
        actions: &[
            action("operations", "csv_operations", &[], &[]),
            action(
                "model_tables",
                "list_model_tables",
                &["project_id"],
                &["entity", "limit", "offset"],
            ),
            action(
                "bind",
                "csv_bind",
                &[
                    "project_id",
                    "entity",
                    "csv_text",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                ],
                &[],
            ),
            action("recipe", "csv_recipe", &["project_id", "source_id"], &[]),
            action(
                "preview",
                "csv_preview",
                &["project_id", "csv_text"],
                &["steps", "tables", "limit", "offset"],
            ),
            action(
                "create",
                "csv_create",
                &[
                    "project_id",
                    "source_id",
                    "csv_text",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                ],
                &["steps", "tables"],
            ),
            action(
                "reimport",
                "csv_reimport",
                &[
                    "project_id",
                    "source_id",
                    "csv_text",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                    "steps",
                ],
                &["tables"],
            ),
            action(
                "inspect",
                "inspect_postgres",
                &["project_id", "profile_id"],
                &["offset", "limit"],
            ),
            action(
                "import",
                "import_postgres",
                &[
                    "project_id",
                    "profile_id",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                ],
                &[],
            ),
        ],
    },
    Group {
        name: "migrated_connections",
        title: "Migrated database connections",
        access: Access::Write,
        description: "List the databases a migrated Tableau or Power BI dashboard reads, read the Power Query code of one table with queries, test one table or load tables into a new draft. list also returns migration warnings and modeling advice. Requires manage_connections. People enter the login in the DataVIZ app. Never ask for or send passwords.",
        actions: &[
            action(
                "list",
                "list_migrated",
                &["project_id"],
                &["limit", "offset"],
            ),
            action(
                "queries",
                "migrated_queries",
                &["project_id", "entity"],
                &["limit", "offset"],
            ),
            action("test", "test_migrated", &["project_id", "entity"], &[]),
            action(
                "load",
                "load_migrated",
                &[
                    "project_id",
                    "entities",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                ],
                &[],
            ),
        ],
    },
    Group {
        name: "manage_refresh",
        title: "Manage dataset refresh",
        access: Access::Replace,
        description: "Run a PostgreSQL profile refresh into a draft, save a recurring schedule or cancel one. Use refresh_monitor for history.",
        actions: &[
            action(
                "run",
                "refresh_postgres",
                &[
                    "project_id",
                    "profile_id",
                    "base_version",
                    "base_checksum",
                    "idempotency_key",
                ],
                &[],
            ),
            action(
                "schedule",
                "save_schedule",
                &["project_id", "profile_id", "interval_seconds"],
                &[
                    "next_due_at",
                    "missed_run_policy",
                    "max_attempts",
                    "enabled",
                ],
            ),
            action(
                "cancel",
                "cancel_schedule",
                &["project_id", "schedule_id"],
                &[],
            ),
        ],
    },
    Group {
        name: "export_dashboard",
        title: "Export a dashboard",
        access: Access::Read,
        description: "Export canonical dashboard JSON without rows. Use section for one model component, or offset and limit for a large file. power_bi prepares a Power BI project (.pbip) with its data in one .zip and returns api_path, where the person downloads it with their DataVIZ session. Tell them next_step and every notice: what the file changes or leaves out.",
        actions: &[
            action(
                "json",
                "export_json",
                &["project_id", "version_id"],
                &["section", "offset", "limit"],
            ),
            action(
                "power_bi",
                "export_power_bi",
                &["project_id", "version_id"],
                &[],
            ),
        ],
    },
    Group {
        name: "manage_knowledge",
        title: "Knowledge documents and refresh",
        access: Access::Replace,
        description: "Index private text with an HTTPS citation or manage enterprise knowledge refresh schedules. revoke_source deletes the indexed documents of one connected source, stops its refresh schedules and disables its connection. Saving and revoking require manage_connections.",
        actions: &[
            action(
                "list_schedules",
                "list_knowledge_schedules",
                &["project_id"],
                &["limit", "offset"],
            ),
            action(
                "get_schedule",
                "get_knowledge_schedule",
                &["project_id", "schedule_id"],
                &[],
            ),
            action(
                "save_schedule",
                "save_knowledge_schedule",
                &["project_id", "version_id", "source_id", "interval_seconds"],
                &["next_due_at", "enabled"],
            ),
            action(
                "create",
                "create_document",
                &["project_id", "document_id", "title", "text", "source_url"],
                &[],
            ),
            action(
                "update",
                "update_document",
                &[
                    "project_id",
                    "document_id",
                    "title",
                    "text",
                    "source_url",
                    "content_checksum",
                ],
                &[],
            ),
            action(
                "revoke_source",
                "revoke_knowledge_source",
                &[
                    "project_id",
                    "source_id",
                    "binding_generation",
                    "idempotency_key",
                ],
                &[],
            ),
        ],
    },
];

const MAX_UPLOAD_CHARS: usize = 900_000;

pub(crate) fn upload_allowance(tool: &str, args: &Args) -> usize {
    let (tool, args) = match (tool, args.get("arguments")) {
        ("tool_call", Some(Value::Object(arguments))) => (
            args.get("name").and_then(Value::as_str).unwrap_or_default(),
            arguments,
        ),
        _ => (tool, args),
    };
    if tool != "import_dashboard" || args.get("action").and_then(Value::as_str) != Some("upload") {
        return 0;
    }
    args.get("content_base64")
        .and_then(Value::as_str)
        .map_or(0, |content| content.len().min(MAX_UPLOAD_CHARS))
}

fn property(key: &str, group: &str) -> Value {
    match key {
        "csv_text" => {
            json!({"oneOf":[{"type":"array","items":{"type":"string","pattern":"^[^\\r\\n]*$"},"minItems":1},{"type":"string","minLength":1,"maxLength":60000}],"description":"Inline UTF-8 CSV including header, max 60000 characters in MCP. The web app accepts 64 MiB and 1,000,000 rows per direct upload. Prefer lines like [\"a,b\",\"x,1\"] to avoid shell escaping. No paths or URLs."})
        }
        "tables" => {
            json!({"type":"object","additionalProperties":{"oneOf":[{"type":"string"},{"type":"array","items":{"type":"string","pattern":"^[^\\r\\n]*$"},"minItems":1}]},"description":"Named CSV strings or line arrays for append/join."})
        }
        "steps" => {
            json!({"type":"array","maxItems":64,"items":{"type":"object","required":["op"]},"description":"Ordered steps, e.g. {\"op\":\"rename\",\"column\":\"old\",\"to\":\"new\"}. Fetch recipe before reimport or send [] for unchanged input."})
        }
        "source_id" if group == "manage_data_sources" => json!({"type":"string","maxLength":128}),
        "target_version" => json!({"type":"integer","minimum":1}),
        "entity" if matches!(group, "migrated_connections" | "manage_data_sources") => {
            json!({"type":"string","maxLength":500})
        }
        "entities" => {
            json!({"type":"array","minItems":1,"maxItems":migrated::MAX_TABLES,"items":{"type":"string","minLength":1,"maxLength":500},"description":"Table names from list."})
        }
        "source_id" => json!({"type":"string","maxLength":200}),
        "version_id" if group == "manage_knowledge" => json!({"type":"string","maxLength":200}),
        "target" => {
            json!({"type":"string","enum":["entity","field","metric","parameter","filter","relationship","rls_intent"],"description":"Search accepts entity, field or metric. Inspect accepts all except field."})
        }
        "access_level" => json!({"type":"string","enum":["viewer","editor"]}),
        "current_access" => json!({"type":"string","enum":["none","viewer","editor"]}),
        "member_id" => json!({"type":"string","maxLength":200}),
        "source_kind" => json!({"type":"string","enum":["tableau","power_bi"]}),
        "source_name" => json!({"type":"string","maxLength":255}),
        "content_base64" => {
            json!({"type":"string","maxLength":MAX_UPLOAD_CHARS,"description":"Whole .twb, .twbx, .pbix, .pbit or zipped PBIP file in standard base64. Use upload_link for larger files."})
        }
        "display_name" => json!({"type":"string","maxLength":200}),
        "search" => json!({"type":"string","maxLength":200}),
        "profile_id" => json!({"type":"string","maxLength":128}),
        "title" => json!({"type":"string","maxLength":1000}),
        "source_key" => {
            json!({"type":"string","description":"Existing authorized upload key, never a URL or local path."})
        }
        "section" => json!({"type":"string","enum":["semantic","presentation","interaction"]}),
        "idempotency_key" => {
            json!({"type":"string","maxLength":255,"description":"Unique request ID. Reuse only for the same request."})
        }
        "base_checksum" | "content_checksum" => json!({"type":"string","pattern":"^[a-f0-9]{64}$"}),
        "base_version" => json!({"type":"integer","minimum":1,"maximum":999999999}),
        "binding_generation" => {
            json!({"type":"integer","minimum":0,"description":"Current binding generation from the connection metadata."})
        }
        "interval_seconds" => json!({"type":"integer","minimum":60,"maximum":604800}),
        "next_due_at" => json!({"type":"string","format":"date-time"}),
        "missed_run_policy" => json!({"type":"string","enum":["coalesce","skip"]}),
        "max_attempts" => json!({"type":"integer","minimum":1,"maximum":5}),
        "enabled" => json!({"type":"boolean"}),
        "offset" => json!({"type":"integer","minimum":0}),
        "limit" if group == "export_dashboard" => {
            json!({"type":"integer","minimum":1,"maximum":2048,"description":"JSON characters per page."})
        }
        "limit" => json!({"type":"integer","minimum":1,"maximum":100}),
        "document_id" => json!({"type":"string","pattern":"^[a-zA-Z0-9_-]{1,100}$"}),
        "text" => json!({"type":"string","minLength":1,"maxLength":32000}),
        "source_url" => {
            json!({"type":"string","description":"HTTPS citation without credentials, query or fragment."})
        }
        _ => json!({"type":"string"}),
    }
}

pub(crate) fn tools() -> Vec<Tool> {
    GROUPS
        .iter()
        .map(|group| {
            let actions: Vec<_> = group.actions.iter().map(|a| a.name).collect();
            let mut props = json!({"action":{"type":"string","enum":actions}});
            let mut required = vec!["action"];
            for a in group.actions {
                for &key in a.required.iter().chain(a.optional) {
                    props[key] = property(key, group.name);
                }
            }
            for &key in group.actions[0].required {
                if group.actions.iter().all(|a| a.required.contains(&key)) {
                    required.push(key);
                }
            }
            let requirements: Vec<_> = group.actions.iter().map(action_signature).collect();
            if !requirements.is_empty() {
                props["action"]["description"] = json!(format!(
                    "Only these fields (? optional): {}",
                    requirements.join("; ")
                ));
            }
            let mut tool = make_tool(
                group.name,
                group.title,
                group.description,
                props,
                &required,
                true,
            );
            if !matches!(group.access, Access::Read) {
                tool.annotations = Some(
                    ToolAnnotations::new()
                        .read_only(false)
                        .idempotent(false)
                        .destructive(matches!(group.access, Access::Replace))
                        .open_world(false),
                );
            }
            tool
        })
        .collect()
}

pub(crate) fn recognizes(name: &str) -> bool {
    GROUPS.iter().any(|g| g.name == name)
}

pub(crate) fn normalize_csv(args: &mut Args) -> Result<(), ToolFailure> {
    if let Some(source) = args.get_mut("csv_text") {
        normalize_lines(source)?;
        if source.as_str().is_some_and(|s| s.chars().count() > 60_000) {
            return Err(ToolFailure::invalid_argument(
                "MCP accepts up to 60,000 CSV characters. Use Connections in the web app for up to 64 MiB and 1,000,000 rows.",
            ));
        }
    }
    if let Some(Value::Object(tables)) = args.get_mut("tables") {
        for table in tables.values_mut() {
            normalize_lines(table)?;
        }
    }
    Ok(())
}

fn normalize_lines(value: &mut Value) -> Result<(), ToolFailure> {
    if let Value::Array(lines) = value {
        if lines.is_empty() {
            return Err(ToolFailure::invalid_argument("Include a CSV header."));
        }
        let mut csv = String::new();
        for (i, line) in lines.iter().enumerate() {
            let line = line
                .as_str()
                .filter(|s| !s.contains(['\r', '\n']))
                .ok_or_else(|| ToolFailure::invalid_argument("Each entry must be one CSV line."))?;
            if i > 0 {
                csv.push('\n');
            }
            csv.push_str(line);
        }
        *value = Value::String(csv);
    }
    Ok(())
}

pub(crate) fn resolve(name: &str, args: &Args) -> Result<&'static str, ToolFailure> {
    let invalid = ToolFailure::invalid_argument;
    let group = GROUPS
        .iter()
        .find(|g| g.name == name)
        .ok_or_else(|| invalid("Unknown task."))?;
    let action = group
        .actions
        .iter()
        .find(|a| args.get("action").and_then(Value::as_str) == Some(a.name))
        .ok_or_else(|| invalid("Choose a listed action."))?;
    for &key in action.required {
        if !args.contains_key(key) {
            return Err(ToolFailure::invalid_argument(format!("Missing {key}.")));
        }
    }
    for (key, value) in args {
        if key == "action" {
            continue;
        }
        if !action.required.contains(&key.as_str()) && !action.optional.contains(&key.as_str()) {
            return Err(ToolFailure::invalid_argument(format!(
                "Unexpected field. Use action {} (? optional).",
                action_signature(action)
            )));
        }
        let schema = property(key, name);
        let valid = match schema["type"].as_str() {
            _ if key == "csv_text" => value.as_str().is_some_and(|s| {
                !s.trim().is_empty() && s.chars().count() <= 60000 && !contains_sensitive_text(s)
            }),
            _ if key == "content_base64" => value
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= MAX_UPLOAD_CHARS),
            Some("integer") => value.as_i64().is_some_and(|n| {
                n >= schema["minimum"].as_i64().unwrap_or(0)
                    && n <= schema["maximum"].as_i64().unwrap_or(i64::MAX)
            }),
            Some("boolean") => value.is_boolean(),
            Some("array") if key == "steps" => preparation::valid_steps(value),
            Some("array") if key == "entities" => migrated::valid_tables(value),
            Some("object") if key == "tables" => value
                .as_object()
                .is_some_and(|tables| tables.values().all(Value::is_string)),
            _ => value.as_str().is_some_and(|s| {
                !s.trim().is_empty()
                    && !contains_sensitive_text(s)
                    && s.chars().count() <= schema["maxLength"].as_u64().unwrap_or(4096) as usize
            }),
        };
        if !valid
            || schema["enum"]
                .as_array()
                .is_some_and(|values| !values.contains(value))
        {
            return Err(ToolFailure::invalid_argument(format!("Invalid {key}.")));
        }
        if key.ends_with("_id") {
            let raw = value.as_str().unwrap_or_default();
            if validate_path_id(raw, key)? != raw {
                return Err(invalid("Identifiers cannot have surrounding whitespace."));
            }
        }
        if key.ends_with("_checksum") {
            let hex = value.as_str().unwrap_or_default();
            if hex.len() != 64
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            {
                return Err(invalid("Expected a lowercase SHA-256 digest."));
            }
        }
    }
    Ok(action.operation)
}

fn field<'a>(args: &'a Args, key: &str) -> Result<&'a str, ToolFailure> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolFailure::invalid_argument(format!("Missing {key}.")))
}

fn invalid_response() -> ToolFailure {
    ToolFailure::new("MCP_INTERNAL_ERROR", "Inconsistent dashboard version.")
}

async fn version(
    client: &BackendClient,
    token: &str,
    project: &str,
    id: &str,
) -> Result<Value, ToolFailure> {
    let mut envelope = client
        .request_json(
            token,
            Method::GET,
            &["api", "projects", project, "authoring", "versions", id],
            &[],
            None,
        )
        .await?;
    if envelope["project_id"] != project
        || envelope["version"]["id"] != id
        || !envelope["version"]["checksum"].is_string()
        || SECTIONS
            .iter()
            .any(|&k| !envelope["version"][k].is_object())
    {
        return Err(invalid_response());
    }
    Ok(envelope["version"].take())
}

const SECTIONS: [&str; 3] = ["semantic", "presentation", "interaction"];

fn compare(left: &Value, right: &Value) -> Value {
    let mut changes = Map::new();
    for section in SECTIONS {
        if left[section] == right[section] {
            continue;
        }
        let keys: std::collections::BTreeSet<_> = [left, right]
            .into_iter()
            .filter_map(|v| v[section].as_object())
            .flat_map(|obj| obj.keys())
            .filter(|k| left[section].get(k.as_str()) != right[section].get(k.as_str()))
            .collect();
        changes.insert(
            section.into(),
            json!({"count":keys.len(),"fields":keys.iter().take(20).collect::<Vec<_>>()}),
        );
    }
    json!({"version_id":left["id"],"other_version_id":right["id"],"changes":changes})
}

fn export(data: &Value, args: &Args) -> Result<Value, ToolFailure> {
    use sha2::{Digest, Sha256};
    let source = match args.get("section").and_then(Value::as_str) {
        Some(section) => &data[section],
        None => data,
    };
    let encoded = serde_json::to_string(source).map_err(|_| invalid_response())?;
    let start = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2048) as usize;
    let total = encoded.chars().count();
    if start >= total as u64 {
        return Err(ToolFailure::invalid_argument(
            "Offset exceeds the JSON export.",
        ));
    }
    let chunk: String = encoded.chars().skip(start as usize).take(limit).collect();
    let end = start as usize + chunk.chars().count();
    Ok(
        json!({"version_id":data["id"],"media_type":"application/json","sha256":format!("{:x}",Sha256::digest(encoded.as_bytes())),
        "offset":start,"text":chunk,"total_chars":total,"next_offset":(end<total).then_some(end)}),
    )
}

fn with_curl(mut link: Value) -> Result<Value, ToolFailure> {
    let (Some(url), Some(secret)) = (link["upload_url"].as_str(), link["token"].as_str()) else {
        return Err(ToolFailure::new(
            "MCP_INTERNAL_ERROR",
            "Invalid upload link.",
        ));
    };
    link["curl"] = json!(format!(
        "curl -sS -X POST -T \"FILE_PATH\" -H \"X-Upload-Link: {secret}\" \"{url}\""
    ));
    link["next"] = json!(
        "Run curl with the path of the file, or give browser_url to a person. Then call submit with the source_key, source_name and source_kind that curl prints. After a browser upload, read them with link_status."
    );
    Ok(link)
}

fn validate_upload(args: &Args) -> Result<(), ToolFailure> {
    let key = field(args, "source_key")?;
    let parts: Vec<_> = key.split('/').collect();
    let file = field(args, "source_name")?.to_ascii_lowercase();
    let suffix = file.rsplit_once('.').map(|(_, s)| s);
    let supported = matches!(
        (field(args, "source_kind")?, suffix),
        ("tableau", Some("twb" | "twbx")) | ("power_bi", Some("pbix" | "pbit" | "zip"))
    );
    if !supported
        || file.contains(['/', '\\'])
        || file.len() > 255
        || key.len() > 512
        || key.trim() != key
        || (parts.len() == 5
            && (parts[3].len() != 64 || !parts[3].bytes().all(|b| b.is_ascii_hexdigit())))
        || key.contains('\\')
        || !matches!(parts.len(), 4 | 5)
        || parts[1] != "uploads"
        || parts[2] != field(args, "project_id")?
        || parts
            .iter()
            .any(|p| validate_path_id(p, "upload component").is_err())
    {
        return Err(ToolFailure::invalid_argument(
            "Expected a project upload and a supported Tableau or Power BI filename.",
        ));
    }
    Ok(())
}

async fn validate_import_result(
    client: &BackendClient,
    token: &str,
    project: &str,
    job_id: &str,
) -> Result<Value, ToolFailure> {
    let job = client
        .request_json(token, Method::GET, &["api", "jobs", job_id], &[], None)
        .await?;
    if job["id"] != job_id
        || job["project_id"] != project
        || !matches!(
            job["job_type"].as_str(),
            Some("TABLEAU_IMPORT" | "POWER_BI_IMPORT")
        )
    {
        return Err(ToolFailure::new(
            "MCP_RESOURCE_UNAVAILABLE",
            "Import job unavailable for this project.",
        ));
    }
    if job["status"] != "COMPLETED" {
        return Err(ToolFailure::new(
            "MCP_STATE_CONFLICT",
            "Import has not completed successfully. Check status first.",
        ));
    }
    let id = job["version_id"].as_str().ok_or_else(invalid_response)?;
    if validate_path_id(id, "version_id")? != id {
        return Err(invalid_response());
    }
    let data = version(client, token, project, id).await?;
    let pages = data["presentation"]["pages"]
        .as_array()
        .ok_or_else(invalid_response)?;
    let entities = data["semantic"]["entities"]
        .as_array()
        .ok_or_else(invalid_response)?;
    Ok(
        json!({"job_id":job_id,"project_id":project,"version_id":id,"checksum":data["checksum"],
        "page_count":pages.len(),"entity_count":entities.len(),"canonical_version_readable":true,
        "visual_fidelity_checked":false,"numerical_fidelity_checked":false}),
    )
}

async fn inspect_profile(
    client: &BackendClient,
    token: &str,
    project: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    let id = field(args, "profile_id")?;
    let state = client
        .request_json(
            token,
            Method::GET,
            &["api", "projects", project, "tabular-sources"],
            &[],
            None,
        )
        .await?;
    let profile = state["postgres_profiles"]
        .as_array()
        .and_then(|profiles| profiles.iter().find(|p| p["id"] == id))
        .ok_or_else(|| {
            ToolFailure::new("MCP_RESOURCE_UNAVAILABLE", "Source profile unavailable.")
        })?;
    let fields = profile["schema"]
        .as_array()
        .ok_or_else(|| ToolFailure::new("MCP_INTERNAL_ERROR", "Invalid source schema."))?;
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(fields.len() as u64) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    let end = (offset + limit).min(fields.len());
    Ok(
        json!({"profile_id":id,"source_id":profile["source_id"],"name":profile["name"],
        "base_version":state["base_version"],"base_checksum":state["base_checksum"],
        "schema":&fields[offset..end],"field_count":fields.len(),"next_offset":(end < fields.len()).then_some(end)}),
    )
}

async fn change_members(
    client: &BackendClient,
    token: &str,
    op: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    let mut path = vec!["api", "workspaces", field(args, "workspace_id")?];
    if args.contains_key("project_id") {
        path.extend(["projects", field(args, "project_id")?]);
    }
    if op == "revoke_invitation" {
        path.extend(["invitations", field(args, "invitation_id")?, "revoke"]);
        return client
            .submit_empty(token, &path, None, field(args, "idempotency_key")?)
            .await;
    }
    let current = Some(field(args, "current_access")?).filter(|level| *level != "none");
    let mut body = json!({"principal_id": field(args, "member_id")?, "expected_role": current});
    if op == "remove_member" {
        if current.is_none() {
            return Err(ToolFailure::invalid_argument(
                "Someone without access cannot be removed.",
            ));
        }
        path.extend(["members", "remove"]);
    } else {
        body["role"] = json!(field(args, "access_level")?);
        path.extend(["members", "role"]);
    }
    client
        .submit(token, &path, &body, field(args, "idempotency_key")?)
        .await
}

pub(crate) async fn execute(
    client: &BackendClient,
    token: &str,
    op: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    if op == "list_model_tables" {
        return migrated::model_tables(client, token, field(args, "project_id")?, args).await;
    }
    let mut body = args.clone();
    if let Some(action) = op.strip_prefix("csv_") {
        return preparation::execute(client, token, action, body).await;
    }
    let key = body.remove("idempotency_key");
    let request_key = || {
        key.as_ref()
            .and_then(Value::as_str)
            .ok_or_else(|| ToolFailure::invalid_argument("Missing request key."))
    };
    body.remove("workspace_id");
    if op == "create_project" {
        return client
            .submit(
                token,
                &[
                    "api",
                    "workspaces",
                    field(args, "workspace_id")?,
                    "projects",
                ],
                &Value::Object(body),
                request_key()?,
            )
            .await;
    }
    if op == "cancel_job" {
        return client
            .request_json(
                token,
                Method::POST,
                &["api", "jobs", field(args, "job_id")?, "cancel"],
                &[],
                None,
            )
            .await;
    }
    if op == "review_publication" {
        return governance::review(client, token, field(args, "candidate_id")?).await;
    }
    if matches!(op, "list_members" | "list_invitations") {
        let mut path = vec!["api", "workspaces", field(args, "workspace_id")?];
        if args.contains_key("project_id") {
            path.extend(["projects", field(args, "project_id")?]);
        }
        path.push(if op == "list_members" {
            "members"
        } else {
            "invitations"
        });
        let limit = args
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(10)
            .to_string();
        let mut query = vec![("limit", limit.as_str())];
        let cursor = crate::advanced::page_cursor(args)?;
        if let Some(ref c) = cursor {
            query.push(("cursor", c));
        }
        return client
            .request_json(token, Method::GET, &path, &query, None)
            .await;
    }
    if matches!(
        op,
        "set_member_access" | "remove_member" | "revoke_invitation"
    ) {
        return change_members(client, token, op, args).await;
    }
    let project = field(args, "project_id")?;
    body.remove("project_id");
    match op {
        "request_publication" | "request_publication_rollback" => {
            let route = if op == "request_publication" {
                "publication-requests"
            } else {
                "publication-rollback-requests"
            };
            let candidate = client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", project, route],
                    &[],
                    Some(&Value::Object(body)),
                )
                .await?;
            let mut candidate = governance::candidate(&candidate)?;
            candidate["next"] = json!(
                "Not published yet. A different person with publish rights approves and activates it in the web app. No tool can approve it."
            );
            Ok(candidate)
        }
        "list_publication_requests" => {
            client
                .get_projected(
                    token,
                    &["api", "projects", project, "publication-requests"],
                    &[],
                    governance::open_requests,
                )
                .await
        }
        "list_authoring_proposals" => {
            client
                .get_projected(
                    token,
                    &["api", "projects", project, "agent", "proposals"],
                    &[],
                    governance::proposals,
                )
                .await
        }
        "get_authoring_proposal" => {
            let id = field(args, "proposal_id")?;
            client
                .get_projected(
                    token,
                    &["api", "projects", project, "agent", "proposals"],
                    &[],
                    |value| governance::proposal(value, id),
                )
                .await
        }
        "list_connections" | "get_connection" => {
            governance::connections(
                client,
                token,
                project,
                args.get("source_id").and_then(Value::as_str),
                args,
            )
            .await
        }
        "list_knowledge_schedules" | "get_knowledge_schedule" | "save_knowledge_schedule" => {
            let mut path = vec!["api", "projects", project, "refresh-schedules"];
            if op == "get_knowledge_schedule" {
                path.push(field(args, "schedule_id")?);
            }
            if op == "save_knowledge_schedule" {
                return client
                    .request_json(token, Method::POST, &path, &[], Some(&Value::Object(body)))
                    .await;
            }
            if op == "list_knowledge_schedules" {
                return client
                    .get_projected(token, &path, &[], |value| {
                        governance::page(&value["schedules"], "schedules", args, |item| {
                            Ok(item.clone())
                        })
                    })
                    .await;
            }
            client
                .request_json(token, Method::GET, &path, &[], None)
                .await
        }
        "validate_import_result" => {
            validate_import_result(client, token, project, field(args, "job_id")?).await
        }
        "list_migrated" => migrated::list(client, token, project, args).await,
        "migrated_queries" => {
            migrated::queries(client, token, project, field(args, "entity")?, args).await
        }
        "test_migrated" => migrated::test(client, token, project, &Value::Object(body)).await,
        "load_migrated" => {
            migrated::load(client, token, project, &Value::Object(body), request_key()?).await
        }
        "inspect_postgres" => inspect_profile(client, token, project, args).await,
        "compare_versions" | "export_json" => {
            let data = version(client, token, project, field(args, "version_id")?).await?;
            if op == "export_json" {
                return export(&data, args);
            }
            let other = version(client, token, project, field(args, "other_version_id")?).await?;
            Ok(compare(&data, &other))
        }
        "export_power_bi" => {
            client
                .with_timeout(MAX_LOAD)
                .request_json(
                    token,
                    Method::GET,
                    &[
                        "api",
                        "projects",
                        project,
                        "versions",
                        field(args, "version_id")?,
                        "power-bi",
                    ],
                    &[],
                    None,
                )
                .await
        }
        "upload_source" => {
            let bytes = BASE64_STANDARD
                .decode(field(args, "content_base64")?)
                .map_err(|_| ToolFailure::invalid_argument("Invalid content_base64."))?;
            client
                .upload(
                    token,
                    &["api", "projects", project, "uploads"],
                    field(args, "source_name")?,
                    bytes,
                    request_key()?,
                )
                .await
        }
        "create_upload_link" => {
            let link = client
                .submit(
                    token,
                    &["api", "projects", project, "upload-links"],
                    &Value::Object(body),
                    request_key()?,
                )
                .await?;
            with_curl(link)
        }
        "upload_link_status" => {
            client
                .request_json(
                    token,
                    Method::GET,
                    &[
                        "api",
                        "projects",
                        project,
                        "upload-links",
                        field(args, "link_id")?,
                    ],
                    &[],
                    None,
                )
                .await
        }
        "validate_import" | "submit_import" => {
            validate_upload(args)?;
            if op == "validate_import" {
                return Ok(
                    json!({"reference_shape_valid":true,"file_contents_checked":false,"authorization_checked":false}),
                );
            }
            body.remove("version_id");
            client
                .submit(
                    token,
                    &[
                        "api",
                        "projects",
                        project,
                        "versions",
                        field(args, "version_id")?,
                        "jobs",
                    ],
                    &Value::Object(body),
                    request_key()?,
                )
                .await
        }
        "import_postgres" | "refresh_postgres" => {
            body.insert(
                "mode".into(),
                json!(if op == "refresh_postgres" {
                    "refresh"
                } else {
                    "import"
                }),
            );
            client
                .submit(
                    token,
                    &["api", "projects", project, "tabular-sources", "postgres"],
                    &Value::Object(body),
                    request_key()?,
                )
                .await
        }
        "save_schedule" | "cancel_schedule" => {
            let mut path = vec!["api", "projects", project, "dataset-refresh-schedules"];
            if op == "cancel_schedule" {
                path.extend([field(args, "schedule_id")?, "cancel"]);
                body.remove("schedule_id");
            }
            client
                .request_json(token, Method::POST, &path, &[], Some(&Value::Object(body)))
                .await
        }
        "create_document" | "update_document" => {
            client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", project, "knowledge", "private-documents"],
                    &[],
                    Some(&Value::Object(body)),
                )
                .await
        }
        "revoke_knowledge_source" => {
            let generation = args
                .get("binding_generation")
                .and_then(Value::as_i64)
                .filter(|n| *n >= 0)
                .ok_or_else(|| {
                    ToolFailure::invalid_argument("Expected a nonnegative binding_generation.")
                })?;
            client
                .submit_empty(
                    token,
                    &[
                        "api",
                        "projects",
                        project,
                        "knowledge",
                        "sources",
                        field(args, "source_id")?,
                        "revoke",
                    ],
                    Some(generation),
                    request_key()?,
                )
                .await
        }
        _ => Err(ToolFailure::invalid_argument("Unknown operation.")),
    }
}
