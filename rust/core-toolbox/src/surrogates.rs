use crate::args::{Failure, Outcome, exact_keys, list, raise, strings, text};
use crate::py;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const SPACE: &str = r"[\t\n\x0B\x0C\r\x1C-\x1F \x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}]";

fn pattern(template: &str) -> Result<Regex, Failure> {
    Regex::new(&template.replace("SPACE", SPACE)).map_err(|_| Failure::Reject("regex_compile"))
}

pub fn unquote(token: &str) -> String {
    let value = py::strip(token);
    if value.starts_with('\'') && value.ends_with('\'') {
        let inner = if value.len() >= 2 {
            &value[1..value.len() - 1]
        } else {
            ""
        };
        return inner.replace("''", "'");
    }
    value.to_owned()
}

pub fn identifier(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["token"])?;
    Ok(Value::String(unquote(text(args, "token")?)))
}

pub fn discover(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["files"])?;
    let files = strings(list(args, "files")?)?;
    let table_re = pattern(r"^tableSPACE+(.+?)SPACE*$")?;
    let column_re = pattern(r"^SPACE*columnSPACE+(.+?)(?:SPACE*=.*)?$")?;
    let annotation_re =
        pattern(r"^SPACE*annotationSPACE+PBI_Bridge_CaseOriginalSPACE*=SPACE*(.+?)SPACE*$")?;
    let mut order: Vec<(String, String, String)> = Vec::new();
    let mut positions: HashMap<(String, String), usize> = HashMap::new();
    for (file_index, content) in files.iter().enumerate() {
        let mut table = String::new();
        let mut current_column = String::new();
        for line in py::splitlines(content) {
            if let Some(found) = table_re.captures(line) {
                table = unquote(&found[1]);
                current_column.clear();
                continue;
            }
            if let Some(found) = column_re.captures(line) {
                current_column = unquote(&found[1]);
                continue;
            }
            let Some(found) = annotation_re.captures(line) else {
                continue;
            };
            if table.is_empty() || current_column.is_empty() {
                continue;
            }
            let raw = &found[1];
            let original = match serde_json::from_str::<Value>(raw) {
                Ok(Value::String(original)) if !original.is_empty() => original,
                Ok(_) => {
                    return Err(raise(
                        "annotation_invalid",
                        json!({"file_index": file_index}),
                    ));
                }
                Err(_) => {
                    return Err(raise(
                        "annotation_json",
                        json!({"file_index": file_index, "raw": raw}),
                    ));
                }
            };
            let key = (table.clone(), original.clone());
            match positions.get(&key) {
                Some(index) if order[*index].2 != current_column => {
                    return Err(raise(
                        "ambiguous",
                        json!({"table": table, "original": original}),
                    ));
                }
                Some(_) => {}
                None => {
                    positions.insert(key, order.len());
                    order.push((table.clone(), original, current_column.clone()));
                }
            }
        }
    }
    Ok(Value::Array(
        order
            .into_iter()
            .map(|(table, original, column)| json!([table, original, column]))
            .collect(),
    ))
}
