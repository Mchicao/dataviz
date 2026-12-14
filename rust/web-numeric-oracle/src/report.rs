use crate::eval::{TOLERANCE_ABSOLUTE, TOLERANCE_RELATIVE, evaluate_visual};
use crate::py::{
    EMPTY_LIST, Exc, Py, R, field_or, get_attr, get_attr_or, owned, py, py_iter, py_str,
};
use serde_json::{Map, Value, json};

const STATES: [&str; 3] = ["match", "mismatch", "not_evaluable"];
const INVALID: Exc = Exc::Unsupported("request");

fn empty_dict() -> Py<'static> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    Py::Dict(EMPTY.get_or_init(Map::new))
}

fn counts_json(counts: [usize; 3]) -> Value {
    json!({"match": counts[0], "mismatch": counts[1], "not_evaluable": counts[2]})
}

pub fn evaluate_case(case: &Map<String, Value>) -> R<Value> {
    let case_id = case.get("case_id").cloned().ok_or(INVALID)?;
    if case.get("missing") == Some(&Value::Bool(true)) {
        return Ok(json!({
            "case_id": case_id,
            "status": "not_evaluable",
            "cause": "falta payload.json o query_context.json",
            "counts": counts_json([0, 0, 0]),
            "checked_values": 0,
            "groups": 0,
            "visuals": [],
        }));
    }
    let payload = case.get("payload").map(py).ok_or(INVALID)?;
    let context = case.get("context").map(py).ok_or(INVALID)?;
    let results = get_attr_or(&payload, "results", empty_dict())?;
    let runtime_visuals = get_attr_or(&results, "visuals", empty_dict())?;
    let plan = get_attr_or(&payload, "plan", empty_dict())?;
    let mut verdicts = Vec::new();
    for visual in py_iter(&get_attr_or(&plan, "visuals", EMPTY_LIST)?)? {
        let Py::Dict(map) = visual else {
            continue;
        };
        let name = py_str(&field_or(map, "name", owned(String::new())));
        let runtime = get_attr(&runtime_visuals, &name)?;
        verdicts.push(evaluate_visual(&visual, &runtime, &context)?);
    }
    let mut counts = [0usize; 3];
    for verdict in &verdicts {
        if let Some(position) = STATES.iter().position(|state| *state == verdict.status) {
            counts[position] += 1;
        }
    }
    let checked: usize = verdicts.iter().map(|verdict| verdict.checked_values).sum();
    let status = if counts[1] > 0 {
        "mismatch"
    } else if counts[0] > 0 && checked > 0 {
        "match"
    } else {
        "not_evaluable"
    };
    let passthrough = |key: &str| case.get(key).cloned().ok_or(INVALID);
    Ok(json!({
        "case_id": case_id,
        "payload_path": passthrough("payload_path")?,
        "payload_sha256": passthrough("payload_sha256")?,
        "query_context_sha256": passthrough("query_context_sha256")?,
        "source_artifact": passthrough("source_artifact")?,
        "source_sha256": passthrough("source_sha256")?,
        "status": status,
        "cause": (status == "not_evaluable").then_some("todos los visuales no evaluables"),
        "counts": counts_json(counts),
        "checked_values": checked,
        "groups": verdicts.iter().map(|verdict| verdict.groups).sum::<usize>(),
        "visuals": verdicts.iter().map(|verdict| verdict.to_json(false)).collect::<Vec<_>>(),
    }))
}

fn count(value: Option<&Value>) -> R<u64> {
    value.and_then(Value::as_u64).ok_or(INVALID)
}

pub fn summarize_corpus(request: &Map<String, Value>) -> R<Value> {
    let generated_at = request
        .get("generated_at")
        .and_then(Value::as_str)
        .ok_or(INVALID)?;
    let cases = request
        .get("cases")
        .and_then(Value::as_array)
        .ok_or(INVALID)?;
    let mut totals = [0u64; 5];
    for case in cases {
        let visuals = case
            .get("visuals")
            .and_then(Value::as_array)
            .ok_or(INVALID)?;
        let counts = case
            .get("counts")
            .and_then(Value::as_object)
            .ok_or(INVALID)?;
        totals[0] += visuals.len() as u64;
        for (slot, state) in STATES.iter().enumerate() {
            totals[slot + 1] += count(counts.get(*state))?;
        }
        totals[4] += count(case.get("checked_values"))?;
    }
    Ok(json!({
        "schema_version": "1.0.0",
        "oracle": "independent-web-stdlib-aggregate-v2-g0",
        "generated_at": generated_at,
        "tolerances": {"relative": TOLERANCE_RELATIVE, "absolute": TOLERANCE_ABSOLUTE},
        "cases": cases,
        "totals": {
            "demos": cases.len(),
            "visuals": totals[0],
            "match": totals[1],
            "mismatch": totals[2],
            "not_evaluable": totals[3],
            "checked_values": totals[4],
        },
    }))
}
