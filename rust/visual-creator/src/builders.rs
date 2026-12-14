use serde_json::{Map, Value, json};

use crate::mapper::{SCHEMA, literal_expr, solid_color, textbox_objects};
use dataviz_pycompat::{float_repr, truthy};

use crate::py::{Res, py_str};
use crate::text::{lower, quote_literal};

fn arg<'a>(request: &'a Map<String, Value>, key: &str) -> Res<&'a Value> {
    request.get(key).ok_or("missing_argument")
}

fn container(request: &Map<String, Value>, visual: Value) -> Res<Value> {
    let z = arg(request, "z")?;
    Ok(json!({
        "$schema": SCHEMA,
        "name": arg(request, "visual_id")?,
        "position": {
            "x": arg(request, "x")?,
            "y": arg(request, "y")?,
            "z": z,
            "height": arg(request, "height")?,
            "width": arg(request, "width")?,
            "tabOrder": z,
        },
        "visual": visual,
    }))
}

pub fn build_textbox_json(request: &Map<String, Value>) -> Res<Value> {
    let mut visual = Map::new();
    visual.insert("visualType".into(), json!("textbox"));
    visual.insert(
        "objects".into(),
        textbox_objects(arg(request, "text")?.clone(), arg(request, "font_size")?),
    );
    visual.insert("drillFilterOtherVisuals".into(), json!(true));
    let background = arg(request, "background")?;
    if truthy(background) {
        let show = lower(&py_str(arg(request, "show")?)?);
        let color = format!("'{}'", py_str(background)?);
        visual.insert(
            "visualContainerObjects".into(),
            json!({"background": [{"properties": {
                "show": literal_expr(&show),
                "color": solid_color(&color),
                "transparency": literal_expr("0D"),
            }}]}),
        );
    }
    container(request, Value::Object(visual))
}

fn slicer_literal(selected: &Value) -> Res<String> {
    match selected {
        Value::Bool(_) => Ok(format!("{}L", py_str(selected)?)),
        Value::Number(number) if !number.is_f64() => Ok(format!("{number}L")),
        Value::Number(number) => Ok(quote_literal(&float_repr(
            number.as_f64().unwrap_or_default(),
        ))),
        _ => Ok(quote_literal(&py_str(selected)?)),
    }
}

pub fn build_slicer_json(request: &Map<String, Value>) -> Res<Value> {
    let table = arg(request, "table")?;
    let field = arg(request, "field")?;
    let title = py_str(arg(request, "title")?)?;
    let selected = arg(request, "selected_value")?;
    let projection = json!({
        "field": {"Column": {"Expression": {"SourceRef": {"Entity": table}}, "Property": field}},
        "queryRef": format!("{}.{}", py_str(table)?, py_str(field)?),
        "nativeQueryRef": field,
        "active": true,
    });
    let mut objects = Map::new();
    objects.insert(
        "data".into(),
        json!([{"properties": {"mode": literal_expr("'Dropdown'")}}]),
    );
    objects.insert(
        "header".into(),
        json!([{"properties": {"text": literal_expr(&format!("'{title}'"))}}]),
    );
    if !selected.is_null() && selected.as_str() != Some("") {
        let value = slicer_literal(selected)?;
        objects.insert(
            "general".into(),
            json!([{"properties": {"filter": {"filter": {
                "Version": 2,
                "From": [{"Name": "0", "Entity": table, "Type": 0}],
                "Where": [{"Condition": {"In": {
                    "Expressions": [{"Column": {"Expression": {"SourceRef": {"Source": "0"}}, "Property": field}}],
                    "Values": [[{"Literal": {"Value": value}}]],
                }}}],
            }}}}]),
        );
    }
    container(
        request,
        json!({
            "visualType": "slicer",
            "query": {"queryState": {"Values": {"projections": [projection]}}},
            "objects": objects,
            "drillFilterOtherVisuals": true,
        }),
    )
}
