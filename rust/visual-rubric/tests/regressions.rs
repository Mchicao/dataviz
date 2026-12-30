use serde_json::{Value, json};

fn call(mut request: Value) -> Value {
    request["protocol"] = json!("dataviz.visual_rubric.v1");
    let response = dataviz_visual_rubric::run(request.to_string().as_bytes());
    serde_json::from_slice::<Value>(&response).unwrap()["result"].clone()
}

fn visual(x: u32) -> Value {
    json!({
        "name": "a",
        "kind": "bar",
        "title": "Sales",
        "geometry": {"x": x, "y": 0, "width": 10, "height": 10},
        "data_roles": {"color": "Region"},
    })
}

fn evaluate(reference: &[Value], actual: &[Value]) -> Value {
    let payload = |visuals: &[Value]| {
        json!({
            "plan": {"visuals": visuals},
            "results": {"visuals": {"a": {"x": [1, 2]}}},
        })
    };
    call(json!({
        "op": "evaluate_case",
        "case_id": "c",
        "payload": payload(actual),
        "reference_payload": payload(reference),
    }))
}

#[test]
fn a_repeated_visual_must_be_present_as_many_times() {
    let both = [visual(0), visual(20)];
    let complete = evaluate(&both, &both);
    assert_eq!(complete["verdict"], "design_equivalence");
    let partial = evaluate(&both, &both[..1]);
    assert_ne!(partial["verdict"], "design_equivalence");
    assert_eq!(
        partial["p0_breaches"],
        json!([{"type": "missing_visual", "visual": "a"}])
    );
}

#[test]
fn every_repeated_empty_visual_lowers_density() {
    let result = call(json!({
        "op": "score_density",
        "visuals": [{"name": "a"}, {"name": "a"}, {"name": "b"}],
        "results_visuals": {"b": {"x": [1]}},
    }));
    assert_eq!(result["score"], 33.33);
    assert_eq!(result["observations"]["empty_mark_visuals"], 2);
    assert_eq!(
        result["observations"]["empty_visual_names"],
        json!(["a", "a"])
    );
}
