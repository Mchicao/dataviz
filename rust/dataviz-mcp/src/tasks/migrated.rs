use std::time::Duration;

use reqwest::Method;

use super::{Args, BackendClient, ToolFailure, Value, contains_sensitive_text, governance, json};

pub(super) const MAX_TABLES: usize = 50;
pub(crate) const MAX_LOAD: Duration = Duration::from_secs(150);
const SQL_PREVIEW_CHARS: usize = 1_000;

const PUBLIC_FIELDS: [&str; 11] = [
    "entity",
    "status",
    "reason",
    "connector",
    "server",
    "host",
    "port",
    "database",
    "missing_columns",
    "loaded_at",
    "loaded_rows",
];

pub(super) fn valid_tables(value: &Value) -> bool {
    value.as_array().is_some_and(|tables| {
        (1..=MAX_TABLES).contains(&tables.len())
            && tables.iter().all(|table| {
                table.as_str().is_some_and(|name| {
                    !name.trim().is_empty()
                        && name.chars().count() <= 500
                        && !contains_sensitive_text(name)
                })
            })
    })
}

fn source(record: &Value) -> Result<Value, ToolFailure> {
    if record["entity"].as_str().is_none_or(str::is_empty) || !record["status"].is_string() {
        return Err(ToolFailure::new(
            "MCP_INTERNAL_ERROR",
            "Invalid data source metadata.",
        ));
    }
    let mut output = json!({});
    for key in PUBLIC_FIELDS {
        if let Some(value) = record.get(key).filter(|value| !value.is_null()) {
            output[key] = value.clone();
        }
    }
    let queries: Vec<String> = record["custom_sql"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|sql| {
            if contains_sensitive_text(sql) {
                return crate::safety::REDACTED_DESCRIPTION.to_owned();
            }
            sql.chars().take(SQL_PREVIEW_CHARS).collect()
        })
        .collect();
    if !queries.is_empty() {
        output["custom_sql"] = json!(queries);
    }
    Ok(output)
}

fn messages(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|warning| warning["message"].as_str())
        .map(|message| {
            if contains_sensitive_text(message) {
                crate::safety::REDACTED_DESCRIPTION
            } else {
                message
            }
        })
        .take(MAX_TABLES)
        .collect()
}

pub(super) async fn list(
    client: &BackendClient,
    token: &str,
    project: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    client
        .get_projected(
            token,
            &["api", "projects", project, "data-sources"],
            &[],
            |value| {
                let mut listed = governance::page(&value["items"], "sources", args, source)?;
                for key in ["warnings", "advice"] {
                    let messages = messages(&value[key]);
                    if !messages.is_empty() {
                        listed[key] = json!(messages);
                    }
                }
                listed["next"] = json!("Test and load signed-in database tables. For missing logins use Connections in the web app. For a CSV or an unlisted table, use manage_data_sources action=model_tables then bind.");
                Ok(listed)
            },
        )
        .await
}

fn model_page(value: &Value, args: &Args) -> Result<Value, ToolFailure> {
    let tables = value["model_tables"].as_array().ok_or_else(|| ToolFailure::invalid_argument(
        "No physical model tables available. Check author and manage_connections permissions or use create for a new table."
    ))?;
    let mut result = if let Some(entity) = args.get("entity").and_then(Value::as_str) {
        let table = tables.iter().find(|t| t["entity"] == entity).ok_or_else(||ToolFailure::invalid_argument(
            "Unknown table. Call model_tables without entity and use the exact entity name."
        ))?;
        let mut result = governance::page(&table["columns"], "columns", args, |column| {
            Ok(json!({
                "name": column["name"], "aliases": column["aliases"], "data_type":column["data_type"], "nullable":column["nullable"],
            }))
        })?;
        result["entity"] = json!(entity);
        result["next"] = json!(
            "Read all columns using next_offset as offset. Then bind a CSV with all headers, matching names or aliases ignoring case. Existing rows will be replaced in a draft."
        );
        result
    } else {
        let loaded = value["sources"]
            .as_array()
            .ok_or_else(super::invalid_response)?;
        let mut result = governance::page(&value["model_tables"], "tables", args, |table| {
            let source = loaded.iter().find(|s| s["id"] == table["entity"]);
            Ok(
                json!({"entity":table["entity"],"loaded":source.is_some(),"rows":source.map(|s|&s["row_count"])}),
            )
        })?;
        result["next"] = json!(
            "Call model_tables with one unloaded entity to get its CSV headers. Use next_offset as offset for more tables."
        );
        result
    };
    result["base_version"] = value["base_version"].clone();
    result["base_checksum"] = value["base_checksum"].clone();
    if value["status"] == "requires_snapshot_backfill" {
        result["next"] = json!("Convert existing data to managed snapshots before importing.");
    }
    Ok(result)
}

pub(super) async fn model_tables(
    client: &BackendClient,
    token: &str,
    project: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    client
        .get_projected(
            token,
            &["api", "projects", project, "tabular-sources"],
            &[],
            |value| model_page(value, args),
        )
        .await
}

pub(super) async fn test(
    client: &BackendClient,
    token: &str,
    project: &str,
    body: &Value,
) -> Result<Value, ToolFailure> {
    client
        .with_timeout(MAX_LOAD)
        .request_json(
            token,
            Method::POST,
            &["api", "projects", project, "data-sources", "test"],
            &[],
            Some(body),
        )
        .await
}

pub(super) async fn load(
    client: &BackendClient,
    token: &str,
    project: &str,
    body: &Value,
    key: &str,
) -> Result<Value, ToolFailure> {
    client
        .with_timeout(MAX_LOAD)
        .submit(
            token,
            &["api", "projects", project, "data-sources", "load"],
            body,
            key,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_discovery_distinguishes_empty_snapshots_from_unloaded_tables() {
        let value = json!({"base_version":3,"base_checksum":"b".repeat(64),"sources":[{"id":"A","row_count":0}],
            "model_tables":[{"entity":"A"},{"entity":"B","columns":[{"name":"code","aliases":["Key"],"data_type":"string","nullable":false}]}]});
        let mut args = Args::new();
        let list = model_page(&value, &args).unwrap();
        assert_eq!(list["tables"][0]["loaded"], true);
        assert_eq!(list["tables"][1]["loaded"], false);
        args.insert("entity".into(), json!("B"));
        let schema = model_page(&value, &args).unwrap();
        assert_eq!(schema["base_version"], 3);
        assert_eq!(schema["columns"][0]["aliases"], json!(["Key"]));
    }

    #[test]
    fn listed_sources_never_carry_logins_or_embedded_secrets() {
        let listed = source(&json!({
            "entity": "Orders", "status": "loaded", "username": "reader", "password": "hidden",
            "host": "db.example.com", "port": 5432, "loaded_rows": 3, "loaded_at": null,
            "custom_sql": ["select 1", "select dblink('password=hunter2 host=x')"]
        }))
        .unwrap();
        assert_eq!(
            listed,
            json!({
                "entity": "Orders", "status": "loaded", "host": "db.example.com", "port": 5432,
                "loaded_rows": 3,
                "custom_sql": ["select 1", crate::safety::REDACTED_DESCRIPTION]
            })
        );
        assert!(source(&json!({"entity": "", "status": "loaded"})).is_err());
    }

    #[test]
    fn a_load_names_between_one_and_fifty_tables() {
        assert!(valid_tables(&json!(["Orders", "Clientes 2024"])));
        for refused in [
            json!([]),
            json!([" "]),
            json!([1]),
            json!("Orders"),
            json!(vec!["x"; MAX_TABLES + 1]),
        ] {
            assert!(!valid_tables(&refused), "{refused}");
        }
    }
}
