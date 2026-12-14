use crate::args::{Failure, Outcome, exact_keys, field, list};
use crate::py;
use serde_json::{Map, Value};
use std::collections::HashSet;

fn clean_id(raw: &Value) -> Result<String, Failure> {
    let text = match raw {
        Value::Null => "",
        Value::String(text) => text.as_str(),
        _ => return Err(Failure::Reject("bad_identifier")),
    };
    if text.is_empty() {
        return Ok("unknown".to_owned());
    }
    let mut cleaned: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if cleaned.starts_with(|c: char| c.is_ascii_digit()) {
        cleaned.insert(0, 'n');
    }
    Ok(cleaned.trim_matches('_').to_owned())
}

fn label(raw: &Value, limit: usize, keep: usize) -> Result<String, Failure> {
    let text = raw.as_str().ok_or("bad_label")?.replace('"', "'");
    if py::char_len(&text) > limit {
        return Ok(format!("{}...", py::prefix(&text, keep)));
    }
    Ok(text)
}

fn complex(score: &Value) -> Result<bool, Failure> {
    match score {
        Value::Bool(_) => Ok(false),
        Value::Number(number) => Ok(number
            .as_i64()
            .map_or_else(|| number.as_f64().is_some_and(|f| f > 2.0), |i| i > 2)),
        _ => Err(Failure::Reject("bad_complexity_score")),
    }
}

pub fn generate(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["datasources", "calculated_fields"])?;
    let mut lines = vec![
        "graph LR".to_owned(),
        "    classDef datasource fill:#2c3e50,stroke:#ebdbe,color:white;".to_owned(),
        "    classDef column fill:#27ae60,stroke:#1e8449,color:white;".to_owned(),
        "    classDef calc fill:#f39c12,stroke:#d35400,color:white;".to_owned(),
        "    classDef unused fill:#95a5a6,stroke:#7f8c8d,color:white;".to_owned(),
    ];
    let mut processed: HashSet<String> = HashSet::new();
    for datasource in list(args, "datasources")? {
        let ds_id = clean_id(datasource.get("name").ok_or("bad_datasource")?)?;
        let caption = label(datasource.get("caption").ok_or("bad_datasource")?, 25, 22)?;
        lines.push(format!("    ds_{ds_id}[\"📦 {caption}\"]:::datasource"));
        processed.insert(format!("ds_{ds_id}"));
        let columns = datasource
            .get("columns")
            .and_then(Value::as_array)
            .ok_or("bad_datasource")?;
        let mut used = Vec::new();
        let mut unused_count = 0usize;
        for column in columns {
            let is_used = column
                .get("is_used")
                .and_then(Value::as_bool)
                .ok_or("bad_column")?;
            if is_used {
                used.push(column);
            } else {
                unused_count += 1;
            }
        }
        for column in used.into_iter().take(5) {
            let col_id = clean_id(column.get("name").ok_or("bad_column")?)?;
            let col_label = label(column.get("local_name").ok_or("bad_column")?, 20, 17)?;
            if !processed.contains(&col_id) {
                lines.push(format!("    col_{col_id}[\"✓ {col_label}\"]:::column"));
                lines.push(format!("    ds_{ds_id} --> col_{col_id}"));
                processed.insert(col_id);
            }
        }
        if unused_count > 0 {
            lines.push(format!(
                "    unused_{ds_id}[\"⚠️ {unused_count} no usadas\"]:::unused"
            ));
            lines.push(format!("    ds_{ds_id} -.-> unused_{ds_id}"));
        }
    }
    if let Value::Array(fields) = field(args, "calculated_fields")? {
        let mut selected = Vec::new();
        for calculation in fields {
            if selected.len() == 5 {
                break;
            }
            if complex(
                calculation
                    .get("complexity_score")
                    .ok_or("bad_calculation")?,
            )? {
                selected.push(calculation);
            }
        }
        for calculation in selected {
            let c_id = clean_id(calculation.get("name").ok_or("bad_calculation")?)?;
            let caption = label(calculation.get("caption").ok_or("bad_calculation")?, 25, 22)?;
            if !processed.contains(&c_id) {
                lines.push(format!("    calc_{c_id}[\"ƒ {caption}\"]:::calc"));
                processed.insert(c_id);
            }
        }
    }
    Ok(Value::String(lines.join("\n")))
}
