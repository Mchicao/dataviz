use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use arrow_array::RecordBatch;
use arrow_schema::{DataType, Schema, SchemaRef};
use dataviz_service_core::external_source::RowFilters;
use dataviz_service_core::{ServiceError, ServiceResult};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackagedErrorKind {
    SizeLimit,
    HyperEngine,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagedDataError {
    pub message: String,
    pub kind: PackagedErrorKind,
}

impl PackagedDataError {
    pub(crate) fn hyper_engine(message: String) -> Self {
        Self {
            message,
            kind: PackagedErrorKind::HyperEngine,
        }
    }

    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: PackagedErrorKind::Other,
        }
    }

    pub(crate) fn size_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: PackagedErrorKind::SizeLimit,
        }
    }

    pub fn into_service_error(self) -> ServiceError {
        ServiceError::new(self.message, 400, "PACKAGED_DATA_ERROR")
    }
}

impl fmt::Display for PackagedDataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PackagedDataError {}

impl From<PackagedDataError> for ServiceError {
    fn from(value: PackagedDataError) -> Self {
        value.into_service_error()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

impl DatasetColumn {
    pub fn from_schema(schema: &Schema) -> Vec<Self> {
        schema
            .fields()
            .iter()
            .map(|field| Self {
                name: field.name().clone(),
                data_type: format_arrow_type(field.data_type()),
                nullable: field.is_nullable(),
            })
            .collect()
    }
}

pub fn format_arrow_type(data_type: &DataType) -> String {
    match data_type {
        DataType::Null => "null".to_owned(),
        DataType::Boolean => "boolean".to_owned(),
        DataType::Int8 => "int8".to_owned(),
        DataType::Int16 => "int16".to_owned(),
        DataType::Int32 => "int32".to_owned(),
        DataType::Int64 => "int64".to_owned(),
        DataType::UInt8 => "uint8".to_owned(),
        DataType::UInt16 => "uint16".to_owned(),
        DataType::UInt32 => "uint32".to_owned(),
        DataType::UInt64 => "uint64".to_owned(),
        DataType::Float16 => "float16".to_owned(),
        DataType::Float32 => "float32".to_owned(),
        DataType::Float64 => "float64".to_owned(),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => "string".to_owned(),
        DataType::Binary | DataType::LargeBinary | DataType::BinaryView => "binary".to_owned(),
        DataType::Date32 | DataType::Date64 => "date".to_owned(),
        DataType::Time32(_) | DataType::Time64(_) => "time".to_owned(),
        DataType::Timestamp(_, None) => "timestamp".to_owned(),
        DataType::Timestamp(_, Some(tz)) => format!("timestamptz({tz})"),
        DataType::Decimal128(p, s) | DataType::Decimal256(p, s) => format!("decimal({p},{s})"),
        other => format!("{other:?}"),
    }
}

pub(crate) const REPEATED_ROWS: &str = "repeated rows";
pub(crate) const UNMATCHED_ROWS: &str = "unmatched rows";

pub(crate) fn left_out_rows(table: &str, rows: &str) -> String {
    format!("[{}].[{rows}]", table.replace(']', "]]"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedDataset {
    pub name: String,
    pub parquet_path: PathBuf,
    pub schema: Vec<DatasetColumn>,
    pub row_count: usize,
    pub aliases: BTreeMap<String, String>,
    #[serde(default)]
    pub omitted_columns: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MaterializeOptions {
    pub max_rows: usize,
    pub max_cells: Option<usize>,
    pub skip_oversized: bool,
    pub hyperd_path: Option<PathBuf>,
    pub output_dir: PathBuf,
    pub row_filters: RowFilters,
    pub spill_above: usize,
}

impl MaterializeOptions {
    pub fn new(output_dir: impl Into<PathBuf>) -> Self {
        Self {
            max_rows: 50_000_000,
            max_cells: None,
            skip_oversized: false,
            hyperd_path: None,
            output_dir: output_dir.into(),
            row_filters: RowFilters::new(),
            spill_above: 20_000_000,
        }
    }
}

pub fn dataset_parquet_filename(name: &str, index: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("dataset_{index}_{}.parquet", &digest[..16])
}

pub(crate) fn write_parquet_stream(
    path: &Path,
    schema: SchemaRef,
    batches: impl Iterator<Item = ServiceResult<RecordBatch>>,
    max_cells: Option<usize>,
) -> ServiceResult<usize> {
    let width = schema.fields().len();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(ServiceError::internal)?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("dataset"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let result = (|| -> ServiceResult<usize> {
        let file = File::create(&tmp_path).map_err(ServiceError::internal)?;
        let buffered = BufWriter::new(file);
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer =
            ArrowWriter::try_new(buffered, schema, Some(props)).map_err(ServiceError::internal)?;
        let mut total_rows = 0usize;
        for batch in batches {
            let batch = batch?;
            total_rows += batch.num_rows();
            if max_cells.is_some_and(|limit| total_rows.saturating_mul(width) > limit) {
                drop(writer);
                std::fs::remove_file(&tmp_path).map_err(ServiceError::internal)?;
                return Ok(total_rows);
            }
            writer.write(&batch).map_err(ServiceError::internal)?;
        }
        writer.close().map_err(ServiceError::internal)?;
        std::fs::rename(&tmp_path, path).map_err(ServiceError::internal)?;
        Ok(total_rows)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}
