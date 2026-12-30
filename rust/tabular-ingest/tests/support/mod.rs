mod json;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use dataviz_tabular_ingest::{
    CellValue, IngestError, Limits, preview_csv_bytes, read_csv_bytes, validate_schema_value,
};
use serde_json::{Value, json};

fn cell(value: &CellValue) -> Value {
    match value {
        CellValue::Null => Value::Null,
        CellValue::String(s) => json!({"type": "string", "value": s}),
        CellValue::Int64(n) => json!({"type": "int64", "value": n.to_string()}),
        CellValue::Decimal(s) => json!({"type": "decimal", "value": s}),
        CellValue::Boolean(b) => json!({"type": "boolean", "value": b}),
        CellValue::Date(s) => json!({"type": "date", "value": s}),
    }
}

fn run(request: &Value) -> Result<Value, IngestError> {
    let body = || {
        STANDARD
            .decode(request["body_base64"].as_str().unwrap())
            .unwrap()
    };
    let raw = &request["limits"];
    if request["op"] == "prepare_json" {
        return Ok(json::run_prepare(
            &body(),
            request["include_values"].as_bool().unwrap(),
            raw.clone(),
        ));
    }
    let mut limits = Limits::default();
    if let Some(fields) = raw.as_object() {
        for (key, value) in fields {
            let n = value.as_u64().unwrap();
            match key.as_str() {
                "max_bytes" => limits.max_bytes = n as usize,
                "max_rows" => limits.max_rows = n as usize,
                "max_columns" => limits.max_columns = n as usize,
                "max_cell_bytes" => limits.max_cell_bytes = n as usize,
                "max_output_bytes" => limits.max_output_bytes = n as usize,
                "deadline_ms" => limits.deadline_ms = n,
                _ => panic!("unexpected CSV fixture limit: {key}"),
            }
        }
    }
    let schema = || validate_schema_value(&request["schema"], limits.max_columns);
    Ok(match request["op"].as_str().unwrap() {
        "validate_schema" => json!({"protocol":1,"status":"ok","schema":schema()?}),
        "preview_csv" => {
            let result = preview_csv_bytes(&body(), &limits)?;
            json!({"protocol":1,"status":"ok","schema":result.schema,"row_count":result.row_count,"source_row_count":result.source_row_count})
        }
        "read_csv" => {
            let result = read_csv_bytes(&body(), &schema()?, &limits)?;
            let rows: Vec<Vec<Value>> = result
                .rows
                .iter()
                .map(|row| row.iter().map(cell).collect())
                .collect();
            json!({"protocol":1,"status":"ok","columns":result.columns,"row_count":result.row_count,"source_row_count":result.source_row_count,"rows":rows})
        }
        op => panic!("unexpected typed fixture: {op}"),
    })
}

pub fn run_json(request: &Value) -> Value {
    run(request).unwrap_or_else(json::failure)
}
