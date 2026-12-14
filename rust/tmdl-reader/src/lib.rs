pub mod parser;

use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.tmdl_reader.v1";
pub const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 100_000;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn reject(reason: &str) -> Vec<u8> {
    serde_json::to_vec(&envelope("rejected", json!({"reason": reason}))).unwrap_or_default()
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn block_to_value(block: parser::TmdlBlock) -> Value {
    let mut map = Map::new();
    map.insert("keyword".to_string(), Value::String(block.keyword));
    map.insert("signature".to_string(), Value::String(block.signature));
    map.insert("name".to_string(), Value::String(block.name));
    map.insert("inline_expr".to_string(), Value::String(block.inline_expr));
    map.insert(
        "multiline_expr".to_string(),
        Value::String(block.multiline_expr),
    );
    map.insert("properties".to_string(), Value::Object(block.properties));
    map.insert(
        "children".to_string(),
        Value::Array(block.children.into_iter().map(block_to_value).collect()),
    );
    map.insert("raw_text".to_string(), Value::String(block.raw_text));
    Value::Object(map)
}

fn execute(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_TEXT_BYTES,
        max_number_len: 4400,
    };
    let root = dataviz_json::parse(input, &limits)?;
    let Some(obj) = root.as_object() else {
        return Err("bad_request");
    };
    require_keys(obj, &["protocol", "op", "text"])?;
    let Some(protocol) = obj.get("protocol").and_then(Value::as_str) else {
        return Err("bad_protocol");
    };
    if protocol != PROTOCOL {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("bad_op");
    };
    if op != "parse_tmdl" {
        return Err("unsupported_op");
    }
    let Some(text) = obj.get("text").and_then(Value::as_str) else {
        return Err("bad_text");
    };
    if text.len() > MAX_TEXT_BYTES {
        return Err("text_budget");
    }
    let blocks = parser::parse_tmdl(text)?;
    let block_values: Vec<Value> = blocks.into_iter().map(block_to_value).collect();
    let response = envelope("ok", json!({"blocks": block_values}));
    let encoded = serde_json::to_vec(&response).map_err(|_| "encode_error")?;
    if encoded.len() > MAX_OUTPUT_BYTES {
        return Err("output_budget");
    }
    Ok(encoded)
}

pub fn run(input: &[u8]) -> Vec<u8> {
    match execute(input) {
        Ok(encoded) => encoded,
        Err(reason) => reject(reason),
    }
}
