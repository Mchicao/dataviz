pub mod advanced;
pub mod contracts;
pub mod freshness;
pub mod repository;
pub mod service;

pub use advanced::{
    CONTINGENCY_WINDOW, MAX_ANSWER_ROWS, MAX_BRANCH_MEMBERS, MAX_CONTINGENCY_ROWS, OPERATIONS, ask,
    compute, decomposition, execute, key_influencers, key_influencers_with_bounds,
};
pub use contracts::{
    ALLOWED_QUERY_OPS, ANALYSIS_SCHEMA_VERSION, AnalysisEvidence, AnalysisSnapshot,
    FreshnessStatus, MAX_SNAPSHOT_ROWS, QueryExpression, QueryPolicy, QueryPredicate,
    QuerySelectItem, QuerySortKey, QuerySpec, StoredAnalysis, analysis_checksum,
};
pub use freshness::{
    ArtifactClient, ArtifactSourceObservations, SOURCE_VALIDITY_SECONDS, SourceObservation,
    artifact_immutable_error, evaluate_freshness,
};
pub use repository::{AnalysisRepository, ArtifactAnalysisRepository};
pub use service::{AnalysisService, PlannedQuery, QueryPlanner, SourceObserver};
