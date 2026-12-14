use crate::args::{Outcome, exact_keys, field, object};
use serde_json::{Map, Value};

struct Replacements<'a> {
    table_name: &'a Value,
    msg_measure: &'a Value,
    color_text_measure: &'a Value,
    color_bg_measure: &'a Value,
}

const MARKERS: [&str; 3] = ["Alerta", "Mensaje", "Texto"];

fn mentions_marker(value: &Value) -> bool {
    match value {
        Value::String(text) => MARKERS.iter().any(|marker| text.contains(marker)),
        Value::Array(items) => items.iter().any(mentions_marker),
        Value::Object(map) => map.iter().any(|(key, item)| {
            MARKERS.iter().any(|marker| key.contains(marker)) || mentions_marker(item)
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn replacement<'a>(key: &str, value: &Value, swap: &Replacements<'a>) -> Option<&'a Value> {
    if key == "Entity" && value.as_str() == Some("MB5B_Mensuales") {
        return Some(swap.table_name);
    }
    if key != "Property" {
        return None;
    }
    match value.as_str() {
        Some("Color Alerta Texto") => Some(swap.color_text_measure),
        Some("Color Alerta Fondo") => Some(swap.color_bg_measure),
        _ if mentions_marker(value) => Some(swap.msg_measure),
        _ => None,
    }
}

fn walk(value: &mut Value, swap: &Replacements) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                match replacement(key, item, swap) {
                    Some(new_value) => *item = new_value.clone(),
                    None => walk(item, swap),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                walk(item, swap);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

pub fn inject(args: &Map<String, Value>) -> Outcome {
    exact_keys(
        args,
        &[
            "template",
            "visual_id",
            "table_name",
            "msg_measure",
            "color_text_measure",
            "color_bg_measure",
        ],
    )?;
    let mut payload = object(args, "template")?.clone();
    payload.insert("name".to_owned(), field(args, "visual_id")?.clone());
    let swap = Replacements {
        table_name: field(args, "table_name")?,
        msg_measure: field(args, "msg_measure")?,
        color_text_measure: field(args, "color_text_measure")?,
        color_bg_measure: field(args, "color_bg_measure")?,
    };
    let mut payload = Value::Object(payload);
    walk(&mut payload, &swap);
    Ok(payload)
}
