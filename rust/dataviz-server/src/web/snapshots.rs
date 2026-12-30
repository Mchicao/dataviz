use std::fs::File;
use std::sync::Arc;

use arrow_array::RecordBatch;
use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_query as query;
use dataviz_service_sources as sources;
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

pub(crate) struct Snapshots {
    storage: Arc<query::DatasetSnapshotStorage>,
}

impl Snapshots {
    pub(crate) fn new(storage: Arc<query::DatasetSnapshotStorage>) -> Self {
        Self { storage }
    }
}

fn to_query_type(value: sources::PhysicalType) -> query::PhysicalType {
    match value {
        sources::PhysicalType::Boolean => query::PhysicalType::Boolean,
        sources::PhysicalType::Int64 => query::PhysicalType::Int64,
        sources::PhysicalType::Float64 => query::PhysicalType::Float64,
        sources::PhysicalType::Decimal => query::PhysicalType::Decimal,
        sources::PhysicalType::String => query::PhysicalType::String,
        sources::PhysicalType::Date => query::PhysicalType::Date,
        sources::PhysicalType::Timestamp => query::PhysicalType::Timestamp,
    }
}

fn to_query_unit(value: sources::TimestampUnit) -> query::TimestampUnit {
    match value {
        sources::TimestampUnit::Us => query::TimestampUnit::Us,
        sources::TimestampUnit::Ns => query::TimestampUnit::Ns,
    }
}

fn to_source_type(value: query::PhysicalType) -> sources::PhysicalType {
    match value {
        query::PhysicalType::Boolean => sources::PhysicalType::Boolean,
        query::PhysicalType::Int64 => sources::PhysicalType::Int64,
        query::PhysicalType::Float64 => sources::PhysicalType::Float64,
        query::PhysicalType::Decimal => sources::PhysicalType::Decimal,
        query::PhysicalType::String => sources::PhysicalType::String,
        query::PhysicalType::Date => sources::PhysicalType::Date,
        query::PhysicalType::Timestamp => sources::PhysicalType::Timestamp,
    }
}

fn to_source_unit(value: query::TimestampUnit) -> sources::TimestampUnit {
    match value {
        query::TimestampUnit::Us => sources::TimestampUnit::Us,
        query::TimestampUnit::Ns => sources::TimestampUnit::Ns,
    }
}

fn to_query_field(field: &sources::PhysicalField) -> query::PhysicalField {
    query::PhysicalField {
        name: field.name.clone(),
        physical_type: to_query_type(field.physical_type),
        nullable: field.nullable,
        precision: field.precision,
        scale: field.scale,
        time_unit: field.time_unit.map(to_query_unit),
        timezone: field.timezone.clone(),
    }
}

fn to_source_field(field: &query::PhysicalField) -> sources::PhysicalField {
    sources::PhysicalField {
        name: field.name.clone(),
        physical_type: to_source_type(field.physical_type),
        nullable: field.nullable,
        precision: field.precision,
        scale: field.scale,
        time_unit: field.time_unit.map(to_source_unit),
        timezone: field.timezone.clone(),
    }
}

fn to_query_manifest(manifest: &sources::DatasetManifest) -> query::DatasetManifest {
    query::DatasetManifest {
        tenant_id: manifest.tenant_id.clone(),
        datasource: manifest.datasource.clone(),
        schema: manifest.schema.iter().map(to_query_field).collect(),
        logical_content_sha256: manifest.logical_content_sha256.clone(),
        files: manifest
            .files
            .iter()
            .map(|f| query::DatasetFileReference {
                reference: f.reference.clone(),
                sha256: f.sha256.clone(),
                bytes: f.bytes,
                rows: usize::try_from(f.rows).unwrap_or(usize::MAX),
            })
            .collect(),
        total_rows: usize::try_from(manifest.total_rows).unwrap_or(usize::MAX),
        provenance_references: manifest.provenance_references.clone(),
        format_version: manifest.format_version as u8,
        encoding_version: manifest.encoding_version as u8,
        canonicalization_version: manifest.canonicalization_version as u8,
        format: manifest.format.clone(),
        codec: manifest.codec.clone(),
    }
}

fn to_source_manifest(manifest: query::DatasetManifest) -> sources::DatasetManifest {
    sources::DatasetManifest {
        tenant_id: manifest.tenant_id,
        datasource: manifest.datasource,
        schema: manifest.schema.iter().map(to_source_field).collect(),
        logical_content_sha256: manifest.logical_content_sha256,
        files: manifest
            .files
            .into_iter()
            .map(|f| sources::DatasetFileReference {
                reference: f.reference,
                sha256: f.sha256,
                bytes: f.bytes,
                rows: f.rows as u64,
            })
            .collect(),
        total_rows: manifest.total_rows as u64,
        provenance_references: manifest.provenance_references,
        format_version: u32::from(manifest.format_version),
        encoding_version: u32::from(manifest.encoding_version),
        canonicalization_version: u32::from(manifest.canonicalization_version),
        format: manifest.format,
        codec: manifest.codec,
    }
}

fn write_parquet(path: &std::path::Path, table: &sources::TypedTable) -> ServiceResult<()> {
    let file = File::create_new(path).map_err(ServiceError::internal)?;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(Default::default()))
        .build();
    let mut writer = ArrowWriter::try_new(file, table.arrow_schema.clone(), Some(props))
        .map_err(ServiceError::internal)?;
    for batch in &table.batches {
        writer.write(batch).map_err(ServiceError::internal)?;
    }
    writer.close().map_err(ServiceError::internal)?;
    Ok(())
}

fn parquet_batches(
    path: &std::path::Path,
) -> ServiceResult<impl Iterator<Item = ServiceResult<RecordBatch>>> {
    let file = File::open(path).map_err(ServiceError::internal)?;
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .map_err(ServiceError::internal)?
        .build()
        .map_err(ServiceError::internal)?;
    Ok(reader.map(|batch| batch.map_err(ServiceError::internal)))
}

#[async_trait]
impl sources::SnapshotStorage for Snapshots {
    async fn prepare(
        &self,
        tenant_id: &str,
        datasource: &str,
        table: &sources::TypedTable,
        schema: &[sources::PhysicalField],
    ) -> ServiceResult<sources::PreparedSnapshot> {
        let dir = self.storage.temp().await?;
        let parquet_path = dir.path().join("source.parquet");
        let cloned = table.clone();
        let path_copy = parquet_path.clone();
        tokio::task::spawn_blocking(move || write_parquet(&path_copy, &cloned))
            .await
            .map_err(ServiceError::internal)??;
        let input = query::ParquetDataset {
            name: table.name.clone(),
            parquet_path,
            schema: schema.iter().map(to_query_field).collect(),
            row_count: table.row_count,
        };
        let prepared = self
            .storage
            .prepare_parquet(tenant_id, datasource, input)
            .await?;
        Ok(sources::PreparedSnapshot {
            manifest: to_source_manifest(prepared.manifest),
            manifest_sha256: prepared.manifest_sha256,
            manifest_key: prepared.manifest_key,
            dataset_name: prepared.dataset_name,
        })
    }

    async fn stored_digest(
        &self,
        tenant_id: &str,
        manifest: &sources::DatasetManifest,
        manifest_sha256: &str,
        schema: &[sources::PhysicalField],
    ) -> ServiceResult<(String, usize)> {
        let query_manifest = to_query_manifest(manifest);
        let staged = self
            .storage
            .stage(tenant_id, &query_manifest, manifest_sha256, true)
            .await?;
        let stored = manifest.schema.clone();
        let schema = schema.to_vec();
        tokio::task::spawn_blocking(move || {
            let batches = staged.paths.iter().flat_map(|path| {
                let (reader, error) = match parquet_batches(path) {
                    Ok(reader) => (Some(reader), None),
                    Err(error) => (None, Some(Err(error))),
                };
                reader.into_iter().flatten().chain(error)
            });
            sources::stored_frames_digest(&schema, &stored, batches)
        })
        .await
        .map_err(ServiceError::internal)?
    }
}
