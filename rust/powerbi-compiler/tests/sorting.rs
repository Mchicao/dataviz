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
