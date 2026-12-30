use std::sync::Arc;

use async_trait::async_trait;
use dataviz_semantic_authoring::SemanticModel;
use dataviz_service_authoring as mcp;
use dataviz_service_core::{Permission, Principal, ServiceError, ServiceResult, Version};
use dataviz_service_http as http;
use dataviz_service_insight as insight;
use dataviz_service_store as store;
use serde_json::Value;

use super::dashboard;
use crate::runtime::Runtime;

pub(super) struct Tools(mcp::DataVizMcpAdapter);

impl Tools {
    pub(super) fn new(
        app: &http::AppState,
        runtime: Arc<Runtime>,
        analysis: Arc<insight::AnalysisService>,
    ) -> Self {
        let mut services = mcp::Services::new(
            runtime,
            Arc::new(Authorization(app.authorization.clone())),
            Arc::new(Registry(app.connectors.clone())),
        );
        super::attach_analysis(&mut services, analysis);
        Self(mcp::DataVizMcpAdapter::new(services).with_quota_charged())
    }

    pub(super) fn native_agent(
        &self,
        services: &insight::IntelligenceServices,
        settings: insight::ZaiSettings,
    ) -> ServiceResult<insight::NativeAnalysisAgent> {
        let provider =
            insight::ZaiAnalysisProvider::new(settings, Arc::new(insight::HttpZaiClient::new()?));
        let native = self.0.clone().with_origin(mcp::ProposalOrigin::NativeAgent);
        insight::NativeAnalysisAgent::new(
            services.analysis.clone(),
            Arc::new(provider),
            Some(services.metric_context.clone()),
            Some(services.enterprise.clone()),
            Some(Arc::new(dashboard::native_bridge(native))),
            6,
        )
    }
}

#[async_trait]
impl http::McpStore for Tools {
    async fn call(
        &self,
        principal: &Principal,
        project_id: &str,
        name: &str,
        arguments: Value,
    ) -> ServiceResult<Value> {
        let args = mcp::authoring_request(name, arguments)?;
        self.0.call(principal, project_id, name, args).await
    }

    async fn authorize_authoring_delivery(
        &self,
        principal: &Principal,
        project_id: &str,
    ) -> ServiceResult<()> {
        self.0
            .authorize_authoring_delivery(principal, project_id)
            .await
    }
}

struct Registry(Value);

#[async_trait]
impl mcp::ConnectorRegistry for Registry {
    async fn to_registry_dict(&self) -> ServiceResult<Value> {
        Ok(self.0.clone())
    }
}

struct Authorization(Arc<http::AuthorizationService>);

fn resource(r: &mcp::ResourceRef) -> http::ResourceRef {
    http::ResourceRef {
        tenant_id: r.tenant_id.clone(),
        organization_id: r.organization_id.clone(),
        project_id: Some(r.project_id.clone()),
        version_id: r.version_id.clone(),
    }
}

#[async_trait]
impl mcp::Authorization for Authorization {
    async fn authorize(
        &self,
        principal: &Principal,
        permission: Permission,
        target: &mcp::ResourceRef,
    ) -> ServiceResult<()> {
        self.0
            .authorize(principal, permission, &resource(target))
            .await
    }

    async fn is_apply_authoring_authorized(
        &self,
        principal: &Principal,
        target: &mcp::ResourceRef,
    ) -> ServiceResult<bool> {
        self.0
            .is_apply_authoring_authorized(principal, &resource(target))
            .await
    }

    async fn authorize_apply_authoring(
        &self,
        principal: &Principal,
        target: &mcp::ResourceRef,
    ) -> ServiceResult<()> {
        self.0
            .authorize_apply_authoring(principal, &resource(target))
            .await
    }
}

#[async_trait]
impl mcp::McpStore for Runtime {
    async fn consume_api_request(&self, tenant: &str, principal: &str) -> ServiceResult<()> {
        self.store.consume_api_request(tenant, principal, 1).await
    }

    async fn get_authoring_state(&self, tenant: &str, project: &str) -> ServiceResult<Value> {
        http::RuntimeStore::get_authoring_state(self, tenant, project).await
    }

    async fn get_authoring_head(&self, tenant: &str, project: &str) -> ServiceResult<Value> {
        let head = self
            .store
            .get_authoring_head(tenant, project, false)
            .await?;
        serde_json::to_value(head).map_err(ServiceError::internal)
    }

    async fn get_authoring_history_summaries(
        &self,
        tenant: &str,
        principal: &str,
        project: &str,
    ) -> ServiceResult<Value> {
        let drafts = self
            .store
            .can_read_drafts(tenant, principal, project)
            .await?;
        let summaries = self
            .store
            .get_authoring_history_summaries(tenant, project, None, !drafts)
            .await?;
        serde_json::to_value(summaries).map_err(ServiceError::internal)
    }

    async fn get_version(&self, tenant: &str, version: &str) -> ServiceResult<Version> {
        self.store.get_version(tenant, version).await
    }

    async fn broken_visuals(
        &self,
        base: (SemanticModel, Value, Value),
        candidate: (SemanticModel, Value, Value),
    ) -> ServiceResult<Vec<String>> {
        let ir = |(semantic, presentation, interaction)| store::CanonicalIr {
            semantic,
            presentation,
            interaction,
        };
        crate::runtime::blocking(move || store::broken_visuals(&ir(base), &ir(candidate))).await
    }

    async fn save_agent_proposal(&self, proposal: mcp::Proposal) -> ServiceResult<mcp::Proposal> {
        let saved = self
            .store
            .save_agent_proposal(store::Proposal {
                proposal_id: proposal.proposal_id,
                doc_id: proposal.doc_id,
                tenant_id: proposal.tenant_id,
                project_id: proposal.project_id,
                base_version: proposal.base_version,
                base_checksum: proposal.base_checksum,
                head_checksum: proposal.head_checksum,
                message: proposal.message,
                author: proposal.author,
                origin: match proposal.origin {
                    mcp::ProposalOrigin::ExternalAgent => store::ProposalOrigin::ExternalAgent,
                    mcp::ProposalOrigin::NativeAgent => store::ProposalOrigin::NativeAgent,
                },
                status: proposal.status,
                created_at: proposal.created_at,
                semantic_ops: proposal.operations.semantic_ops,
                presentation_ops: proposal.operations.presentation_ops,
                interaction_ops: proposal.operations.interaction_ops,
                candidate: Some(store::CanonicalIr {
                    semantic: proposal.candidate.semantic,
                    presentation: proposal.candidate.presentation,
                    interaction: proposal.candidate.interaction,
                }),
            })
            .await?;
        let candidate = saved
            .candidate
            .ok_or_else(|| ServiceError::internal("Missing persisted proposal candidate"))?;
        Ok(mcp::Proposal {
            proposal_id: saved.proposal_id,
            doc_id: saved.doc_id,
            tenant_id: saved.tenant_id,
            project_id: saved.project_id,
            base_version: saved.base_version,
            base_checksum: saved.base_checksum,
            head_checksum: saved.head_checksum,
            message: saved.message,
            author: saved.author,
            origin: proposal.origin,
            status: saved.status,
            created_at: saved.created_at,
            operations: mcp::Operations {
                semantic_ops: saved.semantic_ops,
                presentation_ops: saved.presentation_ops,
                interaction_ops: saved.interaction_ops,
            },
            changes: proposal.changes,
            candidate: mcp::Candidate {
                semantic: candidate.semantic,
                presentation: candidate.presentation,
                interaction: candidate.interaction,
                checksum: proposal.candidate.checksum,
            },
        })
    }

    async fn apply_authoring_operations_to_draft(
        &self,
        tenant: &str,
        project: &str,
        request: mcp::ApplyRequest,
    ) -> ServiceResult<Version> {
        self.store
            .apply_authoring_operations_to_draft(
                tenant,
                project,
                &store::AuthoringRequest {
                    principal_id: request.principal_id,
                    idempotency_key: request.idempotency_key,
                    base_version: request.base_version,
                    base_checksum: request.base_checksum,
                    semantic_ops: request.operations.semantic_ops,
                    presentation_ops: request.operations.presentation_ops,
                    interaction_ops: request.operations.interaction_ops,
                    message: request.message,
                    can_manage_rls: false,
                    applied_proposal_id: Some(request.applied_proposal_id),
                },
            )
            .await
    }
}
