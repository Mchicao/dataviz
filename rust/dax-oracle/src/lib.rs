mod model;
mod oracle;

use model::{Fail, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, WORK_BUDGET, Work, parse_request};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub use model::{MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PROTOCOL};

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
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits).map_err(Fail::Reject)?;
    let mut work = Work::new(WORK_BUDGET, deadline);
    let request = parse_request(value, PROTOCOL, &mut work)?;
    let oracles = oracle::extract_visual_oracles(&request, &mut work)?;
    let payload: Vec<Value> = oracles
        .into_iter()
        .map(|o| {
            json!({
                "visual_id": o.visual_id,
                "measure": o.measure,
                "expected_value": o.expected_value,
                "tolerance": o.tolerance,
                "status": o.status,
                "reason": o.reason,
            })
        })
        .collect();
    Ok(envelope("ok", json!({"oracles": payload})))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(Fail::Reject(code)) => envelope("rejected", json!({"reason": code})),
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
