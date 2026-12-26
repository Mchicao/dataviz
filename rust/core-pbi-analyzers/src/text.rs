use crate::{INVALID, Result, python_whitespace, string};
use serde_json::{Value, json};

const SCHEMA: &str = "https://developer.microsoft.com/json-schemas/fabric/item/report/definition";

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
