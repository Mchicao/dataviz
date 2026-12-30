use dataviz_semantic_authoring::model::{SemanticModel, Target};
use dataviz_semantic_authoring::{DEFAULT_BUDGET, PROTOCOL, handle_request};
use serde::Deserialize;
use serde_json::{Value, json};

fn run(request: Value) -> Value {
    let bytes = serde_json::to_vec(&request).unwrap();
    let response = handle_request(&bytes, &DEFAULT_BUDGET);
    let mut deserializer = serde_json::Deserializer::from_slice(&response);
    deserializer.disable_recursion_limit();
    Value::deserialize(&mut deserializer).unwrap()
}

fn outcome(response: &Value) -> (&str, &str, &str) {
    let text = |key: &str| response[key].as_str().unwrap_or("");
    (text("status"), text("code"), text("message"))
}

fn visual(id: &str, properties: Value) -> Value {
    json!({
        "visual_id": id, "intent": "bar", "geometry": {"x": 1, "y": 2.5, "width": 400.0, "z_index": 3},
        "bindings": [{"binding_id": format!("{id}-b"), "field_name": "Sales", "role": "y_axis",
                      "aggregation": 7, "format_string": null}],
        "properties": properties,
    })
}

fn page(id: &str, visuals: Value) -> Value {
    json!({"page_id": id, "name": id, "visuals": visuals})
}

fn presentation(pages: Value) -> Value {
    json!({"schema_version": "1.0.0", "doc_id": "doc", "pages": pages})
}

fn materialize_presentation(document: Value, ops: Value) -> Value {
    run(
        json!({"protocol": PROTOCOL, "operation": "materialize_presentation",
               "presentation": document, "ops": ops}),
    )
}

fn visual_op(kind: &str, page_id: &str, id: &str, payload: Value) -> Value {
    json!({"kind": kind, "target": "visual", "name": id, "page_id": page_id, "payload": payload})
}

fn base_presentation() -> Value {
    presentation(json!([
        page(
            "p1",
            json!([
                visual(
                    "v1",
                    json!({"query_unavailable_reason": "report filter has no exact query translation"})
                ),
                visual("v2", json!({})),
            ])
        ),
        page("p2", json!([])),
    ]))
}

#[test]
fn a_new_field_repairs_only_missing_field_guards() {
    for (reason, blocked) in [
        (
            "the data source no longer has a field that this visual uses",
            false,
        ),
        ("report filter has no exact query translation", true),
    ] {
        let mut doc = base_presentation();
        doc["pages"][0]["visuals"][0]["properties"]["query_unavailable_reason"] = json!(reason);
        let mut edited = visual("v1", json!({}));
        edited["bindings"][0]["field_name"] = json!("Profit");
        let response =
            materialize_presentation(doc, json!([visual_op("update", "p1", "v1", edited)]));
        assert_eq!(outcome(&response).0, "ok");
        assert_eq!(
            response["presentation"]["pages"][0]["visuals"][0]["properties"]
                .get("query_unavailable_reason")
                .is_some(),
            blocked
        );
    }
}

fn visual_ids(response: &Value, page: usize) -> Vec<&str> {
    response["presentation"]["pages"][page]["visuals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|visual| visual["visual_id"].as_str().unwrap())
        .collect()
}

#[test]
fn presentation_ops_preserve_order_numbers_and_blocked_queries() {
    let updated = visual("v2", json!({"note": "kept"}));
    let response = materialize_presentation(
        base_presentation(),
        json!([
            visual_op("remove", "p1", "v2", Value::Null),
            visual_op("add", "p1", "v2", updated),
            visual_op("add", "p2", "v3", visual("v3", json!({}))),
            {"kind": "add", "target": "page", "name": "p3", "page_id": null, "payload": page("p3", json!([]))},
        ]),
    );
    assert_eq!(outcome(&response).0, "ok", "{response}");
    assert_eq!(visual_ids(&response, 0), ["v1", "v2"]);
    assert_eq!(visual_ids(&response, 1), ["v3"]);
    let first = &response["presentation"]["pages"][0]["visuals"][0];
    assert_eq!(
        first["properties"]["query_unavailable_reason"],
        json!("report filter has no exact query translation")
    );
    let geometry = serde_json::to_string(&first["geometry"]).unwrap();
    assert!(
        geometry.contains(r#""x":1,"y":2.5,"width":400.0"#),
        "{geometry}"
    );
    assert!(geometry.contains(r#""z_index":3"#), "{geometry}");
    assert_eq!(first["bindings"][0]["aggregation"], json!(7));
    assert_eq!(response["presentation"]["pages"][2]["page_id"], json!("p3"));
}

#[test]
fn presentation_identity_failures_reject_before_any_change() {
    let cases = [
        (
            visual_op("add", "p1", "v1", visual("v1", json!({}))),
            "duplicate_identity",
            "cannot add visual 'v1' on page 'p1': already exists",
        ),
        (
            visual_op("update", "p1", "zz", visual("zz", json!({}))),
            "missing_identity",
            "cannot update visual 'zz' on page 'p1': not found",
        ),
        (
            visual_op("remove", "nope", "v1", Value::Null),
            "missing_identity",
            "cannot remove visual: page 'nope' not found",
        ),
        (
            json!({"kind": "remove", "target": "page", "name": "p9", "page_id": null, "payload": null}),
            "missing_identity",
            "cannot remove page 'p9': not found",
        ),
        (
            json!({"kind": "update", "target": "page", "name": "p2", "page_id": null,
                "payload": page("p2", json!([visual("d", json!({})), visual("d", json!({}))]))}),
            "presentation_invariant",
            "Duplicate visual_id 'd' in page 'p2'",
        ),
    ];
    for (op, code, message) in cases {
        let response = materialize_presentation(base_presentation(), json!([op]));
        assert_eq!(outcome(&response), ("rejected", code, message));
    }
}

#[test]
fn replacing_a_measure_moves_repeats_and_preserves_independent_choices() {
    use dataviz_semantic_authoring::{
        BatchRequest, PresentationOperation, SemanticModel, batch::materialize_agent_batch,
        parse_presentation,
    };
    let model = json!({"schema_version":"2.0.0","name":"sales","entities":[{"name":"orders","fields":[{"name":"Region"},{"name":"Sales"},{"name":"Profit"},{"name":"Margin"},{"name":"Units"}]}]});
    let mut v = visual("v", json!({"sort_by_columns":{"x":"measure:Sales"}}));
    v["bindings"] = json!([
        {"binding_id":"x","field_name":"Region","role":"y_axis","sort_order":"desc"},
        {"binding_id":"m","field_name":"Sales","role":"x_axis","aggregation":"sum"},
        {"binding_id":"l","field_name":"Sales","role":"label","aggregation":"sum","format_string":"0%"},
        {"binding_id":"t","field_name":"Sales","role":"tooltip","aggregation":"avg"},
        {"binding_id":"c","field_name":"Margin","role":"color"},
        {"binding_id":"s","field_name":"Sales","role":"size","aggregation":"sum"}
    ]);
    let doc = presentation(json!([page("p", json!([v]))]));
    v["bindings"][1]["field_name"] = json!("Profit");
    v["bindings"][5]["field_name"] = json!("Units");
    for op in [
        visual_op("update", "p", "v", v.clone()),
        json!({"kind":"update","target":"page","name":"p","payload":page("p",json!([v]))}),
    ] {
        let batch = materialize_agent_batch(
            BatchRequest {
                semantic: SemanticModel::parse(&model).unwrap(),
                presentation: Some(parse_presentation(&doc).unwrap()),
                interaction: None,
                semantic_ops: vec![],
                interaction_ops: vec![],
                presentation_ops: vec![PresentationOperation::parse(&op).unwrap()],
            },
            &DEFAULT_BUDGET,
        )
        .unwrap();
        let saved = &batch.presentation.as_ref().unwrap()["pages"][0]["visuals"][0];
        let payload = batch.presentation_ops[0].payload.as_ref().unwrap();
        assert_eq!(payload.get("visuals").map_or(payload, |v| &v[0]), saved);
        assert_eq!(
            saved["properties"]["sort_by_columns"]["x"],
            "measure:Profit"
        );
        assert_eq!(saved["bindings"][2]["format_string"], Value::Null);
        for (i, field) in ["Region", "Profit", "Profit", "Sales", "Margin", "Units"]
            .iter()
            .enumerate()
        {
            assert_eq!(saved["bindings"][i]["field_name"], *field);
        }
    }
}

#[test]
fn editor_draft_preserves_a_separately_drawn_label_with_null_aggregation() {
    let mut v = visual("v", json!({}));
    v["bindings"] = json!([
        {"binding_id":"m","field_name":"Total","role":"value","aggregation":null},
        {"binding_id":"l","field_name":"Total","role":"label","aggregation":null}
    ]);
    let doc = presentation(json!([page("p", json!([v]))]));
    v["bindings"][0]["field_name"] = json!("Sales");
    let ops = json!([visual_op("update", "p", "v", v)]);
    let draft = materialize_presentation(doc.clone(), ops.clone());
    let batch = run(
        json!({"protocol":PROTOCOL,"operation":"materialize_batch","semantic":semantic(),"presentation":doc,"presentation_ops":ops,"interaction":null,"semantic_ops":[],"interaction_ops":[]}),
    );
    for result in [draft, batch] {
        let bindings = &result["presentation"]["pages"][0]["visuals"][0]["bindings"];
        assert_eq!(bindings[0]["field_name"], "Sales", "{result}");
        assert_eq!(bindings[1]["field_name"], "Total");
    }
}

#[test]
fn replacing_visual_or_page_cannot_omit_an_existing_query_guard() {
    let replacement = visual("v1", json!({"note": "edited"}));
    for operation in [
        visual_op("update", "p1", "v1", replacement.clone()),
        json!({"kind": "update", "target": "page", "name": "p1", "page_id": null,
               "payload": page("p1", json!([replacement]))}),
    ] {
        let response = materialize_presentation(base_presentation(), json!([operation]));
        assert_eq!(outcome(&response).0, "ok", "{response}");
        let properties = &response["presentation"]["pages"][0]["visuals"][0]["properties"];
        assert_eq!(properties["note"], json!("edited"));
        assert_eq!(
            properties["query_unavailable_reason"],
            json!("report filter has no exact query translation")
        );
    }
}

#[test]
fn interaction_ops_preserve_order_and_reject_missing_identities() {
    let filter = |id: &str| {
        json!({"filter_id": id, "name": id, "target_field": "Region",
                                   "operator": "in", "values": [1, 1.0, true, "x", null]})
    };
    let document = json!({"schema_version": "1.1.0", "doc_id": "doc",
                          "global_filters": [filter("a"), filter("b")], "pages": [{"page_id": "p1"}]});
    let request = |ops: Value| {
        run(
            json!({"protocol": PROTOCOL, "operation": "materialize_interactions",
                                          "interaction": document.clone(), "ops": ops}),
        )
    };
    let response = request(json!([
        {"kind": "remove", "target": "global_filter", "name": "a", "payload": null},
        {"kind": "add", "target": "global_filter", "name": "a", "payload": filter("a")},
    ]));
    let ids: Vec<&str> = response["interaction"]["global_filters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["filter_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["b", "a"]);
    let values =
        serde_json::to_string(&response["interaction"]["global_filters"][1]["values"]).unwrap();
    assert_eq!(values, r#"[1,1.0,true,"x",null]"#);
    let missing = request(json!([{"kind": "update", "target": "page", "name": "p9",
                                  "payload": {"page_id": "p9"}}]));
    assert_eq!(
        outcome(&missing),
        (
            "rejected",
            "missing_identity",
            "cannot update interaction page 'p9': not found"
        )
    );
}

fn semantic() -> Value {
    json!({"schema_version": "2.0.0", "name": "synthetic",
           "entities": [{"name": "orders", "fields": [{"name": "Region"}, {"name": "Sales"}]},
                        {"name": "returns", "fields": [{"name": "Region"}]}],
           "metrics": [{"name": "Total", "expression": {"kind": "agg", "name": "sum",
                         "children": [{"kind": "field_ref", "entity": "orders", "name": "Sales"}]}}]})
}

#[test]
fn a_many_to_many_relationship_without_a_direction_filters_both_ways() {
    for (cardinality, given, kept) in [
        ("many_to_many", None, "both"),
        ("many_to_many", Some("single"), "single"),
        ("many_to_one", None, "single"),
        ("one_to_one", None, "single"),
    ] {
        let mut model = semantic();
        let mut link = json!({"name": "link", "from_entity": "orders", "from_fields": ["Region"],
            "to_entity": "returns", "to_fields": ["Region"], "cardinality": cardinality});
        if let Some(given) = given {
            link["cross_filter"] = json!(given);
        }
        model["relationships"] = json!([link]);
        let parsed = SemanticModel::parse(&model).unwrap();
        let links = parsed.section(Target::Relationship);
        assert_eq!(links[0]["cross_filter"], kept, "{cardinality} {given:?}");
    }
}

fn coherence(presentation: Value, interaction: Value) -> Value {
    run(
        json!({"protocol": PROTOCOL, "operation": "coherence", "semantic": semantic(),
               "presentation": presentation, "interaction": interaction}),
    )
}

fn interaction_page(page: Value) -> Value {
    json!({"schema_version": "1.1.0", "doc_id": "doc", "pages": [page]})
}

#[test]
fn coherence_reports_dangling_references_with_oracle_messages() {
    let cases = [
        (
            json!({"page_id": "p1", "drills": [{"drill_id": "d", "target_visual_id": "v1",
                                             "drill_through_page_id": "gone"}]}),
            "coherence",
            "Drill 'd' references nonexistent drill_through_page_id 'gone'",
        ),
        (
            json!({"page_id": "p1", "drills": [{"drill_id": "d", "target_visual_id": "v1",
                                             "drill_through_page_id": 5}]}),
            "coherence",
            "Drill 'd' references nonexistent drill_through_page_id 5",
        ),
        (
            json!({"page_id": "p1", "tooltips": [{"tooltip_id": "t", "source_visual_id": "v1",
                                               "target_page_id": [1]}]}),
            "coherence_type",
            "cannot use 'list' as a dict key (unhashable type: 'list')",
        ),
        (
            json!({"page_id": "p1", "cross_filters": [{"rule_id": "c", "source_visual_id": "v1",
                                                    "target_visual_ids": ["z", "v2", "a"]}]}),
            "coherence",
            "Cross filter 'c' references nonexistent target visual(s): ['a', 'z'] on page 'p1'",
        ),
        (
            json!({"page_id": "p1", "selections": [{"selection_id": "s", "source_visual_id": "v1",
                                                 "target_field": "Nope"}]}),
            "coherence",
            "Selection 's' references nonexistent semantic field 'Nope'",
        ),
    ];
    for (page, code, message) in cases {
        let response = coherence(base_presentation(), interaction_page(page));
        assert_eq!(outcome(&response), ("rejected", code, message));
    }
}

#[test]
fn bookmark_can_refer_to_a_deleted_page_but_navigation_cannot() {
    for kind in ["bookmark", "page_nav"] {
        let page = json!({"page_id":"p1","navigations":[{"action_id":"n","trigger_source_id":"v1","kind":kind,"target_page_id":"gone"}]});
        let response = coherence(base_presentation(), interaction_page(page));
        assert_eq!(
            outcome(&response).0 == "ok",
            kind == "bookmark",
            "{response}"
        );
    }
}

#[test]
fn bookmark_reset_parameters_are_typed() {
    for (parameters, accepted) in [
        (json!({"resets_data": true, "reset_visuals": ["v1"]}), true),
        (json!({"resets_data": "yes"}), false),
        (json!({"resets_data": true, "reset_visuals": [1]}), false),
    ] {
        let page = json!({"page_id":"p1","navigations":[{"action_id":"n","trigger_source_id":"v1","kind":"bookmark","target_page_id":null,"parameters":parameters}]});
        let response = coherence(base_presentation(), interaction_page(page));
        assert_eq!(outcome(&response).0 == "ok", accepted, "{response}");
    }
}

#[test]
fn bookmark_saved_filters_are_typed_and_kept_exact() {
    let slicer = json!({"filter_id":"v1","name":"Region","target_field":"Sales.Region","operator":"in","values":["Select West from Table"],"scope":"page","target_visual_ids":["v2"],"is_interactive_slicer":true});
    let visual = json!({"filter_id":"bookmark:v2:1","name":"Year","target_field":"Sales.Year","operator":"greater_than","values":[2020],"scope":"visual","target_visual_ids":["v2"],"is_interactive_slicer":false});
    let with = |filter: &Value, key: &str, value: Value| {
        let mut changed = filter.clone();
        changed[key] = value;
        json!([changed])
    };
    let check = |parameters: Value| {
        let page = json!({"page_id":"p1","navigations":[{"action_id":"n","trigger_source_id":"v1","kind":"bookmark","target_page_id":null,"parameters":parameters}]});
        coherence(base_presentation(), interaction_page(page))
    };
    for (filters, accepted) in [
        (json!([slicer, visual]), true),
        (json!([]), false),
        (Value::Null, false),
        (json!([slicer, slicer]), false),
        (with(&visual, "scope", json!("page")), false),
        (with(&visual, "target_visual_ids", json!([])), false),
        (with(&slicer, "scope", json!("workbook")), false),
        (with(&slicer, "operator", json!("top_n")), false),
        (with(&slicer, "values", json!([])), false),
        (with(&slicer, "values", json!([["West"]])), false),
        (with(&slicer, "extra", json!(1)), false),
    ] {
        let response = check(json!({"resets_data":true,"active_filters":filters}));
        assert_eq!(outcome(&response).0 == "ok", accepted, "{response}");
    }
    let alone = check(json!({"active_filters":[slicer]}));
    assert_ne!(outcome(&alone).0, "ok");
    let label = "Select West from Table";
    let scanned = check(json!({"resets_data":true,"label":label,"active_filters":[slicer]}));
    assert_ne!(outcome(&scanned).0, "ok");
}

#[test]
fn coherence_accepts_falsy_links_and_ambiguous_unqualified_fields() {
    let page = json!({"page_id": "p1",
        "drills": [{"drill_id": "d", "target_visual_id": "v1", "drill_through_page_id": 0}],
        "tooltips": [{"tooltip_id": "t", "source_visual_id": "v2", "target_page_id": ""}],
        "navigations": [{"action_id": "n", "trigger_source_id": "v1", "kind": "back", "target_page_id": false}],
        "filters": [{"filter_id": "f", "target_field": "Region", "operator": "equals"}],
        "selections": [{"selection_id": "s", "source_visual_id": "v1", "target_field": "returns.Region"}]});
    let response = coherence(base_presentation(), interaction_page(page));
    assert_eq!(outcome(&response).0, "ok", "{response}");
    assert_eq!(
        response["checked"],
        json!({"pages": 2, "visuals": 2, "bindings": 2,
                                          "interaction_pages": 1, "global_filters": 0})
    );
}

fn custom(spec: Value, roles: &[&str]) -> Value {
    let bindings: Vec<Value> = roles
        .iter()
        .map(|role| json!({"binding_id": role, "field_name": "Total", "role": role}))
        .collect();
    presentation(json!([page(
        "p1",
        json!([{"visual_id": "cv", "intent": "custom_visual", "bindings": bindings,
                                             "properties": {"custom_visual_spec": spec}}])
    )]))
}

#[test]
fn custom_visual_specs_keep_rich_validation_and_error_kinds() {
    let layer = json!({"mark": "line", "x_role": "x_axis", "y_role": "y_axis", "color": "#00AAFF", "show_points": true});
    let spec = |points: Value, layers: Value| json!({"schema_version": "1.0.0", "max_data_points": points, "layers": layers});
    let ok = coherence(
        custom(spec(json!(500), json!([layer])), &["x_axis", "y_axis"]),
        Value::Null,
    );
    assert_eq!(outcome(&ok).0, "ok", "{ok}");
    let cases = [
        (
            spec(json!(500), json!([layer])),
            vec!["x_axis"],
            "coherence",
            "Custom visual 'cv' on page 'p1' references binding role(s) ['y_axis'] not present in its bindings",
        ),
        (
            spec(json!(5.0), json!([layer])),
            vec![],
            "coherence_type",
            "custom_visual_spec.max_data_points must be an int",
        ),
        (
            spec(json!(true), json!([layer])),
            vec![],
            "coherence_type",
            "custom_visual_spec.max_data_points must be an int",
        ),
        (
            spec(json!(50001), json!([layer])),
            vec![],
            "coherence",
            "custom_visual_spec.max_data_points must be in [1, 50000], got 50001",
        ),
        (
            spec(
                json!(9),
                json!([{"mark": "svg", "x_role": "x_axis", "y_role": "y_axis"}]),
            ),
            vec![],
            "coherence",
            "custom visual layer mark must be one of ['area', 'bar', 'line', 'point'], got 'svg'",
        ),
        (
            spec(
                json!(9),
                json!([{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis", "html": "<b>"}]),
            ),
            vec![],
            "coherence",
            "custom visual layer contains unknown field(s): ['html']",
        ),
        (
            spec(
                json!(9),
                json!([{"mark": "bar", "x_role": "x_axis", "y_role": "y_axis", "color": "red"}]),
            ),
            vec![],
            "coherence",
            "custom visual layer color must be '#RRGGBB', got 'red'",
        ),
        (
            json!("<script>"),
            vec![],
            "coherence_type",
            "custom_visual_spec must be an object",
        ),
    ];
    for (spec, roles, code, message) in cases {
        let response = coherence(custom(spec, &roles), Value::Null);
        assert_eq!(outcome(&response), ("rejected", code, message));
    }
}

#[test]
fn unsafe_carriers_are_invalid_input_including_python_casefold_and_whitespace() {
    let cases = [
        (
            json!({"\u{17f}ecret": 1}),
            "visual properties contains forbidden carrier key '\u{17f}ecret'",
        ),
        (
            json!({"nested": [{"pa\u{df}word": 1}]}),
            "visual properties contains forbidden carrier key 'pa\u{df}word'",
        ),
        (
            json!({"to\u{212a}en": 1}),
            "visual properties contains forbidden carrier key 'to\u{212a}en'",
        ),
        (
            json!({"note": "password\u{1c}=hunter2"}),
            "visual property value embeds a secret assignment",
        ),
        (
            json!({"note": "\u{131}nsert into ledger values (1)"}),
            "visual property value embeds executable SQL",
        ),
        (
            json!({"note": "https://user:pw@example.invalid"}),
            "visual property value embeds userinfo credentials",
        ),
    ];
    for (properties, message) in cases {
        let document = presentation(json!([page("p1", json!([visual("v1", properties)]))]));
        let response = materialize_presentation(document, json!([]));
        assert_eq!(
            outcome(&response),
            ("invalid", "invalid_presentation", message)
        );
    }
}

fn nested_properties(depth: usize) -> Value {
    let mut value = json!("leaf");
    for _ in 0..depth {
        value = json!({"k": [value]});
    }
    value
}

#[test]
fn maximum_depth_requests_run_on_a_one_mebibyte_stack() {
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let document = presentation(json!([page(
                "p1",
                json!([visual("v1", nested_properties(120))])
            )]));
            let deep = materialize_presentation(document, json!([]));
            let mut expression = json!({"kind": "field_ref", "entity": "orders", "name": "Sales"});
            for _ in 0..120 {
                expression = json!({"kind": "unary", "op": "neg", "children": [expression]});
            }
            let mut model = semantic();
            model["metrics"][0]["expression"] = expression;
            let semantic_deep = run(json!({"protocol": PROTOCOL, "operation": "materialize",
                                           "model": model, "ops": []}));
            let too_deep = materialize_presentation(
                presentation(json!([page(
                    "p1",
                    json!([visual("v1", nested_properties(200))])
                )])),
                json!([]),
            );
            (
                outcome(&deep).0.to_owned(),
                outcome(&semantic_deep).0.to_owned(),
                outcome(&too_deep).1.to_owned(),
            )
        })
        .unwrap();
    let (deep, semantic_deep, too_deep) = worker.join().unwrap();
    assert_eq!(
        (deep.as_str(), semantic_deep.as_str(), too_deep.as_str()),
        ("ok", "ok", "depth")
    );
}

#[test]
fn operation_budget_applies_to_presentation_requests() {
    let ops: Vec<Value> = (0..4097)
        .map(|index| visual_op("remove", "p1", &format!("v{index}"), Value::Null))
        .collect();
    let response = materialize_presentation(base_presentation(), Value::Array(ops));
    assert_eq!(outcome(&response).0, "bounds");
    assert_eq!(outcome(&response).1, "operations");
}
