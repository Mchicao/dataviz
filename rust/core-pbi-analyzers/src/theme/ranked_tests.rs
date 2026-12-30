use super::text_style;
use serde_json::{Value, json};

const OUTER: &str = "/properties/expr/expr/Aggregation/Expression/Column/Expression/Subquery/Query";

fn property(kind: &str, source: &str, name: &str) -> Value {
    json!({kind: {"Expression": {"SourceRef": {"Source": source}}, "Property": name}})
}

fn selected(kind: &str, source: &str, name: &str, shown: &str) -> Value {
    let mut item = property(kind, source, name);
    item["Name"] = json!(shown);
    item
}

fn order(direction: u64, measure: &str) -> Value {
    json!([{"Direction": direction, "Expression": property("Measure", "s", measure)}])
}

fn dynamic_run(id: &str) -> Value {
    json!({"value": {"propertyIdentifier": {"objectName": "values", "propertyName": "expr"},
        "selector": {"id": id}}})
}

fn entry(id: &str, query: Value, shown: &str) -> Value {
    json!({"properties": {"expr": {"expr": {"Aggregation": {"Expression": {"Column": {
        "Expression": {"Subquery": {"Query": query}}, "Property": shown}}, "Function": 3},
        "Annotations": {}}}}, "selector": {"id": id}})
}

fn ranked_entry(id: &str, select: Value, shown: &str) -> Value {
    let inner = json!({"Version": 2,
        "From": [{"Name": "s", "Entity": "Sales", "Type": 0}, {"Name": "p", "Entity": "People", "Type": 0}],
        "Select": [selected("Column", "p", "Id", "People.Id")],
        "OrderBy": order(2, "Win Rate"), "Top": 1});
    let query = json!({"Version": 2,
        "From": [{"Name": "p", "Entity": "People", "Type": 0}, {"Name": "s", "Entity": "Sales", "Type": 0},
            {"Name": "subquery", "Expression": {"Subquery": {"Query": inner}}, "Type": 2}],
        "Select": select,
        "Where": [{"Condition": {"In": {"Expressions": [property("Column", "p", "Id")],
            "Table": {"SourceRef": {"Source": "subquery"}}}}}],
        "OrderBy": order(2, "Win Rate")});
    entry(id, query, shown)
}

fn text_box() -> Value {
    let plain = json!({"Version": 2, "From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
        "Select": [selected("Measure", "s", "Total", "Sales.Total")]});
    let conditional =
        json!({"properties": {"expr": {"expr": {"Transform": {}}}}, "selector": {"id": "Case"}});
    let mut rate = ranked_entry(
        "Value3",
        json!([selected("Measure", "s", "Win Rate", "Sales.Win Rate")]),
        "Sales.Win Rate",
    );
    rate["properties"]["formatString"] = json!({"expr": {"Literal": {"Value": "'0.0%'"}}});
    let name = ranked_entry(
        "Value",
        json!([
            selected("Column", "p", "Team", "People.Team"),
            selected("Column", "p", "Name", "People.Name"),
            selected("Measure", "s", "Goal", "Sales.Goal")
        ]),
        "People.Name",
    );
    json!({"visualType": "textbox", "objects": {
        "general": [{"properties": {"paragraphs": [
            {"textRuns": [{"cases": [], "defaultCase": {"textRuns": []}}, {"value": "\u{feff}"}]},
            {"textRuns": [dynamic_run("Value"), {"value": " led with "}, dynamic_run("Value3"),
                {"value": " of "}, dynamic_run("Value2")]}]}}],
        "values": [entry("Value2", plain, "Sales.Total"), conditional, rate, name]}})
}

const RATE: usize = 2;
const NAME: usize = 3;

fn is_read(entry: usize, change: impl Fn(&mut Value)) -> bool {
    let mut single = text_box();
    change(&mut single["objects"]["values"][entry]);
    assert_ne!(single, text_box());
    let style = text_style(&single);
    assert_eq!(style["calculated_text"], true);
    assert!(!style.contains_key("inline_measure") && !style.contains_key("inline_measures"));
    let found = style.contains_key("inline_values");
    assert_eq!(found, style.contains_key("omitted_text"));
    assert_eq!(found, style.contains_key("paragraphs"));
    found
}

fn set(entry: &mut Value, path: &str, value: &Value) {
    let (parent, key) = path.rsplit_once('/').unwrap();
    match entry.pointer_mut(parent).unwrap() {
        Value::Array(items) => items[key.parse::<usize>().unwrap()] = value.clone(),
        other => other[key] = value.clone(),
    }
}

fn unordered(entry: &mut Value) {
    let query = entry.pointer_mut(OUTER).unwrap();
    query.as_object_mut().unwrap().remove("OrderBy");
}

#[test]
fn a_text_box_names_the_first_group_of_a_measure() {
    let style = text_style(&text_box());
    assert_eq!(
        style["inline_values"],
        json!([
            {"entity": "People", "key": "Id", "column": "Name", "measure_entity": "Sales",
                "measure": "Win Rate", "direction": "desc"},
            {"entity": "People", "key": "Id", "measure_entity": "Sales",
                "measure": "Win Rate", "direction": "desc", "format_string": "0.0%"},
            {"entity": "Sales", "property": "Total"},
        ])
    );
    let paragraphs = style["paragraphs"].as_array().unwrap();
    let shown: Vec<_> = paragraphs[0]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| {
            (
                run["text"].as_str().unwrap(),
                &run["value_ref"],
                &run["measure_ref"],
            )
        })
        .collect();
    let (first, second, total) = (
        json!("field:__inline_1"),
        json!("field:__inline_2"),
        json!("measure:Total"),
    );
    assert_eq!(paragraphs.len(), 1);
    assert_eq!(
        shown,
        [
            ("…", &first, &Value::Null),
            (" led with ", &Value::Null, &Value::Null),
            ("…", &second, &Value::Null),
            (" of ", &Value::Null, &Value::Null),
            ("…", &Value::Null, &total),
        ]
    );
    assert_eq!(style["omitted_text"], true);
}

#[test]
fn unused_values_need_a_paragraph_that_was_left_out() {
    let mut whole = text_box();
    whole["objects"]["general"][0]["properties"]["paragraphs"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert!(!text_style(&whole).contains_key("inline_values"));
    whole["objects"]["values"].as_array_mut().unwrap().remove(1);
    let style = text_style(&whole);
    assert!(style.contains_key("inline_values") && !style.contains_key("omitted_text"));

    let mut mixed = text_box();
    mixed["objects"]["general"][0]["properties"]["paragraphs"][1]["textRuns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"cases": []}));
    let style = text_style(&mixed);
    assert!(!style.contains_key("inline_values") && !style.contains_key("omitted_text"));
    assert!(!is_read(RATE, |entry| set(
        entry,
        "/selector/id",
        &json!("Value")
    )));
}

#[test]
fn only_the_exact_first_group_query_is_read() {
    let inner = format!("{OUTER}/From/2/Expression/Subquery/Query");
    let ranks = |entry: &mut Value| {
        for base in [OUTER, &inner] {
            set(entry, &format!("{base}/OrderBy"), &order(1, "Win Rate"));
        }
    };
    let two_orders = json!([order(2, "Win Rate")[0], order(2, "Goal")[0]]);
    let by_column = json!([{"Direction": 2, "Expression": property("Column", "s", "Win Rate")}]);
    let two_keys = json!([
        selected("Column", "p", "Id", "a"),
        selected("Column", "p", "Team", "b")
    ]);
    for entry in [RATE, NAME] {
        assert!(is_read(entry, ranks));
        for (base, path, value) in [
            (inner.as_str(), "Top", json!(2)),
            (&inner, "Top", json!("1")),
            (&inner, "Version", json!(1)),
            (&inner, "Where", json!([])),
            (&inner, "OrderBy", order(3, "Win Rate")),
            (&inner, "OrderBy", order(1, "Win Rate")),
            (&inner, "OrderBy", order(2, "Goal")),
            (&inner, "OrderBy", json!([])),
            (&inner, "OrderBy", two_orders.clone()),
            (&inner, "OrderBy", by_column.clone()),
            (&inner, "Select", two_keys.clone()),
            (&inner, "Select/0/Column/Property", json!("Team")),
            (&inner, "From/1/Entity", json!("Other")),
            (OUTER, "Top", json!(1)),
            (OUTER, "Transform", json!([])),
            (OUTER, "OrderBy", order(1, "Win Rate")),
            (OUTER, "Where", json!([])),
            (OUTER, "Where/0/Condition/Not", json!({})),
            (
                OUTER,
                "Where/0/Condition/In/Table/SourceRef/Source",
                json!("p"),
            ),
            (
                OUTER,
                "Where/0/Condition/In/Expressions/0/Column/Property",
                json!("Team"),
            ),
            (OUTER, "From/2/Type", json!(0)),
            (OUTER, "From/1/Name", json!("p")),
            ("/properties/expr/expr", "Aggregation/Function", json!(4)),
            (
                "/properties/expr/expr",
                "Aggregation/Expression/Column/Property",
                json!("Other"),
            ),
            ("/properties/expr/expr", "ExprContext", json!({})),
        ] {
            let path = format!("{base}/{path}");
            assert!(
                !is_read(entry, |entry| set(entry, &path, &value)),
                "{path} {value}"
            );
        }
    }
}

#[test]
fn other_selected_items_are_allowed_only_when_the_result_cannot_change() {
    let id = selected("Column", "p", "Id", "People.Name");
    let team = selected("Column", "p", "Team", "People.Team");
    let away = selected("Column", "s", "Name", "People.Name");
    let goal = selected("Measure", "s", "Goal", "Sales.Goal");
    let rate = selected("Measure", "s", "Win Rate", "Sales.Win Rate");
    let other = selected("Measure", "s", "Goal", "Sales.Win Rate");
    for (entry, items, expected) in [
        (NAME, json!([id]), true),
        (NAME, json!([id, goal]), true),
        (NAME, json!([id, team]), false),
        (NAME, json!([away]), false),
        (RATE, json!([rate, goal]), true),
        (RATE, json!([rate, team]), false),
        (RATE, json!([rate, rate]), false),
        (RATE, json!([other]), false),
    ] {
        let path = format!("{OUTER}/Select");
        assert_eq!(
            is_read(entry, |entry| set(entry, &path, &items)),
            expected,
            "{items}"
        );
    }
    assert!(!is_read(NAME, unordered));
    let format = json!({"expr": {"Literal": {"Value": "'0'"}}});
    assert!(!is_read(NAME, |entry| set(
        entry,
        "/properties/formatString",
        &format
    )));
}

#[test]
fn every_named_table_must_be_used() {
    assert!(is_read(RATE, unordered));
    let name_only = |entry: &mut Value| {
        unordered(entry);
        let shown = json!([selected("Column", "p", "Name", "People.Name")]);
        set(entry, &format!("{OUTER}/Select"), &shown);
    };
    assert!(!is_read(NAME, name_only));
    assert!(is_read(NAME, |entry| {
        name_only(entry);
        let from = entry.pointer_mut(&format!("{OUTER}/From")).unwrap();
        from.as_array_mut().unwrap().remove(1);
    }));
}
