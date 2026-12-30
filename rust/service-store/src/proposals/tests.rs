use super::*;

fn relationship() -> Operation {
    Operation::parse(&json!({
        "kind": "add",
        "target": "relationship",
        "name": "r",
        "payload": {
            "name": "r",
            "from_entity": "A",
            "from_fields": ["x"],
            "to_entity": "B",
            "to_fields": ["y"],
        },
    }))
    .unwrap()
}

fn proposal() -> Proposal {
    let removed = json!({"kind": "remove", "target": "metric", "name": "Total"});
    let visual = json!({"kind": "remove", "target": "visual", "name": "v1", "page_id": "p1"});
    let page = json!({"kind": "remove", "target": "page", "name": "p1"});
    Proposal {
        proposal_id: "c".repeat(32),
        doc_id: "doc-1".to_owned(),
        tenant_id: "tenant-a".to_owned(),
        project_id: "project-a".to_owned(),
        base_version: 2,
        base_checksum: "a".repeat(64),
        head_checksum: "a".repeat(64),
        message: "m".to_owned(),
        author: "ana".to_owned(),
        origin: ProposalOrigin::ExternalAgent,
        status: PENDING.to_owned(),
        created_at: "2026-01-01T00:00:00+00:00".to_owned(),
        semantic_ops: vec![relationship(), Operation::parse(&removed).unwrap()],
        presentation_ops: vec![PresentationOperation::parse(&visual).unwrap()],
        interaction_ops: vec![InteractionOperation::parse(&page).unwrap()],
        candidate: Some(
            CanonicalIr::parse(
                &json!({"schema_version": "2.0.0", "name": "m"}),
                &json!({"schema_version": "1.0.0", "doc_id": "doc-1"}),
                &json!({"schema_version": "1.1.0", "doc_id": "doc-1"}),
            )
            .unwrap(),
        ),
    }
}

#[test]
fn proposal_digests_match_the_python_authority() {
    let external = proposal();
    let prepared = external.prepare().unwrap();
    assert_eq!(
        prepared.candidate_checksum,
        "b704ef3817883db51750a457c65b7ad8917984ebefa0cd4464f6c6066361cb6b"
    );
    assert_eq!(
        prepared.digest,
        "bc814e7afe326fed9a76c8778799ba794d2fc3704cfb7277d889ee3be5deccc2"
    );
    assert_eq!(external.sha256().unwrap(), prepared.digest);
    let native = Proposal {
        origin: ProposalOrigin::NativeAgent,
        ..external
    };
    assert_eq!(
        native.sha256().unwrap(),
        "023408e44d9a4a36e1327cf89835b5c179c85df843e0e45c06552124a9c875ab"
    );
}

fn rejection(proposal: &Proposal) -> String {
    match proposal.prepare() {
        Ok(_) => String::new(),
        Err(error) => error.message,
    }
}

#[test]
fn unsafe_proposals_are_rejected_before_storage() {
    let decided = Proposal {
        status: APPROVED.to_owned(),
        ..proposal()
    };
    assert_eq!(
        rejection(&decided),
        "Only pending agent proposals can be persisted."
    );
    let anonymous = Proposal {
        author: "  ".to_owned(),
        ..proposal()
    };
    assert_eq!(
        rejection(&anonymous),
        "A durable proposal requires an authenticated author."
    );
    let rls = json!({"kind": "remove", "target": "rls_intent", "name": "policy"});
    let policy = Proposal {
        semantic_ops: vec![Operation::parse(&rls).unwrap()],
        ..proposal()
    };
    assert_eq!(
        rejection(&policy),
        "Agent proposals cannot mutate semantic RLS policy without a dedicated security capability."
    );
    let mismatched = Proposal {
        doc_id: "other".to_owned(),
        ..proposal()
    };
    assert_eq!(
        rejection(&mismatched),
        "Proposal document identity does not match its candidate IRs."
    );
}

fn stored(proposal: &Proposal) -> StoredProposal {
    let prepared = proposal.prepare().unwrap();
    StoredProposal {
        proposal_id: proposal.proposal_id.clone(),
        project_id: proposal.project_id.clone(),
        base_version: proposal.base_version,
        base_checksum: Some(proposal.base_checksum.clone()),
        head_checksum: Some(proposal.head_checksum.clone()),
        payload: prepared.payload,
        digest: prepared.digest,
        author: proposal.author.clone(),
        status: PENDING.to_owned(),
        decided_by: None,
        draft_version_id: None,
    }
}

#[test]
fn approval_requires_separation_integrity_and_confirmation() {
    let row = stored(&proposal());
    assert!(row.validate_identity("luis").is_ok());
    let own = row.validate_identity("ana").unwrap_err();
    assert_eq!(
        (own.status, own.code.as_str()),
        (409, "PROPOSAL_SELF_APPROVAL")
    );
    let native = stored(&Proposal {
        origin: ProposalOrigin::NativeAgent,
        ..proposal()
    });
    assert!(native.validate_identity("ana").is_ok());
    assert_eq!(
        row.validate_confirmations(false, false).unwrap_err().code,
        "PROPOSAL_CONFIRMATION_REQUIRED"
    );
    assert!(row.validate_confirmations(true, false).is_ok());
    let mut tampered = stored(&proposal());
    tampered.payload["identity"]["message"] = json!("changed");
    assert_eq!(
        tampered.validate_identity("luis").unwrap_err().message,
        "Stored proposal immutable identity was tampered with."
    );
}

#[test]
fn unreadable_operations_are_listed_as_high_cost_and_never_approved() {
    let mut row = stored(&proposal());
    assert!(!listed_high_cost(&row.payload["identity"]));
    assert!(!listed_high_cost(&json!({})));
    for unreadable in [
        json!(null),
        json!({}),
        json!([1]),
        json!([{"kind": "retired"}]),
    ] {
        row.payload["identity"]["presentation_ops"] = unreadable;
        assert!(listed_high_cost(&row.payload["identity"]));
        let refusal = row.validate_confirmations(true, true).unwrap_err();
        assert_eq!(
            (refusal.status, refusal.message.as_str()),
            (409, "Stored proposal operations are invalid.")
        );
    }
}

#[test]
fn tampered_candidates_never_become_drafts() {
    let mut row = stored(&proposal());
    row.payload["candidate"]["semantic"]["name"] = json!("other");
    let Err(error) = row.candidate() else {
        unreachable!("a tampered candidate must be rejected");
    };
    assert_eq!(
        error.message,
        "Stored proposal candidate was tampered with."
    );
}

#[test]
fn proposal_digests_cover_the_numbers_the_database_returns() {
    let limit = json!({
        "kind": "add",
        "target": "parameter",
        "name": "Limit",
        "payload": {
            "name": "Limit",
            "data_type": "decimal",
            "allowed_values": serde_json::from_str::<Value>("[1e16,1e300,-0.0]").unwrap(),
        },
    });
    let mut original = proposal();
    original.semantic_ops = vec![Operation::parse(&limit).unwrap()];
    let digest = original.sha256().unwrap();
    let normalized = original.normalized();
    let values = &normalized.semantic_ops[0].payload.as_ref().unwrap()["allowed_values"];
    assert_eq!(
        values.to_string(),
        format!("[10000000000000000.0,1{}.0,0.0]", "0".repeat(300))
    );
    assert_eq!(normalized.sha256().unwrap(), digest);
    assert_eq!(
        canonical_sha256(&stored(&normalized).payload["identity"]).unwrap(),
        digest
    );
}

#[test]
fn proposals_for_a_secured_page_keep_the_actions_withheld_from_their_author() {
    use crate::ir::tests::{
        interaction_edit, page_received_by_the_editor, report_with_saved_actions, row_security,
    };
    let base = report_with_saved_actions(row_security())
        .snapshot()
        .unwrap();
    let mut page = page_received_by_the_editor(&base.ir);
    page["tooltips"] = json!([]);
    let mut candidate = base.ir.clone();
    candidate.interaction["pages"][0] = page.clone();
    let stored = StoredIr {
        semantic: Some(base.payload["semantic"].clone()),
        presentation: Some(base.payload["presentation"].clone()),
        interaction: Some(base.payload["interaction"].clone()),
    };
    let edited = Proposal {
        doc_id: "d".to_owned(),
        base_checksum: base.checksum.clone(),
        head_checksum: base.checksum.clone(),
        semantic_ops: Vec::new(),
        presentation_ops: Vec::new(),
        interaction_ops: vec![interaction_edit("update", &page)],
        candidate: Some(candidate),
        ..proposal()
    }
    .normalized();
    let kept = edited.keeping_withheld_actions(&stored).unwrap();
    let saved = kept.candidate.as_ref().unwrap();
    assert_eq!(
        saved.interaction["pages"][0]["navigations"],
        base.payload["interaction"]["pages"][0]["navigations"]
    );
    assert_eq!(saved.interaction["pages"][0]["tooltips"], json!([]));
    let prepared = kept.prepare().unwrap();
    validate_proposal_base(&kept, &stored, &base.checksum, &prepared.candidate_checksum).unwrap();
    let operations = &prepared.payload["identity"]["interaction_ops"];
    assert!(!operations.to_string().contains("Sentinel"));
    let again = kept.keeping_withheld_actions(&stored).unwrap();
    assert_eq!(again.prepare().unwrap().digest, prepared.digest);
}
