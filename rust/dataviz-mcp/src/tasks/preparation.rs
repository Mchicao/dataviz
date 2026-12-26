use super::{Args, BackendClient, Method, ToolFailure, Value, batch, field, json};
use crate::safety::{scan_forbidden_carriers, sdk_result_fits};

const OPERATIONS: &[(&str, &str)] = &[
    ("rename", "column,to"),
    ("remove", "columns[]"),
    ("select", "columns[]"),
    ("deduplicate", "columns[]"),
    (
        "filter",
        "column,operator:eq|ne|contains|gt|gte|lt|lte|is_null|not_null,value?",
    ),
    ("replace", "column,from,to"),
    ("split", "column,delimiter,into[]"),
    ("combine", "columns[],delimiter,to"),
    (
        "change_type",
        "column,physical_type:string|int64|decimal|date|boolean,nullable?,precision?,scale?",
    ),
    ("trim", "column"),
    ("skip", "count"),
    ("append", "table"),
    ("join", "table,left_on,right_on,how:inner|left"),
    ("unpivot", "columns[],attribute,value"),
    ("pivot", "column,values_from"),
    (
        "calculate",
        "left,right,operator:add|subtract|multiply|divide,to",
    ),
    ("sort", "column,descending?"),
];

pub(super) fn matching_steps(terms: &[&str]) -> Vec<String> {
    OPERATIONS
        .iter()
        .filter(|(op, _)| terms.contains(op))
        .map(|(op, fields)| format!("op={op},{fields}"))
        .collect()
}

pub(super) fn valid_steps(value: &Value) -> bool {
    value.as_array().is_some_and(|steps| {
        steps.len() <= 64
            && steps.iter().all(|step| {
                OPERATIONS
                    .iter()
                    .any(|(op, _)| step["op"].as_str() == Some(*op))
            })
    })
}

fn canonical_types(body: &mut Args) {
    for step in body
        .get_mut("steps")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter(|step| step["op"] == "change_type")
    {
        let canonical = match step["physical_type"].as_str() {
            Some("integer" | "int" | "bigint") => "int64",
            Some("number" | "numeric" | "float" | "double") => "decimal",
            Some("text") => "string",
            Some("bool") => "boolean",
            _ => continue,
        };
        step["physical_type"] = json!(canonical);
    }
}

fn inferred_steps(preview: &Value, steps: &[Value]) -> Vec<Value> {
    preview["schema"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|field| {
            field["physical_type"] == "string"
                && !matches!(
                    field["suggested_type"]["physical_type"].as_str(),
                    None | Some("string")
                )
                && !steps
                    .iter()
                    .any(|step| step["op"] == "change_type" && step["column"] == field["name"])
        })
        .map(|field| {
            let mut step = json!({"op": "change_type", "column": field["name"]});
            for key in ["physical_type", "precision", "scale"] {
                if !field["suggested_type"][key].is_null() {
                    step[key] = field["suggested_type"][key].clone();
                }
            }
            step
        })
        .collect()
}

const MAX_EXACT_INTEGER: u64 = (1 << 53) - 1;
const MAX_EXACT_DECIMAL_DIGITS: usize = 15;

fn typed_cell(physical_type: &str, text: &str) -> Option<Value> {
    match physical_type {
        "int64" => text
            .parse::<i64>()
            .ok()
            .filter(|number| number.unsigned_abs() <= MAX_EXACT_INTEGER)
            .map(Value::from),
        "boolean" => match text {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        "decimal"
            if text.bytes().filter(u8::is_ascii_digit).count() <= MAX_EXACT_DECIMAL_DIGITS =>
        {
            text.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
        }
        _ => None,
    }
}

fn typed_rows(result: &mut Value) {
    let types: Vec<(String, String)> = result["schema"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|field| {
            Some((
                field["name"].as_str()?.to_owned(),
                field["physical_type"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let Some(rows) = result.get_mut("rows").and_then(Value::as_array_mut) else {
        return;
    };
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        for (name, physical_type) in &types {
            if let Some(cell) = row.get_mut(name)
                && let Some(typed) = cell
                    .as_str()
                    .and_then(|text| typed_cell(physical_type, text))
            {
                *cell = typed;
            }
        }
    }
}

pub(super) async fn execute(
    client: &BackendClient,
    token: &str,
    action: &str,
    mut body: Args,
) -> Result<Value, ToolFailure> {
    if action == "operations" {
        return Ok(
            json!({"steps":OPERATIONS.iter().copied().collect::<std::collections::BTreeMap<_,_>>(),
            "usage":"Each step is an object with op and the listed fields. [] means array. ? means optional. Supply tables by alias for join/append. Preview before writing."}),
        );
    }
    let project = field(&body, "project_id")?.to_owned();
    let path = ["api", "projects", &project, "tabular-sources", "prepare"];
    body.remove("project_id");
    let key = body.remove("idempotency_key");
    body.insert("action".into(), json!(action));
    canonical_types(&mut body);
    let offset = body.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let mut body = Value::Object(body);
    scan_forbidden_carriers(&body, "preparation")?;
    if !batch::safe_fields(&body, token) {
        return Err(ToolFailure::invalid_argument(
            "Invalid preparation arguments.",
        ));
    }
    if let Some(key) = key.as_ref().and_then(Value::as_str) {
        if action == "create" {
            let mut steps = body["steps"].as_array().cloned().unwrap_or_default();
            let mut probe = json!({"action": "preview", "csv_text": body["csv_text"], "steps": steps, "limit": 1});
            if let Some(tables) = body.get("tables") {
                probe["tables"] = tables.clone();
            }
            let preview = client
                .request_json(token, Method::POST, &path, &[], Some(&probe))
                .await?;
            steps.extend(inferred_steps(&preview, &steps));
            if steps.len() <= 64 {
                body["steps"] = json!(steps);
            }
        }
        let result = if action == "bind" {
            let input = body.as_object().ok_or_else(super::invalid_response)?;
            let version = input["base_version"].to_string();
            client
                .with_timeout(super::MAX_LOAD)
                .bind_csv(
                    token,
                    &project,
                    &[
                        ("source_id", field(input, "entity")?),
                        ("base_version", &version),
                        ("base_checksum", field(input, "base_checksum")?),
                    ],
                    field(input, "csv_text")?,
                    key,
                )
                .await?
        } else {
            client.submit(token, &path, &body, key).await?
        };
        let version = &result["version"];
        if version["project_id"] != project
            || !version["id"].is_string()
            || !result["replayed"].is_boolean()
            || (result["replayed"] == false
                && (!result["source_rows"].is_u64()
                    || result["source_rows"] != result["target_rows"]))
        {
            return Err(super::invalid_response());
        }
        let mut saved = json!({"version_id":version["id"],"base_version":version["version_number"],"base_checksum":version["checksum"],
            "replayed":result["replayed"],"source_rows":result["source_rows"],"target_rows":result["target_rows"]});
        if action == "create" {
            saved["column_types"] = body["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|step| step["op"] == "change_type")
                .filter_map(|step| {
                    Some((
                        step["column"].as_str()?.to_owned(),
                        step["physical_type"].clone(),
                    ))
                })
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
        if action == "bind" {
            saved["next"] = json!(
                "Inspect this draft with runtime_state_get(version_id, first_page=true). For the next missing table use bind with this base_version and base_checksum and a new idempotency_key."
            );
        }
        return Ok(saved);
    }
    let mut result = client
        .request_json(token, Method::POST, &path, &[], Some(&body))
        .await?;
    if action == "preview" {
        typed_rows(&mut result);
        if result["row_count"] == 0
            && body["csv_text"]
                .as_str()
                .is_some_and(|text| !text.contains(['\r', '\n']) && text.contains("\\n"))
        {
            result["warning"] = json!(
                "No line breaks found. Send csv_text as an array of CSV lines, including the header."
            );
        }
        while !sdk_result_fits(&result)? {
            let rows = result["rows"]
                .as_array_mut()
                .ok_or_else(super::invalid_response)?;
            if rows.len() <= 1 {
                break;
            }
            rows.pop();
            let next = offset.saturating_add(rows.len() as u64);
            result["next_offset"] = json!(next);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_requires_the_exact_table_and_bounded_csv() {
        let mut args = json!({"action":"bind","project_id":"p","entity":"Sales & tax",
            "csv_text":["Amount","10"],"base_version":1,"base_checksum":"a".repeat(64),
            "idempotency_key":"load-1"})
        .as_object()
        .unwrap()
        .clone();
        crate::tasks::normalize_csv(&mut args).unwrap();
        assert_eq!(args["csv_text"], "Amount\n10");
        assert_eq!(
            crate::tasks::resolve("manage_data_sources", &args).unwrap(),
            "csv_bind"
        );
        args.remove("entity");
        assert!(crate::tasks::resolve("manage_data_sources", &args).is_err());
        args.insert("csv_text".into(), json!("a".repeat(60_001)));
        assert!(
            crate::tasks::normalize_csv(&mut args)
                .unwrap_err()
                .message
                .contains("64 MiB")
        );
    }

    #[test]
    fn a_new_table_takes_the_types_found_in_its_values() {
        let preview = json!({"schema": [
            {"name": "id", "physical_type": "string", "suggested_type": {"physical_type": "int64"}},
            {"name": "zip", "physical_type": "string", "suggested_type": {"physical_type": "string"}},
            {"name": "code", "physical_type": "string", "suggested_type": {"physical_type": "int64"}},
            {"name": "price", "physical_type": "string",
             "suggested_type": {"physical_type": "decimal", "precision": 5, "scale": 2}},
        ]});
        let mut body = json!({"steps": [
            {"op": "change_type", "column": "code", "physical_type": "text"},
        ]})
        .as_object()
        .unwrap()
        .clone();
        canonical_types(&mut body);
        assert_eq!(body["steps"][0]["physical_type"], "string");
        assert_eq!(
            inferred_steps(&preview, body["steps"].as_array().unwrap()),
            [
                json!({"op": "change_type", "column": "id", "physical_type": "int64"}),
                json!({"op": "change_type", "column": "price", "physical_type": "decimal",
                    "precision": 5, "scale": 2}),
            ]
        );
    }

    #[test]
    fn preview_rows_carry_exact_numbers_and_booleans() {
        let mut result = json!({
            "schema": [
                {"name": "units", "physical_type": "int64"},
                {"name": "price", "physical_type": "decimal"},
                {"name": "active", "physical_type": "boolean"},
                {"name": "region", "physical_type": "string"},
            ],
            "rows": [
                {"units": "12", "price": "10.50", "active": "true", "region": "7"},
                {"units": null, "price": "1234567890.1234567", "active": "false", "region": null},
                {"units": "9007199254740993", "price": "-0.25", "active": null, "region": "Sur"},
            ],
        });
        typed_rows(&mut result);
        assert_eq!(
            result["rows"],
            json!([
                {"units": 12, "price": 10.5, "active": true, "region": "7"},
                {"units": null, "price": "1234567890.1234567", "active": false, "region": null},
                {"units": "9007199254740993", "price": -0.25, "active": null, "region": "Sur"},
            ])
        );
    }
}
