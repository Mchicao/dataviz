use crate::{INVALID, Result, decode, python_whitespace, string};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::Write;
use std::sync::LazyLock;

static ALERT_MEASURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^measure[\s\x1c-\x1f]+(?:'Alerta_(?:[^']|'')*'|"Alerta_[^"]*"|Alerta_[\p{L}\p{N}_]*)[\s\x1c-\x1f]*="#)
        .expect("alert measure pattern")
});

const SCHEMA: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition";

pub fn remove_alert(payload: &Value) -> Result<Value> {
    let content = string(&payload["content"])?;
    let lines = content.split_inclusive(['\r', '\n']);
    let mut new_content = String::with_capacity(content.len());
    let mut lines = lines.peekable();
    let mut measure_indent = None;
    let mut fenced = false;
    let mut count = 0;
    while let Some(line) = lines.next() {
        let crlf = line.ends_with('\r') && lines.peek() == Some(&"\n");
        if crlf {
            lines.next();
        }
        let stripped = line.trim_start_matches(python_whitespace);
        if stripped.is_empty() {
            if !fenced {
                new_content.push_str(line);
                if crlf {
                    new_content.push('\n');
                }
            }
            continue;
        }
        let indent = line[..line.len() - stripped.len()]
            .chars()
            .fold(0, |n, c| if c == '\t' { (n / 4 + 1) * 4 } else { n + 1 });
        if fenced && let Some(parent) = measure_indent {
            if stripped.trim_matches(python_whitespace) == "```" {
                fenced = false;
                continue;
            }
            if indent > parent
                || !["measure ", "column ", "partition ", "hierarchy "]
                    .iter()
                    .any(|key| stripped.starts_with(key))
            {
                continue;
            }
            fenced = false;
        }
        if measure_indent.is_some_and(|parent| indent > parent) {
            continue;
        }
        measure_indent = None;
        if let Some(matched) = ALERT_MEASURE.find(stripped) {
            measure_indent = Some(indent);
            fenced = stripped[matched.end()..].trim_matches(python_whitespace) == "```";
            count += 1;
            continue;
        }
        new_content.push_str(line);
        if crlf {
            new_content.push('\n');
        }
    }
    Ok(json!({"content": new_content, "removed": count}))
}

#[derive(Deserialize)]
struct Measure {
    name: String,
    expression: Option<String>,
    folder: Option<String>,
}

#[derive(Deserialize)]
struct Injection {
    content: String,
    measures: Vec<Measure>,
}

pub fn inject_alert(payload: Value) -> Result<Value> {
    let Injection { content, measures } = decode(payload)?;
    let indent = content
        .split([
            '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
            '\u{2029}',
        ])
        .find_map(|line| {
            ["    ", "\t"]
                .into_iter()
                .find(|indent| line.starts_with(indent))
        })
        .unwrap_or("\t");
    let mut updated = content.trim_end_matches(python_whitespace).to_owned();
    updated.push_str("\n\n");
    let mut skipped = Vec::new();
    for measure in measures {
        let name = measure.name;
        if content.contains(&format!("measure '{name}'"))
            || content.contains(&format!("measure \"{name}\""))
        {
            skipped.push(name);
            continue;
        }
        let dax = measure
            .expression
            .ok_or(INVALID)?
            .replace('\n', &format!("\n{indent}{indent}"));
        writeln!(updated, "{indent}measure '{name}' = {dax}").expect("string write");
        if let Some(folder) = measure.folder.filter(|folder| !folder.is_empty()) {
            writeln!(updated, "{indent}{indent}displayFolder: {folder}").expect("string write");
        }
        updated.push('\n');
        if updated.len() > crate::MAX_RESPONSE_BYTES {
            return Err(crate::BUDGET);
        }
    }
    Ok(json!({"content": updated, "skipped": skipped}))
}

pub fn pbir(payload: &Value) -> Result<Value> {
    match string(&payload["action"])? {
        "normalize" => {
            let name = string(&payload["name"])?;
            let ascii: String = name.chars().filter(char::is_ascii).collect();
            Ok(json!(
                ascii.trim_matches(python_whitespace).to_ascii_lowercase()
            ))
        }
        "page" => Ok(json!({
            "$schema": format!("{SCHEMA}/page/2.0.0/schema.json"),
            "name": string(&payload["id"])?, "displayName": string(&payload["name"])?,
            "width": 1920, "height": 1080, "displayOption": "FitToPage",
        })),
        "textbox" => {
            let name = string(&payload["name"])?;
            let description = string(&payload["description"])?;
            let value = if description.is_empty() {
                format!("Página migrada desde Tableau: {name}")
            } else {
                description.to_owned()
            };
            Ok(json!({
                "$schema": format!("{SCHEMA}/visualContainer/2.5.0/schema.json"),
                "name": string(&payload["id"])?,
                "position": {"x": 0, "y": 0, "z": 0, "width": 800, "height": 400, "tabOrder": 0},
                "visual": {"visualType": "textbox", "objects": {"general": [{"properties": {"paragraphs": [{
                    "textRuns": [{"value": value, "textStyle": {"fontFamily": "Segoe UI", "fontSize": "14px"}}]
                }]}}]}},
            }))
        }
        "pages_metadata" => {
            let mut ids = crate::array(&payload["existing_ids"])?.to_vec();
            for id in crate::array(&payload["new_ids"])? {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            Ok(json!({
                "$schema": format!("{SCHEMA}/pagesMetadata/1.0.0/schema.json"),
                "pageOrder": ids, "activePageName": ids.first().cloned().unwrap_or(json!("")),
            }))
        }
        _ => Err(INVALID),
    }
}

pub fn clean_dax(payload: &Value) -> Result<Value> {
    let dax = string(&payload["dax"])?
        .trim_matches(python_whitespace)
        .replace("```dax", "")
        .replace("```", "");
    let dax = dax.trim_matches(python_whitespace);
    let mut literal = String::new();
    for c in string(&payload["name"])?.chars() {
        match c {
            'i' | 'I' | 'İ' | 'ı' => literal.push_str("[iIİı]"),
            _ => literal.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    let pattern = Regex::new(&format!(
        r#"(?i)^["']?{literal}["']?[\s\x1c-\x1f]*=[\s\x1c-\x1f]*"#
    ))
    .map_err(|_| INVALID)?;
    Ok(json!(pattern.replace(dax, "")))
}
