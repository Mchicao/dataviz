use pbip_exporter::dax::expression_to_dax;
use pbip_exporter::model::{PagePresentation, VisualPresentation, py_repr_str};
use pbip_exporter::pbir::{ResolvedBinding, render_pages_json, render_visual_json};
use serde_json::json;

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
        ("avg", 1, "Average"),
        ("count", 2, "Count"),
        ("min", 3, "Min"),
        ("max", 4, "Max"),
        ("median", 0, "Sum"),
    ] {
        let binding = ResolvedBinding {
            role: "y_axis".into(),
            kind: "aggregation".into(),
            table: "Sales".into(),
            name: "Amount".into(),
            display_name: "Total".into(),
            aggregation: Some(aggregation.into()),
        };
        let (doc, _) = render_visual_json(&page, &visual, &[binding], &[]).unwrap();
        let p = &doc["visual"]["query"]["queryState"]["Y"]["projections"][0];
        assert_eq!(p["field"]["Aggregation"]["Function"], function);
        assert_eq!(p["queryRef"], format!("{name}(Sales.Amount)"));
        assert_eq!(p["nativeQueryRef"], "Amount");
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
        aggregation: None,
    }
}

fn meas(role: &str, name: &str) -> ResolvedBinding {
    ResolvedBinding {
        role: role.into(),
        kind: "measure".into(),
        table: "Sales".into(),
        name: name.into(),
        display_name: name.into(),
        aggregation: None,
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
        ("image", vec![], "image", true, vec![]),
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
        ("container", vec![], "group", false, vec![]),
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
