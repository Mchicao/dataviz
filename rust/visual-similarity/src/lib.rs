mod compare;
use dataviz_json::ordered as json;
mod model;

use json::{JVal, Limits, parse, write_jval};

pub use model::{MAX_BUFFER_BYTES, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MAX_REGIONS, PROTOCOL};

fn envelope(status: &str, tail: (&str, JVal)) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str(status.to_owned())),
        (tail.0.to_owned(), tail.1),
    ])
}

fn rejected(reason: &str) -> JVal {
    envelope("rejected", ("reason", JVal::Str(reason.to_owned())))
}

fn execute(input: &[u8]) -> Result<JVal, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = Limits {
        max_depth: model::MAX_JSON_DEPTH,
        max_nodes: model::MAX_JSON_NODES,
        max_string: model::MAX_JSON_STRING,
        max_items: MAX_REGIONS,
        max_int_digits: model::MAX_INT_DIGITS,
    };
    let value = parse(input, &limits)?;
    let request = model::parse_request(&value)?;
    Ok(envelope("ok", ("result", compare::compare(&request))))
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = execute(input).unwrap_or_else(rejected);
    let mut out = Vec::new();
    match write_jval(&response, &mut out, MAX_OUTPUT_BYTES) {
        Ok(()) => out,
        Err(_) => {
            let mut fallback = Vec::new();
            let _ = write_jval(&rejected("output_budget"), &mut fallback, MAX_OUTPUT_BYTES);
            fallback
        }
    }
}
