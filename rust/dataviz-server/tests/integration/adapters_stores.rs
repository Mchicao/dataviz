use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_server::adapters::{
    CatalogCredentialsPortAdapter, EnterpriseRefreshJobHandler, StoreVersionRuntimeAdapter,
};
use dataviz_service_catalog::{
    CONNECTOR_BINDING_STALE, ConnectorCredentialSecret, ConnectorCredentialService,
    CredentialCipher, InMemoryDurableBindingRecords,
};
use dataviz_service_core::{Database, Job, JobStatus, ServiceResult};
use dataviz_service_insight::{
    AuthorizationPort, ConnectorCredentialsPort, ConnectorResolver, EnterpriseConnectorPort,
    EnterpriseRefreshHandler, PostgresDocumentRepository, PostgresRefreshScheduler,
    PrincipalResolver, ProjectVersionAuthority, ResourceRef, VersionRecord,
};
use dataviz_service_migration::errors::JobFailure;
use dataviz_service_migration::worker::{CheckpointWriter, JobHandler};
use dataviz_service_sources::{PhysicalField, PhysicalType, VersionRuntimeAdapter};
use serde_json::{Map, Value, json};

#[tokio::test]
async fn catalog_credentials_port_enforces_generation_and_invalidation() {
    let mut keys = BTreeMap::new();
    keys.insert("primary".to_owned(), vec![3u8; 32]);
    let cipher = CredentialCipher::new(keys, "primary").unwrap();
    let records = Arc::new(InMemoryDurableBindingRecords::new());
    let service = Arc::new(ConnectorCredentialService::new(records, Some(cipher)));
    let secret = ConnectorCredentialSecret::validate(&json!({
        "base_url": "https://jira.example.com",
        "allowed_principals": ["alice"],
        "scope": "DV",
        "ttl_seconds": 300,
        "auth_kind": "token_ref",
        "token": "top-secret-token"
    }))
    .unwrap();
    service
        .save("tenant-a", "alice", "proj-1", "jira", &secret)
        .await
        .unwrap();

    let port = CatalogCredentialsPortAdapter::new(service);
    assert_eq!(
        port.binding_generation("tenant-a", "proj-1", "jira")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        port.allowed_principals("tenant-a", "proj-1", "jira")
            .await
            .unwrap(),
        Some(vec!["alice".to_owned()])
    );
    assert_eq!(
        port.disallowed_sources_for_reader("tenant-a", "proj-1", "bob")
            .await
            .unwrap(),
        vec!["jira".to_owned()]
    );
    port.validate_commit("tenant-a", "proj-1", "jira", 1, &[vec!["alice".to_owned()]])
        .await
        .unwrap();

    port.invalidate_binding("tenant-a", "proj-1", "jira")
        .await
        .unwrap();
    let err = port
        .validate_commit("tenant-a", "proj-1", "jira", 1, &[vec!["alice".to_owned()]])
        .await
        .unwrap_err();
    assert_eq!(err.code, CONNECTOR_BINDING_STALE);
}

#[test]
fn version_runtime_adapter_adds_entity_and_rejects_float64() {
    let adapter = StoreVersionRuntimeAdapter::new();
    let semantic = json!({
        "schema_version": "2.0.0",
        "name": "Sales",
        "entities": [],
        "relationships": [],
        "metrics": [],
        "parameters": [],
        "filters": [],
        "rls_intents": [],
        "description": ""
    });
    let theme = json!({
        "font_family": "Segoe UI, sans-serif",
        "font_size_pt": 10.0,
        "primary_color": "#111827",
        "background_color": "#FFFFFF",
        "card_background_color": "#FFFFFF",
        "text_color": "#1F2937",
        "color_palette": ["#2563EB"],
        "border_color": "#E5E7EB",
        "border_width_px": 0.0,
        "border_radius_px": 0.0,
        "shadow_enabled": false
    });
    let presentation = json!({
        "schema_version": "1.0.0",
        "doc_id": "proj-1",
        "title": "",
        "theme": theme,
        "pages": [{
            "page_id": "page-1",
            "name": "Page 1",
            "display_name": "",
            "is_hidden": false,
            "width": 1280.0,
            "height": 720.0,
            "theme": theme,
            "accessibility": {
                "alt_text": "",
                "aria_label": "",
                "tab_index": 0,
                "screen_reader_summary": "",
                "high_contrast_aware": true
            },
            "visuals": [],
            "properties": {}
        }],
        "metadata": {}
    });
    let interaction = json!({
        "schema_version": "1.1.0",
        "doc_id": "proj-1",
        "global_filters": [],
        "pages": [{
            "page_id": "page-1",
            "selections": [],
            "filters": [],
            "cross_filters": [],
            "drills": [],
            "tooltips": [],
            "navigations": []
        }],
        "metadata": {}
    });

    let derived = adapter
        .put_entity_and_plan(
            &semantic,
            &presentation,
            &interaction,
            None,
            "orders",
            &[PhysicalField::new("amount", PhysicalType::Int64, false)],
        )
        .unwrap();
    assert_eq!(
        adapter.entity_names(&derived.semantic_model).unwrap(),
        vec!["orders".to_owned()]
    );
    assert_eq!(
        adapter
            .publication_version_checksum(
                &derived.semantic_model,
                &derived.presentation_ir,
                &derived.interaction_ir
            )
            .unwrap(),
        derived.checksum
    );
    let retyped = adapter
        .put_entity_and_plan(
            &derived.semantic_model,
            &derived.presentation_ir,
            &derived.interaction_ir,
            Some(&derived.render_plan),
            "orders",
            &[PhysicalField::decimal("amount", true, 12, 2)],
        )
        .unwrap();
    let field = &retyped.semantic_model["entities"][0]["fields"][0];
    assert_eq!(field["data_type"], "decimal");
    assert_eq!(field["nullable"], true);
    assert_ne!(retyped.checksum, derived.checksum);

    let err = adapter
        .put_entity_and_plan(
            &semantic,
            &presentation,
            &interaction,
            None,
            "bad",
            &[PhysicalField::new("ratio", PhysicalType::Float64, true)],
        )
        .unwrap_err();
    assert_eq!(err.status, 400);
}

struct DenyAuth;

#[async_trait]
impl AuthorizationPort for DenyAuth {
    async fn authorize(
        &self,
        _principal: &dataviz_service_core::Principal,
        _permission: dataviz_service_core::Permission,
        _resource: &ResourceRef,
    ) -> ServiceResult<()> {
        Err(dataviz_service_core::ServiceError::access_denied())
    }

    async fn authorization_grants(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
        _organization_id: &str,
        _project_id: Option<&str>,
        _version_id: Option<&str>,
    ) -> ServiceResult<(
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    )> {
        Ok((Default::default(), Default::default()))
    }
}

struct DenyVersions;

#[async_trait]
impl ProjectVersionAuthority for DenyVersions {
    async fn get_version(
        &self,
        _tenant_id: &str,
        _version_id: &str,
    ) -> ServiceResult<VersionRecord> {
        Err(dataviz_service_core::ServiceError::access_denied())
    }
}

struct RevokedPrincipals;

#[async_trait]
impl PrincipalResolver for RevokedPrincipals {
    async fn resolve(
        &self,
        _tenant_id: &str,
        _principal_id: &str,
    ) -> ServiceResult<dataviz_service_core::Principal> {
        Err(dataviz_service_core::ServiceError::new(
            "The refresh identity no longer exists.",
            403,
            "REFRESH_IDENTITY_REVOKED",
        ))
    }
}

struct UnresolvedConnectors;

#[async_trait]
impl ConnectorResolver for UnresolvedConnectors {
    async fn resolve(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _source_id: &str,
    ) -> ServiceResult<Arc<dyn EnterpriseConnectorPort>> {
        Err(dataviz_service_core::ServiceError::new(
            "Enterprise source credentials are not resolvable yet.",
            409,
            "REFRESH_CONNECTOR_UNRESOLVED",
        ))
    }
}

struct LeaseLostCheckpoint;

#[async_trait]
impl CheckpointWriter for LeaseLostCheckpoint {
    async fn checkpoint(&self, _payload: Value) -> Result<(), JobFailure> {
        Err(JobFailure::LeaseLost("Job lease was lost"))
    }
}

#[tokio::test]
async fn enterprise_refresh_job_handler_rejects_invalid_payload_without_database() {
    let db = Database::new("postgres://127.0.0.1:5432/nonexistent?sslmode=disable", 1).unwrap();
    let auth: Arc<dyn AuthorizationPort> = Arc::new(DenyAuth);
    let versions: Arc<dyn ProjectVersionAuthority> = Arc::new(DenyVersions);
    let scheduler = PostgresRefreshScheduler::new(db.clone(), Arc::clone(&auth), versions);
    let documents = PostgresDocumentRepository::new(db, None);
    let inner = Arc::new(EnterpriseRefreshHandler::new(
        scheduler,
        documents,
        auth,
        Arc::new(RevokedPrincipals),
        Arc::new(UnresolvedConnectors),
    ));
    let handler = EnterpriseRefreshJobHandler::new(inner);
    let job = Job {
        id: "job-1".to_owned(),
        tenant_id: "tenant-a".to_owned(),
        project_id: "proj-1".to_owned(),
        version_id: "ver-1".to_owned(),
        job_type: "ENTERPRISE_REFRESH".to_owned(),
        status: JobStatus::Running,
        idempotency_key: "idem-1".to_owned(),
        created_at: chrono::Utc::now(),
        started_at: None,
        completed_at: None,
        error_code: None,
        error_message: None,
    };
    let outcome = handler
        .handle(&job, &Map::new(), &LeaseLostCheckpoint, None)
        .await;
    match outcome {
        Err(JobFailure::Service(err)) => {
            assert_eq!(err.status, 400);
        }
        _ => panic!("expected invalid payload error"),
    }
}
