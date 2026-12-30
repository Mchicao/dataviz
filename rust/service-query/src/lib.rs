#[cfg(test)]
mod along_tests;
mod arrow;
#[cfg(test)]
mod blank_tests;
#[cfg(test)]
mod blend_tests;
mod collection;
mod context;
mod dataset;
mod duckdb_executor;
mod errors;
mod executor;
#[cfg(test)]
mod facts_tests;
mod fixed;
mod ingest;
#[cfg(test)]
mod integer_tests;
mod lod;
mod manifest;
mod mapped;
mod materializer;
mod model;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod period_tests;
mod relationships;
mod rls;
mod s3;
#[cfg(test)]
mod s3_tests;
mod service;
mod snapshots;
mod sql;
#[cfg(test)]
mod tests;

pub use collection::CollectionScan;
pub use dataset::*;
pub use dataviz_dataset_snapshot::{PhysicalField, PhysicalType, TimestampUnit};
pub use dataviz_query_runtime::scalar::Scalar;
pub use duckdb_executor::{DuckDBLimits, DuckDBQueryExecutor};
pub use ingest::ParquetDataset;
pub use manifest::*;
pub use materializer::*;
pub use model::*;
pub use relationships::queried_entities;
pub use rls::{ASSIGNED_ROLE_PREFIX, DATA_ROLE_PREFIX, require_physical_rls_identity, uses_roles};
pub use s3::S3Objects;
pub use service::*;
use sha2::{Digest, Sha256};
pub use snapshots::{DatasetSnapshotStorage, Files, SnapshotOptions};

pub fn execute_in_memory(
    query: &QuerySpec,
    model: &SemanticModel,
    dataset: &Dataset,
    principal: &dataviz_service_core::Principal,
    cap: usize,
    deadline: std::time::Instant,
) -> dataviz_service_core::ServiceResult<Dataset> {
    let access = rls::Access {
        tenant: &principal.tenant_id,
        principal: Some(principal),
        roles: &principal.roles,
    };
    executor::execute(query, model, dataset, &access, cap, deadline)
}

fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
