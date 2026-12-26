use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::common::{canonical_sha256, is_sha256_hex};

pub const ANALYSIS_SCHEMA_VERSION: &str = "1.0.0";
pub const MAX_SNAPSHOT_ROWS: usize = 10_000;

pub const ALLOWED_QUERY_OPS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "gte",
    "lt",
    "lte",
    "in",
    "not_in",
    "between",
    "contains",
    "not_contains",
    "starts_with",
    "not_starts_with",
    "ends_with",
    "not_ends_with",
    "is_null",
    "is_not_null",
    "relative_date",
];

pub fn analysis_checksum(value: &Value) -> ServiceResult<String> {
    canonical_sha256(value)
}

fn unknown_data_type() -> String {
    "unknown".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryExpression {
    pub kind: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default = "unknown_data_type")]
    pub data_type: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub distinct: bool,
    #[serde(default)]
    pub children: Vec<QueryExpression>,
}

impl QueryExpression {
    pub fn field_ref(entity: &str, name: &str) -> Self {
        Self {
            kind: "field_ref".to_owned(),
            value: Value::Null,
            data_type: unknown_data_type(),
            name: name.to_owned(),
            entity: entity.to_owned(),
            op: String::new(),
            distinct: false,
            children: Vec::new(),
        }
    }

    pub fn walk(&self, visit: &mut impl FnMut(&QueryExpression)) {
        visit(self);
        for child in &self.children {
            child.walk(visit);
        }
    }

    pub fn canonical_without_nonliteral_value(&self) -> Value {
        json!({
            "kind": self.kind,
            "name": self.name,
            "entity": self.entity,
            "op": self.op,
            "value": if self.kind == "literal" { self.value.clone() } else { Value::Null },
            "children": self
                .children
                .iter()
                .map(Self::canonical_without_nonliteral_value)
                .collect::<Vec<_>>(),
        })
    }

    pub fn to_json_value(&self) -> Value {
        json!({
            "kind": self.kind,
            "value": self.value,
            "data_type": self.data_type,
            "name": self.name,
            "entity": self.entity,
            "op": self.op,
            "distinct": self.distinct,
            "children": self.children.iter().map(Self::to_json_value).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryPredicate {
    pub op: String,
    pub expression: QueryExpression,
    #[serde(default)]
    pub values: Vec<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
}

impl QueryPredicate {
    pub fn validate(&self) -> ServiceResult<()> {
        if !ALLOWED_QUERY_OPS.contains(&self.op.as_str()) {
            return Err(ServiceError::bad_request(format!(
                "filter op is not allowed: {:?}",
                self.op
            )));
        }
        let count = self.values.len();
        let valid = match self.op.as_str() {
            "is_null" | "is_not_null" => count == 0,
            "in" | "not_in" => count >= 1,
            "between" => count == 2,
            "relative_date" => count == 4,
            _ => count == 1,
        };
        if !valid {
            return Err(ServiceError::bad_request(format!(
                "Invalid predicate value count for op '{}'",
                self.op
            )));
        }
        Ok(())
    }

    pub fn to_json_value(&self) -> Value {
        let mut predicate = json!({
            "op": self.op,
            "expression": self.expression.to_json_value(),
            "values": self.values,
        });
        if self.context {
            predicate["context"] = json!(true);
        }
        predicate
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySelectItem {
    pub expression: QueryExpression,
    #[serde(default)]
    pub alias: String,
}

impl QuerySelectItem {
    pub fn to_json_value(&self) -> Value {
        json!({
            "expression": self.expression.to_json_value(),
            "alias": self.alias,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySortKey {
    pub expression: QueryExpression,
    #[serde(default = "default_sort_direction")]
    pub direction: String,
}

fn default_sort_direction() -> String {
    "asc".to_owned()
}

impl QuerySortKey {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.direction != "asc" && self.direction != "desc" {
            return Err(ServiceError::bad_request(format!(
                "direction must be asc or desc, got {:?}",
                self.direction
            )));
        }
        Ok(())
    }

    pub fn to_json_value(&self) -> Value {
        json!({
            "expression": self.expression.to_json_value(),
            "direction": self.direction,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySpec {
    pub from_datasource: String,
    #[serde(default)]
    pub select: Vec<QuerySelectItem>,
    #[serde(default)]
    pub filters: Vec<QueryPredicate>,
    #[serde(default)]
    pub group_by: Vec<QueryExpression>,
    #[serde(default)]
    pub sort_by: Vec<QuerySortKey>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Value>,
    #[serde(default)]
    pub selections: Vec<QueryPredicate>,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omit_blank_rows: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blanks_as_zero: bool,
}

impl QuerySpec {
    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        let spec: Self = serde_json::from_value(value.clone())
            .map_err(|e| ServiceError::bad_request(format!("Invalid QuerySpec: {e}")))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> ServiceResult<()> {
        if self.from_datasource.is_empty() {
            return Err(ServiceError::bad_request("from_datasource is required"));
        }
        for predicate in self.filters.iter().chain(self.selections.iter()) {
            predicate.validate()?;
        }
        for sort in &self.sort_by {
            sort.validate()?;
        }
        Ok(())
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("from_datasource".to_owned(), json!(self.from_datasource));
        map.insert(
            "select".to_owned(),
            Value::Array(
                self.select
                    .iter()
                    .map(QuerySelectItem::to_json_value)
                    .collect(),
            ),
        );
        map.insert(
            "filters".to_owned(),
            Value::Array(
                self.filters
                    .iter()
                    .map(QueryPredicate::to_json_value)
                    .collect(),
            ),
        );
        map.insert(
            "group_by".to_owned(),
            Value::Array(
                self.group_by
                    .iter()
                    .map(QueryExpression::to_json_value)
                    .collect(),
            ),
        );
        map.insert(
            "sort_by".to_owned(),
            Value::Array(
                self.sort_by
                    .iter()
                    .map(QuerySortKey::to_json_value)
                    .collect(),
            ),
        );
        map.insert("limit".to_owned(), json!(self.limit));
        map.insert("parameters".to_owned(), json!(self.parameters));
        map.insert(
            "selections".to_owned(),
            Value::Array(
                self.selections
                    .iter()
                    .map(QueryPredicate::to_json_value)
                    .collect(),
            ),
        );
        if let Some(offset) = self.offset {
            map.insert("offset".to_owned(), json!(offset));
        }
        for (key, is_set) in [
            ("omit_blank_rows", self.omit_blank_rows),
            ("blanks_as_zero", self.blanks_as_zero),
        ] {
            if is_set {
                map.insert(key.to_owned(), json!(true));
            }
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryPolicy {
    pub allowed_datasources: BTreeSet<String>,
    pub allowed_fields: BTreeSet<String>,
    pub denied_fields: BTreeSet<String>,
    pub max_limit: Option<u64>,
    pub default_limit: Option<u64>,
    pub require_non_empty_select: bool,
    pub reject_raw_expressions: bool,
}

impl Default for QueryPolicy {
    fn default() -> Self {
        Self {
            allowed_datasources: BTreeSet::new(),
            allowed_fields: BTreeSet::new(),
            denied_fields: BTreeSet::new(),
            max_limit: Some(1000),
            default_limit: Some(1000),
            require_non_empty_select: true,
            reject_raw_expressions: true,
        }
    }
}

impl QueryPolicy {
    pub fn validate(&self) -> ServiceResult<()> {
        if self
            .allowed_fields
            .intersection(&self.denied_fields)
            .next()
            .is_some()
        {
            return Err(ServiceError::bad_request(
                "fields cannot be both allowed and denied",
            ));
        }
        if let (Some(default_limit), Some(max_limit)) = (self.default_limit, self.max_limit)
            && default_limit > max_limit
        {
            return Err(ServiceError::bad_request(
                "default_limit cannot exceed max_limit",
            ));
        }
        Ok(())
    }

    pub fn to_value(&self) -> Value {
        json!({
            "allowed_datasources": self.allowed_datasources.iter().collect::<Vec<_>>(),
            "allowed_fields": self.allowed_fields.iter().collect::<Vec<_>>(),
            "denied_fields": self.denied_fields.iter().collect::<Vec<_>>(),
            "max_limit": self.max_limit,
            "default_limit": self.default_limit,
            "require_non_empty_select": self.require_non_empty_select,
            "reject_raw_expressions": self.reject_raw_expressions,
        })
    }
}

fn validate_reference(value: &str, label: &str) -> ServiceResult<()> {
    let chars = value.chars().count();
    if chars == 0 || chars > 256 {
        return Err(ServiceError::bad_request(format!(
            "{label} must be between 1 and 256 characters."
        )));
    }
    Ok(())
}

fn validate_scalar(value: &Value) -> ServiceResult<()> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err(ServiceError::bad_request("Non-finite scalar value."));
            }
            Ok(())
        }
        Value::Array(_) | Value::Object(_) => Err(ServiceError::bad_request(
            "The result contains a non-scalar value.",
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisEvidence {
    pub evidence_id: String,
    pub source_ref: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub observed_at: DateTime<Utc>,
    pub content_hash: String,
    #[serde(default)]
    pub query_ref: Option<String>,
}

impl AnalysisEvidence {
    pub fn validate(&self) -> ServiceResult<()> {
        validate_reference(&self.evidence_id, "evidence_id")?;
        validate_reference(&self.source_ref, "source_ref")?;
        if !is_sha256_hex(&self.content_hash) {
            return Err(ServiceError::bad_request(
                "content_hash must be a 64-char lowercase SHA-256 hex.",
            ));
        }
        if let Some(ref query_ref) = self.query_ref {
            validate_reference(query_ref, "query_ref")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessStatus {
    Fresh,
    Stale,
    Unknown,
}

impl FreshnessStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisSnapshot {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub snapshot_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub query_hash: String,
    pub version_ref: String,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "dataviz_service_core::time::zulu")]
    pub expires_at: DateTime<Utc>,
    pub source_refs: Vec<String>,
    pub policy_ref: String,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Map<String, Value>>,
    pub evidence: Vec<AnalysisEvidence>,
    #[serde(default = "default_freshness")]
    pub freshness: FreshnessStatus,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub source_checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    #[serde(serialize_with = "dataviz_service_core::time::zulu_option")]
    pub source_valid_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub lineage_refs: Vec<String>,
    #[serde(default)]
    pub policy_decisions: Vec<String>,
}

fn default_schema_version() -> String {
    ANALYSIS_SCHEMA_VERSION.to_owned()
}

fn default_freshness() -> FreshnessStatus {
    FreshnessStatus::Unknown
}

impl AnalysisSnapshot {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != ANALYSIS_SCHEMA_VERSION {
            return Err(ServiceError::bad_request(
                "Unsupported snapshot schema_version.",
            ));
        }
        validate_reference(&self.snapshot_id, "snapshot_id")?;
        validate_reference(&self.tenant_id, "tenant_id")?;
        validate_reference(&self.project_id, "project_id")?;
        validate_reference(&self.version_ref, "version_ref")?;
        validate_reference(&self.policy_ref, "policy_ref")?;
        if !is_sha256_hex(&self.query_hash) {
            return Err(ServiceError::bad_request(
                "query_hash must be a 64-char lowercase SHA-256 hex.",
            ));
        }
        if self.source_refs.is_empty() {
            return Err(ServiceError::bad_request("source_refs must not be empty."));
        }
        for source_ref in &self.source_refs {
            validate_reference(source_ref, "source_ref")?;
        }
        if self.source_checked_at.is_some() != self.source_valid_until.is_some() {
            return Err(ServiceError::bad_request(
                "La frescura requiere comprobación y vigencia juntas",
            ));
        }
        if let (Some(checked), Some(valid_until)) =
            (self.source_checked_at, self.source_valid_until)
            && (checked > self.created_at || valid_until <= checked)
        {
            return Err(ServiceError::bad_request("Atestación de frescura inválida"));
        }
        if self.expires_at <= self.created_at {
            return Err(ServiceError::bad_request(
                "expires_at debe ser posterior a created_at",
            ));
        }
        let mut col_set = BTreeSet::new();
        for column in &self.columns {
            validate_reference(column, "column")?;
            if !col_set.insert(column.as_str()) {
                return Err(ServiceError::bad_request("columns contiene duplicados"));
            }
        }
        if self.rows.len() > MAX_SNAPSHOT_ROWS {
            return Err(ServiceError::bad_request("Snapshot exceeds max row count."));
        }
        for row in &self.rows {
            if row.len() != col_set.len() || !row.keys().all(|k| col_set.contains(k.as_str())) {
                return Err(ServiceError::bad_request(
                    "cada fila debe conservar las columnas del snapshot",
                ));
            }
            for value in row.values() {
                validate_scalar(value)?;
            }
        }
        if self.evidence.is_empty() {
            return Err(ServiceError::bad_request("evidence must not be empty."));
        }
        for item in &self.evidence {
            item.validate()?;
            if !self.source_refs.contains(&item.source_ref) {
                return Err(ServiceError::bad_request(
                    "evidence debe referenciar una fuente declarada",
                ));
            }
            if item.observed_at > self.created_at {
                return Err(ServiceError::bad_request(
                    "evidence cannot observe future data",
                ));
            }
        }
        for item in &self.lineage_refs {
            validate_reference(item, "lineage_ref")?;
        }
        for item in &self.policy_decisions {
            validate_reference(item, "policy_decision")?;
        }
        Ok(())
    }

    pub fn content_hash(&self) -> ServiceResult<String> {
        analysis_checksum(&json!({
            "columns": self.columns,
            "rows": self.rows,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredAnalysis {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub principal_id: String,
    pub query: Value,
    pub snapshot: AnalysisSnapshot,
    #[serde(default)]
    pub replay_of: Option<String>,
}

impl StoredAnalysis {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.schema_version != ANALYSIS_SCHEMA_VERSION {
            return Err(ServiceError::bad_request(
                "Unsupported stored analysis schema_version.",
            ));
        }
        validate_reference(&self.principal_id, "principal_id")?;
        if let Some(ref replay_of) = self.replay_of {
            validate_reference(replay_of, "replay_of")?;
        }
        self.snapshot.validate()?;
        let query = QuerySpec::from_value(&self.query)?;
        let query_hash = analysis_checksum(&query.to_value())?;
        if query_hash != self.snapshot.query_hash {
            return Err(ServiceError::bad_request(
                "La consulta persistida no coincide con su huella",
            ));
        }
        let content_hash = self.snapshot.content_hash()?;
        if self.snapshot.evidence.iter().any(|item| {
            item.content_hash != content_hash
                || item.query_ref.as_deref() != Some(self.snapshot.query_hash.as_str())
        }) {
            return Err(ServiceError::bad_request(
                "El resultado persistido no coincide con su evidencia",
            ));
        }
        Ok(())
    }

    pub fn from_json_bytes(bytes: &[u8]) -> ServiceResult<Self> {
        let record: Self = serde_json::from_slice(bytes)
            .map_err(|_| ServiceError::bad_request("Stored analysis JSON is invalid."))?;
        record.validate()?;
        Ok(record)
    }

    pub fn to_json_bytes(&self) -> ServiceResult<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(self).map_err(ServiceError::internal)
    }
}
