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

#[test]
fn blended_measures_become_findings_instead_of_dax() {
    let node = |kind: &str, name: &str, entity: &str, children: Value| json!({"kind": kind, "name": name, "entity": entity, "children": children});
    let sum = |entity: &str, name: &str| {
        let column = node("field_ref", name, entity, json!([]));
        node("agg", "sum", "", json!([column]))
    };
    let blend = node(
        "modify",
        "blend",
        "Targets",
        json!([sum("Targets", "Goal")]),
    );
    let double = node("measure_ref", "Blended", "", json!([]));
    let metric = |name: &str, expression: Value| json!({"name": name, "entity": "Sales", "expression": expression});
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "Sales", "fields": [{"name": "Amount", "data_type": "decimal"}]}],
            "metrics": [
                metric("Total", sum("Sales", "Amount")),
                metric("Again", double),
                metric("Blended", blend),
            ],
        },
        "datasets": {"Sales": {"name": "Sales", "columns": ["Amount"], "rows": [[1]]}},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let files = output["project"]["files"].to_string();
    assert!(files.contains("Total"));
    assert!(!files.contains("Blended") && !files.contains("Again"));
    let findings: Vec<&str> = output["project"]["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["category"] == "blended_measure")
        .map(|finding| finding["source"].as_str().unwrap())
        .collect();
    assert_eq!(findings, ["Again", "Blended"]);
}

#[test]
fn context_filters_warn_only_when_combined_with_fixed_totals_in_the_same_visual() {
    let node = |kind: &str, name: &str, entity: &str, children: Value| json!({"kind": kind, "name": name, "entity": entity, "children": children});
    let sum_amount = node(
        "agg",
        "sum",
        "",
        json!([node("field_ref", "Amount", "Sales", json!([]))]),
    );
    let fixed_total = node(
        "lod",
        "fixed",
        "",
        json!([
            sum_amount.clone(),
            node("field_ref", "Region", "Sales", json!([]))
        ]),
    );
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "origin": "tableau",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{
                "name": "Sales",
                "fields": [
                    {"name": "Region", "data_type": "string"},
                    {"name": "Amount", "data_type": "decimal"},
                    {"name": "FixedCalc", "data_type": "decimal", "expression": fixed_total.clone()},
                ],
            }],
            "metrics": [
                {"name": "Plain", "entity": "Sales", "expression": sum_amount},
                {"name": "FixedTotal", "entity": "Sales", "expression": fixed_total},
                {"name": "FixedRatio", "entity": "Sales", "expression": node("measure_ref", "FixedTotal", "", json!([]))},
            ],
            "filters": [
                {
                    "name": "ctx_on_a",
                    "target": node("field_ref", "Region", "Sales", json!([])),
                    "operator": "in",
                    "values": ["North"],
                    "applies_to": ["visual:vis_fixed_ctx", "visual:vis_plain_ctx", "visual:vis_calc_ctx", "visual:vis_ref_ctx"],
                    "context": true,
                },
                {
                    "name": "regular_on_b",
                    "target": node("field_ref", "Region", "Sales", json!([])),
                    "operator": "in",
                    "values": ["South"],
                    "applies_to": ["visual:vis_fixed_regular"],
                    "context": false,
                },
            ],
        },
        "datasets": {"Sales": {"name": "Sales", "columns": ["Region", "Amount"], "rows": [["North", 10]]}},
        "presentation": {
            "schema_version": "1.0.0",
            "pages": [{
                "page_id": "p1",
                "name": "Overview",
                "visuals": [
                    {"visual_id": "vis_fixed_ctx", "intent": "bar", "bindings": [{"binding_id": "b1", "field_name": "FixedTotal", "role": "value"}]},
                    {"visual_id": "vis_ref_ctx", "intent": "bar", "bindings": [{"binding_id": "b2", "field_name": "FixedRatio", "role": "value"}]},
                    {"visual_id": "vis_calc_ctx", "intent": "bar", "bindings": [{"binding_id": "b3", "field_name": "FixedCalc", "role": "value"}]},
                    {"visual_id": "vis_plain_ctx", "intent": "bar", "bindings": [{"binding_id": "b4", "field_name": "Plain", "role": "value"}]},
                    {"visual_id": "vis_fixed_regular", "intent": "bar", "bindings": [{"binding_id": "b5", "field_name": "FixedTotal", "role": "value"}]},
                    {"visual_id": "vis_fixed_unfiltered", "intent": "bar", "bindings": [{"binding_id": "b6", "field_name": "FixedTotal", "role": "value"}]},
                ],
            }],
        },
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let findings: Vec<&str> = output["project"]["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["category"] == "context_filter")
        .map(|finding| finding["source"].as_str().unwrap())
        .collect();
    assert_eq!(findings, ["vis_fixed_ctx", "vis_ref_ctx", "vis_calc_ctx"]);
}
