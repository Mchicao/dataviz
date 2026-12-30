use super::*;

fn discovery(oversize: bool) -> Value {
    let mut state = head();
    let names = if oversize {
        vec!["x".repeat(70000)]
    } else {
        (0..120).map(|n| format!("Revenue {n:03}")).collect()
    };
    let fields: Vec<_> = names.into_iter().map(|name| json!({
        "name": name, "data_type":"integer", "description":format!("Sales amount {}","x".repeat(1000))
    })).collect();
    state["semantic"] = json!({
        "schema_version":"2.0.0", "name":"Sales model",
        "entities":[{"name":"Orders", "fields":fields}],
        "metrics":[{
            "name":"Total revenue", "entity":"Orders", "data_type":"integer",
            "expression":{"kind":"literal", "value":1, "data_type":"integer"}
        }]
    });
    state["checksum"] = json!(if oversize {
        "842501f9f46ec49253abca63191837bb329cc6be543daac39150cc87d2e35b45"
    } else {
        "f677bb6fcaba70da3efdca0172c0bcdd072534edc2d1720adb09bf5f45748aa7"
    });
    state
}

#[tokio::test]
async fn discovery_pins_version_returns_summaries_and_preserves_continuation() {
    let store = Arc::new(Fixture::new(discovery(false)));
    let s = store.session();
    let name = "search_semantic_elements";
    let page = s
        .call(
            PROJECT,
            name,
            json!({"search":" REVENUE ","target":"field","limit":25}),
        )
        .await
        .unwrap();
    assert_eq!(page["total"], 120);
    assert_eq!(page["next_offset"], 25);
    assert_eq!(page["items"][0]["entity"], "Orders");
    assert_eq!(
        page["items"][0]["description"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        256
    );
    assert_eq!(page["items"][0]["description_truncated"], true);
    assert_eq!(store.auth.load(SeqCst), 3);
    assert_eq!(store.quota.load(SeqCst), 1);
    let next = s
        .call(
            PROJECT,
            name,
            json!({"target":"field","offset":page["next_offset"],"version_id":page["version_id"]}),
        )
        .await
        .unwrap();
    assert_eq!(next["items"][0]["name"], "Revenue 025");
    let page = s
        .call(PROJECT, name, json!({"target":"field","limit":100}))
        .await
        .unwrap();
    assert_eq!(page["next_offset"], 66);
    assert_eq!(page["truncated_by_budget"], true);
    assert!(safety::sdk_result_fits(&page));
    let end = s
        .call(PROJECT, name, json!({"target":"field","offset":999}))
        .await
        .unwrap();
    assert_eq!(end["items"], json!([]));
    assert!(end["next_offset"].is_null());
    let metric = s
        .call(PROJECT, name, json!({"target":"metric"}))
        .await
        .unwrap();
    assert_eq!(metric["items"][0]["name"], "Total revenue");
    assert!(metric["items"][0].get("expression").is_none());
    let detail = s
        .call(
            PROJECT,
            "inspect_semantic_element",
            json!({"target":"metric","name":" Total revenue "}),
        )
        .await
        .unwrap();
    assert_eq!(detail["data"]["expression"]["kind"], "literal");
    failure(
        &s,
        name,
        json!({"version_id":"old-version"}),
        "MCP_STATE_CONFLICT",
    )
    .await;
    for version in ["project-b-v1", "missing"] {
        failure(
            &s,
            name,
            json!({"version_id":version}),
            "MCP_RESOURCE_UNAVAILABLE",
        )
        .await;
    }
    let large = Arc::new(Fixture::new(discovery(true)));
    assert_eq!(
        failure(
            &large.session(),
            name,
            json!({"target":"field"}),
            "MCP_DISCOVERY_TOO_LARGE"
        )
        .await
        .status,
        413
    );
}

#[tokio::test]
async fn discovery_errors_and_expiry_are_checked_before_charging() {
    let store = fixture();
    let mut p = principal();
    p.expires_at = now();
    let adapter = DataVizMcpAdapter::new(store.services());
    assert_eq!(
        failure(
            &adapter.session(&p),
            "inspect_project",
            json!({}),
            "MCP_AUTH_EXPIRED"
        )
        .await
        .status,
        401
    );
    let s = adapter.session(&principal());
    for args in [
        json!({"limit":true}),
        json!({"limit":101}),
        json!({"offset":-1}),
        json!({"search":"x".repeat(201)}),
        json!({"target":"datasource"}),
    ] {
        failure(&s, "search_semantic_elements", args, "MCP_INVALID_ARGUMENT").await;
    }
    assert_eq!(store.quota.load(SeqCst), 0);
    store.deny_at.store(2, SeqCst);
    failure(
        &s,
        "search_semantic_elements",
        json!({}),
        "MCP_ACCESS_DENIED",
    )
    .await;
    assert_eq!(store.quota.load(SeqCst), 1);
}

#[tokio::test]
async fn cached_heads_still_require_fresh_store_identity_and_grants() {
    let store = fixture();
    let s = store.session();
    let first = s.call(PROJECT, "inspect_project", json!({})).await.unwrap();
    assert_eq!(
        first["custom_visual_capabilities"]["approval_policy"],
        "high_cost_always_pending"
    );
    store.head.lock().await["semantic"] = json!({});
    assert_eq!(
        first,
        s.call(PROJECT, "inspect_project", json!({})).await.unwrap()
    );
    assert_eq!(store.reads.load(SeqCst), 2);
    store.head.lock().await["id"] = json!("new-id");
    failure(&s, "inspect_project", json!({}), "MCP_INVALID_ARGUMENT").await;
    *store.head.lock().await = head();
    store.head.lock().await["checksum"] = json!("0".repeat(64));
    failure(&s, "inspect_project", json!({}), "MCP_STATE_CONFLICT").await;
    store.deny_at.store(5, SeqCst);
    failure(&s, "inspect_project", json!({}), "MCP_ACCESS_DENIED").await;
    assert_eq!(store.reads.load(SeqCst), 4);
    assert_eq!(store.quota.load(SeqCst), 5);
}

#[tokio::test]
async fn connector_and_visual_capabilities_preserve_status_and_block_unsafe_output() {
    let store = fixture();
    let s = store.session();
    let connectors = s
        .call(PROJECT, "connector_capabilities", json!({}))
        .await
        .unwrap();
    assert_eq!(connectors["sources"]["csv"]["implementation"], "supported");
    assert_eq!(
        connectors["sources"]["bigquery"]["implementation"],
        "unsupported"
    );
    store.block_output.store(true, SeqCst);
    failure(
        &s,
        "connector_capabilities",
        json!({}),
        "MCP_OUTPUT_BLOCKED",
    )
    .await;
    let visual = "search_visual_capabilities";
    let search = s
        .call(
            PROJECT,
            visual,
            json!({"query":"bar","category":"comparison","limit":5}),
        )
        .await
        .unwrap();
    assert!(
        search["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["intent"] == "bar")
    );
    for intent in ["bar", "horizontal_bar"] {
        let detail = s
            .call(PROJECT, visual, json!({"intent":intent}))
            .await
            .unwrap();
        assert_eq!(detail["visual"]["intent"], "bar");
    }
    let missing = s
        .call(PROJECT, visual, json!({"intent":"unknown_visual_xyz"}))
        .await
        .unwrap();
    assert_eq!(missing["mode"], "not_found");
    failure(&s, visual, json!({"limit":51}), "MCP_INVALID_ARGUMENT").await;
    assert_eq!(
        s.call("project-b", visual, json!({}))
            .await
            .unwrap_err()
            .code,
        "MCP_ACCESS_DENIED"
    );
    store.fail_read.store(true, SeqCst);
    failure(&s, "inspect_project", json!({}), "MCP_INTERNAL_ERROR").await;
}

#[tokio::test]
async fn history_rechecks_delivery_after_sizing_and_preserves_cursor_boundary() {
    let store = fixture();
    store.history_size.store(400, SeqCst);
    let s = store.session();
    let page = s
        .call(PROJECT, "list_versions_page", json!({}))
        .await
        .unwrap();
    let rows = page["versions"].as_array().unwrap();
    assert!((1..50).contains(&rows.len()));
    assert_eq!(store.auth.load(SeqCst), 4);
    assert_eq!(store.quota.load(SeqCst), 1);
    let next = s
        .call(
            PROJECT,
            "list_versions_page",
            json!({"cursor":page["next_cursor"]}),
        )
        .await
        .unwrap();
    assert_eq!(next["versions"][0]["version_number"], 80 - rows.len());
    for args in [
        json!({"cursor":"v1.invalid"}),
        json!({"limit":false}),
        json!({"limit":101}),
    ] {
        failure(&s, "list_versions_page", args, "MCP_INVALID_ARGUMENT").await;
    }
    assert_eq!(store.quota.load(SeqCst), 2);
    store.deny_at.store(11, SeqCst);
    failure(&s, "list_versions_page", json!({}), "MCP_ACCESS_DENIED").await;
}

#[tokio::test]
async fn history_detail_fails_closed_on_invalid_or_oversized_snapshots() {
    let store = fixture();
    let s = store.session();
    let detail = "get_authoring_version";
    let result = s
        .call(PROJECT, detail, json!({"version_id":"v1"}))
        .await
        .unwrap();
    assert_eq!(result["version"]["id"], "v1");
    let secured = s
        .call(PROJECT, detail, json!({"version_id":"secured"}))
        .await
        .unwrap();
    assert_eq!(
        secured["version"]["interaction"]["pages"],
        json!([{"navigations":[]}])
    );
    assert!(!secured.to_string().contains("Sentinel"));
    failure(
        &s,
        detail,
        json!({"version_id":"corrupt"}),
        "AUTHORING_VERSION_INVALID",
    )
    .await;
    store.history_size.store(20000, SeqCst);
    failure(
        &s,
        detail,
        json!({"version_id":"v1"}),
        "MCP_VERSION_TOO_LARGE",
    )
    .await;
    failure(
        &s,
        "list_versions_page",
        json!({"limit":1}),
        "MCP_HISTORY_TOO_LARGE",
    )
    .await;
}
