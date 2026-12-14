use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::LazyLock;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_NODES: usize = 100_000;
pub const MAX_NODE_DEPTH: usize = 128;
pub const MAX_STRING: usize = 2 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 100_000;
const PROTOCOL: &str = "dataviz.powerbi_source_diagnosis.v1";
const REDACTED: &str = "[REDACTED]";
const STATUS_PENDING_CREDENTIALS: &str = "pending_credentials";
const STATUS_DECLARED: &str = "declared";
const CAUSE_CREDENTIALS_NOT_AVAILABLE: &str = "credentials_not_available";
const CAUSE_UNSUPPORTED_SOURCE_TYPE: &str = "unsupported_source_type";
const CONNECTION_STATE_PENDING: &str = "pending_connection";
const CONNECTION_STATE_DECLARED: &str = "declared";
const CONNECTION_STATE_UNSUPPORTED: &str = "unsupported";
const SOURCE_SUPPORT_RECOGNIZED: &str = "recognized";
const SOURCE_SUPPORT_UNSUPPORTED: &str = "unsupported";
const SOURCE_SUPPORT_NOT_APPLICABLE: &str = "not_applicable";

const CONNECTION_FUNCTIONS: [&str; 24] = [
    "AnalysisServices.Database",
    "AnalysisServices.Databases",
    "File.Contents",
    "Folder.Contents",
    "Folder.Files",
    "IBM.Db2.Database",
    "MySQL.Database",
    "Odbc.DataSource",
    "Odbc.Query",
    "OleDb.DataSource",
    "OleDb.Query",
    "Oracle.Database",
    "PostgreSQL.Database",
    "Salesforce.Data",
    "SharePoint.Contents",
    "SharePoint.Files",
    "SharePoint.Tables",
    "Snowflake.Databases",
    "Sql.Database",
    "Sql.Databases",
    "Teradata.Database",
    "Value.NativeQuery",
    "Web.Contents",
    "WebAction.Request",
];

const NON_CONNECTION_PARTITION_KINDS: [&str; 6] = [
    "m",
    "calculated",
    "calculationgroup",
    "entity",
    "policyrange",
    "",
];

const SENSITIVE_QUERY_KEYS: [&str; 14] = [
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "client_secret",
    "authorization",
    "sig",
    "sas_token",
    "signature",
];

const SENSITIVE_KEY_PATTERN: &str = "(?i)(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|authorization|sig)";
const KEY_PATTERN: &str = "(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|authorization|sig)";
const PLACEHOLDER_PATTERN: &str = concat!(
    "(?i)^(?:\\*+|x+|<[^>]+>|your[_ -].*|change[_ -].*|none|null|false|true|",
    "credential\\.current\\(\\)|environment\\.[a-z_]+)$"
);

static IDENT_PREV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{Lu}\p{Ll}\p{Lt}\p{Lm}\p{Lo}\p{Nl}\p{Nd}\p{Pc}\p{Mn}\p{Mc}\p{Cf}]$").unwrap()
});
static SENSITIVE_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(SENSITIVE_KEY_PATTERN).unwrap());
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(PLACEHOLDER_PATTERN).unwrap());
static QUOTED_ASSIGNMENT_D: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"(?i){KEY_PATTERN}["']?\s*[:=]\s*"([^"\n]*)""#)).unwrap()
});
static QUOTED_ASSIGNMENT_S: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r#"(?i){KEY_PATTERN}["']?\s*[:=]\s*'([^'\n]*)'"#)).unwrap()
});
static CONNECTION_STRING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:password|pwd|user\s+id|uid|secret|access[_ -]?token)\s*=\s*([^;\r\n]+)")
        .unwrap()
});
static UNQUOTED_ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i){KEY_PATTERN}\s*=\s*([^;,&\s\]\}}\)]+)")).unwrap());
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bBearer\s+([A-Za-z0-9._~+/=-]{8,})").unwrap());

pub type ProtocolError = &'static str;

struct Call {
    function: &'static str,
    arg_position: usize,
}

#[derive(Debug)]
enum SplitUrlError {
    InvalidIpv6,
}

struct UrlParts {
    scheme: String,
    hostname: String,
    port: Option<u16>,
    path: String,
    query: String,
    fragment: String,
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    if input.len() > MAX_BYTES {
        return error_envelope("input_limit");
    }
    let request = match serde_json::from_slice::<Value>(input) {
        Ok(value) if value.is_object() => value,
        _ => return error_envelope("malformed_input"),
    };
    if request.get("protocol") != Some(&Value::String(PROTOCOL.into())) {
        return error_envelope("malformed_input");
    }
    let connector_version = match request
        .get("connector_schema_version")
        .and_then(Value::as_str)
    {
        Some(version) if version.len() <= MAX_STRING => version.to_string(),
        _ => return error_envelope("malformed_input"),
    };
    let entries = match request
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "classify_partition" => classify_request(&request, &connector_version),
        "diagnose_sources" => diagnose_request(&request, &connector_version),
        _ => return error_envelope("malformed_input"),
    };
    match entries {
        Ok(list) => serde_json::to_vec(&json!({
            "protocol": PROTOCOL,
            "status": "ok",
            "entries": list,
        }))
        .unwrap_or_else(|_| error_envelope("invalid_input")),
        Err(code) => error_envelope(code),
    }
}

fn error_envelope(code: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"protocol": PROTOCOL, "status": "error", "code": code}))
        .unwrap_or_default()
}

fn classify_request(request: &Value, connector_version: &str) -> Result<Vec<Value>, ProtocolError> {
    let read = |key: &str| -> Option<&str> { request.get(key).and_then(Value::as_str) };
    let (Some(name), Some(table), Some(source_kind), Some(m_text)) = (
        read("name"),
        read("table"),
        read("source_kind"),
        read("m_text"),
    ) else {
        return Err("malformed_input");
    };
    if [name, table, source_kind, m_text]
        .iter()
        .any(|text| text.len() > MAX_STRING)
    {
        return Err("input_limit");
    }
    Ok(vec![classify_partition(
        name,
        table,
        source_kind,
        m_text,
        connector_version,
    )])
}

fn diagnose_request(request: &Value, connector_version: &str) -> Result<Vec<Value>, ProtocolError> {
    let Some(root) = request.get("root").filter(|node| node.is_object()) else {
        return Err("malformed_input");
    };
    let mut node_count = 0usize;
    let mut entries = Vec::new();
    collect_entries(root, connector_version, 0, &mut node_count, &mut entries)?;
    Ok(entries)
}

fn collect_entries(
    node: &Value,
    connector_version: &str,
    depth: usize,
    node_count: &mut usize,
    entries: &mut Vec<Value>,
) -> Result<(), ProtocolError> {
    *node_count += 1;
    if *node_count > MAX_NODES || entries.len() > MAX_ENTRIES {
        return Err("input_limit");
    }
    if depth > MAX_NODE_DEPTH {
        return Err("input_limit");
    }
    let origin_tag = node.get("origin_tag").and_then(Value::as_str).unwrap_or("");
    let name = node.get("name").and_then(Value::as_str).unwrap_or("");
    let attributes = node.get("attributes").and_then(Value::as_object);
    if origin_tag == "partition" {
        let attribute = |key: &str| {
            attributes
                .and_then(|map| map.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
        };
        let m_text = attribute("source_expression");
        if m_text.len() > MAX_STRING {
            return Err("input_limit");
        }
        entries.push(classify_partition(
            name,
            attribute("table"),
            attribute("source_kind"),
            m_text,
            connector_version,
        ));
    } else if node.get("kind").and_then(Value::as_str) == Some("unknown")
        && matches!(
            origin_tag,
            "structured_data_source" | "provider_data_source" | "data_source"
        )
    {
        let kind = attributes
            .and_then(|map| map.get("kind"))
            .map(value_as_text)
            .unwrap_or_default();
        entries.push(data_source_block_entry(
            name,
            origin_tag,
            &kind,
            connector_version,
        ));
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_entries(child, connector_version, depth + 1, node_count, entries)?;
        }
    }
    Ok(())
}

fn value_as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

pub fn classify_partition(
    name: &str,
    table: &str,
    source_kind: &str,
    m_text: &str,
    connector_schema_version: &str,
) -> Value {
    let kind = source_kind.trim();
    let kind_lower = kind.to_lowercase();
    let chars: Vec<char> = m_text.chars().collect();
    let functions = if kind_lower == "m" {
        find_connection_functions(&chars)
    } else {
        Vec::new()
    };
    let external_kind =
        !kind.is_empty() && !NON_CONNECTION_PARTITION_KINDS.contains(&kind_lower.as_str());
    let requires_connection = external_kind || !functions.is_empty();
    let connector_id = if functions.is_empty() {
        None
    } else {
        canonical_connector_id(&functions, &chars)
    };
    let first_identity_fn = functions
        .iter()
        .find(|function| function.as_str() != "Value.NativeQuery")
        .cloned()
        .unwrap_or_default();
    let connection_ref = if first_identity_fn.is_empty() {
        Value::Null
    } else {
        safe_connection_ref(&first_identity_fn, &chars).unwrap_or(Value::Null)
    };
    let mut entry = Map::new();
    entry.insert("datasource".into(), json!(format!("{table}/{name}")));
    entry.insert("element".into(), json!("partition"));
    entry.insert("table".into(), json!(table));
    entry.insert("kind".into(), json!(kind));
    entry.insert("requires_connection".into(), json!(requires_connection));
    entry.insert(
        "connection_functions".into(),
        Value::Array(
            functions
                .iter()
                .map(|function| Value::String(function.clone()))
                .collect(),
        ),
    );
    entry.insert(
        "native_query".into(),
        json!(
            functions
                .iter()
                .any(|function| function == "Value.NativeQuery")
        ),
    );
    entry.insert("connection_ref".into(), connection_ref);
    for (key, value) in
        migration_fields(requires_connection, connector_id, connector_schema_version)
    {
        entry.insert(key.into(), value);
    }
    if requires_connection {
        entry.insert("status".into(), json!(STATUS_PENDING_CREDENTIALS));
        entry.insert("cause".into(), json!(CAUSE_CREDENTIALS_NOT_AVAILABLE));
    } else {
        entry.insert("status".into(), json!(STATUS_DECLARED));
        entry.insert("cause".into(), Value::Null);
    }
    Value::Object(entry)
}

fn data_source_block_entry(
    name: &str,
    origin_tag: &str,
    kind: &str,
    connector_schema_version: &str,
) -> Value {
    let mut entry = Map::new();
    entry.insert("datasource".into(), json!(name));
    entry.insert("element".into(), json!(origin_tag));
    entry.insert("table".into(), Value::Null);
    entry.insert("kind".into(), json!(kind));
    entry.insert("requires_connection".into(), json!(true));
    entry.insert("connection_functions".into(), Value::Array(Vec::new()));
    entry.insert("native_query".into(), json!(false));
    entry.insert("connection_ref".into(), Value::Null);
    entry.insert("status".into(), json!(STATUS_PENDING_CREDENTIALS));
    entry.insert("cause".into(), json!(CAUSE_CREDENTIALS_NOT_AVAILABLE));
    for (key, value) in migration_fields(true, None, connector_schema_version) {
        entry.insert(key.into(), value);
    }
    Value::Object(entry)
}

fn migration_fields(
    requires_connection: bool,
    connector_id: Option<&'static str>,
    connector_schema_version: &str,
) -> Vec<(&'static str, Value)> {
    if !requires_connection {
        return vec![
            ("connector_id", Value::Null),
            ("connector_contract_version", Value::Null),
            ("source_support", json!(SOURCE_SUPPORT_NOT_APPLICABLE)),
            ("connection_state", json!(CONNECTION_STATE_DECLARED)),
            ("manual_review_required", json!(false)),
            ("manual_review_cause", Value::Null),
        ];
    }
    if let Some(connector) = connector_id {
        return vec![
            ("connector_id", json!(connector)),
            (
                "connector_contract_version",
                json!(connector_schema_version),
            ),
            ("source_support", json!(SOURCE_SUPPORT_RECOGNIZED)),
            ("connection_state", json!(CONNECTION_STATE_PENDING)),
            ("manual_review_required", json!(true)),
            (
                "manual_review_cause",
                json!(CAUSE_CREDENTIALS_NOT_AVAILABLE),
            ),
        ];
    }
    vec![
        ("connector_id", Value::Null),
        ("connector_contract_version", Value::Null),
        ("source_support", json!(SOURCE_SUPPORT_UNSUPPORTED)),
        ("connection_state", json!(CONNECTION_STATE_UNSUPPORTED)),
        ("manual_review_required", json!(true)),
        ("manual_review_cause", json!(CAUSE_UNSUPPORTED_SOURCE_TYPE)),
    ]
}

fn find_connection_functions(text: &[char]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut functions = Vec::new();
    for call in scan_calls(text) {
        if seen.insert(call.function) {
            functions.push(call.function.to_string());
        }
    }
    functions
}

fn scan_calls(text: &[char]) -> Vec<Call> {
    let mut calls = Vec::new();
    let len = text.len();
    let mut index = 0;
    while index < len {
        let current = text[index];
        if current == '"' {
            if let Some(end) = string_literal_end(text, index) {
                index = end;
                continue;
            }
            index += 1;
            continue;
        }
        if current == '/' && index + 1 < len && (text[index + 1] == '/' || text[index + 1] == '*') {
            index = trivia_end(text, index);
            continue;
        }
        if let Some((function, call_end)) = match_call(text, index) {
            if call_admitted(text, index) {
                calls.push(Call {
                    function,
                    arg_position: call_end,
                });
            }
            index = call_end;
            continue;
        }
        index += 1;
    }
    calls
}

fn call_admitted(text: &[char], start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let previous = text[start - 1];
    let mut buffer = [0u8; 4];
    if IDENT_PREV.is_match(previous.encode_utf8(&mut buffer)) {
        return false;
    }
    if previous == '.' && !(start >= 2 && text[start - 2] == '.') {
        return false;
    }
    true
}

fn match_call(text: &[char], start: usize) -> Option<(&'static str, usize)> {
    let first = text[start];
    for function in CONNECTION_FUNCTIONS {
        let mut chars = function.chars();
        if chars.next() != Some(first) {
            continue;
        }
        let function_chars: Vec<char> = function.chars().collect();
        if text.len() - start < function_chars.len() {
            continue;
        }
        if text[start..start + function_chars.len()] != function_chars[..] {
            continue;
        }
        let after_name = trivia_end(text, start + function_chars.len());
        if text.get(after_name) == Some(&'(') {
            return Some((function, after_name + 1));
        }
    }
    None
}

fn trivia_end(text: &[char], start: usize) -> usize {
    let len = text.len();
    let mut index = start;
    while index < len {
        let current = text[index];
        if is_trivia_whitespace(current) {
            index += 1;
            continue;
        }
        if current == '/' && index + 1 < len && text[index + 1] == '/' {
            index = line_comment_end(text, index + 2);
            continue;
        }
        if current == '/' && index + 1 < len && text[index + 1] == '*' {
            index = block_comment_end(text, index + 2);
            continue;
        }
        break;
    }
    index
}

fn is_trivia_whitespace(current: char) -> bool {
    matches!(
        current,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '\u{0b}'
            | '\u{0c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{1f}'
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

fn line_comment_end(text: &[char], start: usize) -> usize {
    let mut index = start;
    while index < text.len()
        && !matches!(
            text[index],
            '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    {
        index += 1;
    }
    index
}

fn block_comment_end(text: &[char], start: usize) -> usize {
    let mut index = start;
    while index < text.len() {
        if text[index] == '*' && index + 1 < text.len() && text[index + 1] == '/' {
            return index + 2;
        }
        index += 1;
    }
    text.len()
}

fn string_literal_end(text: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < text.len() {
        if text[index] == '"' {
            if index + 1 < text.len() && text[index + 1] == '"' {
                index += 2;
                continue;
            }
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

fn first_string_literals(function: &str, text: &[char], count: usize) -> Vec<String> {
    let call = scan_calls(text)
        .into_iter()
        .find(|call| call.function == function);
    let mut position = match call {
        Some(call) => call.arg_position,
        None => return Vec::new(),
    };
    let mut literals = Vec::new();
    while literals.len() < count {
        let start = trivia_end(text, position);
        if text.get(start) != Some(&'"') {
            break;
        }
        let Some(end) = string_literal_end(text, start) else {
            break;
        };
        let decoded: String = text[start + 1..end - 1]
            .iter()
            .collect::<String>()
            .replace("\"\"", "\"");
        let separator_position = trivia_end(text, end);
        let Some(separator) = text.get(separator_position) else {
            break;
        };
        if separator != &',' && separator != &')' {
            break;
        }
        literals.push(decoded);
        if separator != &',' {
            break;
        }
        position = separator_position + 1;
    }
    literals
}

fn connection_ref(function: &str, text: &[char]) -> Option<Map<String, Value>> {
    if function == "Sql.Database" || function == "PostgreSQL.Database" {
        let args = first_string_literals(function, text, 2);
        let server = args.first()?;
        let mut reference = Map::new();
        reference.insert("server".into(), json!(server));
        if let Some(database) = args.get(1) {
            reference.insert("database".into(), json!(database));
        }
        return Some(reference);
    }
    let label = match function {
        "Web.Contents" | "WebAction.Request" | "SharePoint.Contents" | "SharePoint.Files" => "url",
        "File.Contents" => "path",
        _ => "ref",
    };
    let args = first_string_literals(function, text, 1);
    let value = args.first()?;
    let mut reference = Map::new();
    reference.insert(label.into(), json!(value));
    Some(reference)
}

fn safe_connection_ref(function: &str, text: &[char]) -> Option<Value> {
    let reference = connection_ref(function, text)?;
    let mut sanitized = Map::new();
    for (key, value) in &reference {
        let raw = value.as_str().unwrap_or_default();
        let candidate = if raw.contains("://") {
            sanitize_url_identity(raw)
        } else {
            raw.to_string()
        };
        if SENSITIVE_KEY.is_match(key) && !candidate.is_empty() {
            sanitized.insert(key.clone(), json!(REDACTED));
        } else {
            sanitized.insert(key.clone(), json!(sanitize_text(&candidate)));
        }
    }
    Some(Value::Object(sanitized))
}

fn connector_for_file_ref(text: &[char]) -> Option<&'static str> {
    let args = first_string_literals("File.Contents", text, 1);
    let path = args.first()?;
    let normalized: String = path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or_default();
    let suffix = match file_name.rsplit_once('.') {
        Some((stem, suffix)) if !stem.is_empty() && !suffix.is_empty() => suffix.to_lowercase(),
        _ => return None,
    };
    match suffix.as_str() {
        "csv" => Some("csv"),
        "parquet" => Some("parquet"),
        _ => None,
    }
}

fn canonical_connector_id(functions: &[String], text: &[char]) -> Option<&'static str> {
    for function in functions {
        match function.as_str() {
            "Sql.Database" | "Sql.Databases" => return Some("sqlserver"),
            "PostgreSQL.Database" => return Some("postgresql"),
            "Web.Contents" | "WebAction.Request" => return Some("http"),
            "File.Contents" => return connector_for_file_ref(text),
            _ => {}
        }
    }
    None
}

fn sanitize_text(text: &str) -> String {
    if text.is_empty() {
        return text.to_string();
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for regex in [
        &*QUOTED_ASSIGNMENT_D,
        &*QUOTED_ASSIGNMENT_S,
        &*CONNECTION_STRING,
        &*UNQUOTED_ASSIGNMENT,
        &*BEARER,
    ] {
        for captures in regex.captures_iter(text) {
            let value = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
            if !is_literal(value) {
                continue;
            }
            if let Some(span) = captures.get(1).map(|m| (m.start(), m.end())) {
                spans.push(span);
            }
        }
    }
    spans.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut accepted: Vec<(usize, usize)> = Vec::new();
    for span in spans {
        if let Some(last) = accepted.last()
            && span.0 < last.1
        {
            continue;
        }
        accepted.push(span);
    }
    let mut result = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in accepted {
        result.push_str(&text[cursor..start]);
        result.push_str(REDACTED);
        cursor = end;
    }
    result.push_str(&text[cursor..]);
    result
}

fn is_literal(value: &str) -> bool {
    let mut cleaned = value.trim();
    while let Some(rest) = cleaned.strip_prefix(['"', '\'']) {
        cleaned = rest;
    }
    while let Some(rest) = cleaned.strip_suffix(['"', '\'']) {
        cleaned = rest;
    }
    !cleaned.is_empty() && !PLACEHOLDER.is_match(cleaned)
}

fn sanitize_url_identity(url: &str) -> String {
    match split_url(url) {
        Err(SplitUrlError::InvalidIpv6) => REDACTED.to_string(),
        Ok(None) => url.to_string(),
        Ok(Some(parts)) => {
            let mut host = parts.hostname;
            if host.contains(':') {
                host = format!("[{host}]");
            }
            let netloc = match parts.port {
                Some(port) => format!("{host}:{port}"),
                None => host,
            };
            let query = filter_query(&parts.query);
            let mut rebuilt = format!("{}://{}{}", parts.scheme, netloc, parts.path);
            if !query.is_empty() {
                rebuilt.push('?');
                rebuilt.push_str(&query);
            }
            if !parts.fragment.is_empty() {
                rebuilt.push('#');
                rebuilt.push_str(&parts.fragment);
            }
            rebuilt
        }
    }
}

fn split_url(url: &str) -> Result<Option<UrlParts>, SplitUrlError> {
    let cleaned: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme = String::new();
    let mut rest = cleaned.as_str();
    if let Some(colon) = cleaned.find(':') {
        let candidate = &cleaned[..colon];
        if is_valid_scheme(candidate) {
            scheme = candidate.to_lowercase();
            rest = &cleaned[colon + 1..];
        }
    }
    if !rest.starts_with("//") {
        return Ok(None);
    }
    let after_slashes = &rest[2..];
    let netloc_end = after_slashes
        .find(['/', '?', '#'])
        .unwrap_or(after_slashes.len());
    let netloc = &after_slashes[..netloc_end];
    let remainder = &after_slashes[netloc_end..];
    let has_open = netloc.contains('[');
    let has_close = netloc.contains(']');
    if has_open != has_close {
        return Err(SplitUrlError::InvalidIpv6);
    }
    let (path_query, fragment) = match remainder.split_once('#') {
        Some((before, after)) => (before, after.to_string()),
        None => (remainder, String::new()),
    };
    let (path, query) = match path_query.split_once('?') {
        Some((before, after)) => (before.to_string(), after.to_string()),
        None => (path_query.to_string(), String::new()),
    };
    let hostinfo = match netloc.rsplit_once('@') {
        Some((_, after)) => after,
        None => netloc,
    };
    let (raw_host, raw_port) = if hostinfo.contains('[') {
        let (_, bracketed) = hostinfo.split_once('[').unwrap();
        match bracketed.split_once(']') {
            Some((host, port)) => (host, Some(port.to_string())),
            None => (bracketed, None),
        }
    } else {
        match hostinfo.split_once(':') {
            Some((host, port)) => (host, Some(port.to_string())),
            None => (hostinfo, None),
        }
    };
    let hostname = dataviz_pycompat::py_lower(raw_host);
    let port = raw_port.and_then(|port| parse_port(&port));
    Ok(Some(UrlParts {
        scheme,
        hostname,
        port,
        path,
        query,
        fragment,
    }))
}

fn is_valid_scheme(candidate: &str) -> bool {
    let mut chars = candidate.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
}

fn parse_port(raw: &str) -> Option<u16> {
    let digits = raw
        .strip_prefix(':')
        .or_else(|| raw.strip_prefix('/'))
        .unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits
        .parse::<u16>()
        .ok()
        .filter(|port| (1..=65535).contains(port))
}

fn filter_query(query: &str) -> String {
    let kept: Vec<(String, String)> = parse_qsl(query)
        .into_iter()
        .filter(|(key, _)| !SENSITIVE_QUERY_KEYS.contains(&key.to_lowercase().as_str()))
        .collect();
    let encoded: Vec<String> = kept
        .iter()
        .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
        .collect();
    encoded.join("&")
}

fn parse_qsl(query: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for term in query.split('&') {
        if term.is_empty() {
            continue;
        }
        let (name, value) = match term.split_once('=') {
            Some((name, value)) => (name, value),
            None => (term, ""),
        };
        pairs.push((unquote_plus(name), unquote_plus(value)));
    }
    pairs
}

fn unquote_plus(text: &str) -> String {
    let mut bytes: Vec<u8> = Vec::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let current = chars[index];
        if current == '+' {
            bytes.push(b' ');
            index += 1;
            continue;
        }
        if current == '%'
            && index + 2 < chars.len()
            && chars[index + 1].is_ascii_hexdigit()
            && chars[index + 2].is_ascii_hexdigit()
        {
            let high = chars[index + 1].to_digit(16).unwrap() as u8;
            let low = chars[index + 2].to_digit(16).unwrap() as u8;
            bytes.push(high * 16 + low);
            index += 3;
            continue;
        }
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(current.encode_utf8(&mut buffer).as_bytes());
        index += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn quote_plus(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let c = *byte;
        if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'~') {
            encoded.push(c as char);
        } else if c == b' ' {
            encoded.push('+');
        } else {
            encoded.push_str(&format!("%{c:02X}"));
        }
    }
    encoded
}
