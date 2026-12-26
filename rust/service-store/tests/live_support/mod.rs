use chrono::Utc;
use dataviz_semantic_authoring::{InteractionOperation, Operation, PresentationOperation};
use dataviz_service_core::{Project, ServiceError, Tenant, Version};
use dataviz_service_store::{
    ApprovalRecord, AuthoringRequest, CanonicalIr, IrSnapshot, JobRequest, PostgresStore, Proposal,
    ProposalOrigin, PublicationCandidate, PublicationKind, PublicationRecord, StoreOptions,
    publication_diff_sha256,
};
use serde_json::{Map, json};
use uuid::Uuid;

pub const EDITOR: &str = "human:author";

pub struct Seed {
    pub store: PostgresStore,
    pub tenant: String,
    pub project: String,
    pub version: String,
    pub checksum: String,
}

pub fn run_id() -> String {
    Uuid::new_v4().simple().to_string()[..10].to_owned()
}

pub async fn open_store() -> PostgresStore {
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").expect("DATAVIZ_TEST_DATABASE_URL");
    let store = PostgresStore::new(&dsn, StoreOptions::default())
        .await
        .expect("store");
    store.migrate().await.expect("migrations");
    store
}

pub const DOCUMENT_NAME: &str = "Ventas México 2026";

pub fn canonical(title: &str) -> IrSnapshot {
    CanonicalIr::parse(
        &json!({
            "schema_version": "2.0.0",
            "name": "Authoring Test",
            "entities": [
                {"name": "Sales", "fields": [{"name": "Amount", "data_type": "decimal"}]},
            ],
        }),
        &json!({
            "schema_version": "1.0.0",
            "doc_id": DOCUMENT_NAME,
            "title": title,
            "pages": [{"page_id": "page-1", "name": "Overview"}],
        }),
        &json!({
            "schema_version": "1.1.0",
            "doc_id": DOCUMENT_NAME,
            "pages": [{"page_id": "page-1"}],
        }),
    )
    .expect("canonical documents")
    .snapshot()
    .expect("canonical snapshot")
}

pub async fn insert_version(
    store: &PostgresStore,
    (tenant, project, version): (&str, &str, &str),
    number: i64,
    snapshot: &IrSnapshot,
) {
    let transaction = store.transaction(tenant).await.unwrap();
    transaction
        .execute(
            "INSERT INTO versions(
                 tenant_id, project_id, id, version_number, checksum, is_active,
                 semantic_model, presentation_ir, interaction_ir, created_at
             ) VALUES ($1,$2,$3,$4::bigint,$5,true,$6,$7,$8,now())",
            &[
                &tenant,
                &project,
                &version,
                &number,
                &snapshot.checksum,
                &snapshot.payload["semantic"],
                &snapshot.payload["presentation"],
                &snapshot.payload["interaction"],
            ],
        )
        .await
        .unwrap();
    transaction.commit().await.unwrap();
}

pub async fn seed_project(store: &PostgresStore) -> (String, String) {
    let run = run_id();
    let (tenant, project) = (format!("store_t_{run}"), format!("store_p_{run}"));
    store
        .create_tenant(Tenant {
            id: tenant.clone(),
            name: "Store tenant".to_owned(),
            status: "active".to_owned(),
            created_at: Utc::now(),
            quotas: Map::new(),
        })
        .await
        .unwrap();
    store
        .create_project(Project {
            id: project.clone(),
            tenant_id: tenant.clone(),
            name: "Store project".to_owned(),
            description: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    (tenant, project)
}

pub async fn seed() -> Seed {
    let store = open_store().await;
    let (tenant, project) = seed_project(&store).await;
    let version = format!("{project}-v1");
    let snapshot = canonical("v1");
    insert_version(&store, (&tenant, &project, &version), 1, &snapshot).await;
    Seed {
        store,
        tenant,
        project,
        version,
        checksum: snapshot.checksum,
    }
}

impl Seed {
    pub async fn grant_editor(&self, principal: &str) {
        self.store
            .upsert_role_assignment(&self.tenant, principal, "project", &self.project, "editor")
            .await
            .unwrap();
    }

    pub async fn grant(&self, principal: &str, permission: &str) {
        self.store
            .upsert_permission_assignment(
                &self.tenant,
                principal,
                "project",
                &self.project,
                permission,
            )
            .await
            .unwrap();
    }

    pub fn request(&self, key: &str, semantic_ops: Vec<Operation>) -> AuthoringRequest {
        AuthoringRequest {
            principal_id: EDITOR.to_owned(),
            idempotency_key: key.to_owned(),
            base_version: 1,
            base_checksum: self.checksum.clone(),
            semantic_ops,
            presentation_ops: vec![],
            interaction_ops: vec![],
            message: String::new(),
            can_manage_rls: false,
            applied_proposal_id: None,
        }
    }

    pub async fn apply(&self, request: &AuthoringRequest) -> Result<Version, ServiceError> {
        self.store
            .apply_authoring_operations_to_draft(&self.tenant, &self.project, request)
            .await
    }

    pub fn proposal(&self, author: &str) -> Proposal {
        let region = json!({
            "kind": "add",
            "target": "parameter",
            "name": "Region",
            "payload": {"name": "Region", "data_type": "string"},
        });
        let base = canonical("v1").ir;
        let operations = vec![Operation::parse(&region).unwrap()];
        let candidate =
            dataviz_service_store::materialize_authoring_candidate(&base, &operations, &[], &[])
                .unwrap();
        Proposal {
            proposal_id: Uuid::new_v4().simple().to_string(),
            doc_id: DOCUMENT_NAME.to_owned(),
            tenant_id: self.tenant.clone(),
            project_id: self.project.clone(),
            base_version: 1,
            base_checksum: self.checksum.clone(),
            head_checksum: self.checksum.clone(),
            message: "add Region parameter".to_owned(),
            author: author.to_owned(),
            origin: ProposalOrigin::ExternalAgent,
            status: "pending".to_owned(),
            created_at: Utc::now().to_rfc3339(),
            semantic_ops: operations,
            presentation_ops: Vec::<PresentationOperation>::new(),
            interaction_ops: Vec::<InteractionOperation>::new(),
            candidate: Some(candidate),
        }
    }

    pub async fn approve(
        &self,
        proposal: &Proposal,
        approver: &str,
    ) -> Result<Version, ServiceError> {
        self.store
            .approve_agent_proposal_to_draft(
                &self.tenant,
                &proposal.proposal_id,
                approver,
                false,
                false,
            )
            .await
    }

    pub async fn candidate(&self, target: i64, kind: PublicationKind) -> PublicationCandidate {
        let current = self
            .store
            .get_published_version(&self.tenant, &self.project)
            .await
            .unwrap();
        let snapshot = self
            .store
            .resolve_publication_snapshot(
                &self.tenant,
                &self.tenant,
                Some(&self.project),
                target,
                current,
            )
            .await
            .unwrap();
        self.store
            .save_publication_candidate(PublicationCandidate {
                id: Uuid::new_v4().to_string(),
                tenant_id: self.tenant.clone(),
                organization_id: self.tenant.clone(),
                project_id: self.project.clone(),
                target_version: target,
                expected_published_version: current,
                kind,
                target_checksum: snapshot.checksum,
                diff_sha256: publication_diff_sha256(&snapshot.diff_payload).unwrap(),
                requested_by: "requester".to_owned(),
                requested_at: Utc::now(),
            })
            .await
            .unwrap()
    }

    pub async fn approval(
        &self,
        candidate: &PublicationCandidate,
        approver: &str,
    ) -> Result<ApprovalRecord, ServiceError> {
        self.store
            .save_publication_approval(&ApprovalRecord {
                id: Uuid::new_v4().to_string(),
                candidate_id: candidate.id.clone(),
                tenant_id: candidate.tenant_id.clone(),
                organization_id: candidate.organization_id.clone(),
                project_id: candidate.project_id.clone(),
                target_version: candidate.target_version,
                kind: candidate.kind,
                target_checksum: candidate.target_checksum.clone(),
                diff_sha256: candidate.diff_sha256.clone(),
                approved_by: approver.to_owned(),
                approved_at: Utc::now(),
            })
            .await
    }

    pub async fn activate(
        &self,
        candidate: &PublicationCandidate,
        approval: &ApprovalRecord,
    ) -> Result<PublicationRecord, ServiceError> {
        self.store
            .activate_publication(&self.tenant, &candidate.id, &approval.id, "approver")
            .await
    }

    pub fn job(&self, key: &str, version: &str) -> JobRequest {
        JobRequest {
            tenant_id: self.tenant.clone(),
            job_id: format!("job-{}", Uuid::new_v4().simple()),
            project_id: self.project.clone(),
            version_id: version.to_owned(),
            job_type: "TABLEAU_TO_PBIP".to_owned(),
            input_payload: Map::from_iter([("source_artifact".to_owned(), json!("demo.twbx"))]),
            idempotency_key: key.to_owned(),
            max_attempts: 3,
        }
    }
}

pub fn metric(name: &str) -> Operation {
    Operation::parse(&json!({
        "kind": "add",
        "target": "metric",
        "name": name,
        "payload": {
            "name": name,
            "entity": "Sales",
            "data_type": "decimal",
            "expression": {
                "kind": "agg",
                "name": "sum",
                "children": [{"kind": "field_ref", "entity": "Sales", "name": "Amount"}],
            },
        },
    }))
    .unwrap()
}

pub fn policy() -> Operation {
    Operation::parse(&json!({
        "kind": "add",
        "target": "rls_intent",
        "name": "SalesPolicy",
        "payload": {
            "name": "SalesPolicy",
            "entity": "Sales",
            "expression": {"kind": "literal", "value": true, "data_type": "boolean"},
        },
    }))
    .unwrap()
}

#[track_caller]
pub fn assert_conflict<T>(result: Result<T, ServiceError>, expected: &str) {
    match result {
        Ok(_) => panic!("expected a conflict containing {expected:?}"),
        Err(error) => {
            assert_eq!(error.status, 409, "{}", error.message);
            assert!(error.message.contains(expected), "{}", error.message);
        }
    }
}
