use std::collections::BTreeSet;

use dataviz_render_plan::{VISUAL_PROPERTIES, compile, execute_bytes, parse};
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
    let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
    visual["intent"] = json!("slicer_filter");
    visual["bindings"] = json!([
        binding("region", "filter_target", Value::Null, ""),
        binding("revenue", "label", Value::Null, ""),
    ]);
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
fn renamed_fields_show_the_name_of_the_visual() {
    let named = |mut binding: Value, name: &str| {
        binding["display_name"] = json!(name);
        binding
    };
    let bindings = json!([
        named(binding("region", "x_axis", Value::Null, "@"), "Area"),
        named(
            binding("revenue", "y_axis", Value::Null, "0"),
            "Total Profit"
        ),
        named(binding("margin", "tooltip", Value::Null, "0"), "margin"),
        named(binding("units", "tooltip", Value::Null, "0"), " "),
        binding("amount", "tooltip", json!("sum"), "0"),
        named(
            binding("amount", "tooltip", json!("avg"), "0"),
            "Usual amount"
        ),
    ]);
    let output = compile(&formatted_request("table", bindings)).unwrap();
    assert_eq!(
        output["visuals"][0]["role_labels"],
        json!({"field:region":"Area","measure:revenue":"Total Profit","field:amount__avg":"Usual amount"})
    );
    let plain = json!([binding("revenue", "value", Value::Null, "0")]);
    let output = compile(&formatted_request("kpi_card", plain)).unwrap();
    assert!(output["visuals"][0].get("role_labels").is_none());
}

#[test]
fn a_visual_ranking_can_use_a_column_aggregate() {
    let page_of = |target: &str, metric: &str| {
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
                        "target_field":target,"operator":"top_n","values":[5, metric]}],
        }]});
        input
    };
    let query_of =
        |input: &Value| compile(input).expect("ranked visual")["visuals"][0]["query"].clone();
    let ranked_on = |target: &str, metric: &str| query_of(&page_of(target, metric));
    let hidden = ranked_on("amount", "aggregate:sum:sales.amount");
    assert_eq!(
        hidden["filters"][0]["expression"]["children"][0]["name"],
        "amount"
    );
    assert_eq!(hidden["group_by"].as_array().unwrap().len(), 1);
    assert!(ranked_on("amount", "aggregate:avg:sales.amount").is_null());
    for (field, operator, values) in [
        ("measure:sales.revenue", "greater_than", json!([1])),
        ("amount", "top_n", json!([3, "aggregate:sum:sales.amount"])),
    ] {
        let mut crowded = page_of("amount", "aggregate:sum:sales.amount");
        let filters = crowded["interaction"]["pages"][0]["filters"]
            .as_array_mut()
            .unwrap();
        let mut second = filters[0].clone();
        second["filter_id"] = json!("g");
        second["target_field"] = json!(field);
        second["operator"] = json!(operator);
        second["values"] = values;
        filters.push(second);
        assert!(query_of(&crowded).is_null());
    }
    let ranked = |metric: &str| ranked_on("region", metric);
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
fn date_parts_of_a_grid_ascend_unless_the_author_sorts() {
    let sorts = |intent: &str, bindings: Value, properties: Value| {
        let mut input = related_request("", bindings);
        let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
        visual["intent"] = json!(intent);
        visual["properties"] = properties;
        input["model"]["entities"][3]["fields"] = json!([
            {"name":"Amount","hidden":false,"expression":null},
            {"name":"Kind","hidden":false,"expression":null},
            {"name":"Day (month)","hidden":false,"expression":null},
            {"name":"Fiscal Year","hidden":false,"expression":null},
        ]);
        let query = compile(&input).expect("snapshot")["visuals"][0]["query"].clone();
        query["sort_by"]
            .as_array()
            .unwrap()
            .iter()
            .map(|sort| {
                let name = sort["expression"]["name"].as_str().unwrap();
                format!("{name} {}", sort["direction"].as_str().unwrap())
            })
            .collect::<Vec<_>>()
    };
    let dated = || {
        json!([
            bound("Sales.Day (month)", "column"),
            bound("Sales.Fiscal Year", "row"),
            bound("Sales.Kind", "row"),
            bound("Total", "value"),
        ])
    };
    for intent in ["heatmap", "pivot_matrix"] {
        assert_eq!(
            sorts(intent, dated(), json!({})),
            ["Fiscal Year asc", "Day (month) asc"]
        );
    }
    assert!(sorts("table", dated(), json!({})).is_empty());
    let mut chosen = dated();
    chosen[3]["sort_order"] = json!("desc");
    assert_eq!(sorts("heatmap", chosen, json!({})), ["Total desc"]);
}

#[test]
fn a_table_calculation_filter_can_choose_values() {
    let query = |op: &str, operator: &str, values: Value| {
        let mut input = formatted_request(
            "table",
            json!([
                binding("region", "row", Value::Null, ""),
                binding("revenue", "value", Value::Null, ""),
            ]),
        );
        let metrics = input["model"]["metrics"].as_array_mut().unwrap();
        let metric = metrics
            .iter_mut()
            .find(|metric| metric["name"] == "revenue")
            .unwrap();
        let body = metric["expression"].clone();
        let mut key = body["children"][0].clone();
        key["name"] = json!("region");
        let mut layer = body.clone();
        layer["kind"] = json!("window");
        layer["name"] = json!("lookup");
        layer["op"] = json!(op);
        layer["children"] = json!([body, key]);
        metric["expression"] = layer;
        input["interaction"] = json!({"pages":[],"global_filters":[{
            "filter_id":"f","scope":"visual","target_visual_ids":["regions"],
            "target_field":"measure:sales.revenue","operator":operator,"values":values}]});
        compile(&input).expect("diagnosed filter")["visuals"][0]["query"].clone()
    };
    for (operator, op, values) in [
        ("equals", "eq", json!([true])),
        ("in", "in", json!([1, 2])),
        ("not_in", "not_in", json!(["Top"])),
    ] {
        let found = query("along:1", operator, values.clone());
        assert_eq!(found["filters"][0]["op"], op);
        assert_eq!(found["filters"][0]["values"], values);
    }
    assert!(query("along:1", "in", json!([1, null])).is_null());
    assert!(query("along:1", "greater_than", json!(["Top"])).is_null());
    assert!(query("", "in", json!([1, 2])).is_null());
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
fn single_value_kinds_carry_their_format_and_plain_slicers_do_not() {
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
fn spread_tables_need_one_path_with_repeated_rows() {
    let spread = |links: &[[&'static str; 4]]| {
        dataviz_render_plan::spread_lookups(&json!({}), links.iter().copied())
    };
    let links = [
        ["Sales", "Bridge", "many_to_many", "both"],
        ["Bridge", "Group", "many_to_one", "single"],
    ];
    assert_eq!(
        spread(&links),
        Some(json!({"Bridge": ["Sales"], "Sales": ["Bridge", "Group"]}))
    );
    assert_eq!(
        spread(&[
            links[0],
            links[1],
            ["Sales", "Group", "many_to_one", "single"]
        ]),
        Some(json!({"Bridge": ["Sales"], "Sales": ["Bridge"]}))
    );
    assert_eq!(spread(&[links[0], links[0]]), None);
}

#[test]
fn filter_reach_follows_single_relationships_one_way() {
    for (cardinality, cross_filter, back) in [
        ("many_to_many", "single", false),
        ("many_to_many", "both", true),
        ("many_to_many", "", true),
        ("many_to_one", "single", false),
        ("many_to_one", "both", true),
        ("one_to_one", "single", true),
    ] {
        let reach = dataviz_render_plan::filter_reach(
            ["fact", "tags"].into_iter(),
            [["fact", "tags", cardinality, cross_filter]].into_iter(),
        );
        assert_eq!(reach["fact"], BTreeSet::from(["tags"]));
        assert_eq!(
            reach["tags"].contains("fact"),
            back,
            "{cardinality} {cross_filter}"
        );
    }
}

#[test]
fn independent_axes_require_both_groups_to_be_isolated_and_measured() {
    let both = names(&["Axis", "Sales"]);
    let sales = names(&["Sales"]);
    let choose = dataviz_render_plan::independent_axes;
    assert_eq!(choose(&both, &both, &both, &both), Some("Axis"));
    assert_eq!(choose(&both, &both, &sales, &both), None);
    assert_eq!(choose(&both, &both, &both, &sales), None);
    assert_eq!(choose(&both, &sales, &both, &both), None);
    assert_eq!(
        choose(&names(&["Axis", "Sales", "Filter"]), &both, &both, &both),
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
            &dataviz_render_plan::disconnected(
                &names(groups),
                &names(&["Date", "Pick", "Sales"]),
                &json!({"Date":[],"Order":["Sales"],"Other":[],"Pick":[],"Sales":["Date","Order"]}),
            ),
            &lookups,
            &pair,
            &json!({"Sales": ["Tag"]}),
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
    let picked = ["Pick", "Sales"];
    assert_eq!(
        source(&picked, &picked, &["Pick"], none.clone()).as_deref(),
        Some("Sales")
    );
    assert_eq!(source(&picked, &picked, &picked, none.clone()), None);
    assert_eq!(source(&picked, &picked, &[], none.clone()), None);
    let unread = ["Other", "Sales"];
    assert_eq!(source(&unread, &unread, &["Other"], none.clone()), None);
    let tagged = ["Sales", "Tag"];
    assert_eq!(
        source(&tagged, &tagged, &["Tag"], none.clone()).as_deref(),
        Some("Sales")
    );
    assert_eq!(source(&tagged, &tagged, &tagged, none.clone()), None);
    assert_eq!(source(&tagged, &tagged, &[], none.clone()), None);
    let lone = ["Date", "Order"];
    assert_eq!(source(&lone, &lone, &["Date"], none.clone()), None);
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
fn standalone_selected_value_uses_the_parameter_table() {
    let mut input = related_request("textbox", json!([bound("Label", "value")]));
    let label = &mut input["model"]["metrics"][2]["expression"];
    let alternate = label.clone();
    label["kind"] = json!("modify");
    label["name"] = json!("selected_value");
    label["value"] = Value::Null;
    label["children"] = json!([
        {"kind":"field_ref","entity":"Notes","name":"Text","children":[],
         "op":"","value":null,"data_type":"unknown","distinct":false},
        alternate
    ]);
    input["interaction"] = json!({"pages":[],"global_filters":[
        {"filter_id":"a","scope":"workbook","target_visual_ids":[],"target_field":"Order.Number","operator":"equals","values":[1]},
        {"filter_id":"b","scope":"workbook","target_visual_ids":[],"target_field":"Notes.Text","operator":"equals","values":["A"]}
    ]});
    let output = compile(&input).expect("snapshot");
    let query = &output["visuals"][0]["query"];
    assert_eq!(query["from_datasource"], "Notes");
    assert_eq!(query["group_by"], json!([]));
    assert_eq!(query["filters"].as_array().unwrap().len(), 1);
    assert_eq!(query["filters"][0]["expression"]["name"], "Text");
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
    let lookups = json!({"A":["D"],"B":["D","E"]});
    let facts = |read: &[&str], groups: &[&str]| {
        dataviz_render_plan::query_facts(
            &names(read),
            &names(groups),
            &names(&["P"]),
            &lookups,
            &json!({"A":["F"]}),
            None,
        )
    };
    assert_eq!(facts(&["A", "B", "D"], &["D"]).unwrap(), ["A", "B"]);
    assert_eq!(facts(&["A", "B", "P"], &["P"]).unwrap(), ["A", "B"]);
    assert_eq!(
        facts(&["A", "D"], &[]).unwrap_err(),
        "visual query requires exactly one unambiguous entity; cross-source joins are not inferred"
    );
    assert_eq!(
        facts(&["A", "B", "E"], &["E"]).unwrap_err(),
        "grouping by a field of 'E' needs one active many-to-one path from 'A'"
    );
    assert_eq!(
        facts(&["A", "E"], &["F"]).unwrap_err(),
        "grouping by a field of 'F' needs one active many-to-one path from 'E'"
    );
    let shared = json!({"B":["F"]});
    assert_eq!(
        dataviz_render_plan::query_facts(
            &names(&["A", "B", "F"]),
            &names(&["F"]),
            &names(&[]),
            &shared,
            &json!({"A":["F"]}),
            None
        )
        .unwrap(),
        ["A", "B"]
    );
}

#[test]
fn a_fact_without_the_group_table_repeats_its_measure_when_another_one_is_required() {
    let lookups = json!({"A":["D"],"B":["D","E"]});
    let facts = |read: &[&str], groups: &[&str], related: &Value| {
        dataviz_render_plan::query_facts(
            &names(read),
            &names(groups),
            &names(&["P"]),
            &lookups,
            &Value::Null,
            Some(related),
        )
    };
    let read = ["A", "B", "D", "E"];
    assert_eq!(facts(&read, &["D", "E"], &Value::Null).unwrap(), ["A", "B"]);
    assert!(facts(&["A", "B", "F"], &["F"], &Value::Null).is_err());
    let near = json!({"B":["F"]});
    assert_eq!(facts(&["A", "B", "F"], &["F"], &near).unwrap(), ["A", "B"]);
    assert_eq!(
        facts(&["A", "B", "F", "P"], &["F", "P"], &near).unwrap(),
        ["A", "B"]
    );
    assert!(facts(&["A", "B", "F"], &["F"], &json!({"B":["A", "F"]})).is_err());
    let filter = |op: &str, kind: &str| json!([{"op":op,"expression":{"kind":kind}}]);
    let needs = |filters: Value| dataviz_render_plan::needs_a_measure(filters.as_array().unwrap());
    assert!(needs(filter("is_not_null", "measure_ref")));
    assert!(!needs(filter("is_not_null", "field_ref")));
    assert!(!needs(filter("gt", "measure_ref")));
}

#[test]
fn a_two_way_table_is_bridged_through_one_shared_table() {
    let link = |from: &str, to: &str, cross_filter: &str| {
        json!({"from_entity":from,"to_entity":to,
        "from_fields":["k"],"to_fields":["k"],"cardinality":"many_to_one","cross_filter":cross_filter})
    };
    let bridged = |links: &[Value]| dataviz_render_plan::bridged_lookups(links.iter());
    let plan = link("Plan", "Month", "single");
    let date = link("Date", "Month", "both");
    assert_eq!(
        bridged(&[plan.clone(), date.clone()]),
        Some(json!({"Plan":["Date"]}))
    );
    assert_eq!(
        bridged(&[plan.clone(), link("Date", "Month", "single")]),
        None
    );
    assert_eq!(bridged(&[plan.clone(), date.clone(), date.clone()]), None);
    let second = [link("Plan", "Week", "single"), link("Date", "Week", "both")];
    assert_eq!(
        bridged(&[&[plan.clone(), date.clone()][..], &second[..]].concat()),
        None
    );
    for (key, value) in [
        ("cardinality", json!("many_to_many")),
        ("join_key_mode", json!("date_part")),
        ("from_fields", json!(["k", "l"])),
    ] {
        let mut changed = plan.clone();
        changed[key] = value;
        assert_eq!(bridged(&[changed, date.clone()]), None, "{key}");
    }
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
    for formatting in [
        json!({}),
        json!([{"card":"values"}]),
        json!([{"card":"values","properties":{"a":"x".repeat(70_000)}}]),
    ] {
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({"native_formatting":formatting});
        assert!(compile(&input).is_err());
    }
}

#[test]
fn recompilation_adds_the_color_measure_without_changing_the_view() {
    let mut input = formatted_request(
        "line",
        json!([
            binding("region", "x_axis", Value::Null, ""),
            binding("revenue", "y_axis", Value::Null, "")
        ]),
    );
    input["presentation"]["pages"][0]["visuals"][0]["properties"] =
        json!({"pbir_visual_type":"lineChart"});
    let original = compile(&input).unwrap();
    input["presentation"]["pages"][0]["visuals"][0]["properties"]["color_scale"] = json!({"input":"measure:cost","supplemental":true,"min_color":"#123456","max_color":"#FFFFFF"});
    let mut output = compile(&input).unwrap();
    let visual = &mut output["visuals"][0];
    assert_eq!(
        visual["data_roles"]
            .as_object_mut()
            .unwrap()
            .remove("color"),
        Some(json!("measure:__format_color"))
    );
    let item = visual["query"]["select"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(item["alias"], "__format_color");
    assert_eq!(item["expression"]["name"], "cost");
    assert_eq!(output, original);
}

#[test]
fn every_visual_property_has_an_example_for_the_web_editor() {
    let examples: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/visual_properties.json")).expect("examples");
    let mut shown = BTreeSet::new();
    for example in &examples {
        let mut input = formatted_request("table", example["bindings"].clone());
        let visual = &mut input["presentation"]["pages"][0]["visuals"][0];
        visual["intent"] = example["intent"].clone();
        visual["properties"] = example["properties"].clone();
        assert!(compile(&input).is_ok(), "{example}");
        let properties = example["properties"].as_object().expect("properties");
        shown.extend(properties.keys().map(String::as_str));
    }
    assert_eq!(shown, BTreeSet::from(VISUAL_PROPERTIES));
}

#[test]
fn ranked_text_shares_the_roles_of_plain_measures() {
    let ranked = |position: usize| {
        json!({"value_ref":format!("field:__inline_{position}"),"entity":"sales","key":"region",
        "measure":"margin","direction":"desc"})
    };
    let mut named = ranked(1);
    named["column"] = json!("region_name");
    let request = |bindings: Value, values: Value| {
        let mut input = formatted_request("text_box", bindings);
        input["model"]["metrics"][0]["format_string"] = json!("$#,##0");
        input["model"]["metrics"][2]["format_string"] = json!("0.0%");
        input["model"]["entities"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"region_name","hidden":false,"expression":null}));
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({"inline_values":values});
        input
    };
    let plain = json!([binding("revenue", "value", Value::Null, "")]);
    let output = compile(&request(plain.clone(), json!([named, ranked(3)]))).unwrap();
    let visual = &output["visuals"][0];
    assert_eq!(
        visual["data_roles"],
        json!({"value":"field:__inline_1","value_2":"measure:revenue","value_3":"field:__inline_3"})
    );
    assert_eq!(
        visual["role_formats"],
        json!({"measure:revenue":"$#,##0","field:__inline_3":"0.0%"})
    );
    assert_eq!(visual["query"]["group_by"], json!([]));
    assert_eq!(visual["query"]["from_datasource"], "sales");
    let aliases: Vec<&str> = visual["query"]["select"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["alias"].as_str())
        .collect();
    assert_eq!(aliases, ["revenue", "__inline_1", "__inline_3"]);

    let mut own = ranked(1);
    own["format_string"] = json!("0%");
    let alone = compile(&request(json!([]), json!([own]))).unwrap();
    assert_eq!(
        alone["visuals"][0]["role_formats"],
        json!({"field:__inline_1":"0%"})
    );

    let mut calculated = request(json!([]), json!([ranked(1)]));
    calculated["model"]["entities"][0]["fields"][0]["expression"] = json!({"kind":"literal","name":"","entity":"","value":"a","data_type":"string","op":"","distinct":false,"children":[]});
    let output = compile(&calculated).unwrap();
    assert_eq!(output["visuals"][0]["query"], Value::Null);
    assert_eq!(
        output["visuals"][0]["data_roles"],
        json!({"value":"field:__inline_1"})
    );

    let changed = |key: &str, value: Value| {
        let mut entry = ranked(1);
        entry[key] = value;
        json!([entry])
    };
    let nine: Vec<Value> = (1..=9).map(ranked).collect();
    for (bindings, values) in [
        (json!([]), json!([])),
        (json!([]), json!(nine)),
        (json!([]), json!([ranked(2)])),
        (plain.clone(), json!([ranked(3)])),
        (json!([]), json!([ranked(1), ranked(1)])),
        (json!([]), json!([ranked(2), ranked(1)])),
        (json!([]), changed("value_ref", json!("field:__inline_01"))),
        (json!([]), changed("direction", json!("down"))),
        (json!([]), changed("key", json!(""))),
        (json!([]), changed("column", Value::Null)),
        (json!([]), changed("query", json!({}))),
        (
            json!([binding("revenue", "tooltip", Value::Null, "")]),
            json!([ranked(1)]),
        ),
    ] {
        assert!(
            compile(&request(bindings, values.clone())).is_err(),
            "{values}"
        );
    }
    let mut table = request(json!([]), json!([ranked(1)]));
    table["presentation"]["pages"][0]["visuals"][0]["intent"] = json!("table");
    assert!(compile(&table).is_err());
}

#[test]
fn tab_order_is_independent_of_geometry() {
    let mut input = formatted_request(
        "table",
        json!([binding("revenue", "value", Value::Null, "")]),
    );
    for order in [2, -1] {
        input["presentation"]["pages"][0]["visuals"][0]["tab_order"] = json!(order);
        let output = compile(&input).expect("snapshot");
        assert_eq!(output["visuals"][0]["tab_order"], order);
        assert_eq!(output["visuals"][0]["geometry"]["z_index"], 0);
    }
}

#[test]
fn a_visual_keeps_the_look_its_author_chose() {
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
    let look = json!({"show_category_labels":true,"show_data_labels":false,"show_title":false,"background_color":"#FFF2CC"});
    let output = drawn(look.clone()).expect("snapshot");
    assert_eq!(output["visuals"][0]["properties"], look);
    for allowed in [
        json!({"background_color":"transparent"}),
        json!({"background_color":"#E6E6E64D"}),
        json!({"text_color":"#123456","font_size_pt":14.5,"bold":false,"italic":true,"text_align":"center","vertical_align":"top"}),
    ] {
        let output = drawn(allowed.clone()).expect("snapshot");
        assert_eq!(output["visuals"][0]["properties"], allowed);
    }
    let styled = json!({"font_family":"Arial","underline":true,"title_background_color":"#DFEDEB","color":"#4E79A7"});
    let output = drawn(styled.clone()).expect("snapshot");
    for key in styled.as_object().unwrap().keys() {
        assert!(output["visuals"][0].get(key).is_none(), "{key}");
    }
    for style in [
        json!({"show_title":"no"}),
        json!({"color":"transparent"}),
        json!({"font_family":""}),
        json!({"underline":"yes"}),
        json!({"title_background_color":"red"}),
        json!({"text_color":"transparent"}),
        json!({"font_size_pt":0}),
        json!({"text_align":"bad"}),
        json!({"bold":"yes"}),
        json!({"background_color":"red"}),
        json!({"background_color":"#FFF"}),
        json!({"background_color":"#123456789"}),
        json!({"background_color":null}),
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

#[test]
fn cell_formats_accept_only_bound_style_shapes_and_solid_colors() {
    let drawn = |formats: Value| {
        let mut input = formatted_request(
            "table",
            json!([binding("revenue", "value", Value::Null, "")]),
        );
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({"display_style": {"cell_formats": formats}});
        compile(&input).map(|output| output["visuals"][0]["cell_formats"].clone())
    };
    let formats = json!({"measure:revenue": {
        "bars": {"positive":"#00aaff", "negative":"#cc4455", "reverse":true},
        "scale": {"min":"#FFFFFF", "max":"#D4EDFC", "null_as_zero":true}
    }});
    assert_eq!(drawn(formats.clone()).expect("cell formats"), formats);
    for invalid in [
        json!({}),
        json!({"revenue":{"bars":{"positive":"#000000"}}}),
        json!({"measure:revenue":{}}),
        json!({"measure:revenue":{"bars":{"positive":"url(unsafe)"}}}),
        json!({"measure:revenue":{"bars":{"positive":"#123456", "reverse":1}}}),
        json!({"measure:revenue":{"scale":{"min":"transparent","max":"#FFFFFF"}}}),
        json!({"measure:revenue":{"scale":{"min":"#000000","max":"#FFFFFF","query":"raw"}}}),
    ] {
        assert!(drawn(invalid).is_err());
    }
}

#[test]
fn cell_icons_accept_only_closed_bounded_rules() {
    let drawn = |icons: Value| {
        let mut input = formatted_request(
            "table",
            json!([binding("revenue", "value", Value::Null, "")]),
        );
        let formats = json!({"measure:revenue": {
            "bars": {"positive":"#00aaff"},
            "scale": {"min":"#FFFFFF", "max":"#D4EDFC"},
            "icons": icons
        }});
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({"display_style": {"cell_formats": formats}});
        compile(&input)
            .map(|output| output["visuals"][0]["cell_formats"]["measure:revenue"]["icons"].clone())
    };
    let rule = json!({"icon":"A1","gte":{"percent":0.5}});
    for layout in ["before", "after", "only"] {
        let icons = json!({"layout":layout,"rules":[
            {"icon":"SignalBarFull","gte":{"percent":1}},
            {"icon":"Circle25","gt":{"percent":0},"lte":{"value":-2.5}},
            {"icon":"x","lt":{"value":100}}
        ]});
        assert_eq!(drawn(icons.clone()).expect("cell icons"), icons);
    }
    let longest = format!("A{}", "b".repeat(63));
    let full = vec![json!({"icon":longest,"lt":{"value":1}}); 16];
    assert!(drawn(json!({"layout":"before","rules":full})).is_ok());
    for invalid in [
        json!(null),
        json!({}),
        json!({"rules":[rule]}),
        json!({"layout":"Before","rules":[rule]}),
        json!({"layout":"before","rules":[]}),
        json!({"layout":"before","rules":rule}),
        json!({"layout":"before","rules":vec![rule.clone(); 17]}),
        json!({"layout":"before","rules":[rule],"align":"top"}),
    ] {
        assert!(drawn(invalid.clone()).is_err(), "{invalid}");
    }
    for invalid in [
        json!({"icon":"A"}),
        json!({"gte":{"value":1}}),
        json!({"icon":"","gte":{"value":1}}),
        json!({"icon":"1A","gte":{"value":1}}),
        json!({"icon":"A-b","gte":{"value":1}}),
        json!({"icon":format!("{longest}b"),"gte":{"value":1}}),
        json!({"icon":"A","gt":{"value":1},"gte":{"value":1}}),
        json!({"icon":"A","lt":{"value":1},"lte":{"value":1}}),
        json!({"icon":"A","gte":{"value":1},"color":"#000000"}),
        json!({"icon":"A","gte":1}),
        json!({"icon":"A","gte":{}}),
        json!({"icon":"A","gte":{"value":"1"}}),
        json!({"icon":"A","gte":{"percent":1.01}}),
        json!({"icon":"A","gte":{"percent":-0.01}}),
        json!({"icon":"A","gte":{"percent":0.5,"value":1}}),
    ] {
        let icons = json!({"layout":"before","rules":[rule, invalid]});
        assert!(drawn(icons).is_err(), "{invalid}");
    }
}

#[test]
fn totals_are_kept_only_when_they_can_be_calculated() {
    let region = binding("region", "row", Value::Null, "");
    let revenue = binding("revenue", "value", Value::Null, "");
    let drawn = |bindings: Value, totals: Value| {
        let mut input = formatted_request("table", bindings);
        input["presentation"]["pages"][0]["visuals"][0]["properties"] =
            json!({"display_style": {"totals": totals}});
        compile(&input).map(|output| output["visuals"][0]["totals"].clone())
    };
    let asked = json!({"rows": [0], "columns": []});
    let none = json!({"rows": [], "columns": []});
    let both = json!([region, revenue]);
    let placed = json!({"rows": [0,1], "columns": [], "row_position": "top"});
    assert_eq!(
        drawn(both.clone(), placed.clone()).expect("placement"),
        placed
    );
    assert_eq!(drawn(both.clone(), asked.clone()).expect("snapshot"), asked);
    assert_eq!(
        drawn(json!([region]), asked.clone()).expect("snapshot"),
        none
    );
    assert_eq!(drawn(both.clone(), none.clone()).expect("snapshot"), none);
    for invalid in [
        json!({}),
        json!({"rows": [0]}),
        json!({"rows": [1, 0], "columns": []}),
        json!({"rows": ["0"], "columns": []}),
        json!({"rows": [64], "columns": []}),
        json!({"rows": [0], "columns": [], "row_position": "middle"}),
    ] {
        assert!(drawn(both.clone(), invalid).is_err());
    }
}

#[test]
fn a_filter_on_a_calculated_value_leaves_the_totals_out() {
    let measure = json!({"kind": "measure_ref", "name": "Revenue"});
    let field = json!({"kind": "field_ref", "name": "Region"});
    let mut visual = json!({"query": {
        "select": [{"alias": "Region", "expression": field}, {"alias": "Revenue", "expression": measure}],
        "group_by": [field],
        "filters": [{"op": "gt", "values": [5], "expression": measure}]
    }});
    let style = json!({"display_style": {"totals": {"rows": [0], "columns": []}}});
    dataviz_render_plan::apply_display(&mut visual, &style);
    assert_eq!(
        visual["totals"],
        json!({"rows": [], "columns": [], "unavailable": true})
    );
    assert!(dataviz_render_plan::loses_totals(&visual));
    visual["query"]["filters"][0]["expression"] = field;
    dataviz_render_plan::apply_display(&mut visual, &style);
    assert_eq!(visual["totals"], json!({"rows": [0], "columns": []}));
    visual["query"]["select"][1]["alias"] = json!("__sort_profit");
    dataviz_render_plan::apply_display(&mut visual, &style);
    assert_eq!(visual["totals"], json!({"rows": [0], "columns": []}));
    visual["query"]["select"][1]["alias"] = json!("__sort_0");
    dataviz_render_plan::apply_display(&mut visual, &style);
    assert_eq!(visual["totals"], json!({"rows": [], "columns": []}));
}
