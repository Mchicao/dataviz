use arrow_array::{ArrayRef, Int64Array, RecordBatch};
use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use dataviz_server::{
    adapters::{
        FreshnessJobStore, ManagedTabularImportExecutor, PostgresStoreAdapter,
        SourceFreshnessAdapter,
    },
    managed_sources::managed_service,
    runtime::build_runtime,
    settings::{S3Settings, ServiceSettings},
    web,
};
use dataviz_service_catalog::blank_project_triple;
use dataviz_service_core::{
    MemoryObjects, Permission, Principal, Project, Scope, ServiceError, ServiceResult, Tenant,
    TenantTransaction, Version,
};
use dataviz_service_http::{
    ImportAuthorization, PreparationResult, TabularImport, TokenVerifier, build_router,
};
use dataviz_service_insight::{ArtifactSourceObservations, FreshnessStatus, evaluate_freshness};
use dataviz_service_migration::{
    DurableJobStore, VersionJobCompletion, VersionMaterialization,
    dataset::{DatasetColumn, MaterializedDataset},
};
use dataviz_service_sources::{
    AlwaysAuthorized, AuthorizeGuard, Authorizer, CancelGuard, CredentialRef, ImportFinalizer,
    InsertRunOutcome, MissedRunPolicy, NeverCancelled, PgTabularRefreshRepository, PhysicalField,
    PhysicalType, PostgresConfig, PostgresImportParams, PostgresSourceProfile, PrincipalResolver,
    ResourceRef, RunFailure, SourceDirectory, TabularRefreshRepository, TabularRefreshRun,
    TabularRefreshRunStatus, TabularRefreshRunner, TabularRefreshSchedule, TypedTable,
    import_idempotency_key, refresh_run_id,
};
use dataviz_service_store::{JobRequest, Materialization, PostgresStore, StoreOptions};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Allowed;

#[async_trait]
impl ImportAuthorization for Allowed {
    async fn authorize(&self) -> ServiceResult<()> {
        Ok(())
    }
    fn cancel(&self) -> bool {
        false
    }
}

struct Seed {
    owner: PostgresStore,
    restricted: String,
    tenant: String,
    project: String,
    version: String,
}

async fn seed() -> Result<Seed, Box<dyn std::error::Error>> {
    let admin = std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL")?;
    let restricted = std::env::var("DATAVIZ_TEST_DATABASE_URL")?;
    let owner = PostgresStore::new(&admin, StoreOptions::default()).await?;
    owner.migrate().await?;
    let id = Uuid::new_v4().simple().to_string();
    let (tenant, project) = (format!("managed_{id}"), format!("project_{id}"));
    let version = format!("v_{id}");
    let now = Utc::now();
    owner
        .create_tenant(Tenant {
            id: tenant.clone(),
            name: "Managed sources".into(),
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
    let materialization = Materialization {
        render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
        semantic_model: Some(json!({"schema_version": "2.0.0", "name": "sales"})),
        presentation_ir: Some(json!({
            "schema_version": "1.0.0", "doc_id": project, "title": "Sales",
            "pages": [{"page_id": "overview", "name": "Overview"}],
        })),
        interaction_ir: Some(json!({
            "schema_version": "1.1.0", "doc_id": project,
            "pages": [{"page_id": "overview"}],
        })),
        ..Default::default()
    };
    owner
        .materialize_version(&tenant, &version, &materialization)
        .await?;
    Ok(Seed {
        owner,
        restricted,
        tenant,
        project,
        version,
    })
}

fn settings(database_url: &str) -> ServiceSettings {
    let modulus = "kZGR".repeat(85) + "kQ";
    let key = json!({"kty": "RSA", "kid": "test", "alg": "RS256", "e": "AQAB", "n": modulus});
    let mut issuers = serde_json::Map::new();
    issuers.insert("https://auth.dataviz.test".into(), json!({"keys": [key]}));
    ServiceSettings {
        database_url: database_url.into(),
        jwks_by_issuer: issuers,
        worker_tenants: None,
        audiences: vec!["dataviz".into()],
        cors_origins: vec!["http://localhost:8080".into()],
        allowed_hosts: vec!["localhost".into()],
        s3: S3Settings {
            endpoint_url: "http://localhost:9000".into(),
            bucket: "unused".into(),
            access_key_id: "unused".into(),
            secret_access_key: "unused".into(),
            allow_http: true,
        },
        port: 0,
        workspace_accept_url: None,
        motion: None,
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn managed_csv_sources_create_replay_and_reimport() -> TestResult {
    let seed = seed().await?;
    let objects = Arc::new(MemoryObjects::default());
    let runtime = build_runtime(&seed.restricted, objects.clone()).await?;
    let app = web::build(
        &settings(&seed.restricted),
        runtime.clone(),
        objects.clone(),
    )
    .await?;
    let observations = ArtifactSourceObservations::new(objects);
    let store = app.tabular_store.ok_or("tabular store is not configured")?;
    let principal = Principal {
        id: "editor".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: seed.tenant.clone(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Write]),
        roles: Default::default(),
        email: None,
        expires_at: Utc::now() + TimeDelta::hours(1),
    };
    let import = |state: &Value, key: &str| TabularImport {
        principal: &principal,
        project_id: &seed.project,
        idempotency_key: key.into(),
        base_version: state["base_version"].as_i64().unwrap(),
        base_checksum: state["base_checksum"].as_str().unwrap().into(),
        authorization: Arc::new(Allowed),
    };
    let base = store
        .tabular_source_state(&seed.tenant, &seed.project)
        .await?;
    assert_eq!(base["base_version"], 1);
    let rows = Bytes::from_static(b"region,units\nNorth,3\nSouth,7\n");
    let schema = store.preview_csv(rows.clone()).await?["schema"].take();
    let created = store
        .create_tabular_csv(
            import(&base, "create"),
            "orders",
            rows.clone(),
            schema.clone(),
        )
        .await?;
    assert_eq!(created["version"]["version_number"], 2);
    assert_eq!(created["source_rows"], 2);
    assert_eq!(created["target_rows"], 2);
    let created_id = created["version"]["id"].as_str().ok_or("missing version")?;
    let imported = observations
        .read(&principal, &seed.project, created_id, "orders")
        .await?
        .ok_or("the import was not observed")?;
    assert_eq!(
        evaluate_freshness(Some(&imported), Utc::now()),
        FreshnessStatus::Fresh
    );
    assert!(
        observations
            .read(&principal, &seed.project, &seed.version, "orders")
            .await?
            .is_none()
    );
    let replayed = store
        .create_tabular_csv(import(&base, "create"), "orders", rows, schema)
        .await?;
    assert_eq!(replayed["replayed"], true);
    assert_eq!(replayed["version"]["id"], created["version"]["id"]);
    assert_eq!(
        observations
            .read(&principal, &seed.project, created_id, "orders")
            .await?
            .as_ref(),
        Some(&imported)
    );

    let stale = store
        .reimport_tabular_csv(
            import(&base, "stale"),
            "orders",
            Bytes::from_static(b"region,units\nEast,1\n"),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.status, 409);
    let current = store
        .tabular_source_state(&seed.tenant, &seed.project)
        .await?;
    let refreshed = store
        .reimport_tabular_csv(
            import(&current, "refresh"),
            "orders",
            Bytes::from_static(b"region,units\nNorth,3\nSouth,7\nEast,1\n"),
        )
        .await?;
    assert_eq!(refreshed["version"]["version_number"], 3);
    let refreshed_id = refreshed["version"]["id"]
        .as_str()
        .ok_or("missing version")?;
    let reimported = observations
        .read(&principal, &seed.project, refreshed_id, "orders")
        .await?
        .ok_or("the refresh was not observed")?;
    assert!(reimported.checked_at > imported.checked_at);
    let state = store
        .tabular_source_state(&seed.tenant, &seed.project)
        .await?;
    assert_eq!(state["base_version"], 3);
    assert_eq!(state["sources"][0]["id"], "orders");
    assert_eq!(state["sources"][0]["row_count"], 3);

    let prepared = store
        .prepare(
            &principal,
            &seed.project,
            "retype",
            Arc::new(Allowed),
            json!({"action": "reimport", "source_id": "orders",
                "base_version": state["base_version"], "base_checksum": state["base_checksum"],
                "csv_text": "region,units\nNorth,3.5\nSouth,7\n",
                "steps": [{"op": "change_type", "column": "units", "physical_type": "decimal"}]}),
        )
        .await?;
    assert!(matches!(prepared, PreparationResult::Success(_)));
    let typed = store
        .tabular_source_state(&seed.tenant, &seed.project)
        .await?;
    let columns = &typed["sources"][0]["schema"];
    assert_eq!(columns[0]["physical_type"], "string");
    assert_eq!(columns[1]["physical_type"], "decimal");
    assert_eq!(
        typed["model_tables"][0]["columns"][1]["data_type"],
        "decimal"
    );

    let repository = PgTabularRefreshRepository::new(runtime.store.database().clone());
    let head = repository.project_head(&seed.tenant, &seed.project).await?;
    assert_eq!(head.map(|(number, _)| number), Some(4));
    let import_base = repository
        .import_base(&seed.tenant, &seed.project, "refresh")
        .await?;
    assert_eq!(import_base.map(|(number, _)| number), Some(2));
    runtime.store.close().await;
    seed.owner.close().await;
    Ok(())
}

struct SignedIn(Principal);

#[async_trait]
impl TokenVerifier for SignedIn {
    async fn verify(&self, _: &str) -> ServiceResult<Principal> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn authoring_tools_cost_one_request_each() -> TestResult {
    let seed = seed().await?;
    seed.owner
        .upsert_role_assignment(&seed.tenant, "editor", "project", &seed.project, "owner")
        .await?;
    let transaction = seed.owner.database().transaction(&seed.tenant).await?;
    transaction
        .execute(
            "INSERT INTO api_quotas(tenant_id, requests_per_minute, requests_per_day)
             VALUES ($1::text, 0, 3)",
            &[&seed.tenant],
        )
        .await?;
    transaction.commit().await?;
    let objects = Arc::new(MemoryObjects::default());
    let runtime = build_runtime(&seed.restricted, objects.clone()).await?;
    let mut app = web::build(&settings(&seed.restricted), runtime.clone(), objects).await?;
    app.verifier = Arc::new(SignedIn(Principal {
        id: "editor".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: seed.tenant.clone(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        roles: Default::default(),
        email: None,
        expires_at: Utc::now() + TimeDelta::hours(1),
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, build_router(app)).await });
    let body = json!({"semantic_ops": [{"kind": "add", "target": "parameter", "name": "Region",
        "payload": {"name": "Region", "data_type": "string"}}]})
    .to_string();
    for (path, status) in [
        ("authoring/operations/validate", 200),
        ("authoring/operations/preview", 200),
        ("agent/proposals", 201),
        ("authoring/operations/validate", 429),
    ] {
        let mut stream = TcpStream::connect(address).await?;
        let request = format!(
            "POST /api/projects/{}/{path} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer editor\r\n\
             content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            seed.project,
            body.len()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await?;
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {status} ")),
            "{path}: {reply}"
        );
    }
    server.abort();
    runtime.store.close().await;
    seed.owner.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn migrated_datasets_are_observed_on_the_version_that_holds_them() -> TestResult {
    let seed = seed().await?;
    let tenant = seed.tenant.as_str();
    let project = format!("migrated_{}", Uuid::new_v4().simple());
    let version = format!("{project}-v1");
    let job_id = format!("job-{}", Uuid::new_v4().simple());
    let now = Utc::now();
    seed.owner
        .create_project(Project {
            id: project.clone(),
            tenant_id: tenant.into(),
            name: "Migrated".into(),
            description: None,
            created_at: now,
        })
        .await?;
    let (semantic, presentation, interaction, checksum) =
        blank_project_triple(&project, "Migrated")?;
    let transaction = seed.owner.transaction(tenant).await?;
    transaction
        .execute(
            "INSERT INTO versions(tenant_id, project_id, id, version_number, checksum, is_active,
                 semantic_model, presentation_ir, interaction_ir, created_by, message, created_at)
             VALUES ($1,$2,$3,1,$4,true,$5,$6,$7,'editor','Project created',now())",
            &[
                &tenant,
                &project,
                &version,
                &checksum,
                &semantic,
                &presentation,
                &interaction,
            ],
        )
        .await?;
    transaction.commit().await?;
    seed.owner
        .enqueue_job(&JobRequest {
            tenant_id: tenant.into(),
            job_id: job_id.clone(),
            project_id: project.clone(),
            version_id: version.clone(),
            job_type: "TABLEAU_IMPORT".into(),
            input_payload: serde_json::Map::from_iter([(
                "source_name".to_owned(),
                json!("orders.twbx"),
            )]),
            idempotency_key: job_id.clone(),
            max_attempts: 1,
        })
        .await?;

    let folder = tempfile::tempdir()?;
    let parquet_path = folder.path().join("orders.parquet");
    let batch = RecordBatch::try_from_iter_with_nullable([(
        "units",
        Arc::new(Int64Array::from(vec![3, 7])) as ArrayRef,
        true,
    )])?;
    let mut writer = parquet::arrow::ArrowWriter::try_new(
        std::fs::File::create(&parquet_path)?,
        batch.schema(),
        None,
    )?;
    writer.write(&batch)?;
    writer.close()?;
    let completion = VersionJobCompletion {
        images: BTreeMap::new(),
        result: json!({"status": "ok"}),
        materialization: VersionMaterialization {
            render_plan: json!({"schema_version": "2.1.0", "visuals": [], "interactions": []}),
            runtime_results: json!({"visuals": {}}),
            datasets: BTreeMap::from([(
                "orders".to_owned(),
                MaterializedDataset {
                    name: "orders".into(),
                    parquet_path,
                    schema: vec![DatasetColumn {
                        name: "units".into(),
                        data_type: "int64".into(),
                        nullable: true,
                    }],
                    row_count: 2,
                    aliases: BTreeMap::new(),
                    omitted_columns: Vec::new(),
                },
            )]),
            semantic_model: json!({
                "schema_version": "2.0.0", "name": "orders",
                "entities": [{"name": "orders", "fields": [{"name": "units", "data_type": "integer"}]}],
            }),
            presentation_ir: json!({
                "schema_version": "1.0.0", "doc_id": project, "title": "Orders",
                "pages": [{"page_id": "overview", "name": "Overview"}],
            }),
            interaction_ir: json!({
                "schema_version": "1.1.0", "doc_id": project,
                "pages": [{"page_id": "overview"}],
            }),
            credential_scan: json!({}),
            sources: Vec::new(),
            dataset_files: Arc::new(folder),
        },
    };
    let objects = Arc::new(MemoryObjects::default());
    let runtime = build_runtime(&seed.restricted, objects.clone()).await?;
    let repair = SourceFreshnessAdapter::new(objects.clone());
    let jobs = FreshnessJobStore::new(runtime.clone(), objects.clone());
    let observations = ArtifactSourceObservations::new(objects);
    let principal = Principal {
        id: "editor".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: tenant.into(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Read]),
        roles: Default::default(),
        email: None,
        expires_at: now + TimeDelta::hours(1),
    };
    let (job, lease) = jobs
        .claim_job(tenant, 60)
        .await?
        .ok_or("the job was not claimed")?;
    let imported = format!("import-{job_id}");
    assert!(!jobs.complete_version_job(&job, "lost", &completion).await?);
    assert!(
        observations
            .read(&principal, &project, &imported, "orders")
            .await?
            .is_none()
    );
    assert!(jobs.complete_version_job(&job, &lease, &completion).await?);
    let tx = runtime.store.transaction(tenant).await?;
    let checked: DateTime<Utc> = tx
        .query_one(
            "INSERT INTO pending_source_observations(tenant_id,version_id,datasource,checked_at)
         VALUES ($1,$2,'deferred',now()-interval '10 minutes') RETURNING checked_at",
            &[&tenant, &imported],
        )
        .await?
        .try_get(0)?;
    tx.commit().await?;
    tokio::try_join!(
        repair.drain(&runtime.store, tenant, None),
        repair.drain(&runtime.store, tenant, None)
    )?;
    let recovered = observations
        .read(&principal, &project, &imported, "deferred")
        .await?
        .ok_or("missing repaired observation")?;
    assert_eq!(recovered.checked_at, checked);
    let tx = runtime.store.transaction(tenant).await?;
    assert!(
        tx.query(
            "SELECT 1 FROM pending_source_observations WHERE tenant_id=$1",
            &[&tenant]
        )
        .await?
        .is_empty()
    );
    tx.commit().await?;
    let seen = observations
        .read(&principal, &project, &imported, "orders")
        .await?
        .ok_or("the migration was not observed")?;
    assert_eq!(
        evaluate_freshness(Some(&seen), Utc::now()),
        FreshnessStatus::Fresh
    );
    assert!(
        observations
            .read(&principal, &project, &version, "orders")
            .await?
            .is_none()
    );
    runtime.store.close().await;
    seed.owner.close().await;
    Ok(())
}

fn refresh_schedule(tenant: &str, project: &str, now: DateTime<Utc>) -> TabularRefreshSchedule {
    TabularRefreshSchedule {
        tenant_id: tenant.into(),
        id: format!("sched_{}", Uuid::new_v4().simple()),
        project_id: project.into(),
        profile_id: "warehouse".into(),
        expected_source_id: format!("pgsrc_{}", "a".repeat(64)),
        principal_id: "editor".into(),
        generation: "first".into(),
        interval_seconds: 3600,
        missed_run_policy: MissedRunPolicy::Coalesce,
        max_attempts: 2,
        next_due_at: now - TimeDelta::minutes(1),
        enabled: true,
        last_success_at: None,
        last_success_run_id: None,
        last_success_version_id: None,
        last_success_rows: None,
        last_failure_at: None,
        last_failure_code: None,
        last_failure_message: None,
        created_at: now,
    }
}

fn pending_run(schedule: &TabularRefreshSchedule, now: DateTime<Utc>) -> TabularRefreshRun {
    TabularRefreshRun {
        tenant_id: schedule.tenant_id.clone(),
        id: refresh_run_id(&schedule.tenant_id, &schedule.id, schedule.next_due_at),
        schedule_id: schedule.id.clone(),
        project_id: schedule.project_id.clone(),
        profile_id: schedule.profile_id.clone(),
        generation: schedule.generation.clone(),
        scheduled_for: schedule.next_due_at,
        status: TabularRefreshRunStatus::Pending,
        attempt: 0,
        max_attempts: 2,
        next_attempt_at: now,
        cancel_requested: false,
        draft_version_id: None,
        source_rows: None,
        error_code: None,
        error_message: None,
        created_at: now,
        started_at: None,
        finished_at: None,
    }
}

async fn fail_a_run(
    repository: &PgTabularRefreshRepository,
    schedule: &TabularRefreshSchedule,
    minutes: i64,
    now: DateTime<Utc>,
) -> TestResult {
    let tenant = schedule.tenant_id.as_str();
    let mut due = schedule.clone();
    due.next_due_at += TimeDelta::minutes(minutes);
    repository.insert_run(&pending_run(&due, now)).await?;
    let (run, lease) = repository
        .claim_run(tenant, now, 60)
        .await?
        .ok_or("failing run was not claimed")?;
    let failure = RunFailure {
        code: "SOURCE_UNAVAILABLE",
        message: "stopped",
        retryable: false,
        now,
    };
    assert!(
        repository
            .fail_run(tenant, &run.id, &lease, failure)
            .await?
    );
    let failed = repository
        .get_schedule(tenant, &schedule.id)
        .await?
        .ok_or("schedule was not stored")?;
    assert_eq!(
        failed.last_failure_code.as_deref(),
        Some("SOURCE_UNAVAILABLE")
    );
    Ok(())
}

async fn assert_failure_is_cleared(
    repository: &PgTabularRefreshRepository,
    schedule: &TabularRefreshSchedule,
) -> TestResult {
    let stored = repository
        .get_schedule(&schedule.tenant_id, &schedule.id)
        .await?
        .ok_or("schedule was not stored")?;
    assert_eq!(stored.last_success_rows, Some(42));
    assert!(stored.last_failure_at.is_none());
    assert!(stored.last_failure_code.is_none());
    assert!(stored.last_failure_message.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn refresh_runs_lease_retry_and_complete() -> TestResult {
    let seed = seed().await?;
    let store = PostgresStore::new(&seed.restricted, StoreOptions::default()).await?;
    let repository = PgTabularRefreshRepository::new(store.database().clone());
    let tenant = seed.tenant.as_str();
    let now = Utc::now().with_nanosecond(0).ok_or("invalid time")?;
    let schedule = refresh_schedule(tenant, &seed.project, now);
    repository.upsert_schedule(&schedule).await?;
    let stored = repository
        .get_schedule(tenant, &schedule.id)
        .await?
        .ok_or("schedule was not stored")?;
    assert_eq!((stored.interval_seconds, stored.max_attempts), (3600, 2));
    assert_eq!(repository.due_schedules(tenant, now, 10).await?.len(), 1);

    let run = pending_run(&schedule, now);
    assert_eq!(
        repository.insert_run(&run).await?,
        InsertRunOutcome::Inserted
    );
    assert_ne!(
        repository.insert_run(&run).await?,
        InsertRunOutcome::Inserted
    );

    let (first, lease) = repository
        .claim_run(tenant, now, 60)
        .await?
        .ok_or("run was not claimed")?;
    assert_eq!((first.attempt, first.max_attempts), (1, 2));
    assert!(repository.claim_run(tenant, now, 60).await?.is_none());
    assert!(
        repository
            .heartbeat_run(tenant, &run.id, &lease, Utc::now(), 60)
            .await?
    );
    let failure = RunFailure {
        code: "SOURCE_UNAVAILABLE",
        message: "temporary",
        retryable: true,
        now: Utc::now(),
    };
    assert!(
        repository
            .fail_run(tenant, &run.id, &lease, failure)
            .await?
    );
    let retry_at = Utc::now() + TimeDelta::hours(1);
    let (second, lease) = repository
        .claim_run(tenant, retry_at, 60)
        .await?
        .ok_or("retry was not claimed")?;
    assert_eq!(second.attempt, 2);
    assert!(
        repository
            .complete_run(tenant, &run.id, &lease, retry_at, &seed.version, Some(42))
            .await?
    );
    let runs = repository.list_runs(tenant, None, 10).await?;
    assert_eq!(runs[0].status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(runs[0].source_rows, Some(42));
    let schedules = repository.list_schedules(tenant, None, 10).await?;
    assert_eq!(schedules[0].last_success_rows, Some(42));

    fail_a_run(&repository, &schedule, 1, retry_at).await?;
    let mut due = schedule.clone();
    due.next_due_at += TimeDelta::minutes(2);
    repository.insert_run(&pending_run(&due, now)).await?;
    let (recovered, lease) = repository
        .claim_run(tenant, retry_at, 60)
        .await?
        .ok_or("recovering run was not claimed")?;
    assert!(
        repository
            .complete_run(
                tenant,
                &recovered.id,
                &lease,
                retry_at,
                &seed.version,
                Some(42)
            )
            .await?
    );
    assert_failure_is_cleared(&repository, &schedule).await?;
    store.close().await;
    seed.owner.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_lagging_worker_clock_keeps_its_lease_until_the_import_commits() -> TestResult {
    let seed = seed().await?;
    let store = PostgresStore::new(&seed.restricted, StoreOptions::default()).await?;
    let repository = PgTabularRefreshRepository::new(store.database().clone());
    let tenant = seed.tenant.as_str();
    let lagging = Utc::now().with_nanosecond(0).ok_or("invalid time")? - TimeDelta::hours(2);
    let schedule = refresh_schedule(tenant, &seed.project, lagging);
    repository.upsert_schedule(&schedule).await?;
    fail_a_run(&repository, &schedule, -1, Utc::now()).await?;
    repository
        .insert_run(&pending_run(&schedule, lagging))
        .await?;
    let (run, lease) = repository
        .claim_run(tenant, lagging, 60)
        .await?
        .ok_or("run was not claimed")?;
    let (inactive, expires) = repository
        .lease_state(tenant, &run.id, &lease, lagging, true)
        .await?;
    assert!(!inactive);
    assert!(expires.ok_or("lease has no end")? > lagging + TimeDelta::hours(1));

    let version = Version {
        id: seed.version.clone(),
        project_id: seed.project.clone(),
        version_number: 1,
        checksum: "0".repeat(64),
        is_active: true,
        created_at: lagging,
    };
    let tx = store.transaction(tenant).await?;
    PgTabularRefreshRepository::finalize_import(&tx, &run, &lease, &version, Some(42)).await?;
    tx.commit().await?;
    let finished = repository
        .get_run(tenant, &run.id)
        .await?
        .ok_or("run was not stored")?;
    assert_eq!(finished.status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(finished.source_rows, Some(42));
    assert_failure_is_cleared(&repository, &schedule).await?;
    store.close().await;
    seed.owner.close().await;
    Ok(())
}

fn editor(tenant: &str) -> Principal {
    Principal {
        id: "editor".into(),
        issuer: "https://auth.dataviz.test".into(),
        tenant_id: tenant.into(),
        audiences: Default::default(),
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        roles: Default::default(),
        email: None,
        expires_at: Utc::now() + TimeDelta::hours(1),
    }
}

struct Members;

#[async_trait]
impl Authorizer for Members {
    async fn authorize(&self, _: &Principal, _: Permission, _: &ResourceRef) -> ServiceResult<()> {
        Ok(())
    }
}

#[async_trait]
impl PrincipalResolver for Members {
    async fn resolve(&self, tenant_id: &str, _: &str) -> ServiceResult<Principal> {
        Ok(editor(tenant_id))
    }
}

struct Warehouse {
    profile: PostgresSourceProfile,
    units: Mutex<Vec<i64>>,
}

#[async_trait]
impl SourceDirectory for Warehouse {
    fn available(&self, _: &str, _: &str, _: &str) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }

    fn resolve(&self, _: &str, _: &str, _: &str, _: &str) -> ServiceResult<PostgresSourceProfile> {
        Ok(self.profile.clone())
    }

    async fn read(
        &self,
        _: &PostgresSourceProfile,
        schema: &[PhysicalField],
        _: usize,
        _: Arc<dyn AuthorizeGuard>,
        _: Arc<dyn CancelGuard>,
    ) -> ServiceResult<TypedTable> {
        let units = self.units.lock().unwrap().clone();
        let batch = RecordBatch::try_from_iter_with_nullable([(
            "units",
            Arc::new(Int64Array::from(units)) as ArrayRef,
            false,
        )])
        .map_err(ServiceError::internal)?;
        TypedTable::from_batches("warehouse", schema.to_vec(), vec![batch])
    }
}

struct FinishRun {
    run: TabularRefreshRun,
    lease: String,
}

#[async_trait]
impl ImportFinalizer for FinishRun {
    async fn finalize(
        &self,
        tx: &TenantTransaction,
        version: &Version,
        source_rows: Option<usize>,
    ) -> ServiceResult<()> {
        PgTabularRefreshRepository::finalize_import(
            tx,
            &self.run,
            &self.lease,
            version,
            source_rows,
        )
        .await
    }
}

struct KeepRun;

#[async_trait]
impl ImportFinalizer for KeepRun {
    async fn finalize(
        &self,
        _: &TenantTransaction,
        _: &Version,
        _: Option<usize>,
    ) -> ServiceResult<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn external_replay_returns_the_saved_result_without_a_live_connection() -> TestResult {
    use dataviz_server::adapters::{ExternalSourcesAdapter, SourceNetwork};
    use dataviz_service_http::ExternalSourceService;
    use dataviz_service_sources::{canonical_json_bytes, sha256_hex};
    let seed = seed().await?;
    let principal = editor(&seed.tenant);
    seed.owner
        .upsert_role_assignment(&seed.tenant, "editor", "project", &seed.project, "owner")
        .await?;
    let objects = Arc::new(MemoryObjects::default());
    let runtime = build_runtime(&seed.restricted, objects.clone()).await?;
    let service = managed_service(
        &runtime,
        Arc::new(PostgresStoreAdapter::new(runtime.store.clone())),
        objects,
    );
    let adapter = ExternalSourcesAdapter::new(
        runtime.store.clone(),
        None,
        service,
        SourceNetwork::from_environment(),
    );
    let digest = sha256_hex(&canonical_json_bytes(
        &json!({"kind":"external_load_v1","entities":["Sales"],"source":"","principal":"editor","base_version":1,"base_checksum":"0".repeat(64)}),
    )?);
    let result = json!({"version":{"id":seed.version},"replayed":false,"rows":{"Sales":3},"skipped_columns":{"Sales":[{"name":"old","reason":"missing"}]},"source_rows":3,"target_rows":3});
    let tx = seed.owner.transaction(&seed.tenant).await?;
    tx.execute("INSERT INTO authoring_mutations(tenant_id,project_id,idempotency_key,request_sha256,base_version,base_checksum,result_version_id,created_by,external_load_result) VALUES ($1,$2,'offline',$3,1,repeat('0',64),$4,'editor',$5)", &[&seed.tenant,&seed.project,&digest,&seed.version,&result]).await?;
    tx.commit().await?;
    let load = async |entity: &str| {
        adapter
            .load(
                TabularImport {
                    principal: &principal,
                    project_id: &seed.project,
                    idempotency_key: "offline".into(),
                    base_version: 1,
                    base_checksum: "0".repeat(64),
                    authorization: Arc::new(Allowed),
                },
                BTreeSet::from([entity.to_owned()]),
            )
            .await
    };
    let mut expected = result;
    expected["replayed"] = json!(true);
    assert_eq!(load("Sales").await?, expected);
    assert_eq!(
        load("Other").await.unwrap_err().code,
        "IDEMPOTENCY_CONFLICT"
    );
    runtime.store.close().await;
    seed.owner.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn an_unchanged_scheduled_refresh_keeps_the_current_version() -> TestResult {
    let seed = seed().await?;
    let tenant = seed.tenant.as_str();
    let project = seed.project.as_str();
    let objects = Arc::new(MemoryObjects::default());
    let runtime = build_runtime(&seed.restricted, objects.clone()).await?;
    let service = managed_service(
        &runtime,
        Arc::new(PostgresStoreAdapter::new(runtime.store.clone())),
        objects.clone(),
    );
    let observations = ArtifactSourceObservations::new(objects);
    let principal = editor(tenant);
    let profile = PostgresSourceProfile {
        tenant_id: tenant.into(),
        project_id: project.into(),
        profile_id: "warehouse".into(),
        label: "Warehouse".into(),
        allowed_principals: BTreeSet::from(["editor".to_owned()]),
        config: PostgresConfig::new(
            "warehouse.example.com",
            5432,
            "sales",
            "reader",
            CredentialRef::new("warehouse")?,
            5.0,
            "verify-full",
        )?,
        schema_name: "public".into(),
        table_name: "orders".into(),
        projection: vec![PhysicalField::new("units", PhysicalType::Int64, false)],
        max_rows: 1000,
        max_bytes: 1024 * 1024,
        max_seconds: 5.0,
    };
    let source = profile.source_id()?;
    let warehouse = Arc::new(Warehouse {
        profile,
        units: Mutex::new(vec![3, 7]),
    });
    let import = async |mode: &str,
                        key: &str,
                        base: (i64, String),
                        finalizer: Option<Arc<dyn ImportFinalizer>>| {
        service
            .import_tabular_postgres(PostgresImportParams {
                tenant_id: tenant,
                project_id: project,
                directory: warehouse.clone(),
                profile_id: "warehouse",
                mode,
                principal_id: "editor",
                base_version: base.0,
                base_checksum: &base.1,
                idempotency_key: key,
                authorize: Arc::new(AlwaysAuthorized),
                cancel: Arc::new(NeverCancelled),
                finalizer,
            })
            .await
    };
    let repository = Arc::new(PgTabularRefreshRepository::new(
        runtime.store.database().clone(),
    ));
    let head = async || -> ServiceResult<(i64, String)> {
        repository
            .project_head(tenant, project)
            .await?
            .ok_or_else(|| ServiceError::not_found("Project", project))
    };
    let seen = async |version: &str| {
        observations
            .read(&principal, project, version, &source)
            .await
    };

    let imported = import("import", "import", head().await?, None).await?;
    let first_check = seen(&imported.version.id)
        .await?
        .ok_or("the import was not observed")?;
    assert_eq!(first_check.checked_at, imported.version.created_at);

    let now = Utc::now().with_nanosecond(0).ok_or("invalid time")?;
    let mut schedule = refresh_schedule(tenant, project, now - TimeDelta::hours(1));
    schedule.expected_source_id = source.clone();
    repository.upsert_schedule(&schedule).await?;
    let runner = TabularRefreshRunner::new(
        repository.clone(),
        warehouse.clone(),
        Arc::new(Members),
        Arc::new(Members),
        Arc::new(ManagedTabularImportExecutor::new(
            service.clone(),
            warehouse.clone(),
        )),
        true,
    );
    let refresh = async |minute: i64| -> Result<TabularRefreshRun, Box<dyn std::error::Error>> {
        let mut due = schedule.clone();
        due.next_due_at += TimeDelta::minutes(minute);
        repository.insert_run(&pending_run(&due, now)).await?;
        Ok(runner
            .run_once(tenant)
            .await?
            .ok_or("run was not claimed")?)
    };

    let unchanged = refresh(1).await?;
    assert_eq!(unchanged.status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(unchanged.source_rows, Some(2));
    assert_eq!(
        unchanged.draft_version_id.as_ref(),
        Some(&imported.version.id)
    );
    assert_eq!(head().await?.0, 2);
    let second_check = seen(&imported.version.id)
        .await?
        .ok_or("the refresh was not observed")?;
    assert!(second_check.checked_at > first_check.checked_at);

    let key = import_idempotency_key(&unchanged.id)?;
    let base = repository
        .import_base(tenant, project, &key)
        .await?
        .ok_or("the refresh was not recorded")?;
    let replay = import("refresh", &key, base, Some(Arc::new(KeepRun))).await?;
    assert!(replay.replayed);
    assert_eq!(replay.version.id, imported.version.id);
    assert_eq!(
        seen(&imported.version.id).await?.as_ref(),
        Some(&second_check)
    );

    warehouse.units.lock().unwrap().push(9);
    let changed = refresh(2).await?;
    assert_eq!(changed.status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(changed.source_rows, Some(3));
    assert_ne!(changed.draft_version_id, unchanged.draft_version_id);
    assert_eq!(head().await?.0, 3);

    let again = refresh(3).await?;
    assert_eq!(again.status, TabularRefreshRunStatus::Succeeded);
    assert_eq!(again.draft_version_id, changed.draft_version_id);
    assert_eq!(head().await?.0, 3);

    let mut due = schedule.clone();
    due.next_due_at += TimeDelta::minutes(4);
    repository.insert_run(&pending_run(&due, now)).await?;
    let (run, lease) = repository
        .claim_run(tenant, Utc::now(), 60)
        .await?
        .ok_or("run was not claimed")?;
    let tx = runtime.store.transaction(tenant).await?;
    tx.execute(
        "UPDATE tabular_refresh_runs SET lease_expires_at=clock_timestamp() - interval '1 second'
         WHERE tenant_id=$1 AND id=$2",
        &[&tenant, &run.id],
    )
    .await?;
    tx.commit().await?;
    let key = import_idempotency_key(&run.id)?;
    let late = import(
        "refresh",
        &key,
        head().await?,
        Some(Arc::new(FinishRun { run, lease })),
    )
    .await
    .unwrap_err();
    assert_eq!(late.code, "TABULAR_BUDGET_EXCEEDED");
    let tx = runtime.store.transaction(tenant).await?;
    let recorded = tx
        .query_opt(
            "SELECT 1 FROM authoring_mutations WHERE tenant_id=$1 AND idempotency_key=$2",
            &[&tenant, &key],
        )
        .await?;
    tx.commit().await?;
    assert!(recorded.is_none());
    assert_eq!(head().await?.0, 3);

    let manual = import("refresh", "manual", head().await?, None).await?;
    assert_eq!(manual.version.version_number, 4);
    runtime.store.close().await;
    seed.owner.close().await;
    Ok(())
}
