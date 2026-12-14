mod gate0;
mod model;
mod oracle;
mod pyrepr;
mod unicode;

use model::{Fail, JSON_POLICY, REQUEST_LIMITS, Res, array, exact_keys, object, reject, string};
use oracle::ReportInput;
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

fn optional_text<'a>(request: &'a Map<String, Value>, key: &str) -> Res<Option<&'a str>> {
    match request.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        _ => reject("bad_string_field"),
    }
}

fn required_text<'a>(request: &'a Map<String, Value>, key: &str) -> Res<&'a str> {
    string(request.get(key).unwrap_or(&Value::Null), "bad_string_field")
}

fn plan_op(request: &Map<String, Value>) -> Res<Value> {
    exact_keys(request, &["protocol", "op", "oracle", "manifest"])?;
    let plan = oracle::plan(
        required_text(request, "oracle")?,
        optional_text(request, "manifest")?,
    )?;
    Ok(oracle::plan_response(&plan))
}

fn report_op(request: &Map<String, Value>) -> Res<Value> {
    exact_keys(
        request,
        &[
            "protocol",
            "op",
            "oracle",
            "manifest",
            "executions",
            "tables",
            "files",
            "oraclePath",
            "migrationRoot",
        ],
    )?;
    let plan = oracle::plan(
        required_text(request, "oracle")?,
        Some(required_text(request, "manifest")?),
    )?;
    let files = array(request.get("files").unwrap_or(&Value::Null), "bad_files")?
        .iter()
        .map(|item| string(item, "bad_files"))
        .collect::<Res<Vec<&str>>>()?;
    let input = ReportInput {
        executions: array(
            request.get("executions").unwrap_or(&Value::Null),
            "bad_executions",
        )?,
        tables: array(request.get("tables").unwrap_or(&Value::Null), "bad_tables")?,
        files,
        oracle_path: required_text(request, "oraclePath")?,
        migration_root: required_text(request, "migrationRoot")?,
    };
    Ok(json!({"report": oracle::report(&plan, &input)?}))
}

fn handle(input: &[u8]) -> Res<Value> {
    if input.len() > MAX_INPUT_BYTES {
        return reject("input_budget");
    }
    let request =
        dataviz_json::parse_with(input, &REQUEST_LIMITS, &JSON_POLICY).map_err(Fail::Reject)?;
    let request = object(&request, "request_not_object")?;
    if request.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return reject("protocol_mismatch");
    }
    match request.get("op").and_then(Value::as_str) {
        Some("plan") => plan_op(request),
        Some("report") => report_op(request),
        Some("derive") => {
            exact_keys(request, &["protocol", "op", "case"])?;
            Ok(json!({"result": gate0::derive(request.get("case").unwrap_or(&Value::Null))?}))
        }
        Some("build") => {
            exact_keys(request, &["protocol", "op", "matrix"])?;
            Ok(json!({"result": gate0::build(request.get("matrix").unwrap_or(&Value::Null))?}))
        }
        _ => reject("unknown_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match handle(input) {
        Ok(body) => envelope("ok", body),
        Err(Fail::Reject(reason)) => envelope("rejected", json!({"reason": reason})),
        Err(Fail::Oracle(class, message)) => {
            envelope("oracle_error", json!({"class": class, "message": message}))
        }
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
