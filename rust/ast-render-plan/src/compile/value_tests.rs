use super::compile;
use super::tests::{request, tagged};
use serde_json::{Value, json};

const SHARE: &str = "Sales (sum share over Region)";

fn placed(sheet: &Value) -> Value {
    let mut attrs = sheet.clone();
    attrs["datasources"] = json!(["ds"]);
    let mut input = request(attrs, json!({"type-v2": "worksheet"}), json!({}));
    input["worksheets"][0]["filters"] = json!([]);
    input["model"]["metrics"] = json!([
        {"name": "Sales", "aggregation": "sum", "entity": "ds"},
        {"name": SHARE, "aggregation": "", "entity": "ds"},
    ]);
    input["datasources"][0]["fields"] = json!([
        {"name": "[Region]", "attributes": tagged(json!({"caption": "Area", "default-format": "*00000"})), "unnamed": []},
        {"name": "[Sales]", "attributes": tagged(json!({"caption": "Revenue"})), "unnamed": []},
        {"name": "[Order Date]", "attributes": tagged(json!({"datatype": "date"})), "unnamed": []},
        {"name": format!("[{SHARE}]"), "attributes": tagged(json!({"caption": "% of Total Revenue"})), "unnamed": []},
    ]);
    input
}

fn reason(input: &Value) -> (Value, Value) {
    let output = compile(input).unwrap();
    (
        output["visuals"][0]["query"].clone(),
        output["presentation_pages"][0]["visuals"][0]["query_unavailable_reason"].clone(),
    )
}

#[test]
fn sheets_that_cannot_group_exactly_say_why() {
    let sheet = |pill: &str| placed(&json!({"rows": [pill], "columns": ["sum:Sales:qk"]}));
    for pill in ["wd:Order Date:ok", "thr:Order Date:qk"] {
        assert_eq!(
            reason(&sheet(pill)),
            (Value::Null, json!(super::PILL_DATE_LEVEL)),
            "{pill}"
        );
    }
    let mut unread = sheet("none:Region:nk");
    assert!(reason(&unread).0.is_object());
    unread["calculations"] = json!([{
        "name": "[Region]",
        "attributes": tagged(json!({"formula": "INDEX()"})),
        "grouped": false,
        "classification": {"supported": false, "reason": "unsupported"},
    }]);
    assert_eq!(
        reason(&unread),
        (Value::Null, json!(super::UNREAD_CALCULATION))
    );
}

#[test]
fn a_year_is_shown_as_a_code_and_named_as_a_year() {
    let output = compile(&placed(
        &json!({"rows": ["sum:Sales:qk"], "columns": ["yr:Año:ok"]}),
    ))
    .unwrap();
    let sheet = &output["visuals"][0];
    assert_eq!(sheet["role_labels"]["field:Año"], "Year of Año");
    assert_eq!(sheet["role_formats"], json!({"field:Año": "0"}));
}
