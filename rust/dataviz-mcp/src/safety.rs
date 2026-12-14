use serde_json::{Map, Value, json};

pub const MCP_RESULT_MAX_BYTES: usize = 65_536;
pub const MCP_RESULT_RESERVE_BYTES: usize = 4_096;
pub const MAX_WIRE_RESULT_BYTES: usize = MCP_RESULT_MAX_BYTES - MCP_RESULT_RESERVE_BYTES;
pub const MAX_TOOL_ARGUMENT_BYTES: usize = 65_536;
pub const MAX_HISTORY_LIMIT: usize = 100;
pub const DEFAULT_HISTORY_LIMIT: usize = 50;
pub const MAX_HISTORY_CURSOR_LENGTH: usize = 4096;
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
}

impl ToolFailure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new("MCP_INVALID_ARGUMENT", message)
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
                        "{path} contains a forbidden carrier key."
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

pub fn assert_output_safe(value: &Value, active_token: Option<&str>) -> Result<(), ToolFailure> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let lowered = key.to_ascii_lowercase();
                if OUTPUT_SECRET_KEYS.contains(&lowered.as_str()) {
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
            if contains_sensitive_text(text)
                || active_token.is_some_and(|tok| !tok.is_empty() && text.contains(tok))
            {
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
    let upper = text.to_ascii_uppercase();
    if let Some(begin) = upper.find("-----BEGIN ") {
        return upper[begin..].contains(" PRIVATE KEY-----");
    }
    false
}

fn has_secret_assignment(text: &str) -> bool {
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
