use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult, Version};

pub fn approval_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 409, "APPROVAL_REJECTED")
}

#[async_trait]
pub trait AgentProposalApprovalRepository: Send + Sync {
    async fn approve_agent_proposal_to_draft(
        &self,
        tenant_id: &str,
        proposal_id: &str,
        approver_id: &str,
        confirm_destructive: bool,
        confirm_high_cost: bool,
    ) -> ServiceResult<Version>;
}

pub async fn approve_proposal(
    repository: &dyn AgentProposalApprovalRepository,
    proposal_id: &str,
    tenant_id: &str,
    approver_id: &str,
    confirm_destructive: bool,
    confirm_high_cost: bool,
) -> ServiceResult<Version> {
    let clean_tenant = tenant_id.trim();
    if clean_tenant.is_empty() {
        return Err(approval_error("tenant_id is required"));
    }
    let clean_proposal = proposal_id.trim();
    if clean_proposal.is_empty() {
        return Err(approval_error("proposal_id is required"));
    }
    let clean_approver = approver_id.trim();
    if clean_approver.is_empty() {
        return Err(approval_error("approver_id is required"));
    }
    if clean_approver.starts_with("agent:") {
        return Err(approval_error("Agent principals cannot approve proposals."));
    }
    match repository
        .approve_agent_proposal_to_draft(
            clean_tenant,
            clean_proposal,
            clean_approver,
            confirm_destructive,
            confirm_high_cost,
        )
        .await
    {
        Ok(version) => Ok(version),
        Err(err) if err.status != 500 => Err(err),
        Err(_) => Err(approval_error("Agent proposal approval failed.")),
    }
}
