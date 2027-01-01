mod live_support;

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use dataviz_semantic_authoring::{Operation, PresentationOperation, SemanticModel};
use dataviz_service_catalog::blank_project_triple;
use dataviz_service_core::write_receipt::{UnresolvedWrite, VerifiedWriteOutcome, WriteReceipt};
use dataviz_service_core::{
    Database, JobStatus, MemoryObjects, ObjectBackend, Principal, ServiceError, ServiceResult,
    UploadLinkState, Version,
};
use dataviz_service_store::{
    APPLY_AUTHORING_PERMISSION, BeforeDelete, DatasetManifest, DatasetSnapshotStorage,
    DatasetStatus, DeliveredRevision, HistoryAnchor, Materialization, NewExternalSecret,
    PostgresStore, PreparedSnapshot, PreparedSnapshots, Proposal, PublicationKind, RollbackRequest,
    SnapshotScan, StoreOptions, VersionJobCompletion, VersionState, canonical_sha256, sha256_hex,
};
use serde_json::{Value, json};

use live_support::{
    EDITOR, Seed, assert_conflict, canonical, insert_version, metric, open_store, policy, seed,
    seed_project,
};

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn authoring_is_durable_replayable_and_compare_and_swap() {
    let seed = seed().await;
    assert!(seed.store.ready().await.unwrap());
    let mut request = seed.request("mutation-1", vec![metric("Revenue")]);
    request.message = "Add Revenue".to_owned();
    assert_eq!(seed.apply(&request).await.unwrap_err().status, 403);
    seed.grant_editor(EDITOR).await;

    let created = seed.apply(&request).await.unwrap();
    assert_eq!(created.version_number, 2);
    assert_eq!(seed.apply(&request).await.unwrap().id, created.id);

    let state = seed
        .store
        .get_authoring_state(&seed.tenant, &seed.project)
        .await
        .unwrap();
    assert_eq!(state.head.version_number, 2);
    assert_eq!(state.head.semantic["metrics"][0]["name"], "Revenue");
    assert_eq!(state.head.parent_version_id.as_ref(), Some(&seed.version));
    assert_eq!(state.head.created_by.as_deref(), Some(EDITOR));

    request.message = "Changed message".to_owned();
    assert_conflict(seed.apply(&request).await, "different immutable content");
    let stale = seed.request("mutation-stale", vec![metric("Margin")]);
    assert_conflict(seed.apply(&stale).await, "stale");
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn two_writers_cannot_both_advance_the_same_head() {
    let seed = seed().await;
    seed.grant_editor(EDITOR).await;
    let first = seed.request("writer-a", vec![metric("Metric A")]);
    let second = seed.request("writer-b", vec![metric("Metric B")]);
    let (first, second) = tokio::join!(seed.apply(&first), seed.apply(&second));
    assert_ne!(first.is_ok(), second.is_ok());
    assert_conflict(if first.is_err() { first } else { second }, "stale");
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn semantic_rls_changes_require_the_capability_and_the_grant() {
    let seed = seed().await;
    seed.grant_editor(EDITOR).await;
    let mut request = seed.request("rls-add", vec![policy()]);
    assert_conflict(seed.apply(&request).await, "dedicated security capability");
    request.can_manage_rls = true;
    assert_eq!(seed.apply(&request).await.unwrap_err().status, 403);
    seed.grant(EDITOR, "manage_rls").await;
    let second = seed.apply(&request).await.unwrap();

    let mut rollback = RollbackRequest {
        principal_id: EDITOR.to_owned(),
        idempotency_key: "rollback".to_owned(),
        base_version: 2,
        base_checksum: second.checksum,
        target_version: 1,
        message: String::new(),
        can_manage_rls: false,
    };
    let denied = seed
        .store
        .rollback_authoring_to_draft(&seed.tenant, &seed.project, &rollback)
        .await;
    assert_eq!(denied.unwrap_err().status, 403);
    seed.grant(EDITOR, "revert").await;
    let blocked = seed
        .store
        .rollback_authoring_to_draft(&seed.tenant, &seed.project, &rollback)
        .await;
    assert_conflict(blocked, "Rollback cannot mutate semantic RLS policy");
    rollback.can_manage_rls = true;
    let third = seed
        .store
        .rollback_authoring_to_draft(&seed.tenant, &seed.project, &rollback)
        .await
        .unwrap();
    assert_eq!(third.version_number, 3);
    assert_eq!(third.checksum, seed.checksum);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn drafts_rederive_the_render_plan_and_validate_cross_references() {
    let seed = seed().await;
    seed.grant_editor(EDITOR).await;
    let visual = |name: &str, field: &str| {
        PresentationOperation::parse(&json!({
            "kind": "add",
            "target": "visual",
            "name": name,
            "page_id": "page-1",
            "payload": {
                "visual_id": name,
                "intent": "bar",
                "bindings": [{"binding_id": "b1", "field_name": field, "role": "value"}],
            },
        }))
        .unwrap()
    };
    let mut invalid = seed.request("invalid", vec![]);
    invalid.presentation_ops = vec![visual("v1", "NonExistentField")];
    let error = seed.apply(&invalid).await.unwrap_err();
    assert!(
        error
            .message
            .contains("references nonexistent semantic field"),
        "{}",
        error.message
    );

    let mut request = seed.request("plan", vec![]);
    request.presentation_ops = vec![visual("authored-bar", "Amount")];
    let created = seed.apply(&request).await.unwrap();
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    let row = transaction
        .query_one(
            "SELECT render_plan, runtime_results FROM versions WHERE tenant_id=$1 AND id=$2",
            &[&seed.tenant, &created.id],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let plan: Value = row.get(0);
    assert_eq!(
        plan["metadata"]["derivation"],
        "semantic+presentation+interaction"
    );
    assert_eq!(plan["visuals"].as_array().unwrap().len(), 1);
    assert_eq!(plan["visuals"][0]["name"], "authored-bar");
    assert_eq!(plan["visuals"][0]["page"], "page-1");
    assert!(row.get::<_, Option<Value>>(1).is_none());
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn canonical_versions_are_never_overwritten() {
    let seed = seed().await;
    let snapshot = canonical("v1");
    let materialized = seed
        .store
        .materialize_version(
            &seed.tenant,
            &seed.version,
            &Materialization {
                render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
                semantic_model: Some(snapshot.payload["semantic"].clone()),
                presentation_ir: Some(snapshot.payload["presentation"].clone()),
                interaction_ir: Some(snapshot.payload["interaction"].clone()),
                ..Materialization::default()
            },
        )
        .await;
    assert_conflict(materialized, "cannot be overwritten by materialization");
    let enqueued = seed
        .store
        .enqueue_job(&seed.job("import", &seed.version))
        .await;
    assert_conflict(enqueued, "already populated or authored");
    seed.store.close().await;
}

async fn new_project() -> Seed {
    let store = open_store().await;
    let (tenant, project) = seed_project(&store).await;
    let version = format!("{project}-v1");
    let (semantic, presentation, interaction, checksum) =
        blank_project_triple(&project, "New project").unwrap();
    let transaction = store.transaction(&tenant).await.unwrap();
    transaction
        .execute(
            "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active,
                 semantic_model, presentation_ir, interaction_ir, created_by, message, created_at)
             VALUES ($1,$2,$3,1,$4,true,$5,$6,$7,$8,'Project created',now())",
            &[
                &tenant,
                &project,
                &version,
                &checksum,
                &semantic,
                &presentation,
                &interaction,
                &EDITOR,
            ],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let seed = Seed {
        store,
        tenant,
        project,
        version,
        checksum,
    };
    seed.grant_editor(EDITOR).await;
    seed
}

async fn finish_import(seed: &Seed) -> ServiceResult<bool> {
    let (job, lease_token) = seed
        .store
        .claim_job(&seed.tenant, 60)
        .await
        .unwrap()
        .unwrap();
    let imported = canonical("imported");
    let completion = VersionJobCompletion {
        job_id: job.id,
        lease_token,
        project_id: seed.project.clone(),
        version_id: seed.version.clone(),
        result: json!({"status": "ok"}),
        materialization: Materialization {
            render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
            semantic_model: Some(imported.payload["semantic"].clone()),
            presentation_ir: Some(imported.payload["presentation"].clone()),
            interaction_ir: Some(imported.payload["interaction"].clone()),
            ..Materialization::default()
        },
        sources: Vec::new(),
    };
    seed.store
        .complete_version_job(&seed.tenant, &completion)
        .await
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_untouched_new_project_accepts_one_import() {
    let seed = new_project().await;
    let first = seed.job("first", &seed.version);
    assert!(seed.store.enqueue_job(&first).await.unwrap().1);
    assert!(finish_import(&seed).await.unwrap());
    let (job, created) = seed.store.enqueue_job(&first).await.unwrap();
    assert!(!created);
    let state = seed
        .store
        .get_authoring_state(&seed.tenant, &seed.project)
        .await
        .unwrap();
    assert_eq!(state.head.version_number, 2);
    assert_eq!(state.head.parent_version_id.as_ref(), Some(&seed.version));
    let imported = seed
        .store
        .get_version(&seed.tenant, &job.version_id)
        .await
        .unwrap();
    assert_eq!(
        (imported.version_number, imported.checksum),
        (2, canonical("imported").checksum)
    );
    let start = seed
        .store
        .get_version(&seed.tenant, &seed.version)
        .await
        .unwrap();
    assert_eq!(start.checksum, seed.checksum);
    for version in [&seed.version, &job.version_id] {
        assert_conflict(
            seed.store.enqueue_job(&seed.job("again", version)).await,
            "already populated or authored",
        );
    }
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_import_never_replaces_a_project_edited_meanwhile() {
    let seed = new_project().await;
    let first = seed.job("first", &seed.version);
    assert!(seed.store.enqueue_job(&first).await.unwrap().1);
    let region = Operation::parse(&json!({
        "kind": "add",
        "target": "parameter",
        "name": "Region",
        "payload": {"name": "Region", "data_type": "string"},
    }))
    .unwrap();
    let edited = seed
        .apply(&seed.request("edit", vec![region]))
        .await
        .unwrap();
    assert_eq!(edited.version_number, 2);
    assert_conflict(finish_import(&seed).await, "cannot be overwritten");
    assert_conflict(
        seed.store
            .enqueue_job(&seed.job("again", &seed.version))
            .await,
        "already populated or authored",
    );
    let version = seed
        .store
        .get_version(&seed.tenant, &seed.version)
        .await
        .unwrap();
    assert_eq!(version.checksum, seed.checksum);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn job_leases_fence_completion_and_enqueue_is_idempotent() {
    let seed = seed().await;
    let target = format!("{}-import", seed.project);
    seed.store
        .create_version(
            &seed.tenant,
            Version {
                id: target.clone(),
                project_id: seed.project.clone(),
                version_number: 2,
                checksum: "0".repeat(64),
                is_active: true,
                created_at: Utc::now(),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let request = seed.job("import", &target);
    let (job, created) = seed.store.enqueue_job(&request).await.unwrap();
    assert!(created);
    let (replayed, created) = seed.store.enqueue_job(&request).await.unwrap();
    assert!(!created);
    assert_eq!(replayed.id, job.id);
    let mut different = request.clone();
    different
        .input_payload
        .insert("source_artifact".to_owned(), json!("other.twbx"));
    assert_conflict(
        seed.store.enqueue_job(&different).await,
        "different job request",
    );

    let (claimed, token) = seed
        .store
        .claim_job(&seed.tenant, 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (claimed.id.as_str(), claimed.status),
        (job.id.as_str(), JobStatus::Running)
    );
    assert_eq!(token.len(), 64);
    let polled = seed.store.get_job(&seed.tenant, &job.id).await.unwrap();
    assert_eq!(json!(polled), json!(claimed));
    assert!(
        seed.store
            .claim_job(&seed.tenant, 60)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !seed
            .store
            .heartbeat_job(&seed.tenant, &job.id, "forged", 60)
            .await
            .unwrap()
    );
    assert!(
        seed.store
            .heartbeat_job(&seed.tenant, &job.id, &token, 60)
            .await
            .unwrap()
    );

    let snapshot = canonical("imported");
    let mut completion = VersionJobCompletion {
        job_id: job.id.clone(),
        lease_token: "forged".to_owned(),
        project_id: seed.project.clone(),
        version_id: target.clone(),
        result: json!({"status": "ok"}),
        materialization: Materialization {
            render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
            semantic_model: Some(snapshot.payload["semantic"].clone()),
            presentation_ir: Some(snapshot.payload["presentation"].clone()),
            interaction_ir: Some(snapshot.payload["interaction"].clone()),
            ..Materialization::default()
        },
        sources: Vec::new(),
    };
    let complete = |completion: VersionJobCompletion| {
        let (store, tenant) = (seed.store.clone(), seed.tenant.clone());
        async move { store.complete_version_job(&tenant, &completion).await }
    };
    assert!(!complete(completion.clone()).await.unwrap());
    let untouched = seed.store.get_version(&seed.tenant, &target).await.unwrap();
    assert_eq!(untouched.checksum, "0".repeat(64));
    completion.lease_token = token;
    assert!(complete(completion.clone()).await.unwrap());
    let imported = seed.store.get_version(&seed.tenant, &target).await.unwrap();
    assert_eq!(imported.checksum, snapshot.checksum);
    assert!(!complete(completion).await.unwrap());
    let finished = seed.store.get_job(&seed.tenant, &job.id).await.unwrap();
    assert_eq!(finished.status, JobStatus::Completed);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn simultaneous_write_receipts_have_one_winner_per_principal_and_operation() {
    let seed = new_project().await;
    let claim = async |actor: &str, op: &str| {
        seed.store
            .reserve_write(&WriteReceipt {
                tenant: seed.tenant.clone(),
                principal: actor.into(),
                operation: op.into(),
                key_digest: sha256_hex(b"retry"),
            })
            .await
    };
    for operation in [
        "Invitations",
        "UploadLinks",
        "Bookmarks",
        "Bookmark",
        "Analysis",
        "Upload",
        "DataRoles",
    ] {
        let (a, b) = tokio::join!(claim("alice", operation), claim("alice", operation));
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(
            claim("alice", operation).await.unwrap_err().code,
            "WRITE_RECONCILIATION_REQUIRED"
        );
        assert_eq!(claim("bob", operation).await.unwrap(), 1);
    }
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn write_receipts_commit_with_links_and_roll_back_duplicate_effects() {
    let seed = new_project().await;
    let person = uploader(&seed.tenant);
    let receipt = WriteReceipt {
        tenant: seed.tenant.clone(),
        principal: person.id.clone(),
        operation: "POST:UploadLinks".into(),
        key_digest: sha256_hex(b"same-key"),
    };
    let create = async |store: &PostgresStore, project: &str, token: &[u8]| {
        receipt
            .atomic(store.create_upload_link(&person, project, "Sales.twb", &sha256_hex(token)))
            .await
    };
    assert_eq!(
        create(&seed.store, "missing", b"invalid")
            .await
            .unwrap_err()
            .status,
        403
    );
    seed.store.check_write(&receipt).await.unwrap();
    let (left, right) = tokio::join!(
        create(&seed.store, &seed.project, b"left"),
        create(&seed.store, &seed.project, b"right")
    );
    let failed = match (left, right) {
        (Ok(_), Err(error)) | (Err(error), Ok(_)) => error,
        _ => panic!("expected one committed upload link"),
    };
    assert_eq!(failed.code, "DUPLICATE_WRITE");
    seed.store.close().await;
    let fresh = open_store().await;
    assert_eq!(
        fresh.check_write(&receipt).await.unwrap_err().code,
        "DUPLICATE_WRITE"
    );
    assert_eq!(
        create(&fresh, &seed.project, b"again")
            .await
            .unwrap_err()
            .code,
        "DUPLICATE_WRITE"
    );
    let tx = fresh.transaction(&seed.tenant).await.unwrap();
    let count: i64 = tx
        .query_one(
            "SELECT count(*) FROM upload_links WHERE tenant_id=$1 AND project_id=$2",
            &[&seed.tenant, &seed.project],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    tx.commit().await.unwrap();
    fresh.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn write_receipts_recover_only_verified_outcomes_and_fence_late_writers() {
    let seed = new_project().await;
    let receipt = WriteReceipt {
        tenant: seed.tenant.clone(),
        principal: "alice".into(),
        operation: "POST:Upload".into(),
        key_digest: sha256_hex(b"upload"),
    };
    let first = seed.store.reserve_write(&receipt).await.unwrap();
    seed.store.close().await;
    let fresh = open_store().await;
    assert_eq!(
        fresh.reserve_write(&receipt).await.unwrap_err().code,
        "WRITE_RECONCILIATION_REQUIRED"
    );
    assert!(
        fresh
            .reconcile_write(
                &receipt,
                first,
                UnresolvedWrite::Uncertain,
                VerifiedWriteOutcome::Applied
            )
            .await
            .is_err()
    );
    fresh
        .reconcile_write(
            &receipt,
            first,
            UnresolvedWrite::Pending,
            VerifiedWriteOutcome::NoEffectAfterQuiescence,
        )
        .await
        .unwrap();
    let (a, b) = tokio::join!(fresh.reserve_write(&receipt), fresh.reserve_write(&receipt));
    assert_ne!(a.is_ok(), b.is_ok());
    let next = a.or(b).unwrap();
    assert_eq!(next, first + 1);
    assert!(fresh.finish_write(&receipt, first, true).await.is_err());
    fresh.finish_write(&receipt, next, false).await.unwrap();
    assert_eq!(
        fresh.reserve_write(&receipt).await.unwrap_err().code,
        "WRITE_RECONCILIATION_REQUIRED"
    );
    fresh
        .reconcile_write(
            &receipt,
            next,
            UnresolvedWrite::Uncertain,
            VerifiedWriteOutcome::Applied,
        )
        .await
        .unwrap();
    assert!(
        fresh
            .reconcile_write(
                &receipt,
                next,
                UnresolvedWrite::Uncertain,
                VerifiedWriteOutcome::NoEffectAfterQuiescence
            )
            .await
            .is_err()
    );
    assert_eq!(
        fresh.reserve_write(&receipt).await.unwrap_err().code,
        "DUPLICATE_WRITE"
    );
    fresh.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn upload_submission_is_fenced_and_only_abandoned_staging_expires() {
    let seed = new_project().await;
    let tenant = &seed.tenant;
    let objects = Arc::new(MemoryObjects::default());
    let mut options = StoreOptions::default();
    options.lifecycle.enabled = true;
    options.image_storage = Some(objects.clone());
    let store = PostgresStore::from_database(seed.store.database().clone(), options)
        .await
        .unwrap();
    let mut request = seed.job("gc", &seed.version);
    let key = format!("{tenant}/uploads/{}/file.twbx", seed.project);
    request
        .input_payload
        .insert("source_key".to_owned(), json!(key));
    let maintenance = store.transaction(tenant).await.unwrap();
    let lock = dataviz_service_store::advisory_key(&format!("dataviz:lifecycle:{tenant}"));
    maintenance
        .query_one("SELECT pg_advisory_xact_lock($1)", &[&lock])
        .await
        .unwrap();
    assert!(
        store
            .enqueue_job(&request)
            .await
            .unwrap_err()
            .message
            .contains("maintenance")
    );
    maintenance.commit().await.unwrap();
    assert_eq!(store.enqueue_job(&request).await.unwrap_err().status, 404);
    objects.put_if_absent(&key, b"data").await.unwrap();
    assert!(store.enqueue_job(&request).await.unwrap().1);
    let (job, token) = store.claim_job(tenant, 60).await.unwrap().unwrap();
    let prefix = format!(
        "{tenant}/projects/{}/versions/{}/staging/{}",
        seed.project, seed.version, job.id
    );
    let keep = format!("{prefix}/retry-abc/plan.json");
    let discard = format!("{prefix}/plan.json");
    let foreign = format!("{prefix}/../other");
    for path in [&keep, &discard, &foreign] {
        objects.put_if_absent(path, b"artifact").await.unwrap();
    }
    let later = Utc::now() + TimeDelta::days(2);
    assert_eq!(
        store
            .collect_abandoned_uploads(tenant, later)
            .await
            .unwrap(),
        0
    );
    assert!(
        store
            .complete_job(tenant, &job.id, &token, &json!({"artifact_keys":[keep]}))
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .collect_abandoned_uploads(tenant, later)
            .await
            .unwrap(),
        1
    );
    assert!(!objects.exists(&discard).await.unwrap());
    for path in [&keep, &key, &foreign] {
        assert!(objects.exists(path).await.unwrap());
    }
    assert!(!store.enqueue_job(&request).await.unwrap().1);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn delayed_jobs_do_not_block_a_ready_job_or_leak_errors_after_cancel() {
    let seed = new_project().await;
    let store = &seed.store;
    let tenant = &seed.tenant;
    let first = seed.job("waiting", &seed.version);
    store.enqueue_job(&first).await.unwrap();
    let (job, token) = store.claim_job(tenant, 60).await.unwrap().unwrap();
    assert!(
        store
            .fail_job(tenant, &job.id, &token, "TEMPORARY", "try again", true)
            .await
            .unwrap()
    );
    let next = seed.job("ready", &seed.version);
    store.enqueue_job(&next).await.unwrap();
    assert_eq!(
        store.jobs_ahead(tenant, &next.job_id).await.unwrap(),
        Some(0)
    );
    assert!(store.cancel_job(tenant, &job.id).await.unwrap());
    let cancelled = store.get_job(tenant, &job.id).await.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert!(cancelled.error_code.is_none() && cancelled.error_message.is_none());
    store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_tenant_directory_lists_only_active_ids_and_opens_nothing_else() {
    let store = open_store().await;
    let (active, _) = seed_project(&store).await;
    let (suspended, _) = seed_project(&store).await;
    let transaction = store.transaction(&suspended).await.unwrap();
    transaction
        .execute(
            "UPDATE tenants SET status='suspended' WHERE id=$1",
            &[&suspended],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let listed = store.active_tenants().await.unwrap();
    assert!(listed.contains(&active) && !listed.contains(&suspended));

    const IDS: &str = "SELECT public.active_tenant_ids()";
    const ROWS: &str = "SELECT id FROM public.tenants";
    let role = format!("directory_{active}");
    let admin = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL").unwrap();
    let admin = Database::new(&admin, 1).unwrap().dedicated().await.unwrap();
    admin
        .batch_execute(&format!(
            "BEGIN;
             CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS;
             GRANT USAGE ON SCHEMA public TO {role};
             GRANT SELECT ON public.tenants TO {role};
             SET LOCAL ROLE {role};
             SET LOCAL app.tenant_directory = 'on';
             SAVEPOINT without_permission"
        ))
        .await
        .unwrap();
    assert!(admin.query(ROWS, &[]).await.unwrap().is_empty());
    assert!(admin.query(IDS, &[]).await.is_err());
    admin
        .batch_execute(&format!(
            "ROLLBACK TO SAVEPOINT without_permission;
             RESET ROLE;
             GRANT EXECUTE ON FUNCTION public.active_tenant_ids() TO {role};
             SET LOCAL ROLE {role}"
        ))
        .await
        .unwrap();
    let ids = admin.query(IDS, &[]).await.unwrap();
    assert!(ids.iter().any(|row| row.get::<_, &str>(0) == active));
    let setting = admin
        .query_one("SELECT current_setting('app.tenant_directory')", &[])
        .await
        .unwrap();
    assert_eq!(setting.get::<_, &str>(0), "");
    assert!(admin.query(ROWS, &[]).await.unwrap().is_empty());
    admin.batch_execute("ROLLBACK").await.unwrap();
    store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn worker_activity_separates_waiting_running_and_finished_work() {
    let seed = new_project().await;
    let store = &seed.store;
    let tenant = seed.tenant.as_str();
    let run = async |statement: &str| {
        let transaction = store.transaction(tenant).await.unwrap();
        transaction.execute(statement, &[&tenant]).await.unwrap();
        transaction.commit().await.unwrap();
    };
    let idle = store.worker_activity(tenant).await.unwrap();
    assert!(idle.waiting_seconds.is_none() && !idle.busy && idle.finished_seconds.is_none());

    store
        .enqueue_job(&seed.job("watched", &seed.version))
        .await
        .unwrap();
    run("UPDATE jobs SET created_at=now() - interval '20 minutes' WHERE tenant_id=$1").await;
    let waiting = store.worker_activity(tenant).await.unwrap();
    assert!(waiting.waiting_seconds.unwrap() >= 1200.0 && !waiting.busy);

    let (job, token) = store.claim_job(tenant, 60).await.unwrap().unwrap();
    let running = store.worker_activity(tenant).await.unwrap();
    assert!(running.waiting_seconds.is_none() && running.busy);

    run("UPDATE jobs SET lease_expires_at=now() - interval '5 minutes' WHERE tenant_id=$1").await;
    let abandoned = store.worker_activity(tenant).await.unwrap();
    let since = abandoned.waiting_seconds.unwrap();
    assert!((300.0..1200.0).contains(&since) && !abandoned.busy);

    run("UPDATE jobs SET lease_expires_at=now() + interval '5 minutes' WHERE tenant_id=$1").await;
    assert!(
        store
            .fail_job(tenant, &job.id, &token, "TEMPORARY", "try again", false)
            .await
            .unwrap()
    );
    let finished = store.worker_activity(tenant).await.unwrap();
    assert!(finished.waiting_seconds.is_none() && !finished.busy);
    assert!(finished.finished_seconds.unwrap() < 60.0);

    run("INSERT INTO tabular_refresh_schedules(tenant_id,id,project_id,profile_id,expected_source_id,
             principal_id,generation,interval_seconds,next_due_at)
         SELECT tenant_id,'watched',id,'profile','pgsrc_' || repeat('0',64),'editor','one',3600,
             now() - interval '30 minutes' FROM projects WHERE tenant_id=$1")
    .await;
    let overdue = store.worker_activity(tenant).await.unwrap();
    assert!(overdue.waiting_seconds.unwrap() >= 1800.0);
    run("UPDATE tabular_refresh_schedules SET enabled=false WHERE tenant_id=$1").await;
    let paused = store.worker_activity(tenant).await.unwrap();
    assert!(paused.waiting_seconds.is_none());
    store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_failed_job_waits_before_its_next_attempt() {
    let seed = new_project().await;
    let request = seed.job("transient", &seed.version);
    seed.store.enqueue_job(&request).await.unwrap();
    let claim = async || seed.store.claim_job(&seed.tenant, 60).await.unwrap();
    let (job, token) = claim().await.unwrap();
    let failed = seed
        .store
        .fail_job(
            &seed.tenant,
            &job.id,
            &token,
            "INTERNAL_JOB_ERROR",
            "Storage is starting.",
            true,
        )
        .await
        .unwrap();
    assert!(failed);
    let waiting = seed.store.get_job(&seed.tenant, &job.id).await.unwrap();
    assert_eq!(waiting.status, JobStatus::Pending);
    assert_eq!(waiting.error_code.as_deref(), Some("INTERNAL_JOB_ERROR"));
    assert_eq!(
        waiting.error_message.as_deref(),
        Some("Storage is starting.")
    );
    assert!(claim().await.is_none());
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    let seconds: f64 = transaction
        .query_one(
            "UPDATE jobs SET lease_expires_at = lease_expires_at - interval '6 seconds'
             WHERE tenant_id=$1 AND id=$2
             RETURNING extract(epoch FROM lease_expires_at + interval '6 seconds'
                 - clock_timestamp())::float8",
            &[&seed.tenant, &job.id],
        )
        .await
        .unwrap()
        .get(0);
    transaction.commit().await.unwrap();
    assert!((3.0..=5.0).contains(&seconds), "{seconds}");
    assert_eq!(claim().await.unwrap().0.id, job.id);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn proposal_approval_is_atomic_and_replayable() {
    let seed = seed().await;
    let proposal = seed.proposal("agent-1");
    seed.store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    assert_eq!(
        seed.approve(&proposal, "human-1").await.unwrap_err().status,
        403
    );
    seed.grant_editor("human-1").await;
    seed.grant_editor("agent-1").await;
    assert_conflict(seed.approve(&proposal, "agent-1").await, "cannot approve");
    let listed = async |tenant: &str| {
        seed.store
            .list_agent_proposals(tenant, &seed.project)
            .await
            .unwrap()
    };
    let pending = listed(&seed.tenant).await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["proposal_id"], json!(proposal.proposal_id));
    assert_eq!(
        pending[0]["proposal_sha256"],
        json!(proposal.sha256().unwrap())
    );
    assert_eq!(pending[0]["status"], "pending");
    assert_eq!(pending[0]["current"], true);
    assert_eq!(pending[0]["message"], "add Region parameter");
    assert_eq!(
        pending[0]["changes"],
        json!([{"kind":"add","target":"parameter","name":"Region","title":null}])
    );
    assert!(listed("foreign-tenant").await.is_empty());
    let detail = async |tenant: &str| {
        seed.store
            .agent_proposal_detail(tenant, &seed.project, &proposal.proposal_id)
            .await
    };
    let reviewed = detail(&seed.tenant).await.unwrap();
    assert_eq!(reviewed["proposal_sha256"], pending[0]["proposal_sha256"]);
    assert_ne!(reviewed["base"], reviewed["candidate"]);
    assert_eq!(
        reviewed["candidate"],
        proposal.candidate.as_ref().unwrap().payload()
    );
    assert_eq!(detail("foreign-tenant").await.unwrap_err().status, 404);

    let created = seed.approve(&proposal, "human-1").await.unwrap();
    let decided = listed(&seed.tenant).await;
    assert_eq!(decided[0]["status"], "approved");
    assert_eq!(decided[0]["draft_version_id"], json!(created.id));
    assert_eq!(decided[0]["current"], false);
    let settled = detail(&seed.tenant).await.unwrap();
    assert_eq!(settled["status"], "approved");
    assert_eq!(settled["candidate"], reviewed["candidate"]);
    let replayed = seed.approve(&proposal, "human-1").await.unwrap();
    assert_eq!(created.id, format!("agent-{}", proposal.proposal_id));
    assert_eq!(replayed.id, created.id);
    assert_eq!(created.version_number, 2);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_proposal_is_not_current_after_a_version_with_the_same_content() {
    let seed = seed().await;
    seed.grant_editor("human-1").await;
    let proposal = seed.proposal("agent-1");
    seed.store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    let current = async || {
        let listed = seed
            .store
            .list_agent_proposals(&seed.tenant, &seed.project)
            .await
            .unwrap();
        listed[0]["current"].clone()
    };
    assert_eq!(current().await, true);
    let refreshed = format!("{}-v2", seed.project);
    insert_version(
        &seed.store,
        (&seed.tenant, &seed.project, &refreshed),
        2,
        &canonical("v1"),
    )
    .await;
    assert_eq!(current().await, false);
    assert_conflict(
        seed.approve(&proposal, "human-1").await,
        "base version is stale",
    );
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn proposals_reject_forged_and_tampered_content() {
    let seed = seed().await;
    seed.grant_editor("human-1").await;
    let proposal = seed.proposal("agent-1");
    seed.store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    let forged = Proposal {
        author: "different-agent".to_owned(),
        ..proposal.clone()
    };
    assert_conflict(
        seed.store.save_agent_proposal(forged).await,
        "different immutable content",
    );
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "UPDATE agent_proposals
             SET proposal_payload=jsonb_set(proposal_payload, '{identity,message}', $1)
             WHERE tenant_id=$2 AND proposal_id=$3",
            &[&json!("tampered"), &seed.tenant, &proposal.proposal_id],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_conflict(seed.approve(&proposal, "human-1").await, "tampered");
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn unreadable_proposals_are_listed_as_high_cost_and_never_approved() {
    let seed = seed().await;
    seed.grant_editor("human-1").await;
    let readable = seed.proposal("agent-1");
    let unreadable = seed.proposal("agent-1");
    for proposal in [&readable, &unreadable] {
        seed.store
            .save_agent_proposal(proposal.clone())
            .await
            .unwrap();
    }
    let candidate = unreadable.candidate.as_ref().unwrap().payload();
    let mut identity = unreadable.identity_payload(Some(&canonical_sha256(&candidate).unwrap()));
    identity["presentation_ops"] = json!([{"kind": "retired"}]);
    let digest = canonical_sha256(&identity).unwrap();
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    let changed = transaction
        .execute(
            "UPDATE agent_proposals
             SET proposal_payload=jsonb_set(proposal_payload, '{identity}', $1),
                 proposal_sha256=$2
             WHERE tenant_id=$3 AND proposal_id=$4",
            &[&identity, &digest, &seed.tenant, &unreadable.proposal_id],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_eq!(changed, 1);

    let listed = async || {
        seed.store
            .list_agent_proposals(&seed.tenant, &seed.project)
            .await
            .unwrap()
    };
    let pending = listed().await;
    assert_eq!(pending.len(), 2);
    for (proposal, high_cost) in [(&readable, false), (&unreadable, true)] {
        let entry = pending
            .iter()
            .find(|entry| entry["proposal_id"] == json!(proposal.proposal_id))
            .unwrap();
        assert_eq!(entry["high_cost"], high_cost);
    }
    for confirmed in [false, true] {
        assert_conflict(
            seed.store
                .approve_agent_proposal_to_draft(
                    &seed.tenant,
                    &unreadable.proposal_id,
                    "human-1",
                    confirmed,
                    confirmed,
                )
                .await,
            "Stored proposal operations are invalid.",
        );
    }
    assert!(
        listed()
            .await
            .iter()
            .all(|entry| entry["status"] == "pending")
    );
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn authoring_settles_the_applied_proposal() {
    let seed = seed().await;
    seed.grant_editor(EDITOR).await;
    let proposal = seed.proposal("agent-1");
    seed.store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    let mut request = seed.request("applied", proposal.semantic_ops.clone());
    request.applied_proposal_id = Some(proposal.proposal_id.clone());
    assert_eq!(seed.apply(&request).await.unwrap_err().status, 403);
    seed.grant(EDITOR, APPLY_AUTHORING_PERMISSION).await;
    let draft = seed.apply(&request).await.unwrap();
    assert_eq!(seed.apply(&request).await.unwrap().id, draft.id);

    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    let row = transaction
        .query_one(
            "SELECT status, decided_by, draft_version_id FROM agent_proposals
             WHERE tenant_id=$1 AND proposal_id=$2",
            &[&seed.tenant, &proposal.proposal_id],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_eq!(row.get::<_, &str>(0), "approved");
    assert_eq!(row.get::<_, &str>(1), EDITOR);
    assert_eq!(row.get::<_, &str>(2), draft.id);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn publication_replays_rejects_stale_candidates_and_rolls_back() {
    let seed = seed().await;
    let second = format!("{}-v2", seed.project);
    let snapshot = canonical("v2");
    insert_version(
        &seed.store,
        (&seed.tenant, &seed.project, &second),
        2,
        &snapshot,
    )
    .await;
    let first = seed.candidate(1, PublicationKind::Publish).await;
    let competing = seed.candidate(2, PublicationKind::Publish).await;
    let open = async |tenant: &str| -> Vec<(String, Option<String>)> {
        seed.store
            .open_publication_requests(tenant, &seed.project)
            .await
            .unwrap()
            .into_iter()
            .map(|(candidate, approval)| (candidate.id, approval))
            .collect()
    };
    assert_eq!(
        open(&seed.tenant).await,
        [(competing.id.clone(), None), (first.id.clone(), None)]
    );
    assert!(open("foreign-tenant").await.is_empty());
    let refused = seed.approval(&first, "requester").await.unwrap_err();
    assert_eq!(
        refused.message,
        "The publication requester cannot approve the same candidate."
    );
    let approval = seed.approval(&first, "approver").await.unwrap();
    let competing_approval = seed.approval(&competing, "approver").await.unwrap();
    assert_eq!(
        open(&seed.tenant).await[1],
        (first.id.clone(), Some(approval.id.clone()))
    );
    assert_eq!(
        seed.activate(&first, &approval).await.unwrap_err().status,
        403
    );
    seed.grant("approver", "publish").await;
    let published = seed.activate(&first, &approval).await.unwrap();
    let replayed = seed.activate(&first, &approval).await.unwrap();
    assert_eq!(replayed.id, published.id);
    assert_conflict(
        seed.activate(&competing, &competing_approval).await,
        "stale",
    );
    assert!(open(&seed.tenant).await.is_empty());

    let next = seed.candidate(2, PublicationKind::Publish).await;
    let next_approval = seed.approval(&next, "approver").await.unwrap();
    let twin = seed.candidate(2, PublicationKind::Publish).await;
    let twin_approval = seed.approval(&twin, "approver").await.unwrap();
    seed.activate(&next, &next_approval).await.unwrap();
    let rollback = seed.candidate(1, PublicationKind::Rollback).await;
    let rollback_approval = seed.approval(&rollback, "approver").await.unwrap();
    seed.grant("approver", "revert").await;
    let record = seed.activate(&rollback, &rollback_approval).await.unwrap();
    assert_eq!(
        (record.previous_version, record.target_version),
        (Some(2), 1)
    );
    assert_conflict(seed.activate(&twin, &twin_approval).await, "stale");
    let history: Vec<i64> = seed
        .store
        .get_publication_history(&seed.tenant, &seed.project)
        .await
        .unwrap()
        .iter()
        .map(|record| record.target_version)
        .collect();
    assert_eq!(history, [1, 2, 1]);
    assert_eq!(
        seed.store
            .get_publication_candidate("foreign-tenant", &first.id)
            .await
            .unwrap_err()
            .status,
        404
    );
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn access_checks_and_request_quotas_follow_the_tenant() {
    let seed = seed().await;
    let can_read = |principal: &'static str| {
        let (store, tenant, version) = (&seed.store, &seed.tenant, &seed.version);
        async move {
            store
                .can_read_version(tenant, principal, version)
                .await
                .unwrap()
        }
    };
    assert!(!can_read("reader").await);
    seed.store
        .upsert_role_assignment(&seed.tenant, "reader", "version", &seed.version, "viewer")
        .await
        .unwrap();
    assert!(can_read("reader").await);

    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "INSERT INTO api_quotas(tenant_id, requests_per_minute, requests_per_day)
             VALUES ($1, 0, 5)
             ON CONFLICT (tenant_id) DO UPDATE
             SET requests_per_minute=0, requests_per_day=5",
            &[&seed.tenant],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let consume = async |principal: &str, units: i64| {
        seed.store
            .consume_api_request(&seed.tenant, principal, units)
            .await
            .map_err(|error| (error.status, error.message))
    };
    let refused = |message: &str| Err((429, message.to_owned()));
    let own = "The day request quota for one user was exceeded.";
    assert_eq!(consume("busy", 5).await, refused(own));
    consume("busy", 4).await.unwrap();
    assert_eq!(consume("busy", 1).await, refused(own));
    consume("other", 1).await.unwrap();
    assert_eq!(
        consume("other", 1).await,
        refused("The day request quota was exceeded.")
    );
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "UPDATE api_quotas SET requests_per_day=0, principal_requests_per_day=5
             WHERE tenant_id=$1",
            &[&seed.tenant],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    consume("busy", 1).await.unwrap();
    assert_eq!(consume("busy", 1).await, refused(own));
    consume("other", 4).await.unwrap();
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn job_claims_reuse_their_statements_and_still_check_the_tenant() {
    let seed = new_project().await;
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let database = Database::new(&dsn, 1).unwrap();
    let store = PostgresStore::from_database(database.clone(), StoreOptions::default())
        .await
        .unwrap();
    let prepared = async || {
        let connection = database.connection().await.unwrap();
        let rows = connection
            .query(
                "SELECT name FROM pg_prepared_statements
                 WHERE statement LIKE 'SELECT status FROM tenants%'
                    OR statement LIKE 'SELECT COALESCE(q.concurrent_jobs%'
                 ORDER BY name",
                &[],
            )
            .await
            .unwrap();
        let names: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
        names
    };
    let claim = async || store.claim_job(&seed.tenant, 60).await.unwrap();
    assert!(claim().await.is_none());
    let first = prepared().await;
    assert_eq!(first.len(), 2);
    let request = seed.job("reused", &seed.version);
    let (job, _) = store.enqueue_job(&request).await.unwrap();
    assert_eq!(claim().await.unwrap().0.id, job.id);
    assert_eq!(prepared().await, first);

    let transaction = store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "UPDATE tenants SET status='suspended' WHERE id=$1",
            &[&seed.tenant],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert!(claim().await.is_none());
    let refused = store.enqueue_job(&seed.job("late", &seed.version)).await;
    assert_eq!(refused.unwrap_err().status, 403);
    let missing = store.claim_job("missing-tenant", 60).await;
    assert_eq!(missing.unwrap_err().status, 404);
    assert!(claim().await.is_none());
    store.close().await;
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn extra_jobs_wait_in_order_until_the_queue_is_full() {
    let seed = new_project().await;
    let limits = async |running: i32, waiting: i32| {
        let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
        transaction
            .execute(
                "INSERT INTO api_quotas(tenant_id, concurrent_jobs, queued_jobs)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (tenant_id) DO UPDATE
                 SET concurrent_jobs=EXCLUDED.concurrent_jobs, queued_jobs=EXCLUDED.queued_jobs",
                &[&seed.tenant, &running, &waiting],
            )
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    };
    let enqueue = async |key: &str| {
        seed.store
            .enqueue_job(&seed.job(key, &seed.version))
            .await
            .map(|(job, _)| job.id)
            .map_err(|error| (error.status, error.message))
    };
    let claim = async || {
        let claimed = seed.store.claim_job(&seed.tenant, 60).await.unwrap();
        claimed.map(|(job, token)| (job.id, token))
    };
    let ahead = async |job: &str| seed.store.jobs_ahead(&seed.tenant, job).await.unwrap();

    limits(1, 2).await;
    let running = enqueue("running").await.unwrap();
    let (claimed, token) = claim().await.unwrap();
    assert_eq!(claimed, running);
    let next = enqueue("next").await.unwrap();
    let last = enqueue("last").await.unwrap();
    assert_eq!(
        enqueue("too many").await,
        Err((
            429,
            "The job queue is full (2 waiting). Try again when some jobs finish.".to_owned()
        ))
    );
    assert!(claim().await.is_none());
    assert_eq!(ahead(&running).await, None);
    assert_eq!(ahead(&next).await, Some(0));
    assert_eq!(ahead(&last).await, Some(1));

    let failed = seed
        .store
        .fail_job(&seed.tenant, &running, &token, "TEST", "Stopped.", false)
        .await;
    assert!(failed.unwrap());
    assert_eq!(claim().await.unwrap().0, next);
    assert_eq!(ahead(&last).await, Some(0));
    enqueue("room again").await.unwrap();
    limits(0, 100).await;
    assert_eq!(
        enqueue("disabled").await,
        Err((429, "Jobs are disabled for this workspace.".to_owned()))
    );
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn many_tenants_at_once_only_reach_their_own_rows() {
    const TENANTS: usize = 24;
    const ROUNDS: usize = 5;
    let mut seeds = Vec::new();
    for _ in 0..TENANTS {
        seeds.push(new_project().await);
    }
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let shared =
        PostgresStore::from_database(Database::new(&dsn, 3).unwrap(), StoreOptions::default())
            .await
            .unwrap();
    let mut work = tokio::task::JoinSet::new();
    for (index, seed) in seeds.iter().enumerate() {
        let foreign = &seeds[(index + 1) % TENANTS];
        let requests: Vec<_> = (0..ROUNDS)
            .map(|round| seed.job(&format!("job-{round}"), &seed.version))
            .collect();
        let (store, tenant, project) = (shared.clone(), seed.tenant.clone(), seed.project.clone());
        let (foreign_project, foreign_version) = (foreign.project.clone(), foreign.version.clone());
        work.spawn(async move {
            for request in requests {
                let (job, created) = store.enqueue_job(&request).await.unwrap();
                assert!(created);
                assert_eq!(job.tenant_id, tenant);
                store
                    .consume_api_request(&tenant, "person", 1)
                    .await
                    .unwrap();
                store
                    .create_upload_link(
                        &uploader(&tenant),
                        &project,
                        "Sales.twb",
                        &sha256_hex(request.job_id.as_bytes()),
                    )
                    .await
                    .unwrap();
                let projects = store.list_projects(&tenant).await.unwrap();
                let names: Vec<_> = projects.iter().map(|found| found.id.as_str()).collect();
                assert_eq!(names, [project.as_str()]);
                let refused = store.get_project(&tenant, &foreign_project).await;
                assert_eq!(refused.unwrap_err().status, 404);
                let refused = store.get_version(&tenant, &foreign_version).await;
                assert_eq!(refused.unwrap_err().status, 404);
                let transaction = store.transaction(&tenant).await.unwrap();
                for table in [
                    "projects",
                    "versions",
                    "jobs",
                    "api_usage",
                    "api_principal_usage",
                    "upload_links",
                ] {
                    let statement = format!("SELECT DISTINCT tenant_id::text FROM {table}");
                    let rows = transaction.query(statement.as_str(), &[]).await.unwrap();
                    let seen: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
                    assert_eq!(seen, [tenant.as_str()], "{table}");
                }
                transaction.commit().await.unwrap();
            }
            let waiting = store.count_jobs_by_status(&tenant, "PENDING").await;
            assert_eq!(waiting.unwrap(), ROUNDS as i64);
        });
    }
    while let Some(finished) = work.join_next().await {
        finished.unwrap();
    }
    shared.close().await;
    for seed in seeds {
        seed.store.close().await;
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_published_unassigned_data_role_survives_twenty_newer_drafts() {
    let seed = seed().await;
    let mut secured = canonical("Secured");
    secured.payload["semantic"]["rls_intents"] = json!([{
        "name":"data_role:Regional","entity":"Sales",
        "expression":{"kind":"literal","value":true,"data_type":"boolean"}
    }]);
    let snapshot = dataviz_service_store::CanonicalIr::parse(
        &secured.payload["semantic"],
        &secured.payload["presentation"],
        &secured.payload["interaction"],
    )
    .unwrap()
    .snapshot()
    .unwrap();
    insert_version(
        &seed.store,
        (&seed.tenant, &seed.project, "secured"),
        2,
        &snapshot,
    )
    .await;
    let candidate = seed.candidate(2, PublicationKind::Publish).await;
    let approval = seed.approval(&candidate, "approver").await.unwrap();
    seed.grant("approver", "publish").await;
    seed.activate(&candidate, &approval).await.unwrap();
    seed.store
        .upsert_role_assignment(&seed.tenant, "owner", "project", &seed.project, "owner")
        .await
        .unwrap();
    let newer = canonical("newer");
    for n in 3..=22 {
        insert_version(
            &seed.store,
            (&seed.tenant, &seed.project, &format!("draft-{n}")),
            n,
            &newer,
        )
        .await;
    }
    let roster = seed
        .store
        .data_role_members(&seed.tenant, "owner", &seed.project)
        .await
        .unwrap();
    assert_eq!(roster.get("Regional"), Some(&Vec::new()));
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn data_roles_belong_to_members_and_say_which_roles_are_in_use() {
    let seed = seed().await;
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let change = async |actor: &str, add: &[&str], remove: &[&str]| {
        seed.store
            .change_data_role_members(
                &seed.tenant,
                actor,
                &seed.project,
                "West",
                &names(add),
                &names(remove),
            )
            .await
    };
    let held = async |principal: &str| {
        seed.store
            .data_roles(&seed.tenant, &seed.project, principal)
            .await
            .unwrap()
    };
    seed.grant_editor(EDITOR).await;
    assert_eq!(change(EDITOR, &["ana"], &[]).await.unwrap_err().status, 403);
    seed.store
        .upsert_role_assignment(&seed.tenant, "owner", "project", &seed.project, "owner")
        .await
        .unwrap();
    assert!(held("ana").await.is_empty());
    change("owner", &["ana", "bo"], &[]).await.unwrap();
    let member = names(&["data_role:West", "data_role_assigned:West"]);
    assert_eq!(held("ana").await, member);
    assert_eq!(held("cy").await, names(&["data_role_assigned:West"]));
    let checked = async |expected: &[&str]| {
        seed.store
            .change_data_role_members_if_current(
                &seed.tenant,
                "owner",
                &seed.project,
                "West",
                (&names(&["cy"]), &names(&["ana"])),
                Some(&names(expected)),
            )
            .await
    };
    assert_eq!(checked(&[]).await.unwrap_err().code, "DATA_ROLE_STALE");
    assert_eq!(held("ana").await, member);
    checked(&["bo", "ana"]).await.unwrap();
    assert_eq!(checked(&["ana", "bo"]).await.unwrap_err().status, 409);
    assert_eq!(held("cy").await, member);
    assert_eq!(held("ana").await, names(&["data_role_assigned:West"]));
    let members = seed
        .store
        .data_role_members(&seed.tenant, "owner", &seed.project)
        .await
        .unwrap();
    assert_eq!(members["West"], ["bo", "cy"]);
    change("owner", &[], &["bo", "cy"]).await.unwrap();
    assert!(held("cy").await.is_empty());
    seed.store.close().await;
}

async fn refused_after_revocation<T: std::fmt::Debug>(
    seed: &Seed,
    change: impl Future<Output = ServiceResult<T>>,
) {
    seed.store
        .upsert_role_assignment(&seed.tenant, "owner", "project", &seed.project, "owner")
        .await
        .unwrap();
    let digest = sha256_hex(format!("dataviz:workspace-membership:{}", seed.tenant).as_bytes());
    let key = u64::from_str_radix(&digest[..16], 16).unwrap() as i64;
    let holder = seed.store.transaction(&seed.tenant).await.unwrap();
    holder
        .execute("SELECT pg_advisory_xact_lock($1::bigint)", &[&key])
        .await
        .unwrap();
    let revoke = async {
        for _ in 0..200 {
            let waiting: i64 = holder
                .query_one(
                    "SELECT count(*) FROM pg_locks
                       WHERE locktype='advisory' AND NOT granted
                         AND ((classid::bigint << 32) | objid::bigint) = $1::bigint",
                    &[&key],
                )
                .await
                .unwrap()
                .get(0);
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        holder
            .execute(
                "DELETE FROM role_assignments WHERE tenant_id=$1 AND principal_id='owner'",
                &[&seed.tenant],
            )
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    let (changed, ()) = tokio::join!(change, revoke);
    assert_eq!(changed.unwrap_err().status, 403);
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_revocation_that_commits_first_stops_a_waiting_change() {
    let seed = seed().await;
    let (add, none) = (BTreeSet::from(["ana".to_owned()]), BTreeSet::new());
    refused_after_revocation(
        &seed,
        seed.store.change_data_role_members(
            &seed.tenant,
            "owner",
            &seed.project,
            "West",
            &add,
            &none,
        ),
    )
    .await;
    refused_after_revocation(
        &seed,
        seed.store.save_external_secret(
            &seed.tenant,
            "owner",
            &seed.project,
            NewExternalSecret {
                server_key: "server",
                username: "reader",
                key_id: "key",
                secret: b"sealed",
            },
        ),
    )
    .await;
    refused_after_revocation(
        &seed,
        seed.store
            .delete_external_secret(&seed.tenant, "owner", &seed.project, "server"),
    )
    .await;
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn row_level_security_isolates_tenants_for_restricted_roles() {
    let first = seed().await;
    let second = seed().await;
    let setup_dsn = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL")
        .unwrap_or_else(|_| std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap());
    let admin_store = PostgresStore::new(&setup_dsn, StoreOptions::default())
        .await
        .unwrap();
    let admin = admin_store.transaction(&first.tenant).await.unwrap();
    admin
        .batch_execute(
            "DO $$
             BEGIN
                 IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'dataviz_store_rls_test') THEN
                     CREATE ROLE dataviz_store_rls_test NOSUPERUSER NOBYPASSRLS;
                 END IF;
                 GRANT dataviz_store_rls_test TO CURRENT_USER;
                 GRANT SELECT ON versions TO dataviz_store_rls_test;
             END
             $$",
        )
        .await
        .unwrap();
    admin.commit().await.unwrap();

    for (own, foreign) in [(&first, &second), (&second, &first)] {
        let transaction = admin_store.transaction(&own.tenant).await.unwrap();
        transaction
            .batch_execute("SET LOCAL ROLE dataviz_store_rls_test")
            .await
            .unwrap();
        for (tenant, expected) in [(&own.tenant, 1i64), (&foreign.tenant, 0)] {
            let visible: i64 = transaction
                .query_one(
                    "SELECT count(*) FROM versions WHERE tenant_id=$1",
                    &[tenant],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(visible, expected);
        }
        transaction.commit().await.unwrap();
    }
    admin_store.close().await;
    first.store.close().await;
    second.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn readers_only_reach_versions_that_were_published() {
    let seed = seed().await;
    let version = |number: i64| format!("{}-v{number}", seed.project);
    for number in 2..=3 {
        let id = version(number);
        insert_version(
            &seed.store,
            (&seed.tenant, &seed.project, &id),
            number,
            &canonical(&format!("v{number}")),
        )
        .await;
    }
    seed.grant("reader", "read").await;
    seed.grant("author", "read").await;
    seed.grant("author", "author").await;
    seed.grant("reviewer", "read").await;
    seed.grant("reviewer", "publish").await;
    let ids = [seed.version.clone(), version(2), version(3)];
    let readable = async |principal: &str| {
        let mut allowed = Vec::new();
        for id in &ids {
            allowed.push(
                seed.store
                    .can_read_version(&seed.tenant, principal, id)
                    .await
                    .unwrap(),
            );
        }
        allowed
    };
    let drafts = async |principal: &str| {
        seed.store
            .can_read_drafts(&seed.tenant, principal, &seed.project)
            .await
            .unwrap()
    };
    assert_eq!(readable("reader").await, [false; 3]);
    let unpublished = seed
        .store
        .get_authoring_state_summary(&seed.tenant, &seed.project, true)
        .await;
    assert_eq!(unpublished.unwrap_err().status, 404);
    let nothing = seed
        .store
        .published_version_id(&seed.tenant, &seed.project)
        .await;
    assert_eq!(nothing.unwrap(), None);

    let candidate = seed.candidate(2, PublicationKind::Publish).await;
    let approval = seed.approval(&candidate, "approver").await.unwrap();
    seed.grant("approver", "publish").await;
    seed.activate(&candidate, &approval).await.unwrap();

    assert_eq!(readable("reader").await, [false, true, false]);
    let published = async |tenant: &str| {
        seed.store
            .published_version_id(tenant, &seed.project)
            .await
            .unwrap()
    };
    assert_eq!(published(&seed.tenant).await, Some(version(2)));
    assert_eq!(published("foreign-tenant").await, None);
    assert_eq!(readable("author").await, [true; 3]);
    assert_eq!(readable("reviewer").await, [true; 3]);
    assert!(!drafts("reader").await);
    assert!(drafts("author").await);
    assert!(drafts("reviewer").await);

    let state = async |published_only: bool| {
        let state = seed
            .store
            .get_authoring_state_summary(&seed.tenant, &seed.project, published_only)
            .await
            .unwrap();
        let history: Vec<_> = state.history.iter().map(|v| v.version_number).collect();
        (state.head.version_number, history)
    };
    assert_eq!(state(true).await, (2, vec![2]));
    assert_eq!(state(false).await, (3, vec![1, 2, 3]));
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn access_and_revision_come_from_one_read_and_roles_keep_theirs_last() {
    let seed = seed().await;
    let store = &seed.store;
    let other = seed_project(store).await;
    let change = async |statement: &str| {
        let transaction = store.transaction(&seed.tenant).await.unwrap();
        transaction
            .execute(statement, &[&seed.tenant, &seed.version])
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    };
    let state = async |tenant: &str, version: &str| {
        store
            .version_state(tenant, "reader", version)
            .await
            .unwrap()
    };
    let known = async |readable: bool| {
        let stored = store
            .query_version_row(&seed.tenant, &seed.version)
            .await
            .unwrap();
        let expected = VersionState {
            revision: Some(stored.runtime_revision.clone()),
            readable,
        };
        assert_eq!(state(&seed.tenant, &seed.version).await, expected);
        stored.runtime_revision
    };
    known(false).await;
    seed.grant_editor("reader").await;
    let first = known(true).await;
    for (tenant, version) in [
        (seed.tenant.as_str(), "missing"),
        (other.0.as_str(), seed.version.as_str()),
    ] {
        assert_eq!(state(tenant, version).await, VersionState::default());
    }

    let reader = Principal {
        id: "reader".to_owned(),
        ..uploader(&seed.tenant)
    };
    let model = |roles: Value| {
        SemanticModel::parse(&json!({
            "schema_version": "2.0.0", "name": "m",
            "entities": [{"name": "Sales", "fields": [{"name": "region", "data_type": "string"}]}],
            "rls_intents": [{"name": "region", "entity": "Sales", "roles": roles,
                "expression": {"kind": "literal", "value": true, "data_type": "boolean"}}],
        }))
        .unwrap()
    };
    let (open, secured) = (model(json!([])), model(json!(["editor"])));
    let none = BTreeSet::new();
    let editor = BTreeSet::from(["editor".to_owned()]);
    let deliver = async |model: &SemanticModel, roles: &BTreeSet<String>, observed: &str| {
        let revision = DeliveredRevision {
            expected: &first,
            observed,
        };
        store
            .validate_query_delivery(
                &seed.tenant,
                &seed.version,
                Some(&reader),
                Some(model),
                roles,
                revision,
            )
            .await
            .map_err(|error| error.status)
    };
    assert_eq!(deliver(&open, &none, &first).await, Ok(()));
    assert_eq!(deliver(&open, &editor, &first).await, Err(403));
    assert_eq!(deliver(&secured, &editor, &first).await, Ok(()));
    assert_eq!(deliver(&secured, &none, &first).await, Err(403));

    change("UPDATE versions SET render_plan='{}' WHERE tenant_id=$1 AND id=$2").await;
    let second = known(true).await;
    assert_ne!(first, second);
    assert_eq!(deliver(&open, &none, &first).await, Ok(()));
    assert_eq!(deliver(&open, &none, &second).await, Err(412));
    assert_eq!(deliver(&secured, &editor, &first).await, Err(412));
    assert_eq!(deliver(&secured, &none, &second).await, Err(403));

    change(
        "UPDATE tenants SET status='suspended' WHERE id=$1 AND EXISTS (SELECT 1 FROM versions WHERE id=$2)",
    )
    .await;
    known(false).await;
    change("UPDATE tenants SET status='active' WHERE id=$1 AND EXISTS (SELECT 1 FROM versions WHERE id=$2)").await;
    known(true).await;
    store
        .delete_role_assignment(&seed.tenant, "reader", "project", &seed.project)
        .await
        .unwrap();
    known(false).await;
    change("DELETE FROM versions WHERE tenant_id=$1 AND id=$2").await;
    assert_eq!(
        state(&seed.tenant, &seed.version).await,
        VersionState::default()
    );
    store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn single_reads_adopt_their_tenant_and_leave_none_behind() {
    const ADOPTED: &str = "SELECT coalesce(current_setting('app.tenant_id', true), '')";
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let database = Database::new(&dsn, 1).unwrap();
    for tenant in ["first", "second"] {
        let row = database.tenant_row(tenant, ADOPTED, &[]).await.unwrap();
        assert_eq!(row.unwrap().get::<_, &str>(0), tenant);
        let connection = database.connection().await.unwrap();
        let left = connection.query_one(ADOPTED, &[]).await.unwrap();
        assert_eq!(left.get::<_, &str>(0), "");
        drop(connection);
        assert!(
            database
                .tenant_row(tenant, "SELECT 1/0", &[])
                .await
                .is_err()
        );
    }
    let row = database.tenant_row("third", ADOPTED, &[]).await.unwrap();
    assert_eq!(row.unwrap().get::<_, &str>(0), "third");
    database.close();
}

async fn backend(database: &Database) -> i32 {
    let connection = database.connection().await.unwrap();
    let row = connection
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap();
    row.get(0)
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn version_images_stay_scoped_and_a_missing_one_keeps_its_connection() {
    let seed = seed().await;
    let other = seed_project(&seed.store).await;
    let bytes = b"image";
    let digest = sha256_hex(bytes);
    let behind = sha256_hex(b"page");
    let objects = Arc::new(MemoryObjects::default());
    let page_key = format!("{}/images/{}/{behind}", seed.tenant, seed.project);
    assert!(objects.put_if_absent(&page_key, b"page").await.unwrap());
    let key = format!("{}/images/{}/{digest}", seed.tenant, seed.project);
    assert!(objects.put_if_absent(&key, bytes).await.unwrap());
    let plan = json!({"visuals": [{"kind": "image", "image": {"sha256": digest}}]});
    let presentation = json!({"pages": [{"properties": {"image": {"sha256": behind}}}]});
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    transaction
        .batch_execute("ALTER TABLE versions DISABLE TRIGGER versions_write_once_fence")
        .await
        .unwrap();
    transaction
        .execute(
            "UPDATE versions SET render_plan=$3, semantic_model='{}'::jsonb, presentation_ir=$4, interaction_ir='{}'::jsonb WHERE tenant_id=$1 AND id=$2",
            &[&seed.tenant, &seed.version, &plan, &presentation],
        )
        .await
        .unwrap();
    transaction
        .batch_execute("ALTER TABLE versions ENABLE TRIGGER versions_write_once_fence")
        .await
        .unwrap();
    transaction.commit().await.unwrap();

    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let database = Database::new(&dsn, 1).unwrap();
    let options = StoreOptions {
        image_storage: Some(objects),
        ..StoreOptions::default()
    };
    let store = PostgresStore::from_database(database.clone(), options)
        .await
        .unwrap();
    let before = backend(&database).await;
    let absent = sha256_hex(b"absent");
    for (tenant, version, digest) in [
        (seed.tenant.as_str(), seed.version.as_str(), absent.as_str()),
        (seed.tenant.as_str(), "missing", digest.as_str()),
        (other.0.as_str(), seed.version.as_str(), digest.as_str()),
    ] {
        let missing = store.version_image(tenant, version, digest).await;
        assert_eq!(missing.unwrap_err().status, 404);
    }
    let found = store
        .version_image(&seed.tenant, &seed.version, &digest)
        .await;
    assert_eq!(found.unwrap(), bytes);
    let page = store
        .version_image(&seed.tenant, &seed.version, &behind)
        .await;
    assert_eq!(page.unwrap(), b"page");
    assert_eq!(backend(&database).await, before);
    store.close().await;
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_refused_request_keeps_its_connection() {
    let seed = seed().await;
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let database = Database::new(&dsn, 1).unwrap();
    let store = PostgresStore::from_database(database.clone(), StoreOptions::default())
        .await
        .unwrap();
    let before = backend(&database).await;
    let consume = async |principal: &str, units: i64| {
        store
            .consume_api_request(&seed.tenant, principal, units)
            .await
            .map_err(|error| error.message)
    };
    let refused = |message: &str| Err(message.to_owned());
    let tenant = "The minute request quota was exceeded.";
    let own = "The minute request quota for one user was exceeded.";
    assert_eq!(consume("busy", 121).await, refused(tenant));
    assert_eq!(consume("busy", 91).await, refused(own));
    assert_eq!(backend(&database).await, before);
    consume("busy", 90).await.unwrap();
    assert_eq!(consume("busy", 1).await, refused(own));
    consume("other", 30).await.unwrap();
    assert_eq!(consume("other", 1).await, refused(tenant));
    assert_eq!(backend(&database).await, before);
    store.close().await;
    seed.store.close().await;
}

fn uploader(tenant: &str) -> Principal {
    Principal {
        id: "uploader".to_owned(),
        tenant_id: tenant.to_owned(),
        issuer: "https://auth.test".to_owned(),
        audiences: BTreeSet::new(),
        scopes: BTreeSet::new(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: Utc::now(),
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_upload_link_is_claimed_once_and_survives_a_dead_server() {
    let seed = new_project().await;
    let other = new_project().await;
    let (store, tenant) = (&seed.store, seed.tenant.as_str());
    let person = uploader(tenant);
    let digest = sha256_hex(b"secret token");
    let link = store
        .create_upload_link(&person, &seed.project, "Sales.twb", &digest)
        .await
        .unwrap();
    let id = link.id.as_str();
    assert_eq!(link.state, UploadLinkState::Open);
    let left = link.expires_at - Utc::now();
    assert!(left > TimeDelta::minutes(14) && left < TimeDelta::minutes(16));
    let missing = store
        .create_upload_link(&person, &other.project, "Sales.twb", &sha256_hex(b"other"))
        .await;
    assert_eq!(missing.unwrap_err().status, 403);
    let usable = async |tenant: &str, digest: &str| {
        store
            .usable_upload_link(tenant, digest)
            .await
            .unwrap()
            .map(|link| link.id)
    };
    assert_eq!(usable(tenant, &digest).await.as_deref(), Some(id));
    assert_eq!(usable(&other.tenant, &digest).await, None);
    assert_eq!(usable(tenant, &sha256_hex(b"unknown")).await, None);
    let transaction = store.transaction(tenant).await.unwrap();
    let row: String = transaction
        .query_one("SELECT upload_links::text FROM upload_links", &[])
        .await
        .unwrap()
        .get(0);
    transaction.commit().await.unwrap();
    assert!(row.contains(&digest) && !row.contains("secret token"));

    let claim = async |claim: &str, seconds: i32| {
        store
            .claim_upload_link(tenant, id, claim, seconds)
            .await
            .unwrap()
    };
    let (first, second) = tokio::join!(claim("a", 60), claim("b", 60));
    assert_ne!(first, second);
    let (winner, loser) = if first { ("a", "b") } else { ("b", "a") };
    let state = async || {
        store
            .upload_link(&person, &seed.project, id)
            .await
            .unwrap()
            .unwrap()
            .state
    };
    assert_eq!(state().await, UploadLinkState::Uploading);
    assert!(!store.release_upload_link(tenant, id, loser).await.unwrap());
    assert!(store.release_upload_link(tenant, id, winner).await.unwrap());
    assert_eq!(state().await, UploadLinkState::Open);

    assert!(claim("dead", 0).await);
    assert!(claim("alive", 60).await);
    assert!(
        !store
            .hold_upload_link(tenant, id, "dead", 60)
            .await
            .unwrap()
    );
    let finish = async |claim: &str| {
        store
            .complete_upload_link(tenant, id, claim, "tenant/uploads/file.twb", 11)
            .await
            .unwrap()
    };
    assert!(!finish("dead").await);
    assert!(finish("alive").await);
    assert!(!finish("alive").await && !claim("again", 60).await);
    assert_eq!(usable(tenant, &digest).await, None);
    let done = store
        .upload_link(&person, &seed.project, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, UploadLinkState::Completed);
    assert_eq!(done.source_key.as_deref(), Some("tenant/uploads/file.twb"));
    assert_eq!(done.size_bytes, Some(11));
    let stranger = Principal {
        id: "stranger".to_owned(),
        ..uploader(tenant)
    };
    let hidden = store.upload_link(&stranger, &seed.project, id).await;
    assert!(hidden.unwrap().is_none());
    other.store.close().await;
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn open_upload_links_are_limited_expire_and_are_pruned() {
    let seed = new_project().await;
    let (store, tenant) = (&seed.store, seed.tenant.as_str());
    let person = uploader(tenant);
    let create = async |person: &Principal, token: &str| {
        store
            .create_upload_link(
                person,
                &seed.project,
                "Sales.twb",
                &sha256_hex(token.as_bytes()),
            )
            .await
            .map(|link| link.id)
            .map_err(|error| error.code)
    };
    for number in 0..10 {
        create(&person, &format!("token-{number}")).await.unwrap();
    }
    let refused = Err("UPLOAD_LINKS_LIMIT".to_owned());
    assert_eq!(create(&person, "one more").await, refused);
    let stranger = Principal {
        id: "stranger".to_owned(),
        ..uploader(tenant)
    };
    create(&stranger, "another person").await.unwrap();
    let transaction = store.transaction(tenant).await.unwrap();
    transaction
        .execute(
            "UPDATE upload_links
                SET created_at=now() - interval '2 days', expires_at=now() - interval '1 day'
              WHERE principal_id=$1",
            &[&person.id],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let expired = sha256_hex(b"token-0");
    let found = store.usable_upload_link(tenant, &expired).await.unwrap();
    assert!(found.is_none());
    let fresh = create(&person, "one more").await.unwrap();
    store
        .prune_api_usage(tenant, TimeDelta::hours(1), Utc::now())
        .await
        .unwrap();
    let transaction = store.transaction(tenant).await.unwrap();
    let left: i64 = transaction
        .query_one("SELECT count(*) FROM upload_links", &[])
        .await
        .unwrap()
        .get(0);
    transaction.commit().await.unwrap();
    assert_eq!(left, 2);
    let link = store.upload_link(&person, &seed.project, &fresh).await;
    assert_eq!(link.unwrap().unwrap().state, UploadLinkState::Open);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn cached_reads_follow_the_stored_row_and_never_grant_access() {
    let seed = seed().await;
    let store = &seed.store;
    let other = seed_project(store).await;
    let change = async |statement: &str| {
        let transaction = store.transaction(&seed.tenant).await.unwrap();
        transaction
            .execute(statement, &[&seed.tenant, &seed.version])
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    };
    let head = async || {
        store
            .get_authoring_head(&seed.tenant, &seed.project, false)
            .await
    };
    let page = async |tenant: &str| {
        store
            .runtime_page_row(tenant, &seed.version, None, None)
            .await
    };
    let readable = async || {
        store
            .can_read_version(&seed.tenant, EDITOR, &seed.version)
            .await
            .unwrap()
    };
    let drafts = async || {
        store
            .can_read_drafts(&seed.tenant, EDITOR, &seed.project)
            .await
            .unwrap()
    };
    seed.grant_editor(EDITOR).await;
    for _ in 0..2 {
        assert_eq!(head().await.unwrap().presentation["title"], "v1");
        assert!(page(&seed.tenant).await.unwrap().0.render_plan.is_none());
    }
    let (first, again) = (page(&seed.tenant).await, page(&seed.tenant).await);
    let (first, again) = (first.unwrap(), again.unwrap());
    assert!(std::sync::Arc::ptr_eq(&first.0, &again.0));
    assert!(std::sync::Arc::ptr_eq(&first.1, &again.1));
    assert!(readable().await && drafts().await);

    assert_eq!(page(&other.0).await.unwrap_err().status, 404);
    let foreign = store
        .get_authoring_head(&other.0, &seed.project, false)
        .await;
    assert_eq!(foreign.unwrap_err().status, 404);
    let detail = store
        .get_authoring_version_detail(&seed.tenant, &other.1, &seed.version)
        .await;
    assert_eq!(detail.unwrap_err().status, 404);

    store
        .delete_role_assignment(&seed.tenant, EDITOR, "project", &seed.project)
        .await
        .unwrap();
    assert!(!readable().await && !drafts().await);

    change("UPDATE versions SET render_plan='{\"visuals\":[]}' WHERE tenant_id=$1 AND id=$2").await;
    let row = page(&seed.tenant).await.unwrap();
    assert_eq!(row.0.render_plan, Some(json!({"visuals": []})));

    change(
        "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, semantic_model, presentation_ir, interaction_ir)
         SELECT tenant_id, project_id, id || '-forged', 2, repeat('0', 64), semantic_model, presentation_ir, interaction_ir
         FROM versions WHERE tenant_id=$1 AND id=$2",
    )
    .await;
    for _ in 0..2 {
        assert_eq!(head().await.unwrap_err().status, 409);
    }
    change("DELETE FROM versions WHERE tenant_id=$1 AND id=$2 || '-forged'").await;
    assert_eq!(head().await.unwrap().version_number, 1);
    change("DELETE FROM versions WHERE tenant_id=$1 AND id=$2").await;
    assert_eq!(head().await.unwrap_err().status, 404);
    assert_eq!(page(&seed.tenant).await.unwrap_err().status, 404);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_viewer_opens_on_the_first_visible_page() {
    let seed = seed().await;
    let store = &seed.store;
    let names = ["one", "two", "Overview"];
    for (number, hidden, expected, results) in [
        (2_i64, 0, "one", json!({"a": 1})),
        (3, 1, "two", json!({"b": 2})),
        (4, 2, "Overview", json!({"c": 3})),
        (5, 3, "one", json!({"a": 1})),
    ] {
        let version = format!("{}-{number}", seed.version);
        let pages: Vec<Value> = names
            .iter()
            .enumerate()
            .map(|(index, page)| json!({"page_id": page, "is_hidden": index < hidden}))
            .collect();
        let transaction = store.transaction(&seed.tenant).await.unwrap();
        transaction
            .execute(
                "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, semantic_model, presentation_ir, interaction_ir, render_plan, runtime_results)
                 SELECT tenant_id, project_id, $3::text, $4::bigint, checksum, semantic_model, $5::jsonb, interaction_ir,
                        '{\"visuals\":[{\"name\":\"a\",\"page\":\"one\"},{\"name\":\"b\",\"page\":\"two\"},{\"name\":\"c\"}]}'::jsonb,
                        '{\"visuals\":{\"a\":1,\"b\":2,\"c\":3}}'::jsonb
                 FROM versions WHERE tenant_id=$1 AND id=$2",
                &[&seed.tenant, &seed.version, &version, &number, &json!({"pages": pages})],
            )
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        for (asked, page, visuals) in [
            (None, expected, results),
            (Some("one"), "one", json!({"a": 1})),
        ] {
            let row = store
                .runtime_page_row(&seed.tenant, &version, asked, None)
                .await
                .unwrap();
            assert_eq!(row.1.selected_page.as_deref(), Some(page));
            assert_eq!(row.1.runtime_results.as_ref().unwrap()["visuals"], visuals);
        }
    }
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn history_reads_name_the_missing_piece() {
    let seed = seed().await;
    let store = &seed.store;
    let context = async |project: &str, anchor: Option<(&str, i64)>, published_only: bool| {
        let anchor = anchor.map(|(id, version_number)| HistoryAnchor {
            id: id.to_owned(),
            version_number,
        });
        store
            .get_authoring_history_context(&seed.tenant, project, anchor.as_ref(), published_only)
            .await
            .map(|found| found.anchor.map(|anchor| anchor.version_number))
            .map_err(|error| error.code)
    };
    let restart = || Err("AUTHORING_HISTORY_RESTART_REQUIRED".to_owned());
    let known = Some((seed.version.as_str(), 1));
    assert_eq!(context(&seed.project, None, false).await, Ok(Some(1)));
    assert_eq!(context(&seed.project, known, false).await, Ok(Some(1)));
    assert_eq!(context(&seed.project, None, true).await, Ok(None));
    assert_eq!(context(&seed.project, known, true).await, restart());
    let moved = Some((seed.version.as_str(), 2));
    assert_eq!(context(&seed.project, moved, false).await, restart());
    let missing = Err("RESOURCE_NOT_FOUND".to_owned());
    assert_eq!(context("missing", None, false).await, missing);
    let summary = store
        .get_authoring_state_summary(&seed.tenant, "missing", false)
        .await;
    assert_eq!(summary.unwrap_err().code, "RESOURCE_NOT_FOUND");
    seed.store.close().await;
}

fn wide_numbers() -> (Value, String) {
    let sent = serde_json::from_str("[1e16,1e300,-0.0]").unwrap();
    let stored = format!("[10000000000000000.0,1{}.0,0.0]", "0".repeat(300));
    (sent, stored)
}

fn wide_parameter() -> Value {
    json!({"name": "Limit", "data_type": "decimal", "allowed_values": wide_numbers().0})
}

fn add_wide_parameter() -> Operation {
    Operation::parse(&json!({
        "kind": "add",
        "target": "parameter",
        "name": "Limit",
        "payload": wide_parameter(),
    }))
    .unwrap()
}

async fn assert_wide_head(seed: &Seed, version_number: i64) -> String {
    let state = seed
        .store
        .get_authoring_state(&seed.tenant, &seed.project)
        .await
        .unwrap();
    assert_eq!(state.head.version_number, version_number);
    assert_eq!(
        state.head.semantic["parameters"][0]["allowed_values"].to_string(),
        wide_numbers().1
    );
    state.head.checksum
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_version_without_datasets_reads_as_missing() {
    let seed = seed().await;
    let transaction = seed.store.transaction(&seed.tenant).await.unwrap();
    let changed = transaction
        .execute(
            "UPDATE versions SET datasets=NULL WHERE tenant_id=$1 AND id=$2",
            &[&seed.tenant, &seed.version],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_eq!(changed, 1);
    let row = seed
        .store
        .query_dataset_row(&seed.tenant, &seed.version, "sales")
        .await
        .unwrap();
    assert_eq!(row.status, DatasetStatus::Missing);
    assert!(row.dataset.is_none());
}

struct MetadataOnly;

fn unused<T>() -> ServiceResult<T> {
    Err(ServiceError::internal("not part of this test"))
}

#[async_trait]
impl DatasetSnapshotStorage for MetadataOnly {
    async fn prepare(&self, _: &str, _: &str, _: &Value) -> ServiceResult<PreparedSnapshot> {
        unused()
    }
    async fn assert_publication_unfenced(&self, _: &str) -> ServiceResult<()> {
        unused()
    }
    async fn scan_unreachable(
        &self,
        _: &str,
        _: &BTreeSet<String>,
        _: DateTime<Utc>,
    ) -> ServiceResult<SnapshotScan> {
        unused()
    }
    async fn begin_collection(&self, _: &str) -> ServiceResult<String> {
        unused()
    }
    async fn collect_unreachable(
        &self,
        _: &str,
        _: &BTreeSet<String>,
        _: DateTime<Utc>,
        _: &str,
        _: &dyn BeforeDelete,
        _: Option<&SnapshotScan>,
    ) -> ServiceResult<i64> {
        unused()
    }
    async fn finish_collection(&self, _: &str, _: &str) -> ServiceResult<()> {
        unused()
    }
    async fn abort_collection(&self, _: &str, _: &str) {}
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn wide_numbers_survive_an_edit() {
    let seed = seed().await;
    seed.grant_editor(EDITOR).await;
    let created = seed
        .apply(&seed.request("wide", vec![add_wide_parameter()]))
        .await
        .unwrap();
    assert_eq!(assert_wide_head(&seed, 2).await, created.checksum);
    let mut next = seed.request("after-wide", vec![metric("Revenue")]);
    next.base_version = 2;
    next.base_checksum = created.checksum;
    let following = seed.apply(&next).await.unwrap();
    assert_eq!(assert_wide_head(&seed, 3).await, following.checksum);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn wide_numbers_survive_an_import() {
    let seed = new_project().await;
    let queued = seed.job("wide", &seed.version);
    assert!(seed.store.enqueue_job(&queued).await.unwrap().1);
    let (job, lease_token) = seed
        .store
        .claim_job(&seed.tenant, 60)
        .await
        .unwrap()
        .unwrap();
    let mut imported = canonical("imported").payload;
    imported["semantic"]["parameters"] = json!([wide_parameter()]);
    let completion = VersionJobCompletion {
        job_id: job.id,
        lease_token,
        project_id: seed.project.clone(),
        version_id: seed.version.clone(),
        result: json!({"status": "ok"}),
        materialization: Materialization {
            render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
            semantic_model: Some(imported["semantic"].take()),
            datasets: Some(json!({"sales":[]})),
            presentation_ir: Some(imported["presentation"].take()),
            interaction_ir: Some(imported["interaction"].take()),
            ..Materialization::default()
        },
        sources: Vec::new(),
    };
    assert!(
        seed.store
            .complete_version_job(&seed.tenant, &completion)
            .await
            .unwrap()
    );
    assert_wide_head(&seed, 2).await;
    let tx = seed.store.transaction(&seed.tenant).await.unwrap();
    let row = tx
        .query_one(
            "SELECT v.version_number::bigint FROM pending_source_observations o
        JOIN versions v ON v.tenant_id=o.tenant_id AND v.id=o.version_id
        WHERE o.tenant_id=$1 AND o.datasource='sales'",
            &[&seed.tenant],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i64>(0), 2);
    tx.commit().await.unwrap();
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn wide_numbers_survive_a_proposal_approval() {
    let seed = seed().await;
    seed.grant_editor("human-1").await;
    let operations = vec![add_wide_parameter()];
    let candidate = dataviz_service_store::materialize_authoring_candidate(
        &canonical("v1").ir,
        &operations,
        &[],
        &[],
    )
    .unwrap();
    let proposal = Proposal {
        semantic_ops: operations,
        candidate: Some(candidate),
        ..seed.proposal("agent-1")
    };
    let saved = seed
        .store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    assert_eq!(
        saved.semantic_ops[0].payload.as_ref().unwrap()["allowed_values"].to_string(),
        wide_numbers().1
    );
    seed.store
        .save_agent_proposal(proposal.clone())
        .await
        .unwrap();
    let detail = seed
        .store
        .agent_proposal_detail(&seed.tenant, &seed.project, &proposal.proposal_id)
        .await
        .unwrap();
    assert_eq!(detail["proposal_sha256"], json!(proposal.sha256().unwrap()));
    let created = seed.approve(&proposal, "human-1").await.unwrap();
    assert_eq!(assert_wide_head(&seed, 2).await, created.checksum);
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn related_snapshots_are_read_together() {
    let seed = seed().await;
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let options = StoreOptions {
        snapshot_storage: Some(Arc::new(MetadataOnly)),
        ..StoreOptions::default()
    };
    let store = PostgresStore::new(&dsn, options).await.unwrap();
    let names = ["other", "costs", "sales"].map(str::to_owned);
    let read = async |tenant: &str| {
        store
            .snapshot_query_metadata_batch(tenant, &seed.version, &names)
            .await
    };
    let before = read(&seed.tenant).await.unwrap();
    assert_eq!(before.len(), 3);
    assert!(before.into_iter().all(|row| row.unwrap().is_none()));

    let mut prepared = PreparedSnapshots::new();
    for name in ["sales", "costs"] {
        let sum = "a".repeat(64);
        let manifest = DatasetManifest::from_value(&json!({
            "tenant_id": seed.tenant, "datasource": name,
            "schema": [{"name": "id", "physical_type": "int64", "nullable": false}],
            "logical_content_sha256": sum,
            "files": [{"reference": "objects/file", "sha256": sum, "bytes": 10, "rows": 2}],
            "total_rows": 2, "provenance_references": [],
        }))
        .unwrap();
        let manifest_sha256 = if name == "sales" {
            manifest.sha256().unwrap()
        } else {
            "b".repeat(64)
        };
        prepared.insert(
            name.to_owned(),
            PreparedSnapshot {
                manifest,
                manifest_key: format!("manifests/{manifest_sha256}.json"),
                manifest_sha256,
                dataset_name: format!("Data {name}"),
            },
        );
    }
    let transaction = store.transaction(&seed.tenant).await.unwrap();
    store
        .bind_prepared_snapshots(&transaction, &seed.tenant, &seed.version, &prepared)
        .await
        .unwrap();
    transaction.commit().await.unwrap();

    let found = read(&seed.tenant).await.unwrap();
    assert_eq!(found.len(), 3);
    let missing = found[0].as_ref().unwrap().as_ref().unwrap();
    assert!(missing.snapshot.is_none());
    let invalid = found[1].as_ref().unwrap_err();
    assert_eq!(invalid.message, "Invalid snapshot manifest.");
    let batched = found[2].as_ref().unwrap().as_ref().unwrap();
    let alone = store
        .snapshot_query_metadata(&seed.tenant, &seed.version, "sales")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batched.binding_identity, alone.binding_identity);
    assert_eq!(batched.runtime_revision, alone.runtime_revision);
    assert_eq!(batched.checksum, alone.checksum);
    assert_eq!(batched.dataset_binding_sha256, alone.dataset_binding_sha256);
    let (batched, alone) = (batched.snapshot.as_ref().unwrap(), alone.snapshot.unwrap());
    assert_eq!(batched.manifest, alone.manifest);
    assert_eq!(batched.dataset_name, "Data sales");

    let other = seed_project(&store).await.0;
    assert_eq!(read(&other).await.unwrap_err().status, 404);
    let absent = seed
        .store
        .snapshot_query_metadata_batch(&seed.tenant, &seed.version, &names)
        .await
        .unwrap();
    assert!(absent.into_iter().all(|row| row.unwrap().is_none()));
    store.close().await;
    seed.store.close().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_rollback_leaves_no_external_source_loaded_without_its_data() {
    let seed = seed().await;
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
    let options = StoreOptions {
        snapshot_storage: Some(Arc::new(MetadataOnly)),
        ..StoreOptions::default()
    };
    let store = PostgresStore::new(&dsn, options).await.unwrap();
    store
        .upsert_role_assignment(&seed.tenant, "owner", "project", &seed.project, "owner")
        .await
        .unwrap();
    let loaded_version = format!("{}-v2", seed.project);
    let loaded = canonical("v2");
    insert_version(
        &store,
        (&seed.tenant, &seed.project, &loaded_version),
        2,
        &loaded,
    )
    .await;

    let sum = "a".repeat(64);
    let manifest = DatasetManifest::from_value(&json!({
        "tenant_id": seed.tenant, "datasource": "Sales",
        "schema": [{"name": "id", "physical_type": "int64", "nullable": false}],
        "logical_content_sha256": sum,
        "files": [{"reference": "objects/file", "sha256": sum, "bytes": 10, "rows": 2}],
        "total_rows": 2, "provenance_references": [],
    }))
    .unwrap();
    let manifest_sha256 = manifest.sha256().unwrap();
    let mut prepared = PreparedSnapshots::new();
    prepared.insert(
        "Sales".to_owned(),
        PreparedSnapshot {
            manifest,
            manifest_key: format!("manifests/{manifest_sha256}.json"),
            manifest_sha256,
            dataset_name: "Data Sales".to_owned(),
        },
    );
    let definition = json!({
        "entity": "Sales", "status": "ready",
        "source": {
            "server": {
                "connector": "postgres", "host": "db.example.com",
                "port": 5432, "database": "shop",
            },
            "relation": {"kind": "table", "schema": "public", "name": "orders", "alias": "o"},
            "columns": [],
        },
    });
    let transaction = store.transaction(&seed.tenant).await.unwrap();
    store
        .bind_prepared_snapshots(&transaction, &seed.tenant, &loaded_version, &prepared)
        .await
        .unwrap();
    transaction
        .execute(
            "INSERT INTO external_sources(
                 tenant_id, project_id, entity, definition, server_key, loaded_at
             ) VALUES ($1,$2,'Sales',$3,'postgres://db.example.com:5432/shop',now())",
            &[&seed.tenant, &seed.project, &definition],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();

    let state = async || {
        let sources = store
            .external_sources(&seed.tenant, "owner", &seed.project)
            .await
            .unwrap();
        (sources[0].loaded_at.is_some(), sources[0].loaded_rows)
    };
    assert_eq!(state().await, (true, Some(2)));
    let review = async |actor: &str| {
        store
            .migration_review_count(&seed.tenant, actor, &seed.project)
            .await
    };
    assert_eq!(review("owner").await.unwrap(), 0);
    let transaction = store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "INSERT INTO external_sources(tenant_id, project_id, entity, definition, server_key)
             VALUES ($1,$2,'Waiting',$3,'postgres://db.example.com:5432/shop')",
            &[&seed.tenant, &seed.project, &definition],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_eq!(review("owner").await.unwrap(), 1);
    assert_eq!(review("stranger").await.unwrap_err().status, 403);
    let transaction = store.transaction(&seed.tenant).await.unwrap();
    transaction
        .execute(
            "DELETE FROM external_sources
              WHERE tenant_id=$1 AND project_id=$2 AND entity='Waiting'",
            &[&seed.tenant, &seed.project],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    let rollback = RollbackRequest {
        principal_id: "owner".to_owned(),
        idempotency_key: "undo-load".to_owned(),
        base_version: 2,
        base_checksum: loaded.checksum.clone(),
        target_version: 1,
        message: String::new(),
        can_manage_rls: false,
    };
    store
        .rollback_authoring_to_draft(&seed.tenant, &seed.project, &rollback)
        .await
        .unwrap();
    assert_eq!(state().await, (false, None));
    assert_eq!(review("owner").await.unwrap(), 1);
    store.close().await;
    seed.store.close().await;
}
