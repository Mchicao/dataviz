use chrono::{TimeDelta, Utc};
use dataviz_server::runtime::{Runtime, build_runtime};
use dataviz_service_core::{
    MemoryObjects, Principal, Project, Scope, ServiceResult, Tenant, Version,
};
use dataviz_service_http::{QueryPlanner, RuntimeStore};
use dataviz_service_store::{Materialization, PostgresStore, StoreOptions};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

async fn opened(
    runtime: &Runtime,
    version: &str,
    who: &Principal,
    page: Option<&str>,
) -> ServiceResult<Value> {
    runtime
        .get_runtime_payload(&who.tenant_id, version, who, page, page.is_none(), None)
        .await
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn materialized_dashboard_queries_enforce_roles_and_revision()
-> Result<(), Box<dyn std::error::Error>> {
    let admin = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL")?;
    let restricted = std::env::var("DATAVIZ_TEST_DATABASE_URL")?;
    let owner = PostgresStore::new(&admin, StoreOptions::default()).await?;
    owner.migrate().await?;
    let runtime = build_runtime(&restricted, Arc::new(MemoryObjects::default())).await?;
    let id = Uuid::new_v4().simple().to_string();
    let tenant = format!("query_{id}");
    let project = format!("project_{id}");
    let version = format!("v_{id}");
    let now = Utc::now();
    owner
        .create_tenant(Tenant {
            id: tenant.clone(),
            name: "Runtime test".into(),
            status: "active".into(),
            quotas: Default::default(),
            created_at: now,
        })
        .await?;
    owner
        .create_project(Project {
            id: project.clone(),
            tenant_id: tenant.clone(),
            name: "Orders".into(),
            description: None,
            created_at: now,
        })
        .await?;
    owner
        .create_version(
            &tenant,
            Version {
                id: version.clone(),
                project_id: project.clone(),
                version_number: 1,
                checksum: "0".repeat(64),
                is_active: true,
                created_at: now,
            },
            None,
            None,
        )
        .await?;
    let alice = Principal {
        id: "alice".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: tenant.clone(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Read]),
        roles: BTreeSet::from(["viewer".into()]),
        email: None,
        expires_at: now + TimeDelta::hours(1),
    };
    let bob = Principal {
        id: "bob".into(),
        ..alice.clone()
    };
    let query = json!({"from_datasource":"orders","select":[{"expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]},"alias":"total"}]});
    let plan = json!({"schema_version":"2.1.0","visuals":[{"kind":"card","page":"Overview","name":"Sales","query":query,"data_roles":{"value":"measure:total"}}],"interactions":[]});
    let raw = json!({"orders":{"name":"orders","columns":["owner","amount","region"],"rows":[{"owner":"alice","amount":10,"region":"North"},{"owner":"bob","amount":900,"region":"South"},{"owner":"alice","amount":20,"region":"South"},{"owner":null,"amount":5000,"region":"North"}]}});
    let semantic = json!({"schema_version":"2.0.0","name":"orders","entities":[{"name":"orders","fields":[{"name":"owner","data_type":"string"},{"name":"amount","data_type":"integer"},{"name":"region","data_type":"string"}]}],"rls_intents":[{"name":"owner_only","entity":"orders","roles":["viewer"],"expression":{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"owner","entity":"orders"},{"kind":"principal"}]}}]});
    runtime.store.materialize_version(&tenant,&version,&Materialization{
        render_plan:plan.clone(),
        runtime_results:Some(json!({"visuals":{"Sales":{"measure:total":5930}}})),
        datasets:Some(raw.clone()),
        semantic_model:Some(semantic.clone()),
        presentation_ir:Some(json!({"schema_version":"1.0.0","doc_id":project,"title":"Orders","pages":[{"page_id":"overview","name":"Overview"}]})),
        interaction_ir:Some(json!({"schema_version":"1.1.0","doc_id":project,"pages":[{"page_id":"overview"}]})),
        credential_scan:None
    }).await?;
    let query = runtime.plan(query).await?;
    let denied = runtime
        .execute_query(&tenant, &version, query.clone(), &alice, None)
        .await
        .unwrap_err();
    assert_eq!(denied.status, 403);
    owner
        .upsert_permission_assignment(&tenant, "alice", "version", &version, "read")
        .await?;
    for is_granted in [false, true, false] {
        if is_granted {
            owner
                .upsert_role_assignment(&tenant, "alice", "version", &version, "viewer")
                .await?;
        } else {
            owner
                .delete_role_assignment(&tenant, "alice", "version", &version)
                .await?;
        }
        let answer = runtime
            .execute_query(&tenant, &version, query.clone(), &alice, None)
            .await;
        let page = runtime
            .get_runtime_payload(&tenant, &version, &alice, None, true, None)
            .await?;
        let shown = &page["results"]["visuals"]["Sales"];
        if is_granted {
            assert_eq!(answer?["rows"], json!([{"total":30}]));
            assert_eq!(shown["measure:total"], 30);
        } else {
            assert_eq!(answer.unwrap_err().code, "DATA_ROLE_REQUIRED");
            assert_eq!(
                *shown,
                json!({"status":"data_unavailable","reason":"data_role_required"})
            );
        }
    }
    for name in ["alice", "bob"] {
        owner
            .upsert_role_assignment(&tenant, name, "version", &version, "viewer")
            .await?;
    }
    let empty = format!("empty_{id}");
    owner
        .create_version(
            &tenant,
            Version {
                id: empty.clone(),
                project_id: project.clone(),
                version_number: 2,
                checksum: "0".repeat(64),
                is_active: true,
                created_at: now,
            },
            None,
            None,
        )
        .await?;
    let unpublished = runtime
        .get_runtime_payload(&tenant, &empty, &alice, None, true, None)
        .await
        .unwrap_err();
    assert_eq!(unpublished.status, 403);
    owner
        .upsert_role_assignment(&tenant, "alice", "version", &empty, "viewer")
        .await?;
    for first_page in [true, false] {
        let pending = runtime
            .get_runtime_payload(&tenant, &empty, &alice, None, first_page, None)
            .await?;
        assert_eq!(pending, json!({"plan": null, "results": null}));
    }
    let payload = runtime
        .get_runtime_payload(&tenant, &version, &alice, None, true, None)
        .await?;
    assert_eq!(payload["results"]["visuals"]["Sales"]["measure:total"], 30);
    let token = payload["materialization_token"]
        .as_str()
        .ok_or("Missing revision")?;
    let single = runtime
        .execute_query(&tenant, &version, query.clone(), &bob, Some(token))
        .await?;
    assert_eq!(single["rows"], json!([{"total":900}]));
    let list = json!({"from_datasource":"orders"});
    let mut batch = runtime
        .execute_query_batch(
            &tenant,
            &version,
            vec![query.clone(), list],
            &alice,
            Some(token),
        )
        .await?;
    assert_eq!(
        batch.next().await.ok_or("Missing total")??["rows"],
        json!([{"total":30}])
    );
    let rows = batch.next().await.ok_or("Missing rows")??;
    assert_eq!(rows["rows"].as_array().ok_or("Invalid rows")?.len(), 2);
    assert!(batch.next().await.is_none());
    let mut streaming = runtime
        .execute_query_batch(
            &tenant,
            &version,
            vec![query.clone(), query.clone()],
            &alice,
            Some(token),
        )
        .await?;
    assert_eq!(
        streaming.next().await.ok_or("Missing first result")??["rows"][0]["total"],
        30
    );
    runtime
        .store
        .materialize_version(
            &tenant,
            &version,
            &Materialization {
                render_plan: plan,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        streaming
            .next()
            .await
            .ok_or("Missing stale outcome")?
            .unwrap_err()
            .status,
        412
    );
    drop(streaming);
    let stale = runtime
        .get_runtime_payload(&tenant, &version, &alice, None, true, Some(token))
        .await
        .unwrap_err();
    assert_eq!(stale.code, "RUNTIME_MATERIALIZATION_CHANGED");
    assert_eq!(
        runtime
            .execute_query(&tenant, &version, query, &alice, Some(token))
            .await
            .unwrap_err()
            .status,
        412
    );
    let shared = format!("shared_{id}");
    owner
        .create_version(
            &tenant,
            Version {
                id: shared.clone(),
                project_id: project.clone(),
                version_number: 3,
                checksum: "0".repeat(64),
                is_active: true,
                created_at: now,
            },
            None,
            None,
        )
        .await?;
    for name in ["alice", "bob"] {
        owner
            .upsert_role_assignment(&tenant, name, "version", &shared, "viewer")
            .await?;
    }
    let mut open_model = semantic;
    open_model["rls_intents"] = json!([]);
    let total = json!({"from_datasource":"orders","select":[{"expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"amount"}]},"alias":"total"}]});
    let card = |page: &str, name: &str, query: &Value| json!({"kind":"card","page":page,"name":name,"query":query,"data_roles":{"value":"measure:total"}});
    runtime
        .store
        .materialize_version(
            &tenant,
            &shared,
            &Materialization {
                render_plan: json!({"schema_version":"2.1.0","visuals":[
                    card("Notes", "Draft", &total),
                    card("Overview", "Sales", &total),
                    card("Costs", "Spent", &total),
                    card("Broken", "Kept", &total),
                    card("Broken", "Lost", &Value::Null),
                ],"interactions":[]}),
                datasets: Some(raw),
                semantic_model: Some(open_model),
                presentation_ir: Some(json!({"schema_version":"1.0.0","doc_id":project,"title":"Orders","pages":[{"page_id":"Notes","name":"Notes","is_hidden":true},{"page_id":"overview","name":"Overview"}]})),
                interaction_ir: Some(json!({"schema_version":"1.1.0","doc_id":project,"pages":[{"page_id":"overview"}]})),
                ..Default::default()
            },
        )
        .await?;
    let first = opened(&runtime, &shared, &alice, None).await?;
    assert_eq!(first["runtime_state"], "recomputed");
    assert_eq!(first["page_id"], "Overview");
    assert_eq!(first["results"]["visuals"]["Sales"]["measure:total"], 5930);
    let summary = runtime
        .power_bi_project(&alice, &project, &shared, false)
        .await?;
    assert!(summary.content.is_empty());
    let download = runtime
        .power_bi_project(&alice, &project, &shared, true)
        .await?;
    assert_eq!(summary.file_name, download.file_name);
    assert_eq!(summary.notices, download.notices);
    assert_eq!(download.file_name, "Orders.zip");
    let has = |name: &[u8]| {
        download
            .content
            .windows(name.len())
            .any(|part| part == name)
    };
    assert!(has(b"Orders.pbip") && has(b"Orders.SemanticModel/definition/tables/orders.tmdl"));
    let limited = runtime
        .power_bi_project(&alice, &project, &version, true)
        .await;
    let limited = limited.err().ok_or("Rows of other people were exported")?;
    assert_eq!(limited.code, "POWER_BI_EXPORT_ROW_SECURITY");
    let misplaced = runtime
        .power_bi_project(&alice, "other", &shared, false)
        .await;
    assert_eq!(misplaced.err().ok_or("Wrong project")?.status, 404);
    let broken = opened(&runtime, &shared, &alice, Some("Broken")).await?;
    let lost = &broken["results"]["visuals"]["Lost"];
    assert_eq!(lost["status"], "data_unavailable");
    let secured = opened(&runtime, &version, &alice, None).await?;
    assert_eq!(secured["results"]["visuals"]["Sales"]["measure:total"], 30);
    let transaction = owner.transaction(&tenant).await?;
    transaction
        .batch_execute(
            "ALTER TABLE version_dataset_bindings DISABLE TRIGGER dataset_binding_immutable",
        )
        .await?;
    transaction
        .execute(
            "DELETE FROM version_dataset_bindings WHERE tenant_id=$1",
            &[&tenant],
        )
        .await?;
    transaction
        .batch_execute(
            "ALTER TABLE version_dataset_bindings ENABLE TRIGGER dataset_binding_immutable",
        )
        .await?;
    transaction.commit().await?;
    let again = opened(&runtime, &shared, &alice, Some("Broken")).await?;
    assert_eq!(again.to_string(), broken.to_string());
    for (who, page) in [(&alice, None), (&alice, Some("Overview")), (&bob, None)] {
        let again = opened(&runtime, &shared, who, page).await?;
        assert_eq!(again.to_string(), first.to_string());
    }
    owner
        .delete_role_assignment(&tenant, "alice", "version", &shared)
        .await?;
    let revoked = opened(&runtime, &shared, &alice, None).await.unwrap_err();
    assert_eq!(revoked.status, 403);
    let transaction = owner.transaction(&tenant).await?;
    transaction
        .execute(
            "UPDATE versions SET render_plan=render_plan WHERE tenant_id=$1 AND id=$2",
            &[&tenant, &shared],
        )
        .await?;
    transaction.commit().await?;
    assert!(opened(&runtime, &shared, &bob, None).await.is_err());
    runtime.store.close().await;
    owner.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn mcp_history_summaries_follow_draft_visibility_without_loading_ir()
-> Result<(), Box<dyn std::error::Error>> {
    use dataviz_service_authoring::McpStore;

    let admin = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL")?;
    let restricted = std::env::var("DATAVIZ_TEST_DATABASE_URL")?;
    let owner = PostgresStore::new(&admin, StoreOptions::default()).await?;
    owner.migrate().await?;
    let runtime = build_runtime(&restricted, Arc::new(MemoryObjects::default())).await?;
    let id = Uuid::new_v4().simple().to_string();
    let tenant = format!("history_{id}");
    let project = format!("project_{id}");
    let now = Utc::now();
    owner
        .create_tenant(Tenant {
            id: tenant.clone(),
            name: "History test".into(),
            status: "active".into(),
            quotas: Default::default(),
            created_at: now,
        })
        .await?;
    owner
        .create_project(Project {
            id: project.clone(),
            tenant_id: tenant.clone(),
            name: "Orders".into(),
            description: None,
            created_at: now,
        })
        .await?;
    for number in [1, 2] {
        owner
            .create_version(
                &tenant,
                Version {
                    id: format!("v{number}_{id}"),
                    project_id: project.clone(),
                    version_number: number,
                    checksum: "0".repeat(64),
                    is_active: true,
                    created_at: now,
                },
                None,
                None,
            )
            .await?;
    }
    owner
        .upsert_role_assignment(&tenant, "editor", "project", &project, "editor")
        .await?;
    owner
        .upsert_role_assignment(&tenant, "viewer", "project", &project, "viewer")
        .await?;
    let editor_view = runtime
        .get_authoring_history_summaries(&tenant, "editor", &project)
        .await?;
    let rows = editor_view["history"]
        .as_array()
        .ok_or("missing history array")?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["version_number"], 1);
    assert_eq!(rows[1]["version_number"], 2);
    assert!(rows[0].get("semantic").is_none());
    let viewer_err = runtime
        .get_authoring_history_summaries(&tenant, "viewer", &project)
        .await
        .unwrap_err();
    assert_eq!(viewer_err.status, 404);
    runtime.store.close().await;
    owner.close().await;
    Ok(())
}
