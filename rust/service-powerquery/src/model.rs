use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use arrow_schema::DataType;
use dataviz_service_core::ServiceError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::scalar::Scalar;

pub const PROTOCOL: &str = "dataviz.embedded-m.v1";
pub const MAX_EXACT_INTEGER: i64 = 1_i64 << 53;
pub const DEFAULT_MAX_EXPRESSION_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const REDACTED: &str = "[REDACTED]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerQueryError {
    pub reason: String,
}

impl PowerQueryError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    pub fn into_service_error(self) -> ServiceError {
        ServiceError::new(self.reason, 400, "POWER_QUERY_ERROR")
    }
}

impl fmt::Display for PowerQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for PowerQueryError {}

impl From<PowerQueryError> for ServiceError {
    fn from(value: PowerQueryError) -> Self {
        value.into_service_error()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceUnavailable {
    pub reason: String,
}

impl SourceUnavailable {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for SourceUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SourceUnavailable {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderUnavailable {
    pub reason: String,
}

impl DecoderUnavailable {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for DecoderUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for DecoderUnavailable {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedDataset {
    pub name: String,
    pub parquet_path: PathBuf,
    pub schema: Vec<DatasetColumn>,
    pub row_count: usize,
    pub aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParquetDatasetMeta {
    pub file_sha256: String,
    pub file_bytes: usize,
    pub column_types: Vec<String>,
    pub whole_day_columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub status: String,
    pub reason: Option<String>,
    pub rows: Option<usize>,
    pub partitions: usize,
}

impl SourceStatus {
    pub fn materialized(rows: usize, partitions: usize) -> Self {
        Self {
            status: "materialized".to_owned(),
            reason: None,
            rows: Some(rows),
            partitions,
        }
    }

    pub fn unavailable(reason: impl Into<String>, partitions: usize) -> Self {
        Self {
            status: "data_unavailable".to_owned(),
            reason: Some(reason.into()),
            rows: None,
            partitions,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerBIHydration {
    pub datasets: BTreeMap<String, MaterializedDataset>,
    pub metadata: BTreeMap<String, ParquetDatasetMeta>,
    pub sources: BTreeMap<String, SourceStatus>,
    pub decoder_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HydrationLimits {
    pub max_rows: usize,
    pub max_cells: usize,
    pub max_decoder_calls: usize,
    pub max_output_bytes: usize,
    pub max_seconds: f64,
}

impl Default for HydrationLimits {
    fn default() -> Self {
        Self {
            max_rows: 50_000_000,
            max_cells: 2_000_000_000,
            max_decoder_calls: 256,
            max_output_bytes: 4 * 1024 * 1024 * 1024,
            max_seconds: 300.0,
        }
    }
}

impl HydrationLimits {
    pub fn validate(&self) -> Result<(), ServiceError> {
        if self.max_rows == 0
            || self.max_cells == 0
            || self.max_decoder_calls == 0
            || self.max_output_bytes == 0
            || !self.max_seconds.is_finite()
            || self.max_seconds <= 0.0
        {
            return Err(ServiceError::bad_request(
                "Hydration limits must be positive.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedTable {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<Scalar>>,
}

impl DecodedTable {
    pub fn new(columns: Vec<String>, types: Vec<String>, rows: Vec<Vec<Scalar>>) -> Self {
        Self {
            columns,
            types,
            rows,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Document,
    Datasource,
    Field,
    Calculation,
    Parameter,
    Filter,
    Page,
    Visual,
    LayoutZone,
    Relationship,
    Forecast,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceNode {
    pub node_id: String,
    pub kind: NodeKind,
    #[serde(default)]
    pub origin_kind: String,
    #[serde(default)]
    pub origin_tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub attributes: Map<String, Value>,
    #[serde(default)]
    pub raw_payload: Option<Map<String, Value>>,
    #[serde(default)]
    pub children: Vec<SourceNode>,
}

impl SourceNode {
    pub fn walk(&self) -> Vec<&SourceNode> {
        let mut out = Vec::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            out.push(node);
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceAst {
    #[serde(default)]
    pub schema_version: String,
    #[serde(default)]
    pub origin_kind: String,
    pub root: SourceNode,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

pub fn dataset_parquet_filename(name: &str, index: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("dataset_{index}_{}.parquet", &digest[..16])
}
