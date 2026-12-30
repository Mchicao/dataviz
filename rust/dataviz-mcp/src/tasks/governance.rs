use super::{Args, BackendClient, ToolFailure, Value, json};

fn invalid() -> ToolFailure {
    ToolFailure::new("MCP_INTERNAL_ERROR", "Invalid governance metadata.")
}

fn metadata(value: &Value, fields: &[&str]) -> Result<Value, ToolFailure> {
    let mut output = json!({});
    for &key in fields {
        if let Some(item) = value.get(key) {
            if !matches!(
                item,
                Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
            ) {
                return Err(invalid());
            }
            output[key] = item.clone();
        }
    }
    Ok(output)
}

fn connection(record: &Value, project: &str, source: Option<&str>) -> Result<Value, ToolFailure> {
    let id = record["source_id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    if record["project_id"] != project || source.is_some_and(|expected| expected != id) {
        return Err(invalid());
    }
    metadata(
        record,
        &[
            "project_id",
            "source_id",
            "binding_generation",
            "created_at",
            "updated_at",
        ],
    )
}

pub(super) fn page(
    records: &Value,
    field: &str,
    args: &Args,
    project: impl Fn(&Value) -> Result<Value, ToolFailure>,
) -> Result<Value, ToolFailure> {
    let records = records.as_array().ok_or_else(invalid)?;
    let offset = usize::try_from(args.get("offset").and_then(Value::as_u64).unwrap_or(0))
        .map_err(|_| invalid())?;
    let limit = usize::try_from(args.get("limit").and_then(Value::as_u64).unwrap_or(10))
        .map_err(|_| invalid())?;
    let items = records
        .iter()
        .skip(offset)
        .take(limit)
        .map(project)
        .collect::<Result<Vec<_>, _>>()?;
    let next = offset.saturating_add(items.len());
    let mut result = json!({field:items});
    if next < records.len() {
        result["next_offset"] = json!(next);
    }
    Ok(result)
}

pub(super) async fn connections(
    client: &BackendClient,
    token: &str,
    project: &str,
    source: Option<&str>,
    args: &Args,
) -> Result<Value, ToolFailure> {
    let mut path = vec!["api", "projects", project, "connector-credentials"];
    if let Some(id) = source {
        path.push(id);
    }
    client
        .get_projected(token, &path, &[], |value| {
            if source.is_some() {
                return connection(value, project, source);
            }
            page(&value["credentials"], "connections", args, |item| {
                connection(item, project, None)
            })
        })
        .await
}

pub(super) fn candidate(value: &Value) -> Result<Value, ToolFailure> {
    if value["id"].as_str().is_none_or(str::is_empty) || !value["target_version"].is_u64() {
        return Err(invalid());
    }
    metadata(
        value,
        &[
            "id",
            "project_id",
            "target_version",
            "expected_published_version",
            "kind",
            "target_checksum",
            "diff_sha256",
            "requested_at",
        ],
    )
}

fn summarize(value: &Value, id: &str) -> Result<Value, ToolFailure> {
    let candidate = candidate(&value["candidate"])?;
    if candidate["id"] != id || candidate["diff_sha256"] != value["diff_sha256"] {
        return Err(invalid());
    }
    let mut summary = metadata(value, &["published_version", "diff_sha256"])?;
    summary["candidate"] = candidate;
    summary["diff_redacted"] = json!(true);
    let before = &value["diff"]["base"]["ir"];
    let after = &value["diff"]["target"]["ir"];
    if after.is_object() {
        let sections = ["semantic", "presentation", "interaction"]
            .into_iter()
            .filter(|section| before.get(*section) != after.get(*section))
            .collect::<Vec<_>>();
        summary["changed_sections"] = json!(sections);
    }
    let changes = &value["diff"]["data_changes"];
    if let Some(comparison @ ("verified" | "initial" | "unverifiable")) =
        changes["comparison"].as_str()
    {
        summary["comparison"] = json!(comparison);
        if let Some(sources) = changes["sources"].as_array() {
            let mut counts = json!({"added":0,"removed":0,"modified":0,"unchanged":0});
            for source in sources {
                let change = source["change"].as_str().ok_or_else(invalid)?;
                let count = counts[change].as_u64().ok_or_else(invalid)?;
                counts[change] = json!(count + 1);
            }
            summary["source_counts"] = counts;
        }
    }
    Ok(summary)
}

fn listed(value: &Value, fields: &[&str]) -> Result<Value, ToolFailure> {
    let items = value["items"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|item| metadata(item, fields))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"items": items}))
}

pub(super) fn open_requests(value: &Value) -> Result<Value, ToolFailure> {
    listed(
        value,
        &[
            "candidate_id",
            "target_version",
            "kind",
            "requested_at",
            "status",
            "approved",
        ],
    )
}

const PROPOSAL: [&str; 11] = [
    "proposal_id",
    "status",
    "message",
    "base_version",
    "current",
    "destructive",
    "high_cost",
    "change_count",
    "created_at",
    "decided_at",
    "draft_version_id",
];

pub(super) fn proposals(value: &Value) -> Result<Value, ToolFailure> {
    listed(value, &PROPOSAL)
}

pub(super) fn proposal(value: &Value, id: &str) -> Result<Value, ToolFailure> {
    let found = value["items"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .find(|item| item["proposal_id"] == id)
        .ok_or_else(|| {
            ToolFailure::new(
                "MCP_RESOURCE_UNAVAILABLE",
                "Proposal unavailable. Take proposal_id from list_proposals.",
            )
        })?;
    let mut summary = metadata(found, &PROPOSAL)?;
    let changes = found["changes"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|change| metadata(change, &["kind", "target", "name", "title"]))
        .collect::<Result<Vec<_>, _>>()?;
    summary["changes"] = json!(changes);
    Ok(summary)
}

pub(super) async fn review(
    client: &BackendClient,
    token: &str,
    id: &str,
) -> Result<Value, ToolFailure> {
    client
        .get_projected(
            token,
            &["api", "publication-candidates", id],
            &[],
            |value| summarize(value, id),
        )
        .await
}
