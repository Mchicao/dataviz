mod args;
mod py;
mod report_json;
mod surrogates;
mod visual_mapper;
mod xml;

use args::Failure;
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.core_toolbox.v1";
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 4_000_000;

fn dispatch(op: &str, args: &Map<String, Value>) -> Result<Value, Failure> {
    match op {
        "visual_mapper_map_type" => visual_mapper::map_type(args),
        "report_json_generate_legacy" => report_json::generate(args),
        "pbip_case_surrogates_identifier" => surrogates::identifier(args),
        "discover_case_surrogates" => surrogates::discover(args),
        _ => Err(Failure::Reject("unsupported_op")),
    }
}

fn execute(input: &[u8]) -> Result<Value, Failure> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Failure::Reject("input_budget"));
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_INPUT_BYTES,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let request = value.as_object().ok_or("bad_request")?;
    args::exact_keys(request, &["protocol", "op", "args"])?;
    if request.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err(Failure::Reject("protocol_mismatch"));
    }
    let op = request
        .get("op")
        .and_then(Value::as_str)
        .ok_or("missing_op")?;
    let arguments = request
        .get("args")
        .and_then(Value::as_object)
        .ok_or("bad_args")?;
    dispatch(op, arguments)
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(Failure::Raise(error)) => {
            json!({"protocol": PROTOCOL, "status": "raised", "error": error})
        }
        Err(Failure::Reject(reason)) => {
            json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
        }
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
