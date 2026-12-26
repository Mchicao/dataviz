pub mod documents;
pub mod models;
pub mod postgres_documents;
pub mod postgres_registry;
pub mod projection;
pub mod rag;
pub mod read;
pub mod refresh;

pub use documents::{
    CandidateQuery, DocumentRepository, DocumentWindowParams, EnterpriseDocument,
    EnterpriseKnowledgeService, MAX_DOCUMENT_RESULTS, MemoryDocumentRepository,
    PassageSearchParams, PrivateDocumentInput, check_private_write, is_reserved_source,
    private_source,
};
pub use models::{
    AssetKind, AssetState, BusinessRule, CalendarGrain, EvidenceArtifact, EvidenceKind,
    InsightCertification, InsightRecord, KNOWLEDGE_SCHEMA_VERSION, KnowledgeAsset,
    MetricCertification, MetricRegistryEntry, SemanticEntity, SemanticEntityType, TimeRange,
    ValueRef, check_asset_identity_coherence, is_agent_principal, node_checksum,
    publication_version_checksum, registration_conflict, validate_natural_key,
};
pub use postgres_documents::{
    CONNECTOR_BINDING_STALE, PostgresDocumentRepository, RefreshJobCompletion, lease_lost_error,
    refresh_schedule_changed_error,
};
pub use postgres_registry::{PostgresKnowledgeRegistry, SemanticProjectionResult};
pub use projection::{
    PlannedKnowledgeProjection, ProjectionInput, resolve_postgres_projection_plan,
};
pub use rag::{
    CandidateRow, DEFAULT_SNIPPET_CHARS, DocumentChunk, MAX_CANDIDATES, PreparedQuery, RankedHit,
    chunk_document, fuse_rrf, prepare_query, rank_and_snippet,
};
pub use read::{
    AssetEnvelope, AssetListEnvelope, DEFAULT_LIST_LIMIT, KnowledgeReadRepository,
    KnowledgeReadService, LINEAGE_DEPTH_LIMIT, MAX_LINEAGE_EDGES, MAX_LIST_LIMIT, MetricEnvelope,
};
pub use refresh::{
    EnterpriseRefreshHandler, JOB_TYPE_ENTERPRISE_REFRESH, PostgresRefreshScheduler,
    PreparedRefreshCommit, RefreshSchedule, SaveRefreshScheduleRequest, authorize_refresh,
};
