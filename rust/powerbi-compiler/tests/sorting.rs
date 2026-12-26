use serde_json::{Value, json};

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
            let (kind, entity) = match name {
                "Total" | "Other" | "Mixed" => ("Measure", "Sales"),
                "Day" => ("Column", "Sales"),
                _ => ("Column", "Region"),
            };
            json!({"kind":kind,"entity":entity,"property":name,"aggregation":null,"role":role})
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
        let expected: Value = serde_json::from_str(expected).unwrap();
        assert_eq!(found, expected, "{native} {style}");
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
    assert!(
        output["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| { note == "p::v: PBIX action not lowered: bookmark changes data state" })
    );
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
