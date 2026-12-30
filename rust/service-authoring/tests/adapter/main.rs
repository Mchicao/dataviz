mod analysis;
mod authoring;
mod knowledge;
mod reads;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_authoring::*;
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult, Version};
use serde_json::{Value, json};
use tokio::sync::{Barrier, Mutex};

const BASE: &str = "c2f6704b3900f30af50625ec370d78aae05f2781ac0fa36c1e268a3de84cc671";
const REGION: &str = "871b2f9ed9f31fc284771d7747b984c4f32192b54b72d34d8bb809d3a3845f3d";
const CUSTOM: &str = "961440f76748463685381684d2598b3870f59bdd1059095d3f200dec95d4a973";
const PROJECT: &str = "project-a";
const PROPOSE: &str = "request_authoring_proposal";

fn now() -> DateTime<Utc> {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn principal() -> Principal {
    Principal {
        id: "agent-a".into(),
        tenant_id: "tenant-a".into(),
        issuer: "https://issuer.example".into(),
        audiences: ["dataviz".to_owned()].into(),
        scopes: [Scope::Read, Scope::Write].into(),
        roles: Default::default(),
        email: None,
        expires_at: "2026-01-01T01:00:00Z".parse().unwrap(),
    }
}

fn head() -> Value {
    json!({"id":"project-a-v1","version_number":1,"checksum":BASE,
        "semantic":{"schema_version":"2.0.0","name":"mcp-base"},
        "presentation":{"schema_version":"1.0.0","doc_id":"doc-project-a","pages":[{"page_id":"page-1","name":"Overview"}]},
        "interaction":{"schema_version":"1.1.0","doc_id":"doc-project-a","pages":[{"page_id":"page-1"}]},
        "message":"seed","created_by":"human-seed"})
}

fn custom_head() -> Value {
    let mut h = head();
    h["checksum"] = json!(CUSTOM);
    h["semantic"] = json!({
        "schema_version":"2.0.0", "name":"Sales model",
        "entities":[{"name":"Orders", "fields":[
            {"name":"Region", "data_type":"string"}, {"name":"Sales", "data_type":"integer"}
        ]}]
    });
    h
}

fn parameter() -> Value {
    json!({"semantic_ops":[{"kind":"add","target":"parameter","name":"Region","payload":{"name":"Region","data_type":"string"}}]})
}

struct Fixture {
    head: Mutex<Value>,
    saved: Mutex<Vec<Proposal>>,
    applied: Mutex<Vec<ApplyRequest>>,
    reads: AtomicUsize,
    quota: AtomicUsize,
    refusal: Mutex<Option<ServiceError>>,
    auth: AtomicUsize,
    apply_auth: AtomicUsize,
    deny_at: AtomicUsize,
    grant: AtomicBool,
    revoke_after_save: AtomicBool,
    expire_after_read: AtomicBool,
    fail_apply: AtomicBool,
    fail_save: AtomicBool,
    fail_read: AtomicBool,
    block_output: AtomicBool,
    race: Option<Barrier>,
    history_size: AtomicUsize,
    history_principals: Mutex<Vec<String>>,
}

impl Fixture {
    fn new(head: Value) -> Self {
        Self {
            head: Mutex::new(head),
            saved: Mutex::default(),
            applied: Mutex::default(),
            reads: 0.into(),
            quota: 0.into(),
            refusal: Mutex::default(),
            auth: 0.into(),
            apply_auth: 0.into(),
            deny_at: usize::MAX.into(),
            grant: false.into(),
            revoke_after_save: false.into(),
            expire_after_read: false.into(),
            fail_apply: false.into(),
            fail_save: false.into(),
            fail_read: false.into(),
            block_output: false.into(),
            race: None,
            history_size: 0.into(),
            history_principals: Mutex::default(),
        }
    }
    fn services(self: &Arc<Self>) -> Services {
        let mut services = Services::new(self.clone(), self.clone(), self.clone());
        services.clock = self.clone();
        services
    }
    fn session(self: &Arc<Self>) -> McpSession {
        DataVizMcpAdapter::new(self.services()).session(&principal())
    }
}

fn fixture() -> Arc<Fixture> {
    Arc::new(Fixture::new(head()))
}

#[async_trait]
impl Clock for Fixture {
    async fn now(&self) -> DateTime<Utc> {
        if self.expire_after_read.load(SeqCst) && self.reads.load(SeqCst) > 0 {
            principal().expires_at
        } else {
            now()
        }
    }
}

#[async_trait]
impl Authorization for Fixture {
    async fn authorize(
        &self,
        p: &Principal,
        _permission: Permission,
        resource: &ResourceRef,
    ) -> ServiceResult<()> {
        assert_eq!(resource.tenant_id, p.tenant_id);
        assert_eq!(resource.organization_id, p.tenant_id);
        let count = self.auth.fetch_add(1, SeqCst) + 1;
        if resource.project_id != PROJECT || count >= self.deny_at.load(SeqCst) {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }
    async fn is_apply_authoring_authorized(
        &self,
        _: &Principal,
        r: &ResourceRef,
    ) -> ServiceResult<bool> {
        Ok(r.project_id == PROJECT && self.grant.load(SeqCst))
    }
    async fn authorize_apply_authoring(&self, p: &Principal, r: &ResourceRef) -> ServiceResult<()> {
        self.apply_auth.fetch_add(1, SeqCst);
        if !self.is_apply_authoring_authorized(p, r).await? || self.revoke_after_save.load(SeqCst) {
            return Err(ServiceError::access_denied());
        }
        Ok(())
    }
}

#[async_trait]
impl ConnectorRegistry for Fixture {
    async fn to_registry_dict(&self) -> ServiceResult<Value> {
        if self.block_output.load(SeqCst) {
            return Ok(json!({"nested":[{"password":"blocked"}]}));
        }
        Ok(
            json!({"sources":{"csv":{"implementation":"supported"},"bigquery":{"implementation":"unsupported"},"databricks":{"implementation":"unsupported"}}}),
        )
    }
}

#[async_trait]
impl McpStore for Fixture {
    async fn consume_api_request(&self, tenant: &str, _: &str) -> ServiceResult<()> {
        assert_eq!(tenant, "tenant-a");
        self.quota.fetch_add(1, SeqCst);
        self.refusal.lock().await.take().map_or(Ok(()), Err)
    }
    async fn get_authoring_state(&self, _: &str, project: &str) -> ServiceResult<Value> {
        assert_eq!(project, PROJECT);
        self.reads.fetch_add(1, SeqCst);
        if self.fail_read.load(SeqCst) {
            return Err(ServiceError::new(
                "private diagnostic",
                500,
                "INTERNAL_ERROR",
            ));
        }
        let h = self.head.lock().await.clone();
        Ok(json!({"head":h,"published_version":null,"history":[h]}))
    }
    async fn get_authoring_history_summaries(
        &self,
        _: &str,
        principal_id: &str,
        project: &str,
    ) -> ServiceResult<Value> {
        assert_eq!(project, PROJECT);
        self.history_principals
            .lock()
            .await
            .push(principal_id.to_owned());
        if self.fail_read.load(SeqCst) {
            return Err(ServiceError::new(
                "private diagnostic",
                500,
                "INTERNAL_ERROR",
            ));
        }
        let h = self.head.lock().await.clone();
        Ok(json!({"published_version":null,"history":[h]}))
    }
    async fn get_version(&self, _: &str, id: &str) -> ServiceResult<Version> {
        let project = match id {
            "project-a-v1" | "old-version" => PROJECT,
            "project-b-v1" => "project-b",
            _ => return Err(ServiceError::not_found("Version", id)),
        };
        Ok(Version {
            id: id.into(),
            project_id: project.into(),
            version_number: 1,
            checksum: BASE.into(),
            is_active: true,
            created_at: now(),
        })
    }
    async fn save_agent_proposal(&self, proposal: Proposal) -> ServiceResult<Proposal> {
        if self.fail_save.load(SeqCst) {
            return Err(ServiceError::idempotency_conflict("private diagnostic"));
        }
        self.saved.lock().await.push(proposal.clone());
        if let Some(race) = &self.race {
            race.wait().await;
        }
        Ok(proposal)
    }
    async fn apply_authoring_operations_to_draft(
        &self,
        tenant: &str,
        project: &str,
        req: ApplyRequest,
    ) -> ServiceResult<Version> {
        let mut head = self.head.lock().await;
        if self.fail_apply.load(SeqCst)
            || head["checksum"] != req.base_checksum
            || head["version_number"].as_i64() != Some(req.base_version)
        {
            return Err(ServiceError::idempotency_conflict("private diagnostic"));
        }
        let saved = self.saved.lock().await;
        let proposal = saved
            .iter()
            .find(|p| p.proposal_id == req.applied_proposal_id)
            .unwrap();
        assert_eq!(proposal.tenant_id, tenant);
        assert_eq!(proposal.project_id, project);
        let candidate = &proposal.candidate;
        let version = Version {
            id: format!("{project}-v2"),
            project_id: project.into(),
            version_number: req.base_version + 1,
            checksum: candidate.checksum.clone(),
            is_active: true,
            created_at: now(),
        };
        *head = json!({
            "id": version.id, "version_number": version.version_number, "checksum": version.checksum,
            "semantic": candidate.semantic.to_value(), "presentation": candidate.presentation,
            "interaction": candidate.interaction, "created_by": req.principal_id, "message": req.message
        });
        self.applied.lock().await.push(req);
        Ok(version)
    }
    async fn get_authoring_history_context(
        &self,
        _: &str,
        _: &str,
        anchor_id: Option<&str>,
        anchor_number: Option<i64>,
    ) -> ServiceResult<Value> {
        assert!(anchor_id.is_none() || anchor_id == Some("v80"));
        assert!(anchor_number.is_none() || anchor_number == Some(80));
        Ok(json!({"anchor":{"id":"v80","version_number":80},"published_version":1}))
    }
    async fn list_authoring_version_metadata(
        &self,
        _: &str,
        _: &str,
        anchor: i64,
        before: Option<i64>,
        limit: usize,
    ) -> ServiceResult<Vec<Value>> {
        let size = self.history_size.load(SeqCst);
        Ok((1..before.unwrap_or(anchor + 1))
            .rev()
            .take(limit + 1)
            .map(|n| json!({"id":format!("v{n}"),"version_number":n,"message":"界".repeat(size)}))
            .collect())
    }
    async fn get_authoring_version_detail(
        &self,
        _: &str,
        _: &str,
        id: &str,
    ) -> ServiceResult<Value> {
        if id == "corrupt" {
            return Err(ServiceError::idempotency_conflict("private diagnostic"));
        }
        if id == "secured" {
            let action = json!({"kind":"bookmark","parameters":{"active_filters":[{"values":["Sentinel"]}]}});
            return Ok(
                json!({"id":id,"semantic":{"rls_intents":[{"name":"r"}]},"interaction":{"pages":[{"navigations":[action]}]}}),
            );
        }
        Ok(json!({"id":id,"message":"界".repeat(self.history_size.load(SeqCst))}))
    }
}

async fn failure(session: &McpSession, name: &str, args: Value, code: &str) -> ServiceError {
    let error = session.call(PROJECT, name, args).await.unwrap_err();
    assert_eq!(error.code, code);
    assert!(!error.message.contains("private diagnostic"));
    error
}
