use dataviz_render_plan::{compile, execute_bytes, parse};
use serde_json::{Value, json};

fn request() -> Value {
    json!({"protocol":"dataviz.render_plan.v1","model":{"schema_version":"2.0.0","name":"synthetic","entities":[{"name":"sales","hidden":false,"fields":[{"name":"region","hidden":false,"expression":null}]}],"metrics":[],"parameters":[],"filters":[]},"presentation":null,"interaction":null,"casefold":{},"repr_escapes":{}})
}

#[test]
fn semantic_table_is_computed() {
    let output = compile(&request()).expect("valid request");
    assert_eq!(
        output["visuals"][0]["data_roles"],
        json!({"region":"entity:sales.region"})
    );
    assert_eq!(output["visuals"][0]["name"], "table_sales");
    assert_eq!(output["schema_version"], "2.1.0");
}

#[test]
fn hidden_entity_is_not_rendered() {
    let mut input = request();
    input["model"]["entities"][0]["hidden"] = json!(true);
    assert_eq!(
        compile(&input).expect("valid request")["visuals"],
        json!([])
    );
}

#[test]
fn duplicate_keys_are_rejected_at_every_depth() {
    for input in [
        br#"{"x":1,"x":2}"#.as_slice(),
        br#"{"a":{"x":1,"x":1}}"#.as_slice(),
        br#"{"x":1,"\u0078":2}"#.as_slice(),
    ] {
        assert!(parse(input).is_err());
    }
}

#[test]
fn integers_floats_and_booleans_remain_distinct() {
    let parsed =
        parse(br#"[true,1,1.0,1234567890123456789012345678901234567890]"#).expect("numbers");
    assert!(parsed[0].is_boolean());
    assert_eq!(parsed[1].to_string(), "1");
    assert_eq!(parsed[2].to_string(), "1.0");
    assert_eq!(
        parsed[3].to_string(),
        "1234567890123456789012345678901234567890"
    );
}

#[test]
fn unknown_and_wrong_types_fail_closed() {
    let mut input = request();
    input["model"]["extra"] = json!(true);
    assert!(compile(&input).is_err());
    let mut input = request();
    input["model"]["entities"][0]["hidden"] = json!(0);
    assert!(compile(&input).is_err());
}

#[test]
fn closed_custom_spec_is_normalized() {
    let input = json!({"schema_version":"1.0.0","max_data_points":10,"layers":[{"mark":"line","x_role":"x_axis","y_role":"value","color":null}]});
    let output = dataviz_render_plan::custom_spec(&input)
        .expect("custom")
        .normalized;
    assert_eq!(
        output,
        json!({"schema_version":"1.0.0","max_data_points":10,"layers":[{"mark":"line","x_role":"x_axis","y_role":"value"}]})
    );
    let mut wrong = input;
    wrong["layers"][0]["javascript"] = json!("no");
    assert!(dataviz_render_plan::custom_spec(&wrong).is_err());
}

#[test]
fn depth_and_byte_limits_reject_before_parse() {
    assert!(parse(&vec![b' '; dataviz_render_plan::MAX_BYTES + 1]).is_err());
    let input = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    assert!(parse(input.as_bytes()).is_err());
}

#[test]
fn worker_errors_are_status_only() {
    let output: Value =
        serde_json::from_slice(&execute_bytes(b"invalid private text")).expect("status");
    assert_eq!(
        output,
        json!({"protocol":"dataviz.render_plan.v1","status":"error"})
    );
}

fn snapshot_request() -> Value {
    let mut input = request();
    input["presentation"] = json!({"pages":[{"page_id":"summary","name":"Summary","display_name":"Summary","visuals":[{"visual_id":"regions","intent":"table","title":"Regions","is_visible":true,"geometry":{"x":0.0,"y":0.0,"width":400.0,"height":300.0,"z_index":0,"layout_mode":"tiled"},"properties":{},"bindings":[{"field_name":"region","role":"row","aggregation":null,"sort_order":"desc","format_string":null}]}]}]});
    input
}

#[test]
fn snapshot_query_is_computed_from_bindings() {
    let output = compile(&snapshot_request()).expect("snapshot");
    let query = &output["visuals"][0]["query"];
    assert_eq!(query["from_datasource"], "sales");
    assert_eq!(query["select"][0]["alias"], "region");
    assert_eq!(query["select"][0]["expression"]["entity"], "sales");
    assert_eq!(query["sort_by"][0]["direction"], "desc");
    assert_eq!(query["group_by"], json!([query["select"][0]["expression"]]));
}

#[test]
fn unavailable_query_keeps_bindings_and_exact_reason() {
    let mut input = snapshot_request();
    input["presentation"]["pages"][0]["visuals"][0]["bindings"][0]["field_name"] = json!("missing");
    let output = compile(&input).expect("diagnosed snapshot");
    assert!(output["visuals"][0]["query"].is_null());
    assert_eq!(
        output["visuals"][0]["data_roles"],
        json!({"row":"field:missing"})
    );
    assert_eq!(
        output["metadata"]["diagnostics"][0]["reason"],
        "Executable query unavailable: field 'missing' is missing or ambiguous"
    );
}

fn custom_request(properties: Value) -> Value {
    let mut input = snapshot_request();
    let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
    visual["intent"] = json!("custom_visual");
    visual["properties"] = properties;
    input
}

fn v2_spec() -> Value {
    json!({"schema_version":"2.0.0","max_data_points":25,"layers":[
        {"mark":"bar","x_role":"row","y_role":"value","series_role":"series","position":"stack"},
        {"mark":"rect","x_role":"row","y_role":"value","y2_role":"comparison_metric","axis":"right"},
        {"mark":"rule","value":0,"label":"Target"},
        {"mark":"rect","y_min":-2.5,"y_max":0}
    ],"axes":{"left":{"title":"Sales","format":"currency"}},"palette":"diverging","selection":{"role":"series"}})
}

#[test]
fn custom_v2_spec_is_normalized_and_bounds_query_limit() {
    for (limit, expected) in [
        (Value::Null, json!(25)),
        (json!(7), json!(7)),
        (json!(0), json!(0)),
        (json!(40), json!(25)),
        (
            serde_json::from_str("1234567890123456789012345678901234567890").expect("big"),
            json!(25),
        ),
    ] {
        let mut properties = json!({"custom_visual_spec": v2_spec()});
        if !limit.is_null() {
            properties["query_limit"] = limit;
        }
        let output = compile(&custom_request(properties)).expect("custom snapshot");
        let visual = &output["visuals"][0];
        assert_eq!(visual["query"]["limit"], expected);
        assert_eq!(visual["custom_spec"]["layers"][0]["axis"], "left");
        assert_eq!(visual["custom_spec"]["layers"][2]["value"], json!(0));
        assert_eq!(visual["custom_spec"]["palette"], "diverging");
        assert_eq!(visual["custom_spec"]["selection"], json!({"role":"series"}));
    }
    let plain = compile(&snapshot_request()).expect("plain snapshot");
    assert!(plain["visuals"][0]["query"]["limit"].is_null());
}

#[test]
fn custom_v2_spec_rejections_fail_closed() {
    for (key, value) in [
        ("palette", json!("neon")),
        ("selection", json!({"role":"size"})),
        ("axes", json!({"top":{}})),
    ] {
        let mut spec = v2_spec();
        spec[key] = value;
        assert!(compile(&custom_request(json!({"custom_visual_spec": spec}))).is_err());
    }
    let mut spec = v2_spec();
    spec["schema_version"] = json!("1.0.0");
    assert!(compile(&custom_request(json!({"custom_visual_spec": spec}))).is_err());
}

fn formatted_request(intent: &str, bindings: Value) -> Value {
    let mut input = snapshot_request();
    let amount = json!({"kind":"field_ref","name":"amount","entity":"sales","value":null,"data_type":"unknown","op":"","distinct":false,"children":[]});
    let total = json!({"kind":"agg","name":"sum","entity":"","value":null,"data_type":"unknown","op":"","distinct":false,"children":[amount]});
    input["model"]["entities"][0]["fields"]
        .as_array_mut()
        .expect("fields")
        .push(json!({"name":"amount","hidden":false,"expression":null}));
    input["model"]["metrics"] = json!(["revenue", "cost", "margin", "units"]
        .map(|name| json!({"name":name,"entity":"sales","hidden":false,"format_string":"","expression":total})));
    let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
    visual["intent"] = json!(intent);
    visual["bindings"] = bindings;
    input
}

fn binding(field: &str, role: &str, aggregation: Value, format: &str) -> Value {
    json!({"binding_id":format!("{role}_{field}"),"field_name":field,"role":role,"aggregation":aggregation,"sort_order":null,"format_string":format})
}

fn compiled_format(intent: &str, bindings: Value) -> Value {
    let output = compile(&formatted_request(intent, bindings)).expect("formatted snapshot");
    output["visuals"][0]
        .get("format_string")
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn single_measure_chart_table_and_matrix_inherit_format() {
    for (intent, format) in [
        ("bar", "$#,##0"),
        ("table", "0.0%"),
        ("pivot_matrix", "$#,##0"),
    ] {
        let bindings = json!([
            binding("region", "x_axis", Value::Null, "@"),
            binding("revenue", "y_axis", Value::Null, format),
        ]);
        assert_eq!(compiled_format(intent, bindings), json!(format), "{intent}");
    }
}

#[test]
fn shared_measure_format_is_inherited_across_bindings() {
    let bindings = json!([
        binding("region", "x_axis", Value::Null, ""),
        binding("revenue", "y_axis", Value::Null, "$#,##0"),
        binding("cost", "y_axis", Value::Null, "$#,##0"),
        binding("revenue", "tooltip", Value::Null, ""),
        binding("amount", "label", json!("sum"), "$#,##0"),
    ]);
    assert_eq!(compiled_format("line", bindings), json!("$#,##0"));
}

#[test]
fn ambiguous_or_unformatted_quantities_omit_format() {
    for bindings in [
        json!([
            binding("revenue", "y_axis", Value::Null, "$#,##0"),
            binding("margin", "y_axis", Value::Null, "0.0%"),
        ]),
        json!([
            binding("revenue", "y_axis", Value::Null, "$#,##0"),
            binding("units", "tooltip", Value::Null, ""),
        ]),
        json!([
            binding("revenue", "y_axis", Value::Null, "$#,##0"),
            binding("amount", "tooltip", json!("count"), "$#,##0"),
        ]),
        json!([binding("region", "x_axis", Value::Null, "@")]),
    ] {
        assert_eq!(compiled_format("combo", bindings), Value::Null);
    }
}

#[test]
fn scalar_and_unformatted_kinds_keep_existing_format_rules() {
    let conflicting = json!([
        binding("margin", "label", Value::Null, "0.0%"),
        binding("revenue", "value", Value::Null, "$#,##0"),
    ]);
    assert_eq!(compiled_format("kpi_card", conflicting), json!("$#,##0"));
    let single = json!([binding("revenue", "value", Value::Null, "$#,##0")]);
    assert_eq!(compiled_format("gauge", single.clone()), Value::Null);
    assert_eq!(compiled_format("slicer_filter", single), Value::Null);
}
