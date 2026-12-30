use dataviz_service_query_planner::{PROTOCOL, run};
use serde_json::{Value, json};

fn plan_with_limits(
    max_limit: Option<u64>,
    default_limit: Option<u64>,
    limit: Option<u64>,
) -> Value {
    let request = json!({
        "protocol": PROTOCOL,
        "op": "plan",
        "nodes": [["field_ref", "a", "", []]],
        "raw_attributes": [[], []],
        "policy": {
            "allowed_datasources": [],
            "allowed_fields": [],
            "denied_fields": [],
            "max_limit": max_limit,
            "default_limit": default_limit,
            "require_non_empty_select": false,
            "reject_raw_expressions": true
        },
        "from_datasource": "Orders",
        "limit": limit,
        "select": [["", 0]],
        "filters": [],
        "selections": [],
        "group_by": []
    });
    let raw = serde_json::to_vec(&request).unwrap();
    serde_json::from_slice(&run(&raw)).unwrap()
}

#[test]
fn omitted_limit_applies_max_limit_when_default_limit_is_none() {
    let response = plan_with_limits(Some(1000), None, None);
    assert_eq!(response["status"], "ok");
    assert_eq!(response["result"]["limit"], 1000);
    assert_eq!(
        response["result"]["applied"],
        json!(["max_limit applied: 1000"])
    );
}

#[test]
fn default_limit_exceeding_max_limit_is_clamped_without_rejecting_policy() {
    let omitted = plan_with_limits(Some(100), Some(250), None);
    assert_eq!(omitted["status"], "ok");
    assert_eq!(omitted["result"]["limit"], 100);
    assert_eq!(
        omitted["result"]["applied"],
        json!(["limit clamped: 250 -> 100"])
    );

    let explicit = plan_with_limits(Some(100), Some(250), Some(50));
    assert_eq!(explicit["status"], "ok");
    assert_eq!(explicit["result"]["limit"], 50);
    assert_eq!(explicit["result"]["applied"], json!([]));
}
