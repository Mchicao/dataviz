use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Duration, TimeZone, Utc};
use dataviz_server::adapters::{
    AuthorizationAdapter, PostgresSourceDirectoryAdapter, TabularRefreshServiceAdapter,
};
use dataviz_service_core::{Principal, Scope, ServiceError, ServiceResult};
use dataviz_service_http::{
    Assignment, AuthorizationRepository, AuthorizationService, InMemoryAuthorizationRepository,
    PostgresSourceDirectory as HttpPostgresSourceDirectory, ResourceScope, Role,
    TabularRefreshService as HttpTabularRefreshService,
};
use dataviz_service_sources::{
    Clock, CredentialRef, InsertRunOutcome, MissedRunPolicy, PhysicalField, PhysicalType,
    PostgresConfig, PostgresConnectionFactory, PostgresExtractSession,
    PostgresSourceDirectory as SourcesPostgresSourceDirectory, PostgresSourceProfile,
    RefreshImportCall, RefreshImportOutcome, RunFailure, SecretResolver, SourceDirectory,
    TabularImportExecutor, TabularRefreshRepository, TabularRefreshRun, TabularRefreshSchedule,
    TabularRefreshService as SourcesTabularRefreshService,
};
use serde_json::{Value, json};

fn fixed_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap()
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        fixed_time()
    }
}

struct StubSecretResolver;

#[async_trait]
impl SecretResolver for StubSecretResolver {
    async fn resolve(&self, _credential_ref: &CredentialRef) -> ServiceResult<String> {
        Err(ServiceError::access_denied())
    }
}

struct StubPgFactory;

#[async_trait]
impl PostgresConnectionFactory for StubPgFactory {
    async fn connect(
        &self,
        _config: &PostgresConfig,
        _password: &str,
    ) -> ServiceResult<Box<dyn PostgresExtractSession>> {
        Err(ServiceError::access_denied())
    }
}

fn sample_profile() -> PostgresSourceProfile {
    PostgresSourceProfile {
        tenant_id: "tenant-a".to_owned(),
        project_id: "proj-1".to_owned(),
        profile_id: "sales-pg".to_owned(),
        label: "Sales DB".to_owned(),
        allowed_principals: BTreeSet::from(["alice".to_owned()]),
        config: PostgresConfig::new(
            "db.example.com",
            5432,
            "analytics",
            "reader",
            CredentialRef::new("pg-cred-1").unwrap(),
            5.0,
            "verify-full",
        )
        .unwrap(),
        schema_name: "public".to_owned(),
        table_name: "sales".to_owned(),
        projection: vec![PhysicalField::new("amount", PhysicalType::Int64, false)],
        max_rows: 1000,
        max_bytes: 1024 * 1024,
        max_seconds: 5.0,
    }
}

#[derive(Default)]
struct InMemoryRefreshRepo {
    schedules: Mutex<Vec<TabularRefreshSchedule>>,
    runs: Mutex<Vec<TabularRefreshRun>>,
}

#[async_trait]
impl TabularRefreshRepository for InMemoryRefreshRepo {
    async fn upsert_schedule(&self, schedule: &TabularRefreshSchedule) -> ServiceResult<()> {
        let mut guard = self.schedules.lock().unwrap();
        guard.retain(|s| !(s.tenant_id == schedule.tenant_id && s.id == schedule.id));
        guard.push(schedule.clone());
        Ok(())
    }

    async fn get_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
    ) -> ServiceResult<Option<TabularRefreshSchedule>> {
        let guard = self.schedules.lock().unwrap();
        Ok(guard
            .iter()
            .find(|s| s.tenant_id == tenant_id && s.id == schedule_id)
            .cloned())
    }

    async fn list_schedules(
        &self,
        tenant_id: &str,
        project_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        let guard = self.schedules.lock().unwrap();
        Ok(guard
            .iter()
            .filter(|s| s.tenant_id == tenant_id && project_id.is_none_or(|p| s.project_id == p))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn disable_schedule(
        &self,
        tenant_id: &str,
        schedule_id: &str,
        expected_generation: &str,
        new_generation: &str,
    ) -> ServiceResult<bool> {
        let mut guard = self.schedules.lock().unwrap();
        if let Some(item) = guard
            .iter_mut()
            .find(|s| s.tenant_id == tenant_id && s.id == schedule_id)
            && item.generation == expected_generation
        {
            item.enabled = false;
            item.generation = new_generation.to_owned();
            return Ok(true);
        }
        Ok(false)
    }

    async fn due_schedules(
        &self,
        _tenant_id: &str,
        _now: DateTime<Utc>,
        _limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshSchedule>> {
        Ok(Vec::new())
    }

    async fn advance_next_due(
        &self,
        _tenant_id: &str,
        _schedule_id: &str,
        _next_due_at: DateTime<Utc>,
        _expected_generation: &str,
        _expected_due_at: DateTime<Utc>,
    ) -> ServiceResult<()> {
        Ok(())
    }

    async fn insert_run(&self, run: &TabularRefreshRun) -> ServiceResult<InsertRunOutcome> {
        self.runs.lock().unwrap().push(run.clone());
        Ok(InsertRunOutcome::Inserted)
    }

    async fn get_run(
        &self,
        tenant_id: &str,
        run_id: &str,
    ) -> ServiceResult<Option<TabularRefreshRun>> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.tenant_id == tenant_id && r.id == run_id)
            .cloned())
    }

    async fn list_runs(
        &self,
        tenant_id: &str,
        schedule_id: Option<&str>,
        limit: usize,
    ) -> ServiceResult<Vec<TabularRefreshRun>> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.tenant_id == tenant_id && schedule_id.is_none_or(|s| r.schedule_id == s))
            .take(limit)
            .cloned()
            .collect())
    }

    async fn sweep_stale_runs(
        &self,
        _tenant_id: &str,
        _now: DateTime<Utc>,
    ) -> ServiceResult<usize> {
        Ok(0)
    }

    async fn claim_run(
        &self,
        _tenant_id: &str,
        _now: DateTime<Utc>,
        _lease_seconds: i64,
    ) -> ServiceResult<Option<(TabularRefreshRun, String)>> {
        Ok(None)
    }

    async fn lease_state(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _lease_token: &str,
        _now: DateTime<Utc>,
        _lock: bool,
    ) -> ServiceResult<(bool, Option<DateTime<Utc>>)> {
        Ok((false, None))
    }

    async fn heartbeat_run(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _lease_token: &str,
        _now: DateTime<Utc>,
        _lease_seconds: i64,
    ) -> ServiceResult<bool> {
        Ok(true)
    }

    async fn complete_run(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _lease_token: &str,
        _now: DateTime<Utc>,
        _draft_version_id: &str,
        _source_rows: Option<i64>,
    ) -> ServiceResult<bool> {
        Ok(true)
    }

    async fn fail_run(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _lease_token: &str,
        _failure: RunFailure<'_>,
    ) -> ServiceResult<bool> {
        Ok(true)
    }

    async fn cancel_claimed_run(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _lease_token: &str,
        _now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        Ok(true)
    }

    async fn cancel_run(
        &self,
        _tenant_id: &str,
        _run_id: &str,
        _now: DateTime<Utc>,
    ) -> ServiceResult<bool> {
        Ok(true)
    }

    async fn project_head(
        &self,
        _tenant_id: &str,
        _project_id: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        Ok(Some((1, "a".repeat(64))))
    }

    async fn import_base(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _idempotency_key: &str,
    ) -> ServiceResult<Option<(i64, String)>> {
        Ok(Some((1, "a".repeat(64))))
    }
}

struct StubImporter;

#[async_trait]
impl TabularImportExecutor for StubImporter {
    async fn execute_import(
        &self,
        _call: RefreshImportCall,
    ) -> ServiceResult<RefreshImportOutcome> {
        Err(ServiceError::access_denied())
    }
}

struct StubPrincipalResolver;

#[async_trait]
impl dataviz_service_sources::PrincipalResolver for StubPrincipalResolver {
    async fn resolve(&self, tenant_id: &str, principal_id: &str) -> ServiceResult<Principal> {
        Ok(Principal {
            id: principal_id.to_owned(),
            tenant_id: tenant_id.to_owned(),
            issuer: "https://issuer.example".to_owned(),
            audiences: BTreeSet::new(),
            scopes: [Scope::Read, Scope::Write].into_iter().collect(),
            roles: BTreeSet::new(),
            email: None,
            expires_at: fixed_time() + Duration::hours(1),
        })
    }
}

fn key_order(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

#[tokio::test]
async fn postgres_directory_and_tabular_refresh_adapters_match_python_shapes() {
    let profile = sample_profile();
    let expected_source_id = profile.source_id().unwrap();
    let pg_dir = Arc::new(
        SourcesPostgresSourceDirectory::new(
            vec![profile],
            Arc::new(StubSecretResolver),
            Arc::new(StubPgFactory),
        )
        .unwrap(),
    );
    let pg_adapter = PostgresSourceDirectoryAdapter::new(pg_dir.clone());
    let available = pg_adapter
        .available("tenant-a", "proj-1", "alice")
        .await
        .unwrap();
    assert_eq!(available.len(), 1);
    assert_eq!(available[0]["id"], "sales-pg");
    assert_eq!(available[0]["source_id"], expected_source_id);
    assert!(
        pg_adapter
            .available("tenant-a", "proj-1", "bob")
            .await
            .unwrap()
            .is_empty()
    );

    let auth_repo = Arc::new(InMemoryAuthorizationRepository::default());
    let auth_repo_trait: Arc<dyn AuthorizationRepository> = auth_repo.clone();
    let auth_svc = Arc::new(AuthorizationService::new(auth_repo_trait.clone(), false));
    auth_svc
        .grant(
            &Assignment {
                principal_id: "alice".to_owned(),
                tenant_id: "tenant-a".to_owned(),
                scope: ResourceScope::Project,
                resource_id: "proj-1".to_owned(),
                issuer: None,
            },
            Role::Editor,
        )
        .await
        .unwrap();
    let auth = Arc::new(AuthorizationAdapter::new(auth_svc, auth_repo_trait));

    let refresh_repo = Arc::new(InMemoryRefreshRepo::default());
    let mut refresh = SourcesTabularRefreshService::new(
        refresh_repo,
        pg_dir as Arc<dyn SourceDirectory>,
        auth,
        Arc::new(StubPrincipalResolver),
        Arc::new(StubImporter),
        false,
    );
    refresh.scheduler = refresh.scheduler.with_clock(Arc::new(FixedClock));
    let adapter = TabularRefreshServiceAdapter::new(Arc::new(refresh));

    let alice = Principal {
        id: "alice".to_owned(),
        tenant_id: "tenant-a".to_owned(),
        issuer: "https://issuer.example".to_owned(),
        audiences: BTreeSet::new(),
        scopes: [Scope::Read, Scope::Write].into_iter().collect(),
        roles: BTreeSet::new(),
        email: None,
        expires_at: fixed_time() + Duration::hours(1),
    };

    let saved = adapter
        .save(
            &alice,
            "proj-1",
            json!({
                "profile_id": "sales-pg",
                "interval_seconds": 300,
                "next_due_at": null,
                "enabled": true,
                "missed_run_policy": MissedRunPolicy::Coalesce.as_str(),
                "max_attempts": 3
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        key_order(&saved),
        vec![
            "tenant_id",
            "id",
            "project_id",
            "profile_id",
            "expected_source_id",
            "principal_id",
            "generation",
            "interval_seconds",
            "missed_run_policy",
            "max_attempts",
            "next_due_at",
            "enabled",
            "last_success_at",
            "last_success_run_id",
            "last_success_version_id",
            "last_success_rows",
            "last_failure_at",
            "last_failure_code",
            "last_failure_message",
            "created_at"
        ]
    );
    let schedule_id = saved["id"].as_str().unwrap().to_owned();
    assert_eq!(saved["expected_source_id"], expected_source_id);

    let list = adapter.list("tenant-a", "proj-1").await.unwrap();
    assert_eq!(list.len(), 1);
    assert!(
        adapter
            .get("tenant-a", &schedule_id)
            .await
            .unwrap()
            .is_some()
    );

    let cancelled = adapter
        .cancel("tenant-a", &schedule_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled["enabled"], false);
    assert!(
        adapter
            .list_runs("tenant-a", &schedule_id, 20)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn preview_csv_smoke_bytes_stays_accessible() {
    let preview =
        dataviz_service_sources::preview_csv(Bytes::from_static(b"a,b\n1,hello\n").as_ref())
            .unwrap()
            .to_json_value();
    assert_eq!(preview["row_count"], 1);
}
