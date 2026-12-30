use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};

fn exported(origin: &str, intent: &str, bindings: &[(&str, &str)], properties: Value) -> Value {
    let total = |name: &str, column: &str| {
        json!({"name": name, "entity": "T", "data_type": "decimal", "expression": {
            "kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": column}]}})
    };
    let mut priced = total("Price", "Amount");
    priced["format_string"] = json!("$#,##0");
    let mut short = total("Short", "Amount");
    short["format_string"] = json!("$#,##0,\"K\"");
    let mut large = total("Large", "Amount");
    large["format_string"] = json!("$#,##0,,\"M\"");
    let month = json!({"kind": "field_ref", "name": "When (month)"});
    let mut shared = total("Shared", "Amount");
    shared["expression"] = json!({"kind": "lod", "name": "exclude", "children": [
        shared["expression"], month]});
    let mut running = total("Running", "Amount");
    running["expression"] = json!({"kind": "window", "name": "lookup", "op": "along:1", "children": [
        {"kind": "window", "name": "lookup", "op": "sum:*:0", "children": [running["expression"]]},
        month]});
    let bound: Vec<Value> = bindings
        .iter()
        .map(|(role, field)| json!({"binding_id": format!("v::{role}_0"), "field_name": field, "role": role}))
        .collect();
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "Item", "data_type": "string"},
                {"name": "When", "data_type": "date"},
                {"name": "When (month)", "data_type": "integer", "expression": {
                    "kind": "func", "name": "month", "children": [{"kind": "field_ref", "name": "When"}]}},
                {"name": "Amount", "data_type": "decimal"},
                {"name": "Profit", "data_type": "decimal"},
            ]}],
            "metrics": [
                total("Sales", "Amount"), total("Gain", "Profit"), priced, short, large, shared, running],
        },
        "datasets": {"T": {"name": "T", "columns": ["Item", "When", "Amount", "Profit"],
            "rows": [["a", "2024-01-01", 5.0, -1.5], ["b", "2024-02-01", 7.5, 2.5]]}},
        "presentation": {"schema_version": "1.0.0", "metadata": {"origin": origin}, "pages": [{
            "page_id": "p", "name": "Page",
            "visuals": [{"visual_id": "v", "intent": intent, "bindings": bound, "properties": properties}],
        }]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    output["project"].clone()
}

fn told(project: &Value, category: &str) -> bool {
    let notes = project["approximations"].as_array().unwrap();
    notes.iter().any(|note| note["category"] == category)
}

fn written(project: &Value) -> Value {
    let files = project["files"].as_array().unwrap();
    let file = files
        .iter()
        .find(|file| {
            file["relative_path"]
                .as_str()
                .unwrap()
                .ends_with("/visual.json")
        })
        .unwrap();
    let visual: Value = serde_json::from_str(file["content"].as_str().unwrap()).unwrap();
    visual["visual"].clone()
}

fn literal(project: &Value, object: &str, property: &str) -> Value {
    written(project)["objects"][object][0]["properties"][property]["expr"]["Literal"]["Value"]
        .clone()
}

#[test]
fn lines_from_tableau_start_at_zero_without_hiding_values() {
    let sales = [("x_axis", "Item"), ("y_axis", "Sales")];
    let gain = [("x_axis", "Item"), ("y_axis", "Gain")];
    let open = json!({"axis_ranges": {"y_axis": {"include_zero": false}}});
    let fixed = json!({"axis_ranges": {"y_axis": {"start": -10.0, "end": 20.0}}});
    for (origin, intent, bindings, properties, start, is_told) in [
        ("tableau", "line", &sales, json!({}), json!("0D"), false),
        ("power_bi", "line", &sales, json!({}), Value::Null, false),
        ("tableau", "column", &sales, json!({}), Value::Null, false),
        ("tableau", "line", &sales, open, Value::Null, false),
        ("tableau", "line", &gain, json!({}), Value::Null, true),
        ("tableau", "line", &gain, fixed, json!("-10D"), false),
    ] {
        let project = exported(origin, intent, bindings, properties);
        assert_eq!(
            literal(&project, "valueAxis", "start"),
            start,
            "{origin} {intent} {bindings:?}"
        );
        assert_eq!(told(&project, "axis_start"), is_told, "{origin} {intent}");
    }
}

#[test]
fn labels_with_a_format_are_not_shortened() {
    let shown = json!({"display_style": {"show_data_labels": true}});
    let hidden = json!({"display_style": {"show_data_labels": false}});
    for (origin, value, properties, units) in [
        ("tableau", "Price", &shown, json!("1D")),
        ("tableau", "Sales", &shown, Value::Null),
        ("tableau", "Price", &hidden, Value::Null),
        ("power_bi", "Price", &shown, Value::Null),
    ] {
        let bindings = [("x_axis", "Item"), ("y_axis", value)];
        let project = exported(origin, "line", &bindings, properties.clone());
        let found = literal(&project, "labels", "labelDisplayUnits");
        assert_eq!(found, units, "{origin} {value} {properties}");
    }
    let bindings = [("x_axis", "Item"), ("y_axis", "Price"), ("label", "Price")];
    let project = exported("tableau", "line", &bindings, json!({}));
    assert_eq!(literal(&project, "labels", "labelDisplayUnits"), "1D");
}

#[test]
fn an_axis_shortened_by_its_format_is_not_shortened_again() {
    for (value, units, decimals) in [
        ("Short", json!("1D"), Value::Null),
        ("Large", json!("1D"), json!("1L")),
        ("Price", Value::Null, Value::Null),
    ] {
        for (intent, role, object, names) in [
            (
                "line",
                "y_axis",
                "valueAxis",
                ["labelDisplayUnits", "labelPrecision"],
            ),
            (
                "combo",
                "comparison_metric",
                "valueAxis",
                ["secLabelDisplayUnits", "secLabelPrecision"],
            ),
            (
                "line",
                "comparison_metric",
                "y2Axis",
                ["secLabelDisplayUnits", "secLabelPrecision"],
            ),
        ] {
            let mut bindings = vec![("x_axis", "Item"), (role, value)];
            if role != "y_axis" {
                bindings.insert(1, ("y_axis", "Sales"));
            }
            let project = exported("tableau", intent, &bindings, json!({}));
            let found = names.map(|name| literal(&project, object, name));
            assert_eq!(found, [units.clone(), decimals.clone()], "{value} {intent}");
        }
    }
}

#[test]
fn the_number_format_of_an_axis_is_kept_or_told() {
    let labels = json!({"show_data_labels": true});
    let millions = "$#,##0.00,,\"M\"";
    for (value, format, style, units, decimals, own, is_told) in [
        (
            "Price",
            millions,
            json!({}),
            json!("1000000D"),
            json!("2L"),
            Value::Null,
            false,
        ),
        (
            "Sales",
            "0.0%",
            json!({}),
            json!("1D"),
            json!("1L"),
            json!("0.0%"),
            false,
        ),
        (
            "Sales",
            "0.0%",
            labels,
            Value::Null,
            Value::Null,
            Value::Null,
            true,
        ),
        (
            "Price",
            "0.0%",
            json!({}),
            Value::Null,
            Value::Null,
            Value::Null,
            true,
        ),
        (
            "Price",
            "",
            json!({}),
            Value::Null,
            Value::Null,
            Value::Null,
            true,
        ),
    ] {
        let properties =
            json!({"axis_ranges": {"y_axis": {"format": format}}, "display_style": style});
        let bindings = [("x_axis", "Item"), ("y_axis", value)];
        let project = exported("tableau", "column", &bindings, properties);
        assert_eq!(
            literal(&project, "valueAxis", "labelDisplayUnits"),
            units,
            "{value} {format}"
        );
        assert_eq!(
            literal(&project, "valueAxis", "labelPrecision"),
            decimals,
            "{value} {format}"
        );
        let shown = &written(&project)["query"]["queryState"]["Y"]["projections"][0];
        assert_eq!(shown["format"], own, "{value} {format}");
        assert_eq!(told(&project, "axis_format"), is_told, "{value} {format}");
    }
}

#[test]
fn missing_value_settings_are_reported_only_for_bound_axes() {
    for (role, warned) in [("y_axis", true), ("y_axis_2", false)] {
        let properties = json!({"axis_ranges": {role: {"missing": "zero"}}});
        let bindings = [("x_axis", "Item"), ("y_axis", "Sales")];
        let project = exported("tableau", "line", &bindings, properties);
        assert_eq!(told(&project, "missing_values"), warned);
    }
}

#[test]
fn an_average_without_a_format_is_labelled_with_three_decimals() {
    let line = |compute: &str| {
        json!({"reference_lines": [{"compute": compute, "axis": "value",
        "scope": "table", "show_label": true, "measure": "measure:v", "axis_measure": "measure:v"}]})
    };
    for (value, compute, decimals) in [
        ("Sales", "average", json!("3L")),
        ("Sales", "max", Value::Null),
        ("Price", "average", Value::Null),
    ] {
        let bindings = [("x_axis", "Item"), ("y_axis", value)];
        let project = exported("tableau", "column", &bindings, line(compute));
        let found = literal(&project, "referenceLine", "dataLabelDecimalPoints");
        assert_eq!(found, decimals, "{value} {compute}");
        assert_eq!(literal(&project, "referenceLine", "show"), "true");
    }
}

#[test]
fn a_constant_line_below_zero_stays_in_sight() {
    let bindings = [("x_axis", "Item"), ("y_axis", "Sales")];
    for (value, start) in [(-5.0, "-5D"), (3.0, "0D")] {
        let lines = json!({"reference_lines": [
            {"compute": "constant", "value": value, "axis": "value", "axis_measure": "measure:Sales"}]});
        let project = exported("tableau", "line", &bindings, lines);
        assert_eq!(literal(&project, "valueAxis", "start"), start);
    }
}

#[test]
fn months_are_shown_by_name_in_the_order_of_the_calendar() {
    let when = |project: &Value| {
        let shown = &written(project)["query"]["queryState"]["Category"]["projections"][0];
        (
            shown["field"]["Column"]["Property"].clone(),
            shown["displayName"].clone(),
        )
    };
    for value in ["Sales", "Running"] {
        let months = [("x_axis", "When (month)"), ("y_axis", value)];
        let project = exported("tableau", "line", &months, json!({}));
        assert!(!told(&project, "month_names"), "{value}");
        assert_eq!(
            when(&project),
            (json!("When (month name)"), json!("When (month)"))
        );
        let axis = literal(&project, "categoryAxis", "axisType");
        assert_eq!(axis, "'Categorical'");
        let files = project["files"].as_array().unwrap();
        let table = files
            .iter()
            .filter_map(|file| file["content"].as_str())
            .find(|text| text.contains("column 'When (month name)'"))
            .unwrap();
        assert!(table.contains("DATE(2000, MONTH('T'[When]), 1)"), "{table}");
        assert!(table.contains("formatString: MMMM"));
        if value == "Running" {
            let measure = table.split("measure 'Running'").nth(1).unwrap();
            assert!(measure.contains("ORDERBY('T'[When (month name)]"));
            assert!(!measure.contains("'T'[When (month)]"));
        }
    }
}

#[test]
fn month_numbers_and_missing_labels_are_told() {
    let months = |value: &'static str| [("x_axis", "When (month)"), ("y_axis", value)];
    let items = [("x_axis", "Item"), ("y_axis", "Sales")];
    let colored = json!({"category_colors": {"1": "#FF0000"}});
    for (value, properties) in [("Shared", json!({})), ("Sales", colored)] {
        let project = exported("tableau", "line", &months(value), properties);
        assert!(told(&project, "month_names"), "{value}");
        assert!(!told(&project, "labels"));
        let shown = &written(&project)["query"]["queryState"]["Category"]["projections"][0];
        assert_eq!(shown["field"]["Column"]["Property"], "When (month)");
    }
    let project = exported("power_bi", "line", &months("Sales"), json!({}));
    assert!(!told(&project, "month_names"));
    let project = exported("tableau", "line", &items, json!({"partial_labels": true}));
    assert!(!told(&project, "month_names"));
    assert!(told(&project, "labels"));
}

#[test]
fn a_line_for_each_row_becomes_small_multiples() {
    let bindings = [
        ("x_axis", "When"),
        ("y_axis", "Item"),
        ("y_axis_2", "Gain"),
        ("y_axis_3", "Sales"),
    ];
    let own = json!({"independent": true, "show": false});
    let look = json!({"row_values": ["y_axis_2"], "axis_ranges": {"y_axis_3": own}});
    for intent in ["line", "column"] {
        let project = exported("tableau", intent, &bindings, look.clone());
        let visual = written(&project);
        let state = &visual["query"]["queryState"];
        let names = |bucket: &str| -> Vec<&str> {
            let shown = state[bucket]["projections"].as_array().unwrap();
            shown
                .iter()
                .map(|item| item["nativeQueryRef"].as_str().unwrap())
                .collect()
        };
        assert_eq!(names("Category"), ["When"]);
        assert_eq!(names("Rows"), ["Item"]);
        assert_eq!(names("Y"), ["Sales"]);
        assert_eq!(names("Tooltips"), ["Gain"]);
        for (object, property, value) in [
            ("smallMultiplesLayout", "rowCount", "2L"),
            ("smallMultiplesLayout", "columnCount", "1L"),
            ("valueAxis", "sharedAxis", "false"),
            ("valueAxis", "scaleToFit", "true"),
            ("valueAxis", "show", "false"),
        ] {
            assert_eq!(literal(&project, object, property), value, "{property}");
        }
        assert!(told(&project, "row_values"));
        assert!(!told(&project, "row_order"));
    }
    let whole = [("x_axis", "When"), ("y_axis", "Sales")];
    let project = exported("tableau", "line", &whole, json!({}));
    assert!(written(&project)["objects"]["smallMultiplesLayout"].is_null());
}
