use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{Database, Principal, ServiceError, ServiceResult, SharedObjects};
use serde_json::{Value, json};

use crate::agent_tools::analysis_agent::{
    AnalysisDecision, AnalysisProvider, KnowledgeContextPort, NativeAnalysisAgent,
};
use crate::agent_tools::dashboard_bridge::{
    AuthoringAdapterFactory, DashboardProposalBridge, RoundTripVerifier,
};
use crate::analysis::contracts::analysis_checksum;
use crate::analysis::freshness::{ArtifactSourceObservations, SourceObservation};
use crate::analysis::repository::ArtifactAnalysisRepository;
use crate::analysis::service::{AnalysisService, SourceObserver};
use crate::common::{AuthoringStore, AuthorizationPort, ConnectorCredentialsPort, ResourceRef};
use crate::knowledge::documents::EnterpriseKnowledgeService;
use crate::knowledge::postgres_documents::PostgresDocumentRepository;
use crate::knowledge::postgres_registry::PostgresKnowledgeRegistry;
use crate::knowledge::read::KnowledgeReadService;

#[async_trait]
impl SourceObserver for ArtifactSourceObservations {
    async fn observe(
        &self,
        principal: &Principal,
        project_id: &str,
        version_id: &str,
        datasource: &str,
    ) -> ServiceResult<Option<SourceObservation>> {
        self.read(principal, project_id, version_id, datasource)
            .await
    }
}

pub struct GovernedMetricContextPort {
    knowledge: Arc<KnowledgeReadService>,
}

impl GovernedMetricContextPort {
    pub fn new(knowledge: Arc<KnowledgeReadService>) -> Self {
        Self { knowledge }
    }
}

#[async_trait]
impl KnowledgeContextPort for GovernedMetricContextPort {
    async fn read_context(
        &self,
        principal: &Principal,
        project_id: &str,
        decision: &AnalysisDecision,
    ) -> ServiceResult<Value> {
        let metric_id = decision
            .metric_id
            .as_deref()
            .ok_or_else(|| ServiceError::bad_request("metric_id is required."))?;
        let resource = ResourceRef::project(&principal.tenant_id, project_id);
        let envelope = self
            .knowledge
            .get_metric(principal, &resource, metric_id, Some(project_id))
            .await?;
        let mut payload = serde_json::to_value(envelope).map_err(ServiceError::internal)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("as_of");
        }
        let digest = analysis_checksum(&payload)?;
        Ok(json!({
            "kind": "governed_metric",
            "metric_id": metric_id,
            "reference": format!("metric:{digest}"),
            "payload": payload,
        }))
    }

    async fn validate_context(
        &self,
        principal: &Principal,
        project_id: &str,
        context: &Value,
    ) -> ServiceResult<()> {
        let metric_id = context
            .get("metric_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("metric_id is missing."))?;
        let decision = AnalysisDecision {
            action: "knowledge".to_owned(),
            query: None,
            metric_id: Some(metric_id.to_owned()),
            search: None,
            answer: None,
            citations: Vec::new(),
            snapshot_id: None,
            title: None,
        };
        let current = self.read_context(principal, project_id, &decision).await?;
        if current.get("reference") != context.get("reference") {
            return Err(ServiceError::bad_request(
                "La métrica gobernada cambió durante el análisis.",
            ));
        }
        Ok(())
    }
}

pub struct IntelligenceServices {
    pub authorization: Arc<dyn AuthorizationPort>,
    pub analysis: Arc<AnalysisService>,
    pub knowledge: Arc<KnowledgeReadService>,
    pub knowledge_repository: Arc<PostgresKnowledgeRegistry>,
    pub enterprise: Arc<EnterpriseKnowledgeService>,
    pub metric_context: Arc<GovernedMetricContextPort>,
    pub agent: Option<Arc<NativeAnalysisAgent>>,
    pub credentials: Option<Arc<dyn ConnectorCredentialsPort>>,
}

pub struct IntelligenceBuildConfig {
    pub db: Database,
    pub store: Arc<dyn AuthoringStore>,
    pub authorization: Arc<dyn AuthorizationPort>,
    pub object_store: SharedObjects,
    pub credentials: Option<Arc<dyn ConnectorCredentialsPort>>,
    pub provider: Option<Arc<dyn AnalysisProvider>>,
    pub adapter_factory: Option<Arc<dyn AuthoringAdapterFactory>>,
    pub round_trip_verifier: Option<Arc<dyn RoundTripVerifier>>,
}

pub fn build_intelligence(config: IntelligenceBuildConfig) -> ServiceResult<IntelligenceServices> {
    let IntelligenceBuildConfig {
        db,
        store,
        authorization,
        object_store,
        credentials,
        provider,
        adapter_factory,
        round_trip_verifier,
    } = config;
    let registry = Arc::new(PostgresKnowledgeRegistry::new(db.clone()));
    let observations = ArtifactSourceObservations::new(Arc::clone(&object_store));
    let repository = Arc::new(ArtifactAnalysisRepository::new(object_store));
    let analysis = Arc::new(AnalysisService::new(
        Arc::clone(&authorization),
        store,
        None,
        300,
        Some(repository),
        Some(Arc::new(observations)),
    )?);
    let knowledge = Arc::new(KnowledgeReadService::new(
        Arc::clone(&authorization),
        Arc::clone(&registry) as Arc<dyn crate::knowledge::read::KnowledgeReadRepository>,
        Some(Arc::clone(&registry) as Arc<dyn crate::common::ProjectVersionAuthority>),
    ));
    let doc_repo = Arc::new(PostgresDocumentRepository::new(db, credentials.clone()));
    let enterprise = Arc::new(EnterpriseKnowledgeService::new(
        Arc::clone(&authorization),
        doc_repo,
    ));
    let metric_context = Arc::new(GovernedMetricContextPort::new(Arc::clone(&knowledge)));
    let agent = match provider {
        Some(prov) => {
            let proposer = adapter_factory.map(|factory| {
                Arc::new(DashboardProposalBridge::new(factory, round_trip_verifier))
                    as Arc<dyn crate::agent_tools::dashboard_bridge::DashboardProposer>
            });
            Some(Arc::new(NativeAnalysisAgent::new(
                Arc::clone(&analysis),
                prov,
                Some(Arc::clone(&metric_context) as Arc<dyn KnowledgeContextPort>),
                Some(Arc::clone(&enterprise)),
                proposer,
                6,
            )?))
        }
        None => None,
    };
    Ok(IntelligenceServices {
        authorization,
        analysis,
        knowledge,
        knowledge_repository: registry,
        enterprise,
        metric_context,
        agent,
        credentials,
    })
}
