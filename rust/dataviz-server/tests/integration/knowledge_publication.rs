use chrono::{TimeDelta, Utc};
use dataviz_server::runtime::{Runtime, build_runtime};
use dataviz_service_core::{MemoryObjects, Principal, Project, Scope, ServiceResult, Tenant};
use dataviz_service_http::{PublicationService, ResourceRef};
use dataviz_service_insight::{AssetKind, KnowledgeReadRepository, PostgresKnowledgeRegistry};
use dataviz_service_store::{CanonicalIr, PostgresStore, StoreOptions};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

const NAMES: [&str; 3] = ["Secretaría", "Create Date", "Token count"];

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().expect("text field")
}

async fn insert_version(
    owner: &PostgresStore,
    tenant: &str,
    project: &str,
    number: i64,
    fields: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let fields: Vec<Value> = fields
        .iter()
        .map(|name| json!({"name": name, "data_type": "decimal"}))
        .collect();
    let snapshot = CanonicalIr::parse(
        &json!({"schema_version": "2.0.0", "name": "Sales Model",
            "entities": [{"name": "Sales", "fields": fields}],
            "metrics": [{"name": "Token count/total", "entity": "Sales", "data_type": "decimal",
                "expression": {"kind": "agg", "name": "sum", "children": [
                    {"kind": "field_ref", "entity": "Sales", "name": "Token count"}]}}]}),
        &json!({"schema_version": "1.0.0", "doc_id": project, "title": "Sales",
            "pages": [{"page_id": "page-1", "name": "Overview"}],
            "metadata": {"origin": "power_bi"}}),
        &json!({"schema_version": "1.1.0", "doc_id": project,
            "pages": [{"page_id": "page-1"}]}),
    )?
    .snapshot()?;
    let id = format!("{project}-v{number}");
    let transaction = owner.transaction(tenant).await?;
    transaction
        .execute(
            "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active, \
                 semantic_model, presentation_ir, interaction_ir, created_at) \
             VALUES ($1,$2,$3,$4::bigint,$5,true,$6,$7,$8,now())",
            &[
                &tenant,
                &project,
                &id,
                &number,
                &snapshot.checksum,
                &snapshot.payload["semantic"],
                &snapshot.payload["presentation"],
                &snapshot.payload["interaction"],
            ],
        )
        .await?;
    transaction.commit().await?;
    Ok(id)
}

async fn publish(
    runtime: &Runtime,
    candidate: Value,
    reviewer: &Principal,
) -> ServiceResult<(Value, Value)> {
    let id = text(&candidate, "id");
    let approval = runtime.approve(reviewer, id).await?;
    let approval = text(&approval, "id");
    let first = runtime.activate(reviewer, id, approval).await?;
    let again = runtime.activate(reviewer, id, approval).await?;
    Ok((first, again))
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn publishing_a_version_governs_its_assets_and_metrics()
-> Result<(), Box<dyn std::error::Error>> {
    let admin = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL")?;
    let restricted = std::env::var("DATAVIZ_TEST_DATABASE_URL")?;
    let owner = PostgresStore::new(&admin, StoreOptions::default()).await?;
    owner.migrate().await?;
    let runtime = build_runtime(&restricted, Arc::new(MemoryObjects::default())).await?;
    let run = Uuid::new_v4().simple().to_string();
    let tenant = format!("knowledge_{run}");
    let project = format!("project_{run}");
    let now = Utc::now();
    owner
        .create_tenant(Tenant {
            id: tenant.clone(),
            name: "Knowledge test".into(),
            status: "active".into(),
            quotas: Default::default(),
            created_at: now,
        })
        .await?;
    owner
        .create_project(Project {
            id: project.clone(),
            tenant_id: tenant.clone(),
            name: "Sales".into(),
            description: None,
            created_at: now,
        })
        .await?;
    let first = insert_version(&owner, &tenant, &project, 1, &NAMES).await?;
    let unsafe_fields = ["Token count", "postgres://user:pw@host/db"];
    let second = insert_version(&owner, &tenant, &project, 2, &unsafe_fields).await?;
    let alice = Principal {
        id: "alice".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: tenant.clone(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        roles: Default::default(),
        email: None,
        expires_at: now + TimeDelta::hours(1),
    };
    let bob = Principal {
        id: "bob".into(),
        ..alice.clone()
    };
    for person in [&alice, &bob] {
        owner
            .upsert_role_assignment(&tenant, &person.id, "project", &project, "owner")
            .await?;
    }
    let resource = ResourceRef::project(&alice, &project);
    let registry = PostgresKnowledgeRegistry::new(runtime.store.database().clone());
    let listed = |version: String, kind| {
        let (registry, tenant, project) = (registry.clone(), tenant.clone(), project.clone());
        async move {
            PostgresKnowledgeRegistry::list_assets_for_scope(
                &registry,
                &tenant,
                Some(&project),
                Some(&version),
                kind,
                100,
                0,
            )
            .await
            .map(|(items, _)| items)
        }
    };

    let requested = runtime.request_publication(&alice, &resource, 1).await?;
    assert!(listed(first.clone(), None).await?.is_empty());
    let (record, replay) = publish(&runtime, requested, &bob).await?;
    assert_eq!(record, replay);
    let assets = listed(first.clone(), None).await?;
    assert_eq!(assets.len(), 6);
    assert!(assets.iter().all(|asset| asset.origin_kind == "power_bi"));
    let columns = listed(first.clone(), Some(AssetKind::Column)).await?;
    let names: BTreeSet<_> = columns
        .iter()
        .map(|asset| asset.display_name.as_str())
        .collect();
    assert_eq!(names, NAMES.into());
    let transaction = runtime.store.transaction(&tenant).await?;
    let metric: String = transaction
        .query_one(
            "SELECT metric_id FROM knowledge_metric_registry WHERE canonical_version_id=$1",
            &[&first],
        )
        .await?
        .get(0);
    transaction.commit().await?;
    let described = registry.describe_metric(&tenant, &metric).await?;
    assert_eq!(described["metric"]["display_name"], "Token count/total");
    assert_eq!(described["metric"]["owner"], "bob");
    assert!(registry.describe_metric("foreign", &metric).await.is_err());

    let requested = runtime.request_publication(&alice, &resource, 2).await?;
    let (record, _) = publish(&runtime, requested, &bob).await?;
    assert_eq!(record["target_version"], 2);
    assert!(listed(second, None).await?.is_empty());

    let undo = runtime.request_rollback(&bob, &resource, 1).await?;
    publish(&runtime, undo, &alice).await?;
    assert_eq!(listed(first, None).await?, assets);
    registry
        .project_published_version(&tenant, &project, 1)
        .await?;
    runtime.store.close().await;
    owner.close().await;
    Ok(())
}
