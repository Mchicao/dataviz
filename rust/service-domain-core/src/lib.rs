mod agent;
mod authoring;
mod crypto;
mod json;
mod sql_split;
mod workspaces;

pub(crate) use dataviz_pycompat::strip as py_trim;
use serde_json::{Map, Value, json};
use std::fmt::Write as _;

pub const PROTOCOL: &str = "dataviz.service_domain_core.v1";
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 1024;
pub const MAX_JSON_NODES: usize = 8_000_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

pub(crate) enum Failure {
    Domain(&'static str, String),
    Reject(&'static str),
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Failure::Reject(reason)
    }
}

pub(crate) type Outcome = Result<Value, Failure>;

pub(crate) fn value_error(message: impl Into<String>) -> Failure {
    Failure::Domain("ValueError", message.into())
}

pub(crate) fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        let code = ch as u32;
        if ch == '\\' {
            out.push_str("\\\\");
        } else if ch == quote {
            out.push('\\');
            out.push(quote);
        } else if ch == '\t' {
            out.push_str("\\t");
        } else if ch == '\n' {
            out.push_str("\\n");
        } else if ch == '\r' {
            out.push_str("\\r");
        } else if code < 0x20 || code == 0x7f || (0x80..=0x9f).contains(&code) || code == 0xad {
            let _ = write!(out, "\\x{code:02x}");
        } else if code < 0x7f {
            out.push(ch);
        } else if ch.is_control() || (ch.is_whitespace() && ch != ' ') {
            if code <= 0xff {
                let _ = write!(out, "\\x{code:02x}");
            } else if code <= 0xffff {
                let _ = write!(out, "\\u{code:04x}");
            } else {
                let _ = write!(out, "\\U{code:08x}");
            }
        } else {
            out.push(ch);
        }
    }
    out.push(quote);
    out
}

pub(crate) fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), Failure> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err(Failure::Reject("bad_request_keys"));
    }
    Ok(())
}

pub(crate) fn field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Failure> {
    obj.get(key).ok_or(Failure::Reject("missing_field"))
}

pub(crate) fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, Failure> {
    field(obj, key)?
        .as_str()
        .ok_or(Failure::Reject("bad_string_field"))
}

pub(crate) fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, Failure> {
    field(obj, key)?
        .as_bool()
        .ok_or(Failure::Reject("bad_bool_field"))
}

pub(crate) fn exact_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) if !json::is_float_token(number.as_str()) => {
            number.as_str().parse::<i64>().ok()
        }
        _ => None,
    }
}

fn dispatch(input: &[u8]) -> Outcome {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Failure::Reject("input_budget"));
    }
    let limits = json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
    };
    let parsed = json::parse(input, &limits)?;
    let outcome = route(&parsed);
    json::drop_iterative(parsed);
    outcome
}

fn route(parsed: &Value) -> Outcome {
    let Some(obj) = parsed.as_object() else {
        return Err(Failure::Reject("bad_request_type"));
    };
    if req_str(obj, "protocol")? != PROTOCOL {
        return Err(Failure::Reject("bad_protocol"));
    }
    match req_str(obj, "op")? {
        "workspace_check_owner_transition" => workspaces::op_workspace_check_owner_transition(obj),
        "workspace_identifier" => workspaces::op_workspace_identifier(obj),
        "workspace_encode_cursor" => workspaces::op_workspace_encode_cursor(obj),
        "workspace_decode_cursor" => workspaces::op_workspace_decode_cursor(obj),
        "workspace_page_size" => workspaces::op_workspace_page_size(obj),
        "workspace_validate_membership_change" => {
            workspaces::op_workspace_validate_membership_change(obj)
        }
        "workspace_validate_invitation_create" => {
            workspaces::op_workspace_validate_invitation_create(obj)
        }
        "workspace_validate_invitation_id" => workspaces::op_workspace_validate_invitation_id(obj),
        "workspace_validate_invitation_token" => {
            workspaces::op_workspace_validate_invitation_token(obj)
        }
        "workspace_validate_project_create" => {
            workspaces::op_workspace_validate_project_create(obj)
        }
        "authoring_identifier" => authoring::op_authoring_identifier(obj),
        "authoring_validate_history_limit" => authoring::op_authoring_validate_history_limit(obj),
        "authoring_encode_cursor" => authoring::op_authoring_encode_cursor(obj),
        "authoring_decode_cursor" => authoring::op_authoring_decode_cursor(obj),
        "storage_access_sign" => crypto::op_storage_access_sign(obj),
        "storage_access_verify" => crypto::op_storage_access_verify(obj),
        "knowledge_split_statements" => sql_split::op_knowledge_split_statements(obj),
        "proposal_candidate_checksum" => agent::op_proposal_candidate_checksum(obj),
        "proposal_identity_payload" => agent::op_proposal_identity_payload(obj),
        "proposal_canonical_sha256" => agent::op_proposal_canonical_sha256(obj),
        "agent_validate_approval" => agent::op_agent_validate_approval(obj),
        "agent_check_approval_transition" => agent::op_agent_check_approval_transition(obj),
        "dashboard_canonical_expression" => agent::op_dashboard_canonical_expression(obj),
        "dashboard_query_fingerprint" => agent::op_dashboard_query_fingerprint(obj),
        "toolkit_validate_element_name" => agent::op_toolkit_validate_element_name(obj),
        "toolkit_validate_target" => agent::op_toolkit_validate_target(obj),
        _ => Err(Failure::Reject("unsupported_op")),
    }
}

fn rejected(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(Failure::Domain(class, message)) => json!({
            "protocol": PROTOCOL,
            "status": "error",
            "class": class,
            "message": message,
        }),
        Err(Failure::Reject(reason)) => rejected(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_OUTPUT_BYTES => bytes,
        _ => serde_json::to_vec(&rejected("output_budget")).unwrap_or_default(),
    }
}
