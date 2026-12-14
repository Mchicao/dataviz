mod eval;
mod isodate;
mod py;
mod regex_compat;
mod report;
mod unicode_tables;

use serde_json::{Value, json};

pub const PROTOCOL: &str = "dataviz.web_numeric_oracle.v1";
pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

pub fn handle(input: &[u8]) -> Vec<u8> {
    let response = match process(input) {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(reason) => json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason}),
    };
    serde_json::to_vec(&response).unwrap_or_default()
}

fn integers_in_range(root: &Value) -> bool {
    let mut pending = vec![root];
    while let Some(value) = pending.pop() {
        match value {
            Value::Number(number) if number.as_i64().is_none() && !number.is_f64() => return false,
            Value::Array(items) => pending.extend(items.iter()),
            Value::Object(map) => pending.extend(map.values()),
            _ => {}
        }
    }
    true
}

fn process(input: &[u8]) -> Result<Value, String> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request_too_large".to_owned());
    }
    let request: Value = serde_json::from_slice(input).map_err(|_| "invalid_json".to_owned())?;
    let Value::Object(map) = &request else {
        return Err("invalid_request".to_owned());
    };
    if map.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch".to_owned());
    }
    if !integers_in_range(&request) {
        return Err("integer_out_of_range".to_owned());
    }
    let section = |key: &str| map.get(key).ok_or_else(|| "invalid_request".to_owned());
    let outcome = match map.get("op").and_then(Value::as_str) {
        Some("evaluate_visual") => {
            let runtime = map.get("runtime_result").unwrap_or(&Value::Null);
            eval::evaluate_visual(
                &py::py(section("visual")?),
                &py::py(runtime),
                &py::py(section("context")?),
            )
            .map(|verdict| verdict.to_json(true))
        }
        Some("evaluate_case") => match section("case")? {
            Value::Object(case) => report::evaluate_case(case),
            _ => return Err("invalid_request".to_owned()),
        },
        Some("summarize_corpus") => report::summarize_corpus(map),
        _ => return Err("unknown_op".to_owned()),
    };
    outcome.map_err(py::Exc::reason)
}
