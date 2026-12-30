use dataviz_web_numeric_oracle::{PROTOCOL, handle};
use serde_json::{Value, json};

fn call(request: &Value) -> Value {
    let raw = serde_json::to_vec(request).unwrap_or_default();
    serde_json::from_slice(&handle(&raw)).unwrap_or(Value::Null)
}

fn rejected(raw: &[u8]) -> String {
    let response: Value = serde_json::from_slice(&handle(raw)).unwrap_or(Value::Null);
    assert_eq!(response["status"], "rejected");
    response["reason"].as_str().unwrap_or_default().to_owned()
}

fn visual_request(runtime: Value, rows: Value) -> Value {
    json!({
        "protocol": PROTOCOL,
        "op": "evaluate_visual",
        "visual": {
            "name": "v",
            "query": {
                "from_datasource": "ds",
                "group_by": [{"kind": "field_ref", "name": "k"}],
                "select": [{"alias": "x", "expression": {
                    "kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "v"}]
                }}]
            }
        },
        "runtime_result": runtime,
        "context": {"datasets": {"ds": {"rows": rows}}}
    })
}

#[test]
fn envelope_failures_are_rejected_with_reasons() {
    assert_eq!(rejected(b"[]"), "invalid_request");
    assert_eq!(
        rejected(br#"{"protocol":"other","op":"evaluate_visual"}"#),
        "protocol_mismatch"
    );
    assert_eq!(
        rejected(
            format!(
                r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","x":18446744073709551615}}"#
            )
            .as_bytes()
        ),
        "integer_out_of_range"
    );
}

#[test]
fn matching_groups_and_python_reprs() {
    let rows = json!([{"k": 1, "v": 1.0}, {"k": 1.0, "v": 2.0}, {"k": "a'\"\u{a0}", "v": 4.0}]);
    let runtime =
        json!({"field:k": [1, "a'\"\u{a0}", 2.5], "measure:x": [3.0, 662_100_177_658_617.2, 1.0]});
    let response = call(&visual_request(runtime, rows));
    assert_eq!(response["status"], "ok");
    let result = &response["result"];
    assert_eq!(result["status"], "mismatch");
    assert_eq!(result["groups"], 2);
    assert_eq!(
        result["differences"],
        json!([
            "extra group: (2.5,)",
            "measure:x ('a\\'\"\\xa0',): actual=662100177658617.2 expected=4.0"
        ])
    );
}

#[test]
fn repeated_group_rows_must_agree() {
    let rows = json!([{"k": "north", "v": 4}]);
    let repeated = json!({"field:k": ["north", "north"], "measure:x": [4, 4.0]});
    assert_eq!(
        call(&visual_request(repeated, rows.clone()))["result"]["status"],
        "match"
    );
    for values in [[1, 4], [4, 1]] {
        let conflict = json!({"field:k": ["north", "north"], "measure:x": values});
        let result = &call(&visual_request(conflict, rows.clone()))["result"];
        assert_eq!(result["status"], "mismatch");
        assert_eq!(
            result["differences"][0],
            format!(
                "conflicting duplicate group ('north',) for measure:x: first={} duplicate={}",
                values[0], values[1]
            ),
        );
    }
}

#[test]
fn python_exceptions_map_to_rejections() {
    let mut request = visual_request(Value::Null, json!([{"k": [1], "v": 1.0}]));
    let response = call(&request);
    assert_eq!(response["reason"], "python_type_error");
    request["context"] = json!([]);
    assert_eq!(call(&request)["reason"], "python_attribute_error");
}

#[test]
fn corpus_rollup_sums_cases() {
    let case = json!({"case_id": "c", "status": "match", "counts": {"match": 2, "mismatch": 1, "not_evaluable": 0},
        "checked_values": 7, "visuals": [{}, {}, {}]});
    let response = call(&json!({
        "protocol": PROTOCOL, "op": "summarize_corpus", "generated_at": "2026-11-16T00:00:00+00:00",
        "cases": [case.clone(), case]
    }));
    assert_eq!(
        response["result"]["totals"],
        json!({"demos": 2, "visuals": 6, "match": 4, "mismatch": 2, "not_evaluable": 0, "checked_values": 14})
    );
}

#[test]
fn strict_json_numbers_and_duplicate_keys() {
    assert_eq!(rejected(b"not-json"), "invalid_json");
    assert_eq!(
        rejected(
            format!(
                r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","x":18446744073709551616}}"#
            )
            .as_bytes()
        ),
        "integer_out_of_range"
    );
    assert_eq!(
        rejected(
            format!(
                r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","x":-9223372036854775809}}"#
            )
            .as_bytes()
        ),
        "integer_out_of_range"
    );
    assert_eq!(
        rejected(
            format!(r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","x":1e400}}"#).as_bytes()
        ),
        "invalid_json"
    );
    assert_eq!(
        rejected(
            format!(
                r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","op":"summarize_corpus"}}"#
            )
            .as_bytes()
        ),
        "json_duplicate_key"
    );
    assert_eq!(
        rejected(format!(r#"{{"protocol":"{PROTOCOL}","x":-0}}"#).as_bytes()),
        "unknown_op"
    );
    let raw_visual = |zero_token: &str| {
        let query = r#"{"from_datasource":"ds","group_by":[{"kind":"field_ref","name":"k"}],"select":[{"alias":"x","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"v"}]}}]}"#;
        let body = format!(
            r#"{{"protocol":"{PROTOCOL}","op":"evaluate_visual","visual":{{"name":"v","query":{query}}},"runtime_result":{{"field:k":[1,{zero_token}],"measure:x":[1.0,1.0]}},"context":{{"datasets":{{"ds":{{"rows":[{{"k":1,"v":1.0}}]}}}}}}}}"#
        );
        serde_json::from_slice::<Value>(&handle(body.as_bytes())).unwrap()
    };
    let neg_zero = raw_visual("-0");
    assert_eq!(neg_zero["status"], "ok");
    assert_eq!(
        neg_zero["result"]["differences"],
        json!(["extra group: (0,)"])
    );
    let neg_float = raw_visual("-0.0");
    assert_eq!(neg_float["status"], "ok");
    assert_eq!(
        neg_float["result"]["differences"],
        json!(["extra group: (-0.0,)"])
    );
}
