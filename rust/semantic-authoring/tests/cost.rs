use dataviz_semantic_authoring::{Budget, DEFAULT_BUDGET, PROTOCOL, handle_request};
use serde_json::{Value, json};

fn run(request: Value) -> Value {
    run_with(request, &DEFAULT_BUDGET)
}

fn run_with(request: Value, budget: &Budget) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    serde_json::from_slice(&handle_request(&bytes, budget)).unwrap()
}

fn status(response: &Value, expected: &str, code: &str) {
    assert_eq!(
        (
            response["status"].as_str().unwrap_or(""),
            response["code"].as_str().unwrap_or("")
        ),
        (expected, code),
        "{response}"
    );
}

fn spec(points: i64, layers: Value) -> Value {
    json!({"schema_version": "1.0.0", "max_data_points": points, "layers": layers})
}

fn layer(mark: &str, x: &str, y: &str) -> Value {
    json!({"mark": mark, "x_role": x, "y_role": y})
}

fn estimate_request(spec_value: Value) -> Value {
    json!({
        "protocol": PROTOCOL,
        "operation": "estimate_custom_visual",
        "spec": spec_value,
        "page_id": "página-1",
        "visual_id": "viz-ünicode",
        "operation_kind": "add",
        "render_unit_budget": 5000,
        "query_cell_budget": 20000,
    })
}

fn visual(visual_id: &str, intent: &str, spec_value: Option<Value>) -> Value {
    let mut properties = json!({});
    if let Some(spec_value) = spec_value {
        properties["custom_visual_spec"] = spec_value;
    }
    json!({
        "visual_id": visual_id,
        "intent": intent,
        "properties": properties,
    })
}

fn visual_op(page_id: &str, kind: &str, name: &str, payload: Value) -> Value {
    json!({
        "kind": kind,
        "target": "visual",
        "name": name,
        "page_id": page_id,
        "payload": payload,
    })
}

fn page_op(kind: &str, name: &str, visuals: Vec<Value>) -> Value {
    json!({
        "kind": kind,
        "target": "page",
        "name": name,
        "payload": {
            "page_id": name,
            "name": name,
            "visuals": visuals,
        },
    })
}

fn report_request(ops: Vec<Value>) -> Value {
    json!({
        "protocol": PROTOCOL,
        "operation": "estimate_presentation_operations",
        "ops": ops,
        "render_unit_budget": 5000,
        "query_cell_budget": 20000,
    })
}

fn estimate_of(response: &Value) -> &Value {
    &response["estimate"]
}

#[test]
fn estimate_uses_unique_roles_and_layer_units() {
    let response = run(estimate_request(spec(
        1000,
        json!([
            layer("bar", "x_axis", "y_axis"),
            {"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": true},
            {"mark": "area", "x_role": "x_axis", "y_role": "y_axis", "show_points": false},
            {"mark": "point", "x_role": "color", "y_role": "size"},
        ]),
    )));
    assert_eq!(response["status"], "ok");
    let estimate = estimate_of(&response);
    assert_eq!(estimate["estimated_query_cells"], 1000 * 4);
    assert_eq!(estimate["estimated_render_units"], 1000 * (1 + 2 + 1 + 1));
    assert_eq!(
        estimate["referenced_roles"],
        json!(["color", "size", "x_axis", "y_axis"])
    );
    assert_eq!(estimate["layer_count"], 4);
    assert_eq!(estimate["level"], "normal");
    assert_eq!(estimate["requires_user_confirmation"], false);
    assert_eq!(estimate["page_id"], "página-1");
    assert_eq!(estimate["visual_id"], "viz-ünicode");
    assert_eq!(estimate["operation"], "add");
}

#[test]
fn estimate_marks_high_only_strictly_over_budget() {
    let at_budget = run(estimate_request(spec(
        2500,
        json!([{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": true}]),
    )));
    assert_eq!(estimate_of(&at_budget)["estimated_render_units"], 5000);
    assert_eq!(estimate_of(&at_budget)["level"], "normal");
    let over = run(estimate_request(spec(
        2501,
        json!([{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": true}]),
    )));
    assert_eq!(estimate_of(&over)["estimated_render_units"], 5002);
    assert_eq!(estimate_of(&over)["level"], "high");
    assert_eq!(estimate_of(&over)["requires_user_confirmation"], true);
    let query_over = run(estimate_request(spec(
        10001,
        json!([layer("bar", "x_axis", "y_axis")]),
    )));
    assert_eq!(estimate_of(&query_over)["estimated_query_cells"], 20002);
    assert_eq!(estimate_of(&query_over)["level"], "high");
}

#[test]
fn estimate_rejects_invalid_specs_and_budgets() {
    let unknown_key = run(estimate_request(spec(
        10,
        json!([{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis", "extra": 1}]),
    )));
    status(&unknown_key, "invalid", "invalid_custom_visual_spec");
    let float_points = run(estimate_request(json!({
        "schema_version": "1.0.0", "max_data_points": 10.5,
        "layers": [layer("bar", "x_axis", "y_axis")]
    })));
    status(&float_points, "invalid", "invalid_custom_visual_spec");
    let bool_budget = estimate_request(spec(10, json!([layer("bar", "x_axis", "y_axis")])));
    let mut bool_budget = bool_budget;
    bool_budget["render_unit_budget"] = json!(true);
    status(&run(bool_budget), "invalid", "invalid_request");
    let big_budget = estimate_request(spec(10, json!([layer("bar", "x_axis", "y_axis")])));
    let mut big_budget = big_budget;
    big_budget["query_cell_budget"] = serde_json::from_str::<Value>("9223372036854775808").unwrap();
    status(&run(big_budget), "invalid", "budget_out_of_range");
}

#[test]
fn estimate_rejects_unknown_request_keys() {
    let mut request = estimate_request(spec(10, json!([layer("bar", "x_axis", "y_axis")])));
    request["surprise"] = json!(1);
    status(&run(request), "invalid", "invalid_request");
}

#[test]
fn report_skips_removed_ordinary_and_missing_specs() {
    let response = run(report_request(vec![
        visual_op(
            "page-1",
            "add",
            "viz-1",
            visual(
                "viz-1",
                "custom_visual",
                Some(spec(1000, json!([layer("bar", "x_axis", "y_axis")]))),
            ),
        ),
        json!({"kind": "remove", "target": "visual", "name": "gone", "page_id": "page-1", "payload": null}),
        visual_op("page-1", "update", "plain", visual("plain", "bar", None)),
        visual_op(
            "page-1",
            "update",
            "smuggled",
            visual(
                "smuggled",
                "bar",
                Some(spec(50000, json!([layer("bar", "x_axis", "y_axis")]))),
            ),
        ),
    ]));
    assert_eq!(response["status"], "ok");
    let report = &response["report"];
    assert_eq!(report["visuals"].as_array().unwrap().len(), 1);
    assert_eq!(report["totals"]["custom_visual_count"], 1);
    assert_eq!(report["totals"]["estimated_query_cells"], 2000);
    assert_eq!(report["level"], "normal");
    assert_eq!(report["warnings"].as_array().unwrap().len(), 1);
}

#[test]
fn report_walks_page_visuals_in_order_and_aggregates_totals() {
    let response = run(report_request(vec![
        page_op(
            "add",
            "page-a",
            vec![
                visual(
                    "viz-low",
                    "custom_visual",
                    Some(spec(100, json!([layer("bar", "x_axis", "y_axis")]))),
                ),
                visual(
                    "viz-high",
                    "custom_visual",
                    Some(spec(50000, json!([layer("bar", "x_axis", "y_axis")]))),
                ),
            ],
        ),
        visual_op(
            "page-b",
            "update",
            "viz-c",
            visual(
                "viz-c",
                "custom_visual",
                Some(spec(
                    10,
                    json!([{"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "show_points": true}]),
                )),
            ),
        ),
    ]));
    assert_eq!(response["status"], "ok");
    let report = &response["report"];
    let visuals = report["visuals"].as_array().unwrap();
    assert_eq!(
        visuals
            .iter()
            .map(|visual| visual["visual_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["viz-low", "viz-high", "viz-c"]
    );
    assert_eq!(visuals[0]["page_id"], "page-a");
    assert_eq!(visuals[1]["page_id"], "page-a");
    assert_eq!(visuals[2]["page_id"], "page-b");
    assert_eq!(visuals[2]["operation"], "update");
    assert_eq!(report["totals"]["custom_visual_count"], 3);
    assert_eq!(report["totals"]["estimated_query_cells"], 100_200 + 20);
    assert_eq!(report["totals"]["estimated_render_units"], 50_100 + 20);
    assert_eq!(report["level"], "high");
    assert_eq!(report["requires_user_confirmation"], true);
    assert_eq!(visuals[0]["level"], "normal");
    assert_eq!(visuals[1]["level"], "high");
}

#[test]
fn report_without_custom_visuals_is_empty() {
    let response = run(report_request(vec![visual_op(
        "page-1",
        "add",
        "plain",
        visual("plain", "bar", None),
    )]));
    let report = &response["report"];
    assert_eq!(report["visuals"], json!([]));
    assert_eq!(report["totals"]["custom_visual_count"], 0);
    assert_eq!(report["level"], "normal");
    assert_eq!(report["warnings"], json!([]));
}

#[test]
fn report_rejects_invalid_operations_and_budgets() {
    let bad_spec = run(report_request(vec![visual_op(
        "page-1",
        "add",
        "viz-1",
        visual(
            "viz-1",
            "custom_visual",
            Some(json!({"schema_version": "9.9.9"})),
        ),
    )]));
    status(&bad_spec, "invalid", "invalid_custom_visual_spec");
    let mut bad_budget = report_request(vec![]);
    bad_budget["render_unit_budget"] = json!(1.5);
    status(&run(bad_budget), "invalid", "invalid_request");
    let empty_ops = run(report_request(vec![]));
    assert_eq!(empty_ops["status"], "ok");
    assert_eq!(empty_ops["report"]["visuals"], json!([]));
}

#[test]
fn report_rejects_huge_integers_in_payload_properties() {
    let mut properties = json!({});
    properties["big"] = serde_json::from_str::<Value>("9223372036854775808").unwrap();
    let mut plain = visual("big", "bar", None);
    plain["properties"] = properties;
    let response = run(report_request(vec![visual_op(
        "page-1", "add", "big", plain,
    )]));
    status(&response, "bounds", "int_bits");
}

#[test]
fn estimate_rejects_huge_integers_before_spec_parsing() {
    let mut request = estimate_request(spec(10, json!([layer("bar", "x_axis", "y_axis")])));
    request["spec"]["extra"] = serde_json::from_str::<Value>("-9223372036854775809").unwrap();
    let response = run(request);
    status(&response, "bounds", "int_bits");
}

#[test]
fn report_rejects_output_expansion_over_tight_output_budget() {
    let visuals: Vec<Value> = (0..3)
        .map(|index| {
            visual(
                &format!("viz-{index}"),
                "custom_visual",
                Some(spec(100, json!([layer("bar", "x_axis", "y_axis")]))),
            )
        })
        .collect();
    let request = report_request(vec![page_op("add", "page-a", visuals)]);
    let tight = Budget {
        max_output_bytes: 512,
        ..DEFAULT_BUDGET
    };
    status(&run_with(request.clone(), &tight), "bounds", "output_bytes");
    assert_eq!(run(request)["status"], "ok");
}

#[test]
fn report_rejects_tight_work_budget() {
    let request = report_request(vec![page_op(
        "add",
        "page-a",
        vec![visual(
            "viz-1",
            "custom_visual",
            Some(spec(100, json!([layer("bar", "x_axis", "y_axis")]))),
        )],
    )]);
    let tight = Budget {
        max_work: 4,
        ..DEFAULT_BUDGET
    };
    status(&run_with(request, &tight), "bounds", "work");
}

#[test]
fn report_rejects_tight_depth_budget() {
    let mut nested = json!({"leaf": 1});
    for _ in 0..64 {
        nested = json!({"child": nested});
    }
    let mut payload_visual = visual("deep", "custom_visual", None);
    payload_visual["properties"]["deep"] = nested;
    let request = report_request(vec![visual_op("page-1", "add", "deep", payload_visual)]);
    let tight = Budget {
        max_depth: 16,
        ..DEFAULT_BUDGET
    };
    status(&run_with(request, &tight), "bounds", "depth");
}

#[test]
fn preflight_value_rejects_tight_scalar_byte_budget() {
    let budget = Budget {
        max_input_bytes: 1024,
        ..DEFAULT_BUDGET
    };
    let error =
        dataviz_semantic_authoring::cost::cost_preflight_value(&json!("x".repeat(2048)), &budget)
            .unwrap_err();
    assert_eq!(
        (error.status.as_str(), error.code),
        ("bounds", "scalar_bytes")
    );
    assert!(
        dataviz_semantic_authoring::cost::cost_preflight_value(&json!("x".repeat(64)), &budget,)
            .is_ok()
    );
}

#[test]
fn report_admission_accounts_for_repeated_page_identifiers() {
    let page = "x".repeat(4096);
    let visuals = (0..10)
        .map(|i| {
            visual(
                &format!("v{i}"),
                "custom_visual",
                Some(spec(10, json!([layer("bar", "x_axis", "y_axis")]))),
            )
        })
        .collect();
    let operation = dataviz_semantic_authoring::presentation::PresentationOperation::parse(
        &page_op("add", &page, visuals),
    )
    .unwrap();
    let budget = Budget {
        max_output_bytes: 8192,
        ..DEFAULT_BUDGET
    };
    let result = dataviz_semantic_authoring::cost::cost_preflight_operations(&[operation], &budget);
    assert_eq!(result.unwrap_err().code, "output_bytes");
}

#[test]
fn report_work_budget_is_shared_across_operations() {
    let mut payload = visual("v", "bar", None);
    payload["properties"]["items"] = json!(vec![Value::Null; 20]);
    let operation = dataviz_semantic_authoring::presentation::PresentationOperation::parse(
        &visual_op("p", "add", "v", payload),
    )
    .unwrap();
    let budget = Budget {
        max_work: 160,
        ..DEFAULT_BUDGET
    };
    assert!(
        dataviz_semantic_authoring::cost::cost_preflight_operations(
            std::slice::from_ref(&operation),
            &budget
        )
        .is_ok()
    );
    let result = dataviz_semantic_authoring::cost::cost_preflight_operations(
        &[operation.clone(), operation],
        &budget,
    );
    assert_eq!(result.unwrap_err().code, "work");
}
