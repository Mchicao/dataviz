use crate::args::{Failure, Outcome, exact_keys, object, raise, text};
use crate::py;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const VISUAL_CLASSIFICATIONS: [&str; 4] = [
    "oracle_owned",
    "requires_manual_review",
    "structural_only",
    "unsupported",
];
const ACCEPTANCE_VALUES: [&str; 3] = ["accepted", "blocked", "not_evaluated"];

fn demos(manifest: &Map<String, Value>) -> Result<&[Value], Failure> {
    match manifest.get("demos") {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(raise("demos_not_list", json!({}))),
    }
}

fn unhashable(value: &Value) -> bool {
    matches!(value, Value::Array(_) | Value::Object(_))
}

fn member(value: Option<&Value>, allowed: &[&str]) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| allowed.contains(&text))
}

fn non_blank(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !py::strip(text).is_empty())
}

fn count_visual_ids(manifest: &Map<String, Value>) -> Outcome {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut total = 0usize;
    for (demo_index, demo) in demos(manifest)?.iter().enumerate() {
        let demo = demo
            .as_object()
            .ok_or_else(|| raise("demo_not_object", json!({})))?;
        let Some(Value::Array(visuals)) = demo.get("visuals") else {
            return Err(raise("visuals_not_list", json!({"demo_index": demo_index})));
        };
        for visual in visuals {
            let id = visual
                .as_object()
                .and_then(|visual| visual.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| raise("visual_id_invalid", json!({})))?;
            *counts.entry(id).or_default() += 1;
            total += 1;
        }
    }
    let duplicates: Vec<&str> = counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(id, _)| id)
        .collect();
    Ok(json!({"total": total, "duplicates": duplicates}))
}

fn reconcile_classification(manifest: &Map<String, Value>) -> Outcome {
    let mut problems = Vec::new();
    let classification_problem = format!(
        "classification must be one of ['{}']",
        VISUAL_CLASSIFICATIONS.join("', '")
    );
    for (demo_index, demo) in demos(manifest)?.iter().enumerate() {
        let Some(demo) = demo.as_object() else {
            continue;
        };
        let visuals = match demo.get("visuals") {
            None | Some(Value::String(_) | Value::Object(_)) => &[][..],
            Some(Value::Array(items)) => items.as_slice(),
            Some(_) => {
                return Err(raise(
                    "visuals_not_iterable",
                    json!({"demo_index": demo_index}),
                ));
            }
        };
        for (visual_index, visual) in visuals.iter().enumerate() {
            let Some(visual) = visual.as_object() else {
                continue;
            };
            let mut report = |problem: &str| {
                problems.push(json!({
                    "demo_index": demo_index,
                    "visual_index": visual_index,
                    "problem": problem,
                }));
            };
            let classification = visual.get("classification");
            if classification.is_some_and(unhashable) {
                return Err(raise(
                    "classification_unhashable",
                    json!({"demo_index": demo_index, "visual_index": visual_index}),
                ));
            }
            if !member(classification, &VISUAL_CLASSIFICATIONS) {
                report(&classification_problem);
                continue;
            }
            if !non_blank(visual.get("classification_cause")) {
                report("classification_cause must be a non-empty string");
            }
            if !non_blank(visual.get("oracle")) {
                report("oracle identifier is required");
            }
        }
    }
    Ok(Value::Array(problems))
}

fn check_acceptance_evidence(manifest: &Map<String, Value>) -> Outcome {
    let acceptance = manifest.get("acceptance");
    if acceptance.is_some_and(unhashable) {
        return Err(raise("acceptance_unhashable", json!({})));
    }
    if !member(acceptance, &ACCEPTANCE_VALUES) {
        return Err(raise("acceptance_invalid", json!({})));
    }
    if acceptance.and_then(Value::as_str) != Some("accepted") {
        return Ok(json!([]));
    }
    let captures = match manifest.get("reconciliation") {
        Some(Value::Object(reconciliation)) => reconciliation.get("capture_evidence"),
        _ => None,
    };
    let entries = match captures {
        None => &[][..],
        Some(Value::Array(items)) => items.as_slice(),
        Some(_) => &[][..],
    };
    if entries.is_empty() {
        return Ok(json!([
            "accepted corpus requires non-empty reconciliation.capture_evidence"
        ]));
    }
    let mut problems = Vec::new();
    for entry in entries {
        let entry = entry.as_object();
        if !entry.is_some_and(|entry| entry.get("sha256").is_some_and(Value::is_string)) {
            problems.push("each capture_evidence entry requires a sha256 hash");
        }
        if !entry.is_some_and(|entry| entry.get("visual_id").is_some_and(Value::is_string)) {
            problems.push("each capture_evidence entry requires a visual_id");
        }
    }
    Ok(json!(problems))
}

pub fn run(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["function", "manifest"])?;
    let manifest = object(args, "manifest")?;
    match text(args, "function")? {
        "count_visual_ids" => count_visual_ids(manifest),
        "reconcile_classification" => reconcile_classification(manifest),
        "check_acceptance_evidence" => check_acceptance_evidence(manifest),
        _ => Err(Failure::Reject("unsupported_function")),
    }
}
