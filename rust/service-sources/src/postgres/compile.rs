use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{
    PhysicalField, PhysicalType, TimestampUnit, arrow_schema, canonical_json_bytes, sha256_hex,
};
use dataviz_tabular_ingest::{MAX_IMPORT_BYTES, MAX_IMPORT_ROWS, MAX_IMPORT_SECONDS};

pub const ALLOWED_OPS: &[&str] = &[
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

pub fn neutral_type(data_type: Option<&str>, udt_name: Option<&str>) -> &'static str {
    let raw = data_type.or(udt_name).unwrap_or("");
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "boolean" => "boolean",
        "bigint" | "integer" | "smallint" | "serial" | "bigserial" => "integer",
        "numeric" | "decimal" => "decimal",
        "real" | "double precision" => "float",
        "date" => "date",
        "timestamp without time zone" | "timestamp with time zone" | "time without time zone" => {
            "datetime"
        }
        "bytea" => "binary",
        "character varying" | "character" | "text" | "name" | "uuid" | "json" | "jsonb"
        | "array" => "string",
        _ => "string",
    }
}

pub fn neutral_types(sources: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for source in sources {
        out.entry(source.clone())
            .or_insert_with(|| neutral_type(Some(source.as_str()), None).to_owned());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CredentialRef {
    pub value: String,
}

impl CredentialRef {
    pub fn new(value: impl Into<String>) -> ServiceResult<Self> {
        let value = value.into();
        let bytes = value.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= 128
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
        if !valid {
            return Err(ServiceError::bad_request(
                "CredentialRef.value must be an opaque identifier (no whitespace, '=', ':' or '@').",
            ));
        }
        Ok(Self { value })
    }

    pub fn to_json_value(&self) -> Value {
        serde_json::json!({ "value": self.value })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostgresConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    pub credential_ref: CredentialRef,
    pub connect_timeout_seconds: f64,
    pub sslmode: String,
}

impl PostgresConfig {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        database: impl Into<String>,
        username: impl Into<String>,
        credential_ref: CredentialRef,
        connect_timeout_seconds: f64,
        sslmode: impl Into<String>,
    ) -> ServiceResult<Self> {
        let config = Self {
            host: host.into(),
            port,
            database: database.into(),
            username: username.into(),
            credential_ref,
            connect_timeout_seconds,
            sslmode: sslmode.into(),
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> ServiceResult<()> {
        if self.host.trim().is_empty() {
            return Err(ServiceError::bad_request("PostgresConfig.host is required"));
        }
        if self.port == 0 {
            return Err(ServiceError::bad_request(
                "PostgresConfig.port must be 1..65535",
            ));
        }
        if self.database.trim().is_empty() {
            return Err(ServiceError::bad_request(
                "PostgresConfig.database is required",
            ));
        }
        if self.username.trim().is_empty() {
            return Err(ServiceError::bad_request(
                "PostgresConfig.username is required",
            ));
        }
        if !self.connect_timeout_seconds.is_finite() || self.connect_timeout_seconds <= 0.0 {
            return Err(ServiceError::bad_request(
                "PostgresConfig.connect_timeout_seconds must be positive",
            ));
        }
        if !matches!(
            self.sslmode.as_str(),
            "disable" | "require" | "verify-ca" | "verify-full"
        ) {
            return Err(ServiceError::bad_request(
                "PostgresConfig.sslmode must explicitly select TLS verification or disable it",
            ));
        }
        Ok(())
    }

    pub fn to_json_value(&self) -> Value {
        serde_json::json!({
            "host": self.host,
            "port": self.port,
            "database": self.database,
            "username": self.username,
            "credential_ref": self.credential_ref.to_json_value(),
            "connect_timeout_seconds": self.connect_timeout_seconds,
            "sslmode": self.sslmode,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresColumnInfo {
    pub name: String,
    pub neutral_type: String,
    pub source_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresTableInfo {
    pub schema_name: String,
    pub name: String,
    pub columns: Vec<PostgresColumnInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostgresDiscovery {
    pub tables: Vec<PostgresTableInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostgresSourceProfile {
    pub tenant_id: String,
    pub project_id: String,
    pub profile_id: String,
    pub label: String,
    pub allowed_principals: BTreeSet<String>,
    pub config: PostgresConfig,
    pub schema_name: String,
    pub table_name: String,
    pub projection: Vec<PhysicalField>,
    pub max_rows: usize,
    pub max_bytes: usize,
    pub max_seconds: f64,
}

pub const EVERY_PRINCIPAL: &str = "*";

impl PostgresSourceProfile {
    pub fn admits(&self, principal_id: &str) -> bool {
        [principal_id, EVERY_PRINCIPAL]
            .iter()
            .any(|principal| self.allowed_principals.contains(*principal))
    }

    pub fn validate(&self) -> ServiceResult<()> {
        validate_profile_admission(
            self,
            MAX_IMPORT_ROWS,
            MAX_IMPORT_BYTES,
            MAX_IMPORT_SECONDS as f64,
        )?;
        let _ = arrow_schema(&self.projection)?;
        Ok(())
    }

    pub fn source_id(&self) -> ServiceResult<String> {
        let projection: Vec<Value> = self
            .projection
            .iter()
            .map(PhysicalField::to_full_json)
            .collect();
        let identity = serde_json::json!({
            "tenant": self.tenant_id,
            "project": self.project_id,
            "profile": self.profile_id,
            "config": self.config.to_json_value(),
            "schema": self.schema_name,
            "table": self.table_name,
            "projection": projection,
        });
        let bytes = canonical_json_bytes(&identity)?;
        Ok(format!("pgsrc_{}", sha256_hex(&bytes)))
    }

    pub fn available_entry(&self) -> ServiceResult<Value> {
        Ok(serde_json::json!({
            "id": self.profile_id,
            "source_id": self.source_id()?,
            "name": self.label,
            "schema": self.projection.iter().map(PhysicalField::to_full_json).collect::<Vec<_>>(),
        }))
    }
}

fn is_valid_pg_identifier(value: &str, max_len: usize) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_len
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_valid_profile_text(value: &str) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= 128
        && !value.chars().any(|ch| (ch as u32) < 32)
}

pub fn validate_profile_admission(
    profile: &PostgresSourceProfile,
    rows_ceiling: usize,
    bytes_ceiling: usize,
    seconds_ceiling: f64,
) -> ServiceResult<()> {
    profile.config.validate()?;
    if profile.config.sslmode != "verify-full" {
        return Err(ServiceError::bad_request(
            "Configured extracts require verified TLS with sslmode=verify-full",
        ));
    }
    let meta_valid = is_valid_pg_identifier(&profile.schema_name, 128)
        && is_valid_pg_identifier(&profile.table_name, 128)
        && !profile.allowed_principals.is_empty()
        && profile
            .allowed_principals
            .iter()
            .all(|principal| !principal.is_empty())
        && is_valid_profile_text(&profile.tenant_id)
        && is_valid_profile_text(&profile.project_id)
        && is_valid_profile_text(&profile.profile_id)
        && is_valid_profile_text(&profile.label)
        && (1..=128).contains(&profile.projection.len())
        && profile
            .projection
            .iter()
            .all(|field| is_valid_pg_identifier(&field.name, 128));
    if !meta_valid {
        return Err(ServiceError::bad_request(
            "Invalid configured PostgreSQL profile",
        ));
    }
    let mut seen = HashSet::with_capacity(profile.projection.len());
    for field in &profile.projection {
        let folded = dataviz_pycompat::casefold(&field.name);
        if !seen.insert(folded) {
            return Err(ServiceError::bad_request(
                "Invalid configured PostgreSQL profile",
            ));
        }
    }
    if profile.max_rows == 0
        || profile.max_rows > rows_ceiling
        || profile.max_bytes == 0
        || profile.max_bytes > bytes_ceiling
        || !profile.max_seconds.is_finite()
        || profile.max_seconds <= 0.0
        || profile.max_seconds > seconds_ceiling
        || !profile.config.connect_timeout_seconds.is_finite()
        || profile.config.connect_timeout_seconds < 1.0
        || profile.config.connect_timeout_seconds > profile.max_seconds
    {
        return Err(ServiceError::bad_request(
            "Invalid configured PostgreSQL budgets",
        ));
    }
    if profile.projection.iter().any(|field| {
        field.physical_type == PhysicalType::Float64
            || (field.physical_type == PhysicalType::Timestamp
                && field.time_unit != Some(TimestampUnit::Us))
    }) {
        return Err(ServiceError::bad_request(
            "Configured extracts require exact types and microsecond timestamps",
        ));
    }
    Ok(())
}

pub fn check_schema_drift(
    projection: &[PhysicalField],
    columns: &[PostgresColumnInfo],
) -> ServiceResult<()> {
    let discovered: HashMap<&str, &PostgresColumnInfo> = columns
        .iter()
        .map(|column| (column.name.as_str(), column))
        .collect();
    for field in projection {
        let expected_neutral = match field.physical_type {
            PhysicalType::Int64 => "integer",
            PhysicalType::String => "string",
            PhysicalType::Decimal => "decimal",
            PhysicalType::Boolean => "boolean",
            PhysicalType::Date => "date",
            PhysicalType::Timestamp => "datetime",
            PhysicalType::Float64 => {
                return Err(ServiceError::bad_request(
                    "Configured source schema drift detected.",
                ));
            }
        };
        let Some(column) = discovered.get(field.name.as_str()) else {
            return Err(ServiceError::bad_request(
                "Configured source schema drift detected.",
            ));
        };
        if column.neutral_type != expected_neutral || column.nullable != Some(field.nullable) {
            return Err(ServiceError::bad_request(
                "Configured source schema drift detected.",
            ));
        }
        if field.physical_type == PhysicalType::Decimal
            && (column.precision != field.precision || column.scale != field.scale)
        {
            return Err(ServiceError::bad_request(
                "Configured source schema drift detected.",
            ));
        }
        if field.physical_type == PhysicalType::Timestamp {
            let expected_source = if field.timezone.is_some() {
                "timestamp with time zone"
            } else {
                "timestamp without time zone"
            };
            if column.source_type != expected_source {
                return Err(ServiceError::bad_request(
                    "Configured source schema drift detected.",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn needs_text_cast(field: &PhysicalField, columns: &[PostgresColumnInfo]) -> bool {
    field.physical_type == PhysicalType::String
        && columns.iter().any(|column| {
            column.name == field.name
                && !matches!(
                    column.source_type.as_str(),
                    "text" | "character varying" | "character" | "name"
                )
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expression {
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub has_children: bool,
}

impl Expression {
    pub fn field_ref(name: impl Into<String>) -> Self {
        Self {
            kind: "field_ref".into(),
            name: name.into(),
            has_children: false,
        }
    }

    pub fn is_field_ref(&self) -> bool {
        self.kind == "field_ref" && !self.has_children
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectItem {
    pub expression: Expression,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub as_text: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PredicateValue {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    String(String),
}

impl PredicateValue {
    fn as_like_text(&self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Bool(flag) => Some(if *flag { "True" } else { "False" }.into()),
            Self::Int64(num) => Some(num.to_string()),
            Self::Float64(num) => Some(dataviz_pycompat::float_repr(*num)),
            Self::String(text) => Some(text.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Predicate {
    pub op: String,
    pub expression: Expression,
    pub values: Vec<PredicateValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortKey {
    pub expression: Expression,
    pub direction: SortDirection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuerySpec {
    pub from_datasource: String,
    pub select: Vec<SelectItem>,
    #[serde(default)]
    pub filters: Vec<Predicate>,
    #[serde(default)]
    pub selections: Vec<Predicate>,
    #[serde(default)]
    pub group_by: bool,
    #[serde(default)]
    pub sort_by: Vec<SortKey>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledQuery {
    pub sql: String,
    pub sql_percent: String,
    pub params: Vec<PredicateValue>,
    pub output_names: Vec<String>,
}

pub fn quote_identifier(identifier: &str, label: &str) -> ServiceResult<String> {
    let parts: Vec<&str> = identifier.split('.').collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| !is_valid_pg_identifier(part, usize::MAX))
    {
        return Err(unsupported_query(format!(
            "invalid {label} identifier {identifier:?}; only [A-Za-z_][A-Za-z0-9_]* segments are allowed (no raw SQL)"
        )));
    }
    Ok(parts
        .into_iter()
        .map(|part| format!("\"{part}\""))
        .collect::<Vec<_>>()
        .join("."))
}

pub fn quote_column(column: &str) -> ServiceResult<String> {
    if column.contains('.') {
        return Err(unsupported_query(format!(
            "column reference {column:?} must be unqualified"
        )));
    }
    quote_identifier(column, "column")
}

pub fn like_value_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn output_column_names(spec: &QuerySpec) -> Vec<String> {
    spec.select
        .iter()
        .map(|item| {
            if !item.alias.is_empty() {
                item.alias.clone()
            } else if item.expression.is_field_ref() {
                item.expression.name.clone()
            } else {
                "column".into()
            }
        })
        .collect()
}

fn unsupported_query(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 400, "POSTGRES_UNSUPPORTED_QUERY")
}

pub fn compile_query(spec: &QuerySpec, row_cap: Option<i64>) -> ServiceResult<CompiledQuery> {
    let table = quote_identifier(&spec.from_datasource, "datasource")?;
    if spec.select.is_empty() {
        return Err(unsupported_query(
            "policy requires an explicit select list (SELECT * is not allowed)",
        ));
    }
    let output_names = output_column_names(spec);
    let mut seen_labels = HashSet::with_capacity(output_names.len());
    for name in &output_names {
        if !seen_labels.insert(name.as_str()) {
            return Err(unsupported_query("duplicate output column labels"));
        }
        if name.contains('\0') || name.len() > 63 {
            return Err(unsupported_query(
                "output labels must contain no NUL and be at most 63 UTF-8 bytes",
            ));
        }
    }
    let mut select_pg = Vec::with_capacity(spec.select.len());
    let mut select_pct = Vec::with_capacity(spec.select.len());
    for item in &spec.select {
        if !item.expression.is_field_ref() {
            return Err(unsupported_query(
                "only plain field_ref select items are supported (aggregations and expressions are fail-closed unsupported)",
            ));
        }
        let col = quote_column(&item.expression.name)?;
        let value = if item.as_text {
            format!("{col}::text")
        } else {
            col.clone()
        };
        if item.alias.is_empty() {
            let selected = if item.as_text {
                format!("{value} AS {col}")
            } else {
                value
            };
            select_pg.push(selected.clone());
            select_pct.push(selected);
        } else {
            let pg_alias = item.alias.replace('"', "\"\"");
            let pct_alias = pg_alias.replace('%', "%%");
            select_pg.push(format!("{value} AS \"{pg_alias}\""));
            select_pct.push(format!("{value} AS \"{pct_alias}\""));
        }
    }

    let mut where_pg = Vec::new();
    let mut where_pct = Vec::new();
    let mut params = Vec::new();
    let mut next_param = 1usize;
    for predicate in spec.filters.iter().chain(spec.selections.iter()) {
        let (frag_pg, frag_pct, frag_params) = compile_predicate(predicate, &mut next_param)?;
        where_pg.push(frag_pg);
        where_pct.push(frag_pct);
        params.extend(frag_params);
    }

    let mut sql = format!("SELECT {} FROM {table}", select_pg.join(", "));
    let mut sql_percent = format!("SELECT {} FROM {table}", select_pct.join(", "));
    if !where_pg.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_pg.join(" AND "));
        sql_percent.push_str(" WHERE ");
        sql_percent.push_str(&where_pct.join(" AND "));
    }
    if spec.group_by {
        return Err(unsupported_query(
            "group_by is fail-closed unsupported (aggregation pushdown=false)",
        ));
    }
    if !spec.sort_by.is_empty() {
        let mut order = Vec::with_capacity(spec.sort_by.len());
        for key in &spec.sort_by {
            if !key.expression.is_field_ref() {
                return Err(unsupported_query(
                    "sort_by must reference a plain field_ref",
                ));
            }
            let dir = match key.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            order.push(format!("{} {dir}", quote_column(&key.expression.name)?));
        }
        let clause = order.join(", ");
        sql.push_str(" ORDER BY ");
        sql.push_str(&clause);
        sql_percent.push_str(" ORDER BY ");
        sql_percent.push_str(&clause);
    }
    let effective_limit = match (spec.limit, row_cap) {
        (Some(limit), Some(cap)) if limit > cap => Some(cap),
        (None, Some(cap)) => Some(cap),
        (limit, _) => limit,
    };
    if let Some(limit) = effective_limit {
        if limit < 0 {
            return Err(unsupported_query(format!(
                "limit must be a non-negative int, got {limit}"
            )));
        }
        sql.push_str(&format!(" LIMIT ${next_param}"));
        sql_percent.push_str(" LIMIT %s");
        params.push(PredicateValue::Int64(limit));
    }
    Ok(CompiledQuery {
        sql,
        sql_percent,
        params,
        output_names,
    })
}

fn compile_predicate(
    predicate: &Predicate,
    next_param: &mut usize,
) -> ServiceResult<(String, String, Vec<PredicateValue>)> {
    if !ALLOWED_OPS.contains(&predicate.op.as_str()) {
        return Err(unsupported_query(format!(
            "operator {:?} is not in the allowlist",
            predicate.op
        )));
    }
    if !predicate.expression.is_field_ref() {
        return Err(unsupported_query(
            "predicates must reference a plain field_ref",
        ));
    }
    let col = quote_column(&predicate.expression.name)?;
    let op = predicate.op.as_str();
    let take_slot = |next: &mut usize| {
        let slot = *next;
        *next += 1;
        format!("${slot}")
    };
    match op {
        "eq" | "ne" | "gt" | "gte" | "lt" | "lte" => {
            if predicate.values.len() != 1 {
                return Err(unsupported_query(format!(
                    "{op} requires exactly one value"
                )));
            }
            let symbol = match op {
                "eq" => "=",
                "ne" => "<>",
                "gt" => ">",
                "gte" => ">=",
                "lt" => "<",
                "lte" => "<=",
                other => {
                    return Err(unsupported_query(format!(
                        "operator {other:?} is not supported by the postgres query compiler"
                    )));
                }
            };
            let p = take_slot(next_param);
            Ok((
                format!("{col} {symbol} {p}"),
                format!("{col} {symbol} %s"),
                predicate.values.clone(),
            ))
        }
        "in" | "not_in" => {
            if predicate.values.is_empty() {
                return Err(unsupported_query(
                    "set membership requires at least one value",
                ));
            }
            let kw = if op == "in" { "IN" } else { "NOT IN" };
            let pg_slots: Vec<String> = predicate
                .values
                .iter()
                .map(|_| take_slot(next_param))
                .collect();
            let pct_slots: Vec<&str> = predicate.values.iter().map(|_| "%s").collect();
            Ok((
                format!("{col} {kw} ({})", pg_slots.join(", ")),
                format!("{col} {kw} ({})", pct_slots.join(", ")),
                predicate.values.clone(),
            ))
        }
        "between" => {
            if predicate.values.len() != 2 {
                return Err(unsupported_query("between requires exactly two values"));
            }
            let p1 = take_slot(next_param);
            let p2 = take_slot(next_param);
            Ok((
                format!("{col} BETWEEN {p1} AND {p2}"),
                format!("{col} BETWEEN %s AND %s"),
                predicate.values.clone(),
            ))
        }
        "is_null" => Ok((
            format!("{col} IS NULL"),
            format!("{col} IS NULL"),
            Vec::new(),
        )),
        "is_not_null" => Ok((
            format!("{col} IS NOT NULL"),
            format!("{col} IS NOT NULL"),
            Vec::new(),
        )),
        "contains" | "not_contains" | "starts_with" | "not_starts_with" | "ends_with"
        | "not_ends_with" => {
            if predicate.values.len() != 1 {
                return Err(unsupported_query(format!(
                    "{op} requires exactly one non-null value"
                )));
            }
            let Some(raw) = predicate.values[0].as_like_text() else {
                return Err(unsupported_query(format!(
                    "{op} requires exactly one non-null value"
                )));
            };
            let escaped = like_value_escape(&raw);
            let pattern = match op {
                "contains" | "not_contains" => format!("%{escaped}%"),
                "starts_with" | "not_starts_with" => format!("{escaped}%"),
                _ => format!("%{escaped}"),
            };
            let kw = if op.starts_with("not_") {
                "NOT LIKE"
            } else {
                "LIKE"
            };
            let p = take_slot(next_param);
            Ok((
                format!("{col} {kw} {p} ESCAPE '\\'"),
                format!("{col} {kw} %s ESCAPE '\\'"),
                vec![PredicateValue::String(pattern)],
            ))
        }
        _ => Err(unsupported_query(format!(
            "operator {op:?} is not supported by the postgres query compiler"
        ))),
    }
}
