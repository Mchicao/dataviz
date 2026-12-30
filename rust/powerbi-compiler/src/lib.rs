mod compile;
mod filters;
mod json;
pub mod pbir_format;
mod py;
mod query;
mod request;

pub use compile::readable_title;
use py::{Fail, Work};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub const PROTOCOL: &str = "dataviz.powerbi_compiler.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 24 * 1024 * 1024;
const MAX_DEPTH: usize = 80;
const MAX_NODES: usize = 1_500_000;
const MAX_STRING: usize = 4 * 1024 * 1024;
const WORK_BUDGET: u64 = 20_000_000;
const DEADLINE: Duration = Duration::from_secs(8);

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn execute(input: &[u8], deadline: Instant) -> Result<Value, Fail> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Fail::Reject("input_budget"));
    }
    let limits = json::Limits {
        max_depth: MAX_DEPTH,
        max_nodes: MAX_NODES,
        max_string: MAX_STRING,
    };
    let value = json::parse(input, &limits).map_err(Fail::Reject)?;
    let request = request::parse_request(value, PROTOCOL)?;
    let mut work = Work::new(WORK_BUDGET, deadline);
    let output = compile::compile(&request, &mut work)?;
    Ok(envelope(
        "ok",
        json!({
            "presentation": output.presentation,
            "interaction": output.interaction,
            "body": output.body,
            "notes": output.notes,
            "destination": {
                "schema_version": "1.0.0",
                "destination": request.destination,
                "origin": request.origin,
                "source_model": request.model.name,
                "source_schema_version": request.model.schema_version
            }
        }),
    ))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(Fail::Py { class, message }) => {
            envelope("oracle_error", json!({"class": class, "message": message}))
        }
        Err(Fail::Reject(code)) => envelope("rejected", json!({"reason": code})),
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
