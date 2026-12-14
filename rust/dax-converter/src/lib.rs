mod converter;
mod model;

use converter::{ConversionDiagnostic, DaxSuggestion};
use model::{
    Fail, MAX_ITEMS, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_SCALAR_NODES, MAX_STRING, Res, Scalar,
    WORK_BUDGET, Work, parse_escapes, parse_scalar, reject,
};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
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

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Res<()> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return reject("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Res<&'a str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return reject("bad_string_field");
    };
    if val.len() > MAX_STRING {
        return reject("string_budget");
    }
    Ok(val)
}

fn req_opt_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Res<Option<&'a str>> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > MAX_STRING {
                return reject("string_budget");
            }
            Ok(Some(s.as_str()))
        }
        _ => reject("bad_optional_string"),
    }
}

fn req_str_set(obj: &Map<String, Value>, key: &str, work: &mut Work) -> Res<HashSet<String>> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else {
        return reject("bad_string_list");
    };
    if arr.len() > MAX_ITEMS {
        return reject("item_budget");
    }
    let mut out = HashSet::with_capacity(arr.len());
    for item in arr {
        work.tick()?;
        let Some(s) = item.as_str() else {
            return reject("bad_string_list");
        };
        if s.len() > MAX_STRING {
            return reject("string_budget");
        }
        out.insert(s.to_owned());
    }
    Ok(out)
}

fn req_opt_str_vec(obj: &Map<String, Value>, key: &str, work: &mut Work) -> Res<Vec<String>> {
    match obj.get(key) {
        Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_ITEMS {
                return reject("item_budget");
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                work.tick()?;
                let Some(s) = item.as_str() else {
                    return reject("bad_string_list");
                };
                if s.len() > MAX_STRING {
                    return reject("string_budget");
                }
                out.push(s.to_owned());
            }
            Ok(out)
        }
        _ => reject("bad_string_list"),
    }
}

fn diagnostic_to_json(d: &ConversionDiagnostic) -> Value {
    json!({
        "status": d.status,
        "category": d.category,
        "original": d.original,
        "dax": d.dax,
        "reason": d.reason,
        "manual_steps": d.manual_steps,
    })
}

fn suggestion_to_json(s: &DaxSuggestion) -> Value {
    json!({
        "original": s.original,
        "dax_suggestion": s.dax_suggestion,
        "complexity": s.complexity,
        "notes": s.notes,
        "manual_steps": s.manual_steps,
        "guide": s.guide,
        "translation_status": s.translation_status,
    })
}

fn execute(input: &[u8], deadline: Instant) -> Res<Value> {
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
    let Some(obj) = value.as_object() else {
        return reject("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return reject("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return reject("missing_op");
    };
    let mut work = Work::new(WORK_BUDGET, deadline);
    match op {
        "contains_tableau_residual_syntax" => {
            require_keys(obj, &["protocol", "op", "expression"])?;
            let expression = req_str(obj, "expression")?;
            let result = converter::contains_tableau_residual_syntax(expression);
            Ok(envelope("ok", json!({"result": result})))
        }
        "convert_tableau_to_dax" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "tableau_formula",
                    "table_name",
                    "known_measures",
                    "known_columns",
                ],
            )?;
            let tableau_formula = req_str(obj, "tableau_formula")?;
            let table_name = req_str(obj, "table_name")?;
            let known_measures = req_str_set(obj, "known_measures", &mut work)?;
            let known_columns = req_str_set(obj, "known_columns", &mut work)?;
            let dax = converter::convert_tableau_to_dax(
                tableau_formula,
                table_name,
                &known_measures,
                &known_columns,
                &mut work,
            )?;
            Ok(envelope("ok", json!({"dax": dax})))
        }
        "convert_tableau_to_dax_diagnostic" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "tableau_formula",
                    "table_name",
                    "known_measures",
                    "known_columns",
                ],
            )?;
            let tableau_formula = req_str(obj, "tableau_formula")?;
            let table_name = req_str(obj, "table_name")?;
            let known_measures = req_str_set(obj, "known_measures", &mut work)?;
            let known_columns = req_str_set(obj, "known_columns", &mut work)?;
            let diag = converter::convert_tableau_to_dax_diagnostic(
                tableau_formula,
                table_name,
                &known_measures,
                &known_columns,
                &mut work,
            )?;
            Ok(envelope(
                "ok",
                json!({"diagnostic": diagnostic_to_json(&diag)}),
            ))
        }
        "diagnose_filter" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "field",
                    "kind",
                    "values",
                    "min_value",
                    "max_value",
                    "is_action",
                    "escapes",
                ],
            )?;
            let field = req_str(obj, "field")?;
            let kind = req_str(obj, "kind")?;
            let values = req_opt_str_vec(obj, "values", &mut work)?;
            let min_value = req_opt_str(obj, "min_value")?;
            let max_value = req_opt_str(obj, "max_value")?;
            let Some(is_action) = obj.get("is_action").and_then(Value::as_bool) else {
                return reject("bad_bool_field");
            };
            let escapes = parse_escapes(obj.get("escapes"), &mut work)?;
            let diag = converter::diagnose_filter(
                field, kind, &values, min_value, max_value, is_action, &escapes,
            );
            Ok(envelope(
                "ok",
                json!({"diagnostic": diagnostic_to_json(&diag)}),
            ))
        }
        "suggest_dax" => {
            require_keys(obj, &["protocol", "op", "tableau_formula"])?;
            let tableau_formula = req_str(obj, "tableau_formula")?;
            let suggestion = converter::suggest_dax(tableau_formula, &mut work)?;
            Ok(envelope(
                "ok",
                json!({"suggestion": suggestion_to_json(&suggestion)}),
            ))
        }
        "generate_dax_report" => {
            require_keys(obj, &["protocol", "op", "calculations", "escapes"])?;
            let Some(raw_calcs) = obj.get("calculations").and_then(Value::as_array) else {
                return reject("bad_calculations");
            };
            if raw_calcs.len() > MAX_ITEMS {
                return reject("item_budget");
            }
            let escapes = parse_escapes(obj.get("escapes"), &mut work)?;
            let mut counter = 0usize;
            let mut calcs: Vec<Scalar> = Vec::with_capacity(raw_calcs.len());
            for item in raw_calcs {
                if counter > MAX_SCALAR_NODES {
                    return reject("scalar_node_budget");
                }
                calcs.push(parse_scalar(item, 0, &mut counter, &mut work)?);
            }
            let report = converter::generate_dax_report(&calcs, &escapes, &mut work)?;
            Ok(envelope("ok", json!({"report": report})))
        }
        _ => reject("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    let response = match execute(input, deadline) {
        Ok(value) => value,
        Err(Fail::Oracle { class, message }) => {
            envelope("oracle_error", json!({"class": class, "message": message}))
        }
        Err(Fail::Reject(code)) => envelope("rejected", json!({"reason": code})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
