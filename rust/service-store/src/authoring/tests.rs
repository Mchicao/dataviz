use super::*;

fn operation(target: &str, name: &str) -> Value {
    json!({"kind": "remove", "target": target, "name": name})
}

fn request() -> AuthoringRequest {
    let relationship = json!({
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
    });
    let visual = json!({"kind": "remove", "target": "visual", "name": "v1", "page_id": "p1"});
    AuthoringRequest {
        principal_id: "human:author".to_owned(),
        idempotency_key: "key-1".to_owned(),
        base_version: 3,
        base_checksum: "a".repeat(64),
        semantic_ops: vec![
            Operation::parse(&relationship).unwrap(),
            Operation::parse(&operation("metric", "Total")).unwrap(),
        ],
        presentation_ops: vec![
            PresentationOperation::parse(&visual).unwrap(),
            PresentationOperation::parse(&operation("page", "p1")).unwrap(),
        ],
        interaction_ops: vec![InteractionOperation::parse(&operation("page", "p1")).unwrap()],
        message: "hola \u{7f}".to_owned(),
        can_manage_rls: false,
        applied_proposal_id: None,
    }
}

fn rollback() -> RollbackRequest {
    RollbackRequest {
        principal_id: "human:author".to_owned(),
        idempotency_key: "key-1".to_owned(),
        base_version: 3,
        base_checksum: "a".repeat(64),
        target_version: 1,
        message: String::new(),
        can_manage_rls: false,
    }
}

#[test]
fn request_digests_match_the_python_authority() {
    let plain = request();
    assert_eq!(
        authoring_request_sha256("project-ñ", &plain).unwrap(),
        "c2f25d042520e27f8c78c349aabcc3f9c4997949a2b8308d25404b09a5e76403"
    );
    let applied = AuthoringRequest {
        applied_proposal_id: Some("b".repeat(32)),
        ..plain
    };
    assert_eq!(
        authoring_request_sha256("project-ñ", &applied).unwrap(),
        "d259d25d2527410712a7a14b84a39ca1862c243f11c9b7914e3399ac5cfdcdbf"
    );
    assert_eq!(
        rollback_request_sha256("project-ñ", &rollback()).unwrap(),
        "430dac9f69e372ce9c6990ae783f884678800f952fea3e69f5831b11240ab707"
    );
}

#[test]
fn draft_identifiers_are_derived_from_the_idempotency_key() {
    assert_eq!(
        draft_id("author", "project-ñ", "key-1"),
        "author-a7595c439d46dab83b6a3cc03790cf62"
    );
}

#[test]
fn invalid_requests_are_conflicts_before_any_lock() {
    let cases = [
        (
            "An authenticated author is required.",
            AuthoringRequest {
                principal_id: " ".to_owned(),
                ..request()
            },
        ),
        (
            "A valid authoring idempotency key is required.",
            AuthoringRequest {
                idempotency_key: "k".repeat(256),
                ..request()
            },
        ),
        (
            "base_version must be a positive integer.",
            AuthoringRequest {
                base_version: 0,
                ..request()
            },
        ),
        (
            "base_checksum must be a lowercase SHA-256 hex string.",
            AuthoringRequest {
                base_checksum: "A".repeat(64),
                ..request()
            },
        ),
        (
            "Authoring message must not exceed 500 characters.",
            AuthoringRequest {
                message: "ñ".repeat(501),
                ..request()
            },
        ),
    ];
    for (expected, invalid) in cases {
        let error = invalid.validate().unwrap_err();
        assert_eq!((error.message.as_str(), error.status), (expected, 409));
    }
    assert!(request().validate().is_ok());
}

#[test]
fn rls_operations_need_the_security_capability() {
    let mut policy = request();
    policy
        .semantic_ops
        .push(Operation::parse(&operation("rls_intent", "OwnerOnly")).unwrap());
    assert_eq!(
        policy.validate().unwrap_err().message,
        "General authoring cannot mutate semantic RLS policy without a dedicated security capability."
    );
    policy.can_manage_rls = true;
    assert!(policy.validate().is_ok());
}

#[test]
fn rollback_targets_must_precede_the_base() {
    assert!(rollback().validate().is_ok());
    for (target_version, expected) in [
        (0, "target_version must be a positive integer."),
        (
            3,
            "Rollback target must precede the current authoring base.",
        ),
    ] {
        let invalid = RollbackRequest {
            target_version,
            ..rollback()
        };
        assert_eq!(invalid.validate().unwrap_err().message, expected);
    }
}
