use super::compile;
use super::tests::{request, tagged};
use serde_json::{Value, json};

fn charted(mark: &str, sheet: &Value) -> Value {
    let mut attrs = sheet.clone();
    attrs["datasources"] = json!(["ds"]);
    let mut input = request(attrs, json!({"type-v2": "worksheet"}), json!({}));
    input["worksheets"][0]["mark"] = json!(mark);
    input["worksheets"][0]["filters"] = json!([]);
    input["model"]["metrics"] = json!([
        {"name": "Sales", "aggregation": "sum", "entity": "ds"},
        {"name": "Goal", "aggregation": "sum", "entity": "ds"},
        {"name": "Fall", "aggregation": "", "entity": "ds"},
        {"name": "Climb", "aggregation": "", "entity": "ds"},
        {"name": "Climbing Share", "aggregation": "", "entity": "ds"},
    ]);
    let fields = input["datasources"][0]["fields"].as_array_mut().unwrap();
    fields.push(json!({"name": "[Order Date]", "attributes": tagged(json!({"datatype": "date"})), "unnamed": []}));
    for name in ["Goal", "City", "Point", "Fall", "Climb", "Climbing Share"] {
        fields.push(
            json!({"name": format!("[{name}]"), "attributes": tagged(json!({})), "unnamed": []}),
        );
    }
    let calculation = |name: &str, formula: &str| {
        json!({
            "name": format!("[{name}]"),
            "attributes": tagged(json!({"formula": formula})),
            "grouped": false,
            "classification": {"supported": true, "reason": ""},
        })
    };
    input["calculations"] = json!([
        calculation("Fall", "-SUM([Sales])"),
        calculation("Climb", "RUNNING_SUM(SUM([Sales]))"),
        calculation(
            "Climbing Share",
            "RUNNING_SUM(SUM([Sales])) / TOTAL(SUM([Sales]))"
        ),
    ]);
    compile(&input).unwrap()["visuals"][0].clone()
}

fn assert_charts(cases: &[(&str, Value, &str, Value)]) {
    for (mark, sheet, kind, roles) in cases {
        let visual = charted(mark, sheet);
        let mut found = visual["kind"].as_str().unwrap().to_owned();
        if let Some(style) = visual["map_style"].as_str() {
            found = format!("{found} {style}");
        }
        assert_eq!(found, *kind, "{mark} {sheet}");
        assert_eq!(visual["data_roles"], *roles, "{mark} {sheet}");
        assert!(visual["query"].is_object(), "{mark} {sheet}");
    }
}

#[test]
fn bars_follow_the_shelf_of_their_measure_and_stack_their_colours() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"]}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"]}),
            "bar",
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"]}),
            "column",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"], "encodings": {"color": ["none:City:nk"]}}),
            "stacked_bar",
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region", "color": "field:City"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"color": ["none:City:nk"]}}),
            "stacked_column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "color": "field:City"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"color": ["none:City:nk"]}, "panes": {"layers": [{"mark": "Bar", "apart": true}]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "color": "field:City"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"color": ["none:Region:nk"]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "color": "field:Region"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "encodings": {"color": ["none:City:nk"]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "y_axis_2": "measure:Goal", "color": "field:City"}),
        ),
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"], "encodings": {"size": ["none:City:nk"], "color": ["none:City:nk"]}}),
            "bar",
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region", "size": "field:City", "color": "field:City"}),
        ),
    ]);
}

#[test]
fn percent_of_total_along_the_colour_is_a_full_stack() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["pcto:sum:Sales:qk"], "encodings": {"color": ["none:City:nk"], "text": ["pcto:sum:Sales:qk"]}, "panes": {"shares": [{"pill": "pcto:sum:Sales:qk", "field": "City"}]}}),
            "percent_stacked_bar",
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region", "color": "field:City"}),
        ),
        (
            "Area",
            json!({"rows": ["pcto:sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"], "encodings": {"color": ["none:City:nk"]}, "panes": {"shares": [{"pill": "pcto:sum:Sales:qk", "field": "City"}]}}),
            "percent_stacked_area",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales", "color": "field:City"}),
        ),
    ]);
}

#[test]
fn automatic_marks_follow_dates_measures_and_headers() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"]}),
            "line",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["yr:Order Date:ok"]}),
            "line",
            json!({"x_axis": "field:Order Date", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["none:Order Date (month start):qk"], "columns": ["sum:Sales:qk"]}),
            "line",
            json!({"y_axis": "measure:Sales", "x_axis": "field:Order Date (month start)"}),
        ),
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["sum:Goal:qk"]}),
            "scatter",
            json!({"x_axis": "measure:Goal", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["none:City:nk"]}),
            "table",
            json!({"x_axis": "field:City", "y_axis": "field:Region"}),
        ),
        (
            "Area",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"], "encodings": {"color": ["none:City:nk"]}}),
            "stacked_area",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales", "color": "field:City"}),
        ),
        (
            "Automatic",
            json!({"rows": ["usr:Sales:ok", "none:Region:nk"]}),
            "table",
            json!({"y_axis": "measure:Sales", "y_axis_2": "field:Region"}),
        ),
    ]);
}

#[test]
fn coloured_grids_are_heat_maps_and_keep_their_text() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["none:City:nk"], "encodings": {"color": ["sum:Sales:qk"]}}),
            "heatmap",
            json!({"column": "field:City", "row": "field:Region", "value": "measure:Sales"}),
        ),
        (
            "Square",
            json!({"rows": ["none:Region:nk"], "columns": ["none:City:nk"], "encodings": {"color": ["sum:Sales:qk"], "text": ["sum:Goal:qk"]}}),
            "heatmap",
            json!({"column": "field:City", "row": "field:Region", "value": "measure:Sales", "label": "measure:Goal"}),
        ),
        (
            "Circle",
            json!({"rows": ["none:Region:nk"], "columns": ["none:City:nk"], "encodings": {"size": ["sum:Sales:qk"]}}),
            "heatmap",
            json!({"column": "field:City", "row": "field:Region", "value": "measure:Sales"}),
        ),
        (
            "Shape",
            json!({"rows": ["none:Region:nk"], "columns": ["none:City:nk"]}),
            "table",
            json!({"x_axis": "field:City", "y_axis": "field:Region"}),
        ),
    ]);
}

#[test]
fn circles_over_one_measure_are_a_circle_view() {
    assert_charts(&[
        (
            "Circle",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"lod": ["none:City:nk"]}}),
            "circle_view",
            json!({"x_axis": "field:Region", "value": "measure:Sales", "detail": "field:City"}),
        ),
        (
            "Shape",
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"], "encodings": {"color": ["none:City:nk"], "size": ["sum:Goal:qk"]}}),
            "circle_view",
            json!({"x_axis": "field:Region", "value": "measure:Sales", "color": "field:City", "size": "measure:Goal"}),
        ),
        (
            "Circle",
            json!({"rows": ["sum:Sales:qk"], "columns": ["sum:Goal:qk"]}),
            "scatter",
            json!({"x_axis": "measure:Goal", "y_axis": "measure:Sales"}),
        ),
    ]);
}

#[test]
fn marks_without_shelves_are_bubbles_words_slices_or_tiles() {
    assert_charts(&[
        (
            "Circle",
            json!({"encodings": {"size": ["sum:Sales:qk"], "color": ["none:Region:nk"], "text": ["none:City:nk"]}}),
            "packed_bubbles",
            json!({"label": "field:City", "size": "measure:Sales", "color": "field:Region"}),
        ),
        (
            "Circle",
            json!({"encodings": {"color": ["sum:Sales:qk"], "lod": ["none:Region:nk"]}}),
            "packed_bubbles",
            json!({"label": "field:Region", "color": "measure:Sales", "detail": "field:Region", "size": "measure:Sales"}),
        ),
        (
            "Text",
            json!({"encodings": {"size": ["sum:Sales:qk"], "text": ["none:City:nk"]}}),
            "word_cloud",
            json!({"value": "measure:Sales", "x_axis": "field:City"}),
        ),
        (
            "Pie",
            json!({"encodings": {"wedge-size": ["sum:Sales:qk"], "color": ["none:Region:nk"]}}),
            "pie",
            json!({"value": "measure:Sales", "color": "field:Region"}),
        ),
        (
            "Automatic",
            json!({"encodings": {"size": ["sum:Sales:qk"], "color": ["none:Region:nk"]}}),
            "treemap",
            json!({"size": "measure:Sales", "color": "field:Region"}),
        ),
    ]);
}

#[test]
fn floating_bars_are_a_schedule_or_a_waterfall() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["none:Order Date (month start):qk"], "encodings": {"size": ["sum:Sales:qk"]}}),
            "gantt",
            json!({"x_axis": "field:Order Date (month start)", "row": "field:Region", "size": "measure:Sales"}),
        ),
        (
            "GanttBar",
            json!({"rows": ["none:Order Date (month start):qk"], "columns": ["none:Region:nk"], "encodings": {"size": ["sum:Sales:qk"]}}),
            "gantt",
            json!({"row": "field:Region", "x_axis": "field:Order Date (month start)", "size": "measure:Sales"}),
        ),
        (
            "GanttBar",
            json!({"rows": ["cum:sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"size": ["usr:Fall:qk"]}}),
            "waterfall",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "GanttBar",
            json!({"rows": ["usr:Climb:qk"], "columns": ["none:Region:nk"], "encodings": {"size": ["usr:Fall:qk"]}}),
            "waterfall",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "GanttBar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"]}),
            "circle_view",
            json!({"x_axis": "field:Region", "value": "measure:Sales"}),
        ),
    ]);
}

#[test]
fn reference_lines_draw_bullets_and_boxes() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"], "encodings": {"lod": ["sum:Goal:qk"]}, "panes": {"layers": [{"mark": "Automatic", "target": "sum:Goal:qk"}]}}),
            "bullet",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "target_metric": "measure:Goal"}),
        ),
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Automatic", "target": "sum:Goal:qk"}]}}),
            "bullet",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "target_metric": "measure:Goal"}),
        ),
        (
            "Circle",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"lod": ["none:City:nk"]}, "panes": {"layers": [{"mark": "Circle", "boxplot": true}]}}),
            "box_plot",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "detail": "field:City"}),
        ),
    ]);
}

#[test]
fn bins_with_a_count_are_a_histogram() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Sales (bin):qk"], "panes": {"bins": ["Sales (bin)"]}}),
            "histogram",
            json!({"x_axis": "field:Sales (bin)", "y_axis": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Sales (bin):qk"], "encodings": {"color": ["none:City:nk"]}, "panes": {"bins": ["Sales (bin)"]}}),
            "stacked_column",
            json!({"x_axis": "field:Sales (bin)", "y_axis": "measure:Sales", "color": "field:City"}),
        ),
    ]);
}

#[test]
fn dual_axes_combine_their_marks() {
    assert_charts(&[
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar"}, {"mark": "Bar", "axis": "sum:Sales:qk"}, {"mark": "Line", "axis": "sum:Goal:qk"}], "dual": true}}),
            "combo",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "comparison_metric": "measure:Goal"}),
        ),
        (
            "Line",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Line"}, {"mark": "Line", "axis": "sum:Sales:qk"}, {"mark": "Bar", "axis": "sum:Goal:qk"}], "dual": true}}),
            "combo",
            json!({"x_axis": "field:Region", "comparison_metric": "measure:Sales", "y_axis": "measure:Goal"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar"}, {"mark": "Bar", "axis": "sum:Sales:qk"}, {"mark": "Circle", "axis": "sum:Sales:qk"}], "dual": true}}),
            "lollipop",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "Line",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"], "panes": {"layers": [{"mark": "Line"}, {"mark": "Line", "axis": "sum:Sales:qk"}, {"mark": "Circle", "axis": "sum:Sales:qk"}], "dual": true}}),
            "line",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "pcto:cum:sum:Sales:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar"}, {"mark": "Bar", "axis": "sum:Sales:qk"}, {"mark": "Line", "axis": "pcto:cum:sum:Sales:qk"}], "dual": true}}),
            "pareto",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "usr:Climbing Share:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar"}, {"mark": "Bar", "axis": "sum:Sales:qk"}, {"mark": "Line", "axis": "usr:Climbing Share:qk"}], "dual": true}}),
            "pareto",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
        (
            "Pie",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Pie"}, {"mark": "Pie", "axis": "sum:Sales:qk", "encodings": {"wedge-size": ["sum:Sales:qk"]}}, {"mark": "Circle", "axis": "sum:Goal:qk"}], "dual": true}, "encodings": {"wedge-size": ["sum:Sales:qk"], "color": ["none:Region:nk"]}}),
            "donut",
            json!({"x_axis": "field:Region", "value": "measure:Sales", "color": "field:Region"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar"}, {"mark": "Bar", "axis": "sum:Sales:qk", "encodings": {"color": ["none:City:nk"]}}, {"mark": "Line", "axis": "sum:Goal:qk"}], "dual": true}, "encodings": {"color": ["none:City:nk"]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "y_axis_2": "measure:Goal", "color": "field:City"}),
        ),
        (
            "Bar",
            json!({"rows": ["sum:Sales:qk", "sum:Goal:qk"], "columns": ["none:Region:nk"], "panes": {"layers": [{"mark": "Bar", "axis": "sum:Sales:qk"}, {"mark": "Line", "axis": "sum:Goal:qk"}]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "y_axis_2": "measure:Goal"}),
        ),
    ]);
}

#[test]
fn listed_measures_stay_on_their_axis() {
    assert_charts(&[
        (
            "Line",
            json!({"rows": ["Multiple Values"], "columns": ["none:Order Date (month start):qk"], "encodings": {"color": [":Measure Names"]}, "measure_values": ["sum:Sales:qk", "sum:Goal:qk"]}),
            "line",
            json!({"x_axis": "field:Order Date (month start)", "y_axis": "measure:Sales", "y_axis_2": "measure:Goal"}),
        ),
        (
            "Automatic",
            json!({"rows": [":Measure Names"], "columns": ["Multiple Values"], "measure_values": ["sum:Sales:qk", "sum:Goal:qk"]}),
            "bar",
            json!({"x_axis": "measure:Sales", "x_axis_2": "measure:Goal"}),
        ),
    ]);
}

#[test]
fn polygons_and_densities_know_whether_they_are_on_a_map() {
    assert_charts(&[
        (
            "Polygon",
            json!({"rows": ["sum:Goal:qk"], "columns": ["sum:Sales:qk"], "encodings": {"lod": ["none:Region:nk"], "path": ["none:Point:ok"], "color": ["none:City:nk"]}}),
            "polygon",
            json!({"x_axis": "measure:Sales", "y_axis": "measure:Goal", "series": "field:Region", "path": "field:Point", "color": "field:City"}),
        ),
        (
            "Polygon",
            json!({"rows": ["Latitude (generated)"], "columns": ["Longitude (generated)"], "encodings": {"lod": ["none:Region:nk"]}}),
            "map",
            json!({"detail": "field:Region"}),
        ),
        (
            "Heatmap",
            json!({"rows": ["sum:Goal:qk"], "columns": ["sum:Sales:qk"], "encodings": {"size": ["avg:Sales:qk"]}}),
            "density",
            json!({"x_axis": "measure:Sales", "y_axis": "measure:Goal", "size": "measure:Sales__avg"}),
        ),
        (
            "Heatmap",
            json!({"rows": ["Latitude (generated)"], "columns": ["Longitude (generated)"], "encodings": {"lod": ["none:Region:nk"]}}),
            "map density",
            json!({"detail": "field:Region"}),
        ),
    ]);
}

#[test]
fn the_pages_shelf_is_played_and_never_added_up() {
    assert_charts(&[
        (
            "Circle",
            json!({"rows": ["sum:Sales:qk"], "columns": ["sum:Goal:qk"], "encodings": {"lod": ["none:Region:nk"], "pages": ["none:Order Date (month start):qk"]}}),
            "scatter",
            json!({"x_axis": "measure:Goal", "y_axis": "measure:Sales", "detail": "field:Region", "play": "field:Order Date (month start)"}),
        ),
        (
            "Shape",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"], "encodings": {"pages": ["none:Order Date (month start):qk"]}}),
            "circle_view",
            json!({"x_axis": "field:Region", "value": "measure:Sales", "play": "field:Order Date (month start)"}),
        ),
        (
            "Circle",
            json!({"rows": ["sum:Sales:qk"], "columns": ["none:Order Date (month start):qk"], "encodings": {"pages": ["none:Order Date (month start):qk"]}}),
            "circle_view",
            json!({"x_axis": "field:Order Date (month start)", "value": "measure:Sales"}),
        ),
    ]);
}

#[test]
fn viz_extensions_keep_their_fields() {
    assert_charts(&[
        (
            "Automatic",
            json!({"unread_pills": ["none:Region:nk", "none:City:nk", "sum:Sales:qk"], "panes": {"layers": [{"mark": "automatic", "extension": "com.example.Sankey"}]}}),
            "sankey",
            json!({"row": "field:Region", "column": "field:City", "value": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"unread_pills": ["none:Region:nk", "none:City:nk", "sum:Sales:qk"], "panes": {"layers": [{"mark": "automatic", "extension": "com.example.sunburst"}]}}),
            "sunburst",
            json!({"row": "field:Region", "row_2": "field:City", "value": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"unread_pills": ["none:Region:nk", "none:City:nk", "sum:Sales:qk"], "panes": {"layers": [{"mark": "automatic", "extension": "com.example.radar"}]}}),
            "radar",
            json!({"x_axis": "field:Region", "series": "field:City", "value": "measure:Sales"}),
        ),
        (
            "Automatic",
            json!({"unread_pills": ["none:Region:nk", "none:City:nk", "sum:Sales:qk"], "panes": {"layers": [{"mark": "automatic", "extension": "com.example.other"}]}}),
            "table",
            json!({"detail": "field:Region", "detail_2": "field:City", "detail_3": "measure:Sales"}),
        ),
    ]);
}

#[test]
fn a_total_bar_keeps_one_line_per_colour() {
    let sheet = |total: &str, is_synchronized: bool| {
        let axis = format!("{total}:Sales:qk");
        json!({
            "rows": [axis, axis],
            "columns": ["none:Order Date (month start):qk"],
            "encodings": {"color": ["none:City:nk"]},
            "panes": {"dual": true, "layers": [
                {"mark": "Bar", "axis": axis},
                {"mark": "Line", "axis": axis, "encodings": {"color": ["none:City:nk"]}},
            ], "synchronized": is_synchronized},
        })
    };
    let visual = charted("Automatic", &sheet("sum", true));
    assert_eq!(visual["kind"], "combo");
    assert_eq!(
        visual["data_roles"],
        json!({"x_axis": "field:Order Date (month start)", "color": "field:City", "y_axis": "measure:Sales", "comparison_metric": "measure:Sales"})
    );
    assert_eq!(visual["query"]["group_by"].as_array().unwrap().len(), 2);
    assert_eq!(visual["query"]["select"].as_array().unwrap().len(), 3);
    for key in ["custom_spec", "stacked", "second_axis"] {
        assert!(visual.get(key).is_none(), "{key}");
    }
    let apart = charted("Automatic", &sheet("sum", false));
    assert_eq!(apart["second_axis"], json!({"show": true}));
    let average = charted("Automatic", &sheet("avg", false));
    assert_eq!(average["kind"], "line");
    assert!(average["data_roles"].get("comparison_metric").is_none());
    assert!(average.get("second_axis").is_none());
}

#[test]
fn joined_circles_say_what_joins_them_and_which_way_they_run() {
    let visual = charted(
        "Circle",
        &json!({"rows":["none:Region:nk"],"columns":["sum:Sales:qk","sum:Sales:qk"],"encodings":{"color":["none:City:nk"],"path":["none:City:nk"]},"panes":{"dual":true,"layers":[{"mark":"Circle","axis":"sum:Sales:qk","encodings":{"color":["none:City:nk"]}},{"mark":"Line","axis":"sum:Sales:qk","encodings":{"path":["none:City:nk"]}}]}}),
    );
    assert_eq!(visual["kind"], "circle_view");
    assert_eq!(visual["horizontal"], true);
    assert_eq!(visual["connect_by"], "field:City");
    let upright = charted(
        "Circle",
        &json!({"rows": ["sum:Sales:qk"], "columns": ["none:Region:nk"]}),
    );
    assert!(upright.get("horizontal").is_none() && upright.get("connect_by").is_none());
}

#[test]
fn points_over_two_axes_are_split_by_their_header() {
    assert_charts(&[(
        "Circle",
        json!({"rows":["none:Region:nk","sum:Sales:qk"],"columns":["sum:Goal:qk"],"encodings":{"lod":["none:City:nk"]}}),
        "scatter",
        json!({"x_axis": "measure:Goal", "row": "field:Region", "y_axis": "measure:Sales", "detail": "field:City"}),
    )]);
}

#[test]
fn layers_of_different_measures_keep_every_mark_in_one_drawing() {
    let color = json!({"color": ["none:City:nk"]});
    let visual = charted(
        "Area",
        &json!({
            "rows": ["sum:Sales:qk", "sum:Goal:qk"],
            "columns": ["none:Order Date (month start):qk"],
            "encodings": color,
            "panes": {"dual": true, "layers": [
                {"mark": "Area", "axis": "sum:Sales:qk", "encodings": color},
                {"mark": "Circle", "axis": "sum:Goal:qk", "encodings": color},
            ]},
        }),
    );
    assert_eq!(visual["kind"], "custom_visual");
    assert_eq!(
        visual["data_roles"],
        json!({
            "x_axis": "field:Order Date (month start)",
            "color": "field:City",
            "y_axis": "measure:Sales",
            "comparison_metric": "measure:Goal",
        })
    );
    assert_eq!(
        visual["custom_spec"],
        json!({"schema_version": "2.0.0", "max_data_points": 2500, "layers": [
            {"mark": "area", "x_role": "x_axis", "y_role": "y_axis", "axis": "left", "color_role": "color"},
            {"mark": "point", "x_role": "x_axis", "y_role": "comparison_metric", "axis": "right", "color_role": "color"},
        ]})
    );
}

#[test]
fn categories_keep_the_order_set_by_hand() {
    let sorted = |channels: Value, column: &str, direction: &str, values: Value| {
        charted(
            "Bar",
            &json!({
                "rows": ["sum:Sales:qk"],
                "columns": ["none:Region:nk"],
                "encodings": channels,
                "sorts": [{"kind": "manual", "column": column, "direction": direction, "values": values}],
            }),
        )
    };
    let values = json!(["\"West\"", "7", "%null%", "%all%"]);
    let visual = sorted(json!({}), "[ds].[none:Region:nk]", "ASC", values);
    let key = &visual["query"]["sort_by"][0]["expression"];
    assert_eq!(key["kind"], "agg");
    let mut rank = &key["children"][0];
    for value in [
        json!(["string", "West"]),
        json!(["integer", "7"]),
        json!(["null", null]),
    ] {
        assert_eq!(rank["kind"], "conditional");
        let test = &rank["children"][0];
        assert_eq!(test["op"], "eq");
        assert_eq!(test["children"][0]["name"], "Region");
        assert_eq!(test["children"][1]["value"], value);
        rank = &rank["children"][2];
    }
    assert_eq!(rank["value"], json!(["integer", "3"]));
    let channels = json!({"color": ["none:City:nk"]});
    let colored = sorted(channels, "[ds].[none:City:nk]", "DESC", json!(["1"]));
    let keys = &colored["query"]["sort_by"];
    assert_eq!(keys[0]["expression"]["name"], "Region");
    assert_eq!(keys[1]["expression"]["kind"], "agg");
    assert_eq!(keys[1]["direction"], "desc");
}

#[test]
fn a_header_with_only_a_sized_measure_is_a_bar_of_its_parts() {
    assert_charts(&[
        (
            "Automatic",
            json!({"rows": ["none:Region:nk"], "encodings": {"size": ["sum:Sales:qk"], "color": ["none:City:nk"]}}),
            "stacked_bar",
            json!({"y_axis": "field:Region", "x_axis": "measure:Sales", "color": "field:City"}),
        ),
        (
            "Automatic",
            json!({"columns": ["none:Region:nk"], "encodings": {"size": ["sum:Sales:qk"]}}),
            "column",
            json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
        ),
    ]);
}

#[test]
fn a_share_of_the_names_against_a_share_of_the_value_is_a_pareto() {
    assert_charts(&[(
        "Bar",
        json!({
            "rows": ["pcto:cum:sum:Sales:qk:1", "sum:Sales:qk"],
            "columns": ["pcto:cum:ctd:Region:qk:1"],
            "encodings": {"lod": ["none:Region:ok"]},
            "panes": {"dual": true, "layers": [
                {"mark": "Bar"},
                {"mark": "Line", "axis": "pcto:cum:sum:Sales:qk:1"},
                {"mark": "Area", "axis": "sum:Sales:qk"},
            ]},
        }),
        "pareto",
        json!({"x_axis": "field:Region", "y_axis": "measure:Sales", "detail": "field:Region"}),
    )]);
}

#[test]
fn layers_split_by_a_header_keep_every_measure() {
    assert_charts(&[(
        "Line",
        json!({
            "rows": ["none:Region:nk", "sum:Sales:qk", "sum:Goal:qk"],
            "columns": ["none:Order Date (month start):qk"],
            "panes": {"dual": true, "layers": [
                {"mark": "Line"},
                {"mark": "Line", "axis": "sum:Sales:qk"},
                {"mark": "Circle", "axis": "sum:Goal:qk"},
            ]},
        }),
        "line",
        json!({
            "x_axis": "field:Order Date (month start)",
            "y_axis": "field:Region",
            "y_axis_2": "measure:Sales",
            "y_axis_3": "measure:Goal",
        }),
    )]);
}

#[test]
fn chosen_measures_keep_their_order_and_lose_only_what_cannot_be_calculated() {
    let both =
        json!({"y_axis": "field:Region", "label": "measure:Goal", "label_2": "measure:Sales"});
    for (values, roles, status, is_shown) in [
        (
            json!([
                "[ds].[sum:Sales:qk]",
                "[ds].[cum:sum:Sales:qk]",
                "[ds].[sum:Goal:qk]"
            ]),
            both.clone(),
            "manual",
            true,
        ),
        (
            json!(["[ds].[sum:Sales:qk]", "[ds].[sum:Goal:qk]"]),
            both,
            "supported",
            true,
        ),
        (
            json!(["[ds].[cum:sum:Sales:qk]"]),
            json!({"y_axis": "field:Region"}),
            "manual",
            false,
        ),
    ] {
        let mut input = request(
            json!({
                "rows": ["none:Region:nk"],
                "columns": [":Measure Names"],
                "encodings": {"text": ["Multiple Values"]},
                "datasources": ["ds"],
                "sorts": [{
                    "kind": "manual",
                    "column": "[ds].[:Measure Names]",
                    "direction": "ASC",
                    "values": ["\"[ds].[sum:Goal:qk]\"", "\"[ds].[sum:Sales:qk]\""],
                }],
            }),
            json!({"type-v2": "worksheet"}),
            json!({"operator": "in", "values": values}),
        );
        input["filters"][0]["name"] = json!("[ds].[:Measure Names]");
        input["model"]["metrics"] = json!([
            {"name": "Sales", "aggregation": "sum", "entity": "ds"},
            {"name": "Goal", "aggregation": "sum", "entity": "ds"},
        ]);
        input["datasources"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "[Goal]", "attributes": tagged(json!({})), "unnamed": []}));
        let output = compile(&input).unwrap();
        assert_eq!(output["visuals"][0]["data_roles"], roles);
        let filter = output["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "filter")
            .unwrap();
        assert_eq!(filter["status"], status);
        assert_eq!(output["visuals"][0]["query"].is_object(), is_shown);
    }
}

#[test]
fn every_visual_has_its_own_name() {
    let mut input = request(
        json!({"rows": ["none:Region:nk"], "datasources": ["ds"]}),
        json!({"type-v2": "worksheet"}),
        json!({}),
    );
    let mut sheet = input["worksheets"][0].clone();
    for name in ["Map", "Map "] {
        sheet["name"] = json!(name);
        input["worksheets"]
            .as_array_mut()
            .unwrap()
            .push(sheet.clone());
        input["dashboards"][0]["zones"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name": name,
                "attributes": tagged(json!({"type-v2": "worksheet", "id": "7"})),
            }));
    }
    let dashboard = input["dashboards"][0]["name"].as_str().unwrap().to_owned();
    let placed = compile(&input).unwrap();
    assert_eq!(placed["visuals"][1]["name"], format!("{dashboard}::Map"));
    assert_eq!(placed["visuals"][2]["name"], format!("{dashboard}::Map::7"));
    input["dashboards"] = json!([]);
    let alone = compile(&input).unwrap();
    assert_eq!(alone["visuals"][1]["name"], "Map");
    assert_eq!(alone["visuals"][2]["name"], "Map::1");
    let page = &alone["presentation_pages"][2];
    assert_eq!(page["page_id"], "Map::1");
    assert_eq!(page["display_name"], "Map ");
    assert_eq!(page["visuals"][0]["visual_id"], "Map::1");
    assert_eq!(alone["interaction_pages"][2]["page_id"], "Map::1");
}

#[test]
fn a_measure_written_without_its_type_is_a_value() {
    assert_charts(&[(
        "Bar",
        json!({"rows": ["Sales"], "columns": ["Region"]}),
        "column",
        json!({"x_axis": "field:Region", "y_axis": "measure:Sales"}),
    )]);
}
