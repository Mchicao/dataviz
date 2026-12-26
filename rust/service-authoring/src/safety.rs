use dataviz_pycompat::{casefold, is_alnum, is_space, number_text};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::adapter::invalid;

pub const MCP_RESULT_MAX_BYTES: usize = 65_536;
pub const MCP_RESULT_RESERVE_BYTES: usize = 4096;
pub const MAX_WIRE_RESULT_BYTES: usize = MCP_RESULT_MAX_BYTES - MCP_RESULT_RESERVE_BYTES;
pub const MAX_DISCOVERY_ITEMS_BYTES: usize = 60_000;
pub const CALLER_IDENTITY_FIELDS: &[&str] = &[
    "tenant_id",
    "organization_id",
    "actor",
    "author",
    "approver",
    "approver_id",
    "role",
    "roles",
    "scope",
    "scopes",
    "capability",
    "capabilities",
];
pub const SERVER_DERIVED_FIELDS: &[&str] = &[
    "render_unit_budget",
    "query_cell_budget",
    "cost_report",
    "estimated_query_cells",
    "estimated_render_units",
    "requires_user_confirmation",
    "acknowledge_high_cost",
    "acknowledgement",
    "acknowledgment",
    "confirm_high_cost",
];
const CARRIERS: &[&str] = &[
    "raw_sql",
    "sql",
    "query",
    "native_query",
    "raw_query",
    "python_code",
    "script",
    "secret",
    "password",
    "token",
    "api_key",
    "access_token",
    "refresh_token",
    "connection_string",
    "dsn",
    "credentials",
];
const OUTPUT_SECRETS: &[&str] = &[
    "secret",
    "password",
    "api_key",
    "access_token",
    "refresh_token",
    "connection_string",
    "secret_access_key",
    "session_token",
    "credentials",
];
const ASSIGNMENTS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "api_key",
    "api-key",
    "apikey",
    "access_token",
    "access-token",
    "accesstoken",
    "refresh_token",
    "refresh-token",
    "refreshtoken",
    "connection_string",
    "connection-string",
    "connectionstring",
];

fn reject_derived(key: &str) -> ServiceResult<()> {
    if SERVER_DERIVED_FIELDS.contains(&key) {
        return Err(ServiceError::new(
            "Server-derived cost or confirmation parameters are not accepted.",
            400,
            "MCP_SERVER_DERIVED_REJECTED",
        ));
    }
    Ok(())
}

pub fn reject_reserved_top_level_keys(args: &Map<String, Value>) -> ServiceResult<()> {
    if args
        .keys()
        .any(|k| CALLER_IDENTITY_FIELDS.contains(&k.as_str()))
    {
        return Err(ServiceError::new(
            "Caller-supplied identity or capability fields are not accepted.",
            400,
            "MCP_IDENTITY_SPOOF_REJECTED",
        ));
    }
    for key in args.keys() {
        reject_derived(&casefold(key))?;
    }
    Ok(())
}

fn has_assignment(text: &str) -> bool {
    text.match_indices([':', '=']).any(|(i, _)| {
        let prefix = text[..i].trim_end_matches(is_space);
        if prefix.is_empty() || text[i + 1..].trim_start_matches(is_space).is_empty() {
            return false;
        }
        ASSIGNMENTS.iter().any(|key| {
            prefix.strip_suffix(key).is_some_and(|before| {
                before
                    .chars()
                    .next_back()
                    .is_none_or(|c| c != '_' && !is_alnum(c))
            })
        })
    })
}

fn has_userinfo(text: &str) -> bool {
    text.match_indices("://").any(|(i, _)| {
        let rest = &text[i + 3..];
        let Some(end) = rest.find(|c| is_space(c) || matches!(c, '/' | '@')) else {
            return false;
        };
        rest[end..].starts_with('@')
            && rest[..end]
                .match_indices(':')
                .any(|(colon, _)| colon > 0 && colon + 1 < end)
    })
}

pub fn contains_sensitive_text(text: &str) -> bool {
    if !text.contains([':', '=']) && !text.contains("-----") {
        return false;
    }
    if has_userinfo(text) {
        return true;
    }
    let lower: String = text
        .chars()
        .map(|c| match c {
            'İ' | 'ı' => 'i',
            'ſ' => 's',
            'K' => 'k',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    has_assignment(&lower)
        || lower.match_indices("-----begin ").any(|(i, marker)| {
            let rest = &lower[i + marker.len()..];
            let Some(end) = rest.find('-') else {
                return false;
            };
            rest[end..].starts_with("-----")
                && rest[..end]
                    .strip_suffix(" private key")
                    .is_some_and(|prefix| !prefix.is_empty())
        })
}

fn blocked() -> ServiceError {
    ServiceError::new(
        "The tool result was blocked by the output safety policy.",
        500,
        "MCP_OUTPUT_BLOCKED",
    )
}

fn scan(value: &Value, output: bool) -> ServiceResult<()> {
    match value {
        Value::Object(fields) => {
            for (key, item) in fields {
                let key = casefold(key);
                if output {
                    if OUTPUT_SECRETS.contains(&key.as_str()) {
                        return Err(blocked());
                    }
                } else {
                    reject_derived(&key)?;
                    if CARRIERS.contains(&key.as_str()) {
                        return Err(invalid());
                    }
                }
                scan(item, output)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                scan(item, output)?;
            }
        }
        Value::String(text) if contains_sensitive_text(text) => {
            return Err(if output { blocked() } else { invalid() });
        }
        Value::Number(n)
            if n.as_str().contains(['e', 'E', '.'])
                && n.as_f64().is_none_or(|v| !v.is_finite()) =>
        {
            return Err(invalid());
        }
        _ => {}
    }
    Ok(())
}

pub fn scan_forbidden_carriers(value: &Value) -> ServiceResult<()> {
    scan(value, false)
}
pub fn assert_output_safe(value: &Value) -> ServiceResult<()> {
    scan(value, true)
}

fn quoted_len(text: &str, ascii: bool) -> usize {
    2 + text
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            c if c < ' ' => 6,
            c if ascii && c >= '\u{7f}' => 6 * c.len_utf16(),
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

pub(crate) fn json_len(value: &Value, ascii: bool) -> usize {
    match value {
        Value::Null | Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::String(text) => quoted_len(text, ascii),
        Value::Number(n) => number_text(n).len(),
        Value::Array(a) => {
            2 + a.len().saturating_sub(1) * 2 + a.iter().map(|v| json_len(v, ascii)).sum::<usize>()
        }
        Value::Object(m) => {
            2 + m.len().saturating_sub(1) * 2
                + m.iter()
                    .map(|(k, v)| quoted_len(k, ascii) + 2 + json_len(v, ascii))
                    .sum::<usize>()
        }
    }
}

pub fn sdk_result_fits(value: &Value) -> bool {
    let overhead =
        r#"{"content": [{"type": "text", "text": }], "structuredContent": , "isError": false}"#
            .len();
    let size = overhead + json_len(value, true);
    size <= MAX_WIRE_RESULT_BYTES
        && serde_json::to_string_pretty(value)
            .is_ok_and(|pretty| size + quoted_len(&pretty, true) <= MAX_WIRE_RESULT_BYTES)
}

pub(crate) fn largest_fit(
    mut upper: usize,
    mut build: impl FnMut(usize) -> ServiceResult<Value>,
) -> ServiceResult<usize> {
    let mut lower = 0;
    while lower < upper {
        let middle = lower + (upper - lower).div_ceil(2);
        if sdk_result_fits(&build(middle)?) {
            lower = middle;
        } else {
            upper = middle - 1;
        }
    }
    Ok(lower)
}

pub fn filter_unsafe_knowledge_items(payload: &mut Value) -> ServiceResult<()> {
    let Some(items) = payload
        .as_object_mut()
        .and_then(|o| o.get_mut("items"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    let mut redacted = 0;
    let mut safe = Vec::with_capacity(items.len());
    for item in std::mem::take(items) {
        match assert_output_safe(&item) {
            Ok(()) => safe.push(item),
            Err(e) if e.code == "MCP_OUTPUT_BLOCKED" => redacted += 1,
            Err(e) => return Err(e),
        }
    }
    *items = safe;
    if redacted > 0 {
        payload["redacted_count"] = json!(redacted);
    }
    Ok(())
}

pub fn trim_knowledge_search_budget(mut payload: Value) -> ServiceResult<Value> {
    if sdk_result_fits(&payload) || !payload["items"].is_array() {
        return Ok(payload);
    }
    let Value::Array(items) = payload["items"].take() else {
        return Err(invalid());
    };
    payload["truncated"] = json!(true);
    payload["truncated_by_budget"] = json!(true);
    let page = |items: Vec<Value>| {
        let mut p = payload.clone();
        p["items"] = Value::Array(items);
        p
    };
    let n = largest_fit(items.len(), |n| Ok(page(items[..n].to_vec())))?;
    if n > 0 {
        return Ok(page(items[..n].to_vec()));
    }
    if let Some(mut first) = items.into_iter().next().filter(Value::is_object) {
        for key in ["context_before", "context_after"] {
            if first.get(key).is_some() {
                first[key] = Value::Null;
            }
        }
        let result = page(vec![first.clone()]);
        if sdk_result_fits(&result) {
            return Ok(result);
        }
        for key in ["snippet", "text"] {
            if let Some(text) = first[key].as_str().filter(|s| !s.is_empty()) {
                let build = |n| {
                    let mut item = first.clone();
                    item[key] = Value::String(text.chars().take(n).collect());
                    Ok(page(vec![item]))
                };
                let n = largest_fit(text.chars().count(), build)?;
                if n > 0 {
                    return build(n);
                }
            }
        }
    }
    Ok(page(vec![]))
}

pub fn trim_document_window_budget(mut payload: Value) -> ServiceResult<Value> {
    if sdk_result_fits(&payload) || !payload["text"].is_string() {
        return Ok(payload);
    }
    let Value::String(text) = payload["text"].take() else {
        return Err(invalid());
    };
    let start = payload["char_start"].as_i64().unwrap_or_default();
    let build = |base: &Value, n: usize| {
        let mut result = base.clone();
        let end = start.checked_add(n as i64).ok_or_else(invalid)?;
        result["text"] = Value::String(text.chars().take(n).collect());
        result["char_end"] = json!(end);
        result["next_char_start"] = json!(end);
        result["truncated_by_budget"] = json!(true);
        for key in ["has_more", "truncated"] {
            if base.get(key).is_some() {
                result[key] = json!(true);
            }
        }
        Ok(result)
    };
    if !sdk_result_fits(&build(&payload, 0)?) && payload["chunks"].is_array() {
        let Value::Array(mut chunks) = payload["chunks"].take() else {
            return Err(invalid());
        };
        let count = largest_fit(chunks.len(), |n| {
            let mut base = payload.clone();
            base["chunks"] = Value::Array(chunks[..n].to_vec());
            build(&base, 0)
        })?;
        chunks.truncate(count);
        payload["chunks"] = Value::Array(chunks);
    }
    let n = largest_fit(text.chars().count(), |n| build(&payload, n))?;
    build(&payload, n)
}
