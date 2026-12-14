mod formatter;

use formatter::{
    RemoteResponse, format_dax, format_dax_local, format_measure, validate_dax_syntax,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.dax_formatter.v1";
pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 500_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn require_subset_keys(
    obj: &Map<String, Value>,
    required: &[&str],
    optional: &[&str],
) -> Result<(), &'static str> {
    if !required.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    for key in obj.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err("bad_request_keys");
        }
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

fn opt_str(
    obj: &Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<String>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max_len {
                return Err("string_budget");
            }
            Ok(Some(s.clone()))
        }
        _ => Err("bad_optional_string"),
    }
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, &'static str> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or("bad_bool_field")
}

fn opt_bool(obj: &Map<String, Value>, key: &str, default: bool) -> Result<bool, &'static str> {
    match obj.get(key) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err("bad_bool_field"),
    }
}

fn validate_opt_timeout(obj: &Map<String, Value>) -> Result<(), &'static str> {
    let Some(val) = obj.get("timeout") else {
        return Ok(());
    };
    let Some(num) = val.as_f64() else {
        return Err("bad_timeout_field");
    };
    if !num.is_finite() || num <= 0.0 {
        return Err("bad_timeout_field");
    }
    Ok(())
}

fn parse_remote_response(obj: &Map<String, Value>) -> Result<Option<RemoteResponse>, &'static str> {
    let Some(raw) = obj.get("remote_response") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let Some(map) = raw.as_object() else {
        return Err("bad_remote_response");
    };
    let outcome = req_str(map, "outcome", 64)?;
    match outcome {
        "exception" => {
            require_keys(map, &["outcome"])?;
            Ok(Some(RemoteResponse::Exception))
        }
        "http_status" => {
            require_keys(map, &["outcome", "status_code"])?;
            let Some(code) = map.get("status_code").and_then(Value::as_i64) else {
                return Err("bad_remote_response");
            };
            if code == 200 {
                return Err("bad_remote_response");
            }
            Ok(Some(RemoteResponse::HttpStatus))
        }
        "ok_200" => {
            require_keys(map, &["outcome", "formatted", "has_errors"])?;
            let formatted = opt_str(map, "formatted", MAX_STRING)?;
            let has_errors = req_bool(map, "has_errors")?;
            if !has_errors && formatted.is_none() {
                return Err("bad_remote_response");
            }
            Ok(Some(RemoteResponse::Ok200 {
                formatted,
                has_errors,
            }))
        }
        _ => Err("bad_remote_response"),
    }
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "format_dax_local" => {
            require_keys(obj, &["protocol", "op", "dax_code"])?;
            let dax_code = req_str(obj, "dax_code", MAX_STRING)?;
            let formatted = format_dax_local(dax_code, MAX_STRING)?;
            Ok(envelope("ok", json!({"formatted": formatted})))
        }
        "format_dax" => {
            require_subset_keys(
                obj,
                &["protocol", "op", "dax_code"],
                &["timeout", "requests_available", "remote_response"],
            )?;
            let dax_code = req_str(obj, "dax_code", MAX_STRING)?;
            validate_opt_timeout(obj)?;
            let requests_available = opt_bool(obj, "requests_available", false)?;
            let remote_response = parse_remote_response(obj)?;
            let formatted = format_dax(
                dax_code,
                requests_available,
                remote_response.as_ref(),
                MAX_STRING,
            )?;
            Ok(envelope("ok", json!({"formatted": formatted})))
        }
        "format_measure" => {
            require_subset_keys(
                obj,
                &["protocol", "op", "measure_name", "expression"],
                &["requests_available", "remote_response"],
            )?;
            let measure_name = req_str(obj, "measure_name", MAX_STRING)?;
            let expression = req_str(obj, "expression", MAX_STRING)?;
            let requests_available = opt_bool(obj, "requests_available", false)?;
            let remote_response = parse_remote_response(obj)?;
            let formatted = format_measure(
                measure_name,
                expression,
                requests_available,
                remote_response.as_ref(),
                MAX_STRING,
            )?;
            Ok(envelope("ok", json!({"formatted": formatted})))
        }
        "validate_dax_syntax" => {
            require_keys(obj, &["protocol", "op", "dax_code"])?;
            let dax_code = req_str(obj, "dax_code", MAX_STRING)?;
            let (is_valid, error_message) = validate_dax_syntax(dax_code);
            Ok(envelope(
                "ok",
                json!({
                    "is_valid": is_valid,
                    "error_message": error_message,
                }),
            ))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
