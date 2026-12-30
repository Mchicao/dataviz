mod authoring;
mod dashboard;
pub(crate) mod snapshots;

use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_catalog as catalog;
use dataviz_service_core::{ServiceResult, SharedObjects};
use dataviz_service_http::{AppState, JwtVerifier, ReadinessCheck, Uploads};
use dataviz_service_insight as insight;
use dataviz_service_sources as sources;
use serde_json::Value;

use crate::adapters::{
    AdvancedAnalyticsAdapter, AnalysisServiceAdapter, AuthorizationAdapter, BookmarkServiceAdapter,
    CatalogCredentialsPortAdapter, ConnectorCredentialServiceAdapter,
    EnterpriseKnowledgeServiceAdapter, ExternalSourcesAdapter, KnowledgeReadServiceAdapter,
    MotionWorkerAdapter, NativeAnalysisAgentAdapter, PostgresSourceDirectoryAdapter,
    PostgresStoreAdapter, ProposalRepositoryAdapter, RefreshScheduleDirectoryAdapter,
    RuntimeAuthoringStoreAdapter, SourceNetwork, TabularRefreshServiceAdapter, TabularStoreAdapter,
    WorkspaceServiceAdapter,
};
use crate::managed_sources;
use crate::runtime::Runtime;
use crate::settings::ServiceSettings;

struct ObjectReadiness(SharedObjects);

pub fn attach_analysis(
    services: &mut dataviz_service_authoring::Services,
    analysis: Arc<insight::AnalysisService>,
) {
    services.analysis = Some(Arc::new(dashboard::Analysis(analysis)));
    services.dashboard_bridge = Some(Arc::new(dashboard::Bridge));
}

#[async_trait]
impl ReadinessCheck for ObjectReadiness {
    async fn check(&self) -> ServiceResult<bool> {
        Ok(self.0.ready().await)
    }
}

pub async fn build(
    settings: &ServiceSettings,
    runtime: Arc<Runtime>,
    objects: SharedObjects,
) -> Result<AppState, String> {
    let directory = managed_sources::directory_from_environment()?;
    build_with_sources(settings, runtime, objects, directory).await
}

pub async fn build_with_sources(
    settings: &ServiceSettings,
    runtime: Arc<Runtime>,
    objects: SharedObjects,
    directory: Option<Arc<sources::PostgresSourceDirectory>>,
) -> Result<AppState, String> {
    let verifier = JwtVerifier::new(
        Value::Object(settings.jwks_by_issuer.clone()),
        settings.audiences.clone(),
    )
    .map_err(|e| e.message)?;
    let mut app = AppState::new(
        runtime.clone(),
        Arc::new(verifier),
        settings.cors_origins.clone(),
        settings.allowed_hosts.clone(),
    )
    .map_err(|e| e.message)?;
    app.worker_tenants = settings.worker_tenants.clone();
    app.readiness_checks
        .push(Arc::new(ObjectReadiness(objects.clone())));
    app.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: crate::runtime::staging_directory()?.join("uploads"),
    });
    app.planner = Some(runtime.clone());
    app.history = Some(runtime.clone());
    app.publication = Some(runtime.clone());
    app.advanced = Some(Arc::new(AdvancedAnalyticsAdapter::new()));

    let authorization = Arc::new(AuthorizationAdapter::new(
        app.authorization.clone(),
        runtime.clone(),
    ));
    let store = Arc::new(PostgresStoreAdapter::new(runtime.store.clone()));
    app.proposals = Some(Arc::new(ProposalRepositoryAdapter::new(
        store.clone(),
        store.clone(),
    )));
    let db = runtime.store.database();
    let workspaces = catalog::WorkspaceService::new(
        Arc::new(catalog::PostgresWorkspaceRepository::new(db.clone())),
        authorization.clone(),
    )
    .with_accept_url_base(settings.workspace_accept_url.clone())
    .map_err(|e| e.message)?;
    app.workspaces = Some(Arc::new(WorkspaceServiceAdapter::new(Arc::new(workspaces))));
    let bookmarks = catalog::BookmarkService::new(Arc::new(
        catalog::PostgresBookmarkRepository::new(db.clone()),
    ));
    app.bookmarks = Some(Arc::new(BookmarkServiceAdapter::new(Arc::new(bookmarks))));

    let cipher = catalog::CredentialCipher::from_environment().map_err(|e| e.message)?;
    let credentials = cipher.clone().map(|cipher| {
        let service = Arc::new(catalog::ConnectorCredentialService::new(
            Arc::new(catalog::PostgresConnectorCredentialStore::new(db.clone())),
            Some(cipher),
        ));
        app.credentials = Some(Arc::new(ConnectorCredentialServiceAdapter::new(
            service.clone(),
        )));
        Arc::new(CatalogCredentialsPortAdapter::new(service))
            as Arc<dyn insight::ConnectorCredentialsPort>
    });
    let intelligence = insight::build_intelligence(insight::IntelligenceBuildConfig {
        db: db.clone(),
        store: Arc::new(RuntimeAuthoringStoreAdapter::new(runtime.clone())),
        authorization: authorization.clone(),
        object_store: objects.clone(),
        credentials,
        provider: None,
        adapter_factory: None,
        round_trip_verifier: Some(Arc::new(dashboard::PlanRoundTripVerifier)),
    })
    .map_err(|e| e.message)?;
    let tools = authoring::Tools::new(&app, runtime.clone(), intelligence.analysis.clone());
    let provider = insight::ZaiSettings::from_env().map_err(|e| e.message)?;
    if !provider.api_key.is_empty() {
        let agent = tools
            .native_agent(&intelligence, provider)
            .map_err(|e| e.message)?;
        app.analysis_agent = Some(Arc::new(NativeAnalysisAgentAdapter::new(Arc::new(agent))));
    }
    app.mcp = Some(Arc::new(tools));
    app.knowledge = Some(Arc::new(KnowledgeReadServiceAdapter::new(
        intelligence.knowledge,
    )));
    app.enterprise_knowledge = Some(Arc::new(EnterpriseKnowledgeServiceAdapter::new(
        intelligence.enterprise,
    )));
    let scheduler = insight::PostgresRefreshScheduler::new(
        db.clone(),
        authorization.clone(),
        intelligence.knowledge_repository,
    );
    app.refresh = Some(Arc::new(RefreshScheduleDirectoryAdapter::new(Arc::new(
        scheduler,
    ))));
    if let Some(motion) = &settings.motion {
        let worker = MotionWorkerAdapter::new(
            motion.root.clone(),
            motion.font_file.clone(),
            motion.font_family.clone(),
            Some(motion.cargo_lock.clone()),
            intelligence.analysis.clone(),
        )
        .await
        .map_err(|e| e.message)?;
        app.motion_worker = Some(Arc::new(worker));
    }
    app.analysis = Some(Arc::new(AnalysisServiceAdapter::new(intelligence.analysis)));

    let managed = managed_sources::managed_service(&runtime, store.clone(), objects);
    app.external_sources = Some(Arc::new(ExternalSourcesAdapter::new(
        runtime.store.clone(),
        cipher,
        managed.clone(),
        SourceNetwork::from_environment(),
    )));
    let mut tabular = TabularStoreAdapter::new(managed.clone()).with_database(db.clone());
    if let Some(directory) = directory {
        tabular = tabular.with_postgres_directory(directory.clone());
        let refresh = managed_sources::refresh_service(
            &runtime,
            managed,
            directory.clone(),
            authorization,
            store,
        );
        app.postgres_sources = Some(Arc::new(PostgresSourceDirectoryAdapter::new(directory)));
        app.tabular_refresh = Some(Arc::new(TabularRefreshServiceAdapter::new(refresh)));
    }
    app.tabular_store = Some(Arc::new(tabular));
    Ok(app)
}
