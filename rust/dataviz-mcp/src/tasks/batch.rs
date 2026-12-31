use super::{
    Args, BackendClient, Method, Tool, ToolFailure, Value, field, json, make_tool, validate_path_id,
};
use crate::safety::{CALLER_IDENTITY_FIELDS, scan_authoring_carriers};
use std::sync::Arc;

const MAX_BATCH: usize = 32;
pub(crate) const QUERY_EXAMPLE: &str = r#"{"from_datasource":"Orders","select":[{"alias":"Region","expression":{"kind":"field_ref","name":"Region"}},{"alias":"Sales","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Sales"}]}}],"group_by":[{"kind":"field_ref","name":"Region"}],"filters":[{"op":"eq","expression":{"kind":"field_ref","name":"Segment"},"values":["Consumer"]}],"sort_by":[{"expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Sales"}]},"direction":"desc"}],"limit":10}"#;

pub(crate) fn tool() -> Tool {
    let mut tool = make_tool(
        "analysis_query",
        "Run typed analysis",
        "Use project_id and query for rows and a snapshot, or version_id and queries ([QuerySpec, ...]) for an ordered batch without snapshots. eq takes one value, in takes several. has_more means rows remain beyond limit. Use analysis_answer for questions.",
        json!({
            "project_id":{"type":"string"},
            "idempotency_key":{"type":"string","minLength":1,"maxLength":255,"description":"Reuse only when retrying the same snapshot request."},
            "query":{"type":"object","required":["from_datasource"],"description":format!("QuerySpec: from_datasource, select, filters, group_by, sort_by, limit. Take names from analysis_context; use measure_ref for its metrics. Expression kinds: literal, field_ref, parameter_ref, measure_ref, unary, binary, func, agg, modify, conditional, lod, window, lookup_map, set_membership. Example: {QUERY_EXAMPLE}")},
            "version_id":{"anyOf":[{"type":"string"},{"type":"null"}]},
            "queries":{"type":"array","minItems":1,"maxItems":MAX_BATCH,"items":{"type":"object","description":"QuerySpec, same shape as query","required":["from_datasource"],"properties":{"from_datasource":{"type":"string","minLength":1}}}}
        }),
        &[],
        false,
    );
    Arc::make_mut(&mut tool.input_schema).insert("oneOf".into(),json!([
        {"required":["project_id","query","idempotency_key"],"not":{"required":["queries"]}},
        {"required":["version_id","queries"],"properties":{"version_id":{"type":"string","minLength":1}},"not":{"anyOf":[{"required":["query"]},{"required":["project_id"]}]}}
    ]));
    tool
}

pub(super) fn safe_fields(value: &Value, token: &str) -> bool {
    match value {
        Value::Object(map) => map.iter().all(|(key, child)| {
            let lower = key.to_ascii_lowercase();
            !CALLER_IDENTITY_FIELDS.contains(&lower.as_str())
                && !matches!(
                    lower.as_str(),
                    "principal"
                        | "principal_id"
                        | "user_id"
                        | "actor_id"
                        | "identity"
                        | "rls_identity"
                        | "authorization"
                )
                && (token.is_empty() || !key.contains(token))
                && safe_fields(child, token)
        }),
        Value::Array(items) => items.iter().all(|item| safe_fields(item, token)),
        Value::String(s) => token.is_empty() || !s.contains(token),
        _ => true,
    }
}

fn expression(value: &Value) -> bool {
    matches!(
        value["kind"].as_str(),
        Some(
            "literal"
                | "field_ref"
                | "parameter_ref"
                | "measure_ref"
                | "unary"
                | "binary"
                | "func"
                | "agg"
                | "modify"
                | "conditional"
                | "lod"
                | "window"
                | "lookup_map"
                | "set_membership"
        )
    ) && value.get("children").is_none_or(|children| {
        children
            .as_array()
            .is_some_and(|items| items.iter().all(expression))
    })
}

pub(crate) fn typed_query(value: &Value) -> bool {
    value["from_datasource"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty())
        && value.as_object().is_some_and(|query| {
            query.iter().all(|(key, item)| match key.as_str() {
                "from_datasource" => true,
                "facts" => item
                    .as_array()
                    .is_some_and(|names| names.iter().all(Value::is_string)),
                "parameters" => item.is_object(),
                "offset" | "limit" => item.is_null() || item.is_u64(),
                "omit_blank_rows" | "blanks_as_zero" => item.is_boolean(),
                "group_by" => item
                    .as_array()
                    .is_some_and(|items| items.iter().all(expression)),
                "select" | "filters" | "selections" | "sort_by" => {
                    item.as_array().is_some_and(|items| {
                        items.iter().all(|entry| expression(&entry["expression"]))
                    })
                }
                _ => false,
            })
        })
}

fn validate<'a>(args: &'a Args, token: &str) -> Result<(&'a str, &'a Value), ToolFailure> {
    let invalid = || {
        ToolFailure::invalid_argument(format!(
            "Provide version_id and 1 to 32 typed QuerySpecs in queries only. A QuerySpec accepts only from_datasource, select, filters, selections, group_by, sort_by, limit, offset, parameters, facts, omit_blank_rows and blanks_as_zero. QuerySpec example: {QUERY_EXAMPLE}"
        ))
    };
    let version = field(args, "version_id")?;
    let queries = args.get("queries").ok_or_else(invalid)?;
    if args.len() != 2
        || validate_path_id(version, "version_id")? != version
        || super::contains_sensitive_text(version)
        || (!token.is_empty() && version.contains(token))
        || !queries.as_array().is_some_and(|items| {
            (1..=MAX_BATCH).contains(&items.len()) && items.iter().all(typed_query)
        })
        || !safe_fields(queries, token)
    {
        return Err(invalid());
    }
    scan_authoring_carriers(queries, "queries").map_err(|_| invalid())?;
    Ok((version, queries))
}

pub(crate) async fn execute(
    client: &BackendClient,
    token: &str,
    args: &Args,
) -> Result<Value, ToolFailure> {
    let (version, queries) = validate(args, token)?;
    client
        .request_json(
            token,
            Method::POST,
            &["api", "versions", version, "queries"],
            &[],
            Some(&json!({"queries":queries})),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_queries_accept_the_blank_flags_as_booleans() {
        for key in ["omit_blank_rows", "blanks_as_zero"] {
            let mut query = json!({"from_datasource":"Orders"});
            query[key] = json!(true);
            assert!(typed_query(&query));
            query[key] = json!("yes");
            assert!(!typed_query(&query));
        }
    }
}
