mod analysis;
mod connector;
mod contracts;
mod json_input;

use serde_json::{Value, json};

pub const PROTOCOL: &str = "dataviz.core_contracts_engine.v1";
pub const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 96;
const MAX_NODES: usize = 500_000;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid_payload";
const BUDGET: &str = "budget_exceeded";

pub fn rejection(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

fn string(value: &Value) -> Result<&str> {
    value.as_str().ok_or(INVALID)
}

fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().map(Vec::as_slice).ok_or(INVALID)
}

fn flag(value: &Value) -> Result<bool> {
    value.as_bool().ok_or(INVALID)
}

pub fn process(input: &[u8]) -> Value {
    if input.len() > MAX_REQUEST_BYTES || !json_input::within_scan_budget(input) {
        return rejection(BUDGET);
    }
    let Ok(mut request) = json_input::parse(input) else {
        return rejection("invalid_request");
    };
    if !json_input::within_tree_budget(&request) {
        return rejection(BUDGET);
    }
    let Some(fields) = request.as_object_mut() else {
        return rejection("invalid_request");
    };
    if fields.len() != 3 || fields.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return rejection("invalid_request");
    }
    let (Some(Value::String(op)), Some(payload @ Value::Object(_))) =
        (fields.swap_remove("op"), fields.swap_remove("payload"))
    else {
        return rejection("invalid_request");
    };
    let result = match op.as_str() {
        "analysis_checksum" => contracts::checksum(payload),
        "capabilities_support_rank" => contracts::support_rank(&payload),
        "capabilities_normalize" => contracts::normalize_capability(&payload),
        "connector_parse_semver" => connector::semver(&payload),
        "connector_validate_capability" => connector::validate(&payload),
        "query_ast_validate" => contracts::validate_query(&payload),
        "relative_date_resolve" => contracts::relative_date_resolve(&payload),
        "source_ast_stable_node_id" => contracts::node_id(&payload),
        "permissions_evaluate" => contracts::permissions(&payload),
        "compilers_base_plan_checks" => contracts::plan_checks(&payload),
        "analisis_extract_connections" => analysis::extract_connections(&payload),
        "analisis_compare_models" => analysis::compare_models(&payload),
        _ => Err("unknown_operation"),
    };
    let response = match result {
        Ok(result) => Value::Object(serde_json::Map::from_iter([
            ("protocol".into(), json!(PROTOCOL)),
            ("status".into(), json!("ok")),
            ("result".into(), result),
        ])),
        Err(reason) => rejection(reason),
    };
    if json_input::within_tree_budget(&response) {
        response
    } else {
        rejection(BUDGET)
    }
}
