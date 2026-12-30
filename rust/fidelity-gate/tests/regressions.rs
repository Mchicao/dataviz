use serde_json::{Value, json};

fn decide(waiver_ids: &[&str]) -> Value {
    let hashes = json!({
        "source": "a".repeat(64),
        "dataset": "b".repeat(64),
        "ir": "c".repeat(64),
        "render_plan": "d".repeat(64),
    });
    let degradations: Vec<Value> = waiver_ids
        .iter()
        .map(|waiver_id| {
            json!({
                "category": "c",
                "element_id": "e1",
                "reason": "r",
                "source_ref": "s",
                "severity": "blocking",
                "waiver_id": waiver_id,
            })
        })
        .collect();
    let request = json!({
        "protocol": dataviz_fidelity_gate::PROTOCOL,
        "report": {"total": 1, "unsupported": 0, "manual_review": 0, "accepted": false},
        "evidence": {
            "hashes": hashes,
            "expected_hashes": hashes,
            "captured_at": "2026-08-09T20:00:00-04:00",
        },
        "liveness": [{
            "visual_id": "v1",
            "policy": "requires_marks",
            "row_count": 1,
            "mark_count": 1,
            "error": "",
        }],
        "degradations": degradations,
        "comparisons": [{"page_id": "p1", "status": "passed"}],
        "now": "2026-08-10T00:00:00+00:00",
        "max_evidence_age_micros": 86_400_000_000_i64,
    });
    let response = dataviz_fidelity_gate::execute_bytes(request.to_string().as_bytes());
    serde_json::from_slice::<Value>(&response).unwrap()["decision"].clone()
}

#[test]
fn a_blank_waiver_does_not_waive_a_blocking_degradation() {
    assert_eq!(decide(&["w"])["status"], "accepted");
    for waiver_ids in [&[" \t"][..], &["w", " "], &["\u{a0}", "w"]] {
        let decision = decide(waiver_ids);
        assert_eq!(decision["status"], "blocked", "{waiver_ids:?}");
        assert_eq!(decision["blockers"], json!(["e1: r"]), "{waiver_ids:?}");
    }
}
