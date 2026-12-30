use dataviz_semantic_authoring::value::{Equality, values_equal};

use super::*;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/three_ir.json")).unwrap()
}

fn parsed(document: &Value) -> CanonicalIr {
    CanonicalIr::parse(
        &document["semantic"],
        &document["presentation"],
        &document["interaction"],
    )
    .unwrap()
}

fn cross_error(change: impl FnOnce(&mut Value)) -> String {
    let mut document = fixture();
    change(&mut document);
    match validate_cross_ir_consistency(&parsed(&document)) {
        Ok(()) => "OK".to_owned(),
        Err(error) => error.message,
    }
}

#[test]
fn canonical_snapshot_matches_the_python_payload_and_checksum() {
    let document = fixture();
    let snapshot = canonical_ir_snapshot(
        Some(&document["semantic"]),
        Some(&document["presentation"]),
        Some(&document["interaction"]),
    )
    .unwrap();
    assert!(values_equal(
        &snapshot.payload,
        &document["payload"],
        Equality::Strict
    ));
    assert_eq!(Value::from(snapshot.checksum), document["checksum"]);
}

#[test]
fn incomplete_or_invalid_snapshots_are_publication_conflicts() {
    let document = fixture();
    let missing = canonical_ir_snapshot(Some(&document["semantic"]), None, None).unwrap_err();
    assert_eq!(
        missing.message,
        "The target version does not contain a complete canonical three-IR snapshot."
    );
    let invalid = canonical_ir_snapshot(
        Some(&json!({"unknown": 1})),
        Some(&document["presentation"]),
        Some(&document["interaction"]),
    )
    .unwrap_err();
    assert_eq!(
        invalid.message,
        "The target version contains an invalid canonical IR snapshot."
    );
    assert_eq!((missing.status, invalid.status), (409, 409));
}

type Edit = (&'static str, fn(&mut Value));

#[test]
fn interaction_targets_must_exist_in_the_presentation() {
    let cases: [Edit; 8] = [
        (
            "PresentationIR and InteractionIR belong to different documents.",
            |document| document["interaction"]["doc_id"] = json!("x"),
        ),
        (
            "InteractionIR references nonexistent presentation page(s): ['año', 'zeta']",
            |document| {
                let pages = document["interaction"]["pages"].as_array_mut().unwrap();
                pages.extend([json!({"page_id": "zeta"}), json!({"page_id": "año"})]);
            },
        ),
        (
            "Filter \"f'1\" references nonexistent visual(s): ['b', 'z']",
            |document| {
                document["interaction"]["pages"][0]["filters"] = json!([{
                    "filter_id": "f'1",
                    "name": "f",
                    "target_field": "Amount",
                    "operator": "in",
                    "values": [1],
                    "scope": "visual",
                    "target_visual_ids": ["z", "b", "bar"],
                }]);
            },
        ),
        (
            "Cross filter references nonexistent source visual 'gone'",
            |document| {
                document["interaction"]["pages"][0]["cross_filters"][0]["source_visual_id"] =
                    json!("gone");
            },
        ),
        (
            "Cross filter references nonexistent target visual(s): ['gone']",
            |document| {
                document["interaction"]["pages"][0]["cross_filters"][0]["target_visual_ids"] =
                    json!(["bar", "gone"]);
            },
        ),
        (
            "Drill references nonexistent target visual 'gone'",
            |document| {
                document["interaction"]["pages"][0]["drills"][0]["target_visual_id"] =
                    json!("gone");
            },
        ),
        (
            "Drill references nonexistent drill_through_page_id 'gone'",
            |document| {
                document["interaction"]["pages"][0]["drills"][0]["drill_through_page_id"] =
                    json!("gone");
            },
        ),
        (
            "Tooltip references nonexistent source visual 'gone'",
            |document| {
                document["interaction"]["pages"][0]["tooltips"][0]["source_visual_id"] =
                    json!("gone");
            },
        ),
    ];
    for (expected, change) in cases {
        assert_eq!(cross_error(change), expected);
    }
}

#[test]
fn bindings_resolve_only_unambiguous_fields_metrics_and_parameters() {
    let binding = |field: &'static str| {
        cross_error(move |document| {
            document["presentation"]["pages"][0]["visuals"][0]["bindings"][0]["field_name"] =
                json!(field);
        })
    };
    for valid in ["Sales.StoreId", "Top", "Región", "Body", "Revenue"] {
        assert_eq!(binding(valid), "OK", "{valid}");
    }
    for invalid in ["StoreId", "Nope", "Stores.Nope"] {
        assert_eq!(
            binding(invalid),
            format!("Visual 'bar' references nonexistent semantic field or metric '{invalid}'")
        );
    }
}

#[test]
fn authoring_operations_apply_to_each_document() {
    let base = parsed(&fixture());
    let semantic = json!({
        "kind": "add",
        "target": "parameter",
        "name": "Extra",
        "payload": {"name": "Extra", "data_type": "string"},
    });
    let presentation = json!({
        "kind": "remove", "target": "visual", "name": "detail", "page_id": "page-2",
    });
    let candidate = materialize_authoring_candidate(
        &base,
        &[Operation::parse(&semantic).unwrap()],
        &[PresentationOperation::parse(&presentation).unwrap()],
        &[],
    )
    .unwrap();
    let parameters: Vec<&str> = candidate
        .semantic
        .section(Target::Parameter)
        .iter()
        .map(|parameter| text(parameter, "name"))
        .collect();
    assert_eq!(parameters, ["Top", "Extra"]);
    assert!(items(&candidate.presentation["pages"][1], "visuals").is_empty());
    assert_eq!(candidate.interaction, base.interaction);
}

#[test]
fn snapshots_hold_the_numbers_the_database_returns() {
    let mut document = fixture();
    document["interaction"]["global_filters"][0]["values"] =
        serde_json::from_str("[1e16,1e300,-0.0]").unwrap();
    let snapshot = parsed(&document).snapshot().unwrap();
    let values = &snapshot.payload["interaction"]["global_filters"][0]["values"];
    assert_eq!(
        values.to_string(),
        format!("[10000000000000000.0,1{}.0,0.0]", "0".repeat(300))
    );
    let reread = parsed(&snapshot.payload).snapshot().unwrap();
    assert_eq!(reread.checksum, snapshot.checksum);
}

const SAVED_VALUE: &str = "Sentinel";

fn saved_action(id: &str, trigger: &str) -> Value {
    json!({
        "action_id": id, "trigger_source_id": trigger, "kind": "bookmark",
        "target_page_id": null, "target_url": null,
        "parameters": {"resets_data": true, "active_filters": [{
            "filter_id": format!("bookmark:{id}:0"), "name": "Region", "target_field": "Región",
            "operator": "in", "values": [SAVED_VALUE], "scope": "visual",
            "target_visual_ids": ["bar"],
        }]},
    })
}

pub(crate) fn report_with_saved_actions(intents: Value) -> CanonicalIr {
    let mut document = fixture();
    document["semantic"]["rls_intents"] = intents;
    let navigations = &mut document["interaction"]["pages"][0]["navigations"];
    let plain = navigations[0].clone();
    *navigations = json!([saved_action("a", "bar"), plain, saved_action("z", "notes")]);
    parsed(&document)
}

pub(crate) fn row_security() -> Value {
    json!([{
        "name": "r", "entity": "Stores", "roles": ["seller"],
        "expression": {"kind": "literal", "value": true, "data_type": "boolean"},
    }])
}

pub(crate) fn page_received_by_the_editor(base: &CanonicalIr) -> Value {
    let mut state = json!({"head": base.payload()});
    dataviz_semantic_authoring::interaction::withhold_saved_filters(&mut state);
    state["head"]["interaction"]["pages"][0].take()
}

pub(crate) fn interaction_edit(kind: &str, payload: &Value) -> InteractionOperation {
    let edit = json!({"kind": kind, "target": "page", "name": "page-1", "payload": payload});
    InteractionOperation::parse(&edit).unwrap()
}

fn saved_actions(
    base: &CanonicalIr,
    presentation: &[Value],
    interaction: &[InteractionOperation],
) -> Vec<String> {
    let presentation: Vec<_> = presentation
        .iter()
        .map(|operation| PresentationOperation::parse(operation).unwrap())
        .collect();
    let candidate = materialize_authoring_candidate(base, &[], &presentation, interaction).unwrap();
    validate_cross_ir_consistency(&candidate).unwrap();
    let page = items(&candidate.interaction, "pages").first();
    page.map_or(&[][..], |page| items(page, "navigations"))
        .iter()
        .map(|action| {
            let id = text(action, "action_id").to_owned();
            if let Some(stored) = items(&base.interaction["pages"][0], "navigations")
                .iter()
                .find(|stored| stored["action_id"] == action["action_id"])
            {
                assert_eq!(action, stored);
            }
            id
        })
        .collect()
}

#[test]
fn saving_a_secured_page_keeps_the_actions_withheld_from_its_editor() {
    let base = report_with_saved_actions(row_security());
    let mut page = page_received_by_the_editor(&base);
    assert!(!page.to_string().contains(SAVED_VALUE));
    assert_eq!(items(&page, "navigations").len(), 1);
    page["tooltips"] = json!([]);
    let edit = interaction_edit("update", &page);
    assert_eq!(saved_actions(&base, &[], &[edit]), ["a", "n", "z"]);
    page["navigations"] = json!([]);
    let edit = interaction_edit("update", &page);
    assert_eq!(saved_actions(&base, &[], &[edit]), ["a", "z"]);
    let removed = interaction_edit("remove", &Value::Null);
    assert_eq!(saved_actions(&base, &[], &[removed]), ["a", "z"]);
}

#[test]
fn an_author_can_delete_or_replace_a_button_with_a_withheld_action() {
    let base = report_with_saved_actions(row_security());
    let mut page = page_received_by_the_editor(&base);
    let deleted = json!({
        "kind": "remove", "target": "visual", "name": "notes", "page_id": "page-1",
    });
    page["cross_filters"] = json!([]);
    let edit = interaction_edit("update", &page);
    assert_eq!(saved_actions(&base, &[deleted], &[edit]), ["a", "n"]);
    let page_removal = json!({"kind": "remove", "target": "page", "name": "page-1"});
    let removed = interaction_edit("remove", &Value::Null);
    assert!(saved_actions(&base, &[page_removal], &[removed]).is_empty());
    page["navigations"] = json!([{
        "action_id": "new", "trigger_source_id": "bar", "kind": "back",
    }]);
    let edit = interaction_edit("update", &page);
    assert_eq!(saved_actions(&base, &[], &[edit]), ["z", "new"]);
}

#[test]
fn an_author_who_sees_a_saved_action_can_delete_it() {
    let base = report_with_saved_actions(json!([]));
    let mut page = page_received_by_the_editor(&base);
    assert!(page.to_string().contains(SAVED_VALUE));
    page["navigations"].as_array_mut().unwrap().remove(0);
    let edit = interaction_edit("update", &page);
    assert_eq!(saved_actions(&base, &[], &[edit]), ["n", "z"]);
}
