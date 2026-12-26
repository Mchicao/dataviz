use reqwest::Method;
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::client::BackendClient;
use crate::safety::{ToolFailure, contains_sensitive_text, validate_path_id};
use crate::service::make_tool;

type Args = Map<String, Value>;

const NAME: &str = "manage_motion";
const ACTIONS: [&str; 6] = ["draft", "prepare", "status", "render", "cancel", "retry"];
const STATUSES: [&str; 9] = [
    "prepared",
    "queued",
    "building",
    "inspecting",
    "rendering",
    "completed",
    "failed",
    "cancelled",
    "interrupted",
];
const JOB_FIELDS: &[&str] = &[
    "job_id",
    "project_id",
    "snapshot_id",
    "snapshot_hash",
    "spec_hash",
    "motion_id",
    "version_ref",
    "query_hash",
    "status",
    "attempts",
    "error",
    "engine",
    "engine_version",
    "freshness",
    "expires_at",
    "duration_seconds",
    "width",
    "height",
    "fps",
    "render_verified",
    "inspection_passed",
    "audio_expected",
    "output",
    "output_sha256",
];
const SCENE_FIELDS: [&str; 4] = ["scene_id", "row", "column", "evidence_id"];
const DRAFT: &str = "the snapshot must be readable, unexpired and contain numeric cells.";
const PREPARE: &str =
    "scenes must bind numeric cells of a fresh, unexpired snapshot within the typed contract.";
const CHANGE: &str = "the job state and spec_hash must allow this action.";
const RENDER: &str = "the job must be prepared and readable.";

#[derive(Debug, PartialEq)]
enum Plan {
    Draft {
        project: String,
        snapshot: String,
    },
    Prepare {
        project: String,
        snapshot: String,
    },
    Status {
        project: String,
        job: String,
    },
    Render {
        project: String,
        job: String,
        hash: String,
    },
    Cancel {
        project: String,
        job: String,
        hash: String,
    },
    Retry {
        project: String,
        job: String,
        hash: String,
    },
}

fn invalid(message: impl Into<String>) -> ToolFailure {
    ToolFailure::invalid_argument(message)
}

fn inconsistent() -> ToolFailure {
    ToolFailure::new("MCP_INTERNAL_ERROR", "Inconsistent motion response.")
}

fn rejected(failure: ToolFailure, hint: &str) -> ToolFailure {
    if failure.code == "MCP_INVALID_ARGUMENT" {
        ToolFailure::new(
            "MCP_INVALID_ARGUMENT",
            format!("Motion request rejected: {hint}"),
        )
    } else {
        failure
    }
}

fn spec_schema() -> Value {
    let identifier = json!({"type": "string", "pattern": "^[a-z][a-z0-9_]{0,63}$"});
    let reference = json!({"type": "string", "minLength": 1, "maxLength": 256});
    let sha256 = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
    let color = json!({"type": "string", "pattern": "^#[0-9a-fA-F]{6}$"});
    let scene = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["scene_id", "title", "binding"],
        "properties": {
            "scene_id": identifier,
            "kind": {"type": "string", "enum": ["metric", "bar"]},
            "title": {"type": "string", "minLength": 1, "maxLength": 80},
            "annotation": {"type": "string", "maxLength": 160},
            "duration_seconds": {"type": "number", "minimum": 2, "maximum": 12},
            "binding": {
                "type": "object",
                "additionalProperties": false,
                "required": ["row", "column", "evidence_id"],
                "properties": {
                    "row": {"type": "integer", "minimum": 0, "maximum": 9999},
                    "column": reference,
                    "evidence_id": reference
                }
            },
            "bar_maximum": {"anyOf": [{"type": "number", "exclusiveMinimum": 0}, {"type": "null"}]}
        }
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["motion_id", "snapshot_id", "snapshot_hash", "title", "scenes"],
        "properties": {
            "schema_version": {"const": "1.0.0"},
            "motion_id": identifier,
            "snapshot_id": reference,
            "snapshot_hash": sha256,
            "title": {"type": "string", "minLength": 1, "maxLength": 80},
            "format": {"type": "string", "enum": ["landscape", "portrait", "square"]},
            "fps": {"type": "integer", "enum": [24, 30, 60]},
            "background": color,
            "foreground": color,
            "accent": color,
            "audio": {"type": "null"},
            "scenes": {"type": "array", "minItems": 1, "maxItems": 30, "items": scene}
        }
    })
}

pub(crate) fn tool() -> Tool {
    let mut properties = json!({
        "action": {"type": "string", "enum": ACTIONS, "description": "draft requires project_id and snapshot_id. prepare requires project_id, snapshot_id and spec. status requires project_id and job_id. render, cancel and retry require project_id, job_id and spec_hash."},
        "project_id": {"type": "string", "description": "Project identifier in the caller's tenant."},
        "snapshot_id": {"type": "string", "description": "Analysis snapshot whose numeric cells the video reads."},
        "job_id": {"type": "string", "description": "Motion job identifier."},
        "spec_hash": {"type": "string", "pattern": "^[0-9a-f]{64}$", "description": "spec_hash of the prepared job, as returned by prepare or status."}
    });
    properties["spec"] = spec_schema();
    properties["spec"]["description"] = json!(
        "MotionSpec from draft, edited within its typed bounds; snapshot_id and snapshot_hash stay unchanged."
    );
    let mut tool = make_tool(
        NAME,
        "Manage analysis video",
        "Draft a typed video spec from an analysis snapshot, prepare it as a job, read status, cancel or retry. Only a person can start rendering by approving the prepared job in DataVIZ; render returns that handoff. Verified files return as download links, never binaries.",
        properties,
        &["action", "project_id"],
        false,
    );
    tool.annotations = Some(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(false),
    );
    tool
}

fn carries_token(value: &Value, token: &str) -> bool {
    match value {
        Value::Object(map) => map.values().any(|item| carries_token(item, token)),
        Value::Array(items) => items.iter().any(|item| carries_token(item, token)),
        Value::String(text) => text.contains(token),
        _ => false,
    }
}

fn path_id(args: &Args, key: &str) -> Result<String, ToolFailure> {
    let raw = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("Missing {key}.")))?;
    let clean = validate_path_id(raw, key)?;
    if clean != raw || contains_sensitive_text(raw) {
        return Err(invalid(format!("Invalid {key}.")));
    }
    Ok(clean)
}

fn plan(args: &Args, token: &str) -> Result<Plan, ToolFailure> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .filter(|action| ACTIONS.contains(action))
        .ok_or_else(|| invalid("Choose a listed action."))?;
    let allowed: &[&str] = match action {
        "draft" => &["action", "project_id", "snapshot_id"],
        "prepare" => &["action", "project_id", "snapshot_id", "spec"],
        "status" => &["action", "project_id", "job_id"],
        _ => &["action", "project_id", "job_id", "spec_hash"],
    };
    if args.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Unexpected field for this action."));
    }
    if !token.is_empty() && args.values().any(|value| carries_token(value, token)) {
        return Err(invalid("Do not include credentials in arguments."));
    }
    let project = path_id(args, "project_id")?;
    if !matches!(action, "status" | "render" | "cancel" | "retry") {
        let snapshot = path_id(args, "snapshot_id")?;
        if action == "draft" {
            return Ok(Plan::Draft { project, snapshot });
        }
        let spec = args.get("spec").ok_or_else(|| invalid("Missing spec."))?;
        validate_spec(spec)?;
        if spec["snapshot_id"].as_str() != Some(snapshot.as_str()) {
            return Err(invalid("spec.snapshot_id must match snapshot_id."));
        }
        return Ok(Plan::Prepare { project, snapshot });
    }
    let job = path_id(args, "job_id")?;
    if action == "status" {
        return Ok(Plan::Status { project, job });
    }
    let hash = digest(args, "spec_hash", "spec_hash")?.to_string();
    match action {
        "render" => Ok(Plan::Render { project, job, hash }),
        "cancel" => Ok(Plan::Cancel { project, job, hash }),
        _ => Ok(Plan::Retry { project, job, hash }),
    }
}

fn closed(
    map: &Map<String, Value>,
    required: &[&str],
    optional: &[&str],
    path: &str,
) -> Result<(), ToolFailure> {
    for key in required {
        if !map.contains_key(*key) {
            return Err(invalid(format!("{path}.{key} is required.")));
        }
    }
    if map
        .keys()
        .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(invalid(format!("{path} contains an unknown field.")));
    }
    Ok(())
}

fn text<'a>(
    map: &'a Map<String, Value>,
    key: &str,
    min: usize,
    max: usize,
    label: &str,
) -> Result<&'a str, ToolFailure> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|text| {
            (min..=max).contains(&text.chars().count()) && !contains_sensitive_text(text)
        })
        .ok_or_else(|| {
            invalid(format!(
                "{label} must be safe text of {min} to {max} characters."
            ))
        })
}

fn digest<'a>(map: &'a Map<String, Value>, key: &str, label: &str) -> Result<&'a str, ToolFailure> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|value| is_sha256(value))
        .ok_or_else(|| invalid(format!("{label} must be a lowercase SHA-256 digest.")))
}

fn choice(
    map: &Map<String, Value>,
    key: &str,
    values: &[&str],
    label: &str,
) -> Result<(), ToolFailure> {
    if map
        .get(key)
        .is_some_and(|value| value.as_str().is_none_or(|item| !values.contains(&item)))
    {
        return Err(invalid(format!(
            "{label} must be one of the listed values."
        )));
    }
    Ok(())
}

fn number(value: &Value, low: f64, high: f64, label: &str) -> Result<f64, ToolFailure> {
    value
        .as_f64()
        .filter(|value| (low..=high).contains(value))
        .ok_or_else(|| invalid(format!("{label} must be a number from {low} to {high}.")))
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && value.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn validate_spec(value: &Value) -> Result<(), ToolFailure> {
    let spec = value
        .as_object()
        .ok_or_else(|| invalid("spec must be a MotionSpec object."))?;
    closed(
        spec,
        &[
            "motion_id",
            "snapshot_id",
            "snapshot_hash",
            "title",
            "scenes",
        ],
        &[
            "schema_version",
            "format",
            "fps",
            "background",
            "foreground",
            "accent",
            "audio",
        ],
        "spec",
    )?;
    if spec
        .get("schema_version")
        .is_some_and(|version| version.as_str() != Some("1.0.0"))
    {
        return Err(invalid("spec.schema_version must be 1.0.0."));
    }
    if spec
        .get("motion_id")
        .and_then(Value::as_str)
        .is_none_or(|id| !is_identifier(id))
    {
        return Err(invalid("spec.motion_id must match ^[a-z][a-z0-9_]{0,63}$."));
    }
    text(spec, "snapshot_id", 1, 256, "spec.snapshot_id")?;
    digest(spec, "snapshot_hash", "spec.snapshot_hash")?;
    text(spec, "title", 1, 80, "spec.title")?;
    choice(
        spec,
        "format",
        &["landscape", "portrait", "square"],
        "spec.format",
    )?;
    if spec
        .get("fps")
        .is_some_and(|fps| !fps.as_u64().is_some_and(|fps| matches!(fps, 24 | 30 | 60)))
    {
        return Err(invalid("spec.fps must be 24, 30 or 60."));
    }
    for key in ["background", "foreground", "accent"] {
        if let Some(color) = spec.get(key)
            && !color.as_str().is_some_and(is_color)
        {
            return Err(invalid(format!("spec.{key} must be a #RRGGBB color.")));
        }
    }
    if spec.get("audio").is_some_and(|audio| !audio.is_null()) {
        return Err(invalid("spec.audio must be null."));
    }
    let scenes = spec["scenes"]
        .as_array()
        .filter(|scenes| (1..=30).contains(&scenes.len()))
        .ok_or_else(|| invalid("spec.scenes must contain 1 to 30 scenes."))?;
    let mut ids: Vec<&str> = Vec::with_capacity(scenes.len());
    let mut duration = 0.0;
    for scene in scenes {
        let (id, seconds) = validate_scene(scene)?;
        if ids.contains(&id) {
            return Err(invalid("scene.scene_id must be unique."));
        }
        ids.push(id);
        duration += seconds;
    }
    if duration > 180.0 {
        return Err(invalid("The scene timeline cannot exceed 180 seconds."));
    }
    Ok(())
}

fn validate_scene(value: &Value) -> Result<(&str, f64), ToolFailure> {
    let scene = value
        .as_object()
        .ok_or_else(|| invalid("Each scene must be an object."))?;
    closed(
        scene,
        &["scene_id", "title", "binding"],
        &["kind", "annotation", "duration_seconds", "bar_maximum"],
        "scene",
    )?;
    let id = scene
        .get("scene_id")
        .and_then(Value::as_str)
        .filter(|id| is_identifier(id))
        .ok_or_else(|| invalid("scene.scene_id must match ^[a-z][a-z0-9_]{0,63}$."))?;
    text(scene, "title", 1, 80, "scene.title")?;
    if scene.get("annotation").is_some_and(|note| {
        note.as_str()
            .is_none_or(|note| note.chars().count() > 160 || contains_sensitive_text(note))
    }) {
        return Err(invalid(
            "scene.annotation must be safe text of at most 160 characters.",
        ));
    }
    choice(scene, "kind", &["metric", "bar"], "scene.kind")?;
    let kind = scene
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("metric");
    let seconds = match scene.get("duration_seconds") {
        None => 4.0,
        Some(value) => number(value, 2.0, 12.0, "scene.duration_seconds")?,
    };
    let maximum = scene.get("bar_maximum");
    let scale = maximum.and_then(Value::as_f64).filter(|top| *top > 0.0);
    if kind == "bar" && scale.is_none() {
        return Err(invalid("Bar scenes need a positive scene.bar_maximum."));
    }
    if kind == "metric" && maximum.is_some_and(|top| !top.is_null()) {
        return Err(invalid("Metric scenes do not use scene.bar_maximum."));
    }
    let binding = scene["binding"]
        .as_object()
        .ok_or_else(|| invalid("scene.binding must be an object."))?;
    closed(
        binding,
        &["row", "column", "evidence_id"],
        &[],
        "scene.binding",
    )?;
    if binding
        .get("row")
        .is_none_or(|row| row.as_u64().is_none_or(|row| row > 9999))
    {
        return Err(invalid(
            "scene.binding.row must be an integer from 0 to 9999.",
        ));
    }
    text(binding, "column", 1, 256, "scene.binding.column")?;
    text(binding, "evidence_id", 1, 256, "scene.binding.evidence_id")?;
    Ok((id, seconds))
}

fn job_id(value: &Value) -> Option<&str> {
    let raw = value.as_str()?;
    validate_path_id(raw, "job_id")
        .is_ok_and(|id| id == raw)
        .then_some(raw)
}

fn job_view(job: &Value, project: &str) -> Result<Map<String, Value>, ToolFailure> {
    let object = job.as_object().ok_or_else(inconsistent)?;
    if job_id(&job["job_id"]).is_none()
        || job["project_id"].as_str() != Some(project)
        || job["status"]
            .as_str()
            .is_none_or(|status| !STATUSES.contains(&status))
        || job["snapshot_id"].as_str().is_none_or(str::is_empty)
        || job["spec_hash"]
            .as_str()
            .is_none_or(|hash| !is_sha256(hash))
    {
        return Err(inconsistent());
    }
    let scalar = |item: &Value| {
        matches!(
            item,
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
        )
    };
    let mut view = Map::new();
    for key in JOB_FIELDS {
        if let Some(item) = object.get(*key) {
            if !scalar(item) {
                return Err(inconsistent());
            }
            view.insert((*key).into(), item.clone());
        }
    }
    let scenes = job["bindings"]
        .as_array()
        .ok_or_else(inconsistent)?
        .iter()
        .map(|binding| {
            let mut scene = Map::new();
            for key in SCENE_FIELDS {
                let item = &binding[key];
                if !matches!(item, Value::String(_) | Value::Number(_)) {
                    return Err(inconsistent());
                }
                scene.insert(key.into(), item.clone());
            }
            Ok(Value::Object(scene))
        })
        .collect::<Result<Vec<_>, _>>()?;
    view.insert("scenes".into(), Value::Array(scenes));
    Ok(view)
}

fn with_downloads(mut view: Map<String, Value>, project: &str) -> Result<Value, ToolFailure> {
    let job = view["job_id"].as_str().ok_or_else(inconsistent)?;
    let base = format!("/api/projects/{project}/motion/{job}");
    let mut downloads = Map::new();
    downloads.insert(
        "captions".into(),
        json!({"api_path": format!("{base}/captions"), "media_type": "text/vtt"}),
    );
    if view["status"] == "completed"
        && view["render_verified"].as_bool() == Some(true)
        && let Some(sha256) = view
            .get("output_sha256")
            .and_then(Value::as_str)
            .filter(|sha| is_sha256(sha))
    {
        downloads.insert(
            "video".into(),
            json!({"api_path": format!("{base}/video"), "media_type": "video/mp4", "sha256": sha256}),
        );
    }
    view.insert("downloads".into(), Value::Object(downloads));
    Ok(Value::Object(view))
}

fn checked(
    job: &Value,
    project: &str,
    same: Option<&str>,
    hash: Option<&str>,
) -> Result<Value, ToolFailure> {
    let view = job_view(job, project)?;
    if same.is_some_and(|id| view["job_id"].as_str() != Some(id))
        || hash.is_some_and(|hash| view["spec_hash"].as_str() != Some(hash))
    {
        return Err(inconsistent());
    }
    with_downloads(view, project)
}

fn draft_view(draft: &Value, snapshot: &str) -> Result<Value, ToolFailure> {
    let spec = draft.get("spec").ok_or_else(inconsistent)?;
    validate_spec(spec)?;
    if spec["snapshot_id"].as_str() != Some(snapshot) {
        return Err(inconsistent());
    }
    Ok(json!({"spec": spec}))
}

fn handoff(review: &Value, project: &str, job: &str, hash: &str) -> Result<Value, ToolFailure> {
    let spec = review.get("spec").ok_or_else(inconsistent)?;
    validate_spec(spec)?;
    let prepared = checked(&review["job"], project, Some(job), None)?;
    if prepared["status"] != "prepared" {
        return Err(ToolFailure::new(
            "MCP_STATE_CONFLICT",
            "The job is not waiting for approval. Read status; retry after a failed, cancelled or interrupted job.",
        ));
    }
    if prepared["spec_hash"].as_str() != Some(hash) {
        return Err(invalid(
            "spec_hash does not belong to this prepared job. Read status.",
        ));
    }
    let snapshot = prepared["snapshot_id"].as_str().ok_or_else(inconsistent)?;
    if spec["snapshot_id"].as_str() != Some(snapshot) {
        return Err(inconsistent());
    }
    Ok(json!({
        "handoff": {
            "kind": "motion_render_review",
            "target": "DataVIZ",
            "state": "awaiting_human_approval",
            "render_started": false,
            "instructions": format!("Rendering has not started and an agent cannot start it. Ask the person who authorized this call to open DataVIZ, open the Análisis result of snapshot {snapshot} in project {project}, expand 'Video del análisis', enter {job} under 'ID del trabajo preparado' and click 'Revisar trabajo'. After checking the scenes they confirm 'Confirmo generar este video con las escenas revisadas.' and click 'Generar video'. Then read status until the job is completed."),
            "requirements": [
                "The approving person must be signed in to DataVIZ with the same account that authorized this call; the job is bound to it.",
                "That account needs author access to the project.",
                "The snapshot must stay fresh and unexpired until rendering completes."
            ],
            "job": prepared,
            "spec": spec
        }
    }))
}

async fn change(
    client: &BackendClient,
    token: &str,
    project: &str,
    job: &str,
    hash: &str,
    action: &'static str,
) -> Result<Value, ToolFailure> {
    let body = json!({"spec_hash": hash});
    let response = client
        .request_json(
            token,
            Method::POST,
            &["api", "projects", project, "motion", job, action],
            &[],
            Some(&body),
        )
        .await
        .map_err(|failure| rejected(failure, CHANGE))?;
    checked(
        &response,
        project,
        (action == "cancel").then_some(job),
        Some(hash),
    )
}

pub(crate) async fn execute(
    client: &BackendClient,
    token: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    match plan(args, token)? {
        Plan::Draft { project, snapshot } => {
            let body = json!({"snapshot_id": snapshot});
            let draft = client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", &project, "motion", "draft"],
                    &[],
                    Some(&body),
                )
                .await
                .map_err(|failure| rejected(failure, DRAFT))?;
            let mut view = draft_view(&draft, &snapshot)?;
            view["project_id"] = json!(project);
            Ok(view)
        }
        Plan::Prepare { project, snapshot } => {
            let body = json!({"snapshot_id": snapshot, "spec": args["spec"]});
            let response = client
                .request_json(
                    token,
                    Method::POST,
                    &["api", "projects", &project, "motion"],
                    &[],
                    Some(&body),
                )
                .await
                .map_err(|failure| rejected(failure, PREPARE))?;
            checked(&response, &project, None, None)
        }
        Plan::Status { project, job } => {
            client
                .get_projected(
                    token,
                    &["api", "projects", &project, "motion", &job],
                    &[],
                    |value| checked(value, &project, Some(&job), None),
                )
                .await
        }
        Plan::Render { project, job, hash } => client
            .get_projected(
                token,
                &["api", "projects", &project, "motion", &job, "review"],
                &[],
                |value| handoff(value, &project, &job, &hash),
            )
            .await
            .map_err(|failure| rejected(failure, RENDER)),
        Plan::Cancel { project, job, hash } => {
            change(client, token, &project, &job, &hash, "cancel").await
        }
        Plan::Retry { project, job, hash } => {
            change(client, token, &project, &job, &hash, "retry").await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn args(value: &Value) -> Args {
        value.as_object().expect("arguments object").clone()
    }

    fn edited(edit: impl FnOnce(&mut Value)) -> Value {
        let mut value = spec();
        edit(&mut value);
        value
    }

    fn spec() -> Value {
        json!({
            "schema_version": "1.0.0",
            "motion_id": "motion_1",
            "snapshot_id": "snapshot-1",
            "snapshot_hash": "a".repeat(64),
            "title": "Análisis DataVIZ",
            "format": "landscape",
            "fps": 30,
            "background": "#111827",
            "foreground": "#f8fafc",
            "accent": "#38bdf8",
            "audio": null,
            "scenes": [scene("scene_0")]
        })
    }

    fn scene(id: &str) -> Value {
        json!({
            "scene_id": id,
            "kind": "metric",
            "title": "Total",
            "annotation": "",
            "duration_seconds": 4.0,
            "bar_maximum": null,
            "binding": {"row": 0, "column": "total", "evidence_id": "evidence-1"}
        })
    }

    fn job(status: &str) -> Value {
        json!({
            "job_id": "job-1",
            "principal_id": "hidden",
            "tenant_id": "hidden",
            "spec_hash": HASH,
            "status": status,
            "attempts": 0,
            "error": null,
            "schema_version": "1.0.0",
            "engine": "fframes",
            "engine_version": "1.2.0",
            "motion_id": "motion_1",
            "snapshot_id": "snapshot-1",
            "snapshot_hash": "a".repeat(64),
            "project_id": "project-1",
            "query_hash": "c".repeat(64),
            "version_ref": "v1",
            "policy_ref": "hidden",
            "source_refs": ["hidden"],
            "freshness": "fresh",
            "expires_at": "2026-12-17T00:00:00Z",
            "bindings": [{"scene_id": "scene_0", "row": 0, "column": "total", "evidence_id": "evidence-1"}],
            "duration_seconds": 4.0,
            "width": 1920,
            "height": 1080,
            "fps": 30,
            "render_verified": false,
            "audio_expected": false,
            "audio": null
        })
    }

    #[test]
    fn tool_is_a_closed_write_tool_with_the_typed_spec() {
        let tool = tool();
        assert_eq!(tool.name, NAME);
        assert_eq!(tool.title.as_deref(), Some("Manage analysis video"));
        let hints = tool.annotations.as_ref().expect("annotations");
        assert_eq!(hints.read_only_hint, Some(false));
        assert_eq!(hints.destructive_hint, Some(false));
        assert_eq!(hints.idempotent_hint, Some(false));
        assert_eq!(hints.open_world_hint, Some(false));
        let schema = &tool.input_schema;
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["action", "project_id"]));
        assert_eq!(schema["properties"]["action"]["enum"], json!(ACTIONS));
        let mut keys: Vec<_> = schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "action",
                "job_id",
                "project_id",
                "snapshot_id",
                "spec",
                "spec_hash"
            ]
        );
        let spec = &schema["properties"]["spec"];
        assert_eq!(spec["additionalProperties"], false);
        assert_eq!(
            spec["required"],
            json!([
                "motion_id",
                "snapshot_id",
                "snapshot_hash",
                "title",
                "scenes"
            ])
        );
        assert_eq!(spec["properties"]["scenes"]["maxItems"], 30);
        let scene = &spec["properties"]["scenes"]["items"];
        assert_eq!(scene["additionalProperties"], false);
        assert_eq!(
            scene["properties"]["binding"]["additionalProperties"],
            false
        );
        assert_eq!(spec["properties"]["audio"], json!({"type": "null"}));
        assert!(tool.description.as_deref().unwrap().len() < 300);
    }

    #[test]
    fn plan_closes_arguments_per_action() {
        let cases = [
            (
                json!({"action": "draft", "project_id": "p", "snapshot_id": "s"}),
                Plan::Draft {
                    project: "p".into(),
                    snapshot: "s".into(),
                },
            ),
            (
                json!({"action": "prepare", "project_id": "p", "snapshot_id": "snapshot-1", "spec": spec()}),
                Plan::Prepare {
                    project: "p".into(),
                    snapshot: "snapshot-1".into(),
                },
            ),
            (
                json!({"action": "status", "project_id": "p", "job_id": "j"}),
                Plan::Status {
                    project: "p".into(),
                    job: "j".into(),
                },
            ),
            (
                json!({"action": "render", "project_id": "p", "job_id": "j", "spec_hash": HASH}),
                Plan::Render {
                    project: "p".into(),
                    job: "j".into(),
                    hash: HASH.into(),
                },
            ),
            (
                json!({"action": "cancel", "project_id": "p", "job_id": "j", "spec_hash": HASH}),
                Plan::Cancel {
                    project: "p".into(),
                    job: "j".into(),
                    hash: HASH.into(),
                },
            ),
            (
                json!({"action": "retry", "project_id": "p", "job_id": "j", "spec_hash": HASH}),
                Plan::Retry {
                    project: "p".into(),
                    job: "j".into(),
                    hash: HASH.into(),
                },
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(plan(&args(&value), "").unwrap(), expected, "{value}");
        }
        for value in [
            json!({}),
            json!({"action": "approve", "project_id": "p", "job_id": "j"}),
            json!({"action": "render", "project_id": "p", "job_id": "j"}),
            json!({"action": "render", "project_id": "p", "job_id": "j", "spec_hash": HASH, "confirm": true}),
            json!({"action": "render", "project_id": "p", "job_id": "j", "spec_hash": HASH, "requires_user_confirmation": true}),
            json!({"action": "status", "project_id": "p", "job_id": "j", "spec_hash": HASH}),
            json!({"action": "draft", "project_id": "p", "snapshot_id": "s", "spec": spec()}),
            json!({"action": "draft", "project_id": "p", "snapshot_id": "s", "job_id": "j"}),
            json!({"action": "prepare", "project_id": "p", "snapshot_id": "s"}),
            json!({"action": "prepare", "project_id": "p", "snapshot_id": "s", "spec": "fn main() {}"}),
            json!({"action": "prepare", "project_id": "p", "snapshot_id": "other", "spec": spec()}),
            json!({"action": "prepare", "project_id": "p", "snapshot_id": "snapshot-1", "spec": edited(|value| value["rust_source"] = json!("fn main() {}"))}),
            json!({"action": "status", "project_id": "p"}),
            json!({"action": "status", "project_id": "p", "job_id": "../j"}),
            json!({"action": "status", "project_id": " p", "job_id": "j"}),
            json!({"action": "status", "project_id": "p", "job_id": 7}),
            json!({"action": "cancel", "project_id": "p", "job_id": "j", "spec_hash": "B".repeat(64)}),
            json!({"action": "cancel", "project_id": "p", "job_id": "j", "spec_hash": "b".repeat(63)}),
            json!({"action": 1, "project_id": "p", "snapshot_id": "s"}),
        ] {
            assert_eq!(
                plan(&args(&value), "").unwrap_err().code,
                "MCP_INVALID_ARGUMENT",
                "{value}"
            );
        }
        let leaked = json!({"action": "prepare", "project_id": "p", "snapshot_id": "snapshot-1", "spec": edited(|value| value["scenes"][0]["annotation"] = json!("approved by bearer-value"))});
        assert_eq!(
            plan(&args(&leaked), "bearer-value").unwrap_err().code,
            "MCP_INVALID_ARGUMENT"
        );
    }

    #[test]
    fn spec_keeps_the_typed_motion_contract() {
        validate_spec(&json!({
            "motion_id": "sales",
            "snapshot_id": "snapshot-1",
            "snapshot_hash": "a".repeat(64),
            "title": "Ventas",
            "scenes": [{"scene_id": "first", "title": "Total", "binding": {"row": 0, "column": "Sales", "evidence_id": "evidence-1"}}]
        }))
        .unwrap();
        validate_spec(&edited(|value| {
            value["fps"] = json!(60);
            value["format"] = json!("portrait");
            value["scenes"] = json!((0..30).map(|index| json!({"scene_id": format!("scene_{index}"), "kind": "bar", "title": "Total", "duration_seconds": 6, "bar_maximum": 100.5, "binding": {"row": 9999, "column": "Sales", "evidence_id": "evidence-1"}})).collect::<Vec<_>>());
        }))
        .unwrap();
        for (label, value) in [
            (
                "code",
                edited(|value| value["rust_source"] = json!("fn main() {}")),
            ),
            (
                "nested code",
                edited(|value| value["scenes"][0]["src"] = json!("fn main() {}")),
            ),
            (
                "version",
                edited(|value| value["schema_version"] = json!("2.0.0")),
            ),
            (
                "motion id",
                edited(|value| value["motion_id"] = json!("Motion")),
            ),
            (
                "snapshot hash",
                edited(|value| value["snapshot_hash"] = json!("A".repeat(64))),
            ),
            ("empty title", edited(|value| value["title"] = json!(""))),
            (
                "long title",
                edited(|value| value["title"] = json!("t".repeat(81))),
            ),
            ("format", edited(|value| value["format"] = json!("wide"))),
            ("fps", edited(|value| value["fps"] = json!(25))),
            ("float fps", edited(|value| value["fps"] = json!(30.0))),
            ("color", edited(|value| value["accent"] = json!("#38BDF"))),
            ("null color", edited(|value| value["accent"] = Value::Null)),
            ("audio type", edited(|value| value["audio"] = json!(1))),
            ("empty audio", edited(|value| value["audio"] = json!({}))),
            (
                "audio track",
                edited(|value| {
                    value["audio"] = json!({"asset_id": "soundtrack", "sha256": "e".repeat(64)})
                }),
            ),
            ("no scenes", edited(|value| value["scenes"] = json!([]))),
            (
                "many scenes",
                edited(|value| value["scenes"] = json!(vec![scene("a"); 31])),
            ),
            (
                "long timeline",
                edited(|value| {
                    value["scenes"] = json!(
                        (0..16)
                            .map(|index| {
                                let mut item = scene(&format!("scene_{index}"));
                                item["duration_seconds"] = json!(12);
                                item
                            })
                            .collect::<Vec<_>>()
                    )
                }),
            ),
            (
                "scene id",
                edited(|value| value["scenes"][0]["scene_id"] = json!("1scene")),
            ),
            (
                "duplicate scene",
                edited(|value| value["scenes"] = json!([scene("first"), scene("first")])),
            ),
            (
                "scene kind",
                edited(|value| value["scenes"][0]["kind"] = json!("pie")),
            ),
            (
                "bar scale missing",
                edited(|value| value["scenes"][0]["kind"] = json!("bar")),
            ),
            (
                "bar scale zero",
                edited(|value| {
                    value["scenes"][0]["kind"] = json!("bar");
                    value["scenes"][0]["bar_maximum"] = json!(0);
                }),
            ),
            (
                "metric scale",
                edited(|value| value["scenes"][0]["bar_maximum"] = json!(10)),
            ),
            (
                "annotation length",
                edited(|value| value["scenes"][0]["annotation"] = json!("a".repeat(161))),
            ),
            (
                "duration low",
                edited(|value| value["scenes"][0]["duration_seconds"] = json!(1.9)),
            ),
            (
                "duration high",
                edited(|value| value["scenes"][0]["duration_seconds"] = json!(12.5)),
            ),
            (
                "duration text",
                edited(|value| value["scenes"][0]["duration_seconds"] = json!("4")),
            ),
            (
                "row negative",
                edited(|value| value["scenes"][0]["binding"]["row"] = json!(-1)),
            ),
            (
                "row large",
                edited(|value| value["scenes"][0]["binding"]["row"] = json!(10000)),
            ),
            (
                "row float",
                edited(|value| value["scenes"][0]["binding"]["row"] = json!(1.0)),
            ),
            (
                "row missing",
                edited(|value| {
                    value["scenes"][0]["binding"] =
                        json!({"column": "total", "evidence_id": "evidence-1"});
                }),
            ),
            (
                "empty column",
                edited(|value| value["scenes"][0]["binding"]["column"] = json!("")),
            ),
            (
                "secret annotation",
                edited(|value| value["scenes"][0]["annotation"] = json!("password=hunter2")),
            ),
            (
                "userinfo title",
                edited(|value| value["title"] = json!("https://user:pass@example.test")),
            ),
        ] {
            assert_eq!(
                validate_spec(&value).unwrap_err().code,
                "MCP_INVALID_ARGUMENT",
                "{label}"
            );
        }
    }

    #[test]
    fn job_results_keep_closed_fields_and_verified_downloads() {
        let prepared = checked(&job("prepared"), "project-1", Some("job-1"), Some(HASH)).unwrap();
        assert_eq!(prepared["status"], "prepared");
        assert_eq!(prepared["scenes"][0]["column"], "total");
        assert_eq!(prepared["attempts"], 0);
        assert!(!prepared.to_string().contains("hidden"));
        assert_eq!(
            prepared["downloads"]["captions"],
            json!({"api_path": "/api/projects/project-1/motion/job-1/captions", "media_type": "text/vtt"})
        );
        assert!(prepared["downloads"].get("video").is_none());

        let mut done = job("completed");
        done["render_verified"] = json!(true);
        done["output_sha256"] = json!("d".repeat(64));
        done["output_url"] = json!("https://untrusted.invalid/video");
        done["probe"] = json!({"streams": [{"codec_type": "video"}]});
        done["audio_analysis"] = json!({"report": {"hidden": true}});
        let result = checked(&done, "project-1", Some("job-1"), None).unwrap();
        assert_eq!(result["render_verified"], true);
        assert_eq!(result["output_sha256"], "d".repeat(64));
        assert_eq!(
            result["downloads"]["video"],
            json!({"api_path": "/api/projects/project-1/motion/job-1/video", "media_type": "video/mp4", "sha256": "d".repeat(64)})
        );
        assert!(!result.to_string().contains("untrusted"));
        assert!(!result.to_string().contains("hidden"));

        done["render_verified"] = json!(false);
        assert!(
            checked(&done, "project-1", Some("job-1"), None).unwrap()["downloads"]
                .get("video")
                .is_none()
        );
        done["render_verified"] = json!(true);
        done["output_sha256"] = json!("short");
        assert!(
            checked(&done, "project-1", Some("job-1"), None).unwrap()["downloads"]
                .get("video")
                .is_none()
        );

        for status in ["paused", "", "PREPARED"] {
            assert_eq!(
                checked(&job(status), "project-1", Some("job-1"), None)
                    .unwrap_err()
                    .code,
                "MCP_INTERNAL_ERROR",
                "{status}"
            );
        }
        let mut raw = job("prepared");
        raw["attempts"] = json!({"nested": true});
        assert_eq!(
            checked(&raw, "project-1", Some("job-1"), None)
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
        let mut raw = job("prepared");
        raw["bindings"][0]["row"] = json!(null);
        assert_eq!(
            checked(&raw, "project-1", Some("job-1"), None)
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
        let mut raw = job("prepared");
        raw["job_id"] = json!("../job-1");
        assert_eq!(
            checked(&raw, "project-1", None, None).unwrap_err().code,
            "MCP_INTERNAL_ERROR"
        );
        assert_eq!(
            checked(&job("prepared"), "project-2", Some("job-1"), None)
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
        assert_eq!(
            checked(&job("prepared"), "project-1", Some("job-2"), None)
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
        assert_eq!(
            checked(&job("prepared"), "project-1", None, Some(&"e".repeat(64)))
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
    }

    #[test]
    fn render_handoff_points_to_dataviz_and_never_starts_a_render() {
        let review = json!({"job": job("prepared"), "spec": spec()});
        let result = handoff(&review, "project-1", "job-1", HASH).unwrap();
        assert_eq!(result["handoff"]["kind"], "motion_render_review");
        assert_eq!(result["handoff"]["target"], "DataVIZ");
        assert_eq!(result["handoff"]["state"], "awaiting_human_approval");
        assert_eq!(result["handoff"]["render_started"], false);
        assert_eq!(result["handoff"]["job"]["status"], "prepared");
        assert_eq!(result["handoff"]["job"]["spec_hash"], HASH);
        assert_eq!(
            result["handoff"]["job"]["downloads"]["captions"]["media_type"],
            "text/vtt"
        );
        assert_eq!(result["handoff"]["spec"]["title"], "Análisis DataVIZ");
        let text = result["handoff"]["instructions"].as_str().unwrap();
        for needle in [
            "cannot start it",
            "job-1",
            "snapshot-1",
            "project-1",
            "ID del trabajo preparado",
            "Revisar trabajo",
            "Generar video",
        ] {
            assert!(text.contains(needle), "{needle}");
        }
        assert_eq!(
            result["handoff"]["requirements"].as_array().unwrap().len(),
            3
        );

        for status in [
            "queued",
            "building",
            "inspecting",
            "rendering",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ] {
            let review = json!({"job": job(status), "spec": spec()});
            assert_eq!(
                handoff(&review, "project-1", "job-1", HASH)
                    .unwrap_err()
                    .code,
                "MCP_STATE_CONFLICT",
                "{status}"
            );
        }
        let review = json!({"job": job("prepared"), "spec": spec()});
        assert_eq!(
            handoff(&review, "project-1", "job-1", &"e".repeat(64))
                .unwrap_err()
                .code,
            "MCP_INVALID_ARGUMENT"
        );
        let review = json!({"job": job("prepared"), "spec": edited(|value| value["rust_source"] = json!("fn main() {}"))});
        assert_eq!(
            handoff(&review, "project-1", "job-1", HASH)
                .unwrap_err()
                .code,
            "MCP_INVALID_ARGUMENT"
        );
        let review = json!({"job": job("prepared"), "spec": edited(|value| value["snapshot_id"] = json!("other"))});
        assert_eq!(
            handoff(&review, "project-1", "job-1", HASH)
                .unwrap_err()
                .code,
            "MCP_INTERNAL_ERROR"
        );
    }

    #[test]
    fn draft_view_returns_only_the_typed_spec() {
        let draft = json!({"spec": spec(), "tenant_id": "hidden", "output_url": "hidden"});
        let view = draft_view(&draft, "snapshot-1").unwrap();
        assert_eq!(view, json!({"spec": spec()}));
        assert_eq!(
            draft_view(&draft, "other").unwrap_err().code,
            "MCP_INTERNAL_ERROR"
        );
        let draft = json!({"spec": edited(|value| value["rust_source"] = json!("fn main() {}"))});
        assert_eq!(
            draft_view(&draft, "snapshot-1").unwrap_err().code,
            "MCP_INVALID_ARGUMENT"
        );
        assert_eq!(
            draft_view(&json!({}), "snapshot-1").unwrap_err().code,
            "MCP_INTERNAL_ERROR"
        );
    }

    #[tokio::test]
    async fn execute_rejects_invalid_arguments_before_any_backend_request() {
        let client = BackendClient::new(
            "http://127.0.0.1:1".parse().unwrap(),
            Duration::from_secs(1),
            16_384,
        )
        .unwrap();
        for value in [
            json!({"action": "render", "project_id": "p", "job_id": "j"}),
            json!({"action": "render", "project_id": "p", "job_id": "j", "spec_hash": HASH, "confirm": true}),
            json!({"action": "cancel", "project_id": "p", "job_id": "caller-token", "spec_hash": HASH}),
            json!({"action": "approve", "project_id": "p", "job_id": "j", "spec_hash": HASH}),
        ] {
            assert_eq!(
                execute(&client, "caller-token", &args(&value))
                    .await
                    .unwrap_err()
                    .code,
                "MCP_INVALID_ARGUMENT",
                "{value}"
            );
        }
    }
}
