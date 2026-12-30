use dataviz_json::ordered as json;
mod rubric;

use json::{JVal, Limits, parse, write_jval};
use rubric::{
    Fail, MAX_INT_DIGITS, MAX_ITEMS, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, Res, WORK_BUDGET,
    Work, evaluate_case, reject, score_color, score_density, score_fidelity, score_interaction,
    score_layout, score_titles,
};
use std::time::{Duration, Instant};

pub use rubric::{MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PROTOCOL};

const DEADLINE: Duration = Duration::from_secs(8);

fn ok_envelope(result: JVal) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str("ok".to_owned())),
        ("result".to_owned(), result),
    ])
}

fn rejected_envelope(reason: &str) -> JVal {
    JVal::Object(vec![
        ("protocol".to_owned(), JVal::Str(PROTOCOL.to_owned())),
        ("status".to_owned(), JVal::Str("rejected".to_owned())),
        ("reason".to_owned(), JVal::Str(reason.to_owned())),
    ])
}

fn require_field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Res<&'a JVal> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .ok_or(Fail::Reject("missing_field"))
}

fn opt_object<'a>(val: &'a JVal, err: &'static str) -> Res<Option<&'a [(String, JVal)]>> {
    match val {
        JVal::Null => Ok(None),
        JVal::Object(pairs) => Ok(Some(pairs)),
        _ => reject(err),
    }
}

fn opt_array<'a>(val: &'a JVal, err: &'static str) -> Res<Option<&'a [JVal]>> {
    match val {
        JVal::Null => Ok(None),
        JVal::Array(items) => Ok(Some(items)),
        _ => reject(err),
    }
}

fn require_array<'a>(val: &'a JVal, err: &'static str) -> Res<&'a [JVal]> {
    val.as_array().ok_or(Fail::Reject(err))
}

fn dispatch_request(root: &JVal, work: &mut Work) -> Res<JVal> {
    let pairs = root.as_object().ok_or(Fail::Reject("request_not_object"))?;
    let proto = require_field(pairs, "protocol")?
        .as_str()
        .ok_or(Fail::Reject("protocol_not_string"))?;
    if proto != PROTOCOL {
        return reject("protocol_mismatch");
    }
    let op = require_field(pairs, "op")?
        .as_str()
        .ok_or(Fail::Reject("op_not_string"))?;
    match op {
        "evaluate_case" => {
            if pairs.len() != 5 {
                return reject("unexpected_field");
            }
            let case_id = require_field(pairs, "case_id")?
                .as_str()
                .ok_or(Fail::Reject("case_id_not_string"))?;
            let payload = opt_object(require_field(pairs, "payload")?, "payload_not_object")?;
            let reference_payload = opt_object(
                require_field(pairs, "reference_payload")?,
                "reference_payload_not_object",
            )?;
            evaluate_case(case_id, payload, reference_payload, work)
        }
        "score_layout" => {
            if pairs.len() != 3 {
                return reject("unexpected_field");
            }
            let visuals = require_array(require_field(pairs, "visuals")?, "visuals_not_array")?;
            Ok(score_layout(visuals, work)?.to_jval())
        }
        "score_density" => {
            if pairs.len() != 4 {
                return reject("unexpected_field");
            }
            let visuals = require_array(require_field(pairs, "visuals")?, "visuals_not_array")?;
            let results_visuals = opt_object(
                require_field(pairs, "results_visuals")?,
                "results_visuals_not_object",
            )?;
            Ok(score_density(visuals, results_visuals, work)?.to_jval())
        }
        "score_titles" => {
            if pairs.len() != 3 {
                return reject("unexpected_field");
            }
            let visuals = require_array(require_field(pairs, "visuals")?, "visuals_not_array")?;
            Ok(score_titles(visuals, work)?.to_jval())
        }
        "score_color" => {
            if pairs.len() != 3 {
                return reject("unexpected_field");
            }
            let visuals = require_array(require_field(pairs, "visuals")?, "visuals_not_array")?;
            Ok(score_color(visuals, work)?.to_jval())
        }
        "score_interaction" => {
            if pairs.len() != 4 {
                return reject("unexpected_field");
            }
            let visuals = require_array(require_field(pairs, "visuals")?, "visuals_not_array")?;
            let interactions = opt_array(
                require_field(pairs, "interactions")?,
                "interactions_not_array",
            )?;
            Ok(score_interaction(visuals, interactions, work)?.to_jval())
        }
        "score_fidelity" => {
            if pairs.len() != 4 {
                return reject("unexpected_field");
            }
            let reference_payload = opt_object(
                require_field(pairs, "reference_payload")?,
                "reference_payload_not_object",
            )?;
            let actual_payload = opt_object(
                require_field(pairs, "actual_payload")?,
                "actual_payload_not_object",
            )?;
            Ok(score_fidelity(reference_payload, actual_payload, work)?.to_jval())
        }
        _ => reject("unknown_op"),
    }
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
    let result = dispatch_request(&value, &mut work)?;
    Ok(ok_envelope(result))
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
