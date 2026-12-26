use dataviz_semantic_authoring::{Budget, DEFAULT_BUDGET, PROTOCOL, handle_request};
use serde_json::{Value, json};

fn field_ref(entity: &str, name: &str) -> Value {
    json!({"kind": "field_ref", "entity": entity, "name": name})
}

fn field(name: &str, expression: Option<Value>) -> Value {
    json!({"name": name, "data_type": "decimal", "expression": expression})
}

fn model(entities: Value, metrics: Value) -> Value {
    json!({"schema_version": "2.0.0", "name": "synthetic", "entities": entities, "metrics": metrics})
}

fn base() -> Value {
    model(
        json!([{"name": "sales", "fields": [field("raw", None), field("other", None)]}]),
        json!([{"name": "Total", "expression": {"kind": "agg", "name": "sum", "children": [field_ref("sales", "raw")]}}]),
    )
}

fn run_with(request: Value, budget: &Budget) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    serde_json::from_slice(&handle_request(&bytes, budget)).unwrap()
}

fn run(request: Value) -> Value {
    run_with(request, &DEFAULT_BUDGET)
}

fn materialize(model: Value, ops: Value) -> Value {
    run(json!({"protocol": PROTOCOL, "operation": "materialize", "model": model, "ops": ops}))
}

fn outcome(response: &Value) -> (String, String) {
    let text = |key: &str| response[key].as_str().unwrap_or("").to_owned();
    (text("status"), text("code"))
}

fn status(response: &Value, expected: &str, code: &str) {
    assert_eq!(
        outcome(response),
        (expected.to_owned(), code.to_owned()),
        "{response}"
    );
}

fn metric(name: &str, expression: Value) -> Value {
    json!({"name": name, "expression": expression})
}

fn op(kind: &str, target: &str, name: &str, payload: Value) -> Value {
    json!({"kind": kind, "target": target, "name": name, "payload": payload})
}

#[test]
fn materialize_preserves_large_integers_and_bool_literals() {
    let big = json!({"kind": "literal", "value": serde_json::from_str::<Value>("123456789012345678901234567890").unwrap()});
    let flag = json!({"kind": "literal", "value": true});
    let ops = json!([
        op("add", "metric", "Big", metric("Big", big)),
        op("add", "metric", "Flag", metric("Flag", flag)),
    ]);
    let response = materialize(base(), ops);
    status(&response, "ok", "");
    let rendered = serde_json::to_string(&response["model"]["metrics"]).unwrap();
    assert!(rendered.contains("123456789012345678901234567890"));
    assert_eq!(
        response["model"]["metrics"][2]["expression"]["value"],
        json!(true)
    );
}

#[test]
fn duplicate_and_missing_identities_are_rejected() {
    let duplicate = materialize(
        base(),
        json!([op(
            "add",
            "metric",
            "Total",
            metric("Total", field_ref("sales", "raw"))
        )]),
    );
    status(&duplicate, "rejected", "duplicate_identity");
    assert_eq!(
        duplicate["message"],
        json!("cannot add metric 'Total': already exists")
    );
    let missing = materialize(
        base(),
        json!([{"kind": "remove", "target": "filter", "name": "Nope"}]),
    );
    status(&missing, "rejected", "missing_identity");
    assert_eq!(
        missing["message"],
        json!("cannot remove filter 'Nope': not found")
    );
}

#[test]
fn remove_then_add_appends_like_python_dicts() {
    let entities = json!([
        {"name": "a", "fields": [field("x", None)]},
        {"name": "b", "fields": [field("y", None)]},
    ]);
    let ops = json!([
        {"kind": "remove", "target": "entity", "name": "a"},
        op("add", "entity", "a", json!({"name": "a", "fields": [field("x", None)]})),
    ]);
    let response = materialize(model(entities, json!([])), ops);
    status(&response, "ok", "");
    let names: Vec<&str> = response["model"]["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["b", "a"]);
}

#[test]
fn opaque_bodies_are_preserved_but_never_introduced_or_modified() {
    let opaque = |body: &str| json!({"kind": "opaque", "name": "dax", "value": body});
    let legacy = model(
        json!([{"name": "sales", "fields": [field("raw", None)]}]),
        json!([metric("Legacy", opaque("SUM(sales[raw])"))]),
    );
    let keep = json!([op(
        "update",
        "metric",
        "Legacy",
        json!({"name": "Legacy", "expression": opaque("SUM(sales[raw])"), "description": "kept"})
    )]);
    status(&materialize(legacy.clone(), keep), "ok", "");
    let modify = json!([op(
        "update",
        "metric",
        "Legacy",
        metric("Legacy", opaque("SUM(sales[raw]) * 2"))
    )]);
    status(
        &materialize(legacy.clone(), modify),
        "rejected",
        "opaque_guard",
    );
    let introduce = json!([op(
        "add",
        "metric",
        "New",
        metric("New", opaque("SUM(sales[raw])"))
    )]);
    status(
        &materialize(legacy.clone(), introduce),
        "rejected",
        "opaque_guard",
    );
    let field_injection = json!([op(
        "update",
        "entity",
        "sales",
        json!({"name": "sales", "fields": [field("raw", Some(opaque("1")))]})
    )]);
    status(
        &materialize(legacy.clone(), field_injection),
        "rejected",
        "opaque_guard",
    );
    let sql = json!([op(
        "add",
        "metric",
        "Sql",
        metric("Sql", opaque("  SELECT * FROM t"))
    )]);
    status(&materialize(legacy, sql), "invalid", "invalid_operation");
}

#[test]
fn cycles_distinguish_cross_entity_fields_with_the_same_name() {
    let pair = |a_ref: Value, b_ref: Value| {
        json!([
            op(
                "add",
                "entity",
                "a",
                json!({"name": "a", "fields": [field("raw", None), field("v", Some(a_ref))]})
            ),
            op(
                "add",
                "entity",
                "b",
                json!({"name": "b", "fields": [field("raw", None), field("v", Some(b_ref))]})
            ),
        ])
    };
    let acyclic = materialize(base(), pair(field_ref("b", "v"), field_ref("b", "raw")));
    status(&acyclic, "ok", "");
    let cyclic = materialize(base(), pair(field_ref("b", "v"), field_ref("a", "v")));
    status(&cyclic, "rejected", "cycle");
    assert!(
        cyclic["message"]
            .as_str()
            .unwrap()
            .starts_with("Cyclic expression dependency: [")
    );
    let unqualified = materialize(
        base(),
        pair(
            json!({"kind": "field_ref", "name": "v"}),
            field_ref("b", "raw"),
        ),
    );
    status(&unqualified, "rejected", "cycle");
}

#[test]
fn entity_less_metric_references_fan_out_and_set_membership_uses_the_target_field() {
    let entities = json!([{"name": "sales", "fields": [field("raw", None)]}]);
    let fanout = json!([
        op(
            "add",
            "metric",
            "M",
            metric("M", json!({"kind": "field_ref", "name": "calc"}))
        ),
        op(
            "update",
            "entity",
            "sales",
            json!({"name": "sales", "fields": [field("raw", None), field("calc", Some(json!({"kind": "measure_ref", "name": "M"})))]})
        ),
    ]);
    status(
        &materialize(model(entities.clone(), json!([])), fanout),
        "rejected",
        "cycle",
    );
    let with_set = json!({"schema_version": "2.0.0", "name": "synthetic", "entities": entities,
        "parameters": [{"name": "picked", "data_type": "string", "is_set": true, "default_value": ["x"]}]});
    let membership =
        json!({"kind": "set_membership", "name": "picked", "entity": "flag", "value": ["x"]});
    let self_membership = json!([op(
        "update",
        "entity",
        "sales",
        json!({"name": "sales", "fields": [field("raw", None), field("flag", Some(membership))]})
    )]);
    status(&materialize(with_set, self_membership), "rejected", "cycle");
}

#[test]
fn untouched_legacy_cycles_are_preserved_unless_an_operation_reaches_them() {
    let legacy = model(
        json!([{"name": "sales", "fields": [field("raw", None), field("a", Some(field_ref("sales", "b"))), field("b", Some(field_ref("sales", "a")))]}]),
        json!([]),
    );
    let unrelated = json!([op(
        "add",
        "metric",
        "Total",
        metric("Total", field_ref("sales", "raw"))
    )]);
    status(&materialize(legacy.clone(), unrelated), "ok", "");
    let reaching = json!([op(
        "add",
        "metric",
        "Uses",
        metric("Uses", field_ref("sales", "a"))
    )]);
    status(&materialize(legacy, reaching), "rejected", "cycle");
}

#[test]
fn post_apply_model_invariants_reject_dangling_references() {
    let response = materialize(
        base(),
        json!([{"kind": "remove", "target": "entity", "name": "sales"}]),
    );
    status(&response, "rejected", "model_invariant");
    assert_eq!(
        response["message"],
        json!("metric 'Total': references unknown entity 'sales'")
    );
}

#[test]
fn noncanonical_and_unknown_inputs_fail_closed() {
    let mut extra = base();
    extra["evidence"] = json!({"kept": false});
    status(&materialize(extra, json!([])), "invalid", "invalid_model");
    let noncanonical = json!([op(
        "update",
        "entity",
        "sales",
        json!({"name": "sales", "fields": [{"name": "raw", "hidden": "yes"}]})
    )]);
    status(
        &materialize(base(), noncanonical),
        "invalid",
        "invalid_operation",
    );
    status(
        &run(json!({"protocol": "other", "operation": "diff"})),
        "invalid",
        "invalid_protocol",
    );
    let garbage =
        serde_json::from_slice::<Value>(&handle_request(b"{\"protocol\":", &DEFAULT_BUDGET))
            .unwrap();
    status(&garbage, "invalid", "invalid_json");
}

#[test]
fn budgets_are_enforced_before_semantic_work() {
    let mut nested = field_ref("sales", "raw");
    for _ in 0..200 {
        nested = json!({"kind": "unary", "op": "neg", "children": [nested]});
    }
    let deep = json!([op("add", "metric", "Deep", metric("Deep", nested))]);
    status(&materialize(base(), deep), "bounds", "depth");
    let tight = Budget {
        max_operations: 1,
        ..DEFAULT_BUDGET
    };
    let two = json!([
        op("add", "metric", "A", metric("A", field_ref("sales", "raw"))),
        op("add", "metric", "B", metric("B", field_ref("sales", "raw"))),
    ]);
    let request =
        json!({"protocol": PROTOCOL, "operation": "materialize", "model": base(), "ops": two});
    status(&run_with(request.clone(), &tight), "bounds", "operations");
    let small = Budget {
        max_input_bytes: 16,
        ..DEFAULT_BUDGET
    };
    status(&run_with(request.clone(), &small), "bounds", "input_bytes");
    let output = Budget {
        max_output_bytes: 64,
        ..DEFAULT_BUDGET
    };
    status(&run_with(request, &output), "bounds", "output_bytes");
}

#[test]
fn preview_returns_the_model_and_ordered_changes() {
    let ops = json!([
        op(
            "add",
            "metric",
            "New",
            metric("New", field_ref("sales", "raw"))
        ),
        op(
            "update",
            "metric",
            "Total",
            json!({"name": "Total", "expression": {"kind": "agg", "name": "max", "children": [field_ref("sales", "raw")]}})
        ),
    ]);
    let response =
        run(json!({"protocol": PROTOCOL, "operation": "preview", "model": base(), "ops": ops}));
    status(&response, "ok", "");
    assert_eq!(
        response["changes"],
        json!([
            {"target": "metric", "name": "New", "kind": "added"},
            {"target": "metric", "name": "Total", "kind": "changed"},
        ])
    );
    assert_eq!(response["model"]["metrics"].as_array().unwrap().len(), 2);
}

#[test]
fn a_context_filter_keeps_its_flag_through_edits() {
    let filter = |context: Value| {
        let mut payload = json!({"name": "recent", "target": field_ref("sales", "raw"),
            "operator": "gte", "values": [1], "viewer_locked": true});
        if !context.is_null() {
            payload["context"] = context;
        }
        payload
    };
    let added = materialize(
        base(),
        json!([op("add", "filter", "recent", filter(json!(true)))]),
    );
    status(&added, "ok", "");
    let mut stored = added["model"]["filters"][0].clone();
    assert_eq!(stored["context"], true);
    stored["viewer_locked"] = json!(false);
    let edited = materialize(
        added["model"].clone(),
        json!([op("update", "filter", "recent", stored)]),
    );
    status(&edited, "ok", "");
    assert_eq!(edited["model"]["filters"][0]["context"], true);
    assert_eq!(edited["model"]["filters"][0]["viewer_locked"], false);
    for normal in [Value::Null, json!(false)] {
        let response = materialize(
            base(),
            json!([op("add", "filter", "recent", filter(normal))]),
        );
        status(&response, "ok", "");
        assert!(response["model"]["filters"][0].get("context").is_none());
    }
    let refused = materialize(
        base(),
        json!([op("add", "filter", "recent", filter(json!("true")))]),
    );
    assert_eq!(refused["status"], "invalid");
    assert!(
        refused.to_string().contains("context must be a boolean"),
        "{refused}"
    );
}
