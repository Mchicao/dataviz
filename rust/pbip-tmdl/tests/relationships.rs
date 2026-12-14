use dataviz_pbip_tmdl::{PROTOCOL, run};
use serde_json::{Value, json};

fn relationship(name: &str, active: bool, join_key_mode: &str) -> Value {
    json!({
        "name": name,
        "from_entity": "Sales",
        "from_fields": ["Order Date"],
        "to_entity": "Calendar",
        "to_fields": ["Date"],
        "cardinality": "many_to_one",
        "cross_filter": "single",
        "active": active,
        "join_key_mode": join_key_mode,
    })
}

fn render(relationships: Value) -> Value {
    let request = json!({
        "protocol": PROTOCOL,
        "op": "render_relationships_tmdl",
        "relationships": relationships,
        "escapes": {},
    });
    serde_json::from_slice(&run(&serde_json::to_vec(&request).unwrap())).unwrap()
}

#[test]
fn exact_relationship_omits_join_on_date_behavior() {
    let response = render(json!([relationship("r_exact", true, "exact")]));
    assert_eq!(response["status"], "ok");
    assert_eq!(
        response["tmdl"],
        "relationship 'r_exact'\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n"
    );
    assert_eq!(response["notes"], json!([]));
}

#[test]
fn date_part_relationship_emits_date_part_only_before_columns() {
    let response = render(json!([
        relationship("r_date", true, "date_part"),
        relationship("r_inactive", false, "date_part"),
    ]));
    assert_eq!(response["status"], "ok");
    assert_eq!(
        response["tmdl"],
        "relationship 'r_date'\n\tjoinOnDateBehavior: datePartOnly\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n\nrelationship 'r_inactive'\n\tisActive: false\n\tjoinOnDateBehavior: datePartOnly\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n"
    );
}

#[test]
fn unknown_join_key_mode_fails_closed() {
    let response = render(json!([
        relationship("r_exact", true, "exact"),
        relationship("r_bad", true, "dateAndTime"),
    ]));
    assert_eq!(response["status"], "oracle_error");
    assert_eq!(response["class"], "ValueError");
    assert_eq!(
        response["message"],
        "relationship 'r_bad': unsupported join_key_mode 'dateAndTime'"
    );
    assert!(response.get("tmdl").is_none());
}

#[test]
fn missing_join_key_mode_is_rejected() {
    let mut rel = relationship("r_exact", true, "exact");
    rel.as_object_mut().unwrap().remove("join_key_mode");
    let response = render(json!([rel]));
    assert_eq!(response["status"], "rejected");
    assert_eq!(response["reason"], "invalid_request_shape");
}
