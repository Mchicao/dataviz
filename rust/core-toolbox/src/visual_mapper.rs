use crate::args::{Failure, Outcome, exact_keys, field};
use serde_json::{Map, Value};

pub fn map_visual_type(tipo: &str) -> &'static str {
    let lowered = if tipo.is_empty() {
        "desconocido".to_owned()
    } else {
        tipo.to_lowercase()
    };
    match lowered.as_str() {
        "bar" | "box" => "clusteredColumnChart",
        "line" => "lineChart",
        "circle" | "square" => "scatterChart",
        "area" => "areaChart",
        "text" => "tableEx",
        "map" => "map",
        "pie" => "pieChart",
        "polygon" => "shapeMap",
        "gantt" => "table",
        "shape" => "card",
        "crosstab" | "heatmap" => "pivotTable",
        _ => "columnChart",
    }
}

pub fn map_type(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["tipo"])?;
    let tipo = match field(args, "tipo")? {
        Value::Null => "",
        Value::String(text) => text.as_str(),
        _ => return Err(Failure::Reject("bad_visual_type")),
    };
    Ok(Value::from(map_visual_type(tipo)))
}
