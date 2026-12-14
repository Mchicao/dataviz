mod oracle;
mod pytext;

use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.visual_origin_oracle.v1";
pub const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_MEMBER_BYTES: usize = 4096;
const MAX_JSON_DEPTH: usize = 4;
const MAX_JSON_NODES: usize = 16;
const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|key| obj.contains_key(*key)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(value) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if value.len() > max_len {
        return Err("string_budget");
    }
    Ok(value)
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_XML_BYTES,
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
        "parameter_captions" => {
            require_keys(obj, &["protocol", "op", "xml"])?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let captions = oracle::captions_json(xml)?;
            Ok(envelope("ok", json!({"captions": captions})))
        }
        "extract_origin_plan" => {
            require_keys(obj, &["protocol", "op", "xml", "workbook_member"])?;
            let xml = req_str(obj, "xml", MAX_XML_BYTES)?;
            let member = req_str(obj, "workbook_member", MAX_MEMBER_BYTES)?;
            let plan = oracle::extract_plan(xml, member)?;
            Ok(envelope("ok", json!({"plan": plan})))
        }
        _ => Err("unsupported_op"),
    }
}

fn rejected(reason: &str) -> Vec<u8> {
    format!(r#"{{"protocol":"{PROTOCOL}","status":"rejected","reason":"{reason}"}}"#).into_bytes()
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let owned = input.to_vec();
    std::thread::Builder::new()
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || respond(&owned))
        .ok()
        .and_then(|handle| handle.join().ok())
        .unwrap_or_else(|| rejected("worker_failed"))
}

fn respond(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => return rejected(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(encoded) if encoded.len() <= MAX_OUTPUT_BYTES => encoded,
        Ok(_) => rejected("output_budget"),
        Err(_) => rejected("encode_error"),
    }
}
