use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use arrow_schema::{DataType, Schema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

pub const SOURCE_AST_SCHEMA_VERSION: &str = "2.0.0";
pub const PROVENANCE_SCHEMA_VERSION: &str = "1.0";
pub const PROVENANCE_HASH_ALGORITHM: &str = "sha256";
pub const POWER_BI_ORIGIN: &str = "power_bi";
pub const UNSUPPORTED_DATA_MODEL_STATUS: &str = "unsupported_data_model";
pub const DATA_MODEL_CAUSE: &str = "vertipaq_binary_model";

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedDataset {
    pub name: String,
    pub parquet_path: PathBuf,
    pub schema: Vec<DatasetColumn>,
    pub row_count: usize,
    pub aliases: BTreeMap<String, String>,
    pub file_sha256: String,
    pub file_bytes: usize,
    pub column_types: Vec<String>,
    pub whole_day_columns: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub status: String,
    pub rows: usize,
    pub partitions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CredentialFinding {
    pub kind: String,
    pub severity: String,
    pub source: String,
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialScanReport {
    pub findings: Vec<CredentialFinding>,
    pub scanned_files: usize,
    pub redactions: usize,
    pub skipped_files: usize,
}

impl CredentialScanReport {
    pub fn has_credential_risk(&self) -> bool {
        !self.findings.is_empty()
    }

    pub fn status(&self) -> &'static str {
        if self.has_credential_risk() {
            "warning"
        } else if self.skipped_files > 0 {
            "incomplete"
        } else {
            "clean"
        }
    }

    pub fn to_json_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("status".to_owned(), Value::String(self.status().to_owned()));
        map.insert(
            "has_credential_risk".to_owned(),
            Value::Bool(self.has_credential_risk()),
        );
        map.insert("finding_count".to_owned(), Value::from(self.findings.len()));
        map.insert("redaction_count".to_owned(), Value::from(self.redactions));
        map.insert(
            "scanned_file_count".to_owned(),
            Value::from(self.scanned_files),
        );
        map.insert(
            "skipped_file_count".to_owned(),
            Value::from(self.skipped_files),
        );
        map.insert("sanitized".to_owned(), Value::Bool(true));
        map.insert(
            "findings".to_owned(),
            Value::Array(
                self.findings
                    .iter()
                    .map(|f| {
                        let mut fm = Map::new();
                        fm.insert("kind".to_owned(), Value::String(f.kind.clone()));
                        fm.insert("severity".to_owned(), Value::String(f.severity.clone()));
                        fm.insert("source".to_owned(), Value::String(f.source.clone()));
                        fm.insert(
                            "line".to_owned(),
                            f.line.map(Value::from).unwrap_or(Value::Null),
                        );
                        fm.insert("message".to_owned(), Value::String(f.message.clone()));
                        Value::Object(fm)
                    })
                    .collect(),
            ),
        );
        Value::Object(map)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixColumnMetadata {
    pub name: String,
    #[serde(rename = "dataType")]
    pub data_type: String,
    #[serde(rename = "isHidden")]
    pub is_hidden: bool,
    #[serde(rename = "isKey")]
    pub is_key: bool,
    #[serde(rename = "formatString")]
    pub format_string: String,
    #[serde(rename = "summarizeBy")]
    pub summarize_by: String,
    #[serde(rename = "sourceColumn", skip_serializing_if = "Option::is_none")]
    pub source_column: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub column_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    #[serde(rename = "sortByColumn", skip_serializing_if = "Option::is_none")]
    pub sort_by_column: Option<String>,
    #[serde(rename = "snapshotWholeDays", skip_serializing_if = "Option::is_none")]
    pub snapshot_whole_days: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixMeasureMetadata {
    pub name: String,
    pub expression: String,
    #[serde(rename = "formatString")]
    pub format_string: String,
    #[serde(rename = "isHidden")]
    pub is_hidden: bool,
    #[serde(rename = "invalidReason", skip_serializing_if = "Option::is_none")]
    pub invalid_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixPartitionSource {
    #[serde(rename = "type")]
    pub source_type: String,
    pub expression: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixPartitionMetadata {
    pub name: String,
    pub mode: String,
    pub source: PbixPartitionSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixHierarchyLevel {
    pub name: String,
    pub column: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixHierarchyMetadata {
    pub name: String,
    pub levels: Vec<PbixHierarchyLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixTableMetadata {
    pub name: String,
    #[serde(rename = "isHidden")]
    pub is_hidden: bool,
    pub columns: Vec<PbixColumnMetadata>,
    pub measures: Vec<PbixMeasureMetadata>,
    pub partitions: Vec<PbixPartitionMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hierarchies: Option<Vec<PbixHierarchyMetadata>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixRelationshipMetadata {
    pub name: String,
    #[serde(rename = "isActive")]
    pub is_active: bool,
    #[serde(rename = "fromTable")]
    pub from_table: String,
    #[serde(rename = "fromColumn")]
    pub from_column: String,
    #[serde(rename = "toTable")]
    pub to_table: String,
    #[serde(rename = "toColumn")]
    pub to_column: String,
    #[serde(rename = "fromCardinality")]
    pub from_cardinality: String,
    #[serde(rename = "toCardinality")]
    pub to_cardinality: String,
    #[serde(rename = "crossFilteringBehavior")]
    pub cross_filtering_behavior: String,
    #[serde(rename = "joinOnDateBehavior", skip_serializing_if = "Option::is_none")]
    pub join_on_date_behavior: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixExpressionMetadata {
    pub name: String,
    pub kind: String,
    pub expression: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbixModelMetadata {
    pub tables: Vec<PbixTableMetadata>,
    pub relationships: Vec<PbixRelationshipMetadata>,
    pub expressions: Vec<PbixExpressionMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvalidMeasureSummary {
    pub table: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OmittedColumnSummary {
    pub table: String,
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone)]
pub struct PbixModelHydration {
    pub datasets: BTreeMap<String, MaterializedDataset>,
    pub sources: BTreeMap<String, SourceStatus>,
    pub decoder_sha256: String,
    pub decoder_versions: BTreeMap<String, String>,
    pub model_scan: CredentialScanReport,
    pub staging_lease: Option<Arc<TempDir>>,
}

impl PbixModelHydration {
    pub fn empty() -> Self {
        Self {
            datasets: BTreeMap::new(),
            sources: BTreeMap::new(),
            decoder_sha256: String::new(),
            decoder_versions: BTreeMap::new(),
            model_scan: CredentialScanReport::default(),
            staging_lease: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PbixModelOutput {
    pub model: Value,
    pub typed_model: PbixModelMetadata,
    pub row_counts: Vec<usize>,
    pub hydration: PbixModelHydration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceRecord {
    pub schema_version: String,
    pub artifact_path: String,
    pub artifact_hash: String,
    pub hash_algorithm: String,
    pub origin: String,
}

impl ProvenanceRecord {
    pub fn power_bi(artifact_path: String, artifact_hash: String) -> Self {
        Self {
            schema_version: PROVENANCE_SCHEMA_VERSION.to_owned(),
            artifact_path,
            artifact_hash,
            hash_algorithm: PROVENANCE_HASH_ALGORITHM.to_owned(),
            origin: POWER_BI_ORIGIN.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceNode {
    pub node_id: String,
    pub kind: String,
    pub origin_kind: String,
    pub origin_tag: String,
    pub name: String,
    pub attributes: Map<String, Value>,
    #[serde(default)]
    pub raw_payload: Option<Value>,
    pub children: Vec<SourceNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceAst {
    pub schema_version: String,
    pub origin_kind: String,
    pub root: SourceNode,
    pub provenance: ProvenanceRecord,
    pub metadata: Map<String, Value>,
}

pub fn stable_node_id(origin: &str, segments: &[&str]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(origin.as_bytes());
    for segment in segments {
        hasher.update(b"\x1f");
        hasher.update(segment.as_bytes());
    }
    let digest = hasher.finalize();
    format!("sn_{}", hex::encode(&digest[..8]))
}

pub fn pbix_to_physical_type(kind: &str) -> Option<&'static str> {
    match kind {
        "int64" => Some("int64"),
        "double" | "decimal" => Some("float64"),
        "boolean" => Some("boolean"),
        "string" | "dateTime" => Some("string"),
        _ => None,
    }
}
