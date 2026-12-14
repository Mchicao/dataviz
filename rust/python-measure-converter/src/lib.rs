mod convert;
mod model;
mod module;
mod pyre;
mod tables;
mod text;

use convert::Outcome;
use model::{
    Fail, MAX_FORMULA_CHARS, MAX_ITEMS, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING_BYTES, Res,
    Work, reject,
};
use module::{Diagnostic, Spec};
use serde_json::{Map, Value, json};

pub use model::{MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PROTOCOL};

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = Map::new();
    base.insert("protocol".to_owned(), json!(PROTOCOL));
    base.insert("status".to_owned(), json!(status));
    if let Value::Object(fields) = extra {
        base.extend(fields);
    }
    Value::Object(base)
}

fn exact_keys(object: &Map<String, Value>, keys: &[&str]) -> Res<()> {
    if object.len() != keys.len() || !keys.iter().all(|key| object.contains_key(*key)) {
        return reject("bad_request_keys");
    }
    Ok(())
}

fn text_field(object: &Map<String, Value>, key: &str) -> Res<String> {
    let Some(value) = object.get(key).and_then(Value::as_str) else {
        return reject("bad_string_field");
    };
    if value.len() > MAX_STRING_BYTES {
        return reject("string_budget");
    }
    Ok(value.to_owned())
}

fn formula_field(object: &Map<String, Value>, key: &str) -> Res<String> {
    let value = text_field(object, key)?;
    if value.chars().count() > MAX_FORMULA_CHARS {
        return reject("formula_budget");
    }
    Ok(value)
}

fn array<'a>(object: &'a Map<String, Value>, key: &str) -> Res<&'a Vec<Value>> {
    let Some(items) = object.get(key).and_then(Value::as_array) else {
        return reject("bad_array_field");
    };
    if items.len() > MAX_ITEMS {
        return reject("item_budget");
    }
    Ok(items)
}

fn convert_op(request: &Map<String, Value>, work: &mut Work) -> Res<Value> {
    exact_keys(request, &["protocol", "op", "formulas"])?;
    let mut results = Vec::new();
    for item in array(request, "formulas")? {
        let Some(formula) = item.as_str() else {
            return reject("bad_formula");
        };
        if formula.len() > MAX_STRING_BYTES || formula.chars().count() > MAX_FORMULA_CHARS {
            return reject("formula_budget");
        }
        results.push(match convert::convert(formula, work)? {
            Outcome::Candidate(expression) => {
                json!({"status": "candidate", "expression": expression, "reason": ""})
            }
            Outcome::Unsupported(reason) => {
                json!({"status": "unsupported", "expression": null, "reason": reason})
            }
        });
    }
    Ok(json!({"results": results}))
}

fn diagnostic(value: &Value) -> Res<Diagnostic> {
    let Some(object) = value.as_object() else {
        return reject("bad_diagnostic");
    };
    exact_keys(object, &["status", "expression", "reason"])?;
    let status = text_field(object, "status")?;
    if status != "supported" && status != "unsupported" {
        return reject("bad_diagnostic_status");
    }
    let expression = match object.get("expression") {
        Some(Value::Null) => None,
        Some(Value::String(text)) if text.len() <= MAX_STRING_BYTES => Some(text.clone()),
        _ => return reject("bad_diagnostic_expression"),
    };
    if (status == "supported") != expression.is_some() {
        return reject("bad_diagnostic_expression");
    }
    Ok(Diagnostic {
        status,
        expression,
        reason: text_field(object, "reason")?,
    })
}

fn spec(value: &Value) -> Res<Spec> {
    let Some(object) = value.as_object() else {
        return reject("bad_spec");
    };
    exact_keys(object, &["name", "formula", "table"])?;
    Ok(Spec {
        name: text_field(object, "name")?,
        formula: formula_field(object, "formula")?,
        table: text_field(object, "table")?,
    })
}

fn render_op(request: &Map<String, Value>, work: &mut Work) -> Res<Value> {
    exact_keys(request, &["protocol", "op", "specs", "diagnostics"])?;
    let specs = array(request, "specs")?
        .iter()
        .map(spec)
        .collect::<Res<Vec<_>>>()?;
    let diagnostics = array(request, "diagnostics")?
        .iter()
        .map(diagnostic)
        .collect::<Res<Vec<_>>>()?;
    if specs.len() != diagnostics.len() {
        return reject("diagnostic_count");
    }
    let rendered = module::render(&specs, &diagnostics, work)?;
    let parameters: Vec<Value> = rendered
        .parameters
        .iter()
        .map(|(name, raw)| json!([name, raw]))
        .collect();
    Ok(json!({
        "prefix": rendered.prefix,
        "parameters": parameters,
        "suffix": rendered.suffix,
        "manifest": rendered.manifest,
    }))
}

fn handle(input: &[u8]) -> Res<Value> {
    if input.len() > MAX_INPUT_BYTES {
        return reject("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING_BYTES,
        max_number_len: 4400,
    };
    let request = dataviz_json::parse(input, &limits).map_err(Fail::Reject)?;
    let Some(request) = request.as_object() else {
        return reject("bad_request");
    };
    if request.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return reject("protocol_mismatch");
    }
    let mut work = Work::new();
    match request.get("op").and_then(Value::as_str) {
        Some("convert") => convert_op(request, &mut work),
        Some("render") => render_op(request, &mut work),
        _ => reject("unknown_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match handle(input) {
        Ok(payload) => envelope("ok", payload),
        Err(Fail::Reject(reason)) => envelope("rejected", json!({"reason": reason})),
        Err(Fail::Oracle(class, message)) => {
            envelope("oracle_error", json!({"class": class, "message": message}))
        }
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
