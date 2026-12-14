use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

use crate::json as json_codec;
use crate::{
    Failure, Outcome, field, py_str_repr, py_trim, req_bool, req_str, require_keys, value_error,
};

const MAX_ELEMENT_NAME_LENGTH: usize = 512;
const VALID_TARGET_KINDS: [&str; 6] = [
    "entity",
    "filter",
    "metric",
    "parameter",
    "relationship",
    "rls_intent",
];
const VALID_PROPOSAL_STATUSES: [&str; 3] = ["pending", "approved", "rejected"];

fn safe_name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A[A-Za-z0-9_][A-Za-z0-9_ .&%()/\-]*\z").expect("valid safe name regex")
    })
}

fn compute_candidate_checksum(
    semantic: &Value,
    presentation: &Value,
    interaction: &Value,
) -> Result<Option<String>, Failure> {
    if semantic.is_null() || presentation.is_null() || interaction.is_null() {
        return Ok(None);
    }
    let mut payload = Map::new();
    payload.insert("semantic".to_owned(), semantic.clone());
    payload.insert("presentation".to_owned(), presentation.clone());
    payload.insert("interaction".to_owned(), interaction.clone());
    let digest = json_codec::canonical_sha256(&Value::Object(payload))?;
    Ok(Some(digest))
}

pub fn op_proposal_candidate_checksum(obj: &Map<String, Value>) -> Outcome {
    if obj.get("payload_error") == Some(&Value::Bool(true)) {
        return Err(value_error(
            "Out of range float values are not JSON compliant",
        ));
    }
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "candidate_semantic",
            "candidate_presentation",
            "candidate_interaction",
        ],
    )?;
    let digest = compute_candidate_checksum(
        field(obj, "candidate_semantic")?,
        field(obj, "candidate_presentation")?,
        field(obj, "candidate_interaction")?,
    )?;
    Ok(json!(digest))
}

pub fn op_proposal_identity_payload(obj: &Map<String, Value>) -> Outcome {
    if obj.get("payload_error") == Some(&Value::Bool(true)) {
        return Err(value_error(
            "Out of range float values are not JSON compliant",
        ));
    }
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "proposal_id",
            "proposal_type",
            "tenant_id",
            "project_id",
            "doc_id",
            "base_version",
            "base_checksum",
            "head_checksum",
            "author",
            "origin",
            "message",
            "semantic_ops",
            "presentation_ops",
            "interaction_ops",
            "candidate_semantic",
            "candidate_presentation",
            "candidate_interaction",
        ],
    )?;
    let candidate_checksum = compute_candidate_checksum(
        field(obj, "candidate_semantic")?,
        field(obj, "candidate_presentation")?,
        field(obj, "candidate_interaction")?,
    )?;
    let origin = req_str(obj, "origin")?;
    let mut payload = Map::new();
    payload.insert("proposal_id".to_owned(), field(obj, "proposal_id")?.clone());
    payload.insert(
        "proposal_type".to_owned(),
        field(obj, "proposal_type")?.clone(),
    );
    payload.insert("tenant_id".to_owned(), field(obj, "tenant_id")?.clone());
    payload.insert("project_id".to_owned(), field(obj, "project_id")?.clone());
    payload.insert("doc_id".to_owned(), field(obj, "doc_id")?.clone());
    payload.insert(
        "base_version".to_owned(),
        field(obj, "base_version")?.clone(),
    );
    payload.insert(
        "base_checksum".to_owned(),
        field(obj, "base_checksum")?.clone(),
    );
    payload.insert(
        "head_checksum".to_owned(),
        field(obj, "head_checksum")?.clone(),
    );
    payload.insert("candidate_checksum".to_owned(), json!(candidate_checksum));
    payload.insert("author".to_owned(), field(obj, "author")?.clone());
    if origin == "native_agent" {
        payload.insert("origin".to_owned(), json!("native_agent"));
    }
    payload.insert("message".to_owned(), field(obj, "message")?.clone());
    payload.insert(
        "semantic_ops".to_owned(),
        field(obj, "semantic_ops")?.clone(),
    );
    payload.insert(
        "presentation_ops".to_owned(),
        field(obj, "presentation_ops")?.clone(),
    );
    payload.insert(
        "interaction_ops".to_owned(),
        field(obj, "interaction_ops")?.clone(),
    );
    Ok(Value::Object(payload))
}

pub fn op_proposal_canonical_sha256(obj: &Map<String, Value>) -> Outcome {
    if obj.get("payload_error") == Some(&Value::Bool(true)) {
        return Err(value_error(
            "Out of range float values are not JSON compliant",
        ));
    }
    require_keys(obj, &["protocol", "op", "payload"])?;
    Ok(json!(json_codec::canonical_sha256(field(obj, "payload")?)?))
}

pub fn op_agent_validate_approval(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "tenant_id",
            "proposal_id",
            "approver_id",
            "confirm_destructive_is_bool",
            "confirm_high_cost_is_bool",
        ],
    )?;
    let tenant_id = match field(obj, "tenant_id")?.as_str() {
        Some(text) if !py_trim(text).is_empty() => py_trim(text).to_owned(),
        _ => {
            return Err(Failure::Domain(
                "ApprovalError",
                "tenant_id is required".to_owned(),
            ));
        }
    };
    let proposal_id = match field(obj, "proposal_id")?.as_str() {
        Some(text) if !py_trim(text).is_empty() => py_trim(text).to_owned(),
        _ => {
            return Err(Failure::Domain(
                "ApprovalError",
                "proposal_id is required".to_owned(),
            ));
        }
    };
    let approver_id = match field(obj, "approver_id")?.as_str() {
        Some(text) if !py_trim(text).is_empty() => py_trim(text).to_owned(),
        _ => {
            return Err(Failure::Domain(
                "ApprovalError",
                "approver_id is required".to_owned(),
            ));
        }
    };
    if !req_bool(obj, "confirm_destructive_is_bool")? {
        return Err(Failure::Domain(
            "TypeError",
            "confirm_destructive must be a bool".to_owned(),
        ));
    }
    if !req_bool(obj, "confirm_high_cost_is_bool")? {
        return Err(Failure::Domain(
            "TypeError",
            "confirm_high_cost must be a bool".to_owned(),
        ));
    }
    Ok(json!({
        "tenant_id": tenant_id,
        "proposal_id": proposal_id,
        "approver_id": approver_id,
    }))
}

pub fn op_agent_check_approval_transition(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "current_status", "target_status"])?;
    let current = req_str(obj, "current_status")?;
    let target = req_str(obj, "target_status")?;
    if !VALID_PROPOSAL_STATUSES.contains(&current) {
        return Err(Failure::Domain(
            "ApprovalError",
            format!("invalid proposal status: {}", py_str_repr(current)),
        ));
    }
    if target != "approved" && target != "rejected" {
        return Err(Failure::Domain(
            "ApprovalError",
            format!("invalid target proposal status: {}", py_str_repr(target)),
        ));
    }
    if current != "pending" {
        return Err(Failure::Domain(
            "ApprovalError",
            format!("cannot transition proposal from {current} to {target}"),
        ));
    }
    Ok(Value::Null)
}

enum ExprTask<'a> {
    Enter(&'a Value),
    Exit(&'a Map<String, Value>, usize),
}

fn canonicalize_expression(root: &Value) -> Result<Value, Failure> {
    let mut tasks = vec![ExprTask::Enter(root)];
    let mut results: Vec<Value> = Vec::new();
    while let Some(task) = tasks.pop() {
        match task {
            ExprTask::Enter(node) => {
                let Some(map) = node.as_object() else {
                    return Err(Failure::Reject("bad_expression"));
                };
                for key in ["kind", "name", "entity", "op", "value"] {
                    if !map.contains_key(key) {
                        return Err(Failure::Reject("bad_expression"));
                    }
                }
                let Some(children) = map.get("children").and_then(Value::as_array) else {
                    return Err(Failure::Reject("bad_expression"));
                };
                tasks.push(ExprTask::Exit(map, children.len()));
                for child in children.iter().rev() {
                    tasks.push(ExprTask::Enter(child));
                }
            }
            ExprTask::Exit(map, child_count) => {
                let split_at = results
                    .len()
                    .checked_sub(child_count)
                    .ok_or(Failure::Reject("bad_expression"))?;
                let children = results.split_off(split_at);
                let kind = map["kind"].clone();
                let value = if kind.as_str() == Some("literal") {
                    map["value"].clone()
                } else {
                    Value::Null
                };
                let mut out = Map::new();
                out.insert("kind".to_owned(), kind);
                out.insert("name".to_owned(), map["name"].clone());
                out.insert("entity".to_owned(), map["entity"].clone());
                out.insert("op".to_owned(), map["op"].clone());
                out.insert("value".to_owned(), value);
                out.insert("children".to_owned(), Value::Array(children));
                results.push(Value::Object(out));
            }
        }
    }
    results.pop().ok_or(Failure::Reject("bad_expression"))
}

pub fn op_dashboard_canonical_expression(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "expression"])?;
    canonicalize_expression(field(obj, "expression")?)
}

pub fn op_dashboard_query_fingerprint(obj: &Map<String, Value>) -> Outcome {
    if obj.get("payload_error") == Some(&Value::Bool(true)) {
        return Err(value_error(
            "Out of range float values are not JSON compliant",
        ));
    }
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "from_datasource",
            "select",
            "group_by",
            "filters",
            "limit",
        ],
    )?;
    let Value::Array(select_raw) = field(obj, "select")? else {
        return Err(Failure::Reject("bad_select"));
    };
    let Value::Array(group_by_raw) = field(obj, "group_by")? else {
        return Err(Failure::Reject("bad_group_by"));
    };
    let Value::Array(filters_raw) = field(obj, "filters")? else {
        return Err(Failure::Reject("bad_filters"));
    };

    let mut select = Vec::with_capacity(select_raw.len());
    for item in select_raw {
        select.push(canonicalize_expression(item)?);
    }
    let mut group_by = Vec::with_capacity(group_by_raw.len());
    for item in group_by_raw {
        group_by.push(canonicalize_expression(item)?);
    }
    let mut filters = Vec::with_capacity(filters_raw.len());
    for item in filters_raw {
        let Some(fmap) = item.as_object() else {
            return Err(Failure::Reject("bad_filter"));
        };
        let op = fmap.get("op").ok_or(Failure::Reject("bad_filter"))?.clone();
        let expression = canonicalize_expression(
            fmap.get("expression")
                .ok_or(Failure::Reject("bad_filter"))?,
        )?;
        let values = fmap
            .get("values")
            .ok_or(Failure::Reject("bad_filter"))?
            .clone();
        let mut out = Map::new();
        out.insert("op".to_owned(), op);
        out.insert("expression".to_owned(), expression);
        out.insert("values".to_owned(), values);
        filters.push(Value::Object(out));
    }

    let mut payload = Map::new();
    payload.insert(
        "from_datasource".to_owned(),
        field(obj, "from_datasource")?.clone(),
    );
    payload.insert("select".to_owned(), Value::Array(select));
    payload.insert("group_by".to_owned(), Value::Array(group_by));
    payload.insert("filters".to_owned(), Value::Array(filters));
    payload.insert("limit".to_owned(), field(obj, "limit")?.clone());
    Ok(json!(json_codec::canonical_sha256(&Value::Object(
        payload
    ))?))
}

pub fn op_toolkit_validate_element_name(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "name"])?;
    let Some(name) = field(obj, "name")?.as_str() else {
        return Err(Failure::Domain(
            "ToolBadNameError",
            "name must be a string".to_owned(),
        ));
    };
    if name.is_empty() {
        return Err(Failure::Domain(
            "ToolBadNameError",
            "name must not be empty".to_owned(),
        ));
    }
    if name.chars().count() > MAX_ELEMENT_NAME_LENGTH {
        return Err(Failure::Domain(
            "ToolBadNameError",
            "name exceeds maximum length".to_owned(),
        ));
    }
    if !safe_name_regex().is_match(name) {
        return Err(Failure::Domain(
            "ToolBadNameError",
            format!("name contains disallowed characters: {}", py_str_repr(name)),
        ));
    }
    if name.starts_with("__") {
        return Err(Failure::Domain(
            "ToolBadNameError",
            format!("dunder names are not allowed: {}", py_str_repr(name)),
        ));
    }
    Ok(Value::Null)
}

pub fn op_toolkit_validate_target(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "target", "target_repr"])?;
    let target = field(obj, "target")?;
    if let Some(text) = target.as_str()
        && VALID_TARGET_KINDS.contains(&text)
    {
        return Ok(Value::Null);
    }
    let shown = match target {
        Value::String(text) => py_str_repr(text),
        _ => req_str(obj, "target_repr")?.to_owned(),
    };
    Err(Failure::Domain(
        "ToolBadTargetError",
        format!(
            "target not allowed: {shown}; allowlist=['entity', 'filter', 'metric', 'parameter', 'relationship', 'rls_intent']"
        ),
    ))
}
