use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{Map, Value, json};

use dataviz_service_catalog::bookmarks::{BookmarkCreateParams, BookmarkUpdateParams};
use dataviz_service_catalog::{
    BookmarkCreateRequest, BookmarkRecord, BookmarkRepository, BookmarkService,
    BookmarkUpdateRequest, BookmarkVisibility, InMemoryBookmarkRepository, Patch,
    bookmark_owner_lock_key,
};
use dataviz_service_core::{Principal, Scope, ServiceResult};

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
    assert!(version_shared.updated_at > created.updated_at);
    let stale = service
        .update_bookmark(
            &alice,
            "ver-1",
            &created.id,
            BookmarkUpdateRequest {
                expected_updated_at: Some(created.updated_at),
                visibility: Patch::Value(BookmarkVisibility::Private),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!((stale.status, stale.code.as_str()), (409, "BOOKMARK_STALE"));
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
                expected_updated_at: Some(version_shared.updated_at),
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

#[tokio::test]
async fn shared_web_bookmark_state_fixture_preserves_selection_target_entity_and_rejects_bad_entity()
 {
    let (_repo, service) = setup();
    let alice = principal(
        "alice",
        "tenant-alpha",
        &[Scope::Read],
        fixed_now() + Duration::hours(1),
    );
    let state: Map<String, Value> =
        serde_json::from_str(include_str!("fixtures/bookmark_state.json")).unwrap();

    let created = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Shared Web Contract".to_owned(),
                state: state.clone(),
                description: None,
                visibility: BookmarkVisibility::Private,
                shared_with: vec![],
            },
        )
        .await
        .unwrap();

    assert_eq!(
        created.state["active_selections"]["marks"]["target_entity"],
        json!("Stores")
    );
    assert_eq!(
        created.state["active_selections"]["marks::field:1"]["target_entity"],
        json!("Stores")
    );

    let mut forbidden_entity = state.clone();
    forbidden_entity.get_mut("active_selections").unwrap()["marks"]["target_entity"] =
        json!("secret_store");
    let err = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Forbidden Entity".to_owned(),
                state: forbidden_entity,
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

    let mut unknown_key = state;
    unknown_key.get_mut("active_selections").unwrap()["marks"]
        .as_object_mut()
        .unwrap()
        .insert("extra".to_owned(), json!(1));
    let err = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Unknown Selection Key".to_owned(),
                state: unknown_key,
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
}

struct UnknownStateKeyRepo {
    inner: Arc<InMemoryBookmarkRepository>,
}

impl UnknownStateKeyRepo {
    fn augment(mut record: BookmarkRecord) -> BookmarkRecord {
        record.state.insert(
            "future_unknown_key".to_owned(),
            json!({"nested": "FutureSecret999"}),
        );
        record
    }
}

#[async_trait]
impl BookmarkRepository for UnknownStateKeyRepo {
    async fn bookmark_list(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal_id: &str,
        include_shared: bool,
        limit: i64,
    ) -> ServiceResult<Vec<BookmarkRecord>> {
        let rows = self
            .inner
            .bookmark_list(tenant_id, version_id, principal_id, include_shared, limit)
            .await?;
        Ok(rows.into_iter().map(Self::augment).collect())
    }

    async fn bookmark_get(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        let found = self
            .inner
            .bookmark_get(tenant_id, version_id, bookmark_id, principal_id)
            .await?;
        Ok(found.map(Self::augment))
    }

    async fn bookmark_create(
        &self,
        tenant_id: &str,
        params: BookmarkCreateParams,
    ) -> ServiceResult<BookmarkRecord> {
        self.inner.bookmark_create(tenant_id, params).await
    }

    async fn bookmark_update(
        &self,
        tenant_id: &str,
        params: BookmarkUpdateParams,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        self.inner.bookmark_update(tenant_id, params).await
    }

    async fn bookmark_delete(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        owner_principal_id: &str,
    ) -> ServiceResult<bool> {
        self.inner
            .bookmark_delete(tenant_id, version_id, bookmark_id, owner_principal_id)
            .await
    }
}

#[tokio::test]
async fn row_security_withholds_all_data_values_and_unknown_keys_from_non_owners() {
    let (repo, _base_service) = setup();
    let wrapped = Arc::new(UnknownStateKeyRepo {
        inner: Arc::clone(&repo),
    });
    let service = BookmarkService::new(wrapped).with_clock(Arc::new(fixed_now));
    let future = fixed_now() + Duration::hours(1);
    let alice = principal("alice", "tenant-alpha", &[Scope::Read], future);
    let bob = principal("bob", "tenant-alpha", &[Scope::Read], future);
    let state: Map<String, Value> =
        serde_json::from_str(include_str!("fixtures/bookmark_state.json")).unwrap();

    let created = service
        .create_bookmark(
            &alice,
            "ver-1",
            BookmarkCreateRequest {
                name: "Shared Report View".to_owned(),
                state,
                description: Some("Quarterly view".to_owned()),
                visibility: BookmarkVisibility::Shared,
                shared_with: vec!["bob".to_owned()],
            },
        )
        .await
        .unwrap();

    let bob_open = service
        .get_bookmark(&bob, "ver-1", &created.id)
        .await
        .unwrap();
    assert!(!bob_open.values_withheld);
    assert_eq!(bob_open.state["slicer_values"]["region_slicer"], "East");
    assert_eq!(
        bob_open.state["future_unknown_key"]["nested"],
        "FutureSecret999"
    );

    let forbidden_literals = [
        "East",
        "West",
        "Furniture",
        "Region",
        "Stores",
        "Sub-Category",
        "EmployeeId",
        "org_nav",
        "org_table",
        "Top sales by state",
        "Sales",
        "Orders",
        "-98.5",
        "39.5",
        "sales_map",
        "top_n",
        "FutureSecret999",
        "future_unknown_key",
        "active_filters",
        "active_selections",
        "parameter_states",
        "active_drills",
        "slicer_values",
        "navigator_selections",
        "navigator_mark_selections",
        "analysis",
        "map_views",
    ];

    for rls_state in [Some(true), None] {
        repo.set_version_row_security("tenant-alpha", "ver-1", rls_state);

        let bob_get = service
            .get_bookmark(&bob, "ver-1", &created.id)
            .await
            .unwrap();
        let bob_list = service
            .list_bookmarks(&bob, "ver-1", true, 100)
            .await
            .unwrap();
        assert_eq!(bob_list.len(), 1);
        for view in [&bob_get, &bob_list[0]] {
            assert!(!view.is_owner);
            assert!(view.values_withheld);
            assert_eq!(view.state.len(), 2);
            assert_eq!(view.state["schema_version"], "1.1.0");
            assert_eq!(view.state["target_page_id"], "Overview");
            let serialized = serde_json::to_string(view).unwrap();
            for literal in forbidden_literals {
                assert!(!serialized.contains(literal), "leaked {literal}");
            }
        }

        let alice_get = service
            .get_bookmark(&alice, "ver-1", &created.id)
            .await
            .unwrap();
        let alice_list = service
            .list_bookmarks(&alice, "ver-1", true, 100)
            .await
            .unwrap();
        assert_eq!(alice_list.len(), 1);
        for view in [&alice_get, &alice_list[0]] {
            assert!(view.is_owner);
            assert!(!view.values_withheld);
            assert_eq!(view.state["slicer_values"]["region_slicer"], "East");
            assert_eq!(
                view.state["analysis"]["tree_1"]["question"],
                "Top sales by state"
            );
            assert_eq!(
                view.state["future_unknown_key"]["nested"],
                "FutureSecret999"
            );
        }
    }
}
