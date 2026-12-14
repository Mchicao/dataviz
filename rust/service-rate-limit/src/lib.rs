use dataviz_pycompat::strip as py_trim;

use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_rate_limit.v1";
pub const MAX_INPUT_BYTES: usize = 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 100_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn value_error(message: &str) -> Value {
    envelope(
        "oracle_error",
        json!({
            "class": "ValueError",
            "message": message,
        }),
    )
}

fn rate_limit_empty_key_error() -> Value {
    envelope(
        "oracle_error",
        json!({
            "class": "RateLimitExceededError",
            "status_code": 429,
            "error_code": "RATE_LIMIT_EXCEEDED",
            "message": "Scope key must not be empty.",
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

fn req_finite_f64(obj: &Map<String, Value>, key: &str) -> Result<f64, &'static str> {
    let Some(val) = obj.get(key) else {
        return Err("missing_field");
    };
    let Some(num) = val.as_f64() else {
        return Err("bad_number_field");
    };
    if !num.is_finite() {
        return Err("non_finite_number");
    }
    Ok(num)
}

fn validate_init_params(
    default_requests_per_minute: f64,
    default_burst_capacity: f64,
) -> Result<Value, &'static str> {
    if default_requests_per_minute <= 0.0 || default_burst_capacity <= 0.0 {
        return Ok(value_error(
            "Rate limit parameters must be positive numbers.",
        ));
    }
    let rate = normalize_zero(default_requests_per_minute / 60.0);
    let capacity = normalize_zero(default_burst_capacity);
    if !rate.is_finite() || !capacity.is_finite() {
        return Err("non_finite_result");
    }
    Ok(envelope("ok", json!({"rate": rate, "capacity": capacity})))
}

struct ConsumeStepInput<'a> {
    scope_key: Option<&'a str>,
    tokens_before: f64,
    last_update: f64,
    capacity: f64,
    refill_rate: f64,
    requested_tokens: f64,
    now: f64,
}

fn consume_step(input: ConsumeStepInput<'_>) -> Result<Value, &'static str> {
    let Some(raw_key) = input.scope_key else {
        return Ok(rate_limit_empty_key_error());
    };
    let key = py_trim(raw_key);
    if key.is_empty() {
        return Ok(rate_limit_empty_key_error());
    }
    if input.requested_tokens <= 0.0 || input.capacity <= 0.0 || input.refill_rate < 0.0 {
        return Err("invalid_bucket_parameters");
    }
    let diff = input.now - input.last_update;
    let elapsed = if diff > 0.0 { diff } else { 0.0 };
    let candidate = input.tokens_before + elapsed * input.refill_rate;
    let refilled = if candidate < input.capacity {
        candidate
    } else {
        input.capacity
    };
    let new_last_update = normalize_zero(input.now);
    let allowed = refilled >= input.requested_tokens;
    let new_tokens = normalize_zero(if allowed {
        refilled - input.requested_tokens
    } else {
        refilled
    });
    if !new_tokens.is_finite() || !new_last_update.is_finite() {
        return Err("non_finite_result");
    }
    if allowed {
        return Ok(envelope(
            "ok",
            json!({
                "allowed": true,
                "new_tokens": new_tokens,
                "new_last_update": new_last_update,
            }),
        ));
    }
    Ok(envelope(
        "ok",
        json!({
            "allowed": false,
            "new_tokens": new_tokens,
            "new_last_update": new_last_update,
            "class": "RateLimitExceededError",
            "status_code": 429,
            "error_code": "RATE_LIMIT_EXCEEDED",
            "message": format!("Rate limit exceeded for key '{key}'."),
            "warning": format!("Rate limit boundary: limit exceeded for key '{key}'"),
        }),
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
        "validate_init_params" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "default_requests_per_minute",
                    "default_burst_capacity",
                ],
            )?;
            let default_requests_per_minute = req_finite_f64(obj, "default_requests_per_minute")?;
            let default_burst_capacity = req_finite_f64(obj, "default_burst_capacity")?;
            validate_init_params(default_requests_per_minute, default_burst_capacity)
        }
        "consume_step" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "scope_key",
                    "tokens_before",
                    "last_update",
                    "capacity",
                    "refill_rate",
                    "requested_tokens",
                    "now",
                ],
            )?;
            let scope_key = req_opt_str(obj, "scope_key", MAX_STRING)?;
            let tokens_before = req_finite_f64(obj, "tokens_before")?;
            let last_update = req_finite_f64(obj, "last_update")?;
            let capacity = req_finite_f64(obj, "capacity")?;
            let refill_rate = req_finite_f64(obj, "refill_rate")?;
            let requested_tokens = req_finite_f64(obj, "requested_tokens")?;
            let now = req_finite_f64(obj, "now")?;
            consume_step(ConsumeStepInput {
                scope_key,
                tokens_before,
                last_update,
                capacity,
                refill_rate,
                requested_tokens,
                now,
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
