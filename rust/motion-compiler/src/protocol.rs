use serde_json::Map;

use crate::compile::{MotionError, compile};
use crate::request;

pub const PROTOCOL: i64 = 1;
pub const HARD_MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const HARD_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

pub fn encode_response(status: &str, payload: Option<Map<String, serde_json::Value>>) -> Vec<u8> {
    let mut response = Map::new();
    response.insert("protocol".into(), serde_json::Value::from(PROTOCOL));
    response.insert(
        "status".into(),
        serde_json::Value::String(status.to_owned()),
    );
    if let Some(payload) = payload {
        for (key, value) in payload {
            response.insert(key, value);
        }
    }
    serde_json::to_vec(&serde_json::Value::Object(response))
        .unwrap_or_else(|_| b"{\"protocol\":1,\"status\":\"bounds\"}".to_vec())
}

pub fn encode_error(error: &MotionError) -> Vec<u8> {
    match error {
        MotionError::Invalid => encode_response("invalid", None),
        MotionError::Unsupported => encode_response("unsupported", None),
        MotionError::Bounds => encode_response("bounds", None),
    }
}

pub fn compile_request_bytes(input: &[u8]) -> Vec<u8> {
    if input.len() > HARD_MAX_INPUT_BYTES {
        return encode_response("bounds", None);
    }
    let parsed = request::parse_request(input);
    let parsed = match parsed {
        Some(value) if value.protocol == PROTOCOL => value,
        _ => return encode_response("invalid", None),
    };
    match compile(&parsed.spec, &parsed.snapshot_json, &parsed.font_family) {
        Ok(compiled) => {
            let mut payload = Map::new();
            payload.insert(
                "cargo_toml".into(),
                serde_json::Value::String(compiled.cargo_toml),
            );
            payload.insert(
                "rust_source".into(),
                serde_json::Value::String(compiled.rust_source),
            );
            payload.insert(
                "captions_vtt".into(),
                serde_json::Value::String(compiled.captions_vtt),
            );
            payload.insert(
                "manifest".into(),
                serde_json::Value::Object(compiled.manifest),
            );
            let response = encode_response("ok", Some(payload));
            if response.len() > HARD_MAX_OUTPUT_BYTES {
                return encode_response("bounds", None);
            }
            response
        }
        Err(error) => encode_error(&error),
    }
}
