use dataviz_semantic_authoring::{Budget, DEFAULT_BUDGET, PROTOCOL, handle_request};
use serde_json::{Value, json};

fn run_with(request: Value, budget: &Budget) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    serde_json::from_slice(&handle_request(&bytes, budget)).unwrap()
}

fn outcome(response: &Value) -> (&str, &str, &str) {
    let text = |key: &str| response[key].as_str().unwrap_or("");
    (text("status"), text("code"), text("message"))
}

fn semantic() -> Value {
    json!({"schema_version": "2.0.0", "name": "synthetic",
           "entities": [{"name": "orders", "fields": [{"name": "Region"}, {"name": "Sales"}]}],
           "metrics": [{"name": "Big", "expression": {"kind": "literal",
                        "value": serde_json::from_str::<Value>("1180591620717411303424").unwrap()}},
                       {"name": "Flag", "expression": {"kind": "literal", "value": true}}]})
}

fn visual(id: &str, field: &str) -> Value {
    json!({"visual_id": id, "intent": "bar", "geometry": {"x": 1, "y": 2.5},
           "bindings": [{"binding_id": format!("{id}-b"), "field_name": field, "role": "x_axis"}],
           "properties": {"ratio": 1.0, "count": 1}})
}

fn presentation() -> Value {
    json!({"schema_version": "1.0.0", "doc_id": "doc",
           "pages": [{"page_id": "p1", "name": "p1", "visuals": [visual("v1", "Region"), visual("v2", "Region")]}]})
}

fn interaction(targets: Value) -> Value {
    json!({"schema_version": "1.1.0", "doc_id": "doc", "pages": [{"page_id": "p1",
           "cross_filters": [{"rule_id": "c1", "source_visual_id": "v1", "target_visual_ids": targets}]}]})
}

fn batch(
    presentation: Value,
    interaction: Value,
    semantic_ops: Value,
    presentation_ops: Value,
    interaction_ops: Value,
) -> Value {
    json!({"protocol": PROTOCOL, "operation": "materialize_batch", "semantic": semantic(),
           "presentation": presentation, "interaction": interaction, "semantic_ops": semantic_ops,
           "presentation_ops": presentation_ops, "interaction_ops": interaction_ops})
}

#[test]
fn deleted_visual_drops_only_its_filter_scopes() {
    let mut request = remove_v2_and_its_cross_filter_target();
    let filter = |name: &str, scopes: Value| json!({"name":name,"target":{"kind":"field_ref","name":"Region","entity":"orders"},"operator":"eq","values":["North"],"applies_to":scopes});
    request["semantic"]["filters"] = json!([
        filter("only", json!(["visual:v2"])),
        filter("shared", json!(["visual:v2", "visual:v1"]))
    ]);
    let response = run_with(request, &DEFAULT_BUDGET);
    assert_eq!(outcome(&response).0, "ok", "{response}");
    assert_eq!(response["semantic"]["filters"].as_array().unwrap().len(), 1);
    assert_eq!(
        response["semantic"]["filters"][0]["applies_to"],
        json!(["visual:v1"])
    );
}

#[test]
fn deleting_slicer_clears_its_selections() {
    let mut request = remove_v2_and_its_cross_filter_target();
    request["presentation"]["pages"][0]["visuals"][1]["intent"] = json!("slicer_filter");
    request["interaction_ops"][0]["payload"]["filters"] = json!(["v2","v2::0","v20"].map(|id|json!({"filter_id":id,"name":"Region","target_field":"Region","scope":"page","operator":"equals","values":["North"],"is_interactive_slicer":true})));
    let response = run_with(request, &DEFAULT_BUDGET);
    assert_eq!(outcome(&response).0, "ok", "{response}");
    let filters = response["interaction"]["pages"][0]["filters"]
        .as_array()
        .unwrap();
    assert_eq!(filters.len(), 1);
    assert_eq!(filters[0]["filter_id"], "v20");
}

fn remove_v2_and_its_cross_filter_target() -> Value {
    batch(
        presentation(),
        interaction(json!(["v2"])),
        json!([{"kind": "add", "target": "metric", "name": "Extra",
                "payload": {"name": "Extra", "expression": {"kind": "literal", "value": 2.0}}}]),
        json!([{"kind": "remove", "target": "visual", "name": "v2", "page_id": "p1", "payload": null}]),
        json!([{"kind": "update", "target": "page", "name": "p1",
                "payload": {"page_id": "p1", "cross_filters": [
                    {"rule_id": "c1", "source_visual_id": "v1", "target_visual_ids": []}]}}]),
    )
}

#[test]
fn batch_applies_every_ir_in_order_and_checks_the_final_snapshot_once() {
    let response = run_with(remove_v2_and_its_cross_filter_target(), &DEFAULT_BUDGET);
    assert_eq!(outcome(&response).0, "ok", "{response}");
    let keys: Vec<&str> = response
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "protocol",
            "status",
            "semantic",
            "presentation",
            "interaction",
            "checked"
        ]
    );
    let rendered = serde_json::to_string(&response["semantic"]["metrics"]).unwrap();
    assert!(rendered.contains("1180591620717411303424") && rendered.contains("2.0"));
    assert_eq!(
        response["semantic"]["metrics"][1]["expression"]["value"],
        json!(true)
    );
    let visual = &response["presentation"]["pages"][0]["visuals"][0];
    assert_eq!(
        visual["properties"].to_string(),
        r#"{"ratio":1.0,"count":1}"#
    );
    assert_eq!(visual["geometry"]["x"].to_string(), "1");
    assert_eq!(
        response["checked"],
        json!({"pages": 1, "visuals": 1, "bindings": 1, "interaction_pages": 1, "global_filters": 0})
    );
    let semantic_only = batch(Value::Null, Value::Null, json!([]), json!([]), json!([]));
    let response = run_with(semantic_only, &DEFAULT_BUDGET);
    assert_eq!(outcome(&response).0, "ok", "{response}");
    assert!(response["presentation"].is_null() && response["checked"].is_null());
}

#[test]
fn batch_rejects_atomically_with_the_first_failure_in_apply_order() {
    let mut transient = remove_v2_and_its_cross_filter_target();
    transient["interaction_ops"] = json!([]);
    assert_eq!(
        outcome(&run_with(transient, &DEFAULT_BUDGET)),
        (
            "rejected",
            "coherence",
            "Cross filter 'c1' references nonexistent target visual(s): ['v2'] on page 'p1'"
        )
    );
    let missing = batch(
        Value::Null,
        interaction(json!([])),
        json!([]),
        json!([{"kind": "remove", "target": "page", "name": "p1", "page_id": null, "payload": null}]),
        json!([]),
    );
    assert_eq!(
        outcome(&run_with(missing.clone(), &DEFAULT_BUDGET)),
        (
            "rejected",
            "missing_document",
            "presentation_ops require a PresentationIR on the document head"
        )
    );
    let mut semantic_first = missing;
    semantic_first["semantic_ops"] =
        json!([{"kind": "remove", "target": "metric", "name": "Nope", "payload": null}]);
    assert_eq!(
        outcome(&run_with(semantic_first, &DEFAULT_BUDGET)).1,
        "missing_identity"
    );
}

#[test]
fn combined_operation_budget_applies_across_lists_before_parsing() {
    let tight = Budget {
        max_operations: 2,
        ..DEFAULT_BUDGET
    };
    let garbage = batch(
        presentation(),
        interaction(json!([])),
        json!([1]),
        json!([2]),
        json!([3]),
    );
    assert_eq!(outcome(&run_with(garbage, &tight)).1, "operations");
    let three = remove_v2_and_its_cross_filter_target();
    assert_eq!(outcome(&run_with(three, &tight)).1, "operations");
    let mut one = remove_v2_and_its_cross_filter_target();
    one["interaction_ops"] = json!([]);
    one["presentation_ops"] = json!([]);
    assert_eq!(outcome(&run_with(one, &tight)).0, "ok");
}
