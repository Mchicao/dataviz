mod bpa;
mod contracts;
mod json_input;
mod pbix;
mod text;
mod vpax;

use serde::Deserialize;
use serde_json::{Value, json};

pub const PROTOCOL: &str = "dataviz.core_pbi_analyzers.v1";
pub const MAX_REQUEST_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEPTH: usize = 96;
const MAX_NODES: usize = 500_000;

type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug)]
enum Failure {
    Rejected(&'static str),
    Domain(&'static str, String),
}

impl Failure {
    fn response(self) -> Value {
        match self {
            Self::Rejected(reason) => rejection(reason),
            Self::Domain(class, message) => {
                json!({"protocol": PROTOCOL, "status": "error", "class": class, "message": message})
            }
        }
    }
}

const INVALID: Failure = Failure::Rejected("invalid_payload");
const BUDGET: Failure = Failure::Rejected("budget_exceeded");

pub fn rejection(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

fn decode<T: for<'de> Deserialize<'de>>(payload: Value) -> Result<T> {
    serde_json::from_value(payload).map_err(|_| INVALID)
}

fn string(value: &Value) -> Result<&str> {
    value.as_str().ok_or(INVALID)
}

fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().map(Vec::as_slice).ok_or(INVALID)
}

fn python_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

pub fn process(input: &[u8]) -> Value {
    if input.len() > MAX_REQUEST_BYTES || !json_input::within_scan_budget(input) {
        return BUDGET.response();
    }
    let Ok(mut request) = json_input::parse(input) else {
        return rejection("invalid_request");
    };
    if !json_input::within_tree_budget(&request) {
        return BUDGET.response();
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
        "bpa_evaluate" => bpa::evaluate(&payload),
        "vpax_parse_model" => vpax::parse(&payload),
        "vpax_format_report" => vpax::report(&payload),
        "vpax_high_cardinality" => vpax::high_cardinality(&payload),
        "pbix_partial_build_ast" => pbix::build(&payload),
        "pbix_report_layout" => pbix::report_layout(&payload),
        "tmdl_manager_remove_alert" => text::remove_alert(&payload),
        "tmdl_manager_inject_alert" => text::inject_alert(payload),
        "migration_pipeline_security_nodes" => contracts::security_nodes(payload),
        "pbir_logic_normalize_and_build" => text::pbir(&payload),
        "pbi_logic_clean_dax" => text::clean_dax(&payload),
        "custom_visual_validate_and_cost" => contracts::custom_visual(&payload),
        "fidelity_compute_summary" => contracts::fidelity(payload),
        "provenance_hash_and_sanitize" => contracts::provenance(&payload),
        _ => Err(Failure::Rejected("unknown_operation")),
    };
    let response = match result {
        Ok(result) => Value::Object(serde_json::Map::from_iter([
            ("protocol".into(), json!(PROTOCOL)),
            ("status".into(), json!("ok")),
            ("result".into(), result),
        ])),
        Err(failure) => failure.response(),
    };
    if json_input::within_tree_budget(&response) {
        response
    } else {
        BUDGET.response()
    }
}
