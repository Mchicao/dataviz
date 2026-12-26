use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Map, Value, json};

use dataviz_service_catalog::{
    BookmarkCreateRequest, BookmarkService, BookmarkUpdateRequest, BookmarkVisibility,
    InMemoryBookmarkRepository, Patch, bookmark_owner_lock_key,
};
use dataviz_service_core::{Principal, Scope};

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap()
}

fn principal(id: &str, tenant_id: &str, scopes: &[Scope], expires_at: DateTime<Utc>) -> Principal {
    Principal {
        id: id.to_owned(),
        tenant_id: tenant_id.to_owned(),
        issuer: "https://auth.dataviz.test".to_owned(),
        audiences: BTreeSet::from(["dataviz-api".to_owned()]),
        scopes: scopes.iter().copied().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at,
    }
}

fn sample_state() -> Map<String, Value> {
    let value = json!({
        "schema_version": "1.0.0",
        "target_page_id": "Overview",
        "active_filters": {
            "region": {
                "filter_id": "region",
                "target_field": "Region",
                "operator": "equals",
                "values": ["West"]
            }
        },
        "active_selections": {},
        "parameter_states": {"top_n": 10},
        "active_drills": {},
        "slicer_values": {"region": "West"},
        "navigator_selections": {},
        "navigator_mark_selections": {},
        "analysis": {
            "tree_1": {
                "path": [{"alias": "Region", "value": "West"}],
                "tree": [
                    {"key": "n1", "alias": "Region", "value": "West"},
                    {"key": "n2", "alias": "State", "value": "California", "parent": "n1"}
                ],
                "mode": "high",
                "question": "Top sales by state",
                "context": {
                    "measure": {"name": "Sales", "entity": "Orders"},
                    "group_by": [{"name": "State", "entity": "Orders", "grain": null}],
                    "filters": [{"name": "Region", "entity": "Orders", "values": ["West"]}],
                    "top": {"count": 10, "direction": "desc"}
                }
            }
        },
        "map_views": {
            "sales_map": {
                "mode": "polygons",
                "zoom": 2.5,
                "centerLon": -98.5,
                "centerLat": 39.5,
                "clustering": false
            }
        }
    });
    match value {
        Value::Object(map) => map,
        _ => unreachable!(),
    }
}

fn setup() -> (Arc<InMemoryBookmarkRepository>, BookmarkService) {
    let repo = Arc::new(InMemoryBookmarkRepository::new());
    repo.register_version("tenant-alpha", "proj-1", "ver-1");
    repo.register_version("tenant-alpha", "proj-1", "ver-2");
    repo.register_version("tenant-beta", "proj-b", "ver-b1");
    for user in ["alice", "bob", "carol"] {
        repo.grant_version_read("tenant-alpha", user, "ver-1");
        repo.grant_version_read("tenant-alpha", user, "ver-2");
    }
    repo.grant_version_read("tenant-beta", "dave", "ver-b1");
    let service = BookmarkService::new(Arc::clone(&repo) as _).with_clock(Arc::new(fixed_now));
    (repo, service)
}

#[test]
fn bookmark_owner_lock_key_matches_python_vector() {
    assert_eq!(
        bookmark_owner_lock_key("tenant-a", "ver-1", "alice"),
        -4609950089428851536
    );
}

#[tokio::test]
async fn private_sharing_redaction_revocation_and_isolation() {
    let (repo, service) = setup();
    let future = fixed_now() + Duration::hours(1);
    let alice = principal("alice", "tenant-alpha", &[Scope::Read], future);
    let bob = principal("bob", "tenant-alpha", &[Scope::Read], future);
    let carol = principal("carol", "tenant-alpha", &[Scope::Read], future);
    let dave = principal("dave", "tenant-beta", &[Scope::Read], future);

    let created = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Q4 Review".to_owned(),
                state: sample_state(),
                description: Some("Initial".to_owned()),
                visibility: BookmarkVisibility::Shared,
                shared_with: vec!["bob".to_owned(), "alice".to_owned()],
            },
        )
        .await
        .unwrap();
    assert!(created.id.starts_with("bm_"));
    assert!(created.is_owner);
    assert_eq!(created.shared_with, vec!["bob"]);

    let bob_view = service
        .get_bookmark(&bob, "ver-1", &created.id)
        .await
        .unwrap();
    assert!(!bob_view.is_owner);
    assert!(bob_view.shared_with.is_empty());

    assert_eq!(
        service
            .get_bookmark(&carol, "ver-1", &created.id)
            .await
            .unwrap_err()
            .status,
        403
    );
    assert_eq!(
        service
            .get_bookmark(&dave, "ver-1", &created.id)
            .await
            .unwrap_err()
            .status,
        403
    );
    assert_eq!(
        service
            .get_bookmark(&alice, "ver-2", &created.id)
            .await
            .unwrap_err()
            .status,
        403
    );

    let version_shared = service
        .share_bookmark(
            &alice,
            "ver-1",
            &created.id,
            BookmarkVisibility::Version,
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(version_shared.visibility, BookmarkVisibility::Version);
    assert!(
        service
            .get_bookmark(&carol, "ver-1", &created.id)
            .await
            .is_ok()
    );

    let cleared = service
        .update_bookmark(
            &alice,
            "ver-1",
            &created.id,
            BookmarkUpdateRequest {
                description: Patch::Value(None),
                ..BookmarkUpdateRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(cleared.description.is_none());

    repo.revoke_version_read("tenant-alpha", "bob", "ver-1");
    assert_eq!(
        service
            .list_bookmarks(&bob, "ver-1", true, 100)
            .await
            .unwrap_err()
            .status,
        403
    );

    repo.suspend_tenant("tenant-alpha");
    assert_eq!(
        service
            .get_bookmark(&carol, "ver-1", &created.id)
            .await
            .unwrap_err()
            .status,
        403
    );
    assert!(
        service
            .create_bookmark(
                &dave,
                "ver-b1",
                BookmarkCreateRequest {
                    name: "Beta unaffected".to_owned(),
                    state: sample_state(),
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec![],
                },
            )
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn validation_rejects_cycles_secrets_c1_controls_and_bad_sharing() {
    let (_repo, service) = setup();
    let alice = principal(
        "alice",
        "tenant-alpha",
        &[Scope::Read],
        fixed_now() + Duration::hours(1),
    );

    let mut cyclic = sample_state();
    cyclic.insert(
        "analysis".to_owned(),
        json!({
            "tree_1": {
                "tree": [
                    {"key": "a", "alias": "Region", "parent": "b"},
                    {"key": "b", "alias": "State", "parent": "a"}
                ]
            }
        }),
    );
    let err = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Cycle".to_owned(),
                state: cyclic,
                description: None,
                visibility: BookmarkVisibility::Private,
                shared_with: vec![],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        (err.status, err.code.as_str()),
        (400, "INVALID_BOOKMARK_REQUEST")
    );

    let mut secret_state = sample_state();
    secret_state.insert("parameter_states".to_owned(), json!({"api_key": "leaked"}));
    assert_eq!(
        service
            .create_bookmark(
                &alice,
                "ver-1",
                BookmarkCreateRequest {
                    name: "Secret".to_owned(),
                    state: secret_state,
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec![],
                },
            )
            .await
            .unwrap_err()
            .status,
        400
    );

    let mut dup_center = sample_state();
    dup_center.insert(
        "map_views".to_owned(),
        json!({
            "m": {
                "mode": "polygons",
                "zoom": 2.5,
                "centerLon": -98.5,
                "center_lon": -98.5,
                "centerLat": 39.5,
                "clustering": false
            }
        }),
    );
    assert_eq!(
        service
            .create_bookmark(
                &alice,
                "ver-1",
                BookmarkCreateRequest {
                    name: "Dup".to_owned(),
                    state: dup_center,
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec![],
                },
            )
            .await
            .unwrap_err()
            .status,
        400
    );

    assert_eq!(
        service
            .create_bookmark(
                &alice,
                "ver-1",
                BookmarkCreateRequest {
                    name: "Bad\u{85}Name".to_owned(),
                    state: sample_state(),
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec![],
                },
            )
            .await
            .unwrap_err()
            .status,
        400
    );

    assert_eq!(
        service
            .create_bookmark(
                &alice,
                "ver-1",
                BookmarkCreateRequest {
                    name: "Empty share".to_owned(),
                    state: sample_state(),
                    description: None,
                    visibility: BookmarkVisibility::Shared,
                    shared_with: vec![],
                },
            )
            .await
            .unwrap_err()
            .status,
        400
    );

    assert_eq!(
        service
            .create_bookmark(
                &alice,
                "ver-1",
                BookmarkCreateRequest {
                    name: "Owner private".to_owned(),
                    state: sample_state(),
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec!["alice".to_owned()],
                },
            )
            .await
            .unwrap_err()
            .status,
        400
    );

    let expired = principal(
        "alice",
        "tenant-alpha",
        &[Scope::Read],
        fixed_now() - Duration::seconds(1),
    );
    assert_eq!(
        service
            .list_bookmarks(&expired, "ver-1", true, 100)
            .await
            .unwrap_err()
            .status,
        403
    );
}

#[tokio::test]
async fn concurrent_quota_is_enforced_atomically() {
    let repo = Arc::new(InMemoryBookmarkRepository::new());
    repo.register_version("tenant-alpha", "proj-1", "ver-1");
    repo.grant_version_read("tenant-alpha", "alice", "ver-1");
    let service = Arc::new(
        BookmarkService::new(repo as _)
            .with_clock(Arc::new(fixed_now))
            .with_max_per_owner_version(5)
            .unwrap(),
    );
    let alice = principal(
        "alice",
        "tenant-alpha",
        &[Scope::Read],
        fixed_now() + Duration::hours(1),
    );

    let mut handles = Vec::new();
    for idx in 0..16 {
        let svc = Arc::clone(&service);
        let who = alice.clone();
        handles.push(tokio::spawn(async move {
            svc.create_bookmark(
                &who,
                "ver-1",
                BookmarkCreateRequest {
                    name: format!("Concurrent {idx}"),
                    state: sample_state(),
                    description: None,
                    visibility: BookmarkVisibility::Private,
                    shared_with: vec![],
                },
            )
            .await
        }));
    }

    let mut created = 0usize;
    let mut limited = 0usize;
    for handle in handles {
        match handle.await.unwrap() {
            Ok(_) => created += 1,
            Err(err) if err.code == "BOOKMARK_LIMIT_EXCEEDED" && err.status == 409 => limited += 1,
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    assert_eq!(created, 5);
    assert_eq!(limited, 11);
}
