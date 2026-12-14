use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

use crate::json as json_codec;
use crate::{
    Failure, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, Outcome, exact_i64, field, py_str_repr,
    py_trim, req_bool, req_str, require_keys, value_error,
};

const MAX_CURSOR_LENGTH: usize = 600;
const MAX_PAGE_SIZE: i64 = 100;
const MAX_INVITATION_TTL_HOURS: i64 = 168;
const MAX_LABEL_LENGTH: usize = 120;
const MAX_PROJECT_NAME_LENGTH: usize = 100;
const MAX_PROJECT_DESCRIPTION_LENGTH: usize = 500;
const VALID_ROLES: [&str; 3] = ["viewer", "editor", "owner"];
const INVITABLE_ROLES: [&str; 2] = ["viewer", "editor"];

fn invitation_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\Ainv_[0-9a-f]{32}\z").expect("valid invitation id regex"))
}

fn invitation_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[A-Za-z0-9_-]{32,128}\z").expect("valid token regex"))
}

fn validate_identifier_value(value: &Value, max_length: i64) -> Result<&str, Failure> {
    let Some(text) = value.as_str() else {
        return Err(value_error("Invalid identifier"));
    };
    if text.is_empty()
        || py_trim(text) != text
        || (text.chars().count() as i64) > max_length
        || text
            .chars()
            .any(|ch| (ch as u32) < 32 || (ch as u32) == 127)
    {
        return Err(value_error("Invalid identifier"));
    }
    Ok(text)
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' | b'+' => Some(62),
        b'_' | b'/' => Some(63),
        _ => None,
    }
}

fn py_urlsafe_b64decode(cursor: &str) -> Result<Vec<u8>, Failure> {
    if !cursor.is_ascii() {
        return Err(value_error(
            "string argument should contain only ASCII characters",
        ));
    }
    let pad = (4 - (cursor.len() % 4)) % 4;
    let mut padded = Vec::with_capacity(cursor.len() + pad);
    padded.extend_from_slice(cursor.as_bytes());
    padded.resize(cursor.len() + pad, b'=');

    let mut out = Vec::with_capacity((padded.len() / 4) * 3);
    let mut quad = [0u8; 4];
    let mut quad_len = 0usize;
    let mut pad_count = 0usize;

    for byte in padded {
        if byte == b'=' {
            pad_count += 1;
            if quad_len + pad_count == 4 {
                if quad_len == 2 {
                    out.push((quad[0] << 2) | (quad[1] >> 4));
                } else if quad_len == 3 {
                    out.push((quad[0] << 2) | (quad[1] >> 4));
                    out.push((quad[1] << 4) | (quad[2] >> 2));
                } else if quad_len == 1 {
                    return Err(value_error("Invalid cursor"));
                }
                return Ok(out);
            }
            if quad_len == 0 {
                return Ok(out);
            }
            continue;
        }
        if let Some(val) = b64_val(byte) {
            if pad_count > 0 {
                return Err(value_error("Invalid cursor"));
            }
            quad[quad_len] = val;
            quad_len += 1;
            if quad_len == 4 {
                out.push((quad[0] << 2) | (quad[1] >> 4));
                out.push((quad[1] << 4) | (quad[2] >> 2));
                out.push((quad[2] << 6) | quad[3]);
                quad_len = 0;
            }
        }
    }

    if quad_len != 0 {
        return Err(value_error("Invalid cursor"));
    }
    Ok(out)
}

fn is_owner_count_le_one(value: &Value) -> Result<bool, Failure> {
    match value {
        Value::Bool(_) => Ok(true),
        Value::Number(number) if !json_codec::is_float_token(number.as_str()) => {
            let token = number.as_str();
            Ok(token.starts_with('-') || token == "0" || token == "1")
        }
        _ => Err(Failure::Reject("bad_owner_count")),
    }
}

pub fn op_workspace_check_owner_transition(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "owner_count", "current", "new"])?;
    let owner_count_le_one = is_owner_count_le_one(field(obj, "owner_count")?)?;
    let current = field(obj, "current")?;
    let new = field(obj, "new")?;
    if current.as_str() == Some("owner") && new.as_str() != Some("owner") && owner_count_le_one {
        return Err(Failure::Domain("LastOwnerError", String::new()));
    }
    Ok(Value::Null)
}

pub fn op_workspace_identifier(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value", "max_length"])?;
    let max_length =
        exact_i64(field(obj, "max_length")?).ok_or(Failure::Reject("bad_max_length"))?;
    let text = validate_identifier_value(field(obj, "value")?, max_length)?;
    Ok(json!(text))
}

pub fn op_workspace_encode_cursor(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value"])?;
    let raw = json_codec::dump_bytes(field(obj, "value")?, false, false)?;
    Ok(json!(URL_SAFE_NO_PAD.encode(raw)))
}

pub fn op_workspace_decode_cursor(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "cursor"])?;
    let cursor = field(obj, "cursor")?;
    if cursor.is_null() {
        return Ok(Value::Null);
    }
    let Some(text) = cursor.as_str() else {
        return Err(value_error("Invalid cursor"));
    };
    if text.is_empty() || text.chars().count() > MAX_CURSOR_LENGTH {
        return Err(value_error("Invalid cursor"));
    }
    let raw = py_urlsafe_b64decode(text)?;
    let limits = json_codec::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
    };
    json_codec::parse_allow_duplicate_keys(&raw, &limits).map_err(|_| value_error("Invalid cursor"))
}

pub fn op_workspace_page_size(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "limit"])?;
    let Some(limit) = exact_i64(field(obj, "limit")?) else {
        return Err(value_error("Invalid limit"));
    };
    if !(1..=MAX_PAGE_SIZE).contains(&limit) {
        return Err(value_error("Invalid limit"));
    }
    Ok(json!(limit))
}

fn validate_role(value: &Value, repr_fallback: &str) -> Result<(), Failure> {
    if let Some(text) = value.as_str()
        && VALID_ROLES.contains(&text)
    {
        return Ok(());
    }
    let shown = match value {
        Value::String(text) => py_str_repr(text),
        _ => repr_fallback.to_owned(),
    };
    Err(value_error(format!("{shown} is not a valid Role")))
}

pub fn op_workspace_validate_membership_change(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "member_id",
            "require_role",
            "role",
            "role_repr",
            "expected_role",
            "expected_role_repr",
        ],
    )?;
    validate_identifier_value(field(obj, "member_id")?, 200)?;
    if req_bool(obj, "require_role")? {
        validate_role(field(obj, "role")?, req_str(obj, "role_repr")?)?;
    }
    let expected = field(obj, "expected_role")?;
    if !expected.is_null() {
        validate_role(expected, req_str(obj, "expected_role_repr")?)?;
    }
    Ok(Value::Null)
}

pub fn op_workspace_validate_invitation_create(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "role",
            "ttl_hours",
            "invitee_principal_id",
            "label",
        ],
    )?;
    let valid_role = field(obj, "role")?
        .as_str()
        .is_some_and(|role| INVITABLE_ROLES.contains(&role));
    if !valid_role {
        return Err(value_error("Invitations grant viewer or editor only"));
    }
    let Some(ttl) = exact_i64(field(obj, "ttl_hours")?) else {
        return Err(value_error("Invalid invitation lifetime"));
    };
    if !(1..=MAX_INVITATION_TTL_HOURS).contains(&ttl) {
        return Err(value_error("Invalid invitation lifetime"));
    }
    let invitee = field(obj, "invitee_principal_id")?;
    if !invitee.is_null() {
        validate_identifier_value(invitee, 200)?;
    }
    let label = match field(obj, "label")? {
        Value::Null => None,
        Value::String(text) => {
            let trimmed = py_trim(text);
            if trimmed.is_empty() {
                None
            } else {
                if trimmed.chars().count() > MAX_LABEL_LENGTH
                    || trimmed.chars().any(|ch| (ch as u32) < 32)
                {
                    return Err(value_error("Invalid label"));
                }
                Some(trimmed.to_owned())
            }
        }
        _ => return Err(Failure::Reject("bad_label")),
    };
    Ok(json!({"label": label}))
}

pub fn op_workspace_validate_invitation_id(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "invitation_id"])?;
    let valid = field(obj, "invitation_id")?
        .as_str()
        .is_some_and(|id| invitation_id_regex().is_match(id));
    if !valid {
        return Err(Failure::Domain("InvitationInvalidError", String::new()));
    }
    Ok(Value::Null)
}

pub fn op_workspace_validate_invitation_token(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "token"])?;
    let Some(token) = field(obj, "token")?.as_str() else {
        return Err(Failure::Domain("InvitationInvalidError", String::new()));
    };
    if !invitation_token_regex().is_match(token) {
        return Err(Failure::Domain("InvitationInvalidError", String::new()));
    }
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    Ok(json!(digest))
}

pub fn op_workspace_validate_project_create(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "tenant_id",
            "principal_id",
            "name",
            "description",
            "idempotency_key",
        ],
    )?;
    let idempotency_key = validate_identifier_value(field(obj, "idempotency_key")?, 255)?;
    let name = py_trim(req_str(obj, "name")?);
    let name_len = name.chars().count();
    if !(1..=MAX_PROJECT_NAME_LENGTH).contains(&name_len) {
        return Err(value_error("Project name must be 1-100 characters"));
    }
    let description = match field(obj, "description")? {
        Value::Null => None,
        Value::String(text) => {
            let trimmed = py_trim(text);
            if trimmed.is_empty() {
                None
            } else {
                if trimmed.chars().count() > MAX_PROJECT_DESCRIPTION_LENGTH {
                    return Err(value_error(
                        "Project description must be at most 500 characters",
                    ));
                }
                Some(trimmed.to_owned())
            }
        }
        _ => return Err(Failure::Reject("bad_description")),
    };
    let tenant_id = req_str(obj, "tenant_id")?;
    let principal_id = req_str(obj, "principal_id")?;
    let mut hasher = Sha256::new();
    hasher.update(tenant_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(principal_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(idempotency_key.as_bytes());
    let digest = hex::encode(hasher.finalize());
    let project_id = format!("prj_{}", &digest[..32]);
    Ok(json!({
        "name": name,
        "description": description,
        "project_id": project_id,
    }))
}
