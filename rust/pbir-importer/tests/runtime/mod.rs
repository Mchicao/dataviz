use dataviz_query_runtime::{
    engine::execute_request,
    protocol::{RuntimeError, parse_request},
    scalar::{Scalar, encode_tagged_scalar},
};
use serde_json::{Value, json};

fn tagged(value: &Value) -> Value {
    match value {
        Value::Null => json!({"type":"null"}),
        Value::Bool(_) => json!({"type":"bool","value":value}),
        Value::String(_) => json!({"type":"string","value":value}),
        Value::Number(n) => {
            let text = n.to_string();
            let kind = if text.contains(['.', 'e', 'E']) {
                "float"
            } else {
                "int"
            };
            json!({"type": kind, "value": text})
        }
        _ => panic!("unexpected scalar {value}"),
    }
}

fn expression(expr: &mut Value) {
    expr.as_object_mut().unwrap().remove("data_type");
    if expr["kind"] == "literal" || !expr["value"].is_null() {
        expr["value"] = tagged(&expr["value"]);
    }
    if let Some(children) = expr.get_mut("children").and_then(Value::as_array_mut) {
        children.iter_mut().for_each(expression);
    }
}

pub fn execute(
    model: &Value,
    query: &Value,
    columns: &Value,
    rows: &Value,
) -> Result<Value, RuntimeError> {
    let mut query = query.clone();
    let fields = query.as_object_mut().expect("expected an executable query");
    if let Some(parameters) = fields.remove("parameters") {
        assert_eq!(parameters, json!({}));
    }
    if let Some(selections) = fields.remove("selections") {
        assert_eq!(selections, json!([]));
    }
    if let Some(offset) = fields.remove("offset") {
        assert_eq!(offset, 0);
    }
    for key in ["select", "filters", "sort_by"] {
        if let Some(items) = query.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                expression(&mut item["expression"]);
                if let Some(values) = item.get_mut("values").and_then(Value::as_array_mut) {
                    for v in values {
                        *v = tagged(v);
                    }
                }
            }
        }
    }
    if let Some(groups) = query.get_mut("group_by").and_then(Value::as_array_mut) {
        groups.iter_mut().for_each(expression);
    }
    let mut metrics = json!({});
    for metric in model["metrics"].as_array().unwrap() {
        let mut expr = metric["expression"].clone();
        expression(&mut expr);
        metrics[metric["name"].as_str().unwrap()] =
            json!({"expression":expr,"entity":metric["entity"].as_str().unwrap_or_default()});
    }
    let entity = model["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == query["from_datasource"])
        .unwrap();
    let mut calculated = json!({});
    for field in entity["fields"].as_array().unwrap() {
        if !field["expression"].is_null() {
            let mut expr = field["expression"].clone();
            expression(&mut expr);
            calculated[field["name"].as_str().unwrap()] = expr;
        }
    }
    let payload = json!({"protocol":1,"op":"execute_query","dataset_name":entity["name"],
        "columns":columns,"row_format":"compact","rows":rows,"query":query,
        "metrics":metrics,"calculated_fields":calculated});
    let request = parse_request(&serde_json::to_vec(&payload).unwrap())?;
    let (names, rows) = execute_request(&request)?;
    let mut records = Vec::new();
    for row in rows {
        assert_eq!(names.len(), row.len());
        let mut record = json!({});
        for (name, cell) in names.iter().zip(row) {
            record[name] = match cell {
                Scalar::String(s) => Value::String(s),
                Scalar::Int(n) => serde_json::from_str(&n.to_string()).unwrap(),
                Scalar::Decimal(n) => Value::String(n.to_python_string()),
                other => encode_tagged_scalar(&other).unwrap(),
            };
        }
        records.push(record);
    }
    Ok(Value::Array(records))
}
