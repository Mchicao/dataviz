use pbip_exporter::model::{ErrorCode, JoinKeyMode, PROTOCOL, SemanticModel};
use pbip_exporter::process_request;
use pbip_exporter::tmdl::render_relationships_tmdl;
use serde_json::{Value, json};

fn relationship(name: &str, active: bool, join_key_mode: Option<&str>) -> Value {
    let mut rel = json!({
        "name": name,
        "from_entity": "Sales",
        "from_fields": ["Order Date"],
        "to_entity": "Calendar",
        "to_fields": ["Date"],
        "active": active,
    });
    if let Some(mode) = join_key_mode {
        rel["join_key_mode"] = json!(mode);
    }
    rel
}

fn model(relationships: Value) -> Value {
    json!({"schema_version": "2.0.0", "name": "m", "relationships": relationships})
}

fn render(relationships: Value) -> String {
    let model: SemanticModel = serde_json::from_value(model(relationships)).unwrap();
    let (tmdl, notes) = render_relationships_tmdl(&model);
    assert!(notes.is_empty());
    tmdl
}

#[test]
fn exact_relationship_omits_join_on_date_behavior() {
    let expected =
        "relationship 'r_exact'\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n";
    assert_eq!(
        render(json!([relationship("r_exact", true, None)])),
        expected
    );
    assert_eq!(
        render(json!([relationship("r_exact", true, Some("exact"))])),
        expected
    );
    let model: SemanticModel =
        serde_json::from_value(model(json!([relationship("r_exact", true, None)]))).unwrap();
    assert_eq!(model.relationships[0].join_key_mode, JoinKeyMode::Exact);
}

#[test]
fn date_part_relationship_emits_date_part_only_before_columns() {
    assert_eq!(
        render(json!([
            relationship("r_date", true, Some("date_part")),
            relationship("r_inactive", false, Some("date_part")),
        ])),
        "relationship 'r_date'\n\tjoinOnDateBehavior: datePartOnly\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n\nrelationship 'r_inactive'\n\tisActive: false\n\tjoinOnDateBehavior: datePartOnly\n\tfromColumn: Sales.'Order Date'\n\ttoColumn: Calendar.Date\n"
    );
}

#[test]
fn unknown_join_key_mode_fails_closed() {
    for mode in ["dateAndTime", "datePartOnly", "DATE_PART", ""] {
        let request = json!({
            "protocol": PROTOCOL,
            "operation": "build_project",
            "model": model(json!([relationship("r_bad", true, Some(mode))])),
        });
        let error = process_request(&serde_json::to_vec(&request).unwrap()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput);
        assert!(
            error.message.contains("unknown variant"),
            "{mode}: {}",
            error.message
        );
    }
}
