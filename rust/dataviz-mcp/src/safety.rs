use serde_json::{Map, Value, json};

pub const MCP_RESULT_MAX_BYTES: usize = 65_536;
pub const MCP_RESULT_RESERVE_BYTES: usize = 4_096;
pub const MAX_WIRE_RESULT_BYTES: usize = MCP_RESULT_MAX_BYTES - MCP_RESULT_RESERVE_BYTES;
pub const MAX_TOOL_ARGUMENT_BYTES: usize = 65_536;
pub const MAX_HISTORY_LIMIT: usize = 100;
pub const DEFAULT_HISTORY_LIMIT: usize = 10;
pub const MAX_HISTORY_CURSOR_LENGTH: usize = 4096;
pub const MAX_DISCOVERY_ITEMS_BYTES: usize = 60_000;
pub const REDACTED_DESCRIPTION: &str = "[redacted by output safety policy]";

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

const FORBIDDEN_CARRIER_KEYS: &[&str] = &[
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

const OUTPUT_SECRET_KEYS: &[&str] = &[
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

const SECRET_ASSIGNMENT_KEYS: &[&str] = &[
    "token",
    "password",
    "passwd",
    "pwd",
    "secret",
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFailure {
    pub code: &'static str,
    pub message: String,
    pub upstream: bool,
}

impl ToolFailure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            upstream: false,
        }
    }

    pub fn from_backend(code: &'static str, message: &str, upstream_code: &str) -> Self {
        let valid = (1..=64).contains(&upstream_code.len())
            && upstream_code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        let message = if valid {
            format!("{message} Backend code: {upstream_code}.")
        } else {
            message.to_string()
        };
        Self {
            code,
            message,
            upstream: true,
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("MCP_INVALID_ARGUMENT", message)
    }

    pub fn access_denied() -> Self {
        Self::new(
            "MCP_ACCESS_DENIED",
            "Access denied, or the resource does not exist. Final for this identity: report it, do not retry or work around it.",
        )
    }

    pub fn unavailable() -> Self {
        Self::new(
            "MCP_RESOURCE_UNAVAILABLE",
            "Resource is not available to this identity. Report it, do not retry with guessed IDs.",
        )
    }

    pub fn with_usage(mut self, usage: Option<String>) -> Self {
        if let (Some(usage), "MCP_INVALID_ARGUMENT", false) = (usage, self.code, self.upstream) {
            self.message = format!("{} Use: {usage}.", self.message);
        }
        self
    }

    pub fn with_hint(mut self, tool: &str) -> Self {
        let hint = match (self.code, tool) {
            (
                "MCP_ACCESS_DENIED",
                "validate_operations"
                | "preview_operations"
                | "request_authoring_proposal"
                | "analysis_propose_dashboard",
            ) => format!(
                "{tool} needs the author permission on the project; someone who manages it can grant you editor access."
            ),
            ("MCP_ACCESS_DENIED", "manage_publication") => {
                "Requesting a publication needs editor access; listing and reviewing requests is for the people who can publish. Published versions stay readable with the read tools.".to_owned()
            }
            ("MCP_ACCESS_DENIED", "inspect_permissions") => {
                "Members and invitations are visible only to people who manage the workspace or project. inspect_permissions action=access shows what this session can do.".to_owned()
            }
            (
                "MCP_ACCESS_DENIED",
                "tabular_sources_list"
                | "inspect_connections"
                | "manage_data_sources",
            ) => format!(
                "{tool} is for people who edit the project or manage its connections. analysis_context lists the data this session can query."
            ),
            ("MCP_ACCESS_DENIED", "manage_members") => {
                "manage_members needs manage rights on that workspace or project.".to_owned()
            }
            ("MCP_RESOURCE_UNAVAILABLE", "manage_members") => {
                "The person may not belong to the workspace yet; an owner must invite them in the web app first.".to_owned()
            }
            ("MCP_RESOURCE_UNAVAILABLE", "refresh_monitor" | "manage_refresh") => {
                "This also happens when scheduled refresh is off; tabular_sources_list reports dataset_refresh_status.".to_owned()
            }
            _ => return self,
        };
        self.message = format!("{} {hint}", self.message);
        self
    }

    pub fn format_text(&self) -> String {
        format!("{}: {}", self.code, self.message)
    }
}

pub fn validate_path_id(value: &str, field_name: &str) -> Result<String, ToolFailure> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(ToolFailure::invalid_argument(format!(
            "{field_name} must contain between 1 and 512 characters."
        )));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'%'))
    {
        return Err(ToolFailure::invalid_argument(format!(
            "{field_name} contains disallowed path characters."
        )));
    }
    Ok(trimmed.to_string())
}

pub fn reject_reserved_top_level_keys(args: &Map<String, Value>) -> Result<(), ToolFailure> {
    for key in args.keys() {
        if CALLER_IDENTITY_FIELDS.contains(&key.as_str()) {
            return Err(ToolFailure::new(
                "MCP_IDENTITY_SPOOF_REJECTED",
                "Caller-supplied identity or capability fields are not accepted.",
            ));
        }
        reject_server_derived_key(key)?;
    }
    Ok(())
}

fn reject_server_derived_key(key: &str) -> Result<(), ToolFailure> {
    if SERVER_DERIVED_FIELDS.contains(&dataviz_pycompat::casefold(key).as_str()) {
        return Err(ToolFailure::new(
            "MCP_SERVER_DERIVED_REJECTED",
            "Server-derived cost or confirmation parameters are not accepted.",
        ));
    }
    Ok(())
}

pub fn scan_forbidden_carriers(value: &Value, path: &str) -> Result<(), ToolFailure> {
    scan_carriers(value, path, false)
}

pub fn scan_authoring_carriers(value: &Value, path: &str) -> Result<(), ToolFailure> {
    scan_carriers(value, path, true)
}

fn scan_carriers(value: &Value, path: &str, authoring: bool) -> Result<(), ToolFailure> {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if authoring {
                    reject_server_derived_key(key)?;
                }
                let lowered = key.to_ascii_lowercase();
                if FORBIDDEN_CARRIER_KEYS.contains(&lowered.as_str()) {
                    return Err(ToolFailure::invalid_argument(format!(
                        "{path} contains the forbidden key '{lowered}'."
                    )));
                }
                scan_carriers(item, &format!("{path}.{key}"), authoring)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                scan_carriers(item, &format!("{path}[{index}]"), authoring)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if contains_sensitive_text(text) {
                return Err(ToolFailure::invalid_argument(format!(
                    "{path} contains secret-bearing material."
                )));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn redact_secret_descriptions(value: &mut Value, active_token: Option<&str>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "semantic" {
                    redact_model_descriptions(child, active_token);
                }
                redact_secret_descriptions(child, active_token);
            }
        }
        Value::Array(items) => {
            for child in items {
                redact_secret_descriptions(child, active_token);
            }
        }
        _ => {}
    }
}

fn redact_model_descriptions(model: &mut Value, active_token: Option<&str>) {
    for metric in items_mut(model, "metrics") {
        redact_description(metric, active_token);
    }
    for entity in items_mut(model, "entities") {
        redact_description(entity, active_token);
        for field in items_mut(entity, "fields") {
            redact_description(field, active_token);
        }
    }
}

fn items_mut<'a>(value: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn redact_description(item: &mut Value, active_token: Option<&str>) {
    if let Some(Value::String(text)) = item.get_mut("description")
        && has_secret_assignment(text)
        && !has_userinfo(text)
        && !has_private_key(text)
        && !contains_active_token(text, active_token)
    {
        *text = REDACTED_DESCRIPTION.to_string();
    }
}

fn contains_active_token(text: &str, active_token: Option<&str>) -> bool {
    active_token.is_some_and(|token| !token.is_empty() && text.contains(token))
}

pub fn assert_output_safe(value: &Value, active_token: Option<&str>) -> Result<(), ToolFailure> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if OUTPUT_SECRET_KEYS
                    .iter()
                    .any(|secret| secret.eq_ignore_ascii_case(key))
                {
                    return Err(ToolFailure::new(
                        "MCP_OUTPUT_BLOCKED",
                        "The tool result was blocked by the output safety policy.",
                    ));
                }
                assert_output_safe(child, active_token)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for child in items {
                assert_output_safe(child, active_token)?;
            }
            Ok(())
        }
        Value::String(text) => {
            if contains_sensitive_text(text) || contains_active_token(text, active_token) {
                return Err(ToolFailure::new(
                    "MCP_OUTPUT_BLOCKED",
                    "The tool result was blocked by the output safety policy.",
                ));
            }
            Ok(())
        }
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err(ToolFailure::new(
                    "MCP_OUTPUT_BLOCKED",
                    "The tool result contained non-finite numeric output.",
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn contains_sensitive_text(text: &str) -> bool {
    has_userinfo(text) || has_private_key(text) || has_secret_assignment(text)
}

fn has_userinfo(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut idx = 0;
    while let Some(pos) = text[idx..].find("://") {
        let start = idx + pos + 3;
        let rest = &bytes[start..];
        let mut seen_colon = false;
        for &b in rest {
            if b.is_ascii_whitespace() || b == b'/' {
                break;
            }
            if b == b'@' {
                if seen_colon {
                    return true;
                }
                break;
            }
            if b == b':' {
                seen_colon = true;
            }
        }
        idx = start;
    }
    false
}

fn has_private_key(text: &str) -> bool {
    if !text.contains("-----") {
        return false;
    }
    let upper = text.to_ascii_uppercase();
    if let Some(begin) = upper.find("-----BEGIN ") {
        return upper[begin..].contains(" PRIVATE KEY-----");
    }
    false
}

fn has_secret_assignment(text: &str) -> bool {
    if !text.bytes().any(|byte| matches!(byte, b':' | b'=')) {
        return false;
    }
    let lowered = text.to_ascii_lowercase();
    let bytes = lowered.as_bytes();
    for key in SECRET_ASSIGNMENT_KEYS {
        let mut search_from = 0;
        while let Some(pos) = lowered[search_from..].find(key) {
            let abs_pos = search_from + pos;
            let boundary_ok = abs_pos == 0 || !is_word_byte(bytes[abs_pos - 1]);
            let after = abs_pos + key.len();
            if boundary_ok && (after == bytes.len() || !is_word_byte(bytes[after])) {
                let mut cursor = after;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < bytes.len() && (bytes[cursor] == b':' || bytes[cursor] == b'=') {
                    cursor += 1;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                        cursor += 1;
                    }
                    if cursor < bytes.len() && !bytes[cursor].is_ascii_whitespace() {
                        return true;
                    }
                }
            }
            search_from = abs_pos + key.len();
        }
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn json_ascii_wire_len(value: &Value) -> Result<usize, ToolFailure> {
    let encoded = serde_json::to_string(value)
        .map_err(|_| ToolFailure::new("MCP_INTERNAL_ERROR", "Cannot encode tool result."))?;
    let mut len = 0usize;
    for ch in encoded.chars() {
        if ch.is_ascii() {
            len += 1;
        } else if (ch as u32) <= 0xFFFF {
            len += 6;
        } else {
            len += 12;
        }
    }
    Ok(len)
}

pub fn sdk_result_fits(candidate: &Value) -> Result<bool, ToolFailure> {
    let pretty = serde_json::to_string_pretty(candidate)
        .map_err(|_| ToolFailure::new("MCP_INTERNAL_ERROR", "Cannot encode tool result."))?;
    let wire = json!({
        "content": [{"type": "text", "text": pretty}],
        "structuredContent": candidate,
        "isError": false
    });
    Ok(json_ascii_wire_len(&wire)? <= MAX_WIRE_RESULT_BYTES)
}

pub fn filter_unsafe_knowledge_items(payload: &mut Value, active_token: Option<&str>) -> usize {
    let Some(obj) = payload.as_object_mut() else {
        return 0;
    };
    let Some(items) = obj.get_mut("items").and_then(Value::as_array_mut) else {
        return 0;
    };
    let original_len = items.len();
    items.retain(|item| assert_output_safe(item, active_token).is_ok());
    let redacted = original_len.saturating_sub(items.len());
    if redacted > 0 {
        obj.insert("redacted_count".into(), json!(redacted));
    }
    redacted
}

pub fn trim_knowledge_search_budget(payload: Value) -> Result<Value, ToolFailure> {
    if sdk_result_fits(&payload)? {
        return Ok(payload);
    }
    let Some(obj) = payload.as_object() else {
        return Ok(payload);
    };
    let Some(items) = obj.get("items").and_then(Value::as_array) else {
        return Ok(payload);
    };
    let build_page = |count: usize| -> Value {
        let mut next = obj.clone();
        next.insert("items".into(), Value::Array(items[..count].to_vec()));
        next.insert("truncated".into(), Value::Bool(true));
        next.insert("truncated_by_budget".into(), Value::Bool(true));
        Value::Object(next)
    };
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
    if lower > 0 {
        return Ok(build_page(lower));
    }
    if let Some(first_obj) = items.first().and_then(Value::as_object) {
        let mut trimmed = first_obj.clone();
        for ctx_key in ["context_before", "context_after"] {
            if trimmed.contains_key(ctx_key) {
                trimmed.insert(ctx_key.into(), Value::Null);
            }
        }
        let wrap = |item: Map<String, Value>| -> Value {
            let mut next = obj.clone();
            next.insert("items".into(), Value::Array(vec![Value::Object(item)]));
            next.insert("truncated".into(), Value::Bool(true));
            next.insert("truncated_by_budget".into(), Value::Bool(true));
            Value::Object(next)
        };
        let candidate = wrap(trimmed.clone());
        if sdk_result_fits(&candidate)? {
            return Ok(candidate);
        }
        for text_key in ["snippet", "text"] {
            if let Some(raw_text) = trimmed.get(text_key).and_then(Value::as_str)
                && !raw_text.is_empty()
            {
                let chars: Vec<char> = raw_text.chars().collect();
                let mut lo = 0usize;
                let mut hi = chars.len();
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    let mut probe = trimmed.clone();
                    let slice: String = chars[..mid].iter().collect();
                    probe.insert(text_key.into(), Value::String(slice));
                    if sdk_result_fits(&wrap(probe))? {
                        lo = mid;
                    } else {
                        hi = mid - 1;
                    }
                }
                if lo > 0 {
                    let slice: String = chars[..lo].iter().collect();
                    trimmed.insert(text_key.into(), Value::String(slice));
                    return Ok(wrap(trimmed));
                }
            }
        }
    }
    Ok(build_page(0))
}

pub fn trim_document_window_budget(payload: Value) -> Result<Value, ToolFailure> {
    if sdk_result_fits(&payload)? {
        return Ok(payload);
    }
    let Some(obj) = payload.as_object() else {
        return Ok(payload);
    };
    let Some(text) = obj.get("text").and_then(Value::as_str) else {
        return Ok(payload);
    };
    let base_start = obj.get("char_start").and_then(Value::as_i64).unwrap_or(0);
    let chars: Vec<char> = text.chars().collect();
    let build_window = |base: &Map<String, Value>, char_len: usize| -> Value {
        let slice: String = chars[..char_len].iter().collect();
        let new_end = base_start.saturating_add(char_len as i64);
        let mut next = base.clone();
        next.insert("text".into(), Value::String(slice));
        next.insert("char_end".into(), json!(new_end));
        next.insert("next_char_start".into(), json!(new_end));
        next.insert("truncated_by_budget".into(), Value::Bool(true));
        if next.contains_key("has_more") {
            next.insert("has_more".into(), Value::Bool(true));
        }
        if next.contains_key("truncated") {
            next.insert("truncated".into(), Value::Bool(true));
        }
        Value::Object(next)
    };

    let mut base = obj.clone();
    if !sdk_result_fits(&build_window(&base, 0))?
        && let Some(chunks) = base.get("chunks").and_then(Value::as_array).cloned()
    {
        let mut lo_c = 0usize;
        let mut hi_c = chunks.len();
        while lo_c < hi_c {
            let mid_c = (lo_c + hi_c).div_ceil(2);
            let mut probe = base.clone();
            probe.insert("chunks".into(), Value::Array(chunks[..mid_c].to_vec()));
            if sdk_result_fits(&build_window(&probe, 0))? {
                lo_c = mid_c;
            } else {
                hi_c = mid_c - 1;
            }
        }
        base.insert("chunks".into(), Value::Array(chunks[..lo_c].to_vec()));
    }

    let mut lower = 0usize;
    let mut upper = chars.len();
    while lower < upper {
        let mid = (lower + upper).div_ceil(2);
        if sdk_result_fits(&build_window(&base, mid))? {
            lower = mid;
        } else {
            upper = mid - 1;
        }
    }
    Ok(build_window(&base, lower))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_found_in_any_letter_case_and_plain_text_passes() {
        for text in [
            "Password = x",
            "my token:abc",
            "API-KEY\t:\n1",
            "https://user:pass@host",
            "-----begin rsa private key-----",
        ] {
            assert!(contains_sensitive_text(text), "{text}");
            let blocked = assert_output_safe(&json!([{"text": text}]), None).unwrap_err();
            assert_eq!(blocked.code, "MCP_OUTPUT_BLOCKED");
        }
        for text in [
            "",
            "password",
            "token count",
            "tokens: 5",
            "secret:",
            "https://host/a:b@c",
            "-----BEGIN CERTIFICATE-----",
        ] {
            assert!(!contains_sensitive_text(text), "{text}");
            assert!(assert_output_safe(&json!({"text": text}), None).is_ok());
        }
        assert!(assert_output_safe(&json!({"Session_Token": 1}), None).is_err());
        assert!(assert_output_safe(&json!({"session_tokens": 1}), None).is_ok());
    }

    #[test]
    fn backend_failures_name_their_code_and_skip_usage_hints() {
        let backend = ToolFailure::from_backend(
            "MCP_INVALID_ARGUMENT",
            "Rejected.",
            "INVALID_AUTHORING_READ",
        )
        .with_usage(Some("versions action=list(project_id)".into()));
        assert_eq!(
            backend.message,
            "Rejected. Backend code: INVALID_AUTHORING_READ."
        );
        let local = ToolFailure::invalid_argument("Missing project_id.")
            .with_usage(Some("versions action=list(project_id)".into()));
        assert_eq!(
            local.message,
            "Missing project_id. Use: versions action=list(project_id)."
        );
        for unsafe_code in ["", "lower", "HAS SPACE", &"A".repeat(65)] {
            assert_eq!(
                ToolFailure::from_backend("MCP_STATE_CONFLICT", "Conflict.", unsafe_code).message,
                "Conflict."
            );
        }
    }
}
