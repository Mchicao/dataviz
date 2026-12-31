use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use chrono::{Duration, Utc};
use dataviz_service_core::{
    Job, JobStatus, MemoryObjects, ObjectBackend, Principal, Project, Scope, ServiceError,
    ServiceResult, UploadLink, UploadLinkState,
};
use dataviz_service_http::*;
use futures_util::stream;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower_service::Service;

mod auxiliary;
mod csv_imports;
mod identity;
mod motion;
mod upload_links;
mod worker_tenants;

const ORIGIN: &str = "https://app.dataviz.test";
const RUNTIME: &str = "/api/versions/v1/runtime";
const SINGLE: &str = "/api/versions/v1/query";
const BATCH: &str = "/api/versions/v1/queries";
const HISTORY: &str = "/api/projects/p1/authoring/versions";
const DRAFT: &str = "/api/projects/p1/authoring/drafts";
const SUBMIT: &str = "/api/projects/p1/versions/v1/jobs";

#[derive(Default)]
struct Fake {
    receipts: Mutex<std::collections::BTreeMap<WriteReceipt, bool>>,
    fail_settlement: AtomicBool,
    tenant_failure: Mutex<Option<ServiceError>>,
    offline: AtomicBool,
    exhausted: AtomicBool,
    quota: Mutex<Vec<usize>>,
    checks: AtomicUsize,
    deny_at: AtomicUsize,
    grant_reads: AtomicUsize,
    revoke_at: AtomicUsize,
    batches: Mutex<Vec<Vec<Value>>>,
    outcomes: Mutex<Option<Vec<ServiceResult<Value>>>>,
    single: AtomicUsize,
    writes: AtomicUsize,
    cancelled: AtomicBool,
    links: Mutex<Vec<upload_links::Row>>,
    tools: Mutex<Vec<String>>,
    tool_failure: Mutex<Option<ServiceError>>,
    export_gate: Mutex<Option<Arc<Semaphore>>>,
    referenced_uploads: Mutex<std::collections::BTreeSet<String>>,
}

#[async_trait]
impl TokenVerifier for Fake {
    async fn verify(&self, token: &str) -> ServiceResult<Principal> {
        let scopes = match token {
            "reader" | "expired" | "foreign" | "no-role" => [Scope::Read],
            "writer" | "neighbor" => [Scope::Write],
            "runner" => [Scope::Run],
            "admin" | "peer" => [Scope::Admin],
            _ => return Err(token_error()),
        };
        Ok(Principal {
            id: if token == "peer" { "user-2" } else { "user-1" }.into(),
            tenant_id: match token {
                "foreign" => "other",
                "neighbor" => "tenant-beta",
                _ => "tenant-alpha",
            }
            .into(),
            issuer: "https://auth.dataviz.test".into(),
            audiences: ["dataviz-api".into()].into(),
            scopes: scopes.into(),
            roles: if token == "no-role" {
                Default::default()
            } else {
                ["owner".into()].into()
            },
            email: None,
            expires_at: Utc::now() + Duration::hours(if token == "expired" { -1 } else { 1 }),
        })
    }
}

#[async_trait]
impl AuthorizationRepository for Fake {
    async fn authorization_grants(
        &self,
        tenant: &str,
        principal: &str,
        org: &str,
        project: Option<&str>,
        _: Option<&str>,
    ) -> ServiceResult<Grants> {
        let count = self.grant_reads.fetch_add(1, SeqCst) + 1;
        if !matches!(tenant, "tenant-alpha" | "tenant-beta")
            || !matches!(principal, "user-1" | "user-2")
            || org != tenant
            || self.revoke_at.load(SeqCst) == count
        {
            return Ok(Grants::default());
        }
        let role = match project {
            Some("p1") => "editor",
            Some("p2") => "viewer",
            Some("p3") => "owner",
            None => "editor",
            _ => return Ok(Grants::default()),
        };
        Ok(([role.into()].into(), Default::default()))
    }
}

fn dataset(index: usize) -> Value {
    json!({"name":"orders__result","columns":["total"],"rows":[{"total":index}]})
}
fn query() -> Value {
    json!({"from_datasource":"orders"})
}

#[async_trait]
impl RuntimeStore for Fake {
    async fn check_scoped_write(&self, receipt: &WriteReceipt) -> ServiceResult<bool> {
        Ok(matches!(
            receipt.operation.as_str(),
            "POST:AgentAnalysis" | "POST:Replay"
        ))
    }
    async fn reserve_write(&self, receipt: &WriteReceipt) -> ServiceResult<i64> {
        let mut receipts = self.receipts.lock().unwrap();
        match receipts.get(receipt) {
            Some(true) => Err(ServiceError::new("", 409, "DUPLICATE_WRITE")),
            Some(false) => Err(WriteReceipt::uncertain()),
            None => {
                receipts.insert(receipt.clone(), false);
                Ok(1)
            }
        }
    }
    async fn finish_write(
        &self,
        receipt: &WriteReceipt,
        attempt: i64,
        completed: bool,
    ) -> ServiceResult<()> {
        assert_eq!(attempt, 1);
        if self.fail_settlement.load(SeqCst) {
            return Err(ServiceError::database_busy());
        }
        *self.receipts.lock().unwrap().get_mut(receipt).unwrap() = completed;
        Ok(())
    }
    async fn tenant_active(&self, _: &str) -> ServiceResult<bool> {
        Ok(self.tenant_failure.lock().unwrap().is_none())
    }
    async fn ready(&self) -> ServiceResult<bool> {
        if self.offline.load(SeqCst) {
            Err(ServiceError::database_busy())
        } else {
            Ok(true)
        }
    }
    async fn jobs_ahead(&self, _: &str, _: &str) -> ServiceResult<Option<i64>> {
        Ok(Some(2))
    }
    async fn consume_api_request(
        &self,
        tenant: &str,
        principal: &str,
        units: usize,
    ) -> ServiceResult<()> {
        assert!(
            matches!(tenant, "tenant-alpha" | "tenant-beta" | "other") && !principal.is_empty()
        );
        self.quota.lock().unwrap().push(units);
        if let Some(problem) = self.tenant_failure.lock().unwrap().clone() {
            return Err(problem);
        }
        if self.exhausted.load(SeqCst) {
            return Err(ServiceError::new("minute limit", 429, "QUOTA_EXCEEDED"));
        }
        Ok(())
    }
    async fn can_read_version(
        &self,
        tenant: &str,
        user: &str,
        version: &str,
    ) -> ServiceResult<bool> {
        let count = self.checks.fetch_add(1, SeqCst) + 1;
        Ok(tenant == "tenant-alpha"
            && user == "user-1"
            && version != "hidden"
            && self.deny_at.load(SeqCst) != count)
    }
    async fn can_read_drafts(&self, _: &str, _: &str, project: &str) -> ServiceResult<bool> {
        Ok(project == "p1")
    }
    async fn create_upload_link(
        &self,
        p: &Principal,
        project: &str,
        name: &str,
        token_sha256: &str,
    ) -> ServiceResult<UploadLink> {
        self.new_link(p, project, name, token_sha256)
    }
    async fn upload_link(
        &self,
        p: &Principal,
        project: &str,
        id: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        Ok(self.find_link(|row| {
            (row.link.id.as_str(), row.link.project_id.as_str()) == (id, project)
                && row.link.principal_id == p.id
        }))
    }
    async fn usable_upload_link(
        &self,
        tenant: &str,
        token_sha256: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        Ok(self.find_link(|row| {
            row.link.tenant_id == tenant && row.token_sha256 == token_sha256 && row.usable()
        }))
    }
    async fn claim_upload_link(&self, claim: LinkClaim<'_>, _: i32) -> ServiceResult<bool> {
        Ok(self.change_link(claim, |row| {
            let free = row.usable() && row.claim.is_none();
            if free {
                row.claim = Some(claim.claim_id.into());
            }
            free
        }))
    }
    async fn hold_upload_link(&self, claim: LinkClaim<'_>, _: i32) -> ServiceResult<bool> {
        Ok(self.change_link(claim, |row| row.claim.as_deref() == Some(claim.claim_id)))
    }
    async fn release_upload_link(&self, claim: LinkClaim<'_>) -> ServiceResult<bool> {
        Ok(self.change_link(claim, |row| {
            row.claim.take_if(|held| held == claim.claim_id).is_some()
        }))
    }
    async fn complete_upload_link(
        &self,
        claim: LinkClaim<'_>,
        source_key: &str,
        size_bytes: i64,
    ) -> ServiceResult<bool> {
        Ok(self.change_link(claim, |row| {
            let held = row.claim.take_if(|held| held == claim.claim_id).is_some();
            if held {
                row.link.state = UploadLinkState::Completed;
                row.link.source_key = Some(source_key.into());
                row.link.size_bytes = Some(size_bytes);
            }
            held
        }))
    }
    async fn upload_key_referenced(&self, _: &str, key: &str) -> ServiceResult<bool> {
        Ok(self.referenced_uploads.lock().unwrap().contains(key))
    }
    async fn get_project(&self, tenant: &str, project: &str) -> ServiceResult<Project> {
        Ok(Project {
            id: project.into(),
            tenant_id: tenant.into(),
            name: "Project".into(),
            description: None,
            created_at: Utc::now(),
        })
    }
    async fn published_version_id(
        &self,
        tenant: &str,
        project: &str,
    ) -> ServiceResult<Option<String>> {
        Ok((tenant == "tenant-alpha" && project == "p1").then(|| "v1".to_owned()))
    }
    async fn get_version_image(
        &self,
        tenant: &str,
        version: &str,
        p: &Principal,
        digest: &str,
    ) -> ServiceResult<(&'static str, Vec<u8>)> {
        assert_eq!(tenant, p.tenant_id);
        if version != "v1" || digest != "a".repeat(64) {
            return Err(ServiceError::not_found("Image", digest));
        }
        Ok((
            "image/svg+xml",
            br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#.to_vec(),
        ))
    }
    async fn power_bi_project(
        &self,
        p: &Principal,
        project: &str,
        version: &str,
        include_data: bool,
    ) -> ServiceResult<PowerBiProject> {
        assert_eq!((p.id.as_str(), project), ("user-1", "p1"));
        let gate = self.export_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            drop(gate.acquire().await.unwrap());
        }
        if version != "v1" {
            let mut refused = ServiceError::new(
                "This dashboard limits rows.",
                409,
                "POWER_BI_EXPORT_ROW_SECURITY",
            );
            refused.correlation_id.clear();
            return Err(refused);
        }
        Ok(PowerBiProject {
            file_name: "Sales.zip".into(),
            content: if include_data {
                b"PK-content".to_vec()
            } else {
                Vec::new()
            },
            notices: json!([{"code":"POWER_BI_EXPORT_NOTE","message":"2 filters"}]),
        })
    }
    async fn get_runtime_payload(
        &self,
        tenant: &str,
        _: &str,
        p: &Principal,
        page: Option<&str>,
        first: bool,
        token: Option<&str>,
    ) -> ServiceResult<Value> {
        assert_eq!(tenant, p.tenant_id);
        if page == Some("missing") {
            return Err(ServiceError::not_found("Runtime page", "missing"));
        }
        let mut value = json!({"plan":{"visuals":[]},"results":{"visuals":{}},"ignored":true});
        if first || page.is_some() {
            value["page_id"] = json!(page.unwrap_or("first"));
            value["materialization_token"] =
                json!(token.map(str::to_owned).unwrap_or_else(|| "a".repeat(64)));
        }
        Ok(value)
    }
    async fn execute_query(
        &self,
        tenant: &str,
        version: &str,
        q: Value,
        p: &Principal,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        assert_eq!((tenant, version), (p.tenant_id.as_str(), "v1"));
        assert_eq!(q["from_datasource"], "orders");
        self.single.fetch_add(1, SeqCst);
        Ok(dataset(0))
    }
    async fn execute_query_batch(
        &self,
        tenant: &str,
        version: &str,
        queries: Vec<Value>,
        p: &Principal,
        _: Option<&str>,
    ) -> ServiceResult<QueryOutcomes> {
        assert_eq!((tenant, version), (p.tenant_id.as_str(), "v1"));
        let count = queries.len();
        self.batches.lock().unwrap().push(queries);
        let rows = self
            .outcomes
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| (0..count).map(|n| Ok(dataset(n))).collect());
        Ok(Box::pin(stream::iter(rows)))
    }
    async fn get_authoring_state(&self, _: &str, _: &str) -> ServiceResult<Value> {
        Ok(
            json!({"head":{"id":"v2","version_number":2,"checksum":"sum","semantic":{"metrics":[]},"presentation":{},"interaction":{}},"history":[1,2]}),
        )
    }
    async fn apply_authoring_operations_to_draft(
        &self,
        write: AuthoringWrite<'_>,
        ops: Operations,
    ) -> ServiceResult<Value> {
        assert_eq!(
            (
                write.project_id,
                write.base_version,
                write.idempotency_key.as_str()
            ),
            ("p1", 2, "once")
        );
        assert!(!write.can_manage_rls);
        assert_eq!(ops.semantic_ops.len(), 1);
        self.writes.fetch_add(1, SeqCst);
        Ok(json!({"version_number":3}))
    }
    async fn can_run_version_jobs(
        &self,
        t: &str,
        u: &str,
        project: &str,
        version: &str,
    ) -> ServiceResult<bool> {
        Ok((t, project, version) == ("tenant-alpha", "p1", "v1")
            && matches!(u, "user-1" | "user-2"))
    }
    async fn enqueue_job(&self, input: JobInput<'_>) -> ServiceResult<(Job, bool)> {
        assert_eq!(input.job_type, "POWER_BI_IMPORT");
        assert_eq!(input.input_payload["source_name"], "demo.pbix");
        assert_eq!(input.idempotency_key, "once");
        let mut job = self.get_job(input.tenant_id, "job-1").await?;
        if input.input_payload["source_key"]
            .as_str()
            .is_some_and(|key| key.ends_with("/imported.pbix"))
        {
            job.version_id = "import-job-1".into();
        }
        Ok((job, self.writes.fetch_add(1, SeqCst) == 0))
    }
    async fn get_job(&self, tenant: &str, id: &str) -> ServiceResult<Job> {
        if id != "job-1" {
            return Err(ServiceError::not_found("Job", id));
        }
        Ok(Job {
            id: id.into(),
            tenant_id: tenant.into(),
            project_id: "p1".into(),
            version_id: "v1".into(),
            job_type: "POWER_BI_IMPORT".into(),
            status: if self.cancelled.load(SeqCst) {
                JobStatus::Cancelled
            } else {
                JobStatus::Pending
            },
            idempotency_key: "once".into(),
            created_at: Utc::now(),
            started_at: None,
            completed_at: None,
            error_code: None,
            error_message: None,
        })
    }
    async fn cancel_job(&self, _: &str, _: &str) -> ServiceResult<bool> {
        Ok(!self.cancelled.swap(true, SeqCst))
    }
}

#[async_trait]
impl AuthoringReadStore for Fake {
    async fn get_authoring_history_context(
        &self,
        t: &str,
        p: &str,
        id: Option<&str>,
        number: Option<i64>,
        published_only: bool,
    ) -> ServiceResult<Value> {
        assert_eq!((t, published_only), ("tenant-alpha", p == "p2"));
        assert!(matches!((id, number), (None, None) | (Some("v2"), Some(2))));
        Ok(
            json!({"anchor":{"id":"v2","version_number":2},"published_version":1,"published_version_id":"v1"}),
        )
    }
    async fn list_authoring_version_metadata(
        &self,
        _: &str,
        project: &str,
        anchor: i64,
        before: Option<i64>,
        limit: usize,
        published_only: bool,
    ) -> ServiceResult<Vec<Value>> {
        assert_eq!(published_only, project == "p2");
        assert_eq!((anchor, limit), (2, 1));
        Ok((1..before.unwrap_or(anchor + 1))
            .rev()
            .map(|n| json!({"id":format!("v{n}"),"version_number":n}))
            .collect())
    }
    async fn get_authoring_version_detail(
        &self,
        _: &str,
        _: &str,
        id: &str,
    ) -> ServiceResult<Value> {
        Ok(saved_version(id))
    }
}

fn saved_version(id: &str) -> Value {
    let intents = match id {
        "open" => json!([]),
        "secured" => json!([{"name":"r"}]),
        _ => return json!({"id":id}),
    };
    json!({"id":id,"semantic":{"rls_intents":intents},"interaction":{"pages":[{"navigations":[
        {"kind":"back"},
        {"kind":"bookmark","parameters":{"active_filters":[{"values":["Sentinel"]}]}}]}]}})
}

#[async_trait]
impl PublicationService for Fake {
    async fn request_publication(
        &self,
        p: &Principal,
        r: &ResourceRef,
        v: i64,
    ) -> ServiceResult<Value> {
        assert_eq!(r.tenant_id, p.tenant_id);
        Ok(json!({"project_id":r.project_id,"target_version":v,"id":"c1"}))
    }
    async fn request_rollback(
        &self,
        p: &Principal,
        r: &ResourceRef,
        v: i64,
    ) -> ServiceResult<Value> {
        self.request_publication(p, r, v).await
    }
    async fn open_requests(&self, _: &Principal, r: &ResourceRef) -> ServiceResult<Value> {
        Ok(json!({"items":[{"candidate_id":"c1","project_id":r.project_id}]}))
    }
    async fn approve(&self, _: &Principal, id: &str) -> ServiceResult<Value> {
        Ok(json!({"candidate_id":id,"id":"a1"}))
    }
    async fn activate(&self, _: &Principal, id: &str, approval: &str) -> ServiceResult<Value> {
        if approval != "a1" {
            return Err(ServiceError::access_denied());
        }
        Ok(json!({"candidate_id":id,"active":true}))
    }
    async fn review_candidate(&self, _: &Principal, id: &str) -> ServiceResult<Value> {
        Ok(
            json!({"id":id,"diff":{"base":{"ir":saved_version("open")},"target":{"ir":saved_version(id)}}}),
        )
    }
}

fn setup() -> (AppState, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let mut state = AppState::new(
        fake.clone(),
        fake.clone(),
        vec![ORIGIN.into()],
        vec!["testserver".into()],
    )
    .unwrap();
    state.history = Some(fake.clone());
    state.publication = Some(fake.clone());
    (state, fake)
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    text: String,
}
impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap()
    }
    fn error(&self, status: u16, code: &str) {
        assert_eq!(self.status, status);
        assert_eq!(self.json()["error"], code);
    }
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    identity: &str,
    body: impl Into<Body>,
    headers: &[(&str, &str)],
) -> Reply {
    let route = path.split('?').next().unwrap();
    let mut headers = headers.to_vec();
    let key = uuid::Uuid::new_v4().to_string();
    if matches!(method, "POST" | "DELETE")
        && (route.ends_with("/uploads") || route.ends_with("/revoke"))
        && !headers.iter().any(|(k, _)| *k == "idempotency-key")
    {
        headers.push(("idempotency-key", &key));
    }
    if method == "POST"
        && (route.contains("/connector-credentials/") || route.ends_with("/revoke"))
        && !headers.iter().any(|(k, _)| *k == "if-match")
    {
        headers.push(("if-match", "\"0\""));
    }
    raw_send(app, method, path, identity, body, &headers).await
}

async fn raw_send(
    app: &Router,
    method: &str,
    path: &str,
    identity: &str,
    body: impl Into<Body>,
    headers: &[(&str, &str)],
) -> Reply {
    let mut request = Request::builder().method(method).uri(path);
    if !headers.iter().any(|(k, _)| *k == "host") {
        request = request.header("host", "testserver");
    }
    if !identity.is_empty() {
        request = request.header("authorization", format!("Bearer {identity}"));
    }
    for &(key, value) in headers {
        request = request.header(key, value);
    }
    let response = app
        .clone()
        .call(request.body(body.into()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, QUERY_BATCH_MAX_BYTES).await.unwrap();
    Reply {
        status: parts.status.as_u16(),
        headers: parts.headers,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}
async fn get(app: &Router, path: &str, who: &str) -> Reply {
    send(app, "GET", path, who, Body::empty(), &[]).await
}
async fn post(app: &Router, path: &str, who: &str, body: Value) -> Reply {
    let key = if path.ends_with("/upload-links") {
        uuid::Uuid::new_v4().to_string()
    } else {
        "once".to_owned()
    };
    send(
        app,
        "POST",
        path,
        who,
        body.to_string(),
        &[
            ("idempotency-key", &key),
            ("content-type", "application/json"),
        ],
    )
    .await
}

#[async_trait]
impl NativeAnalysisAgent for Fake {
    async fn answer(
        &self,
        _: &Principal,
        _: &str,
        question: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        if question == "unauthorized" {
            return Err(ServiceError::access_denied());
        }
        for _ in 0..2 {
            dataviz_service_core::write_receipt::before_external_write().await?;
            self.writes.fetch_add(1, SeqCst);
        }
        if question == "failed" {
            return Err(ServiceError::database_busy());
        }
        Ok(json!({"answer":"ok"}))
    }
}

#[tokio::test]
async fn write_receipts_defer_analysis_until_the_first_effect_and_claim_once_per_turn() {
    let (mut state, fake) = setup();
    state.analysis_agent = Some(fake.clone());
    let app = build_router(state);
    let ask = |question: &str, key: &str| {
        let body = json!({"question": question}).to_string();
        let key = key.to_owned();
        let app = app.clone();
        async move {
            raw_send(
                &app,
                "POST",
                "/api/projects/p1/agent/analysis",
                "reader",
                body,
                &[
                    ("content-type", "application/json"),
                    ("idempotency-key", &key),
                ],
            )
            .await
        }
    };
    ask("unauthorized", "first")
        .await
        .error(403, "ACCESS_DENIED");
    assert!(fake.receipts.lock().unwrap().is_empty());
    assert_eq!(ask("ready", "first").await.status, 200);
    ask("ready", "first").await.error(409, "DUPLICATE_WRITE");
    ask("failed", "second").await.error(503, "DATABASE_BUSY");
    ask("ready", "second")
        .await
        .error(409, "WRITE_RECONCILIATION_REQUIRED");
    assert_eq!(fake.writes.load(SeqCst), 4);
}

#[tokio::test]
async fn health_and_readiness_are_public_and_do_not_charge() {
    let (state, fake) = setup();
    let app = build_router(state);
    assert_eq!(
        get(&app, "/readyz", "").await.json(),
        json!({"status":"ready"})
    );
    fake.offline.store(true, SeqCst);
    for (path, status, name) in [
        ("/healthz", 200, "ok"),
        ("/readyz", 503, "not_ready"),
        ("/health", 503, "db_unavailable"),
    ] {
        let res = get(&app, path, "").await;
        assert_eq!(res.status, status);
        assert_eq!(res.json(), json!({"status":name}));
    }
    assert!(fake.quota.lock().unwrap().is_empty());
}

#[tokio::test]
async fn uploads_need_write_access_and_belong_to_the_uploader() {
    const UPLOADS: &str = "/api/projects/p1/uploads?name=Sales.twb";
    let workbook = "<?xml version='1.0'?><workbook/>";
    let (state, _) = setup();
    let app = build_router(state);
    let upload = async |app: &Router, path: &str, who: &str, body: &'static str| {
        send(app, "POST", path, who, body, &[]).await
    };
    upload(&app, UPLOADS, "admin", workbook)
        .await
        .error(503, "UPLOADS_UNAVAILABLE");
    let (mut state, _) = setup();
    let objects = Arc::new(MemoryObjects::default());
    let staging = tempfile::tempdir().unwrap();
    state.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: staging.path().join("uploads"),
    });
    let app = build_router(state);
    for (path, who, status, code) in [
        (UPLOADS, "reader", 403, "ACCESS_DENIED"),
        (
            "/api/projects/p2/uploads?name=Sales.twb",
            "admin",
            403,
            "ACCESS_DENIED",
        ),
        (
            "/api/projects/p1/uploads",
            "admin",
            400,
            "UPLOAD_NAME_INVALID",
        ),
        (
            "/api/projects/p1/uploads?name=Sales.exe",
            "admin",
            415,
            "UPLOAD_TYPE_UNSUPPORTED",
        ),
        (
            "/api/projects/p1/uploads?name=Sales.pbix",
            "admin",
            400,
            "UPLOAD_CONTENT_INVALID",
        ),
    ] {
        upload(&app, path, who, workbook).await.error(status, code);
    }
    upload(&app, UPLOADS, "admin", "")
        .await
        .error(400, "UPLOAD_EMPTY");
    assert!(objects.list("").await.unwrap().is_empty());
    let stored = upload(&app, UPLOADS, "admin", workbook).await;
    assert_eq!(stored.status, 201);
    let stored = stored.json();
    assert_eq!(stored["source_kind"], "tableau");
    assert_eq!(stored["source_name"], "Sales.twb");
    let key = stored["source_key"].as_str().unwrap();
    assert!(key.starts_with("tenant-alpha/uploads/p1/"));
    assert_eq!(objects.get(key).await.unwrap(), workbook.as_bytes());
    assert_eq!(
        std::fs::read_dir(staging.path().join("uploads"))
            .unwrap()
            .count(),
        0
    );
    let report = "/api/projects/p1/uploads?name=demo.pbix";
    let mut submission = upload(&app, report, "runner", "PK\x03\x04").await.json();
    submission
        .as_object_mut()
        .unwrap()
        .retain(|key, _| matches!(key.as_str(), "source_key" | "source_name" | "source_kind"));
    let submitted = post(&app, SUBMIT, "runner", submission).await;
    assert_eq!(submitted.status, 201);
}

struct StubWorkspaces;

#[async_trait]
impl WorkspaceService for StubWorkspaces {
    async fn list_workspaces(&self, _: &Principal) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn list_projects(
        &self,
        _: &Principal,
        _: &str,
        _: usize,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn create_project(
        &self,
        _: &Principal,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn list_members(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: usize,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn set_member_role(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn remove_member(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: Option<&str>,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn list_invitations(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: usize,
    ) -> ServiceResult<Vec<Value>> {
        Ok(Vec::new())
    }
    async fn create_invitation(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: Value,
    ) -> ServiceResult<Value> {
        Ok(json!({}))
    }
    async fn revoke_invitation(
        &self,
        _: &Principal,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> ServiceResult<()> {
        Ok(())
    }
    async fn accept_invitation(&self, _: &Principal, _: &str) -> ServiceResult<Value> {
        Ok(json!({}))
    }
}

#[tokio::test]
async fn unsaved_project_and_workspace_uploads_stay_private_attach_and_delete() {
    let (mut state, fake) = setup();
    let objects = Arc::new(MemoryObjects::default());
    let staging = tempfile::tempdir().unwrap();
    state.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: staging.path().join("uploads"),
    });
    state.workspaces = Some(Arc::new(StubWorkspaces));
    let app = build_router(state);
    let workbook = "<?xml version='1.0'?><workbook/>";
    let stored = send(
        &app,
        "POST",
        "/api/projects/p1/uploads?name=Sales.twb",
        "admin",
        workbook,
        &[],
    )
    .await;
    assert_eq!(stored.status, 201);
    let key = stored.json()["source_key"].as_str().unwrap().to_owned();
    let delete_path = format!("/api/projects/p1/uploads?key={key}");
    send(&app, "DELETE", &delete_path, "peer", "", &[])
        .await
        .error(403, "ACCESS_DENIED");
    assert!(objects.exists(&key).await.unwrap());
    fake.referenced_uploads.lock().unwrap().insert(key.clone());
    send(&app, "DELETE", &delete_path, "admin", "", &[])
        .await
        .error(409, "UPLOAD_IN_USE");
    assert!(objects.exists(&key).await.unwrap());
    fake.referenced_uploads.lock().unwrap().remove(&key);
    let removed = send(&app, "DELETE", &delete_path, "admin", "", &[]).await;
    assert_eq!(removed.status, 200);
    assert_eq!(removed.json()["deleted"], true);
    assert!(!objects.exists(&key).await.unwrap());
    let removed_again = send(&app, "DELETE", &delete_path, "admin", "", &[]).await;
    assert_eq!(removed_again.status, 200);
    assert_eq!(removed_again.json()["deleted"], false);

    send(
        &app,
        "POST",
        "/api/workspaces/other/uploads?name=Sales.twb",
        "admin",
        workbook,
        &[],
    )
    .await
    .error(403, "ACCESS_DENIED");
    let ws_stored = send(
        &app,
        "POST",
        "/api/workspaces/tenant-alpha/uploads?name=demo.pbix",
        "admin",
        "PK\x03\x04",
        &[],
    )
    .await;
    assert_eq!(ws_stored.status, 201);
    let ws_json = ws_stored.json();
    let ws_key = ws_json["source_key"].as_str().unwrap().to_owned();
    assert!(ws_key.starts_with("tenant-alpha/uploads/_workspace/tenant-alpha/"));
    let ws_job = json!({
        "source_key": ws_key,
        "source_name": "demo.pbix",
        "source_kind": "power_bi"
    });
    post(&app, SUBMIT, "peer", ws_job.clone())
        .await
        .error(400, "INVALID_JOB_REQUEST");
    let submitted = post(&app, SUBMIT, "admin", ws_job).await;
    assert_eq!(submitted.status, 201);
    let ws_unsaved = send(
        &app,
        "POST",
        "/api/workspaces/tenant-alpha/uploads?name=Draft.twb",
        "admin",
        workbook,
        &[],
    )
    .await
    .json()["source_key"]
        .as_str()
        .unwrap()
        .to_owned();
    let ws_delete = format!("/api/workspaces/tenant-alpha/uploads?key={ws_unsaved}");
    send(&app, "DELETE", &ws_delete, "peer", "", &[])
        .await
        .error(403, "ACCESS_DENIED");
    let ws_removed = send(&app, "DELETE", &ws_delete, "admin", "", &[]).await;
    assert_eq!(ws_removed.status, 200);
    assert_eq!(ws_removed.json()["deleted"], true);
    assert!(!objects.exists(&ws_unsaved).await.unwrap());
}

#[tokio::test]
async fn trusted_host_and_cors_precede_authentication() {
    let (state, fake) = setup();
    let app = build_router(state);
    assert_eq!(
        send(
            &app,
            "GET",
            RUNTIME,
            "reader",
            "",
            &[("host", "testserver.invalid")]
        )
        .await
        .status,
        400
    );
    for (origin, method, status) in [
        (ORIGIN, "POST", 200),
        (ORIGIN, "PATCH", 200),
        ("https://other.test", "POST", 400),
    ] {
        let res = send(
            &app,
            "OPTIONS",
            BATCH,
            "",
            "",
            &[
                ("origin", origin),
                ("access-control-request-method", method),
                (
                    "access-control-request-headers",
                    "authorization, content-type",
                ),
            ],
        )
        .await;
        assert_eq!(res.status, status);
        assert_eq!(
            res.headers.contains_key("access-control-allow-origin"),
            status == 200
        );
    }
    let res = send(
        &app,
        "GET",
        RUNTIME,
        "",
        "",
        &[("origin", ORIGIN), ("x-request-id", "client-id")],
    )
    .await;
    res.error(401, "OIDC_TOKEN_INVALID");
    assert_eq!(res.headers["access-control-allow-origin"], ORIGIN);
    assert_ne!(res.headers["x-request-id"], "client-id");
    assert_eq!(res.headers["cache-control"], "private, no-store");
    let vary = res.headers["vary"].to_str().unwrap();
    assert!(vary.contains("Origin") && vary.contains("Authorization"));
    assert!(fake.quota.lock().unwrap().is_empty());
}

#[tokio::test]
async fn metrics_use_route_templates_and_never_echo_raw_identifiers() {
    let (state, _) = setup();
    let app = build_router(state);
    for _ in 0..2 {
        assert_eq!(
            get(&app, "/api/versions/secret-version-42/runtime", "reader")
                .await
                .status,
            200
        );
    }
    assert_eq!(get(&app, "/unknown-id", "").await.status, 404);
    let res = get(&app, "/metrics", "").await;
    assert_eq!(res.status, 200);
    assert!(res.text.contains(r#"dataviz_http_requests_total{method="GET",route="/api/versions/{version_id:str}/runtime",status_class="2xx"} 2"#));
    assert!(
        res.text
            .contains("dataviz_http_request_latency_seconds_count")
    );
    assert!(res.text.contains(r#"route="unmatched""#));
    for s in [
        "secret-version-42",
        "tenant-alpha",
        "unknown-id",
        "user-1",
        "/metrics",
    ] {
        assert!(!res.text.contains(s));
    }
}

#[tokio::test]
async fn single_query_checks_access_before_body_and_again_before_delivery() {
    let (state, fake) = setup();
    let app = build_router(state);
    for (user, status) in [
        ("", 401),
        ("invalid", 401),
        ("writer", 403),
        ("foreign", 403),
        ("expired", 403),
        ("reader", 413),
    ] {
        let res = send(
            &app,
            "POST",
            SINGLE,
            user,
            "",
            &[("content-length", "2097153")],
        )
        .await;
        assert_eq!(res.status, status);
    }
    assert_eq!(*fake.quota.lock().unwrap(), vec![1; 4]);
    assert_eq!(
        post(&app, SINGLE, "reader", query()).await.json(),
        dataset(0)
    );
    fake.deny_at.store(fake.checks.load(SeqCst) + 3, SeqCst);
    let denied = post(&app, SINGLE, "reader", query()).await;
    denied.error(403, "ACCESS_DENIED");
    assert!(!denied.text.contains("rows"));
    assert_eq!(fake.single.load(SeqCst), 2);
}

#[tokio::test]
async fn malformed_or_oversize_batches_never_reach_quota_or_store() {
    let (state, fake) = setup();
    let app = build_router(state);
    for input in [
        "{".into(),
        "[]".into(),
        "{}".into(),
        json!({"queries":[]}).to_string(),
        json!({"queries":[query()],"extra":1}).to_string(),
        json!({"queries":vec![query();33]}).to_string(),
    ] {
        send(&app, "POST", BATCH, "reader", input, &[])
            .await
            .error(400, "INVALID_QUERY_BATCH");
    }
    send(
        &app,
        "POST",
        BATCH,
        "reader",
        vec![b' '; MAX_JSON_BODY_BYTES + 1],
        &[],
    )
    .await
    .error(413, "REQUEST_BODY_TOO_LARGE");
    post(&app, BATCH, "writer", json!({}))
        .await
        .error(403, "ACCESS_DENIED");
    assert!(fake.quota.lock().unwrap().is_empty());
    fake.exhausted.store(true, SeqCst);
    let denied = post(&app, BATCH, "reader", json!({"queries":vec![query();3]})).await;
    denied.error(429, "QUOTA_EXCEEDED");
    assert!(!denied.text.contains("minute limit"));
    assert_eq!(*fake.quota.lock().unwrap(), vec![3]);
    assert_eq!(fake.checks.load(SeqCst), 0);
    assert!(fake.batches.lock().unwrap().is_empty());
}

#[tokio::test]
async fn batch_deduplication_preserves_positions_and_charges_full_count() {
    let (state, fake) = setup();
    let app = build_router(state);
    let limited = json!({"from_datasource":"orders","limit":1});
    let res=post(&app,BATCH,"reader",json!({"queries":[limited,query(),{"limit":1,"from_datasource":"orders"},{"from_datasource":["orders"]},query()]})).await;
    assert_eq!(res.status, 200);
    let rows = res.json();
    let rows = &rows["results"];
    assert_eq!(rows[0], json!({"status":200,"dataset":dataset(0)}));
    assert_eq!(rows[1]["dataset"], dataset(1));
    assert_eq!(rows[0], rows[2]);
    assert_eq!(rows[1], rows[4]);
    assert_eq!(
        rows[3],
        json!({"status":400,"error":"INVALID_QUERY","detail":"query.from_datasource must be a data source name"})
    );
    assert_eq!(*fake.batches.lock().unwrap(), vec![vec![limited, query()]]);
    assert_eq!(*fake.quota.lock().unwrap(), vec![5]);
    assert_eq!(fake.checks.load(SeqCst), 3);
    assert_eq!(fake.single.load(SeqCst), 0);
}

#[tokio::test]
async fn batch_isolates_visual_errors_but_discards_results_on_version_failures() {
    let (state, fake) = setup();
    let app = build_router(state);
    let input = json!({"queries":[query(),{"from_datasource":"orders","limit":1}]});
    for (code, status) in [
        ("SEMANTIC_RLS_UNAVAILABLE", 403),
        ("DATA_ROLE_REQUIRED", 403),
        ("QUERY_DEADLINE_EXCEEDED", 504),
        ("QUERY_RESULT_TOO_LARGE", 413),
    ] {
        *fake.outcomes.lock().unwrap() = Some(vec![
            Ok(dataset(7)),
            Err(ServiceError::new("private detail", status, code)),
        ]);
        let res = post(&app, BATCH, "reader", input.clone()).await;
        assert_eq!(res.status, 200);
        assert_eq!(
            res.json()["results"][1],
            json!({"status":status,"error":code})
        );
        assert!(!res.text.contains("private detail"));
    }
    for (code, status) in [
        ("RESOURCE_NOT_FOUND", 403),
        ("ACCESS_DENIED", 403),
        ("RUNTIME_MATERIALIZATION_CHANGED", 412),
    ] {
        *fake.outcomes.lock().unwrap() = Some(vec![
            Ok(dataset(7)),
            Err(ServiceError::new("private detail", status, code)),
        ]);
        let res = post(&app, BATCH, "reader", input.clone()).await;
        assert_eq!(res.status, status);
        assert!(!res.text.contains("dataset"));
        assert!(!res.text.contains("private detail"));
    }
    for count in [1, 3] {
        *fake.outcomes.lock().unwrap() = Some(vec![Ok(dataset(7)); count]);
        post(&app, BATCH, "reader", input.clone())
            .await
            .error(500, "RUNTIME_MATERIALIZATION_ERROR");
    }
}

#[tokio::test]
async fn repeated_multibyte_results_are_bounded_before_the_next_outcome() {
    let (state, fake) = setup();
    let app = build_router(state);
    *fake.outcomes.lock().unwrap() = Some(vec![Ok(
        json!({"rows":[{"value":"ñ".repeat(QUERY_BATCH_MAX_BYTES/64)}]}),
    )]);
    post(&app, BATCH, "reader", json!({"queries":vec![query();32]}))
        .await
        .error(413, "QUERY_RESULT_TOO_LARGE");
    let expected = r#"{"name":"ñ","fraction":1e-07}"#.as_bytes();
    let value = json!({"name":"ñ","fraction":1e-7});
    assert_eq!(
        JsonModelEncoder::render(&value, Some(expected.len())).unwrap(),
        expected
    );
    assert_eq!(
        JsonModelEncoder::render(&value, Some(expected.len() - 1))
            .unwrap_err()
            .status,
        413
    );
}

#[tokio::test]
async fn image_delivery_requires_version_access_and_limits_browser_execution() {
    let (state, fake) = setup();
    let app = build_router(state);
    let path = format!("/api/versions/v1/images/{}", "a".repeat(64));
    let image = get(&app, &path, "reader").await;
    assert_eq!(image.status, 200);
    assert!(image.text.starts_with("<svg"));
    assert_eq!(image.headers["content-type"], "image/svg+xml");
    assert_eq!(image.headers["x-content-type-options"], "nosniff");
    assert!(
        image.headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert!(
        image.headers["cache-control"]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    fake.deny_at.store(4, SeqCst);
    get(&app, &path, "reader").await.error(403, "ACCESS_DENIED");
    get(&app, &path.replace("/v1/", "/hidden/"), "reader")
        .await
        .error(403, "ACCESS_DENIED");
    get(&app, &path.replace("/v1/", "/v2/"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
    get(&app, &path, "foreign")
        .await
        .error(403, "ACCESS_DENIED");
    assert_eq!(get(&app, &path, "").await.status, 401);
}

#[tokio::test]
async fn a_power_bi_file_is_for_authors_and_comes_with_what_it_leaves_out() {
    let (state, fake) = setup();
    let app = build_router(state);
    let summary = "/api/projects/p1/versions/v1/power-bi";
    let file = "/api/projects/p1/versions/v1/power-bi/file";
    let told = get(&app, summary, "reader").await;
    assert_eq!(told.status, 200);
    let told = told.json();
    assert_eq!(told["file_name"], "Sales.zip");
    assert!(told.get("size_bytes").is_none());
    assert_eq!(told["api_path"], file);
    assert_eq!(told["notices"][0]["message"], "2 filters");
    assert!(told["next_step"].as_str().unwrap().contains("Refresh"));
    let download = get(&app, file, "reader").await;
    assert_eq!(
        (download.status, download.text.as_str()),
        (200, "PK-content")
    );
    assert_eq!(download.headers["content-type"], "application/zip");
    assert_eq!(download.headers["x-content-type-options"], "nosniff");
    assert_eq!(
        download.headers["content-disposition"],
        "attachment; filename=\"Sales.zip\""
    );
    for path in [summary, file] {
        fake.revoke_at
            .store(fake.grant_reads.load(SeqCst) + 2, SeqCst);
        get(&app, path, "reader").await.error(403, "ACCESS_DENIED");
        get(&app, &path.replace("/p1/", "/p2/"), "reader")
            .await
            .error(403, "ACCESS_DENIED");
        get(&app, path, "foreign").await.error(403, "ACCESS_DENIED");
        assert_eq!(get(&app, path, "").await.status, 401);
        let refused = get(&app, &path.replace("/v1/", "/v2/"), "reader").await;
        refused.error(409, "POWER_BI_EXPORT_ROW_SECURITY");
        assert_eq!(refused.json()["detail"], "This dashboard limits rows.");
    }
}

#[tokio::test]
async fn power_bi_files_are_built_one_at_a_time_even_when_a_reader_leaves() {
    let (state, fake) = setup();
    let app = build_router(state);
    let path = "/api/projects/p1/versions/v1/power-bi";
    let gate = Arc::new(Semaphore::new(0));
    *fake.export_gate.lock().unwrap() = Some(gate.clone());
    let left = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        get(&app, path, "reader"),
    );
    assert!(left.await.is_err());
    let busy = get(&app, path, "reader").await;
    busy.error(429, "POWER_BI_EXPORT_BUSY");
    assert!(busy.json()["detail"].is_string());
    gate.add_permits(1);
    let mut again = get(&app, path, "reader").await;
    for _ in 0..100 {
        if again.status != 429 {
            break;
        }
        tokio::task::yield_now().await;
        again = get(&app, path, "reader").await;
    }
    assert_eq!(again.status, 200);
}

#[tokio::test]
async fn missing_runtime_page_is_not_reported_as_denied() {
    let (state, _) = setup();
    let app = build_router(state);
    get(&app, &format!("{RUNTIME}?page=missing"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
    get(&app, "/api/versions/hidden/runtime?page=missing", "reader")
        .await
        .error(403, "ACCESS_DENIED");
}

#[tokio::test]
async fn conditional_runtime_rechecks_delivery_even_on_a_matching_etag() {
    let (state, fake) = setup();
    let app = build_router(state);
    let first = get(&app, RUNTIME, "reader").await;
    assert_eq!(
        first.json(),
        json!({"plan":{"visuals":[]},"results":{"visuals":{}}})
    );
    let weak = format!("W/{}", first.headers["etag"].to_str().unwrap());
    let headers = [("if-none-match", weak.as_str())];
    let unchanged = send(&app, "GET", RUNTIME, "reader", "", &headers).await;
    assert_eq!(unchanged.status, 304);
    assert!(unchanged.text.is_empty());
    fake.deny_at.store(6, SeqCst);
    let revoked = send(&app, "GET", RUNTIME, "reader", "", &headers).await;
    revoked.error(403, "ACCESS_DENIED");
    assert!(!revoked.headers.contains_key("etag"));
    get(&app, &format!("{RUNTIME}?page=a&first_page=true"), "reader")
        .await
        .error(400, "INVALID_RUNTIME_PAGE_SELECTION");
    get(
        &app,
        &format!("{RUNTIME}?materialization_token=abc"),
        "reader",
    )
    .await
    .error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN");
    let path = format!(
        "{RUNTIME}?page=next&materialization_token={}",
        "b".repeat(64)
    );
    assert_eq!(get(&app, &path, "reader").await.json()["page_id"], "next");
}

#[tokio::test]
async fn runtime_results_only_requires_a_pinned_page_and_rechecks_conditional_delivery() {
    let (state, fake) = setup();
    let app = build_router(state);
    let token = "b".repeat(64);
    let page = format!("{RUNTIME}?page=next&materialization_token={token}");
    let path = format!("{page}&results_only=true");
    let full = get(&app, &page, "reader").await;
    assert_eq!(full.json()["plan"], json!({"visuals":[]}));
    let full_tag = full.headers["etag"].to_str().unwrap();
    let compact = send(
        &app,
        "GET",
        &path,
        "reader",
        "",
        &[("if-none-match", full_tag)],
    )
    .await;
    assert_eq!(compact.status, 200);
    assert_eq!(
        compact.json(),
        json!({"page_id":"next","materialization_token":token,"results":{"visuals":{}}})
    );
    let tag = compact.headers["etag"].to_str().unwrap();
    assert_ne!(tag, full_tag);
    let headers = [("if-none-match", tag)];
    let unchanged = send(&app, "GET", &path, "reader", "", &headers).await;
    assert_eq!(unchanged.status, 304);
    assert!(unchanged.text.is_empty());
    fake.deny_at.store(fake.checks.load(SeqCst) + 2, SeqCst);
    let revoked = send(&app, "GET", &path, "reader", "", &headers).await;
    revoked.error(403, "ACCESS_DENIED");
    assert!(!revoked.headers.contains_key("etag"));
    for invalid in [
        format!("{RUNTIME}?first_page=true&results_only=true"),
        format!("{RUNTIME}?page=next&results_only=true"),
        format!("{page}&results_only=false"),
        format!("{path}&results_only=true"),
    ] {
        get(&app, &invalid, "reader")
            .await
            .error(400, "INVALID_RUNTIME_PAGE_SELECTION");
    }
    get(&app, &path.replace(&token, "invalid"), "reader")
        .await
        .error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN");
    get(&app, &path.replace("next", "missing"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
}

#[tokio::test]
async fn scoped_history_cursor_and_access_rechecks_guard_each_page() {
    let (state, fake) = setup();
    let app = build_router(state);
    for invalid in [
        "limit=101",
        "limit=0",
        "limit=2&limit=3",
        "cursor=v1.!!!!",
        "offset=1",
    ] {
        get(&app, &format!("{HISTORY}?{invalid}"), "reader")
            .await
            .error(400, "INVALID_AUTHORING_READ");
    }
    assert!(fake.quota.lock().unwrap().is_empty());
    let first = get(&app, &format!("{HISTORY}?limit=1"), "reader")
        .await
        .json();
    assert_eq!(first["versions"][0]["id"], "v2");
    assert_eq!(first["has_more"], true);
    let cursor = first["next_cursor"].as_str().unwrap();
    assert!(cursor.starts_with("v1."));
    let path = format!("{HISTORY}?limit=1&cursor={cursor}");
    get(&app, &path, "foreign")
        .await
        .error(400, "INVALID_AUTHORING_READ");
    let second = get(&app, &path, "reader").await.json();
    assert_eq!(second["versions"][0]["id"], "v1");
    assert!(second["next_cursor"].is_null());
    assert_eq!(*fake.quota.lock().unwrap(), vec![1, 1]);
    let reader_history = HISTORY.replace("p1", "p2");
    let published = get(&app, &format!("{reader_history}?limit=1"), "reader").await;
    assert_eq!(published.status, 200);
    get(&app, &format!("{reader_history}/hidden"), "reader")
        .await
        .error(404, "RESOURCE_NOT_FOUND");
    fake.revoke_at
        .store(fake.grant_reads.load(SeqCst) + 3, SeqCst);
    let res = get(&app, &format!("{HISTORY}/v1"), "reader").await;
    res.error(403, "ACCESS_DENIED");
    assert!(!res.text.contains("v1"));
}

#[tokio::test]
async fn secured_versions_never_deliver_the_values_a_bookmark_saved() {
    let app = build_router(setup().0);
    for path in [HISTORY, "/api/publication-candidates"] {
        let open = get(&app, &format!("{path}/open"), "reader").await;
        assert_eq!(open.status, 200, "{path}");
        assert!(open.text.contains("Sentinel"), "{path}");
        let secured = get(&app, &format!("{path}/secured"), "reader").await;
        assert_eq!(secured.status, 200, "{path}");
        assert!(!secured.text.contains("Sentinel"), "{path}");
        assert!(!secured.text.contains("active_filters"), "{path}");
        assert!(secured.text.contains("back"), "{path}");
    }
}

#[tokio::test]
async fn semantic_response_omits_history_and_rechecks_delivery() {
    let (state, fake) = setup();
    let app = build_router(state);
    let path = "/api/projects/p1/authoring";
    let full = get(&app, path, "reader").await.json();
    assert_eq!(full["history"], json!([1, 2]));
    assert_eq!(full["head"]["presentation"], json!({}));
    let semantic = format!("{path}?part=semantic");
    for query in ["part=unknown", "part=semantic&part=semantic"] {
        get(&app, &format!("{path}?{query}"), "reader")
            .await
            .error(400, "INVALID_AUTHORING_READ");
    }
    assert_eq!(
        get(&app, &semantic, "reader").await.json(),
        json!({"head":{"id":"v2","version_number":2,"checksum":"sum","semantic":{"metrics":[]}}})
    );
    fake.revoke_at
        .store(fake.grant_reads.load(SeqCst) + 2, SeqCst);
    get(&app, &semantic, "reader")
        .await
        .error(403, "ACCESS_DENIED");
}

#[tokio::test]
async fn authoring_requires_scope_and_project_permission_and_parses_operations() {
    let (state, fake) = setup();
    let app = build_router(state);
    let access = get(&app, "/api/projects/p1/access", "reader").await;
    assert_eq!(access.status, 200);
    assert_eq!(
        access.json(),
        json!({
            "schema_version": "1.0",
            "project_id": "p1",
            "project_name": "Project",
            "principal": {"id": "user-1", "tenant_id": "tenant-alpha", "organization_id": "tenant-alpha"},
            "permissions": ["consume", "read"],
            "published_version_id": "v1"
        })
    );
    let unpublished = get(&app, "/api/projects/p2/access", "reader").await.json();
    assert!(unpublished.get("published_version_id").is_none());
    for (project, token) in [("p1", "foreign"), ("missing", "reader")] {
        let denied = get(&app, &format!("/api/projects/{project}/access"), token).await;
        assert_eq!(denied.status, 403);
        assert_eq!(denied.json(), json!({"error": "ACCESS_DENIED"}));
    }
    let input = json!({"base_version":2,"base_checksum":"a".repeat(64),"semantic_ops":[{"kind":"remove","target":"metric","name":"amount"}]});
    post(&app, DRAFT, "reader", input.clone())
        .await
        .error(403, "ACCESS_DENIED");
    post(&app, &DRAFT.replace("p1", "p2"), "writer", input.clone())
        .await
        .error(403, "ACCESS_DENIED");
    send(&app, "POST", DRAFT, "writer", "{", &[])
        .await
        .error(400, "INVALID_IDEMPOTENCY_KEY");
    let mut malformed = input.clone();
    malformed["semantic_ops"][0]["target"] = json!("unknown");
    post(&app, DRAFT, "writer", malformed)
        .await
        .error(400, "INVALID_AUTHORING_REQUEST");
    let reads = fake.grant_reads.load(SeqCst);
    assert_eq!(post(&app, DRAFT, "writer", input.clone()).await.status, 201);
    assert_eq!(fake.grant_reads.load(SeqCst), reads + 1);
    fake.revoke_at.store(reads + 2, SeqCst);
    post(&app, DRAFT, "writer", input)
        .await
        .error(403, "ACCESS_DENIED");
    assert_eq!(fake.writes.load(SeqCst), 1);
}

#[tokio::test]
async fn jobs_restrict_uploads_to_the_project_and_keep_replay_and_cancel_idempotent() {
    let (state, fake) = setup();
    let app = build_router(state);
    let mut input = json!({"source_name":"demo.pbix","source_kind":"power_bi"});
    for key in [
        "other/uploads/p1/x",
        "tenant-alpha/uploads/p2/x",
        "tenant-alpha/uploads/p1/../x",
        "tenant-alpha/uploads/p1/other/x",
    ] {
        input["source_key"] = json!(key);
        post(&app, SUBMIT, "runner", input.clone())
            .await
            .error(400, "INVALID_JOB_REQUEST");
    }
    assert_eq!(fake.writes.load(SeqCst), 0);
    input["source_key"] = json!("tenant-alpha/uploads/p1/demo.pbix");
    let created = post(&app, SUBMIT, "runner", input.clone()).await;
    assert_eq!(created.status, 201);
    assert_eq!(created.json()["jobs_ahead"], 2);
    assert_eq!(post(&app, SUBMIT, "runner", input).await.status, 200);
    let waiting = get(&app, "/api/jobs/job-1", "reader").await.json();
    assert_eq!(
        (&waiting["status"], &waiting["jobs_ahead"]),
        (&json!("PENDING"), &json!(2))
    );
    get(&app, "/api/jobs/missing", "reader")
        .await
        .error(403, "ACCESS_DENIED");
    for _ in 0..2 {
        let res = post(&app, "/api/jobs/job-1/cancel", "runner", json!({})).await;
        assert_eq!(res.json()["status"], "CANCELLED");
        assert!(res.json().get("jobs_ahead").is_none());
    }
}

#[tokio::test]
async fn a_replayed_import_is_found_after_it_moved_to_its_new_version() {
    let own = "c6c289e49e9c05b2145860387b73bcb18df43fb09a1e4a4a9713c76c88bb541b";
    let input =
        |key: String| json!({"source_name":"demo.pbix","source_kind":"power_bi","source_key":key});
    let moved = input(format!("tenant-alpha/uploads/p1/{own}/imported.pbix"));
    let shared = input("tenant-alpha/uploads/p1/imported.pbix".to_owned());
    let (state, _) = setup();
    let app = build_router(state);
    post(&app, SUBMIT, "runner", moved.clone())
        .await
        .error(403, "ACCESS_DENIED");
    let replayed = post(&app, SUBMIT, "runner", moved.clone()).await;
    assert_eq!(replayed.status, 200);
    assert_eq!(replayed.json()["id"], "job-1");
    assert_eq!(replayed.json()["version_id"], "import-job-1");
    post(&app, SUBMIT, "runner", shared)
        .await
        .error(403, "ACCESS_DENIED");
    post(&app, "/api/projects/p1/versions/v2/jobs", "runner", moved)
        .await
        .error(403, "ACCESS_DENIED");
}

#[tokio::test]
async fn data_sources_answer_head_like_get() {
    let (state, _) = setup();
    let app = build_router(state);
    let path = "/api/projects/p1/data-sources";
    for method in ["GET", "HEAD"] {
        let answer = send(&app, method, path, "reader", "", &[]).await;
        assert_eq!(answer.status, 503, "{method}");
    }
}
