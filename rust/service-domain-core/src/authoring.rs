use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

use crate::json as json_codec;
use crate::{
    Failure, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, Outcome, exact_i64, field, py_trim,
    req_bool, req_str, require_keys, value_error,
};

const MAX_HISTORY_LIMIT: i64 = 100;
const MAX_HISTORY_CURSOR_LENGTH: usize = 4096;
const MAX_VERSION_NUMBER: i64 = 2_147_483_647;

fn history_cursor_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\Av1\.[A-Za-z0-9_-]+\z").expect("valid history cursor regex"))
}

fn clean_authoring_identifier(value: &Value) -> Result<String, Failure> {
    let Some(text) = value.as_str() else {
        return Err(value_error("A nonempty identifier is required"));
    };
    let trimmed = py_trim(text);
    if trimmed.is_empty() || text.contains('\0') {
        return Err(value_error("A nonempty identifier is required"));
    }
    Ok(trimmed.to_owned())
}

fn validate_cursor_identity(value: &Value) -> Result<String, Failure> {
    let Some(text) = value.as_str() else {
        return Err(value_error("A nonempty identifier is required"));
    };
    let trimmed = py_trim(text);
    if trimmed.is_empty() || text.contains('\0') {
        return Err(value_error("A nonempty identifier is required"));
    }
    if trimmed != text {
        return Err(value_error("Invalid cursor identity"));
    }
    Ok(text.to_owned())
}

fn validate_cursor_version(value: &Value) -> Result<i64, Failure> {
    let Some(number) = exact_i64(value) else {
        return Err(value_error("Invalid cursor version number"));
    };
    if !(1..=MAX_VERSION_NUMBER).contains(&number) {
        return Err(value_error("Invalid cursor version number"));
    }
    Ok(number)
}

pub fn op_authoring_identifier(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value"])?;
    Ok(json!(clean_authoring_identifier(field(obj, "value")?)?))
}

pub fn op_authoring_validate_history_limit(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "is_exact_int", "limit"])?;
    if !req_bool(obj, "is_exact_int")? {
        return Err(value_error("limit must be an integer between 1 and 100"));
    }
    let Some(limit) = exact_i64(field(obj, "limit")?) else {
        return Err(value_error("limit must be an integer between 1 and 100"));
    };
    if !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err(value_error("limit must be an integer between 1 and 100"));
    }
    Ok(json!(limit))
}

pub fn op_authoring_encode_cursor(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "tenant_id",
            "project_id",
            "anchor_id",
            "anchor_number",
            "before_number",
        ],
    )?;
    let tenant_id = validate_cursor_identity(field(obj, "tenant_id")?)?;
    let project_id = validate_cursor_identity(field(obj, "project_id")?)?;
    let anchor_id = validate_cursor_identity(field(obj, "anchor_id")?)?;
    let anchor_number = validate_cursor_version(field(obj, "anchor_number")?)?;
    let before_number = validate_cursor_version(field(obj, "before_number")?)?;
    if before_number > anchor_number {
        return Err(value_error("Invalid cursor range"));
    }
    let mut payload = Map::new();
    payload.insert("tenant_id".to_owned(), json!(tenant_id));
    payload.insert("project_id".to_owned(), json!(project_id));
    payload.insert("anchor_id".to_owned(), json!(anchor_id));
    payload.insert("anchor_number".to_owned(), json!(anchor_number));
    payload.insert("before_number".to_owned(), json!(before_number));
    let raw = json_codec::dump_bytes(&Value::Object(payload), false, true)?;
    let result = format!("v1.{}", URL_SAFE_NO_PAD.encode(raw));
    if result.len() > MAX_HISTORY_CURSOR_LENGTH {
        return Err(value_error(
            "History cursor exceeds the supported identity size",
        ));
    }
    Ok(json!(result))
}

fn decode_cursor_inner(encoded: &str) -> Result<(String, String, String, i64, i64), Failure> {
    let raw = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|_| value_error("Invalid history cursor"))?;
    if URL_SAFE_NO_PAD.encode(&raw) != encoded {
        return Err(value_error("Invalid history cursor"));
    }
    let limits = json_codec::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
    };
    let parsed =
        json_codec::parse(&raw, &limits).map_err(|_| value_error("Invalid history cursor"))?;
    let Some(map) = parsed.as_object() else {
        json_codec::drop_iterative(parsed);
        return Err(value_error("Invalid history cursor"));
    };
    const EXPECTED_KEYS: [&str; 5] = [
        "tenant_id",
        "project_id",
        "anchor_id",
        "anchor_number",
        "before_number",
    ];
    if map.len() != EXPECTED_KEYS.len() || !EXPECTED_KEYS.iter().all(|k| map.contains_key(*k)) {
        json_codec::drop_iterative(parsed);
        return Err(value_error("Invalid history cursor"));
    }
    let invalid = || value_error("Invalid history cursor");
    let tenant_id = validate_cursor_identity(&map["tenant_id"]).map_err(|_| invalid())?;
    let project_id = validate_cursor_identity(&map["project_id"]).map_err(|_| invalid())?;
    let anchor_id = validate_cursor_identity(&map["anchor_id"]).map_err(|_| invalid())?;
    let anchor_number = validate_cursor_version(&map["anchor_number"]).map_err(|_| invalid())?;
    let before_number = validate_cursor_version(&map["before_number"]).map_err(|_| invalid())?;
    json_codec::drop_iterative(parsed);
    if before_number > anchor_number {
        return Err(invalid());
    }
    Ok((
        tenant_id,
        project_id,
        anchor_id,
        anchor_number,
        before_number,
    ))
}

pub fn op_authoring_decode_cursor(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value", "tenant_id", "project_id"])?;
    let expected_tenant_id = req_str(obj, "tenant_id")?;
    let expected_project_id = req_str(obj, "project_id")?;
    let Some(raw_value) = field(obj, "value")?.as_str() else {
        return Err(value_error("Invalid history cursor"));
    };
    if raw_value.chars().count() > MAX_HISTORY_CURSOR_LENGTH
        || !history_cursor_regex().is_match(raw_value)
    {
        return Err(value_error("Invalid history cursor"));
    }
    let encoded = &raw_value[3..];
    let (tenant_id, project_id, anchor_id, anchor_number, before_number) =
        decode_cursor_inner(encoded)?;
    if tenant_id != expected_tenant_id || project_id != expected_project_id {
        return Err(value_error(
            "History cursor scope does not match the request",
        ));
    }
    Ok(json!({
        "tenant_id": tenant_id,
        "project_id": project_id,
        "anchor_id": anchor_id,
        "anchor_number": anchor_number,
        "before_number": before_number,
    }))
}
