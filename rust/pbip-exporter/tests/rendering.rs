use pbip_exporter::dax::expression_to_dax;
use pbip_exporter::model::{PagePresentation, VisualPresentation, py_repr_str};
use pbip_exporter::pbir::{
    ResolvedBinding, render_page_json, render_pages_json, render_visual_json,
};
use serde_json::{Value, json};

#[test]
fn repr_escapes_invisible_characters_but_keeps_combining_marks() {
    assert_eq!(
        py_repr_str("\u{ad}\u{200b}\u{e0001}i\u{307}"),
        "'\\xad\\u200b\\U000e0001i\u{307}'"
    );
}

#[test]
fn visual_aggregation_names_and_function_codes() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let visual: VisualPresentation =
        serde_json::from_value(json!({"visual_id": "v", "intent": "bar"})).unwrap();
    for (aggregation, function, name) in [
        ("sum", 0, "Sum"),
        ("avg", 1, "Avg"),
        ("count_distinct", 2, "Count"),
        ("min", 3, "Min"),
        ("max", 4, "Max"),
        ("count", 5, "CountNonNull"),
    ] {
        let binding = ResolvedBinding {
            role: "y_axis".into(),
            kind: "aggregation".into(),
            table: "Sales".into(),
            name: "Amount".into(),
            display_name: "Total".into(),
            aggregation: Some(aggregation.into()),
            ..Default::default()
        };
        let (doc, _) = render_visual_json(&page, &visual, &[binding], &[]).unwrap();
        let p = &doc["visual"]["query"]["queryState"]["Y"]["projections"][0];
        assert_eq!(p["field"]["Aggregation"]["Function"], function);
        assert_eq!(p["queryRef"], format!("{name}(Sales.Amount)"));
        assert_eq!(p["nativeQueryRef"], "Total");
        assert_eq!(p["displayName"], "Total");
    }
}

#[test]
fn aggregates_over_fixed_totals_count_each_member_once() {
    let field =
        |name: &str, entity: &str| json!({"kind": "field_ref", "name": name, "entity": entity});
    let total = |dimensions: &[serde_json::Value]| {
        let mut children =
            vec![json!({"kind": "agg", "name": "sum", "children": [field("Amount", "Sales")]})];
        children.extend_from_slice(dimensions);
        json!({"kind": "lod", "name": "fixed", "children": children})
    };
    let (region, city) = (field("Region", "Sales"), field("City", "Sales"));
    for (aggregate, dimensions, expected) in [
        (
            "sum",
            vec![region.clone()],
            "SUMX(SUMMARIZE('Sales', 'Sales'[Region]), CALCULATE(SUM('Sales'[Amount]), ALLEXCEPT('Sales', 'Sales'[Region])))",
        ),
        (
            "avg",
            vec![region.clone(), city],
            "AVERAGEX(SUMMARIZE('Sales', 'Sales'[Region], 'Sales'[City]), CALCULATE(SUM('Sales'[Amount]), ALLEXCEPT('Sales', 'Sales'[Region], 'Sales'[City])))",
        ),
        (
            "sum",
            vec![],
            "CALCULATE(SUM('Sales'[Amount]), REMOVEFILTERS())",
        ),
        (
            "sum",
            vec![region, field("Name", "Stores")],
            "SUM('Sales'[Amount])",
        ),
    ] {
        let expression = serde_json::from_value(
            json!({"kind": "agg", "name": aggregate, "children": [total(&dimensions)]}),
        )
        .unwrap();
        let (dax, _) = expression_to_dax(&expression, "Sales").unwrap();
        assert_eq!(dax, expected);
    }
}

#[test]
fn empty_pages_and_negative_geometry() {
    let pages = render_pages_json(&[]);
    assert_eq!(pages["activePageName"], "");
    assert_eq!(pages["pageOrder"], json!([]));
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let mut visual: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "v", "intent": "text_box",
        "geometry": {"x": -0.5, "y": -1.5, "width": -2.5, "height": -3.5, "z_index": 1}
    }))
    .unwrap();
    let (doc, _) = render_visual_json(&page, &visual, &[], &[]).unwrap();
    assert_eq!(
        doc["position"],
        json!({"x": 0, "y": -2, "width": -2, "height": -4, "z": 1, "tabOrder": 0})
    );
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        visual.geometry.x = x;
        assert!(render_visual_json(&page, &visual, &[], &[]).is_err());
    }
}

fn col(role: &str, name: &str) -> ResolvedBinding {
    ResolvedBinding {
        role: role.into(),
        kind: "column".into(),
        table: "Sales".into(),
        name: name.into(),
        display_name: name.into(),
        ..Default::default()
    }
}

fn meas(role: &str, name: &str) -> ResolvedBinding {
    ResolvedBinding {
        role: role.into(),
        kind: "measure".into(),
        table: "Sales".into(),
        name: name.into(),
        display_name: name.into(),
        ..Default::default()
    }
}

fn bucket_names(doc: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = doc["visual"]["query"]["queryState"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

type BucketCase = (
    &'static str,
    Vec<ResolvedBinding>,
    &'static str,
    bool,
    Vec<&'static str>,
);

#[test]
fn visual_kinds_and_query_buckets() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Overview"})).unwrap();
    let cases: Vec<BucketCase> = vec![
        (
            "bar",
            vec![
                col("y_axis", "Region"),
                meas("x_axis", "Sales"),
                col("series", "Segment"),
                col("small_multiple", "Year"),
                meas("tooltip", "Profit"),
            ],
            "clusteredBarChart",
            true,
            vec!["Category", "Rows", "Series", "Tooltips", "Y"],
        ),
        (
            "stacked_bar",
            vec![
                col("y_axis", "Region"),
                col("color", "Segment"),
                meas("x_axis", "Sales"),
            ],
            "barChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "percent_stacked_bar",
            vec![
                col("y_axis", "Region"),
                col("color", "Segment"),
                meas("x_axis", "Sales"),
            ],
            "hundredPercentStackedBarChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "column",
            vec![
                col("x_axis", "Region"),
                meas("y_axis", "Sales"),
                col("series", "Segment"),
                col("small_multiple", "Year"),
                meas("tooltip", "Profit"),
            ],
            "clusteredColumnChart",
            true,
            vec!["Category", "Rows", "Series", "Tooltips", "Y"],
        ),
        (
            "stacked_column",
            vec![
                col("x_axis", "Region"),
                col("color", "Segment"),
                meas("y_axis", "Sales"),
            ],
            "columnChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "percent_stacked_column",
            vec![
                col("x_axis", "Region"),
                col("color", "Segment"),
                meas("y_axis", "Sales"),
            ],
            "hundredPercentStackedColumnChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "line",
            vec![
                col("x_axis", "Month"),
                meas("y_axis", "Sales"),
                meas("comparison_metric", "Margin"),
                col("series", "Region"),
                col("small_multiple", "Year"),
                meas("tooltip", "Qty"),
            ],
            "lineChart",
            true,
            vec!["Category", "Rows", "Series", "Tooltips", "Y", "Y2"],
        ),
        (
            "area",
            vec![
                col("x_axis", "Month"),
                col("series", "Region"),
                meas("y_axis", "Sales"),
            ],
            "areaChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "stacked_area",
            vec![
                col("x_axis", "Month"),
                col("series", "Region"),
                meas("y_axis", "Sales"),
            ],
            "stackedAreaChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "percent_stacked_area",
            vec![
                col("x_axis", "Month"),
                col("series", "Region"),
                meas("y_axis", "Sales"),
            ],
            "hundredPercentStackedAreaChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "ribbon",
            vec![
                col("x_axis", "Month"),
                col("series", "Category"),
                col("small_multiple", "Region"),
                meas("y_axis", "Sales"),
            ],
            "ribbonChart",
            true,
            vec!["Category", "Rows", "Series", "Y"],
        ),
        (
            "pie",
            vec![
                col("x_axis", "Region"),
                col("detail", "Segment"),
                meas("value", "Sales"),
                meas("tooltip", "Profit"),
            ],
            "pieChart",
            true,
            vec!["Category", "Series", "Tooltips", "Y"],
        ),
        (
            "donut",
            vec![col("color", "Region"), meas("value", "Sales")],
            "donutChart",
            true,
            vec!["Category", "Y"],
        ),
        (
            "treemap",
            vec![
                col("x_axis", "Category"),
                col("detail", "SubCategory"),
                meas("value", "Sales"),
                meas("tooltip", "Profit"),
            ],
            "treemap",
            true,
            vec!["Details", "Group", "Tooltips", "Values"],
        ),
        (
            "funnel",
            vec![
                col("x_axis", "Stage"),
                meas("y_axis", "Leads"),
                meas("tooltip", "Rate"),
            ],
            "funnel",
            true,
            vec!["Category", "Tooltips", "Y"],
        ),
        (
            "waterfall",
            vec![
                col("x_axis", "Month"),
                col("series", "Category"),
                meas("y_axis", "Delta"),
                meas("tooltip", "Margin"),
            ],
            "waterfallChart",
            true,
            vec!["Breakdown", "Category", "Tooltips", "Y"],
        ),
        (
            "combo",
            vec![
                col("x_axis", "Month"),
                meas("y_axis", "Sales"),
                meas("comparison_metric", "Margin"),
                col("small_multiple", "Region"),
                meas("tooltip", "Cost"),
            ],
            "lineClusteredColumnComboChart",
            true,
            vec!["Category", "Rows", "Tooltips", "Y", "Y2"],
        ),
        (
            "combo",
            vec![
                col("x_axis", "Month"),
                col("series", "Segment"),
                meas("y_axis", "Sales"),
                meas("comparison_metric", "Margin"),
            ],
            "lineStackedColumnComboChart",
            true,
            vec!["Category", "Series", "Y", "Y2"],
        ),
        (
            "scatter",
            vec![
                meas("x_axis", "Sales"),
                meas("y_axis", "Profit"),
                meas("size", "Qty"),
                col("series", "Region"),
                col("detail", "Product"),
                col("play", "Year"),
                meas("tooltip", "Discount"),
            ],
            "scatterChart",
            true,
            vec!["Category", "Play", "Series", "Size", "Tooltips", "X", "Y"],
        ),
        (
            "map",
            vec![
                col("x_axis", "State"),
                col("series", "Region"),
                meas("size", "Sales"),
                meas("tooltip", "Profit"),
            ],
            "azureMap",
            true,
            vec!["Category", "Series", "Size", "Tooltips"],
        ),
        (
            "gauge",
            vec![
                meas("value", "Sales"),
                meas("target_metric", "Goal"),
                meas("min", "Floor"),
                meas("max", "Ceiling"),
                meas("tooltip", "Margin"),
            ],
            "gauge",
            true,
            vec!["MaxValue", "MinValue", "TargetValue", "Tooltips", "Y"],
        ),
        (
            "kpi_card",
            vec![meas("value", "Sales")],
            "card",
            true,
            vec!["Values"],
        ),
        (
            "kpi_card",
            vec![
                meas("value", "Sales"),
                meas("target_metric", "Goal"),
                col("x_axis", "Month"),
            ],
            "kpi",
            true,
            vec!["Goal", "Indicator", "TrendLine"],
        ),
        (
            "multi_row_card",
            vec![
                col("x_axis", "Region"),
                meas("value", "Sales"),
                meas("value_1", "Profit"),
            ],
            "multiRowCard",
            true,
            vec!["Values"],
        ),
        (
            "table",
            vec![col("x_axis", "Region"), meas("value", "Sales")],
            "tableEx",
            true,
            vec!["Values"],
        ),
        (
            "pivot_matrix",
            vec![
                col("row", "Region"),
                col("column", "Year"),
                meas("value", "Sales"),
            ],
            "pivotTable",
            true,
            vec!["Columns", "Rows", "Values"],
        ),
        (
            "slicer_filter",
            vec![col("filter_target", "Region")],
            "slicer",
            true,
            vec!["Values"],
        ),
        ("text_box", vec![], "textbox", true, vec![]),
        (
            "text_box",
            vec![col("label", "Region")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        ("shape", vec![], "shape", true, vec![]),
        (
            "pareto",
            vec![
                col("x_axis", "Category"),
                meas("y_axis", "Sales"),
                meas("y_axis_2", "CumPct"),
            ],
            "lineClusteredColumnComboChart",
            false,
            vec!["Category", "Y", "Y2"],
        ),
        (
            "histogram",
            vec![col("x_axis", "Bin"), meas("y_axis", "Count")],
            "clusteredColumnChart",
            false,
            vec!["Category", "Y"],
        ),
        (
            "lollipop",
            vec![col("y_axis", "Category"), meas("x_axis", "Sales")],
            "clusteredBarChart",
            false,
            vec!["Category", "Y"],
        ),
        (
            "packed_bubbles",
            vec![
                meas("x_axis", "Sales"),
                meas("y_axis", "Profit"),
                meas("size", "Qty"),
                col("detail", "Product"),
            ],
            "scatterChart",
            false,
            vec!["Category", "Size", "X", "Y"],
        ),
        (
            "column",
            vec![
                col("x_axis", "Bin"),
                col("y_axis", "Risk"),
                meas("y_axis", "Sales"),
            ],
            "clusteredColumnChart",
            true,
            vec!["Category", "Rows", "Y"],
        ),
        (
            "map",
            vec![col("detail", "State"), meas("color", "Sales")],
            "azureMap",
            true,
            vec!["Category", "Size"],
        ),
        (
            "line",
            vec![
                col("x_axis", "Month"),
                meas("y_axis", "Sales"),
                col("detail", "Department"),
            ],
            "lineChart",
            true,
            vec!["Category", "Series", "Y"],
        ),
        (
            "packed_bubbles",
            vec![col("detail", "Product"), meas("size", "Sales")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "circle_view",
            vec![meas("x_axis", "Sales"), meas("y_axis", "Profit")],
            "scatterChart",
            false,
            vec!["X", "Y"],
        ),
        (
            "circle_view",
            vec![col("x_axis", "Region"), meas("value", "Sales")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "radar",
            vec![col("x_axis", "Metric"), meas("value", "Score")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "sankey",
            vec![
                col("row", "Source"),
                col("column", "Target"),
                meas("value", "Flow"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "word_cloud",
            vec![col("x_axis", "Word"), meas("value", "Freq")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "sunburst",
            vec![
                col("row", "Category"),
                col("row_1", "SubCategory"),
                meas("value", "Sales"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "polygon",
            vec![
                meas("x_axis", "X"),
                meas("y_axis", "Y"),
                col("series", "ShapeId"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "density",
            vec![
                meas("x_axis", "X"),
                meas("y_axis", "Y"),
                meas("size", "Weight"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "box_plot",
            vec![col("x_axis", "Region"), meas("y_axis", "Sales")],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "bullet",
            vec![
                col("x_axis", "Region"),
                meas("y_axis", "Sales"),
                meas("target_metric", "Goal"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "gantt",
            vec![
                col("row", "Task"),
                col("x_axis", "Start"),
                meas("size", "Duration"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "heatmap",
            vec![
                col("row", "Region"),
                col("column", "Month"),
                meas("value", "Sales"),
            ],
            "tableEx",
            false,
            vec!["Values"],
        ),
        (
            "custom_visual",
            vec![col("x_axis", "Region"), meas("value", "Sales")],
            "tableEx",
            false,
            vec!["Values"],
        ),
    ];

    for (idx, (intent, bindings, expected_type, expected_native, expected_buckets)) in
        cases.into_iter().enumerate()
    {
        let visual: VisualPresentation = serde_json::from_value(json!({
            "visual_id": format!("v_{idx}"),
            "intent": intent,
        }))
        .unwrap();
        let (doc, notes) = render_visual_json(&page, &visual, &bindings, &[]).unwrap();
        assert_eq!(
            doc["visual"]["visualType"], expected_type,
            "intent {intent} case {idx}"
        );
        assert_eq!(
            bucket_names(&doc),
            expected_buckets,
            "buckets for intent {intent} case {idx}"
        );
        if expected_native {
            assert!(notes.is_empty(), "unexpected notes for {intent}: {notes:?}");
        } else {
            assert!(
                notes.iter().any(|n| n.contains("aproximado como")),
                "missing approximation note for {intent}: {notes:?}"
            );
        }
    }

    let visual: VisualPresentation =
        serde_json::from_value(json!({"visual_id": "v_color_meas", "intent": "column"})).unwrap();
    let (doc, _) = render_visual_json(
        &page,
        &visual,
        &[
            col("x_axis", "Region"),
            meas("y_axis", "Sales"),
            meas("color", "Profit"),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(bucket_names(&doc), vec!["Category", "Tooltips", "Y"]);
}

#[test]
fn title_escapes_apostrophes() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let visual: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "v",
        "intent": "column",
        "title": "O'Brien's Q1 '26",
    }))
    .unwrap();
    let (doc, _) = render_visual_json(
        &page,
        &visual,
        &[col("x_axis", "Region"), meas("y_axis", "Sales")],
        &[],
    )
    .unwrap();
    assert_eq!(
        doc["visual"]["visualContainerObjects"]["title"][0]["properties"]["text"]["expr"]["Literal"]
            ["Value"],
        "'O''Brien''s Q1 ''26'"
    );
}

fn inline_document(paragraphs: Value, bindings: &[ResolvedBinding]) -> Value {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id":"p","name":"Sales"})).unwrap();
    let visual = serde_json::from_value(json!({"visual_id":"v","intent":"text_box",
        "properties":{"paragraphs":paragraphs}}))
    .unwrap();
    render_visual_json(&page, &visual, bindings, &[]).unwrap().0["visual"].clone()
}

#[test]
fn textbox_links_one_verified_measure_to_its_subquery() {
    let render = |runs: Value, bindings: &[ResolvedBinding]| {
        inline_document(json!([{"runs":runs}]), bindings)
    };
    let marker = json!({"text":"…","measure_ref":"measure:Total"});
    let bindings = [meas("value", "Total")];
    let body = render(json!([{"text":"Sales: "},marker,{"text":"!"}]), &bindings);
    assert_eq!(body["visualType"], "textbox");
    assert!(body.get("query").is_none());
    let objects = &body["objects"];
    let runs = &objects["general"][0]["properties"]["paragraphs"][0]["textRuns"];
    assert_eq!(runs[0]["value"], "Sales: ");
    assert_eq!(runs[2]["value"], "!");
    let entry = &objects["values"][0];
    assert_eq!(entry["selector"]["id"], "Value");
    assert_eq!(
        runs[1]["value"],
        json!({"propertyIdentifier":{"objectName":"values","propertyName":"expr"},"selector":entry["selector"]})
    );
    let agg = &entry["properties"]["expr"]["expr"]["Aggregation"];
    assert_eq!(agg["Function"], 3);
    let column = &agg["Expression"]["Column"];
    assert_eq!(column["Property"], "Sales.Total");
    let query = &column["Expression"]["Subquery"]["Query"];
    assert_eq!(query["From"][0]["Entity"], "Sales");
    assert_eq!(query["Select"][0]["Measure"]["Property"], "Total");
    for runs in [
        json!([marker, marker]),
        json!([{"text":"…","measure_ref":"measure:Other"}]),
        json!([{"text":"Total","measure_ref":"measure:Total"}]),
    ] {
        assert_eq!(render(runs, &bindings)["visualType"], "tableEx");
    }
    assert_eq!(
        render(
            json!([marker]),
            &[meas("value", "Total"), meas("value", "Other")]
        )["visualType"],
        "tableEx"
    );
}

#[test]
fn textbox_matches_measures_by_reference_across_paragraphs() {
    let paragraphs = json!([
        {"runs":[{"text":"Sales: "},{"text":"…","measure_ref":"measure:Total"}]},
        {"runs":[{"text":"Margin: "},{"text":"…","measure_ref":"measure:Rate"}]}
    ]);
    let mut total = meas("value", "Total");
    total.format_string = Some("0.00".into());
    let mut rate = meas("value_2", "Rate");
    rate.table = "Profit".into();
    rate.format_string = Some("0.0%".into());
    let body = inline_document(paragraphs.clone(), &[rate.clone(), total.clone()]);
    rate.role = "value".into();
    assert_eq!(body, inline_document(paragraphs, &[total, rate]));
    assert_eq!(body["visualType"], "textbox");
    assert!(body.get("query").is_none());
    let objects = &body["objects"];
    let paragraphs = &objects["general"][0]["properties"]["paragraphs"];
    assert_eq!(objects["values"].as_array().unwrap().len(), 2);
    for (i, id, entity, name, format) in [
        (0, "Value", "Sales", "Total", "'0.00'"),
        (1, "Value2", "Profit", "Rate", "'0.0%'"),
    ] {
        let entry = &objects["values"][i];
        let run = &paragraphs[i]["textRuns"][1]["value"];
        assert_eq!(run["selector"], json!({"id":id}));
        assert_eq!(entry["selector"], run["selector"]);
        let props = &entry["properties"];
        assert_eq!(props["formatString"]["expr"]["Literal"]["Value"], format);
        let expr = &props["expr"]["expr"];
        assert_eq!(
            expr["Annotations"]["NaturalLanguage"]["annotation"]["name"],
            id
        );
        let column = &expr["Aggregation"]["Expression"]["Column"];
        assert_eq!(column["Property"], format!("{entity}.{name}"));
        let query = &column["Expression"]["Subquery"]["Query"];
        assert_eq!(query["From"][0]["Entity"], entity);
        assert_eq!(query["Select"].as_array().unwrap().len(), 1);
        assert_eq!(query["Select"][0]["Measure"]["Property"], name);
    }
}

#[test]
fn textbox_rejects_partial_or_ambiguous_measure_sets() {
    let total = json!({"text":"…","measure_ref":"measure:Total"});
    let rate = json!({"text":"…","measure_ref":"measure:Rate"});
    let bindings = [meas("value", "Total"), meas("value_2", "Rate")];
    for runs in [
        json!([total]),
        json!([total, total]),
        json!([total, rate, total]),
        json!([total, {"text":"…","measure_ref":"measure:Other"}]),
        json!([total, {"text":"…","measure_ref":"measure:Rate","cases":[]}]),
        json!([total, {"text":"label","measure_ref":"measure:Rate"}]),
        json!([total, rate, {"value":{}}]),
    ] {
        let body = inline_document(json!([{"runs":runs}]), &bindings);
        assert_eq!(body["visualType"], "tableEx");
    }
    for other in [
        meas("value_2", "Total"),
        meas("label", "Rate"),
        col("value_2", "Rate"),
    ] {
        let body = inline_document(
            json!([{"runs":[total,rate]}]),
            &[bindings[0].clone(), other],
        );
        assert_eq!(body["visualType"], "tableEx");
    }
    let mut runs = Vec::new();
    let mut bindings = Vec::new();
    for i in 1..=9 {
        runs.push(json!({"text":"…","measure_ref":format!("measure:M{i}")}));
        bindings.push(meas("value", &format!("M{i}")));
        if i == 8 {
            let body = inline_document(json!([{"runs":runs}]), &bindings);
            assert_eq!(body["objects"]["values"][7]["selector"]["id"], "Value8");
        }
    }
    let body = inline_document(json!([{"runs":runs}]), &bindings);
    assert_eq!(body["visualType"], "tableEx");
}

#[test]
fn text_boxes_keep_their_text_in_the_body() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let visual: VisualPresentation = serde_json::from_value(
        json!({"visual_id": "v", "intent": "text_box", "title": "Don't panic\nSecond line"}),
    )
    .unwrap();
    let (doc, _) = render_visual_json(&page, &visual, &[], &[]).unwrap();
    let paragraphs = &doc["visual"]["objects"]["general"][0]["properties"]["paragraphs"];
    assert_eq!(paragraphs.as_array().unwrap().len(), 2);
    assert_eq!(paragraphs[0]["textRuns"][0]["value"], "Don't panic");
    assert_eq!(paragraphs[1]["textRuns"][0]["value"], "Second line");
    assert!(doc["visual"].get("visualContainerObjects").is_none());
}

#[test]
fn images_keep_their_picture_link_and_description() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let render = |image: serde_json::Value| {
        let visual: VisualPresentation = serde_json::from_value(
            json!({"visual_id": "v", "intent": "image", "properties": {"image": image}}),
        )
        .unwrap();
        render_visual_json(&page, &visual, &[], &[]).unwrap()
    };
    let digest = "ab".repeat(32);
    let (doc, notes) = render(json!({
        "sha256": digest, "content_type": "image/png", "fit": "contain",
        "alt": "The team's logo", "href": "https://example.org/",
    }));
    assert!(notes.is_empty());
    let body = &doc["visual"];
    assert_eq!(body["visualType"], "image");
    let source = &body["objects"]["general"][0]["properties"]["imageUrl"]["expr"];
    assert_eq!(
        source["ResourcePackageItem"]["ItemName"],
        format!("{digest}.png")
    );
    let scaling = &body["objects"]["imageScaling"][0]["properties"]["imageScalingType"];
    assert_eq!(scaling["expr"]["Literal"]["Value"], "'Fit'");
    let container = &body["visualContainerObjects"];
    let alt = &container["general"][0]["properties"]["altText"];
    assert_eq!(alt["expr"]["Literal"]["Value"], "'The team''s logo'");
    let link = &container["visualLink"][0]["properties"]["webUrl"];
    assert_eq!(link["expr"]["Literal"]["Value"], "'https://example.org/'");

    let (doc, notes) = render(json!({"alt": "", "href": "https://example.org/"}));
    assert_eq!(notes.len(), 1);
    assert_eq!(doc["visual"]["visualType"], "textbox");
    let general = &doc["visual"]["objects"]["general"][0]["properties"];
    let run = &general["paragraphs"][0]["textRuns"][0];
    assert_eq!(run["value"], "https://example.org/");
    assert_eq!(run["url"], "https://example.org/");

    for image in [
        json!(null),
        json!({"sha256": "../logo", "content_type": "image/png"}),
        json!({"sha256": digest, "content_type": "text/html"}),
    ] {
        let (doc, notes) = render(image);
        assert_eq!(notes.len(), 1);
        let general = &doc["visual"]["objects"]["general"][0]["properties"];
        let value = &general["paragraphs"][0]["textRuns"][0]["value"];
        assert!(value.as_str().unwrap().contains("was not exported"));
    }
}

#[test]
fn fields_keep_the_name_and_format_the_viewer_shows() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let visual: VisualPresentation =
        serde_json::from_value(json!({"visual_id": "v", "intent": "column"})).unwrap();
    let mut profit = meas("y_axis", "Calculation_42");
    profit.display_name = "Profit ratio".into();
    profit.format_string = Some("0.0%".into());
    let (doc, _) =
        render_visual_json(&page, &visual, &[col("x_axis", "Region"), profit], &[]).unwrap();
    let state = &doc["visual"]["query"]["queryState"];
    let measure = &state["Y"]["projections"][0];
    assert_eq!(measure["displayName"], "Profit ratio");
    assert_eq!(measure["nativeQueryRef"], "Profit ratio");
    assert_eq!(measure["queryRef"], "Sales.Calculation_42");
    assert_eq!(measure["format"], "0.0%");
    assert_eq!(measure["field"]["Measure"]["Property"], "Calculation_42");
    let region = &state["Category"]["projections"][0];
    assert_eq!(region["nativeQueryRef"], "Region");
    assert!(region.get("displayName").is_none());
    assert!(region.get("format").is_none());
}

#[test]
fn visuals_keep_their_sort_order() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let sorted = |mut binding: ResolvedBinding, order: &str| {
        binding.sort_order = Some(order.into());
        binding
    };
    let sort = |intent: &str, bindings: &[ResolvedBinding]| {
        let visual: VisualPresentation =
            serde_json::from_value(json!({"visual_id": "v", "intent": intent})).unwrap();
        let (doc, _) = render_visual_json(&page, &visual, bindings, &[]).unwrap();
        doc["visual"]["query"]["sortDefinition"].clone()
    };
    let source = json!({"SourceRef": {"Entity": "Sales"}});
    let region = json!({
        "field": {"Column": {"Expression": source, "Property": "Region"}},
        "direction": "Ascending",
    });
    let amount = json!({
        "field": {"Measure": {"Expression": source, "Property": "Amount"}},
        "direction": "Descending",
    });
    let both = [
        sorted(col("x_axis", "Region"), "asc"),
        sorted(meas("y_axis", "Amount"), "desc"),
    ];
    assert_eq!(sort("table", &both), json!({"sort": [region, amount]}));
    assert_eq!(sort("column", &both), json!({"sort": [region]}));
    let nested = [
        sorted(col("x_axis", "Region"), "asc"),
        col("x_axis_2", "City"),
        sorted(meas("y_axis", "Amount"), "desc"),
    ];
    assert_eq!(sort("line", &nested), json!({"sort": [region, amount]}));
    let by_value = [
        col("x_axis", "Region"),
        sorted(meas("y_axis", "Amount"), "desc"),
    ];
    assert_eq!(sort("bar", &by_value), json!({"sort": [amount]}));
    let unsorted = [col("x_axis", "Region"), meas("y_axis", "Amount")];
    assert_eq!(sort("bar", &unsorted), json!(null));
}

#[test]
fn charts_that_label_their_own_value_show_data_labels() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let labels = |intent: &str, label: &str| {
        let visual: VisualPresentation =
            serde_json::from_value(json!({"visual_id": "v", "intent": intent})).unwrap();
        let bindings = [
            col("x_axis", "Region"),
            meas("y_axis", "Amount"),
            meas("label", label),
        ];
        let (doc, _) = render_visual_json(&page, &visual, &bindings, &[]).unwrap();
        doc["visual"]["objects"]["labels"].clone()
    };
    let shown = json!([{"properties": {"show": {"expr": {"Literal": {"Value": "true"}}}}}]);
    assert_eq!(labels("column", "Amount"), shown);
    assert_eq!(labels("line", "Amount"), shown);
    assert_eq!(labels("column", "Share"), json!(null));
    assert_eq!(labels("map", "Amount"), json!(null));
    assert_eq!(labels("table", "Amount"), json!(null));
}

#[test]
fn one_measure_colors_the_marks_when_nothing_else_does() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let scale = |intent: &str, bindings: &[ResolvedBinding]| {
        let visual: VisualPresentation =
            serde_json::from_value(json!({"visual_id": "v", "intent": intent})).unwrap();
        let (doc, _) = render_visual_json(&page, &visual, bindings, &[]).unwrap();
        doc["visual"]["objects"]["dataPoint"].clone()
    };
    let shade = |name: &str| ResolvedBinding {
        is_numeric: true,
        ..meas("color", name)
    };
    let (region, amount) = (col("x_axis", "Region"), meas("y_axis", "Amount"));
    let color = |value: &str| json!({"color": {"Literal": {"Value": value}}});
    let expected = json!([{
        "properties": {"fill": {"solid": {"color": {"expr": {"FillRule": {
            "Input": {"Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Profit"}},
            "FillRule": {"linearGradient2": {
                "min": color("'#b9ddf1'"),
                "max": color("'#26588f'"),
                "nullColoringStrategy": {"strategy": {"Literal": {"Value": "'noColor'"}}},
            }},
        }}}}}},
        "selector": {"data": [{"dataViewWildcard": {"matchingOption": 1}}]},
    }]);
    let plain = [region.clone(), amount.clone(), shade("Profit")];
    for intent in ["bar", "stacked_bar", "column", "stacked_column", "treemap"] {
        assert_eq!(scale(intent, &plain), expected, "{intent}");
    }
    let points = [
        meas("x_axis", "Cost"),
        amount.clone(),
        col("detail", "Region"),
        shade("Profit"),
    ];
    assert_eq!(scale("scatter", &points), expected);
    for intent in ["line", "pie", "table"] {
        assert_eq!(scale(intent, &plain), json!(null), "{intent}");
    }
    for extra in [
        shade("Share"),
        col("series", "Segment"),
        meas("y_axis_2", "Goal"),
    ] {
        let bindings = [region.clone(), amount.clone(), shade("Profit"), extra];
        assert_eq!(scale("bar", &bindings), json!(null));
    }
    let text = [region, amount, meas("color", "Status")];
    assert_eq!(scale("bar", &text), json!(null));
}

#[test]
fn a_measure_colors_the_bubbles_of_a_map_and_the_cells_of_a_table() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let scale = json!({"min_color": "#111111", "max_color": "#EEEEEE"});
    let rendered = |intent: &str, scale: &serde_json::Value, bindings: &[ResolvedBinding]| {
        let visual: VisualPresentation = serde_json::from_value(json!({
            "visual_id": "v", "intent": intent, "properties": {"color_scale": scale},
        }))
        .unwrap();
        render_visual_json(&page, &visual, bindings, &[]).unwrap().0["visual"].clone()
    };
    let numeric = |role: &str, name: &str| ResolvedBinding {
        is_numeric: true,
        ..meas(role, name)
    };
    let input = |entry: &serde_json::Value, property: &str| {
        entry["properties"][property]["solid"]["color"]["expr"]["FillRule"]["Input"]["Measure"]["Property"]
            .clone()
    };
    let map = rendered(
        "map",
        &json!(null),
        &[
            col("row", "City"),
            numeric("size", "Amount"),
            numeric("color", "Profit"),
        ],
    );
    let bubbles = &map["objects"]["bubbleLayer"][0];
    assert_eq!(input(bubbles, "fillColor"), "Profit");
    assert_eq!(
        bubbles["selector"],
        json!({"data": [{"dataViewWildcard": {"matchingOption": 1}}]})
    );
    assert!(map["objects"].get("dataPoint").is_none());
    let split = rendered(
        "map",
        &scale,
        &[
            col("row", "City"),
            col("series", "Region"),
            numeric("color", "Profit"),
        ],
    );
    assert!(split["objects"].get("bubbleLayer").is_none());

    let renamed = ResolvedBinding {
        display_name: "Own name".into(),
        ..numeric("color", "Profit")
    };
    let rows = [col("row", "Region"), renamed, numeric("label", "Profit")];
    let cells = |visual: &serde_json::Value, bucket: &str| {
        visual["query"]["queryState"][bucket]["projections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["queryRef"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let table = rendered("table", &scale, &rows);
    assert_eq!(cells(&table, "Values"), ["Sales.Region", "Sales.Profit"]);
    let tint = &table["objects"]["values"][0];
    assert_eq!(input(tint, "backColor"), "Profit");
    assert_eq!(
        tint["selector"],
        json!({"data": [{"dataViewWildcard": {"matchingOption": 1}}], "metadata": "Sales.Profit"})
    );
    let placed = |position: usize, binding: ResolvedBinding| ResolvedBinding {
        position,
        sort_order: Some("asc".into()),
        ..binding
    };
    let moved = [
        placed(2, numeric("value", "Amount")),
        placed(0, col("row", "Region")),
        placed(1, numeric("label", "Profit")),
    ];
    let ordered = rendered("table", &json!(null), &moved);
    assert_eq!(
        cells(&ordered, "Values"),
        ["Sales.Region", "Sales.Profit", "Sales.Amount"]
    );
    let first = &ordered["query"]["sortDefinition"]["sort"][0]["field"];
    assert_eq!(first["Measure"]["Property"], "Amount");
    let other = [
        col("row", "Region"),
        numeric("value", "Amount"),
        numeric("color", "Profit"),
    ];
    let plain = rendered("table", &scale, &other);
    assert!(plain["objects"].get("values").is_none());
    let heatmap = rendered("heatmap", &scale, &other);
    assert_eq!(
        input(&heatmap["objects"]["values"][0], "backColor"),
        "Profit"
    );

    let crossed = [
        col("row", "Region"),
        col("column", "Year"),
        numeric("value", "Profit"),
    ];
    let matrix = rendered("matrix", &scale, &crossed);
    assert_eq!(
        input(&matrix["objects"]["values"][0], "backColor"),
        "Profit"
    );
    let unscaled = rendered("matrix", &json!(null), &crossed);
    assert!(unscaled["objects"].get("values").is_none());
    let longer = [&crossed[..], &[numeric("value_2", "Amount")]].concat();
    let several = rendered("matrix", &scale, &longer);
    assert!(several["objects"].get("values").is_none());
}

#[test]
fn marks_keep_every_color_the_plan_declares() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let points = |properties: serde_json::Value, bindings: &[ResolvedBinding]| {
        let visual: VisualPresentation = serde_json::from_value(json!({
            "visual_id": "v", "intent": "custom_visual", "properties": properties,
        }))
        .unwrap();
        let (doc, _) = render_visual_json(&page, &visual, bindings, &[]).unwrap();
        doc["visual"]["objects"]["dataPoint"].clone()
    };
    let (region, amount) = (col("x_axis", "Region"), meas("y_axis", "Amount"));
    let layer = |mark: &str, role: &str, color: &str| json!({"mark": mark, "x_role": "x_axis", "y_role": role, "color": color});
    let bars = json!([layer("bar", "y_axis", "#111111")]);
    let shade = ResolvedBinding {
        is_numeric: true,
        ..meas("color", "Profit")
    };
    let scale = points(
        json!({
            "custom_visual_spec": {"layers": bars.clone()},
            "color_scale": {"min_color": "#AE123A", "mid_color": "#FFFFFF", "max_color": "#49525E"},
        }),
        &[region.clone(), amount.clone(), shade],
    );
    let rule = &scale[0]["properties"]["fill"]["solid"]["color"]["expr"]["FillRule"]["FillRule"];
    let color = |value: &str| json!({"color": {"Literal": {"Value": value}}});
    assert_eq!(
        *rule,
        json!({"linearGradient3": {
            "min": color("'#AE123A'"),
            "mid": color("'#FFFFFF'"),
            "max": color("'#49525E'"),
            "nullColoringStrategy": {"strategy": {"Literal": {"Value": "'noColor'"}}},
        }})
    );
    let combo = points(
        json!({"custom_visual_spec": {"layers": [
            layer("bar", "y_axis", "#111111"), layer("line", "y_axis_2", "#222222"),
        ]}}),
        &[region.clone(), amount.clone(), meas("y_axis_2", "Goal")],
    );
    let fill = |value: &str| json!({"fill": {"solid": {"color": {"expr": {"Literal": {"Value": value}}}}}});
    assert_eq!(
        combo,
        json!([
            {"properties": fill("'#111111'"), "selector": {"metadata": "Sales.Amount"}},
            {"properties": fill("'#222222'"), "selector": {"metadata": "Sales.Goal"}},
        ])
    );
    let year = ResolvedBinding {
        is_numeric: true,
        ..col("series", "Year")
    };
    let years = points(
        json!({"custom_visual_spec": {"layers": bars}, "series_colors": {"2017": "#333333"}}),
        &[region, amount, year],
    );
    assert_eq!(
        years[0]["selector"]["data"][0]["scopeId"]["Comparison"]["Right"]["Literal"]["Value"],
        "2017L"
    );
}

#[test]
fn hidden_visual_writes_is_hidden() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let hidden: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "v_hidden",
        "intent": "column",
        "is_visible": false,
    }))
    .unwrap();
    let (doc, _) = render_visual_json(
        &page,
        &hidden,
        &[col("x_axis", "Region"), meas("y_axis", "Sales")],
        &[],
    )
    .unwrap();
    assert_eq!(doc["isHidden"], json!(true));

    let hidden_shape: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "v_shape",
        "intent": "shape",
        "is_visible": false,
    }))
    .unwrap();
    let (shape_doc, _) = render_visual_json(&page, &hidden_shape, &[], &[]).unwrap();
    assert_eq!(shape_doc["visual"]["visualType"], "shape");
    assert_eq!(shape_doc["isHidden"], json!(true));

    let visible: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "v_visible",
        "intent": "column",
    }))
    .unwrap();
    let (visible_doc, _) = render_visual_json(
        &page,
        &visible,
        &[col("x_axis", "Region"), meas("y_axis", "Sales")],
        &[],
    )
    .unwrap();
    assert!(visible_doc.get("isHidden").is_none());
}

#[test]
fn layered_custom_visuals_map_to_native_charts() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Superstore"})).unwrap();
    let trend: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "trend",
        "intent": "custom_visual",
        "title": "Sales Trend Furniture",
        "properties": {
            "custom_visual_spec": {
                "schema_version": "2.0.0",
                "layers": [
                    {"axis": "left", "mark": "area", "x_role": "x_axis", "y_role": "y_axis"},
                    {"axis": "right", "mark": "point", "x_role": "x_axis", "y_role": "comparison_metric"},
                    {"axis": "right", "mark": "point", "x_role": "x_axis", "y_role": "target_metric"}
                ]
            }
        }
    }))
    .unwrap();
    let bindings = [
        col("x_axis", "Order Date (week start)"),
        meas("y_axis", "Parameter Metric"),
        meas("comparison_metric", "Max"),
        meas("target_metric", "Min"),
    ];
    let (doc, notes) = render_visual_json(&page, &trend, &bindings, &[]).unwrap();
    assert_eq!(doc["visual"]["visualType"], "lineChart");
    assert_eq!(bucket_names(&doc), vec!["Category", "Y", "Y2"]);
    assert_eq!(
        doc["visual"]["objects"]["lineStyles"][0]["properties"]["areaShow"]["expr"]["Literal"]["Value"],
        "true"
    );
    assert_eq!(
        doc["visual"]["objects"]["lineStyles"][0]["properties"]["showMarker"]["expr"]["Literal"]["Value"],
        "true"
    );
    assert_eq!(
        doc["visual"]["objects"]["y2Axis"][0]["properties"]["show"]["expr"]["Literal"]["Value"],
        "true"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("aproximado como 'lineChart'"))
    );

    let combo: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "combo",
        "intent": "custom_visual",
        "properties": {
            "custom_visual_spec": {
                "layers": [
                    {"mark": "bar", "x_role": "x_axis", "y_role": "y_axis"},
                    {"mark": "line", "x_role": "x_axis", "y_role": "comparison_metric"}
                ]
            }
        }
    }))
    .unwrap();
    let (combo_doc, _) = render_visual_json(&page, &combo, &bindings[..3], &[]).unwrap();
    assert_eq!(
        combo_doc["visual"]["visualType"],
        "lineClusteredColumnComboChart"
    );

    let donut: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "donut",
        "intent": "custom_visual",
        "properties": {
            "custom_visual_spec": {
                "layers": [{"mark": "arc", "inner_radius": 0.5}]
            }
        }
    }))
    .unwrap();
    let (donut_doc, _) = render_visual_json(
        &page,
        &donut,
        &[col("x_axis", "Region"), meas("value", "Sales")],
        &[],
    )
    .unwrap();
    assert_eq!(donut_doc["visual"]["visualType"], "donutChart");
}

#[test]
fn short_slicers_use_dropdown_and_single_header() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let short_slicer: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "s1",
        "intent": "slicer_filter",
        "title": "Year of Order Date",
        "geometry": {"x": 8.0, "y": 64.0, "width": 692.0, "height": 53.0, "z_index": 0}
    }))
    .unwrap();
    let (doc, _) =
        render_visual_json(&page, &short_slicer, &[col("filter_target", "Year")], &[]).unwrap();
    assert_eq!(doc["visual"]["visualType"], "slicer");
    assert!(doc["visual"].get("visualContainerObjects").is_none());
    let objects = &doc["visual"]["objects"];
    assert_eq!(
        objects["header"][0]["properties"]["text"]["expr"]["Literal"]["Value"],
        "'Year of Order Date'"
    );
    assert_eq!(
        objects["header"][0]["properties"]["textSize"]["expr"]["Literal"]["Value"],
        "9D"
    );
    assert_eq!(
        objects["data"][0]["properties"]["mode"]["expr"]["Literal"]["Value"],
        "'Dropdown'"
    );

    let buttons: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "s2",
        "intent": "slicer",
        "title": "Metric",
        "geometry": {"x": 0.0, "y": 0.0, "width": 300.0, "height": 120.0, "z_index": 0},
        "properties": {
            "display_style": {"slicer_style": "buttons", "selection_mode": "single"}
        }
    }))
    .unwrap();
    let sel = json!({"selection": true, "filter": {"Version": 2}});
    let (btn_doc, _) =
        render_visual_json(&page, &buttons, &[col("filter_target", "Metric")], &[sel]).unwrap();
    let btn_obj = &btn_doc["visual"]["objects"];
    assert_eq!(
        btn_obj["data"][0]["properties"]["mode"]["expr"]["Literal"]["Value"],
        "'Basic'"
    );
    assert_eq!(
        btn_obj["general"][0]["properties"]["orientation"]["expr"]["Literal"]["Value"],
        "1D"
    );
    assert_eq!(
        btn_obj["general"][0]["properties"]["filter"]["filter"]["Version"],
        2
    );
    assert_eq!(
        btn_obj["selection"][0]["properties"]["strictSingleSelect"]["expr"]["Literal"]["Value"],
        "true"
    );
    let (open_doc, _) =
        render_visual_json(&page, &buttons, &[col("filter_target", "Metric")], &[]).unwrap();
    let open_selection = &open_doc["visual"]["objects"]["selection"][0]["properties"];
    assert_eq!(
        open_selection["singleSelect"]["expr"]["Literal"]["Value"],
        "true"
    );
    assert!(open_selection.get("strictSingleSelect").is_none());
}

#[test]
fn short_cards_shrink_callout_font_to_fit() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let short_card: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "c1",
        "intent": "kpi_card",
        "title": "Furniture",
        "geometry": {"x": 8.0, "y": 152.0, "width": 462.0, "height": 62.0, "z_index": 0}
    }))
    .unwrap();
    let (doc, _) = render_visual_json(&page, &short_card, &[meas("value", "Sales")], &[]).unwrap();
    assert_eq!(doc["visual"]["visualType"], "card");
    assert_eq!(
        doc["visual"]["objects"]["labels"][0]["properties"]["fontSize"]["expr"]["Literal"]["Value"],
        "17D"
    );

    let tall_card: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "c2",
        "intent": "kpi_card",
        "title": "Total",
        "geometry": {"x": 0.0, "y": 0.0, "width": 500.0, "height": 220.0, "z_index": 0}
    }))
    .unwrap();
    let (tall_doc, _) =
        render_visual_json(&page, &tall_card, &[meas("value", "Sales")], &[]).unwrap();
    assert!(tall_doc["visual"]["objects"].get("labels").is_none());
}

#[test]
fn containers_locationless_maps_and_valueless_charts_degrade_to_notes() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "p", "name": "Sales"})).unwrap();
    let container: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "g1",
        "intent": "container",
        "title": "Panel"
    }))
    .unwrap();
    let (cdoc, cnotes) = render_visual_json(&page, &container, &[], &[]).unwrap();
    assert_eq!(cdoc["visual"]["visualType"], "textbox");
    assert!(!cnotes.is_empty());
    assert!(
        cdoc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][0]
            ["value"]
            .as_str()
            .unwrap()
            .contains("container has no exported visuals")
    );

    let bad_map: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "m1",
        "intent": "map",
        "title": "5. # of Customers by Location"
    }))
    .unwrap();
    let (mdoc, mnotes) =
        render_visual_json(&page, &bad_map, &[meas("label", "Count In Set")], &[]).unwrap();
    assert_eq!(mdoc["visual"]["visualType"], "textbox");
    assert!(!mnotes.is_empty());
    assert!(
        mdoc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][0]
            ["value"]
            .as_str()
            .unwrap()
            .contains("no location field")
    );

    let good_map: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "m2",
        "intent": "map",
        "title": "Sales by State"
    }))
    .unwrap();
    let (gdoc, _) = render_visual_json(
        &page,
        &good_map,
        &[col("label", "State"), meas("color", "Sales")],
        &[],
    )
    .unwrap();
    assert_eq!(gdoc["visual"]["visualType"], "azureMap");

    let empty_line: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "l1",
        "intent": "line",
        "title": "Running Sum"
    }))
    .unwrap();
    let (ldoc, _) = render_visual_json(&page, &empty_line, &[col("x_axis", "Month")], &[]).unwrap();
    assert_eq!(ldoc["visual"]["visualType"], "textbox");
    assert!(
        ldoc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"][0]
            ["value"]
            .as_str()
            .unwrap()
            .contains("no value field")
    );
}

#[test]
fn styling_borders_backgrounds_rich_text_shapes_legend_colors_floating_and_page() {
    let page: PagePresentation = serde_json::from_value(json!({
        "page_id": "p",
        "name": "Styled",
        "width": 1280.0,
        "height": 720.0,
        "theme": {"background_color": "#F3F4F6"},
        "properties": {"outspace_color": "#111827"},
        "visuals": [{
            "visual_id": "overflow",
            "intent": "text_box",
            "title": "Edge",
            "geometry": {"x": 940.0, "y": 564.0, "width": 452.0, "height": 228.0, "z_index": 0}
        }]
    }))
    .unwrap();
    let pdoc = render_page_json(&page, "pid", &[], &[]).unwrap();
    assert_eq!(pdoc["width"], 1392);
    assert_eq!(pdoc["height"], 792);
    assert_eq!(
        pdoc["objects"]["background"][0]["properties"]["color"]["solid"]["color"]["expr"]["Literal"]
            ["Value"],
        "'#F3F4F6'"
    );
    assert_eq!(
        pdoc["objects"]["outspace"][0]["properties"]["color"]["solid"]["color"]["expr"]["Literal"]
            ["Value"],
        "'#111827'"
    );

    let rich_box: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "t1",
        "intent": "text_box",
        "geometry": {"x": 8.0, "y": 8.0, "width": 600.0, "height": 56.0, "z_index": 2, "layout_mode": "floating", "padding": [4.0, 8.0, 4.0, 8.0]},
        "style": {"background_color": "#DFEDEB", "border_color": "#4E79A7", "border_width_px": 1.0, "border_radius_px": 4.0, "shadow_enabled": true},
        "properties": {
            "paragraphs": [{
                "align": "center",
                "runs": [
                    {"text": "Superstore ", "bold": true, "color": "#111827", "font_size_pt": 15.0},
                    {"text": "Dashboard", "italic": true, "underline": true, "color": "#4E79A7", "url": "https://example.org"}
                ]
            }]
        }
    }))
    .unwrap();
    let (tdoc, _) = render_visual_json(&page, &rich_box, &[], &[]).unwrap();
    assert_eq!(tdoc["position"]["z"], 10_002);
    let vc = &tdoc["visual"]["visualContainerObjects"];
    assert_eq!(
        vc["background"][0]["properties"]["color"]["solid"]["color"]["expr"]["Literal"]["Value"],
        "'#DFEDEB'"
    );
    assert_eq!(
        vc["border"][0]["properties"]["color"]["solid"]["color"]["expr"]["Literal"]["Value"],
        "'#4E79A7'"
    );
    assert_eq!(
        vc["border"][0]["properties"]["width"]["expr"]["Literal"]["Value"],
        "1D"
    );
    assert_eq!(
        vc["border"][0]["properties"]["radius"]["expr"]["Literal"]["Value"],
        "4D"
    );
    assert_eq!(
        vc["dropShadow"][0]["properties"]["show"]["expr"]["Literal"]["Value"],
        "true"
    );
    assert_eq!(
        vc["padding"][0]["properties"]["left"]["expr"]["Literal"]["Value"],
        "8D"
    );
    assert_eq!(
        vc["general"][0]["properties"]["keepLayerOrder"]["expr"]["Literal"]["Value"],
        "true"
    );
    let para = &tdoc["visual"]["objects"]["general"][0]["properties"]["paragraphs"][0];
    assert_eq!(para["horizontalTextAlignment"], "center");
    assert_eq!(para["textRuns"][0]["textStyle"]["fontWeight"], "bold");
    assert_eq!(para["textRuns"][0]["textStyle"]["fontSize"], "15pt");
    assert_eq!(para["textRuns"][1]["textStyle"]["fontStyle"], "italic");
    assert_eq!(
        para["textRuns"][1]["textStyle"]["textDecoration"],
        "underline"
    );
    assert_eq!(para["textRuns"][1]["url"], "https://example.org");

    let chart: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "ch1",
        "intent": "column",
        "title": "Sales by Region",
        "subtitle": "USD",
        "properties": {
            "display_style": {"text_color": "#222222", "text_align": "center", "font_size_pt": 12.0, "bold": true, "show_data_labels": true},
            "legend": {"show": true, "position": "bottom_center", "show_title": false},
            "axes": {"category": {"title": "Region"}, "value": {"title": "Sales", "start": 0.0, "end": 100.0}},
            "series_colors": {"East": "#1B9E77"},
            "reference_lines": [{"value": 50.0, "label": "Target", "color": "#D95F02", "style": "dashed", "show_label": true}]
        }
    }))
    .unwrap();
    let (cdoc, _) = render_visual_json(
        &page,
        &chart,
        &[
            col("x_axis", "Month"),
            col("series", "Region"),
            meas("y_axis", "Sales"),
        ],
        &[],
    )
    .unwrap();
    let cobj = &cdoc["visual"]["objects"];
    assert_eq!(
        cobj["legend"][0]["properties"]["position"]["expr"]["Literal"]["Value"],
        "'BottomCenter'"
    );
    assert_eq!(
        cobj["categoryAxis"][0]["properties"]["titleText"]["expr"]["Literal"]["Value"],
        "'Region'"
    );
    assert_eq!(
        cobj["valueAxis"][0]["properties"]["end"]["expr"]["Literal"]["Value"],
        "100D"
    );
    assert_eq!(
        cobj["dataPoint"][0]["properties"]["fill"]["solid"]["color"]["expr"]["Literal"]["Value"],
        "'#1B9E77'"
    );
    assert_eq!(
        cobj["y1AxisReferenceLine"][0]["properties"]["style"]["expr"]["Literal"]["Value"],
        "'dashed'"
    );
    assert_eq!(
        cdoc["visual"]["visualContainerObjects"]["subTitle"][0]["properties"]["text"]["expr"]["Literal"]
            ["Value"],
        "'USD'"
    );

    let shape: VisualPresentation = serde_json::from_value(json!({
        "visual_id": "sh1",
        "intent": "shape",
        "properties": {
            "shape": {"form": "rounded_rectangle", "fill": "#DFEDEB", "fill_opacity": 0.5, "stroke": "#4E79A7", "stroke_width": 2.0, "rotation": 45.0, "text": "Header"}
        }
    }))
    .unwrap();
    let (sdoc, _) = render_visual_json(&page, &shape, &[], &[]).unwrap();
    let sobj = &sdoc["visual"]["objects"];
    assert_eq!(
        sobj["shape"][0]["properties"]["tileShape"]["expr"]["Literal"]["Value"],
        "'rectangleRounded'"
    );
    for part in ["fill", "outline", "text"] {
        assert_eq!(
            sobj[part][0],
            json!({"properties": {"show": {"expr": {"Literal": {"Value": "true"}}}}}),
            "{part}"
        );
        assert_eq!(
            sobj[part][1]["selector"],
            json!({"id": "default"}),
            "{part}"
        );
        assert!(sobj[part][1]["properties"].get("show").is_none(), "{part}");
    }
    assert_eq!(
        sobj["fill"][1]["properties"]["transparency"]["expr"]["Literal"]["Value"],
        "50D"
    );
    assert_eq!(
        sobj["outline"][1]["properties"]["weight"]["expr"]["Literal"]["Value"],
        "2D"
    );
    assert_eq!(
        sobj["rotation"][0]["properties"]["shapeAngle"]["expr"]["Literal"]["Value"],
        "45L"
    );
    assert_eq!(
        sobj["text"][1]["properties"]["text"]["expr"]["Literal"]["Value"],
        "'Header'"
    );
}

#[test]
fn reversed_axes_and_step_lines_use_the_native_properties() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "Overview", "name": "Overview"})).unwrap();
    let bindings = [
        col("x_axis", "Month"),
        meas("y_axis", "Sales"),
        meas("comparison_metric", "Profit"),
    ];
    let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
    let both = json!({"axes": {"category": {"reversed": true}, "value": {"reversed": true}}});
    let step = |place: &str| json!({"line_type": format!("step_{place}")});
    for (intent, properties, category, value, place) in [
        ("column", both.clone(), true, true, None),
        ("line", both.clone(), true, true, None),
        ("waterfall", both, false, true, None),
        (
            "column",
            json!({"axes": {"value": {"reversed": false}}}),
            false,
            false,
            None,
        ),
        (
            "combo",
            json!({"axes": {"value": {"reversed": true}}}),
            false,
            true,
            None,
        ),
        ("line", step("after"), false, false, Some("'after'")),
        (
            "stacked_area",
            step("center"),
            false,
            false,
            Some("'center'"),
        ),
        ("combo", step("before"), false, false, Some("'before'")),
        ("column", step("after"), false, false, None),
        ("line", step("other"), false, false, None),
    ] {
        let visual: VisualPresentation = serde_json::from_value(
            json!({"visual_id": "v", "intent": intent, "properties": properties}),
        )
        .unwrap();
        let count = if intent == "combo" { 3 } else { 2 };
        let (document, _) = render_visual_json(&page, &visual, &bindings[..count], &[]).unwrap();
        let objects = &document["visual"]["objects"];
        for (object, is_inverted) in [("categoryAxis", category), ("valueAxis", value)] {
            let found = &objects[object][0]["properties"]["invertAxis"];
            let expected = if is_inverted {
                literal("true")
            } else {
                Value::Null
            };
            assert_eq!(*found, expected, "{intent} {object} {properties}");
        }
        let lines = &objects["lineStyles"][0]["properties"];
        let (kind, place) = place.map_or((Value::Null, Value::Null), |place| {
            (literal("'step'"), literal(place))
        });
        assert_eq!(lines["lineChartType"], kind, "{intent} {properties}");
        assert_eq!(lines["interpolationStep"], place, "{intent} {properties}");
    }
}

#[test]
fn reference_lines_use_the_native_analytics_cards() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "Overview", "name": "Overview"})).unwrap();
    let average = json!({"compute": "average", "measure": "measure:Sales", "axis_measure": "measure:Sales", "axis": "value",
        "scope": "table", "show_label": true, "label": "Avg:\u{a0}<Value>"});
    let with = |name: &str, value: Value| {
        let mut line = average.clone();
        line[name] = value;
        line
    };
    let fixed =
        |axis: &str| json!({"compute": "constant", "value": 5.0, "axis": axis, "scope": "table"});
    let simple = vec![col("x_axis", "Month"), meas("y_axis", "Sales")];
    let split = vec![
        col("x_axis", "Month"),
        col("series", "Region"),
        meas("y_axis", "Sales"),
    ];
    let paired = vec![
        col("x_axis", "Month"),
        meas("y_axis", "Sales"),
        meas("comparison_metric", "Profit"),
    ];
    let points = vec![
        meas("x_axis", "Sales"),
        meas("y_axis", "Profit"),
        col("detail", "Region"),
    ];
    for (intent, bindings, line, card) in [
        ("column", &simple, average.clone(), Some("referenceLine")),
        ("column", &simple, with("native", json!(true)), None),
        ("column", &simple, with("style", json!("none")), None),
        ("column", &simple, with("scope", json!("pane")), None),
        ("column", &simple, with("compute", json!("sum")), None),
        ("column", &split, average.clone(), None),
        (
            "column",
            &simple,
            fixed("value"),
            Some("y1AxisReferenceLine"),
        ),
        ("column", &simple, fixed("second"), None),
        (
            "combo",
            &paired,
            fixed("second"),
            Some("y2AxisReferenceLine"),
        ),
        ("scatter", &points, fixed("x"), Some("xAxisReferenceLine")),
    ] {
        let visual: VisualPresentation = serde_json::from_value(
            json!({"visual_id": "v", "intent": intent, "properties": {"reference_lines": [line]}}),
        )
        .unwrap();
        let (document, _) = render_visual_json(&page, &visual, bindings, &[]).unwrap();
        let objects = &document["visual"]["objects"];
        for name in [
            "referenceLine",
            "xAxisReferenceLine",
            "y1AxisReferenceLine",
            "y2AxisReferenceLine",
        ] {
            assert_eq!(
                objects[name].is_array(),
                card == Some(name),
                "{intent} {name} {line}"
            );
        }
        if card == Some("referenceLine") {
            let measure =
                &document["visual"]["query"]["queryState"]["Y"]["projections"][0]["queryRef"];
            let drawn = &objects["referenceLine"][0];
            assert_eq!(drawn["selector"], json!({"metadata": measure, "id": "0"}));
            assert_eq!(
                drawn["properties"]["value"]["expr"]["Aggregation"],
                json!({"Expression": {"SelectRef": {"ExpressionName": measure}}, "Function": 1})
            );
            for (name, value) in [
                ("displayName", "'Avg'"),
                ("dataLabelText", "'ValueAndName'"),
                ("style", "'solid'"),
            ] {
                assert_eq!(drawn["properties"][name]["expr"]["Literal"]["Value"], value);
            }
        }
    }
}

#[test]
fn a_field_is_written_once_in_each_bucket() {
    let page: PagePresentation =
        serde_json::from_value(json!({"page_id": "Overview", "name": "Overview"})).unwrap();
    let category = |intent: &str, bindings: &[ResolvedBinding]| {
        let visual: VisualPresentation =
            serde_json::from_value(json!({"visual_id": "v", "intent": intent})).unwrap();
        let (document, _) = render_visual_json(&page, &visual, bindings, &[]).unwrap();
        document["visual"]["query"]["queryState"]["Category"]["projections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|projection| projection["nativeQueryRef"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let slices = [
        col("color", "Branch"),
        col("label", "Branch"),
        meas("value", "Sales"),
    ];
    assert_eq!(category("pie", &slices), ["Branch"]);
    let points = [
        meas("x_axis", "Days"),
        meas("y_axis", "Place"),
        col("row", "Type"),
        col("color", "Type"),
        col("detail", "Doctor"),
    ];
    assert_eq!(category("scatter", &points), ["Doctor"]);
}

#[test]
fn a_scatter_of_two_columns_keeps_its_detail_as_a_series() {
    let page = serde_json::from_value(json!({"page_id":"p","name":"Overview"})).unwrap();
    let visual = serde_json::from_value(json!({"visual_id":"v","intent":"scatter"})).unwrap();
    let mut bindings = vec![
        col("x_axis", "Left"),
        col("y_axis", "Top"),
        col("detail", "Floor"),
        meas("size", "Patients"),
    ];
    let mut render = |added: Option<ResolvedBinding>| {
        bindings.extend(added);
        let (document, notes) = render_visual_json(&page, &visual, &bindings, &[]).unwrap();
        let state = &document["visual"]["query"]["queryState"];
        assert!(state["Category"].is_null());
        let series = state["Series"]["projections"].as_array().unwrap();
        assert_eq!(series.len(), 1);
        (series[0]["nativeQueryRef"].clone(), notes.len())
    };
    assert_eq!(render(None), (json!("Floor"), 0));
    assert_eq!(render(Some(col("color", "Ward"))), (json!("Ward"), 1));
}

#[test]
fn line_reports_when_detail_is_aggregated() {
    let page = serde_json::from_value(json!({"page_id":"p","name":"Overview"})).unwrap();
    let visual = serde_json::from_value(json!({"visual_id":"v","intent":"line"})).unwrap();
    let mut bindings = vec![
        col("x_axis", "Month"),
        meas("y_axis", "Sales"),
        col("color", "Region"),
        col("detail", "Customer"),
    ];
    let (doc, notes) = render_visual_json(&page, &visual, &bindings, &[]).unwrap();
    assert_eq!(doc["visual"]["visualType"], "lineChart");
    assert!(
        notes
            .iter()
            .any(|note| note.contains("Customer") && note.contains("Series"))
    );
    bindings[3] = col("detail", "Region");
    assert!(
        render_visual_json(&page, &visual, &bindings, &[])
            .unwrap()
            .1
            .is_empty()
    );
}
