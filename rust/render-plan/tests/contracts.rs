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
    let input = format!("{}0{}", "[".repeat(121), "]".repeat(121));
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
fn measures_without_a_binding_format_use_their_own() {
    let mut input = formatted_request(
        "table",
        json!([
            binding("revenue", "y_axis", Value::Null, ""),
            binding("margin", "tooltip", Value::Null, "0%"),
            binding("cost", "tooltip", json!("count"), ""),
        ]),
    );
    input["model"]["metrics"][0]["format_string"] = json!("$#,##0");
    input["model"]["metrics"][2]["format_string"] = json!("0.0%");
    assert_eq!(
        compile(&input).unwrap()["visuals"][0]["role_formats"],
        json!({"measure:revenue":"$#,##0","measure:margin":"0%"})
    );
    let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
    visual["intent"] = json!("kpi_card");
    visual["bindings"] = json!([binding("revenue", "value", Value::Null, "")]);
    assert_eq!(
        compile(&input).unwrap()["visuals"][0]["format_string"],
        "$#,##0"
    );
}

#[test]
fn measures_with_different_formats_keep_their_own() {
    let bindings = json!([
        binding("region", "x_axis", Value::Null, "@"),
        binding("revenue", "y_axis", Value::Null, "$#,##0"),
        binding("margin", "tooltip", Value::Null, "0.0%"),
        binding("units", "tooltip", Value::Null, ""),
        binding("amount", "tooltip", json!("sum"), "#,##0"),
        binding("amount", "tooltip", json!("avg"), "#,##0.0"),
    ]);
    let output = compile(&formatted_request("table", bindings)).expect("formatted snapshot");
    let visual = &output["visuals"][0];
    assert!(visual.get("format_string").is_none());
    assert_eq!(
        visual["role_formats"],
        json!({"measure:revenue":"$#,##0","measure:margin":"0.0%","field:amount":"#,##0","field:amount__avg":"#,##0.0"})
    );
    let shown: Vec<&str> = visual["data_roles"]
        .as_object()
        .expect("roles")
        .values()
        .filter_map(Value::as_str)
        .collect();
    for reference in visual["role_formats"].as_object().expect("formats").keys() {
        assert!(shown.contains(&reference.as_str()), "{reference}");
    }
}

#[test]
fn a_visual_ranking_can_use_a_column_aggregate() {
    let ranked = |metric: &str| {
        let mut input = formatted_request(
            "table",
            json!([
                binding("region", "row", Value::Null, ""),
                binding("revenue", "value", Value::Null, ""),
            ]),
        );
        input["interaction"] = json!({"global_filters":[],"pages":[{
            "page_id":"summary","cross_filters":[],"drills":[],"navigations":[],"selections":[],"tooltips":[],
            "filters":[{"filter_id":"f","scope":"visual","target_visual_ids":["regions"],
                        "target_field":"region","operator":"top_n","values":[5, metric]}],
        }]});
        compile(&input).expect("ranked visual")["visuals"][0]["query"].clone()
    };
    let rank = &ranked("aggregate:sum:sales.amount")["filters"][0]["expression"];
    assert_eq!(rank["name"], "rank_desc");
    let score = &rank["children"][1];
    assert_eq!(
        (&score["kind"], &score["name"]),
        (&json!("agg"), &json!("sum"))
    );
    assert_eq!(score["children"][0]["name"], "amount");
    assert!(ranked("measure:sales.revenue").is_object());
    for refused in [
        "aggregate:min:sales.amount",
        "aggregate:sum:sales.missing",
        "sales.amount",
    ] {
        assert!(ranked(refused).is_null());
    }
}

#[test]
fn a_measure_filter_finds_its_table_when_the_name_has_dots() {
    let mut input = formatted_request(
        "table",
        json!([
            binding("region", "row", Value::Null, ""),
            binding("revenue", "value", Value::Null, ""),
        ]),
    );
    let renamed = input
        .to_string()
        .replace(r#""name":"sales""#, r#""name":"federated.x""#)
        .replace(r#""entity":"sales""#, r#""entity":"federated.x""#);
    input = parse(renamed.as_bytes()).expect("renamed table");
    let page = |field: &str| {
        json!({"global_filters":[],"pages":[{
            "page_id":"summary","cross_filters":[],"drills":[],"navigations":[],"selections":[],"tooltips":[],
            "filters":[{"filter_id":"f","scope":"visual","target_visual_ids":["regions"],
                        "target_field":field,"operator":"greater_than_or_equals","values":[1000]}],
        }]})
    };
    input["interaction"] = page("measure:federated.x.revenue");
    let output = compile(&input).expect("measure filter");
    let filter = &output["visuals"][0]["query"]["filters"][0];
    assert_eq!(filter["op"], "gte");
    assert_eq!(filter["values"], json!([1000]));
    input["interaction"] = page("measure:federated.revenue");
    let output = compile(&input).expect("diagnosed filter");
    assert!(output["visuals"][0]["query"].is_null());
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
fn single_value_kinds_carry_their_format_and_slicers_do_not() {
    let conflicting = json!([
        binding("margin", "label", Value::Null, "0.0%"),
        binding("revenue", "value", Value::Null, "$#,##0"),
    ]);
    assert_eq!(compiled_format("kpi_card", conflicting), json!("$#,##0"));
    let single = json!([binding("revenue", "value", Value::Null, "$#,##0")]);
    assert_eq!(compiled_format("gauge", single.clone()), json!("$#,##0"));
    assert_eq!(compiled_format("slicer_filter", single), Value::Null);
}

#[test]
fn a_binding_aggregation_replaces_the_one_of_a_row_level_measure() {
    let mut input = formatted_request(
        "table",
        json!([
            binding("region", "row", Value::Null, ""),
            binding("revenue", "value", json!("min"), ""),
        ]),
    );
    let total = input["model"]["metrics"][0]["expression"].clone();
    let mut double = total["children"][0].clone();
    double["kind"] = json!("binary");
    double["name"] = json!("");
    double["entity"] = json!("");
    double["op"] = json!("mul");
    let mut two = double.clone();
    two["kind"] = json!("literal");
    two["op"] = json!("");
    two["value"] = json!(2);
    double["children"] = json!([total["children"][0], two]);
    input["model"]["metrics"][0]["expression"]["children"] = json!([double]);
    let shown = |input: &Value| compile(input).expect("row level measure")["visuals"][0].clone();
    let expression = shown(&input)["query"]["select"][1]["expression"].clone();
    assert_eq!(expression["name"], "min");
    assert_eq!(expression["children"], json!([double]));
    input["model"]["metrics"][0]["expression"]["entity"] = json!("sales");
    assert!(shown(&input)["query"].is_null());
}

fn blended_request() -> Value {
    let node = |kind: &str, name: &str, entity: &str, op: &str, children: Value| {
        json!({"kind":kind,"name":name,"entity":entity,"value":null,"data_type":"unknown",
            "op":op,"distinct":false,"children":children})
    };
    let field = |entity: &str, name: &str| node("field_ref", name, entity, "", json!([]));
    let goal = node(
        "modify",
        "blend",
        "targets",
        "",
        json!([
            node("agg", "sum", "", "", json!([field("targets", "goal")])),
            node(
                "binary",
                "",
                "",
                "eq",
                json!([field("sales", "region"), field("targets", "region")])
            )
        ]),
    );
    let mut input = snapshot_request();
    input["model"]["entities"].as_array_mut().unwrap().push(
        json!({"name":"targets","hidden":false,"fields":[
            {"name":"region","hidden":false,"expression":null},
            {"name":"goal","hidden":false,"expression":null},
            {"name":"type","hidden":false,"expression":null}]}),
    );
    input["model"]["metrics"] = json!([{"name":"Goal","entity":"sales","hidden":false,
        "format_string":"","expression":goal}]);
    input["presentation"]["pages"][0]["visuals"][0]["bindings"] = json!([
        {"field_name":"sales.region","role":"row","aggregation":null,"sort_order":null,"format_string":null},
        {"field_name":"Goal","role":"value","aggregation":null,"sort_order":null,"format_string":null}
    ]);
    input
}

#[test]
fn blended_measures_keep_the_primary_source_and_their_own_filters() {
    let mut input = blended_request();
    let target = json!({"kind":"field_ref","name":"type","entity":"targets","value":null,
        "data_type":"unknown","op":"","distinct":false,"children":[]});
    input["model"]["filters"] = json!([{"name":"kind","target":target,"operator":"eq",
        "values":["x"],"applies_to":["visual:regions"]}]);
    let output = compile(&input).expect("blended snapshot");
    let query = &output["visuals"][0]["query"];
    assert_eq!(query["from_datasource"], "sales", "{output}");
    assert_eq!(query["group_by"].as_array().unwrap().len(), 1);
    assert_eq!(query["group_by"][0]["entity"], "sales");
    assert_eq!(query["filters"][0]["expression"]["entity"], "targets");
    assert_eq!(output["visuals"][0]["blended_sources"], json!(["targets"]));
}

#[test]
fn secondary_dimensions_and_aggregate_filters_are_not_guessed() {
    let mut dimension = blended_request();
    dimension["presentation"]["pages"][0]["visuals"][0]["bindings"][0]["field_name"] =
        json!("targets.type");
    let mut aggregate = blended_request();
    aggregate["model"]["filters"] = json!([{"name":"goal","operator":"gt","values":[1],
        "applies_to":["visual:regions"],"target":{"kind":"measure_ref","name":"Goal","entity":"",
        "value":null,"data_type":"unknown","op":"","distinct":false,"children":[]}}]);
    for input in [dimension, aggregate] {
        let output = compile(&input).expect("diagnosed snapshot");
        assert!(output["visuals"][0]["query"].is_null(), "{output}");
        assert_eq!(output["metadata"]["diagnostics"][0]["kind"], "query");
    }
}

#[test]
fn context_filters_keep_their_flag_in_the_query() {
    let compiled = |operator: &str, values: Value, context: Value| {
        let mut input = blended_request();
        let target = json!({"kind":"field_ref","name":"type","entity":"targets","value":null,
            "data_type":"unknown","op":"","distinct":false,"children":[]});
        input["model"]["filters"] = json!([{"name":"kind","target":target,"operator":operator,
            "values":values,"applies_to":["visual:regions"],"context":context}]);
        compile(&input)
    };
    for (operator, values) in [
        ("eq", json!(["x"])),
        ("gte", json!([1])),
        ("between", json!(["2024-01-01", "2024-12-31"])),
        ("relative_date", json!(["last", 2, "month", true])),
    ] {
        let output = compiled(operator, values.clone(), json!(true)).unwrap();
        let filter = &output["visuals"][0]["query"]["filters"][0];
        assert_eq!(filter["op"], operator, "{output}");
        assert_eq!(filter["context"], true, "{output}");
        let output = compiled(operator, values, json!(false)).unwrap();
        let filter = &output["visuals"][0]["query"]["filters"][0];
        assert_eq!(filter["op"], operator, "{output}");
        assert!(filter.get("context").is_none(), "{output}");
    }
    assert!(compiled("eq", json!(["x"]), json!("true")).is_err());
}

fn names(list: &[&str]) -> std::collections::BTreeSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn related_tables_need_one_path_with_one_row_at_every_step() {
    let related = |lookups: Value, links: &[[&'static str; 4]]| {
        dataviz_render_plan::related_lookups(&lookups, links.iter().copied())
    };
    let one = "many_to_one";
    assert_eq!(
        related(json!({}), &[["Sales", "Customer", one, "both"]]),
        Some(json!({"Sales": ["Customer"]}))
    );
    for (left, right) in [("Sales", "Order"), ("Order", "Sales")] {
        assert_eq!(
            related(json!({}), &[[left, right, "one_to_one", "both"]]),
            Some(json!({"Order": ["Sales"], "Sales": ["Order"]}))
        );
    }
    let diamond = [
        ["Sales", "Customer", one, "both"],
        ["Sales", "Store", one, "single"],
        ["Customer", "City", one, "single"],
        ["Store", "City", one, "single"],
    ];
    let direct = json!({"Sales": ["Store"], "Customer": ["City"], "Store": ["City"]});
    assert_eq!(
        related(direct, &diamond),
        Some(json!({"Sales": ["Customer"]}))
    );
    for second in [
        ["Sales", "Customer", one, "both"],
        ["Customer", "Sales", one, "both"],
    ] {
        let doubled = [["Sales", "Customer", one, "both"], second];
        assert_eq!(related(json!({}), &doubled), None);
    }
    assert_eq!(
        related(
            json!({}),
            &[
                ["Sales", "Bridge", "many_to_many", "both"],
                ["Bridge", "Group", one, "both"],
            ]
        ),
        Some(json!({"Bridge": ["Group"]}))
    );
    assert_eq!(
        related(
            json!({"Sales": ["Date"]}),
            &[["Sales", "Date", one, "single"]]
        ),
        None
    );
}

#[test]
fn the_measured_table_drives_a_query_over_related_tables() {
    let pair = json!({"Order": ["Sales"], "Sales": ["Order"]});
    let source = |sources: &[&str], read: &[&str], groups: &[&str], lookups: Value| {
        dataviz_render_plan::related_source(
            &names(sources),
            &names(read),
            &names(groups),
            &lookups,
            &pair,
        )
        .map(str::to_owned)
    };
    let both = ["Order", "Sales"];
    let none = json!({});
    for (group, fact) in [("Order", "Sales"), ("Sales", "Order")] {
        assert_eq!(
            source(&both, &both, &[group], none.clone()).as_deref(),
            Some(fact)
        );
    }
    assert_eq!(source(&both, &both, &[], none.clone()), None);
    assert_eq!(source(&both, &both, &both, none.clone()), None);
    for read in [&["Order"][..], &[]] {
        assert_eq!(
            source(&both, read, &["Order"], none.clone()).as_deref(),
            Some("Order")
        );
    }
    let dated = ["Date", "Order", "Sales"];
    assert_eq!(source(&dated, &dated, &["Date", "Order"], none), None);
    assert_eq!(
        source(
            &dated,
            &dated,
            &["Date", "Order"],
            json!({"Sales": ["Date"]})
        )
        .as_deref(),
        Some("Sales")
    );
}

fn related_request(native: &str, bindings: Value) -> Value {
    let node = |kind: &str, name: &str, entity: &str, children: Value| {
        json!({"kind":kind,"name":name,"entity":entity,"value":null,"data_type":"unknown",
            "op":"","distinct":false,"children":children})
    };
    let sum = |entity: &str| {
        node(
            "agg",
            "sum",
            "",
            json!([node("field_ref", "Amount", entity, json!([]))]),
        )
    };
    let field = |name: &str| json!({"name":name,"hidden":false,"expression":null});
    let mut input = snapshot_request();
    input["model"]["entities"] = json!([
        {"name":"Date","hidden":false,"fields":[field("Year")]},
        {"name":"Notes","hidden":false,"fields":[field("Text")]},
        {"name":"Order","hidden":false,"fields":[field("Number"), field("Amount")]},
        {"name":"Sales","hidden":false,"fields":[field("Amount"), field("Kind")]}]);
    let mut label = node("literal", "", "", json!([]));
    label["value"] = json!("Last Full Month: 2013-Dec");
    let metric = |name: &str, entity: &str, expression: Value| json!({"name":name,"entity":entity,"hidden":false,"format_string":"","expression":expression});
    input["model"]["metrics"] = json!([
        metric("Total", "Sales", sum("Sales")),
        metric("Ordered", "Order", sum("Order")),
        metric("Label", "Sales", label)
    ]);
    input["model"]["lookups"] = json!({"Sales": ["Date"]});
    input["model"]["related_lookups"] = json!({"Order": ["Date", "Sales"], "Sales": ["Order"]});
    input["model"]["filter_reach"] =
        json!({"Date": [], "Notes": [], "Order": ["Date", "Sales"], "Sales": ["Date", "Order"]});
    let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
    visual["properties"] = json!({"pbir_visual_type": native});
    visual["bindings"] = bindings;
    input
}

fn bound(field: &str, role: &str) -> Value {
    json!({"field_name":field,"role":role,"aggregation":null,"sort_order":null,"format_string":null})
}

#[test]
fn related_tables_are_read_only_when_no_other_query_exists() {
    let query = |native: &str, bindings: Value| {
        let output = compile(&related_request(native, bindings)).expect("snapshot");
        output["visuals"][0]["query"].clone()
    };
    let recovered = query(
        "tableEx",
        json!([bound("Order.Number", "row"), bound("Total", "value")]),
    );
    assert_eq!(recovered["from_datasource"], "Sales");
    assert!(recovered.get("facts").is_none());
    let known = query(
        "tableEx",
        json!([bound("Date.Year", "row"), bound("Total", "value")]),
    );
    assert_eq!(known["from_datasource"], "Sales");
    let facts = query(
        "tableEx",
        json!([bound("Total", "value"), bound("Ordered", "value")]),
    );
    assert_eq!(facts["facts"], json!(["Order", "Sales"]));
    let card = query(
        "multiRowCard",
        json!([bound("Total", "value"), bound("Ordered", "value")]),
    );
    assert_eq!(card["from_datasource"], "Sales");
    assert!(card.get("facts").is_none());
}

#[test]
fn a_constant_measure_gives_one_row_whatever_the_filters() {
    let mut input = related_request("card", json!([bound("Label", "value")]));
    let without_filters = compile(&input).expect("snapshot")["visuals"][0]["query"].clone();
    assert_eq!(without_filters["from_datasource"], "Date");
    assert_eq!(without_filters["group_by"], json!([]));
    let value = &without_filters["select"][0]["expression"];
    assert_eq!(
        (&value["name"], &value["children"][0]["name"]),
        (&json!("all_selected"), &json!("Label"))
    );
    let condition = |id: &str, target: &str, operator: &str| {
        json!({"filter_id":id,"scope":"visual",
            "target_visual_ids":[input["presentation"]["pages"][0]["visuals"][0]["visual_id"]],
            "target_field":target,"operator":operator,"values":[1]})
    };
    let rows = json!([
        condition("a", "Notes.Text", "equals"),
        condition("b", "Order.Number", "equals"),
    ]);
    let measured = json!([condition("c", "measure:Sales.Label", "greater_than")]);
    input["interaction"] = json!({"global_filters": rows, "pages": []});
    let filtered = compile(&input).expect("snapshot")["visuals"][0]["query"].clone();
    assert_eq!(filtered, without_filters);
    input["interaction"]["global_filters"] = measured;
    assert!(compile(&input).expect("snapshot")["visuals"][0]["query"].is_null());
}

#[test]
fn facts_are_the_measured_tables_that_no_other_read_table_looks_up() {
    let names = |list: &[&str]| -> std::collections::BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    };
    let lookups = json!({"A":["D"],"B":["D","E"]});
    let facts = |read: &[&str], groups: &[&str]| {
        dataviz_render_plan::query_facts(&names(read), &names(groups), &lookups)
    };
    assert_eq!(facts(&["A", "B", "D"], &["D"]).unwrap(), ["A", "B"]);
    assert_eq!(
        facts(&["A", "D"], &[]).unwrap_err(),
        "visual query requires exactly one unambiguous entity; cross-source joins are not inferred"
    );
    assert_eq!(
        facts(&["A", "B", "E"], &["E"]).unwrap_err(),
        "grouping by a field of 'E' needs one active many-to-one path from 'A'"
    );
}

#[test]
fn only_power_bi_measures_follow_its_blank_rules() {
    let bindings = |measured: bool| {
        let mut region = binding("region", "row", Value::Null, "");
        region["sort_order"] = json!("asc");
        let mut list = vec![region];
        if measured {
            list.push(binding("revenue", "value", Value::Null, ""));
        }
        json!(list)
    };
    for (properties, measured, omits, zero) in [
        (json!({}), true, false, false),
        (json!({"pbir_visual_type":"tableEx"}), true, true, true),
        (json!({"pbir_visual_type":"tableEx"}), false, false, true),
        (
            json!({"pbir_visual_type":"tableEx","keep_blank_rows":true}),
            true,
            false,
            true,
        ),
    ] {
        let mut input = formatted_request("table", bindings(measured));
        input["presentation"]["pages"][0]["visuals"][0]["properties"] = properties.clone();
        let output = compile(&input).expect("snapshot");
        let query = &output["visuals"][0]["query"];
        assert_eq!(query["omit_blank_rows"] == true, omits, "{properties}");
        assert_eq!(query["blanks_as_zero"] == true, zero, "{properties}");
    }
    let mut input = formatted_request("table", bindings(true));
    input["presentation"]["pages"][0]["visuals"][0]["properties"] =
        json!({"pbir_visual_type":"tableEx","keep_blank_rows":false});
    assert!(compile(&input).is_err());
}

#[test]
fn circles_keep_their_direction_and_what_joins_them() {
    let bindings = json!([binding("revenue", "value", Value::Null, "")]);
    let drawn = |style: Value| {
        let mut input = formatted_request("table", bindings.clone());
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({ "display_style": style });
        compile(&input)
    };
    let output = drawn(json!({"horizontal":true,"connect_by":"field:region"})).expect("snapshot");
    assert_eq!(output["visuals"][0]["horizontal"], true);
    assert_eq!(output["visuals"][0]["connect_by"], "field:region");
    for style in [
        json!({"horizontal":"yes"}),
        json!({"connect_by":"region"}),
        json!({"connect_by":null}),
    ] {
        assert!(drawn(style.clone()).is_err(), "{style}");
    }
}

#[test]
fn a_slicer_with_every_interaction_off_reaches_no_visual() {
    let presentation = json!({"pages": [
        {"page_id": "p", "visuals": [{"visual_id": "s"}, {"visual_id": "a"}, {"visual_id": "b"}]},
        {"page_id": "alone", "visuals": [{"visual_id": "s"}]},
    ]});
    let slicer = |id: &str, targets: Value| json!({"filter_id": id, "is_interactive_slicer": true, "target_visual_ids": targets});
    let page = |behavior: &str, targets: Value| {
        json!({"page_id": "p", "cross_filters": [
            {"source_visual_id": "s", "target_visual_ids": targets, "behavior": behavior}]})
    };
    let unreached = |condition: &Value, page: &Value| {
        dataviz_render_plan::is_unreached_slicer(condition, page, &presentation)
    };
    let off = page("none", json!(["a", "b"]));
    assert!(unreached(&slicer("s", json!([])), &off));
    assert!(unreached(&slicer("s::1", json!([])), &off));
    assert!(unreached(
        &slicer("s", json!([])),
        &json!({"page_id": "alone"})
    ));
    assert!(!unreached(&slicer("s", json!(["a"])), &off));
    assert!(!unreached(&slicer("control", json!([])), &off));
    assert!(!unreached(
        &slicer("s", json!([])),
        &page("none", json!(["a"]))
    ));
    assert!(!unreached(
        &slicer("s", json!([])),
        &page("filter", json!(["a", "b"]))
    ));
    let mut authored = slicer("s", json!([]));
    authored["is_interactive_slicer"] = json!(false);
    assert!(!unreached(&authored, &off));
}
