use chrono::{TimeDelta, Utc};
use dataviz_server::runtime::build_runtime;
use dataviz_service_core::{MemoryObjects, Principal, Project, Scope, Tenant, Version};
use dataviz_service_http::{QueryPlanner, RuntimeStore};
use dataviz_service_store::{Materialization, PostgresStore, StoreOptions};
use futures_util::StreamExt;
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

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
        datasets:Some(raw),
        semantic_model:Some(semantic),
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
    runtime.store.close().await;
    owner.close().await;
    Ok(())
}
