use crate::args::{Failure, Outcome, exact_keys, field, list};
use serde_json::{Map, Value, json};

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

fn first(values: &[Value]) -> Value {
    Value::Array(values.iter().take(1).cloned().collect())
}

pub fn generate_basic(args: &Map<String, Value>) -> Outcome {
    exact_keys(
        args,
        &[
            "tipo_pbi",
            "campos_filas",
            "campos_columnas",
            "campos_medidas",
            "campos_color",
        ],
    )?;
    let tipo = field(args, "tipo_pbi")?;
    let filas = list(args, "campos_filas")?;
    let columnas = list(args, "campos_columnas")?;
    let medidas = list(args, "campos_medidas")?;
    let color = match field(args, "campos_color")? {
        Value::Null => &[][..],
        Value::Array(items) => items.as_slice(),
        _ => return Err(Failure::Reject("bad_list_argument")),
    };
    let categorical = json!([{
        "categorical": {
            "categories": {"for": {"in": "Category"}},
            "values": {"for": {"in": "Y"}},
        }
    }]);
    let mut config = match tipo.as_str() {
        Some("columnChart" | "lineChart") => json!({
            "dataRoles": {"Category": first(filas), "Y": first(medidas)},
            "dataViewMappings": categorical,
        }),
        Some("scatterChart") => json!({
            "dataRoles": {"X": first(filas), "Y": first(columnas), "Size": first(medidas)}
        }),
        Some("tableEx" | "table") => {
            let values: Vec<Value> = filas
                .iter()
                .chain(columnas)
                .chain(medidas)
                .cloned()
                .collect();
            json!({"dataRoles": {"Values": values}})
        }
        Some("pieChart") => json!({
            "dataRoles": {"Category": first(filas), "Y": first(medidas)}
        }),
        Some("card") => json!({"dataRoles": {"Fields": first(medidas)}}),
        _ => json!({}),
    };
    if !color.is_empty()
        && let Some(roles) = config.get_mut("dataRoles").and_then(Value::as_object_mut)
    {
        roles.insert("Color".to_owned(), first(color));
    }
    Ok(json!({
        "visualType": tipo,
        "config": config,
        "layout": {"x": 0, "y": 0, "z": 0, "width": 600, "height": 400},
    }))
}
