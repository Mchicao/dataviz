use dataviz_query_compiler::{MAX_INPUT, compile_bytes};
use serde_json::{Value, json};

fn field(name: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "entity": "", "children": []})
}

fn request(expression: Value) -> Value {
    json!({"protocol": 1, "dataset_name": "ledger", "fields": {"amount": "decimal"}, "metrics": {},
        "query": {"select": [{"expression": expression, "alias": "total"}], "filters": [],
        "group_by": [], "sort_by": [], "parameters": {}, "selections": []}})
}

fn run(request: &Value) -> Value {
    serde_json::from_slice(&compile_bytes(&serde_json::to_vec(request).unwrap())).unwrap()
}

#[test]
fn aggregate_and_typed_filter_preserve_parameter_text() {
    let mut input = request(json!({"kind": "agg", "name": "sum", "children": [field("amount")]}));
    input["query"]["filters"] = json!([{"op": "eq", "expression": field("amount"),
        "values": [{"type": "float", "value": "0.1"}]}]);
    let result = run(&input);
    assert_eq!(result["status"], "ok");
    assert_eq!(
        result["projections"],
        json!(["(SUM(\"amount\")) AS \"total\""])
    );
    assert_eq!(
        result["filter_sql"],
        "((\"amount\") IS NOT DISTINCT FROM ?)"
    );
    assert_eq!(
        result["filter_params"],
        json!([{"type": "decimal", "value": "0.1"}])
    );
    assert_eq!(result["order_sql"], "");
}

#[test]
fn malformed_oversized_and_unsupported_inputs_fail_closed() {
    for input in [b"{".to_vec(), vec![b' '; MAX_INPUT + 1], b"null".to_vec()] {
        let result: Value = serde_json::from_slice(&compile_bytes(&input)).unwrap();
        assert_ne!(result["status"], "ok");
        assert!(result.get("projections").is_none());
    }
    let input = request(json!({"kind": "unary", "op": "not", "children": [field("amount")]}));
    assert_eq!(run(&input)["status"], "unsupported");
}

#[test]
fn invalid_field_entity_is_not_coerced_to_an_unqualified_reference() {
    for malformed in [
        Value::Null,
        json!(false),
        json!(12),
        json!({"entity":"other"}),
        json!([]),
    ] {
        let mut expression = field("amount");
        expression["entity"] = malformed;
        let result = run(&request(expression));
        assert_eq!(result["status"], "invalid");
        assert!(result.get("projections").is_none());
    }
    let mut expression = field("amount");
    expression.as_object_mut().unwrap().remove("entity");
    assert_eq!(run(&request(expression))["status"], "invalid");
    let mut expression = field("amount");
    expression["entity"] = json!("other");
    assert_eq!(run(&request(expression))["status"], "unsupported");
    assert_eq!(run(&request(field("amount")))["status"], "ok");
}

#[test]
fn expansion_cycles_depth_and_ambiguous_sort_are_rejected() {
    let measure = json!({"kind": "measure_ref", "name": "loop", "children": []});
    let mut input = request(measure.clone());
    input["metrics"] = json!({"loop": measure});
    assert_eq!(run(&input)["status"], "unsupported");
    let mut expression = field("amount");
    for _ in 0..34 {
        expression = json!({"kind": "binary", "op": "add", "children": [expression,
            {"kind": "literal", "value": {"type": "int", "value": "1"}, "children": []}]});
    }
    assert_ne!(run(&request(expression))["status"], "ok");
    let mut input = request(field("amount"));
    input["query"]["select"] = json!([{"expression": field("amount"), "alias": "a"},
        {"expression": field("amount"), "alias": "b"}]);
    input["query"]["sort_by"] = json!([{"expression": field("amount"), "direction": "asc"}]);
    assert_eq!(run(&input)["status"], "unsupported");
}

#[test]
fn filter_expansion_stops_at_output_budget() {
    let name = "x".repeat(16_384);
    let mut input = request(field(&name));
    input["fields"] = json!({name.clone(): "string"});
    input["query"]["filters"] = json!([{"op": "in", "expression": field(&name),
        "values": vec![json!({"type": "string", "value": "a"}); 128]}]);
    assert_eq!(run(&input)["status"], "bounds");
}
