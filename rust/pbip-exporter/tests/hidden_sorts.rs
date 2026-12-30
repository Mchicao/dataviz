use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};

const PROFIT: &str = r#"{"kind":"lod","name":"exclude","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Profit"}]},{"kind":"field_ref","name":"Side"}]}"#;
const PLAIN: &str = r#"{"kind":"field_ref","name":"Profit"}"#;

struct Exported {
    order: Vec<(String, String)>,
    helpers: Vec<String>,
    is_told: bool,
}

fn export(intent: &str, shown: [Option<&str>; 2], hidden: &[&str]) -> Exported {
    let hidden: Vec<Value> = hidden
        .iter()
        .map(|sort| json!({"expression": serde_json::from_str::<Value>(sort).unwrap(), "direction": "desc"}))
        .collect();
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "Side", "data_type": "string"},
                {"name": "Item", "data_type": "string"},
                {"name": "Profit", "data_type": "decimal"},
            ]}],
            "metrics": [{"name": "Total", "entity": "T", "data_type": "decimal",
                "expression": {"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Profit"}]}}],
        },
        "datasets": {"T": {"name": "T", "columns": ["Side", "Item", "Profit"], "rows": [["a", "x", 1.5], ["b", "y", 2.5]]}},
        "presentation": {"schema_version": "1.0.0", "pages": [{"page_id": "p", "name": "Page", "visuals": [{
            "visual_id": "v",
            "intent": intent,
            "properties": {"hidden_sorts": hidden},
            "bindings": [
                {"binding_id": "a", "field_name": "Side", "role": "x_axis", "sort_order": shown[0]},
                {"binding_id": "b", "field_name": "Item", "role": "x_axis", "sort_order": shown[1]},
                {"binding_id": "c", "field_name": "Total", "role": "y_axis"},
            ],
        }]}]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let project = &output["project"];
    let content = |end: &str| {
        let files = project["files"].as_array().unwrap().iter();
        let mut found = files.filter(|file| file["relative_path"].as_str().unwrap().ends_with(end));
        found.next().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let visual: Value = serde_json::from_str(&content("/visual.json")).unwrap();
    let sorts = visual["visual"]["query"]["sortDefinition"]["sort"].as_array();
    let named = |sort: &Value| {
        let field = &sort["field"];
        let name = [&field["Column"], &field["Measure"]]
            .iter()
            .find_map(|target| target["Property"].as_str())
            .unwrap();
        (
            name.to_owned(),
            sort["direction"].as_str().unwrap().to_owned(),
        )
    };
    Exported {
        order: sorts.into_iter().flatten().map(named).collect(),
        helpers: content("/tables/T.tmdl")
            .lines()
            .filter(|line| line.contains("IF(ISBLANK([Total]), BLANK(), "))
            .map(|line| line.trim().to_owned())
            .collect(),
        is_told: project["approximations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note["category"] == "hidden_sort"),
    }
}

fn pairs(order: &[(&str, &str)]) -> Vec<(String, String)> {
    order
        .iter()
        .map(|(name, direction)| ((*name).to_owned(), (*direction).to_owned()))
        .collect()
}

#[test]
fn charts_keep_the_order_of_a_value_they_do_not_show() {
    let nested = export("column", [Some("asc"), None], &[PROFIT]);
    assert_eq!(
        nested.order,
        pairs(&[("Side", "Ascending"), ("Profit order", "Descending")])
    );
    assert_eq!(nested.helpers.len(), 1);
    assert!(!nested.is_told);
    let first = export("column", [None, None], &[PROFIT]);
    assert_eq!(first.order, pairs(&[("Profit order", "Descending")]));
    assert!(!first.is_told);
}

#[test]
fn the_user_is_told_about_an_order_that_is_lost() {
    for (intent, hidden) in [
        ("column", vec![]),
        ("column", vec![PLAIN]),
        ("table", vec![PROFIT]),
    ] {
        let exported = export(intent, [Some("asc"), None], &hidden);
        assert_eq!(exported.order, pairs(&[("Side", "Ascending")]));
        assert!(exported.helpers.is_empty() && exported.is_told, "{intent}");
    }
}
