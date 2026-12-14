mod comparator;
mod json;
mod model;

use json::{JVal, Limits, parse, write_jval};
use model::{
    Fail, MAX_INT_DIGITS, MAX_ITEMS, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, Request,
    WORK_BUDGET, Work, parse_request,
};
use std::time::{Duration, Instant};

pub use model::{MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PROTOCOL};

const DEADLINE: Duration = Duration::from_secs(8);

fn ok_result_envelope(result: JVal) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str("ok".to_owned())),
        ("result".to_owned(), result),
    ])
}

fn ok_results_envelope(results: Vec<JVal>) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str("ok".to_owned())),
        ("results".to_owned(), JVal::Array(results)),
    ])
}

fn rejected_envelope(reason: &str) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str("rejected".to_owned())),
        ("reason".to_owned(), JVal::Str(reason.to_owned())),
    ])
}

fn execute(input: &[u8], deadline: Instant) -> Result<JVal, Fail> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Fail::Reject("input_budget"));
    }
    let limits = Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_items: MAX_ITEMS,
        max_int_digits: MAX_INT_DIGITS,
    };
    let value = parse(input, &limits).map_err(Fail::Reject)?;
    let mut work = Work::new(WORK_BUDGET, deadline);
    let request = parse_request(value, PROTOCOL, &mut work)?;
    match request {
        Request::CompareVisual {
            visual_id,
            measure,
            expected_value,
            tolerance,
            dax_value,
        } => {
            let res = comparator::compare_visual(
                &visual_id,
                &measure,
                expected_value.as_ref(),
                Some(&tolerance),
                dax_value.as_ref(),
            )?;
            Ok(ok_result_envelope(res.to_jval()))
        }
        Request::CompareCorpus {
            oracles,
            queries,
            results,
        } => {
            let items = comparator::compare_corpus(&oracles, &queries, &results, &mut work)?;
            Ok(ok_results_envelope(
                items.into_iter().map(|r| r.to_jval()).collect(),
            ))
        }
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(Fail::Reject(code)) => rejected_envelope(code),
    };
    let mut out = Vec::new();
    match write_jval(&response, &mut out, MAX_OUTPUT_BYTES) {
        Ok(()) => out,
        Err(_) => {
            let mut fallback = Vec::new();
            let _ = write_jval(
                &rejected_envelope("output_budget"),
                &mut fallback,
                MAX_OUTPUT_BYTES,
            );
            fallback
        }
    }
}
