pub mod analysis_agent;
pub mod approval;
pub mod dashboard_bridge;
pub mod intelligence;
pub mod zai;

pub use analysis_agent::{
    AnalysisDecision, AnalysisProvider, KnowledgeContextPort, MAX_KNOWLEDGE_CONTEXT_BYTES,
    MAX_PROVIDER_CONTEXT_BYTES, NativeAnalysisAgent, ZaiAnalysisProvider,
    validate_provider_context_size,
};
pub use approval::{AgentProposalApprovalRepository, approval_error, approve_proposal};
pub use dashboard_bridge::{
    AuthoringAdapterFactory, AuthoringAdapterPort, AuthoringProposalRequest,
    DashboardProposalBridge, DashboardProposer, OperationsPreviewRequest, PreparedDashboard,
    RoundTripVerifier, query_fingerprint,
};
pub use intelligence::{
    GovernedMetricContextPort, IntelligenceBuildConfig, IntelligenceServices, build_intelligence,
};
pub use zai::{
    AssistantMessage, AssistantRequest, CODING_ENDPOINT, HttpZaiClient, MAX_RESPONSE_BYTES, MODELS,
    ModelProvider, ModelReply, REQUEST_TIMEOUT_SECONDS, THINKING_LEVELS, ZaiSettings,
    assistant_error, propose, reported_token_usage,
};
