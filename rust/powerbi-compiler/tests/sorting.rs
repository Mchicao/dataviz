use serde_json::{Value, json};
use std::collections::BTreeMap;

const REQUEST: &str = r#"{"protocol":"dataviz.powerbi_compiler.v1","destination":"d","origin":"o","doc_name":"D","source":{"origin":"o","artifact_path":"p","artifact_hash":"h","source_ast_schema_version":"2"},"model":{"name":"M","schema_version":"2","relationships":1,"lookups":{"Sales":["Region"]},"filter_reach":{"Sales":["Region"],"Region":[]},"entities":[{"name":"Region","fields":[{"name":"Name","expr":null},{"name":"Rank","expr":null},{"name":"Kind","expr":null}]},{"name":"Sales","fields":[{"name":"Amount","expr":null},{"name":"Day","expr":null}]}],"metrics":[{"name":"Total","entity":"Sales","format_string":"Whole Number","expr":0},{"name":"Other","entity":"Sales","format_string":"","expr":0},{"name":"Mixed","entity":"Sales","format_string":"","expr":3},{"name":"Raw","entity":"Sales","format_string":"","expr":2}],"parameters":[],"nodes":[["agg","sum","",[1]],["field_ref","Amount","Sales",[]],["opaque","dax","",[]],["measure_ref","Raw","",[]]]},"semantic_notes":[],"nodes":[{"k":"document","t":"pbip","n":"D","i":"s","a":{},"r":null,"c":[1,9]},{"k":"datasource","t":"semantic_model","n":"D","i":"s","a":{},"r":null,"c":[2,6]},{"k":"datasource","t":"table","n":"Region","i":"s","a":{},"r":null,"c":[3,4,5]},{"k":"field","t":"column","n":"Name","i":"s","a":{"format":null,"sort_by":"Rank"},"r":null,"c":[]},{"k":"field","t":"column","n":"Rank","i":"s","a":{"format":null,"sort_by":null},"r":null,"c":[]},{"k":"field","t":"column","n":"Kind","i":"s","a":{"format":null,"sort_by":null},"r":null,"c":[]},{"k":"datasource","t":"table","n":"Sales","i":"s","a":{},"r":null,"c":[7,8]},{"k":"field","t":"column","n":"Amount","i":"s","a":{"format":null,"sort_by":null},"r":null,"c":[]},{"k":"field","t":"column","n":"Day","i":"s","a":{"format":null,"sort_by":null},"r":null,"c":[]},{"k":"datasource","t":"report","n":"R","i":"s","a":{},"r":null,"c":[10]},{"k":"page","t":"page","n":"p","i":"s","a":{"page_id":"p","width":100.0,"height":100.0},"r":null,"c":[11]},{"k":"visual","t":"visual","n":"v","i":"s","a":{"visual_type":"NATIVE","visual_id":"v","projections":null},"r":{"pbix_bindings":[BINDINGS]ORDER},"c":[]}],"variation_levels":[],"fold":{},"lower":{},"escapes":{}}"#;

fn named(expression: &Value) -> String {
    let name = expression["name"].as_str().unwrap();
    match expression["children"].as_array() {
        Some(children) if !children.is_empty() => {
            let inner: Vec<String> = children.iter().map(named).collect();
            format!("{name}({})", inner.join(","))
        }
        _ => name.to_owned(),
    }
}

fn answer(native: &str, bindings: &str, order: &str) -> Value {
    answer_with(native, bindings, order, "")
}

fn answer_with(native: &str, bindings: &str, order: &str, extra: &str) -> Value {
    let fields: Vec<String> = bindings
        .split(' ')
        .map(|pair| {
            let (role, name) = pair.split_once('=').unwrap();
            let (aggregation, name) = name
                .split_once(':')
                .map_or((None, name), |(operation, name)| (Some(operation), name));
            let (kind, entity) = match name {
                "Total" | "Other" | "Mixed" => ("Measure", "Sales"),
                "Day" => ("Column", "Sales"),
                _ => ("Column", "Region"),
            };
            json!({"kind":kind,"entity":entity,"property":name,"aggregation":aggregation,"role":role})
                .to_string()
        })
        .collect();
    let sorted = order
        .split_once(' ')
        .map_or(String::new(), |(key, direction)| {
            let item = key.parse::<usize>().map_or_else(
                |_| json!({"measure":key,"direction":direction}),
                |index| json!({"index":index,"direction":direction}),
            );
            format!(r#","pbix_order_by":[{item}]"#)
        });
    let request = REQUEST
        .replace("NATIVE", native)
        .replace("BINDINGS", &fields.join(","))
        .replace("ORDER", &format!("{sorted}{extra}"));
    serde_json::from_slice(&dataviz_powerbi_compiler::run(request.as_bytes())).unwrap()
}

fn drawn(native: &str, bindings: &str, order: &str) -> String {
    let output = answer(native, bindings, order);
    let visual = &output["body"]["visuals"][0];
    if visual["query"].is_null() {
        return format!("{} unavailable", visual["kind"].as_str().unwrap());
    }
    let sorts: Vec<String> = visual["query"]["sort_by"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| {
            format!(
                "{} {}",
                named(&key["expression"]),
                key["direction"].as_str().unwrap()
            )
        })
        .collect();
    let stacked = if visual["stacked"] == true {
        "stacked "
    } else {
        ""
    };
    format!(
        "{} {stacked}{}",
        visual["kind"].as_str().unwrap(),
        sorts.join(",")
    )
}

#[test]
fn visuals_follow_the_sort_columns_and_the_stacking_of_the_source() {
    for (native, bindings, order, expected) in [
        ("barChart", "Category=Name Y=Total", "", "bar Rank asc"),
        (
            "barChart",
            "Category=Kind Series=Name Y=Total",
            "2 desc",
            "stacked_bar Total desc,Rank asc",
        ),
        (
            "barChart",
            "Category=Kind Series=Name Y=Total",
            "",
            "stacked_bar Kind asc,Rank asc",
        ),
        (
            "pivotTable",
            "Rows=Kind Columns=Name Values=Total",
            "",
            "matrix Kind asc,Rank asc",
        ),
        ("tableEx", "Values=Kind Values=Total", "", "table "),
        (
            "columnChart",
            "Category=Kind Y=Total Y=Other",
            "",
            "stacked_column ",
        ),
        ("columnChart", "Category=Kind Y=Total", "", "column "),
        (
            "clusteredColumnChart",
            "Category=Kind Y=Total Y=Other",
            "",
            "column ",
        ),
        (
            "kpi",
            "TrendLine=Day Indicator=Total",
            "Other desc",
            "kpi Other desc",
        ),
        ("kpi", "TrendLine=Day Indicator=Total", "Mixed desc", "kpi "),
        (
            "lineStackedColumnComboChart",
            "Category=Kind Series=Name Y=Total Y2=Other",
            "3 desc",
            "combo stacked restore_filter(Other,Name,Rank) desc,Rank asc",
        ),
        (
            "clusteredBarChart",
            "Category=Kind Y=Total Tooltips=Mixed Tooltips=Other",
            "",
            "bar ",
        ),
        (
            "clusteredBarChart",
            "Category=Kind Y=Total Tooltips=Mixed",
            "2 desc",
            "bar unavailable",
        ),
        (
            "lineClusteredColumnComboChart",
            "Category=Kind Series=Kind Y=Total Y2=Other",
            "",
            "combo ",
        ),
    ] {
        assert_eq!(
            drawn(native, bindings, order),
            expected,
            "{native} {bindings}"
        );
    }
}

#[test]
fn sorting_by_a_column_does_not_move_it() {
    let bindings = "Values=Kind Values=Total Values=Other";
    let output = answer("tableEx", bindings, "2 desc");
    let shown = output["presentation"]["pages"][0]["visuals"][0]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|binding| {
            let id = binding["binding_id"].as_str().unwrap();
            format!(
                "{} {}",
                id.rsplit("::").next().unwrap(),
                binding["field_name"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        ["value_0 Kind", "value_2_1 Total", "value_3_2 Other"]
    );
    assert_eq!(drawn("tableEx", bindings, "2 desc"), "table Other desc");
}

#[test]
fn an_unconverted_sort_or_tooltip_keeps_the_visual_and_a_note() {
    let tooltip = answer(
        "clusteredBarChart",
        "Category=Kind Y=Total Tooltips=Mixed",
        "",
    );
    assert!(tooltip["notes"].as_array().unwrap().iter().any(|note| {
        note == "p::v: the tooltip measure Mixed cannot be converted and is left out"
    }));
    let output = answer("kpi", "TrendLine=Day Indicator=Total", "Mixed desc");
    assert!(output["notes"].as_array().unwrap().iter().any(|note| {
        note == "p::v: the trend is sorted by a measure that cannot be converted; the latest period is shown"
    }));
}

#[test]
fn authored_styles_reach_the_visual() {
    for (native, bindings, style, expected) in [
        (
            "slicer",
            "Values=Kind",
            r#"{"data.mode":"'Dropdown'","selection.singleSelect":"true"}"#,
            r#"{"slicer_style":"dropdown","selection_mode":"single"}"#,
        ),
        (
            "slicer",
            "Values=Kind",
            r#"{"data.mode":"'Basic'"}"#,
            r#"{"slicer_style":"list","selection_mode":"multi"}"#,
        ),
        (
            "slicer",
            "Values=Kind",
            r#"{"data.mode":"'Basic'","general.orientation":"1D"}"#,
            r#"{"slicer_style":"buttons","selection_mode":"multi"}"#,
        ),
        (
            "slicer",
            "Values=Day",
            r#"{"data.mode":"'Between'"}"#,
            r#"{"slicer_style":"range","selection_mode":"range"}"#,
        ),
        (
            "slicer",
            "Values=Kind",
            r#"{"data.mode":"'Basic'","header.show":"false"}"#,
            r#"{"slicer_style":"list","selection_mode":"multi","show_title":false}"#,
        ),
        (
            "slicer",
            "Values=Kind",
            r#"{"data.mode":"'Basic'","header.show":"true"}"#,
            r#"{"slicer_style":"list","selection_mode":"multi"}"#,
        ),
        (
            "slicer",
            "Values=Day",
            r#"{"data.mode":"'Relative'"}"#,
            r#"{}"#,
        ),
        (
            "advancedSlicerVisual",
            "Values=Kind",
            r#"{}"#,
            r#"{"slicer_style":"buttons","selection_mode":"multi"}"#,
        ),
        (
            "scatterChart",
            "Category=Kind X=Total Y=Other",
            r#"{"categoryLabels.show":"true"}"#,
            r#"{"labels":true}"#,
        ),
        (
            "lineClusteredColumnComboChart",
            "Category=Kind Y=Total Y2=Other",
            r#"{"valueAxis.secShow":"false","valueAxis.secStart":"0D","valueAxis.secEnd":"1.5D"}"#,
            r#"{"second_axis":{"show":false,"start":0.0,"end":1.5}}"#,
        ),
        (
            "lineClusteredColumnComboChart",
            "Category=Kind Y=Total Y2=Other",
            r#"{"valueAxis.secEnd":"nanD"}"#,
            r#"{}"#,
        ),
    ] {
        let extra = format!(r#","pbix_style":{style}"#);
        let output = answer_with(native, bindings, "", &extra);
        let visual = &output["body"]["visuals"][0];
        let mut found = json!({});
        for key in ["slicer_style", "selection_mode", "second_axis"] {
            if !visual[key].is_null() {
                found[key] = visual[key].clone();
            }
        }
        if let Some(labels) = visual["properties"].get("show_category_labels") {
            found["labels"] = labels.clone();
        }
        if let Some(shown) = visual["properties"].get("show_title") {
            found["show_title"] = shown.clone();
        }
        let expected: Value = serde_json::from_str(expected).unwrap();
        assert_eq!(found, expected, "{native} {style}");
    }
}

#[test]
fn inverted_axes_and_step_lines_reach_the_page() {
    let entry = |properties: &[(&str, &str)], selector: Value| {
        let properties: serde_json::Map<String, Value> = properties
            .iter()
            .map(|(name, value)| {
                (
                    (*name).to_owned(),
                    json!({"expr": {"Literal": {"Value": value}}}),
                )
            })
            .collect();
        json!({"properties": properties, "selector": selector})
    };
    let series = json!({"metadata": "Total"});
    let both = json!({"valueAxis.invertAxis": "true", "categoryAxis.invertAxis": "true"});
    let step = entry(&[("lineChartType", "'step'")], Value::Null);
    let after = entry(
        &[
            ("lineChartType", "'step'"),
            ("interpolationStep", "'after'"),
        ],
        Value::Null,
    );
    let own = entry(&[("lineChartType", "'step'")], series);
    let smooth = entry(&[("lineChartType", "'smooth'")], Value::Null);
    let old = entry(&[("stepped", "true")], Value::Null);
    let turned = json!({"category": {"reversed": true}, "value": {"reversed": true}});
    let columns = "Category=Kind Y=Total";
    let combined = "Category=Kind Y=Total Y2=Other";
    let combo = "lineClusteredColumnComboChart";
    for (native, bindings, style, axes, shape, has_note) in [
        (
            "clusteredBarChart",
            columns,
            both.clone(),
            turned.clone(),
            Value::Null,
            false,
        ),
        (
            "lineChart",
            columns,
            both.clone(),
            turned,
            Value::Null,
            false,
        ),
        (
            "clusteredBarChart",
            columns,
            json!({"valueAxis.invertAxis": "false"}),
            Value::Null,
            Value::Null,
            false,
        ),
        (
            "waterfallChart",
            columns,
            both.clone(),
            json!({"value": {"reversed": true}}),
            Value::Null,
            false,
        ),
        ("pieChart", columns, both, Value::Null, Value::Null, false),
        (
            combo,
            combined,
            json!({"valueAxis.invertAxis": "true"}),
            json!({"value": {"reversed": true}, "second": {"reversed": false}}),
            Value::Null,
            false,
        ),
        (
            combo,
            combined,
            json!({"valueAxis.invertAxis": "true", "valueAxis.secShow": "false"}),
            json!({"value": {"reversed": true}}),
            Value::Null,
            false,
        ),
        (
            "lineChart",
            columns,
            json!({"lineStyles": [step]}),
            Value::Null,
            json!("step_center"),
            false,
        ),
        (
            "areaChart",
            columns,
            json!({"lineStyles": [after]}),
            Value::Null,
            json!("step_after"),
            false,
        ),
        (
            combo,
            combined,
            json!({"lineStyles": [old]}),
            Value::Null,
            json!("step_center"),
            false,
        ),
        (
            "lineChart",
            columns,
            json!({"lineStyles": [own]}),
            Value::Null,
            Value::Null,
            true,
        ),
        (
            "lineChart",
            columns,
            json!({"lineStyles": [smooth]}),
            Value::Null,
            Value::Null,
            true,
        ),
        (
            "clusteredBarChart",
            columns,
            json!({"lineStyles": [step]}),
            Value::Null,
            Value::Null,
            false,
        ),
    ] {
        let output = answer_with(native, bindings, "", &format!(r#","pbix_style":{style}"#));
        let properties = &output["presentation"]["pages"][0]["visuals"][0]["properties"];
        assert_eq!(properties["axes"], axes, "{native} {style}");
        assert_eq!(properties["line_type"], shape, "{native} {style}");
        let is_noted = output["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note.as_str() == Some("p::v: part of its line types is not kept"));
        assert_eq!(is_noted, has_note, "{native} {style}");
    }
}

#[test]
fn bookmark_ignores_deleted_visuals_and_keeps_live_toggles() {
    let output = answer_with(
        "bookmarkNavigator",
        "Category=Kind",
        "",
        r#","pbix_navigator":[{"kind":"bookmark","label":"Mixed","visibility":{"shown":["old"],"hidden":["v","gone"]}},{"kind":"bookmark","label":"Deleted","target_page":"lost"}]"#,
    );
    let found = &output["interaction"]["pages"][0]["navigations"];
    assert_eq!(
        found[0]["parameters"],
        json!({"label":"Mixed","hide":["p::v"],"show":[]})
    );
    assert_eq!(found[1]["target_page_id"], "lost");
}

#[test]
fn bookmark_reset_names_the_visuals_of_the_page_it_opens() {
    let output = answer_with(
        "bookmarkNavigator",
        "Category=Kind",
        "",
        r#","pbix_navigator":[{"kind":"bookmark","label":"All","resets_data":true},{"kind":"bookmark","label":"Here","resets_data":true,"reset_visuals":["v"]},{"kind":"bookmark","label":"There","target_page":"q","resets_data":true,"reset_visuals":["v"]}]"#,
    );
    let found = &output["interaction"]["pages"][0]["navigations"];
    assert_eq!(
        found[0]["parameters"],
        json!({"label":"All","resets_data":true})
    );
    for (index, visual) in [(1, "p::v"), (2, "q::v")] {
        assert_eq!(found[index]["parameters"]["reset_visuals"], json!([visual]));
    }
}

#[test]
fn a_bookmark_navigator_lists_its_convertible_bookmarks() {
    let actions = r#"[{"kind":"bookmark","target_page":"p","fields":[],"reason":null,"label":"Hide","visibility":{"shown":[],"hidden":["v"]}},{"kind":"bookmark","target_page":null,"fields":[],"reason":"bookmark changes data state","label":"Data"},{"kind":"bookmark","target_page":"p","fields":[],"reason":null,"label":"Show","visibility":{"shown":["v"],"hidden":[]}}]"#;
    let extra = format!(r#","pbix_navigator":{actions}"#);
    let output = answer_with("bookmarkNavigator", "Category=Kind", "", &extra);
    let found = output["interaction"]["pages"][0]["navigations"]
        .as_array()
        .unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["action_id"], "p::v::bookmark_1");
    assert_eq!(found[0]["trigger_source_id"], "p::v");
    assert_eq!(found[0]["target_page_id"], "p");
    assert_eq!(
        found[0]["parameters"],
        json!({"label":"Hide","show":[],"hide":["p::v"]})
    );
    assert_eq!(found[1]["action_id"], "p::v::bookmark_3");
    assert_eq!(found[1]["parameters"]["label"], "Show");
    assert!(output["notes"].as_array().unwrap().iter().any(|note| {
        note == "p::v: its action could not be converted (bookmark changes data state)"
    }));
}

#[test]
fn slicer_buttons_keep_their_action() {
    for kind in ["clear_filters", "apply_filters"] {
        let extra = format!(
            r#","pbix_action":{{"kind":"{kind}","target_page":null,"fields":[],"reason":null}}"#
        );
        let output = answer_with("actionButton", "Category=Kind", "", &extra);
        assert_eq!(
            output["interaction"]["pages"][0]["navigations"],
            json!([{
                "action_id": "p::v::action", "trigger_source_id": "p::v", "kind": kind,
                "target_page_id": null, "target_url": null, "parameters": {},
            }])
        );
        let told = output["notes"].to_string().contains("applies all slicers");
        assert_eq!(told, kind == "apply_filters");
    }
}

#[test]
fn a_single_quantity_formats_maps_gauges_and_funnels() {
    for (native, bindings) in [
        ("map", "Category=Name Size=Total"),
        ("gauge", "Y=Total"),
        ("funnel", "Category=Name Y=Total"),
    ] {
        let output = answer(native, bindings, "");
        assert_eq!(
            output["body"]["visuals"][0]["format_string"], "0",
            "{native}"
        );
    }
}

fn role_expressions(visual: &Value) -> BTreeMap<String, String> {
    let selected = visual["query"]["select"].as_array().unwrap();
    visual["data_roles"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(role, reference)| {
            let alias = reference.as_str().unwrap().split_once(':').unwrap().1;
            let item = selected.iter().find(|item| item["alias"] == alias);
            let shown = item.map_or_else(
                || format!("missing {alias}"),
                |item| named(&item["expression"]),
            );
            (role.clone(), shown)
        })
        .collect()
}

#[test]
fn a_sorted_group_that_is_also_counted_keeps_its_role() {
    for (native, bindings, expected) in [
        (
            "columnChart",
            "Category=Kind Series=Name Y=count:Name",
            [
                ("x_axis", "Kind"),
                ("series", "Name"),
                ("y_axis", "count(Name)"),
            ],
        ),
        (
            "columnChart",
            "Category=Kind Y=count:Name Series=Name",
            [
                ("x_axis", "Kind"),
                ("y_axis", "count(Name)"),
                ("series", "Name"),
            ],
        ),
        (
            "pivotTable",
            "Rows=Kind Columns=Name Values=count:Name",
            [
                ("row", "Kind"),
                ("column", "Name"),
                ("value", "count(Name)"),
            ],
        ),
    ] {
        let output = answer(native, bindings, "");
        let found = role_expressions(&output["body"]["visuals"][0]);
        let expected =
            BTreeMap::from(expected.map(|(role, shown)| (role.to_owned(), shown.to_owned())));
        assert_eq!(found, expected, "{native} {bindings}");
    }
}

fn template_request(native: &str, projections: Value) -> Value {
    let request = REQUEST
        .replace("NATIVE", native)
        .replace("BINDINGS", "")
        .replace("ORDER", "");
    let mut request: Value = serde_json::from_str(&request).unwrap();
    request["nodes"][11]["r"] = json!({"x": 0});
    request["nodes"][11]["a"]["projections"] = projections;
    request
}

fn compiled(request: &Value) -> Value {
    serde_json::from_slice(&dataviz_powerbi_compiler::run(
        request.to_string().as_bytes(),
    ))
    .unwrap()
}

#[test]
fn template_projections_keep_their_aggregate() {
    for (item, expected) in [
        (
            json!({"queryRef": "Count(Sales.Amount)"}),
            "count_distinct(Amount)",
        ),
        (
            json!({"queryRef": "Count(Sales.Amount)", "aggregation": "count"}),
            "count(Amount)",
        ),
        (
            json!({"queryRef": "CountNonNull('Sales'[Amount])"}),
            "count(Amount)",
        ),
        (json!({"queryRef": "Sum(Sales.Amount)"}), "sum(Amount)"),
        (json!({"queryRef": "Sales.Amount"}), "Amount"),
        (json!({"queryRef": "Sales.Total"}), "Total"),
    ] {
        let output = compiled(&template_request("card", json!({"Values": [item.clone()]})));
        assert_eq!(
            role_expressions(&output["body"]["visuals"][0]),
            BTreeMap::from([("value".to_owned(), expected.to_owned())]),
            "{item}"
        );
    }
}

fn label_of(output: &Value, field: &str) -> Value {
    let page = &output["presentation"]["pages"][0]["visuals"][0];
    let bindings = page["bindings"].as_array().unwrap();
    let found = bindings.iter().find(|item| item["field_name"] == field);
    found.unwrap()["display_name"].clone()
}

#[test]
fn a_field_renamed_in_a_visual_keeps_its_new_name() {
    let mut classic: Value = serde_json::from_str(
        &REQUEST
            .replace("NATIVE", "columnChart")
            .replace("BINDINGS", r#"{"kind":"Column","entity":"Region","property":"Kind","aggregation":null,"role":"Category"},{"kind":"Measure","entity":"Sales","property":"Total","aggregation":null,"role":"Y","display_name":"Total Profit"}"#)
            .replace("ORDER", ""),
    )
    .unwrap();
    let output = compiled(&classic);
    assert_eq!(label_of(&output, "Total"), "Total Profit");
    assert_eq!(label_of(&output, "Kind"), Value::Null);
    for name in [" ".to_owned(), "x".repeat(1025)] {
        classic["nodes"][11]["r"]["pbix_bindings"][1]["display_name"] = json!(name);
        assert_eq!(label_of(&compiled(&classic), "Total"), Value::Null);
    }
    let field = |kind: &str, entity: &str, name: &str| json!({kind:{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}});
    let mut current = template_request("columnChart", Value::Null);
    current["nodes"][11]["r"] = json!({"visual":{"visualType":"columnChart","query":{"queryState":{
        "Category":{"projections":[{"field":field("Column", "Region", "Kind"),"queryRef":"Region.Kind","displayName":"Type of region"}]},
        "Y":{"projections":[{"field":field("Measure", "Sales", "Total"),"queryRef":"Sales.Total","displayName":"Total Profit"},
            {"field":field("Measure", "Sales", "Other"),"queryRef":"Sales.Other"}]}}}}});
    let output = compiled(&current);
    assert_eq!(label_of(&output, "Kind"), "Type of region");
    assert_eq!(label_of(&output, "Total"), "Total Profit");
    assert_eq!(label_of(&output, "Other"), Value::Null);
}

fn button_slicer(measure: &str) -> Value {
    let field = |kind: &str, entity: &str, name: &str| json!({kind:{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}});
    let mut request = template_request("advancedSlicerVisual", Value::Null);
    request["nodes"][11]["r"] = json!({"visual":{"visualType":"advancedSlicerVisual",
        "objects":{"image":[{"properties":{"image":{"expr":field("Measure", "Sales", "Other")}}}]},
        "query":{"queryState":{
            "Label":{"projections":[{"field":field("Measure", "Sales", measure),"queryRef":"x"}]},
            "Values":{"projections":[{"field":field("Column", "Region", "Kind"),"queryRef":"Region.Kind"}]}},
            "sortDefinition":{"sort":[{"field":field("Measure", "Sales", measure),"direction":"Descending"}],"isDefaultSort":true}}}});
    compiled(&request)
}

#[test]
fn buttons_show_a_value_and_follow_its_order() {
    let told = |output: &Value, text: &str| {
        let notes = output["notes"].as_array().unwrap();
        notes.contains(&json!(format!("p::v: {text}")))
    };
    let output = button_slicer("Total");
    let visual = &output["body"]["visuals"][0];
    assert_eq!(
        role_expressions(visual),
        BTreeMap::from([
            ("filter_target".to_owned(), "Kind".to_owned()),
            ("label".to_owned(), "Total".to_owned())
        ])
    );
    let sort = &visual["query"]["sort_by"][0];
    assert_eq!(
        (named(&sort["expression"]), &sort["direction"]),
        ("Total".to_owned(), &json!("desc"))
    );
    assert!(told(&output, "the picture on each button is not shown"));
    let output = button_slicer("Mixed");
    let visual = &output["body"]["visuals"][0];
    assert_eq!(
        role_expressions(visual),
        BTreeMap::from([("filter_target".to_owned(), "Kind".to_owned())])
    );
    assert!(told(
        &output,
        "the value Mixed on each button cannot be calculated, so the buttons only show their names"
    ));
    assert!(told(
        &output,
        "the values are not in the order of the original report"
    ));
}

#[test]
fn a_template_aggregate_reads_its_table_and_not_a_measure_of_the_same_name() {
    let mut request = template_request(
        "card",
        json!({"Values": [{"queryRef": "Max(Region.Rank)"}]}),
    );
    request["model"]["metrics"][1]["name"] = json!("Rank");
    let output = compiled(&request);
    let expression = &output["body"]["visuals"][0]["query"]["select"][0]["expression"];
    assert_eq!(named(expression), "max(Rank)");
    assert_eq!(expression["children"][0]["entity"], "Region");
}

fn slicer_page(rule: Option<&str>, has_chart: bool) -> Value {
    let request = REQUEST
        .replace("NATIVE", "slicer")
        .replace(
            "BINDINGS",
            r#"{"kind":"Column","entity":"Region","property":"Kind","aggregation":null,"role":"Values"}"#,
        )
        .replace("ORDER", "");
    let mut request: Value = serde_json::from_str(&request).unwrap();
    let nodes = request["nodes"].as_array_mut().unwrap();
    let mut chart = nodes[11].clone();
    chart["i"] = json!("chart");
    chart["a"] = json!({"visual_type": "columnChart", "visual_id": "chart", "projections": null});
    chart["r"] = json!({"pbix_bindings": [
        {"kind": "Column", "entity": "Region", "property": "Kind", "aggregation": null, "role": "Category"},
        {"kind": "Measure", "entity": "Sales", "property": "Total", "aggregation": null, "role": "Y"},
    ]});
    let column =
        json!({"Column": {"Expression": {"SourceRef": {"Source": "r"}}, "Property": "Kind"}});
    nodes[11]["c"] = json!([12]);
    nodes.push(
        json!({"k": "filter", "t": "filter", "n": "saved", "i": "saved", "a": {}, "c": [], "r": {
            "selection": true,
            "filter": {
                "From": [{"Name": "r", "Entity": "Region", "Type": 0}],
                "Where": [{"Condition": {"In": {
                    "Expressions": [column],
                    "Values": [[{"Literal": {"Value": "'West'"}}]],
                }}}],
            },
        }}),
    );
    if has_chart {
        nodes.push(chart);
        nodes[10]["c"] = json!([11, 13]);
    }
    if let Some(kind) = rule {
        nodes[10]["r"] =
            json!({"visualInteractions": [{"source": "v", "target": "chart", "type": kind}]});
    }
    compiled(&request)
}

#[test]
fn a_saved_slicer_selection_filters_only_the_visuals_it_reaches() {
    for (rule, has_chart, expected) in [
        (Some("NoFilter"), true, vec![0, 0]),
        (Some("DataFilter"), true, vec![0, 1]),
        (None, true, vec![0, 1]),
        (None, false, vec![0]),
    ] {
        let output = slicer_page(rule, has_chart);
        let found: Vec<usize> = output["body"]["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visual| visual["query"]["filters"].as_array().unwrap().len())
            .collect();
        assert_eq!(found, expected, "{rule:?} {has_chart}");
        let saved = &output["interaction"]["pages"][0]["filters"];
        assert_eq!(saved.as_array().unwrap().len(), 1);
        assert_eq!(saved[0]["values"], json!(["West"]));
    }
}

#[test]
fn only_the_pages_the_author_hid_are_hidden_from_readers() {
    for (raw, expected) in [
        (Value::Null, false),
        (json!({"type": "Drillthrough"}), false),
        (json!({"visibility": "AlwaysVisible"}), false),
        (json!({"visibility": "HiddenInViewMode"}), true),
        (json!({"type": "Tooltip"}), false),
    ] {
        let request = REQUEST
            .replace("NATIVE", "card")
            .replace(
                "BINDINGS",
                r#"{"kind":"Measure","entity":"Sales","property":"Total","aggregation":null,"role":"Values"}"#,
            )
            .replace("ORDER", "");
        let mut request: Value = serde_json::from_str(&request).unwrap();
        request["nodes"][10]["r"] = raw.clone();
        let output = compiled(&request);
        let page = &output["presentation"]["pages"][0];
        assert_eq!(page["is_hidden"], expected, "{raw}");
    }
}

#[test]
fn tab_order_follows_groups_and_breaks_ties_by_position() {
    for nested in [false, true] {
        for excluded in [false, true] {
            let mut request = template_request("card", Value::Null);
            let nodes = request["nodes"].as_array_mut().unwrap();
            let sample = nodes[11].clone();
            nodes.truncate(11);
            nodes[10]["c"] = json!([11, 12, 13, 14, 15, 16, 17]);
            for (id, parent, x, y, tab) in [
                ("right", "inner", 8, 1, json!(0)),
                ("left", "inner", 1, 1, json!(0)),
                ("inner", "outer", 0, 0, json!(9)),
                ("first", "", 30, 30, json!(2)),
                ("outer", "", 0, 0, json!(if excluded { -7 } else { 1 })),
                ("bottom", "", 0, 2, json!("bad")),
                ("top", "", 1, 1, Value::Null),
            ] {
                let mut node = sample.clone();
                let kind = if matches!(id, "inner" | "outer") {
                    "visualGroup"
                } else {
                    "card"
                };
                node["i"] = json!(id);
                node["a"] = json!({"visual_type":kind,"visual_id":id,"projections":null});
                let mut position = json!({"x":x,"y":y});
                if !tab.is_null() {
                    position["tabOrder"] = tab;
                }
                node["r"] = if nested {
                    json!({"position":position})
                } else {
                    position
                };
                if !parent.is_empty() {
                    node["r"]["parentGroupName"] = json!(parent);
                }
                nodes.push(node);
            }
            let output = compiled(&request);
            let expected = if excluded {
                [-1, -1, -1, 1, -1, 7, 6]
            } else {
                [5, 4, 3, 1, 2, 7, 6]
            };
            for (i, order) in expected.into_iter().enumerate() {
                let visual = &output["presentation"]["pages"][0]["visuals"][i];
                assert_eq!(visual["accessibility"]["tab_index"], order);
                assert_eq!(visual["is_visible"], true);
                assert_eq!(output["body"]["visuals"][i]["tab_order"], order);
            }
        }
    }
}

#[test]
fn grouped_visuals_move_stack_and_hide_with_their_group() {
    for is_nested in [false, true] {
        for (hidden, visible) in [
            (Value::Null, vec!["chart", "outer", "inner", "low", "high"]),
            (json!(true), vec!["chart"]),
        ] {
            let mut request = template_request("card", Value::Null);
            let nodes = request["nodes"].as_array_mut().unwrap();
            let sample = nodes[11].clone();
            nodes.truncate(11);
            nodes[10]["c"] = json!([11, 12, 13, 14, 15]);
            for (id, native, parent, z, x) in [
                ("high", "card", "inner", 1000, 5),
                ("low", "card", "inner", 0, 7),
                ("inner", "visualGroup", "outer", 0, 10),
                ("chart", "card", "", 3000, 3),
                ("outer", "visualGroup", "", 7000, 100),
            ] {
                let mut node = sample.clone();
                node["i"] = json!(id);
                node["a"] = json!({"visual_type": native, "visual_id": id, "projections": null});
                node["r"] = if is_nested {
                    json!({"position": {"z": z, "tabOrder": 1, "x": x, "y": 2 * x}})
                } else {
                    json!({"z": z, "tabOrder": 1, "x": x, "y": 2 * x})
                };
                if !parent.is_empty() {
                    node["r"]["parentGroupName"] = json!(parent);
                }
                if id == "outer" {
                    node["r"]["isHidden"] = hidden.clone();
                }
                nodes.push(node);
            }
            let output = compiled(&request);
            let visuals = output["presentation"]["pages"][0]["visuals"]
                .as_array()
                .unwrap();
            let layers: Vec<u64> = visuals
                .iter()
                .map(|visual| visual["geometry"]["z_index"].as_u64().unwrap())
                .collect();
            assert_eq!(layers, [4, 3, 2, 0, 1], "{is_nested}");
            let places: Vec<(f64, f64)> = visuals
                .iter()
                .map(|visual| {
                    let place = &visual["geometry"];
                    (place["x"].as_f64().unwrap(), place["y"].as_f64().unwrap())
                })
                .collect();
            let on_the_page = if is_nested {
                [115.0, 117.0, 110.0, 3.0, 100.0]
            } else {
                [5.0, 7.0, 10.0, 3.0, 100.0]
            };
            assert_eq!(places, on_the_page.map(|x| (x, 2.0 * x)), "{is_nested}");
            let mut shown: Vec<(u64, &str)> = visuals
                .iter()
                .filter(|visual| visual["is_visible"] == true)
                .map(|visual| {
                    let id = visual["visual_id"].as_str().unwrap();
                    (
                        visual["geometry"]["z_index"].as_u64().unwrap(),
                        id.strip_prefix("p::").unwrap(),
                    )
                })
                .collect();
            shown.sort_unstable();
            let shown: Vec<&str> = shown.into_iter().map(|(_, id)| id).collect();
            assert_eq!(shown, visible, "{is_nested}");
        }
    }
}

#[test]
fn analytics_lines_are_drawn_or_told() {
    let total =
        json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Total"}});
    let literal = |value: &str| json!({"expr":{"Literal":{"Value":value}}});
    let computed = |function: u64| {
        json!({"properties":{
            "value":{"expr":{"Aggregation":{"Expression":{"SelectRef":{"ExpressionName":"Sales.Total"}},"Function":function}}},
            "displayName":literal("'It''s average'"),"dataLabelShow":literal("true"),"dataLabelText":literal("'ValueAndName'"),
            "lineColor":{"solid":{"color":literal("'#D95F02'")}},"style":literal("'dotted'")
        }})
    };
    let constant = json!({"properties":{"value":literal("50.5D")}});
    let read = |native: &str, bindings: &str, objects: Value| {
        let format = json!({"fields":{"Sales.Total":total},"objects":objects});
        let output = answer_with(native, bindings, "", &format!(r#","pbix_format":{format}"#));
        let visual = output["presentation"]["pages"][0]["visuals"][0].clone();
        (
            visual["properties"]["reference_lines"].clone(),
            output.to_string().contains("analytics lines is not shown"),
        )
    };
    let average = json!({"native":true,"scope":"table","axis":"value","compute":"average","measure":"measure:Total",
        "show_label":true,"label":"It's average <Value>","color":"#D95F02","style":"dotted"});
    let fixed = json!({"native":true,"scope":"table","axis":"value","compute":"constant","value":50.5,
        "show_label":false,"style":"dashed"});
    let one = "Category=Name Y=Total";
    let column = "clusteredColumnChart";
    let both = json!({"referenceLine":[computed(1)],"y1AxisReferenceLine":[constant.clone()]});
    assert_eq!(read(column, one, both), (json!([average, fixed]), false));
    let average = json!({"referenceLine":[computed(1)]});
    let split = "Category=Name Series=Day Y=Total";
    assert_eq!(read(column, split, average.clone()), (Value::Null, true));
    let hovered = |bindings: &str| read(column, bindings, average.clone());
    let own = hovered("Category=Name Y=Total Tooltips=Other");
    assert_eq!(
        (own.0[0]["measure"].as_str(), own.1),
        (Some("measure:Total"), false)
    );
    let other = hovered("Category=Name Y=Other Tooltips=Total");
    assert_eq!(other, (Value::Null, true));
    assert_eq!(
        read("tableEx", "Values=Total", average),
        (Value::Null, true)
    );
    for lost in [
        json!({"referenceLine":[computed(5)]}),
        json!({"trend":[{"properties":{"show":literal("true")}}]}),
        json!({"xAxisReferenceLine":[constant]}),
    ] {
        assert_eq!(
            read(column, one, lost.clone()),
            (Value::Null, true),
            "{lost}"
        );
    }
    let off = json!({"trend":[{"properties":{"show":literal("false")}}]});
    assert_eq!(read(column, one, off), (Value::Null, false));
}

#[test]
fn chart_gradients_keep_native_fields_and_only_project_missing_inputs() {
    let read = |native: &str, bindings: &str, input: Value, fixed: bool| {
        let mut gradient = json!({"min":{"color":{"Literal":{"Value":"'minColor'"}}},
            "mid":{"color":{"Literal":{"Value":"'#abcdef'"}}},"max":{"color":{"Literal":{"Value":"'#094780'"}}},
            "nullColoringStrategy":{"strategy":{"Literal":{"Value":"'asZero'"}}}});
        if fixed {
            gradient["min"]["value"] = json!({"Literal":{"Value":"30D"}});
        }
        let rule = json!({"Input":input,"FillRule":{"linearGradient3":gradient}});
        let format = json!({"objects":{"dataPoint":[{"selector":{"data":[{"dataViewWildcard":{"matchingOption":1}}]},
            "properties":{"fill":{"solid":{"color":{"expr":{"FillRule":rule}}}}}}]}});
        answer_with(
            native,
            bindings,
            "1 desc",
            &format!(
                r##","pbix_theme":{{"colors":{{"minimum":"#a0d1ff"}}}},"pbix_format":{format}"##
            ),
        )
    };
    let measure = |name: &str| json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":name}});
    let column = json!({"Aggregation":{"Function":0,"Expression":{"Column":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Day"}}}});
    for (native, bindings, input, reference, added) in [
        (
            "barChart",
            "Category=Name Y=Total",
            measure("Total"),
            "measure:Total",
            false,
        ),
        (
            "columnChart",
            "Category=Name Y=sum:Day",
            column.clone(),
            "field:Day",
            false,
        ),
        (
            "treemap",
            "Group=Name Values=Total",
            measure("Total"),
            "measure:Total",
            false,
        ),
        (
            "scatterChart",
            "X=Total Y=Other Size=sum:Day",
            column.clone(),
            "field:Day",
            false,
        ),
        (
            "barChart",
            "Category=Name Y=Total Tooltips=Other",
            measure("Other"),
            "measure:Other",
            false,
        ),
        (
            "lineChart",
            "Category=Name Y=Total",
            measure("Other"),
            "measure:Other",
            true,
        ),
    ] {
        let output = read(native, bindings, input, false);
        let visual = &output["body"]["visuals"][0];
        let presentation = &output["presentation"]["pages"][0]["visuals"][0];
        let original = answer(native, bindings, "1 desc");
        let base = &original["body"]["visuals"][0];
        let mut expected = json!({"input":reference,"min_color":"#A0D1FF","mid_color":"#abcdef","max_color":"#094780","null_as_zero":true});
        if added {
            expected["supplemental"] = json!(true);
        }
        assert_eq!(
            presentation["properties"]["color_scale"], expected,
            "{native}"
        );
        assert_eq!(
            presentation["properties"]["native_formatting"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            presentation["bindings"],
            original["presentation"]["pages"][0]["visuals"][0]["bindings"]
        );
        let mut query = visual["query"].clone();
        if added {
            let extra = query["select"].as_array_mut().unwrap().pop().unwrap();
            assert_eq!(extra["expression"]["name"], "Other");
            assert_eq!(visual["data_roles"]["color"], "measure:__format_color");
        }
        assert_eq!(query, base["query"]);
    }
    for (bindings, input, fixed) in [
        ("Category=Name Y=Total", measure("Total"), true),
        ("Category=Name Y=Total Series=Kind", measure("Total"), false),
        ("Category=Name Y=Total", measure("Mixed"), false),
        ("Category=Name Y=avg:Day", column, false),
    ] {
        let output = read("barChart", bindings, input, fixed);
        let properties = &output["presentation"]["pages"][0]["visuals"][0]["properties"];
        assert!(properties["color_scale"].is_null());
        assert_eq!(properties["native_formatting"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn formatting_rules_name_fields_instead_of_query_columns() {
    let total =
        json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Total"}});
    let color = |value: Value| json!({"solid":{"color":{"expr":value}}});
    let average = |field: Value| json!({"value":{"expr":{"Aggregation":{"Expression":{"SelectRef":field},"Function":1}}}});
    let format = |metadata: &str| {
        json!({
            "fields": {"Sales.Total": total},
            "objects": {
                "values": [
                    {"properties":{"backColor":color(total.clone()),"fontColor":color(json!({"ThemeDataColor":{"ColorId":1,"Percent":0}}))},
                     "selector":{"metadata":metadata}},
                ],
                "referenceLine": [
                    {"properties":average(json!({"ExpressionName":"Sales.Total"})),"selector":{"metadata":"Sales.Total","id":"1"}},
                    {"properties":{"show":{"expr":{"Literal":{"Value":"false"}}}}}
                ]
            }
        })
        .to_string()
    };
    let read = |metadata: &str| {
        let extra = format!(r#","pbix_format":{}"#, format(metadata));
        answer_with("tableEx", "Values=Total", "", &extra)
    };
    let kept = |output: &Value| {
        output["presentation"]["pages"][0]["visuals"][0]["properties"]["native_formatting"].clone()
    };
    let told = |output: &Value| output.to_string().contains("analytics lines is not kept");
    let line = json!({"card":"referenceLine","properties":average(json!({"Field":total})),
        "selector":{"field":total,"id":"1"}});
    let output = read("Sales.Total");
    assert_eq!(
        kept(&output),
        json!([line, {"card":"values","properties":{"backColor":color(total.clone())},"selector":{"field":total}}]),
        "{output}"
    );
    assert!(!told(&output));
    let output = read("Sales.Gone");
    assert_eq!(kept(&output), json!([line]));
    assert!(told(&output));
}

#[test]
fn a_report_decides_which_totals_are_shown() {
    let matrix = "Rows=Kind Rows=Name Columns=Day Values=Total";
    for (native, bindings, style, totals) in [
        (
            "tableEx",
            "Values=Kind Values=Total",
            json!({}),
            json!({"rows": [0], "columns": []}),
        ),
        (
            "tableEx",
            "Values=Kind Values=Total",
            json!({"total.totals": "false"}),
            json!({"rows": [], "columns": []}),
        ),
        (
            "tableEx",
            "Values=Kind",
            json!({}),
            json!({"rows": [], "columns": []}),
        ),
        (
            "pivotTable",
            matrix,
            json!({}),
            json!({"rows": [0, 1], "columns": [0], "row_position": "top"}),
        ),
        (
            "pivotTable",
            matrix,
            json!({"subTotals.rowSubtotals": "false"}),
            json!({"rows": [], "columns": [0]}),
        ),
        (
            "clusteredBarChart",
            "Category=Kind Y=Total",
            json!({}),
            Value::Null,
        ),
    ] {
        let output = answer_with(native, bindings, "", &format!(r#","pbix_style":{style}"#));
        assert_eq!(output["body"]["visuals"][0]["totals"], totals, "{native}");
    }
}

#[test]
fn a_text_box_with_calculated_values_says_what_to_do() {
    let advice = "shows “…” instead; add cards to the page";
    for (style, noted) in [
        (r#","pbix_style":{"calculated_text":true}"#, true),
        ("", false),
    ] {
        let output = answer_with("textbox", "Values=Kind", "", style).to_string();
        assert_eq!(output.contains(advice), noted);
    }
}

#[test]
fn textbox_binds_multiple_measures_atomically_in_run_order() {
    let style = r#", "pbix_style":{"calculated_text":true,"inline_measures":[{"entity":"Sales","property":"Other","format_string":"0.0%"},{"entity":"Sales","property":"Total","format_string":"$0"}],"paragraphs":[{"runs":[{"text":"…","measure_ref":"measure:Other"}]},{"runs":[{"text":"Sales "},{"text":"…","measure_ref":"measure:Total"}]}]}"#;
    for (input, resolved) in [
        (style.to_owned(), true),
        (style.replace("Other", "Total"), false),
        (style.replace("Total", "Mixed"), false),
        (style.replace("measure:Total", "measure:Other"), false),
        (
            style.replace(
                "\"inline_measures\"",
                "\"inline_measure\":null,\"inline_measures\"",
            ),
            false,
        ),
        (
            style.replace(",\"measure_ref\":\"measure:Other\"", ""),
            false,
        ),
    ] {
        let request = REQUEST
            .replace("NATIVE", "textbox")
            .replace("BINDINGS", "")
            .replace("ORDER", &input);
        let output: Value =
            serde_json::from_slice(&dataviz_powerbi_compiler::run(request.as_bytes())).unwrap();
        let visual = &output["body"]["visuals"][0];
        assert_eq!(visual["query"].is_object(), resolved, "{input}");
        assert_eq!(output.to_string().contains("shows “…” instead"), !resolved);
        if resolved {
            assert_eq!(
                visual["data_roles"],
                json!({"value":"measure:Other","value_2":"measure:Total"})
            );
            assert_eq!(
                visual["role_formats"],
                json!({"measure:Other":"0.0%","measure:Total":"$0"})
            );
            assert!(visual.get("format_string").is_none());
            assert_eq!(role_expressions(visual)["value"], "Other");
            assert_eq!(role_expressions(visual)["value_2"], "Total");
        } else {
            assert_eq!(visual["data_roles"], json!({}));
        }
    }
}

#[test]
fn textbox_queries_only_one_verified_inline_measure() {
    let style = r#","pbix_style":{"calculated_text":true,"inline_measure":{"entity":"Sales","property":"Total","format_string":"0.00%"},"paragraphs":[{"runs":[{"text":"Sales "},{"text":"…","measure_ref":"measure:Total"}]}]}"#;
    let source = REQUEST
        .replace("NATIVE", "textbox")
        .replace("BINDINGS", "")
        .replace("ORDER", style);
    let selected = source
        .replace(
            r#"["agg","sum","",[1]]"#,
            r#"["modify","selected_value","",[1,4]]"#,
        )
        .replace(
            r#"["measure_ref","Raw","",[]]"#,
            r#"["measure_ref","Raw","",[]],["literal","","",[]]"#,
        );
    let result: Value =
        serde_json::from_slice(&dataviz_powerbi_compiler::run(selected.as_bytes())).unwrap();
    assert_eq!(
        result["body"]["visuals"][0]["query"]["from_datasource"],
        "Sales"
    );
    for (request, resolved) in [
        (source.clone(), true),
        (source.replace("measure:Total", "measure:Other"), false),
        (
            source.replace("Sales\",\"property", "Region\",\"property"),
            false,
        ),
        (source.replace("Total", "Mixed"), false),
        (source.replace("Other", "Total"), false),
        (
            source.replace("Sales \"", "…\",\"measure_ref\":\"measure:Total\""),
            false,
        ),
        (
            source.replace(
                "\"pbix_bindings\":[]",
                "\"pbix_query_shape_unsupported\":true",
            ),
            false,
        ),
    ] {
        let output: Value =
            serde_json::from_slice(&dataviz_powerbi_compiler::run(request.as_bytes())).unwrap();
        let visual = &output["body"]["visuals"][0];
        assert_eq!(visual["kind"], "text_box");
        assert_eq!(visual["query"].is_object(), resolved);
        assert_eq!(output.to_string().contains("shows “…” instead"), !resolved);
        if resolved {
            assert_eq!(visual["data_roles"], json!({"value":"measure:Total"}));
            assert_eq!(visual["format_string"], "0.00%");
            assert_eq!(role_expressions(visual)["value"], "Total");
            assert_eq!(
                visual["query"]["select"][0]["expression"]["kind"],
                "measure_ref"
            );
        }
    }
}

fn ranked_text(change: impl Fn(String) -> String) -> Value {
    let style = r#","pbix_style":{"calculated_text":true,"omitted_text":true,"inline_values":[{"entity":"Region","key":"Rank","column":"Name","measure_entity":"Sales","measure":"Other","direction":"desc"},{"entity":"Sales","property":"Total","format_string":"$0"},{"entity":"Region","key":"Rank","measure_entity":"Sales","measure":"Other","direction":"desc","format_string":"0.0%"},{"entity":"Region","key":"Kind","measure_entity":"Sales","measure":"Total","direction":"asc"}],"paragraphs":[{"runs":[{"text":"…","value_ref":"field:__inline_1"},{"text":" of "},{"text":"…","measure_ref":"measure:Total"}]},{"runs":[{"text":"…","value_ref":"field:__inline_3"},{"text":"…","value_ref":"field:__inline_4"}]}]}"#;
    let request = REQUEST
        .replace("NATIVE", "textbox")
        .replace("BINDINGS", "")
        .replace("ORDER", style)
        .replace(
            r#""parameters":[]"#,
            r#""unique_keys":{"Region":["Rank"]},"parameters":[]"#,
        );
    let request = change(request);
    serde_json::from_slice(&dataviz_powerbi_compiler::run(request.as_bytes())).unwrap()
}

#[test]
fn a_text_box_queries_the_first_group_next_to_plain_measures() {
    let output = ranked_text(|request| request);
    let visual = &output["body"]["visuals"][0];
    assert_eq!(
        visual["data_roles"],
        json!({"value":"field:__inline_1","value_2":"measure:Total","value_3":"field:__inline_3","value_4":"field:__inline_4"})
    );
    assert_eq!(
        visual["role_formats"],
        json!({"measure:Total":"$0","field:__inline_3":"0.0%","field:__inline_4":"0"})
    );
    let query = &visual["query"];
    assert_eq!(query["from_datasource"], "Sales");
    assert_eq!(query["group_by"], json!([]));
    let select: Vec<_> = query["select"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["alias"].as_str().unwrap(), named(&item["expression"])))
        .collect();
    let kept = |key: &str, measure: &str, order: &str| {
        format!(
            "among_values({key},top_values(filter_values(table_values({key}),({measure},)),,{order}))"
        )
    };
    let best = kept("Rank", "Other", "descending(Other)");
    let least = kept("Kind", "Total", "Total");
    assert_eq!(
        select,
        [
            ("Total", "Total".to_owned()),
            (
                "__inline_1",
                format!("add_filter(min_values(row_value(Name),table_values(Name)),{best})")
            ),
            ("__inline_3", format!("add_filter(Other,{best})")),
            ("__inline_4", format!("add_filter(Total,{least})")),
        ]
    );
    let shown = &output["presentation"]["pages"][0]["visuals"][0];
    assert_eq!(
        shown["properties"]["inline_values"],
        json!([
            {"value_ref":"field:__inline_1","entity":"Region","key":"Rank","column":"Name","measure":"Other","direction":"desc"},
            {"value_ref":"field:__inline_3","entity":"Region","key":"Rank","measure":"Other","direction":"desc","format_string":"0.0%"},
            {"value_ref":"field:__inline_4","entity":"Region","key":"Kind","measure":"Total","direction":"asc","format_string":"0"},
        ])
    );
    assert_eq!(shown["bindings"].as_array().unwrap().len(), 1);
    assert_eq!(shown["bindings"][0]["binding_id"], "p::v::value_2_0");
    let text = output.to_string();
    assert!(text.contains("part of its narrative was not imported"));
    assert!(!text.contains("shows “…” instead"));
}

#[test]
fn ranked_text_is_left_out_unless_the_model_proves_it() {
    let replaced = |from: &'static str, to: &'static str| {
        ranked_text(move |request| request.replace(from, to))
    };
    for (from, to) in [
        (
            r#""unique_keys":{"Region":["Rank"]}"#,
            r#""unique_keys":{"Region":["Name"]}"#,
        ),
        (r#""unique_keys":{"Region":["Rank"]},"#, ""),
        (
            r#"{"name":"Rank","expr":null}"#,
            r#"{"name":"Rank","expr":1}"#,
        ),
        (
            r#"{"name":"Name","expr":null}"#,
            r#"{"name":"Name","expr":1}"#,
        ),
        (r#""measure":"Other""#, r#""measure":"Mixed""#),
        (r#""measure":"Other""#, r#""measure":"Absent""#),
        (
            r#""measure_entity":"Sales""#,
            r#""measure_entity":"Region""#,
        ),
        (r#""key":"Kind""#, r#""key":"Absent""#),
        (r#""key":"Kind""#, r#""key":" ""#),
        (r#""direction":"asc""#, r#""direction":"up""#),
        (
            r#""column":"Name""#,
            r#""column":"Name","format_string":"0""#,
        ),
        ("field:__inline_3", "field:__inline_2"),
        (r#","value_ref":"field:__inline_4""#, ""),
        (
            r#""value_ref":"field:__inline_4""#,
            r#""value_ref":"field:__inline_4","measure_ref":"measure:Total""#,
        ),
        (
            r#""pbix_style":{"#,
            r#""pbix_style":{"inline_measures":[],"#,
        ),
        (
            r#""pbix_bindings":[]"#,
            r#""pbix_query_shape_unsupported":true"#,
        ),
    ] {
        let output = replaced(from, to);
        let visual = &output["body"]["visuals"][0];
        assert_eq!(visual["query"], Value::Null, "{from} {to}");
        assert!(
            output.to_string().contains("shows “…” instead"),
            "{from} {to}"
        );
    }
}

fn saved(visual: &str, slicer: bool, property: &str, condition: &Value) -> Value {
    let field =
        json!({"Column":{"Expression":{"SourceRef":{"Entity":"Region"}},"Property":property}});
    let filter =
        json!({"From":[{"Name":"f","Entity":"Region","Type":0}],"Where":[{"Condition":condition}]});
    json!({"visual":visual,"slicer":slicer,"field":field,"filter":filter})
}

fn listed(property: &str, literals: &[&str]) -> Value {
    let rows: Vec<Value> = literals
        .iter()
        .map(|literal| json!([{"Literal":{"Value":literal}}]))
        .collect();
    json!({"In":{"Expressions":[{"Column":{"Expression":{"SourceRef":{"Source":"f"}},"Property":property}}],"Values":rows}})
}

fn compared(property: &str, kind: u8, literal: &str) -> Value {
    json!({"Comparison":{"ComparisonKind":kind,"Left":{"Column":{"Expression":{"SourceRef":{"Source":"f"}},"Property":property}},"Right":{"Literal":{"Value":literal}}}})
}

fn saved_bookmark(filters: &[Value], extra: &Value, is_secured: bool) -> Value {
    let request = REQUEST
        .replace("NATIVE", "clusteredColumnChart")
        .replace(
            "BINDINGS",
            r#"{"kind":"Column","entity":"Region","property":"Name","role":"Category"},{"kind":"Measure","entity":"Sales","property":"Total","role":"Y"}"#,
        )
        .replace("ORDER", "")
        .replace(
            r#"{"name":"Kind","expr":null}"#,
            r#"{"name":"Kind","expr":null},{"name":"Full.Name","expr":null}"#,
        );
    let mut request: Value = serde_json::from_str(&request).unwrap();
    let mut action =
        json!({"kind":"bookmark","label":"Go","resets_data":true,"saved_filters":filters});
    for (key, value) in extra.as_object().unwrap() {
        action[key] = value.clone();
    }
    let slicer = json!([{"kind":"Column","entity":"Region","property":"Name","role":"Values"}]);
    let nodes = request["nodes"].as_array_mut().unwrap();
    for (name, native, raw) in [
        ("s", "slicer", json!({"pbix_bindings":slicer})),
        ("b", "actionButton", json!({"pbix_action":action})),
        (
            "h",
            "card",
            json!({"pbix_hidden":true,"pbix_bindings":[{"kind":"Measure","entity":"Sales","property":"Total","role":"Values"}]}),
        ),
    ] {
        let index = nodes.len();
        nodes.push(json!({"k":"visual","t":"visual","n":name,"i":"s","a":{"visual_type":native,"visual_id":name,"projections":null},"r":raw,"c":[]}));
        nodes[10]["c"].as_array_mut().unwrap().push(json!(index));
    }
    if is_secured {
        nodes.push(
            json!({"k":"opaque","t":"security_role","n":"Team","i":"s","a":{},"r":null,"c":[]}),
        );
    }
    serde_json::from_slice(&dataviz_powerbi_compiler::run(
        request.to_string().as_bytes(),
    ))
    .unwrap()
}

#[test]
fn bookmark_applies_its_saved_values_to_their_real_scope() {
    let output = saved_bookmark(
        &[
            saved("s", true, "Name", &listed("Name", &["'West'", "null"])),
            saved("v", false, "Rank", &compared("Rank", 1, "3L")),
            saved("v", false, "Kind", &compared("Kind", 0, "'Online'")),
        ],
        &json!({"reset_visuals":["s","v"]}),
        false,
    );
    let found = &output["interaction"]["pages"][0]["navigations"];
    assert_eq!(
        found[0]["parameters"],
        json!({"label":"Go","resets_data":true,"reset_visuals":["p::s","p::v"],"active_filters":[
            {"filter_id":"bookmark:p::v:0","name":"Rank","target_field":"Region.Rank","operator":"greater_than","values":[3],
             "scope":"visual","target_visual_ids":["p::v"],"is_interactive_slicer":false},
            {"filter_id":"bookmark:p::v:1","name":"Kind","target_field":"Region.Kind","operator":"in","values":["Online"],
             "scope":"visual","target_visual_ids":["p::v"],"is_interactive_slicer":false},
            {"filter_id":"p::s","name":"Name","target_field":"Region.Name","operator":"in","values":["West",null],
             "scope":"page","target_visual_ids":["p::v","p::b","p::h"],"is_interactive_slicer":true}
        ]}),
        "{output}"
    );
    assert!(
        !output["notes"]
            .to_string()
            .contains("could not be converted")
    );
}

#[test]
fn bookmark_is_dropped_whole_when_one_saved_value_cannot_apply() {
    let good = saved("s", true, "Name", &listed("Name", &["'Secret'"]));
    let list = |property: &str| listed(property, &["'Secret'"]);
    for bad in [
        saved("s", true, "Kind", &list("Kind")),
        saved("v", true, "Name", &list("Name")),
        saved("s", false, "Name", &list("Name")),
        saved("h", false, "Name", &list("Name")),
        saved("gone", false, "Name", &list("Name")),
        saved("v", false, "Absent", &list("Absent")),
        saved("v", false, "Full.Name", &list("Full.Name")),
        saved(
            "v",
            false,
            "Name",
            &json!({"Not":{"Expression":list("Name")}}),
        ),
        saved(
            "v",
            false,
            "Name",
            &json!({"Contains":{"Left":list("Name")["In"]["Expressions"][0],"Right":{"Literal":{"Value":"'Secret'"}}}}),
        ),
        saved("v", false, "Name", &listed("Name", &[])),
    ] {
        let output = saved_bookmark(&[good.clone(), bad.clone()], &json!({}), false);
        let page = &output["interaction"]["pages"][0];
        assert_eq!(page["navigations"], json!([]), "{bad}");
        assert!(output["notes"].as_array().unwrap().contains(&json!(
            "p::b: its action could not be converted (bookmark changes data state)"
        )));
        assert!(!output.to_string().contains("Secret"));
    }
    let lost = saved_bookmark(&[good], &json!({"target_page":"lost"}), false);
    assert_eq!(lost["interaction"]["pages"][0]["navigations"], json!([]));
}

#[test]
fn bookmark_of_a_secured_report_never_carries_its_values() {
    let output = saved_bookmark(
        &[saved("s", true, "Name", &listed("Name", &["'Secret'"]))],
        &json!({"visibility":{"shown":["h"],"hidden":["v"]}}),
        true,
    );
    assert_eq!(output["interaction"]["pages"][0]["navigations"], json!([]));
    assert!(output["notes"].as_array().unwrap().contains(&json!(
        "p::b: its action could not be converted (the report limits which rows each person can see)"
    )));
    assert!(!output.to_string().contains("Secret"));
    let kept = saved_bookmark(&[], &json!({}), true);
    let found = &kept["interaction"]["pages"][0]["navigations"][0]["parameters"];
    assert_eq!(*found, json!({"label":"Go","resets_data":true}));
}

fn saved_sort(visual: &str, keys: Value, is_secured: bool) -> Value {
    saved_bookmark(
        &[],
        &json!({"saved_sorts": [{"visual": visual, "keys": keys}]}),
        is_secured,
    )
}

fn selected(output: &Value, visual: &str, field: &str) -> Value {
    let found = output["body"]["visuals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|found| found["name"] == visual)
        .unwrap();
    found["query"]["select"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| named(&item["expression"]) == field)
        .unwrap()["expression"]
        .clone()
}

#[test]
fn bookmark_applies_the_sort_it_saved_to_the_visual_that_saved_it() {
    for (index, field) in [(0, "Name"), (1, "Total")] {
        let output = saved_sort("v", json!([{"index": index, "direction": "desc"}]), false);
        let found = &output["interaction"]["pages"][0]["navigations"][0]["parameters"];
        assert_eq!(
            found["active_sorts"],
            json!([{"visual_id": "p::v", "sort_by": [
                {"expression": selected(&output, "p::v", field), "direction": "desc"}
            ]}])
        );
        assert_eq!(found["resets_data"], true);
        assert!(
            !output["notes"]
                .to_string()
                .contains("could not be converted")
        );
    }
    let output = saved_sort(
        "v",
        json!([{"index": 0, "direction": "desc"}, {"index": 1, "direction": "asc"}]),
        false,
    );
    let found = &output["interaction"]["pages"][0]["navigations"][0]["parameters"]["active_sorts"]
        [0]["sort_by"];
    assert_eq!(found.as_array().unwrap().len(), 2);
    assert_eq!(
        (
            named(&found[0]["expression"]),
            found[0]["direction"].as_str(),
            named(&found[1]["expression"])
        ),
        ("Name".to_owned(), Some("desc"), "Total".to_owned())
    );
}

#[test]
fn bookmark_is_dropped_whole_when_its_sort_cannot_be_bound() {
    let note = "p::b: its action could not be converted (bookmark sorts by a field that the visual does not show)";
    for (visual, keys) in [
        ("v", json!([{"index": 7, "direction": "desc"}])),
        ("v", json!([{"measure": "Total", "direction": "desc"}])),
        ("v", json!([{"index": 0, "direction": "sideways"}])),
        (
            "v",
            json!([{"index": 0, "direction": "desc"}, {"index": 0, "direction": "asc"}]),
        ),
        ("v", json!([])),
        ("gone", json!([{"index": 0, "direction": "desc"}])),
        ("h", json!([{"index": 0, "direction": "desc"}])),
        ("b", json!([{"index": 0, "direction": "desc"}])),
    ] {
        let output = saved_sort(visual, keys, false);
        assert_eq!(output["interaction"]["pages"][0]["navigations"], json!([]));
        assert!(output["notes"].as_array().unwrap().contains(&json!(note)));
    }
}

#[test]
fn a_pbir_bookmark_sort_follows_the_saved_projections() {
    let column = |property: &str| json!({"Column": {"Expression": {"SourceRef": {"Entity": "Region"}}, "Property": property}});
    let mut request: Value =
        serde_json::from_str(&REQUEST.replace("BINDINGS", "").replace("ORDER", "")).unwrap();
    request["nodes"][11]["a"]["visual_type"] = json!("clusteredColumnChart");
    request["nodes"][11]["a"]["projections"] = Value::Null;
    request["nodes"][11]["r"] = json!({"x": 0, "visual": {"visualType": "clusteredColumnChart", "query": {
        "queryState": {
            "Category": {"projections": [{"field": column("Name"), "queryRef": "Region.Name"},
                {"field": column("Kind"), "queryRef": "Region.Kind", "active": false}]},
            "Y": {"projections": [{"field": {"Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"}}, "queryRef": "Sales.Total"}]}
        },
        "sortDefinition": {"sort": [{"field": column("Name"), "direction": "Ascending"}]}
    }}});
    let action = json!({"kind": "bookmark", "resets_data": true, "saved_sorts": [
        {"visual": "v", "keys": [{"index": 2, "direction": "desc"}]}
    ]});
    let nodes = request["nodes"].as_array_mut().unwrap();
    let index = nodes.len();
    nodes.push(json!({"k": "visual", "t": "visual", "n": "b", "i": "s", "a": {"visual_type": "actionButton", "visual_id": "b", "projections": null}, "r": {"pbix_action": action}, "c": []}));
    nodes[10]["c"].as_array_mut().unwrap().push(json!(index));
    let output = compiled(&request);
    let found = &output["interaction"]["pages"][0]["navigations"][0]["parameters"];
    assert_eq!(
        found["active_sorts"],
        json!([{"visual_id": "p::v", "sort_by": [
            {"expression": selected(&output, "p::v", "Total"), "direction": "desc"}
        ]}])
    );
}

#[test]
fn bookmark_of_a_secured_report_keeps_its_sort() {
    let output = saved_sort("v", json!([{"index": 0, "direction": "desc"}]), true);
    let found = &output["interaction"]["pages"][0]["navigations"][0]["parameters"];
    assert_eq!(found["resets_data"], true);
    assert_eq!(
        found["active_sorts"][0]["sort_by"][0]["direction"],
        json!("desc")
    );
}

fn existing_rows(bindings: &str, links: Value, clause: Value) -> Value {
    let fields: Vec<Value> = bindings
        .split(' ')
        .map(|pair| {
            let (role, name) = pair.split_once('=').unwrap();
            let (aggregation, name) = name
                .split_once(':')
                .map_or((None, name), |(operation, name)| (Some(operation), name));
            let (kind, entity) = if name == "Total" {
                ("Measure", "Sales")
            } else {
                ("Column", "Region")
            };
            json!({"kind":kind,"entity":entity,"property":name,"aggregation":aggregation,"role":role})
        })
        .collect();
    let mut request = template_request("lineChart", json!(null));
    request["model"]["row_links"] = links;
    request["nodes"][11]["r"] = json!({"pbix_bindings":fields});
    request["nodes"][11]["c"] = json!([12]);
    request["nodes"].as_array_mut().unwrap().push(json!({
        "k":"filter","t":"filter","n":"f","i":"f","a":{},"c":[],
        "r":{"name":"f","type":"Passthrough","filter":{"Version":2,
            "From":[{"Name":"r","Entity":"Region","Type":0},{"Name":"s","Entity":"Sales","Type":0}],
            "Where":[clause]}}
    }));
    compiled(&request)["body"]["visuals"][0]["query"].clone()
}

#[test]
fn a_filter_on_existing_rows_needs_a_visual_grouped_by_the_joined_key() {
    let source = |name: &str| json!({"SourceRef":{"Source":name}});
    let clause = json!({"Condition":{"Exists":{"Expression":source("s")}},"Target":[source("r")]});
    let links = json!([["Sales", "Day", "Region", "Kind"]]);
    let query = existing_rows("Category=Kind Y=Total", links.clone(), clause.clone());
    let filters: Vec<(&str, String, &Value)> = query["filters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["op"].as_str().unwrap(),
                named(&item["expression"]),
                &item["values"],
            )
        })
        .collect();
    assert_eq!(
        filters,
        [
            ("is_not_null", "Kind".to_owned(), &json!([])),
            ("gt", "count(Day)".to_owned(), &json!([0])),
        ]
    );
    let mut negated = clause.clone();
    negated["Condition"] = json!({"Not":{"Expression":clause["Condition"]}});
    let mut untargeted = clause.clone();
    untargeted["Target"] = json!([source("r"), source("s")]);
    for (bindings, links, clause) in [
        ("Category=Name Y=Total", links.clone(), clause.clone()),
        (
            "Category=Kind Series=Name Y=Total",
            links.clone(),
            clause.clone(),
        ),
        ("Y=count:Kind", links.clone(), clause.clone()),
        ("Y=Total", links.clone(), clause.clone()),
        ("Category=Kind Y=Total", json!([]), clause),
        ("Category=Kind Y=Total", links.clone(), negated),
        ("Category=Kind Y=Total", links, untargeted),
    ] {
        assert!(
            existing_rows(bindings, links.clone(), clause.clone()).is_null(),
            "{bindings} {links} {clause}"
        );
    }
}

fn grouped_bookmarks(items: &[(&str, &str, Value)]) -> Value {
    let mut request = template_request("card", Value::Null);
    let nodes = request["nodes"].as_array_mut().unwrap();
    nodes.truncate(11);
    let mut kids = Vec::with_capacity(items.len());
    for (id, kind, raw) in items {
        let index = nodes.len();
        nodes.push(json!({
            "k": "visual",
            "t": "visual",
            "n": id,
            "i": id,
            "a": {"visual_type": kind, "visual_id": id, "projections": null},
            "r": raw,
            "c": [],
        }));
        kids.push(json!(index));
    }
    nodes[10]["c"] = Value::Array(kids);
    compiled(&request)
}

#[test]
fn bookmark_keeps_group_toggles_when_an_untouched_member_stays_hidden() {
    let total = json!([{"kind":"Measure","entity":"Sales","property":"Total","aggregation":null,"role":"Values"}]);
    let bookmark = |shown: &[&str], hidden: &[&str]| {
        json!({
            "x": 0,
            "y": 0,
            "pbix_action": {
                "kind": "bookmark",
                "target_page": null,
                "fields": [],
                "reason": null,
                "visibility": {"shown": shown, "hidden": hidden},
            }
        })
    };
    let ambiguous = |id: &str| {
        json!(format!(
            "p::{id}: its action could not be converted (bookmark result depends on earlier bookmarks)"
        ))
    };
    let action_of = |output: &Value, id: &str| {
        let expected = format!("p::{id}::action");
        output["interaction"]["pages"][0]["navigations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["action_id"] == expected.as_str())
            .cloned()
    };
    let shown_by_action = |output: &Value, id: &str| {
        let expected = format!("p::{id}");
        output["presentation"]["pages"][0]["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["visual_id"] == expected.as_str())
            .unwrap()["properties"]["shown_by_action"]
            == true
    };
    let drawn_visual = |output: &Value, id: &str| {
        let expected = format!("p::{id}");
        output["body"]["visuals"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == expected.as_str() && item["query"].is_object())
    };

    let mut nested = vec![
        (
            "panel",
            "visualGroup",
            json!({"x": 0, "y": 0, "isHidden": true}),
        ),
        (
            "summary",
            "card",
            json!({"x": 0, "y": 0, "parentGroupName": "panel", "pbix_bindings": total.clone()}),
        ),
        (
            "sub",
            "visualGroup",
            json!({"x": 0, "y": 0, "parentGroupName": "panel", "isHidden": true}),
        ),
        (
            "archived",
            "card",
            json!({"x": 0, "y": 0, "parentGroupName": "sub", "pbix_bindings": total.clone()}),
        ),
        ("open_panel", "actionButton", bookmark(&["panel"], &[])),
        ("close_panel", "actionButton", bookmark(&[], &["panel"])),
        (
            "hide_archived",
            "actionButton",
            bookmark(&[], &["archived"]),
        ),
    ];
    let output = grouped_bookmarks(&nested);
    assert_eq!(
        action_of(&output, "open_panel").unwrap()["parameters"],
        json!({"show": ["p::summary"], "hide": []})
    );
    assert_eq!(
        action_of(&output, "close_panel").unwrap()["parameters"],
        json!({"show": [], "hide": ["p::summary"]})
    );
    assert_eq!(
        action_of(&output, "hide_archived").unwrap()["parameters"],
        json!({})
    );
    assert!(shown_by_action(&output, "summary"));
    assert!(drawn_visual(&output, "summary"));
    assert!(!shown_by_action(&output, "archived"));
    assert!(!drawn_visual(&output, "archived"));
    assert!(
        !output["notes"]
            .as_array()
            .unwrap()
            .contains(&ambiguous("open_panel"))
    );

    nested.push(("show_sub", "actionButton", bookmark(&["sub"], &[])));
    let varied_sub = grouped_bookmarks(&nested);
    assert!(action_of(&varied_sub, "open_panel").is_none());
    assert!(
        varied_sub["notes"]
            .as_array()
            .unwrap()
            .contains(&ambiguous("open_panel"))
    );

    let hidden_outer = grouped_bookmarks(&[
        (
            "outer",
            "visualGroup",
            json!({"x": 0, "y": 0, "pbix_hidden": true}),
        ),
        (
            "inner",
            "visualGroup",
            json!({"x": 0, "y": 0, "parentGroupName": "outer"}),
        ),
        (
            "leaf",
            "card",
            json!({"x": 0, "y": 0, "parentGroupName": "inner", "pbix_bindings": total.clone()}),
        ),
        (
            "kpi",
            "card",
            json!({"x": 0, "y": 0, "pbix_hidden": true, "pbix_bindings": total.clone()}),
        ),
        ("hide_inner", "actionButton", bookmark(&[], &["inner"])),
        ("show_leaf", "actionButton", bookmark(&["leaf", "kpi"], &[])),
    ]);
    assert_eq!(
        action_of(&hidden_outer, "show_leaf").unwrap()["parameters"],
        json!({"show": ["p::kpi"], "hide": []})
    );
    assert!(shown_by_action(&hidden_outer, "kpi"));
    assert!(!shown_by_action(&hidden_outer, "leaf"));
    assert!(
        !hidden_outer["notes"]
            .as_array()
            .unwrap()
            .contains(&ambiguous("show_leaf"))
    );

    let mut hidden_leaf = vec![
        ("outer", "visualGroup", json!({"x": 0, "y": 0})),
        (
            "inner",
            "visualGroup",
            json!({"x": 0, "y": 0, "parentGroupName": "outer"}),
        ),
        (
            "retired",
            "card",
            json!({"x": 0, "y": 0, "parentGroupName": "inner", "isHidden": true, "pbix_bindings": total.clone()}),
        ),
        (
            "kpi",
            "card",
            json!({"x": 0, "y": 0, "isHidden": true, "pbix_bindings": total.clone()}),
        ),
        ("hide_outer", "actionButton", bookmark(&[], &["outer"])),
        (
            "show_inner",
            "actionButton",
            bookmark(&["inner", "kpi"], &[]),
        ),
    ];
    let kept = grouped_bookmarks(&hidden_leaf);
    assert_eq!(
        action_of(&kept, "show_inner").unwrap()["parameters"],
        json!({"show": ["p::kpi"], "hide": []})
    );
    assert!(
        !kept["notes"]
            .as_array()
            .unwrap()
            .contains(&ambiguous("show_inner"))
    );

    hidden_leaf.push((
        "live",
        "card",
        json!({"x": 0, "y": 0, "parentGroupName": "inner", "pbix_bindings": total}),
    ));
    let rejected = grouped_bookmarks(&hidden_leaf);
    assert!(action_of(&rejected, "show_inner").is_none());
    assert!(
        rejected["notes"]
            .as_array()
            .unwrap()
            .contains(&ambiguous("show_inner"))
    );
}

const CIRCULAR_GAUGE: &str = "circularGauge1443491071739";
const GAUGE_MANIFEST: &str = r#","dataRoles":[{"name":"Value","displayName":"Value","kind":"Measure"},{"name":"MinValue","displayName":"Min Value","kind":"Measure"},{"name":"MaxValue","displayName":"Max Value","kind":"Measure"},{"name":"TargetValue","displayName":"Target Value","kind":"Measure"},{"name":"Category","displayName":"Category","kind":"Grouping"},{"name":"Tooltips","displayName":"Tooltips","kind":"Measure"},{"name":"Reading","displayName":"Reading","kind":"Measure"},{"name":"Ceiling","displayName":"Max Value","kind":"Measure"}]"#;
const GAUGE_NOTE: &str = "p::v: it is a third-party circular gauge drawn with the built-in gauge; its own colors and layout are not kept";

fn stays_unsupported(output: &Value, native: &str) -> bool {
    output["body"]["visuals"][0]["kind"] == "custom_visual"
        && output["notes"].as_array().unwrap().contains(&json!(format!(
            "p::v: visuals of type '{native}' are not supported"
        )))
        && !output.to_string().contains("third-party circular gauge")
}

#[test]
fn a_third_party_circular_gauge_binds_as_the_builtin_gauge() {
    let output = answer_with(
        CIRCULAR_GAUGE,
        "Value=Total TargetValue=Other",
        "",
        GAUGE_MANIFEST,
    );
    let visual = &output["body"]["visuals"][0];
    assert_eq!(visual["kind"], "gauge");
    assert_eq!(
        visual["data_roles"],
        json!({"value":"measure:Total","target_metric":"measure:Other"})
    );
    assert_eq!(
        role_expressions(visual),
        BTreeMap::from([
            ("value".to_owned(), "Total".to_owned()),
            ("target_metric".to_owned(), "Other".to_owned()),
        ])
    );
    assert_eq!(
        output["presentation"]["pages"][0]["visuals"][0]["intent"],
        "gauge"
    );
    assert!(
        output["notes"]
            .as_array()
            .unwrap()
            .contains(&json!(GAUGE_NOTE))
    );
    assert!(!output.to_string().contains("are not supported"));
    let request = REQUEST
        .replace("NATIVE", CIRCULAR_GAUGE)
        .replace(
            "BINDINGS",
            r#"{"kind":"Measure","entity":"Sales","property":"Total","aggregation":null,"role":"Value"},{"kind":"Column","entity":"Sales","property":"Day","aggregation":"min","role":"MinValue"},{"kind":"Column","entity":"Sales","property":"Amount","aggregation":"max","role":"Ceiling"}"#,
        )
        .replace("ORDER", GAUGE_MANIFEST);
    let visual = &compiled(&serde_json::from_str(&request).unwrap())["body"]["visuals"][0];
    assert_eq!(visual["kind"], "gauge");
    assert_eq!(
        visual["data_roles"],
        json!({"value":"measure:Total","min":"field:Day","max":"field:Amount"})
    );
    let output = answer_with(CIRCULAR_GAUGE, "Value=count:Name", "", GAUGE_MANIFEST);
    let visual = &output["body"]["visuals"][0];
    assert_eq!(visual["kind"], "gauge");
    assert_eq!(role_expressions(visual)["value"], "count(Name)");
}

#[test]
fn a_circular_gauge_that_is_not_one_gauge_stays_unsupported() {
    for (native, bindings) in [
        (CIRCULAR_GAUGE, "Value=Total Category=Kind"),
        (CIRCULAR_GAUGE, "Value=Total Values=Other"),
        (CIRCULAR_GAUGE, "Value=Total Y=Other"),
        (CIRCULAR_GAUGE, "Value=Total Tooltips=Other Tooltips=Mixed"),
        (CIRCULAR_GAUGE, "Reading=Total"),
        (CIRCULAR_GAUGE, "Series=Kind"),
        (CIRCULAR_GAUGE, "Value=Kind"),
        (CIRCULAR_GAUGE, "MinValue=Total"),
        ("radialGauge1443491071739", "Value=Total TargetValue=Other"),
        ("gauge1443491071739", "Value=Total"),
    ] {
        let output = answer_with(native, bindings, "", GAUGE_MANIFEST);
        assert!(stays_unsupported(&output, native), "{native} {bindings}");
    }
    let output = compiled(
        &serde_json::from_str(
            &REQUEST
                .replace("NATIVE", CIRCULAR_GAUGE)
                .replace("BINDINGS", "")
                .replace("ORDER", GAUGE_MANIFEST),
        )
        .unwrap(),
    );
    assert!(stays_unsupported(&output, CIRCULAR_GAUGE));
    let field = |kind: &str, entity: &str, name: &str| json!({kind:{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}});
    for (state, gauge) in [
        (
            json!({"Value":{"projections":[{"field":field("Measure","Sales","Total"),"queryRef":"Sales.Total"}]},
                "TargetValue":{"projections":[{"field":field("Measure","Sales","Other"),"queryRef":"Sales.Other"}]}}),
            true,
        ),
        (
            json!({"Value":{"projections":[{"field":field("Measure","Sales","Total"),"queryRef":"Sales.Total"}]},
                "Category":{"projections":[{"field":field("Column","Region","Kind"),"queryRef":"Region.Kind"}]}}),
            false,
        ),
    ] {
        let mut request = template_request(CIRCULAR_GAUGE, Value::Null);
        request["nodes"][11]["r"] = json!({
            "visual":{"visualType":CIRCULAR_GAUGE,"query":{"queryState":state}}
        });
        let output = compiled(&request);
        assert_eq!(
            output["body"]["visuals"][0]["kind"] == "gauge",
            gauge,
            "{state}"
        );
        assert_eq!(
            stays_unsupported(&output, CIRCULAR_GAUGE),
            !gauge,
            "{state}"
        );
    }
    for (projections, gauge) in [
        (
            json!({"Value":[{"queryRef":"Sales.Total"}],
                "TargetValue":[{"queryRef":"Sales.Other"}]}),
            true,
        ),
        (
            json!({"Value":[{"queryRef":"Sales.Total"}],"Values":[{"queryRef":"Sales.Other"}]}),
            false,
        ),
        (json!({"Value":[{"queryRef":"Region.Kind"}]}), false),
    ] {
        let output = compiled(&template_request(CIRCULAR_GAUGE, projections.clone()));
        assert_eq!(
            output["body"]["visuals"][0]["kind"] == "gauge",
            gauge,
            "{projections}"
        );
        assert_eq!(
            stays_unsupported(&output, CIRCULAR_GAUGE),
            !gauge,
            "{projections}"
        );
    }
}
