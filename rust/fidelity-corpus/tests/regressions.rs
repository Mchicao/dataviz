use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const FIELDS: [&str; 9] = [
    "axes", "colors", "layout", "filters", "actions", "timings", "dom", "cpu", "heap",
];
const CHECKS: [&str; 5] = [
    "numeric",
    "semantic",
    "visual",
    "interactive",
    "operational",
];
const TWO_POW_53: u64 = 9_007_199_254_740_992;

fn digest(content: &str) -> String {
    Sha256::digest(content.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn blocked(names: &[&str]) -> Value {
    let parts: Map<String, Value> = names
        .iter()
        .map(|name| {
            let part =
                json!({"status": "blocked", "oracle": "o", "cause": "c", "tolerance": {"t": 0}});
            ((*name).to_owned(), part)
        })
        .collect();
    parts.into()
}

fn source(values: &[u64]) -> String {
    let rows: Vec<Value> = values.iter().map(|value| json!({"v": value})).collect();
    json!({"demo_id": "d1", "rows": rows, "row_count": rows.len()}).to_string()
}

fn request(content: &str, artifact: &str) -> Value {
    let tiers = ["simple", "medium", "complex"];
    let demos: Vec<Value> = tiers
        .iter()
        .enumerate()
        .map(|(index, tier)| {
            let id = format!("d{}", index + 1);
            let kind = if index == 0 { "synthetic" } else { "public" };
            json!({
                "id": id,
                "complexity": tier,
                "source": {"kind": kind, "path": format!("src/{id}"), "sha256": digest(content)},
                "visuals": [{
                    "id": "v1",
                    "status": "blocked",
                    "cause": "c",
                    "oracle": "o",
                    "tolerance": {"t": 0},
                    "fidelity": blocked(&FIELDS),
                    "checks": blocked(&CHECKS),
                }],
            })
        })
        .collect();
    let file = |content: &str| json!({"is_file": true, "raw_b64": STANDARD.encode(content)});
    json!({
        "protocol": dataviz_fidelity_corpus::PROTOCOL,
        "manifest": {
            "schema_version": "2.0.0",
            "corpus_id": "corpus",
            "scope_complete": true,
            "acceptance": "blocked",
            "acceptance_reason": "why",
            "demos": demos,
        },
        "has_root": true,
        "files": {
            "src/d1": file(content),
            "src/d2": file(content),
            "src/d3": file(content),
            "ev/a": file(artifact),
        },
    })
}

fn observe(request: &mut Value, group: &str, name: &str, absolute: f64, more: Value) {
    let part = &mut request["manifest"]["demos"][0]["visuals"][0][group][name];
    part["status"] = json!("observed");
    part["tolerance"] = json!({"absolute": absolute});
    for (key, value) in more.as_object().unwrap() {
        part[key] = value.clone();
    }
}

fn outcome(request: &Value) -> String {
    let response = dataviz_fidelity_corpus::execute_bytes(request.to_string().as_bytes());
    let response: Value = serde_json::from_slice(&response).unwrap();
    response["message"].as_str().unwrap_or("ok").to_owned()
}

fn numeric_outcome(values: &[u64], absolute: f64, expected: u64, observed: u64) -> String {
    let mut request = request(&source(values), "{}");
    let check = json!({
        "recompute": {"operation": "sum", "field": "v"},
        "expected": expected,
        "observed": observed,
    });
    observe(&mut request, "checks", "numeric", absolute, check);
    outcome(&request)
}

#[test]
fn runtime_evidence_must_also_match_the_expected_value() {
    let content = source(&[1]);
    let run = |found: f64| {
        let artifact = json!({
            "demo_id": "d1",
            "source_sha256": digest(&content),
            "observations": {"v1": {"visual": {"observed": {"ms": found}}}},
        })
        .to_string();
        let mut request = request(&content, &artifact);
        let check = json!({
            "expected": {"ms": 12},
            "observed": {"ms": 13},
            "evidence": {"path": "ev/a", "sha256": digest(&artifact)},
        });
        observe(&mut request, "checks", "visual", 1.0, check);
        outcome(&request)
    };
    assert_eq!(run(12.5), "ok");
    assert_eq!(
        run(14.0),
        "d1.v1.visual.evidence does not match expected within tolerance"
    );
}

#[test]
fn numeric_tolerance_does_not_chain_through_the_source() {
    assert_eq!(numeric_outcome(&[4], 1.0, 3, 4), "ok");
    assert_eq!(
        numeric_outcome(&[4], 1.0, 3, 5),
        "d1.v1.numeric.observed does not match expected within tolerance"
    );
}

#[test]
fn whole_numbers_are_compared_and_added_exactly() {
    let compare = |observed: u64| {
        let mut request = request(&source(&[1]), "{}");
        let field = json!({"expected": TWO_POW_53, "observed": observed});
        observe(&mut request, "fidelity", "axes", 0.0, field);
        outcome(&request)
    };
    assert_eq!(compare(TWO_POW_53), "ok");
    assert_eq!(
        compare(TWO_POW_53 + 1),
        "d1.v1.fidelity.axes.observed does not match expected within tolerance"
    );

    let values = [TWO_POW_53, 1];
    let total = TWO_POW_53 + 1;
    assert_eq!(numeric_outcome(&values, 0.0, total, total), "ok");
    assert_eq!(
        numeric_outcome(&values, 0.0, TWO_POW_53, TWO_POW_53),
        "d1.v1.numeric.expected does not match the recomputed synthetic source value"
    );
}

#[test]
fn one_source_cannot_be_declared_twice_through_an_alias() {
    let mut request = request(&source(&[1]), "{}");
    assert_eq!(outcome(&request), "ok");
    request["manifest"]["demos"][1]["source"]["path"] = json!("src/./d1");
    assert_eq!(outcome(&request), "duplicate source path: src/d1");
}
