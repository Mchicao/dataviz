use dataviz_pycompat::{py_lower, strip as py_trim};

use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_cors_host.v1";
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 100_000;
pub const MAX_ITEMS: usize = 16_384;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn oracle_error(message: &str) -> Value {
    envelope(
        "oracle_error",
        json!({
            "class": "CorsHostError",
            "status_code": 403,
            "error_code": "INVALID_CORS_OR_HOST",
            "message": message,
        }),
    )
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

fn req_opt_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<&'a str>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max_len {
                return Err("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        _ => Err("bad_optional_string"),
    }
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

fn validate_origin(
    origin: Option<&str>,
    allowed_origins: &[String],
) -> Result<String, &'static str> {
    let Some(raw) = origin else {
        return Err("Origin header must not be empty.");
    };
    let cleaned = py_trim(raw);
    if cleaned.is_empty() {
        return Err("Origin header must not be empty.");
    }
    if cleaned.contains('\r') || cleaned.contains('\n') {
        return Err("CRLF characters in header are forbidden.");
    }
    if !allowed_origins.iter().any(|allowed| allowed == cleaned) {
        return Err("Origin is not allowed by CORS policy.");
    }
    Ok(cleaned.to_owned())
}

fn validate_host(host: Option<&str>, allowed_hosts: &[String]) -> Result<String, &'static str> {
    let Some(raw) = host else {
        return Err("Host header must not be empty.");
    };
    let cleaned = py_trim(raw);
    if cleaned.is_empty() {
        return Err("Host header must not be empty.");
    }
    if cleaned.contains('\r') || cleaned.contains('\n') {
        return Err("CRLF characters in Host header are forbidden.");
    }
    if raw.contains('@')
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains(' ')
        || raw.contains('\t')
    {
        return Err("Host header contains forbidden characters (@, /, \\, or space).");
    }
    let cleaned_lower = py_lower(cleaned);
    let host_no_port = py_lower(cleaned.split(':').next().unwrap_or(cleaned));
    let allowed_lower: Vec<String> = allowed_hosts.iter().map(|host| py_lower(host)).collect();
    if !allowed_lower
        .iter()
        .any(|h| h == &host_no_port || h == &cleaned_lower)
    {
        return Err("Host header is not in the trusted host list.");
    }
    Ok(cleaned.to_owned())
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
        "validate_origin" => {
            require_keys(obj, &["protocol", "op", "origin", "allowed_origins"])?;
            let origin = req_opt_str(obj, "origin", MAX_STRING)?;
            let allowed_origins = req_str_list(obj, "allowed_origins")?;
            Ok(match validate_origin(origin, &allowed_origins) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(message),
            })
        }
        "validate_host" => {
            require_keys(obj, &["protocol", "op", "host", "allowed_hosts"])?;
            let host = req_opt_str(obj, "host", MAX_STRING)?;
            let allowed_hosts = req_str_list(obj, "allowed_hosts")?;
            Ok(match validate_host(host, &allowed_hosts) {
                Ok(result) => envelope("ok", json!({"result": result})),
                Err(message) => oracle_error(message),
            })
        }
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
