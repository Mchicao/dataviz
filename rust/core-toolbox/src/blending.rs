use crate::args::{Outcome, exact_keys, text};
use crate::xml::{attr, children, descendants, parse};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub fn detect(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["content"])?;
    let document = parse(text(args, "content")?)?;
    let mut blended = Vec::new();
    for worksheets in descendants(document.root_element(), "worksheets") {
        for sheet in children(worksheets, "worksheet") {
            let mut seen = HashSet::new();
            let mut sources: Vec<&str> = Vec::new();
            for dependency in descendants(sheet, "datasource-dependencies") {
                if let Some(name) = attr(dependency, "datasource")
                    && !name.is_empty()
                    && !name.contains("Parameters")
                    && seen.insert(name)
                {
                    sources.push(name);
                }
            }
            if sources.len() > 1
                && let Some(sheet_name) = attr(sheet, "name").filter(|name| !name.is_empty())
            {
                blended.push(json!({
                    "worksheet_name": sheet_name,
                    "primary_datasource": sources[0],
                    "secondary_datasources": &sources[1..],
                }));
            }
        }
    }
    Ok(Value::Array(blended))
}
