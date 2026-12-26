use dataviz_pycompat::strip as py_trim;

use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::net::Ipv6Addr;

pub const PROTOCOL: &str = "dataviz.service_connector_credentials.v1";
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 1_000_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;
pub const MAX_ITEMS: usize = 16_384;

pub const MULTI_SECRET_UNSUPPORTED: &str = "CONNECTOR_MULTI_SECRET_UNSUPPORTED";

const MULTI_SECRET_SOURCES: [&str; 2] = ["trello", "datadog"];
const AAD_VERSION: &str = "connector-credentials/v1";
const NONCE_BYTES: usize = 12;
const MASTER_KEY_ENV_VAR: &str = "DATAVIZ_CONNECTOR_CREDENTIALS_KEY";
const MAX_TTL_SECONDS: i64 = 31_536_000;

const SECRET_KEYS: [&str; 6] = [
    "base_url",
    "allowed_principals",
    "scope",
    "ttl_seconds",
    "auth_kind",
    "token",
];

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn value_error(message: &str) -> Value {
    envelope(
        "value_error",
        json!({
            "error_class": "ValueError",
            "message": message,
        }),
    )
}

fn sanitized_error(status_code: u16, error_code: &str, message: &str) -> Value {
    envelope(
        "sanitized_service_error",
        json!({
            "error_class": "SanitizedServiceError",
            "status_code": status_code,
            "error_code": error_code,
            "message": message,
        }),
    )
}

fn credential_decryption_error() -> Value {
    envelope(
        "credential_decryption_error",
        json!({
            "error_class": "CredentialDecryptionError",
        }),
    )
}

fn validation_error(errors: Vec<Value>) -> Value {
    envelope(
        "validation_error",
        json!({
            "error_class": "ValidationError",
            "errors": errors,
        }),
    )
}

fn validation_item(err_type: &str, loc: Vec<Value>, msg: &str) -> Value {
    json!({
        "type": err_type,
        "loc": loc,
        "msg": msg,
    })
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn req_i64(obj: &Map<String, Value>, key: &str) -> Result<i64, &'static str> {
    obj.get(key).and_then(Value::as_i64).ok_or("bad_int_field")
}

fn req_any<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Value, &'static str> {
    obj.get(key).ok_or("missing_field")
}

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(items) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("bad_string_item");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

struct SplitOrigin {
    scheme: String,
    hostname: Option<String>,
    has_username: bool,
    has_password: bool,
    has_query: bool,
    has_fragment: bool,
    port: Option<u16>,
}

fn is_scheme_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
}

fn parse_port(port_str: &str) -> Result<Option<u16>, ()> {
    if port_str.is_empty() {
        return Ok(None);
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    port_str.parse::<u16>().map(Some).map_err(|_| ())
}

fn expands_to_url_delimiter(c: char) -> bool {
    matches!(
        c,
        '\u{2047}'
            ..='\u{2049}'
                | '\u{2100}'
                | '\u{2101}'
                | '\u{2105}'
                | '\u{2106}'
                | '\u{2a74}'
                | '\u{fe13}'
                | '\u{fe16}'
                | '\u{fe55}'
                | '\u{fe56}'
                | '\u{fe5f}'
                | '\u{fe6b}'
                | '\u{ff03}'
                | '\u{ff0f}'
                | '\u{ff1a}'
                | '\u{ff1f}'
                | '\u{ff20}'
    )
}

fn is_bracketed_address(host: &str) -> bool {
    if let Some(future) = host.strip_prefix(['v', 'V']) {
        return future.split_once('.').is_some_and(|(version, address)| {
            !version.is_empty()
                && version.bytes().all(|b| b.is_ascii_hexdigit())
                && !address.is_empty()
        });
    }
    let (address, zone) = match host.split_once('%') {
        Some((address, zone)) => (address, Some(zone)),
        None => (host, None),
    };
    address.parse::<Ipv6Addr>().is_ok()
        && zone.is_none_or(|zone| !zone.is_empty() && !zone.contains('%'))
}

fn lower_host(host: &str) -> String {
    match host.split_once('%') {
        Some((name, zone)) => format!("{}%{zone}", name.to_lowercase()),
        None => host.to_lowercase(),
    }
}

fn split_url(raw: &str) -> Result<SplitOrigin, ()> {
    let trimmed = raw.trim_matches(|c: char| c <= ' ');
    let cleaned: String = trimmed
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();

    let mut scheme = String::new();
    let mut rest = cleaned.as_str();
    if let Some(colon) = cleaned.find(':') {
        let candidate = &cleaned[..colon];
        let bytes = candidate.as_bytes();
        if let Some((&first, tail)) = bytes.split_first()
            && first.is_ascii_alphabetic()
            && tail.iter().all(|&b| is_scheme_char(b))
        {
            scheme = candidate.to_ascii_lowercase();
            rest = &cleaned[colon + 1..];
        }
    }

    let (authority, tail) =
        if let Some(after_slashes) = rest.strip_prefix('/').and_then(|s| s.strip_prefix('/')) {
            let end = after_slashes
                .find(['/', '?', '#'])
                .unwrap_or(after_slashes.len());
            (Some(&after_slashes[..end]), &after_slashes[end..])
        } else {
            (None, rest)
        };

    let (before_frag, has_fragment) = if let Some((left, frag)) = tail.split_once('#') {
        (left, !frag.is_empty())
    } else {
        (tail, false)
    };
    let has_query = if let Some((_, query)) = before_frag.split_once('?') {
        !query.is_empty()
    } else {
        false
    };

    let mut hostname: Option<String> = None;
    let mut has_username = false;
    let mut has_password = false;
    let mut port: Option<u16> = None;

    if let Some(auth) = authority {
        if auth.chars().any(expands_to_url_delimiter) {
            return Err(());
        }
        let hostport = if let Some((userinfo, hp)) = auth.rsplit_once('@') {
            if let Some((user, pass)) = userinfo.split_once(':') {
                has_username = !user.is_empty();
                has_password = !pass.is_empty();
            } else {
                has_username = !userinfo.is_empty();
            }
            hp
        } else {
            auth
        };

        if let Some(after_open) = hostport.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                return Err(());
            };
            let inside = &after_open[..close_idx];
            if !is_bracketed_address(inside) {
                return Err(());
            }
            hostname = Some(lower_host(inside));
            let after_close = &after_open[close_idx + 1..];
            if let Some(port_str) = after_close.strip_prefix(':') {
                port = parse_port(port_str)?;
            } else if !after_close.is_empty() {
                return Err(());
            }
        } else if hostport.contains(['[', ']']) {
            return Err(());
        } else if let Some((host, port_str)) = hostport.split_once(':') {
            if !host.is_empty() {
                hostname = Some(lower_host(host));
            }
            port = parse_port(port_str)?;
        } else if !hostport.is_empty() {
            hostname = Some(lower_host(hostport));
        }
    }

    Ok(SplitOrigin {
        scheme,
        hostname,
        has_username,
        has_password,
        has_query,
        has_fragment,
        port,
    })
}

fn validate_https_origin(raw: &str) -> Result<String, &'static str> {
    let Ok(parsed) = split_url(raw) else {
        return Err("base URL must be an explicitly allowed HTTPS origin");
    };
    if parsed.scheme != "https"
        || parsed.has_username
        || parsed.has_password
        || parsed.has_query
        || parsed.has_fragment
        || !matches!(parsed.port, None | Some(443))
    {
        return Err("base URL must be an explicitly allowed HTTPS origin");
    }
    let Some(hostname) = parsed.hostname else {
        return Err("base URL must be an explicitly allowed HTTPS origin");
    };
    if hostname.is_empty() {
        return Err("base URL must be an explicitly allowed HTTPS origin");
    }
    Ok(hostname)
}

fn validate_secret_value(payload: &Value) -> Value {
    let Some(obj) = payload.as_object() else {
        return validation_error(vec![validation_item(
            "dict_type",
            vec![],
            "Input should be a valid dictionary or instance of ConnectorCredentialSecret",
        )]);
    };

    let mut errors: Vec<Value> = Vec::new();
    for key in obj.keys() {
        if !SECRET_KEYS.contains(&key.as_str()) {
            errors.push(validation_item(
                "extra_forbidden",
                vec![json!(key)],
                "Extra inputs are not permitted",
            ));
        }
    }
    for key in SECRET_KEYS {
        if !obj.contains_key(key) {
            errors.push(validation_item(
                "missing",
                vec![json!(key)],
                "Field required",
            ));
        }
    }

    let mut out_base_url: Option<String> = None;
    let mut out_hostname: Option<String> = None;
    if let Some(val) = obj.get("base_url") {
        match val.as_str() {
            None => errors.push(validation_item(
                "string_type",
                vec![json!("base_url")],
                "Input should be a valid string",
            )),
            Some(s) => {
                let len = s.chars().count();
                if len < 1 {
                    errors.push(validation_item(
                        "string_too_short",
                        vec![json!("base_url")],
                        "String should have at least 1 character",
                    ));
                } else if len > 2048 {
                    errors.push(validation_item(
                        "string_too_long",
                        vec![json!("base_url")],
                        "String should have at most 2048 characters",
                    ));
                } else {
                    match validate_https_origin(s) {
                        Ok(host) => {
                            out_base_url = Some(s.to_owned());
                            out_hostname = Some(host);
                        }
                        Err(msg) => errors.push(validation_item(
                            "value_error",
                            vec![json!("base_url")],
                            msg,
                        )),
                    }
                }
            }
        }
    }

    let mut out_principals: Option<Vec<String>> = None;
    if let Some(val) = obj.get("allowed_principals") {
        match val.as_array() {
            None => errors.push(validation_item(
                "tuple_type",
                vec![json!("allowed_principals")],
                "Input should be a valid tuple",
            )),
            Some(items) => {
                if items.is_empty() {
                    errors.push(validation_item(
                        "too_short",
                        vec![json!("allowed_principals")],
                        "Tuple should have at least 1 item after validation, not 0",
                    ));
                } else if items.len() > 100 {
                    errors.push(validation_item(
                        "too_long",
                        vec![json!("allowed_principals")],
                        "Tuple should have at most 100 items after validation",
                    ));
                } else {
                    let mut collected = Vec::with_capacity(items.len());
                    let mut all_strings = true;
                    for (idx, item) in items.iter().enumerate() {
                        if let Some(s) = item.as_str() {
                            collected.push(s.to_owned());
                        } else {
                            all_strings = false;
                            errors.push(validation_item(
                                "string_type",
                                vec![json!("allowed_principals"), json!(idx)],
                                "Input should be a valid string",
                            ));
                        }
                    }
                    if all_strings {
                        if collected.iter().any(|p| p.is_empty() || p != py_trim(p)) {
                            errors.push(validation_item(
                                "value_error",
                                vec![json!("allowed_principals")],
                                "allowed_principals must be non-blank identifiers",
                            ));
                        } else {
                            out_principals = Some(collected);
                        }
                    }
                }
            }
        }
    }

    let mut out_scope: Option<String> = None;
    if let Some(val) = obj.get("scope") {
        match val.as_str() {
            None => errors.push(validation_item(
                "string_type",
                vec![json!("scope")],
                "Input should be a valid string",
            )),
            Some(s) => {
                let len = s.chars().count();
                if len < 1 {
                    errors.push(validation_item(
                        "string_too_short",
                        vec![json!("scope")],
                        "String should have at least 1 character",
                    ));
                } else if len > 200 {
                    errors.push(validation_item(
                        "string_too_long",
                        vec![json!("scope")],
                        "String should have at most 200 characters",
                    ));
                } else {
                    out_scope = Some(s.to_owned());
                }
            }
        }
    }

    let mut out_ttl: Option<i64> = None;
    if let Some(val) = obj.get("ttl_seconds") {
        match val.as_i64() {
            None => errors.push(validation_item(
                "int_type",
                vec![json!("ttl_seconds")],
                "Input should be a valid integer",
            )),
            Some(v) => {
                if v < 1 {
                    errors.push(validation_item(
                        "greater_than_equal",
                        vec![json!("ttl_seconds")],
                        "Input should be greater than or equal to 1",
                    ));
                } else if v > MAX_TTL_SECONDS {
                    errors.push(validation_item(
                        "less_than_equal",
                        vec![json!("ttl_seconds")],
                        "Input should be less than or equal to 31536000",
                    ));
                } else {
                    out_ttl = Some(v);
                }
            }
        }
    }

    let mut out_auth_kind: Option<String> = None;
    if let Some(val) = obj.get("auth_kind") {
        if val.as_str() == Some("token_ref") {
            out_auth_kind = Some("token_ref".to_owned());
        } else {
            errors.push(validation_item(
                "literal_error",
                vec![json!("auth_kind")],
                "Input should be 'token_ref'",
            ));
        }
    }

    let mut out_token: Option<String> = None;
    if let Some(val) = obj.get("token") {
        match val.as_str() {
            None => errors.push(validation_item(
                "string_type",
                vec![json!("token")],
                "Input should be a valid string",
            )),
            Some(s) => {
                let len = s.chars().count();
                if len < 1 {
                    errors.push(validation_item(
                        "string_too_short",
                        vec![json!("token")],
                        "String should have at least 1 character",
                    ));
                } else if len > 4096 {
                    errors.push(validation_item(
                        "string_too_long",
                        vec![json!("token")],
                        "String should have at most 4096 characters",
                    ));
                } else if s != py_trim(s) || s.contains('\r') || s.contains('\n') {
                    errors.push(validation_item(
                        "value_error",
                        vec![json!("token")],
                        "token must be header-safe and non-blank",
                    ));
                } else {
                    out_token = Some(s.to_owned());
                }
            }
        }
    }

    if !errors.is_empty() {
        return validation_error(errors);
    }

    envelope(
        "ok",
        json!({
            "result": {
                "base_url": out_base_url.expect("validated base_url"),
                "allowed_principals": out_principals.expect("validated allowed_principals"),
                "scope": out_scope.expect("validated scope"),
                "ttl_seconds": out_ttl.expect("validated ttl_seconds"),
                "auth_kind": out_auth_kind.expect("validated auth_kind"),
                "token": out_token.expect("validated token"),
                "hostname": out_hostname.expect("validated hostname"),
            }
        }),
    )
}

fn op_validate_secret(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "payload"])?;
    let payload = req_any(obj, "payload")?;
    Ok(validate_secret_value(payload))
}

fn op_validate_secret_json(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "raw_json"])?;
    let raw_json = req_str(obj, "raw_json", MAX_STRING)?;
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    match dataviz_json::parse(raw_json.as_bytes(), &limits) {
        Ok(parsed) => Ok(validate_secret_value(&parsed)),
        Err(_) => Ok(validation_error(vec![validation_item(
            "json_invalid",
            vec![],
            "Invalid JSON",
        )])),
    }
}

fn is_b64_data_byte(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/')
}

fn validate_base64_32_bytes(raw: &str) -> Result<usize, String> {
    if !raw.is_ascii() {
        return Err(format!(
            "{MASTER_KEY_ENV_VAR} must be base64-encoded 32 bytes"
        ));
    }
    let bytes = raw.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(format!(
            "{MASTER_KEY_ENV_VAR} must be base64-encoded 32 bytes"
        ));
    }
    if bytes.is_empty() {
        return Err(format!(
            "{MASTER_KEY_ENV_VAR} must decode to exactly 32 bytes"
        ));
    }
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let data_len = bytes.len() - pad;
    if !bytes[..data_len].iter().all(|&b| is_b64_data_byte(b)) {
        return Err(format!(
            "{MASTER_KEY_ENV_VAR} must be base64-encoded 32 bytes"
        ));
    }
    let decoded_len = (bytes.len() / 4) * 3 - pad;
    if decoded_len != 32 {
        return Err(format!(
            "{MASTER_KEY_ENV_VAR} must decode to exactly 32 bytes"
        ));
    }
    Ok(decoded_len)
}

fn op_validate_base64_key(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "raw"])?;
    let raw = req_str(obj, "raw", MAX_STRING)?;
    match validate_base64_32_bytes(raw) {
        Ok(decoded_len) => Ok(envelope(
            "ok",
            json!({"result": {"valid": true, "decoded_len": decoded_len}}),
        )),
        Err(msg) => Ok(value_error(&msg)),
    }
}

fn op_validate_cipher_keys(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "keys", "active_key_id"])?;
    let Some(keys_arr) = obj.get("keys").and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if keys_arr.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let active_key_id = obj.get("active_key_id").and_then(Value::as_str);

    if keys_arr.is_empty() {
        return Ok(value_error("active key id must be present in the key set"));
    }

    let mut pairs: Vec<(Option<String>, i64)> = Vec::with_capacity(keys_arr.len());
    let mut found_active = false;
    for entry in keys_arr {
        let Some(pair) = entry.as_array() else {
            return Err("bad_key_entry");
        };
        if pair.len() != 2 {
            return Err("bad_key_entry");
        }
        let key_id = match &pair[0] {
            Value::Null => None,
            Value::String(s) => {
                if s.len() > MAX_STRING {
                    return Err("string_budget");
                }
                if Some(s.as_str()) == active_key_id {
                    found_active = true;
                }
                Some(s.clone())
            }
            _ => return Err("bad_key_id"),
        };
        let Some(key_len) = pair[1].as_i64() else {
            return Err("bad_key_len");
        };
        pairs.push((key_id, key_len));
    }

    if active_key_id.is_none() || !found_active {
        return Ok(value_error("active key id must be present in the key set"));
    }

    for (key_id, key_len) in pairs {
        match key_id {
            Some(id) if !id.is_empty() && key_len == 32 => {}
            _ => {
                return Ok(value_error(
                    "master keys must be exactly 32 bytes with a non-empty id",
                ));
            }
        }
    }

    Ok(envelope("ok", json!({"result": {"valid": true}})))
}

fn check_scope_id(value: &Value, label: &str) -> Result<String, String> {
    let Some(s) = value.as_str() else {
        return Err(format!(
            "{label} must be a non-blank identifier of at most 200 characters"
        ));
    };
    let char_len = s.chars().count();
    if !(1..=200).contains(&char_len) || s != py_trim(s) {
        return Err(format!(
            "{label} must be a non-blank identifier of at most 200 characters"
        ));
    }
    Ok(s.to_owned())
}

fn format_aad(tenant_id: &str, source_id: &str) -> String {
    format!("{AAD_VERSION}:{tenant_id}:{source_id}")
}

fn op_build_aad(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "tenant_id", "source_id"])?;
    let tenant_id = req_str(obj, "tenant_id", MAX_STRING)?;
    let source_id = req_str(obj, "source_id", MAX_STRING)?;
    Ok(envelope(
        "ok",
        json!({"result": {"aad": format_aad(tenant_id, source_id)}}),
    ))
}

fn op_validate_decrypt_envelope(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "tenant_id",
            "source_id",
            "key_id",
            "known_key_ids",
            "blob_is_bytes",
            "blob_len",
        ],
    )?;
    let tenant_id = req_str(obj, "tenant_id", MAX_STRING)?;
    let source_id = req_str(obj, "source_id", MAX_STRING)?;
    let key_id = req_str(obj, "key_id", MAX_STRING)?;
    let known_key_ids = req_str_list(obj, "known_key_ids")?;
    let blob_is_bytes = req_bool(obj, "blob_is_bytes")?;
    let blob_len = req_i64(obj, "blob_len")?;

    if !known_key_ids.iter().any(|k| k == key_id)
        || !blob_is_bytes
        || blob_len <= NONCE_BYTES as i64
    {
        return Ok(credential_decryption_error());
    }

    Ok(envelope(
        "ok",
        json!({
            "result": {
                "aad": format_aad(tenant_id, source_id),
                "nonce_bytes": NONCE_BYTES,
            }
        }),
    ))
}

fn op_prepare_save(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "has_cipher",
            "tenant_id",
            "project_id",
            "source_id",
        ],
    )?;
    let has_cipher = req_bool(obj, "has_cipher")?;
    if !has_cipher {
        return Ok(sanitized_error(
            503,
            "CONNECTOR_CREDENTIALS_KEY_MISSING",
            "Connector credential encryption is not configured.",
        ));
    }
    let tenant_id = req_str(obj, "tenant_id", MAX_STRING)?;
    let project_id = req_any(obj, "project_id")?;
    let source_id = req_any(obj, "source_id")?;
    if let Err(msg) = check_scope_id(project_id, "project_id") {
        return Ok(value_error(&msg));
    }
    let valid_source_id = match check_scope_id(source_id, "source_id") {
        Ok(s) => s,
        Err(msg) => return Ok(value_error(&msg)),
    };
    if MULTI_SECRET_SOURCES.contains(&valid_source_id.as_str()) {
        return Ok(sanitized_error(
            400,
            MULTI_SECRET_UNSUPPORTED,
            &format!(
                "The {valid_source_id} connector needs more than one secret, and multi-secret connector authentication is not supported yet."
            ),
        ));
    }
    Ok(envelope(
        "ok",
        json!({"result": {"aad": format_aad(tenant_id, &valid_source_id)}}),
    ))
}

fn op_prepare_resolve(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "has_cipher",
            "has_record",
            "tenant_id",
            "source_id",
            "key_id",
            "known_key_ids",
            "blob_is_bytes",
            "blob_len",
        ],
    )?;
    let has_cipher = req_bool(obj, "has_cipher")?;
    let has_record = req_bool(obj, "has_record")?;
    if !has_cipher || !has_record {
        return Ok(sanitized_error(
            409,
            "REFRESH_CONNECTOR_UNRESOLVED",
            "Enterprise source credentials are not resolvable yet.",
        ));
    }
    let tenant_id = req_str(obj, "tenant_id", MAX_STRING)?;
    let source_id = req_str(obj, "source_id", MAX_STRING)?;
    let key_id = req_str(obj, "key_id", MAX_STRING)?;
    let known_key_ids = req_str_list(obj, "known_key_ids")?;
    let blob_is_bytes = req_bool(obj, "blob_is_bytes")?;
    let blob_len = req_i64(obj, "blob_len")?;

    if !known_key_ids.iter().any(|k| k == key_id)
        || !blob_is_bytes
        || blob_len <= NONCE_BYTES as i64
    {
        return Ok(credential_decryption_error());
    }

    Ok(envelope(
        "ok",
        json!({
            "result": {
                "aad": format_aad(tenant_id, source_id),
                "nonce_bytes": NONCE_BYTES,
            }
        }),
    ))
}

fn op_next_binding_generation(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(obj, &["protocol", "op", "current_generation"])?;
    let Some(current) = req_any(obj, "current_generation")?
        .as_i64()
        .filter(|generation| *generation >= 0)
    else {
        return Ok(value_error(
            "binding generation must be a non-negative integer",
        ));
    };
    let Some(next) = current.checked_add(1) else {
        return Ok(value_error("binding generation overflow"));
    };
    Ok(envelope("ok", json!({"result": {"generation": next}})))
}

fn op_validate_binding_commit(obj: &Map<String, Value>) -> Result<Value, &'static str> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "expected_generation",
            "current_generation",
            "credential_present",
            "allowed_principals",
            "document_readers",
        ],
    )?;
    let expected = req_any(obj, "expected_generation")?.as_i64();
    let current = req_any(obj, "current_generation")?.as_i64();
    let credential_present = req_bool(obj, "credential_present")?;
    let allowed_principals = match req_any(obj, "allowed_principals")? {
        Value::Null => None,
        Value::Array(_) => Some(req_str_list(obj, "allowed_principals")?),
        _ => return Err("bad_array_field"),
    };
    let Some(doc_reader_lists) = obj.get("document_readers").and_then(Value::as_array) else {
        return Err("bad_array_field");
    };
    if doc_reader_lists.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut parsed_readers: Vec<Vec<&str>> = Vec::with_capacity(doc_reader_lists.len());
    for entry in doc_reader_lists {
        let Some(items) = entry.as_array() else {
            return Err("bad_array_item");
        };
        if items.len() > MAX_ITEMS {
            return Err("item_budget");
        }
        let mut readers = Vec::with_capacity(items.len());
        for reader in items {
            let Some(name) = reader.as_str() else {
                return Err("bad_string_item");
            };
            if name.len() > MAX_STRING {
                return Err("string_budget");
            }
            readers.push(name);
        }
        parsed_readers.push(readers);
    }

    let Some(expected) = expected.filter(|generation| *generation >= 1) else {
        return Ok(value_error(
            "expected binding generation must be a positive integer",
        ));
    };
    let Some(current) = current.filter(|generation| *generation >= 0) else {
        return Ok(value_error(
            "current binding generation must be a non-negative integer",
        ));
    };
    if !credential_present || expected != current {
        return Ok(sanitized_error(
            409,
            "CONNECTOR_BINDING_STALE",
            "Connector credential binding generation is stale or revoked.",
        ));
    }
    if let Some(allowed) = allowed_principals {
        let allowed_set: BTreeSet<&str> = allowed.iter().map(String::as_str).collect();
        for readers in &parsed_readers {
            if readers.iter().any(|reader| !allowed_set.contains(reader)) {
                return Ok(sanitized_error(
                    409,
                    "CONNECTOR_BINDING_STALE",
                    "Document readers exceed the current connector reader ACL.",
                ));
            }
        }
    }
    Ok(envelope(
        "ok",
        json!({"result": {"valid": true, "generation": current}}),
    ))
}

fn dispatch(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let parsed = dataviz_json::parse(input, &limits)?;
    let Some(obj) = parsed.as_object() else {
        return Err("bad_request_type");
    };
    if req_str(obj, "protocol", 64)? != PROTOCOL {
        return Err("bad_protocol");
    }
    match req_str(obj, "op", 64)? {
        "validate_secret" => op_validate_secret(obj),
        "validate_secret_json" => op_validate_secret_json(obj),
        "validate_base64_key" => op_validate_base64_key(obj),
        "validate_cipher_keys" => op_validate_cipher_keys(obj),
        "build_aad" => op_build_aad(obj),
        "validate_decrypt_envelope" => op_validate_decrypt_envelope(obj),
        "prepare_save" => op_prepare_save(obj),
        "prepare_resolve" => op_prepare_resolve(obj),
        "next_binding_generation" => op_next_binding_generation(obj),
        "validate_binding_commit" => op_validate_binding_commit(obj),
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_OUTPUT_BYTES => bytes,
        _ => serde_json::to_vec(&envelope("rejected", json!({"reason": "output_budget"})))
            .expect("static rejection response serializes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn https_url(host: &str) -> String {
        ["https:", "/", "/", host].concat()
    }

    fn http_url(host: &str) -> String {
        ["http:", "/", "/", host].concat()
    }

    fn run_val(v: Value) -> Value {
        let bytes = serde_json::to_vec(&v).expect("request serializes");
        let out = run(&bytes);
        serde_json::from_slice(&out).expect("response parses")
    }

    #[test]
    fn validates_secret_origin_principals_ttl_and_token() {
        let valid = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": {
                "base_url": format!("{}:443/api", https_url("Source.Example")),
                "allowed_principals": ["alice"],
                "scope": "OPS",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "synthetic-token",
            }
        }));
        assert_eq!(valid["status"], "ok");
        assert_eq!(valid["result"]["hostname"], "source.example");

        let bad_http = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": {
                "base_url": http_url("source.example"),
                "allowed_principals": ["alice"],
                "scope": "OPS",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "synthetic-token",
            }
        }));
        assert_eq!(bad_http["status"], "validation_error");

        let bad_userinfo = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": {
                "base_url": https_url("user@source.example"),
                "allowed_principals": ["alice"],
                "scope": "OPS",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "synthetic-token",
            }
        }));
        assert_eq!(bad_userinfo["status"], "validation_error");

        let bad_port = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": {
                "base_url": format!("{}:8443", https_url("source.example")),
                "allowed_principals": ["alice"],
                "scope": "OPS",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "synthetic-token",
            }
        }));
        assert_eq!(bad_port["status"], "validation_error");

        let bad_token = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_secret",
            "payload": {
                "base_url": https_url("source.example"),
                "allowed_principals": ["alice"],
                "scope": "OPS",
                "ttl_seconds": 300,
                "auth_kind": "token_ref",
                "token": "line\nbreak",
            }
        }));
        assert_eq!(bad_token["status"], "validation_error");
    }

    #[test]
    fn origin_hosts_follow_url_syntax() {
        for host in [
            "[zz]",
            "[]",
            "[::1]x",
            "[::1%]",
            "[::1%a%b]",
            "[1.2.3.4]",
            "[v1]",
            "[vz.a]",
            "x[::1]",
            "a]b.example",
            "a[b.example",
            "a\u{ff0f}b.example",
            "a\u{2100}b.example",
            "a.example\u{ff1a}443",
        ] {
            assert!(validate_https_origin(&https_url(host)).is_err(), "{host}");
        }
        for (host, expected) in [
            ("[::1]:443", "::1"),
            ("[FE80::1%Eth0]", "fe80::1%Eth0"),
            ("[::ffff:1.2.3.4]", "::ffff:1.2.3.4"),
            ("[V1.A]", "v1.a"),
            ("\u{c1}.Example", "\u{e1}.example"),
        ] {
            assert_eq!(
                validate_https_origin(&https_url(host)).as_deref(),
                Ok(expected)
            );
        }
    }

    #[test]
    fn generations_must_be_integers() {
        for bad in [json!(true), json!(1.0), json!(null), json!("1"), json!(-1)] {
            let next = run_val(json!({
                "protocol": PROTOCOL,
                "op": "next_binding_generation",
                "current_generation": bad,
            }));
            assert_eq!(
                next["message"],
                "binding generation must be a non-negative integer"
            );
            for (expected, current, message) in [
                (
                    bad.clone(),
                    json!(1),
                    "expected binding generation must be a positive integer",
                ),
                (
                    json!(1),
                    bad.clone(),
                    "current binding generation must be a non-negative integer",
                ),
            ] {
                let commit = run_val(json!({
                    "protocol": PROTOCOL,
                    "op": "validate_binding_commit",
                    "expected_generation": expected,
                    "current_generation": current,
                    "credential_present": true,
                    "allowed_principals": null,
                    "document_readers": [],
                }));
                assert_eq!(commit["message"], message);
            }
        }
    }

    #[test]
    fn validates_base64_and_cipher_keys() {
        let valid_b64 = format!("{}=", "A".repeat(43));
        let ok = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_base64_key",
            "raw": valid_b64,
        }));
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["result"]["decoded_len"], 32);

        let short_b64 = format!("{}==", "A".repeat(22));
        let err_len = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_base64_key",
            "raw": short_b64,
        }));
        assert_eq!(err_len["status"], "value_error");
        assert_eq!(
            err_len["message"],
            "DATAVIZ_CONNECTOR_CREDENTIALS_KEY must decode to exactly 32 bytes"
        );

        let bad_b64 = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_base64_key",
            "raw": "not-base64!!",
        }));
        assert_eq!(bad_b64["status"], "value_error");
        assert_eq!(
            bad_b64["message"],
            "DATAVIZ_CONNECTOR_CREDENTIALS_KEY must be base64-encoded 32 bytes"
        );

        let bad_keys = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_cipher_keys",
            "keys": [["primary", 16]],
            "active_key_id": "primary",
        }));
        assert_eq!(bad_keys["status"], "value_error");
        assert_eq!(
            bad_keys["message"],
            "master keys must be exactly 32 bytes with a non-empty id"
        );
    }

    #[test]
    fn rejects_duplicate_keys_and_trailing_tokens() {
        let dup = br#"{"protocol":"dataviz.service_connector_credentials.v1","protocol":"dataviz.service_connector_credentials.v1","op":"build_aad","tenant_id":"t","source_id":"s"}"#;
        let out: Value = serde_json::from_slice(&run(dup)).expect("response parses");
        assert_eq!(out["status"], "rejected");
        assert_eq!(out["reason"], "json_duplicate_key");

        let trailing = br#"{"protocol":"dataviz.service_connector_credentials.v1","op":"build_aad","tenant_id":"t","source_id":"s"} 123"#;
        let out2: Value = serde_json::from_slice(&run(trailing)).expect("response parses");
        assert_eq!(out2["status"], "rejected");
        assert_eq!(out2["reason"], "json_trailing_data");
    }

    #[test]
    fn binding_generation_advances_monotonically_and_rejects_stale_or_widened_commits() {
        let first = run_val(json!({
            "protocol": PROTOCOL,
            "op": "next_binding_generation",
            "current_generation": 0,
        }));
        assert_eq!(first["status"], "ok");
        assert_eq!(first["result"]["generation"], 1);

        let negative = run_val(json!({
            "protocol": PROTOCOL,
            "op": "next_binding_generation",
            "current_generation": -1,
        }));
        assert_eq!(negative["status"], "value_error");

        let ok_commit = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_binding_commit",
            "expected_generation": 2,
            "current_generation": 2,
            "credential_present": true,
            "allowed_principals": ["alice"],
            "document_readers": [["alice"]],
        }));
        assert_eq!(ok_commit["status"], "ok");
        assert_eq!(ok_commit["result"]["generation"], 2);

        let stale = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_binding_commit",
            "expected_generation": 1,
            "current_generation": 2,
            "credential_present": true,
            "allowed_principals": ["alice"],
            "document_readers": [["alice"]],
        }));
        assert_eq!(stale["status"], "sanitized_service_error");
        assert_eq!(stale["error_code"], "CONNECTOR_BINDING_STALE");

        let deleted = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_binding_commit",
            "expected_generation": 2,
            "current_generation": 2,
            "credential_present": false,
            "allowed_principals": null,
            "document_readers": [["alice"]],
        }));
        assert_eq!(deleted["status"], "sanitized_service_error");
        assert_eq!(deleted["error_code"], "CONNECTOR_BINDING_STALE");

        let widened_acl = run_val(json!({
            "protocol": PROTOCOL,
            "op": "validate_binding_commit",
            "expected_generation": 2,
            "current_generation": 2,
            "credential_present": true,
            "allowed_principals": ["alice"],
            "document_readers": [["alice", "bob"]],
        }));
        assert_eq!(widened_acl["status"], "sanitized_service_error");
        assert_eq!(widened_acl["error_code"], "CONNECTOR_BINDING_STALE");
    }
}
