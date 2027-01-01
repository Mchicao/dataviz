mod authoring;
mod authoring_read;
mod canonical;
mod catalog;
mod data_roles;
mod errors;
mod external_sources;
mod grants;
mod images;
mod ir;
mod jobs;
mod lifecycle;
mod materialize;
mod migrations;
mod plan_edit;
mod proposals;
mod publication;
mod publication_models;
mod retention;
mod runtime_plan;
mod runtime_rows;
mod snapshots;
mod store;
mod upload_links;
mod version_cache;

pub use authoring::{AuthoringRequest, RollbackRequest};
pub use authoring_read::{
    AuthoringHead, AuthoringState, AuthoringStateSummary, HistoryAnchor, HistoryContext,
    HistorySummaries, IrDocuments, MAX_HISTORY_LIMIT, VersionDetail, VersionMetadata,
};
pub use canonical::{
    advisory_key, canonical_json, canonical_sha256, is_sha256, job_input_sha256, sha256_hex,
};
pub use data_roles::DATA_ROLE_PREFIX;
pub use errors::{
    PUBLICATION_APPROVAL_REQUIRED, PUBLICATION_CONFLICT, RUNTIME_MATERIALIZATION_CHANGED,
    RUNTIME_MATERIALIZATION_ERROR, SEMANTIC_RLS_UNAVAILABLE, access_denied, publication_approval,
    publication_conflict, quota_exceeded, runtime_changed, runtime_materialization,
    semantic_rls_unavailable,
};
pub use external_sources::{ExternalSecret, ExternalSourceRecord, NewExternalSecret};
pub use grants::{APPLY_AUTHORING_PERMISSION, Grants, VersionState};
pub use ir::{
    CanonicalIr, IrSnapshot, canonical_ir_snapshot, materialize_authoring_candidate,
    validate_cross_ir_consistency,
};
pub use jobs::{DEFAULT_LEASE_SECONDS, DEFAULT_MAX_ATTEMPTS, JobRequest, WorkerActivity};
pub use lifecycle::{LifecycleLease, safe_segment};
pub use materialize::{Materialization, VersionJobCompletion};
pub use migrations::{MigrationManifestEntry, migration_manifest_entries};
pub use plan_edit::{declare_parameters, recompile_render_plan};
pub use proposals::{PROPOSAL_TYPE, Proposal, ProposalDecision, ProposalOrigin, ProposalReview};
pub use publication_models::{
    ApprovalRecord, PUBLICATION_DATA_EVIDENCE_VERSION, PUBLICATION_REVIEW_VERSION,
    PublicationCandidate, PublicationKind, PublicationRecord, PublicationSide, PublicationSnapshot,
    publication_diff_sha256, publication_version_diff_payload,
};
pub use runtime_plan::{broken_visuals, compile_render_plan};
pub use runtime_rows::{
    BoundManifest, DatasetStatus, DeliveredRevision, LegacyDatasetRow, QueryVersion,
    RecomputedResults, ResultsKey, RuntimeDocuments, RuntimePage, SnapshotQueryMetadata,
    VersionContent, assert_rls_identity, load_semantic_model_for_analytics, viewer_plan,
};
pub use snapshots::{
    BeforeDelete, DatasetFileReference, DatasetManifest, DatasetPhysicalField,
    DatasetSnapshotStorage, PreparedSnapshot, PreparedSnapshots, RuntimeResults, SnapshotScan,
    TenantCache, snapshot_binding_digest, snapshot_prefix,
};
pub use store::{
    DEFAULT_MAX_QUERY_ROWS, LifecycleSettings, PostgresStore, StoreOptions, StoreTransaction,
};
pub use version_cache::weight as document_weight;
