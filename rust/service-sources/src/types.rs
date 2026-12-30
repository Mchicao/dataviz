use std::collections::BTreeMap;
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_array::array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array, StringArray,
    TimestampMicrosecondArray, TimestampNanosecondArray,
};
use arrow_schema::{DataType, Field, Schema, TimeUnit as ArrowTimeUnit};
use async_trait::async_trait;
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};

pub const UNIX_EPOCH_CE_DAYS: i32 = 719_163;
pub const CANONICAL_FRAME_MAGIC: &[u8] = b"dataviz-dataset-v1\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalType {
    Boolean,
    Int64,
    Float64,
    Decimal,
    String,
    Date,
    Timestamp,
}

impl PhysicalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Int64 => "int64",
            Self::Float64 => "float64",
            Self::Decimal => "decimal",
            Self::String => "string",
            Self::Date => "date",
            Self::Timestamp => "timestamp",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "boolean" => Some(Self::Boolean),
            "int64" => Some(Self::Int64),
            "float64" => Some(Self::Float64),
            "decimal" => Some(Self::Decimal),
            "string" => Some(Self::String),
            "date" => Some(Self::Date),
            "timestamp" => Some(Self::Timestamp),
            _ => None,
        }
    }

    pub fn to_ingest(self) -> Option<dataviz_tabular_ingest::PhysicalType> {
        match self {
            Self::String => Some(dataviz_tabular_ingest::PhysicalType::String),
            Self::Int64 => Some(dataviz_tabular_ingest::PhysicalType::Int64),
            Self::Decimal => Some(dataviz_tabular_ingest::PhysicalType::Decimal),
            Self::Boolean => Some(dataviz_tabular_ingest::PhysicalType::Boolean),
            Self::Date => Some(dataviz_tabular_ingest::PhysicalType::Date),
            Self::Float64 | Self::Timestamp => None,
        }
    }

    pub fn from_ingest(value: dataviz_tabular_ingest::PhysicalType) -> Self {
        match value {
            dataviz_tabular_ingest::PhysicalType::String => Self::String,
            dataviz_tabular_ingest::PhysicalType::Int64 => Self::Int64,
            dataviz_tabular_ingest::PhysicalType::Decimal => Self::Decimal,
            dataviz_tabular_ingest::PhysicalType::Boolean => Self::Boolean,
            dataviz_tabular_ingest::PhysicalType::Date => Self::Date,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimestampUnit {
    Us,
    Ns,
}

impl TimestampUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Ns => "ns",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalField {
    pub name: String,
    pub physical_type: PhysicalType,
    pub nullable: bool,
    pub precision: Option<u8>,
    pub scale: Option<u8>,
    pub time_unit: Option<TimestampUnit>,
    pub timezone: Option<String>,
}

impl PhysicalField {
    pub fn new(name: impl Into<String>, physical_type: PhysicalType, nullable: bool) -> Self {
        Self {
            name: name.into(),
            physical_type,
            nullable,
            precision: None,
            scale: None,
            time_unit: None,
            timezone: None,
        }
    }

    pub fn decimal(name: impl Into<String>, nullable: bool, precision: u8, scale: u8) -> Self {
        Self {
            name: name.into(),
            physical_type: PhysicalType::Decimal,
            nullable,
            precision: Some(precision),
            scale: Some(scale),
            time_unit: None,
            timezone: None,
        }
    }

    pub fn timestamp(
        name: impl Into<String>,
        nullable: bool,
        time_unit: TimestampUnit,
        timezone: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            physical_type: PhysicalType::Timestamp,
            nullable,
            precision: None,
            scale: None,
            time_unit: Some(time_unit),
            timezone,
        }
    }

    pub fn validate(&self) -> ServiceResult<()> {
        if self.name.is_empty() {
            return Err(ServiceError::bad_request("Invalid physical field"));
        }
        if self.physical_type == PhysicalType::Decimal {
            let (Some(precision), Some(scale)) = (self.precision, self.scale) else {
                return Err(ServiceError::bad_request("Invalid decimal precision/scale"));
            };
            if !(1..=38).contains(&precision) || scale > precision {
                return Err(ServiceError::bad_request("Invalid decimal precision/scale"));
            }
        } else if self.precision.is_some() || self.scale.is_some() {
            return Err(ServiceError::bad_request(
                "Only decimal fields declare precision/scale",
            ));
        }
        if self.physical_type == PhysicalType::Timestamp {
            if self.time_unit.is_none() {
                return Err(ServiceError::bad_request("Invalid timestamp semantics"));
            }
            if let Some(tz) = &self.timezone
                && tz != "UTC"
            {
                return Err(ServiceError::bad_request("Invalid timestamp semantics"));
            }
        } else if self.time_unit.is_some() || self.timezone.is_some() {
            return Err(ServiceError::bad_request(
                "Only timestamps declare time unit/timezone",
            ));
        }
        Ok(())
    }

    pub fn to_ingest(&self) -> ServiceResult<dataviz_tabular_ingest::PhysicalField> {
        let physical_type = self.physical_type.to_ingest().ok_or_else(|| {
            ServiceError::bad_request("Unsupported CSV column type for native ingest.")
        })?;
        Ok(dataviz_tabular_ingest::PhysicalField {
            name: self.name.clone(),
            physical_type,
            nullable: self.nullable,
            precision: self.precision,
            scale: self.scale,
        })
    }

    pub fn from_ingest(field: &dataviz_tabular_ingest::PhysicalField) -> Self {
        Self {
            name: field.name.clone(),
            physical_type: PhysicalType::from_ingest(field.physical_type),
            nullable: field.nullable,
            precision: field.precision,
            scale: field.scale,
            time_unit: None,
            timezone: None,
        }
    }

    pub fn to_compact_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("name".into(), Value::String(self.name.clone()));
        map.insert(
            "physical_type".into(),
            Value::String(self.physical_type.as_str().into()),
        );
        map.insert("nullable".into(), Value::Bool(self.nullable));
        if let Some(precision) = self.precision {
            map.insert("precision".into(), Value::from(precision));
        }
        if let Some(scale) = self.scale {
            map.insert("scale".into(), Value::from(scale));
        }
        if let Some(time_unit) = self.time_unit {
            map.insert("time_unit".into(), Value::String(time_unit.as_str().into()));
        }
        if let Some(timezone) = &self.timezone {
            map.insert("timezone".into(), Value::String(timezone.clone()));
        }
        Value::Object(map)
    }

    pub fn to_full_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("name".into(), Value::String(self.name.clone()));
        map.insert(
            "physical_type".into(),
            Value::String(self.physical_type.as_str().into()),
        );
        map.insert("nullable".into(), Value::Bool(self.nullable));
        map.insert(
            "precision".into(),
            self.precision.map_or(Value::Null, Value::from),
        );
        map.insert("scale".into(), self.scale.map_or(Value::Null, Value::from));
        map.insert(
            "time_unit".into(),
            self.time_unit
                .map_or(Value::Null, |u| Value::String(u.as_str().into())),
        );
        map.insert(
            "timezone".into(),
            self.timezone
                .as_ref()
                .map_or(Value::Null, |tz| Value::String(tz.clone())),
        );
        Value::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetFileReference {
    pub reference: String,
    pub sha256: String,
    pub bytes: u64,
    pub rows: u64,
}

impl DatasetFileReference {
    pub fn validate(&self) -> ServiceResult<()> {
        validate_sha256(&self.sha256)?;
        if self.reference.is_empty() || self.bytes == 0 {
            return Err(ServiceError::bad_request("Invalid dataset file reference"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub tenant_id: String,
    pub datasource: String,
    pub schema: Vec<PhysicalField>,
    pub logical_content_sha256: String,
    pub files: Vec<DatasetFileReference>,
    pub total_rows: u64,
    pub provenance_references: Vec<String>,
    #[serde(default = "default_one")]
    pub format_version: u32,
    #[serde(default = "default_one")]
    pub encoding_version: u32,
    #[serde(default = "default_one")]
    pub canonicalization_version: u32,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default = "default_codec")]
    pub codec: String,
}

fn default_one() -> u32 {
    1
}

fn default_format() -> String {
    "parquet".into()
}

fn default_codec() -> String {
    "zstd".into()
}

impl DatasetManifest {
    pub fn digest(&self) -> ServiceResult<String> {
        let value = serde_json::to_value(self).map_err(ServiceError::internal)?;
        let bytes = canonical_json_bytes(&value)?;
        Ok(sha256_hex(&bytes))
    }

    pub fn validate(&self) -> ServiceResult<()> {
        validate_sha256(&self.logical_content_sha256)?;
        if self.tenant_id.is_empty() || self.datasource.is_empty() || self.schema.is_empty() {
            return Err(ServiceError::bad_request(
                "Dataset manifest identity/schema/files required",
            ));
        }
        for field in &self.schema {
            field.validate()?;
        }
        for file in &self.files {
            file.validate()?;
        }
        if self.provenance_references.iter().any(String::is_empty) {
            return Err(ServiceError::bad_request("Empty provenance reference"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedSnapshot {
    pub manifest: DatasetManifest,
    pub manifest_sha256: String,
    pub manifest_key: String,
    pub dataset_name: String,
}

#[derive(Debug, Clone)]
pub struct TypedTable {
    pub name: String,
    pub schema: Vec<PhysicalField>,
    pub arrow_schema: Arc<Schema>,
    pub batches: Vec<RecordBatch>,
    pub row_count: usize,
}

impl TypedTable {
    pub fn from_batches(
        name: impl Into<String>,
        schema: Vec<PhysicalField>,
        batches: Vec<RecordBatch>,
    ) -> ServiceResult<Self> {
        let built_schema = Arc::new(arrow_schema(&schema)?);
        let mut row_count = 0usize;
        for batch in &batches {
            validate_batch(batch, &built_schema)?;
            row_count = row_count.saturating_add(batch.num_rows());
        }
        Ok(Self {
            name: name.into(),
            schema,
            arrow_schema: built_schema,
            batches,
            row_count,
        })
    }

    pub fn column_names(&self) -> Vec<String> {
        self.schema.iter().map(|field| field.name.clone()).collect()
    }
}

fn validate_batch(batch: &RecordBatch, built_schema: &Schema) -> ServiceResult<()> {
    if batch.schema().fields().len() != built_schema.fields().len() {
        return Err(ServiceError::bad_request(
            "RecordBatch column count does not match schema.",
        ));
    }
    for (actual, expected) in batch
        .schema()
        .fields()
        .iter()
        .zip(built_schema.fields().iter())
    {
        if actual.name() != expected.name() || actual.data_type() != expected.data_type() {
            return Err(ServiceError::bad_request(
                "RecordBatch schema does not match declared physical schema.",
            ));
        }
    }
    Ok(())
}

pub fn arrow_schema(schema: &[PhysicalField]) -> ServiceResult<Schema> {
    let mut fields = Vec::with_capacity(schema.len());
    for field in schema {
        field.validate()?;
        let dtype = match field.physical_type {
            PhysicalType::Boolean => DataType::Boolean,
            PhysicalType::Int64 => DataType::Int64,
            PhysicalType::Float64 => DataType::Float64,
            PhysicalType::String => DataType::Utf8,
            PhysicalType::Date => DataType::Date32,
            PhysicalType::Decimal => {
                let precision = field
                    .precision
                    .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
                let scale = field
                    .scale
                    .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
                let scale_i8 = i8::try_from(scale)
                    .map_err(|_| ServiceError::bad_request("Invalid decimal precision/scale"))?;
                DataType::Decimal128(precision, scale_i8)
            }
            PhysicalType::Timestamp => {
                let unit = match field
                    .time_unit
                    .ok_or_else(|| ServiceError::bad_request("Invalid timestamp semantics"))?
                {
                    TimestampUnit::Us => ArrowTimeUnit::Microsecond,
                    TimestampUnit::Ns => ArrowTimeUnit::Nanosecond,
                };
                let tz = field.timezone.clone().map(Arc::<str>::from);
                DataType::Timestamp(unit, tz)
            }
        };
        fields.push(Field::new(&field.name, dtype, field.nullable));
    }
    Ok(Schema::new(fields))
}

pub fn budget_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 413, "TABULAR_BUDGET_EXCEEDED")
}

pub fn source_read_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 502, "SOURCE_READ_ERROR")
}

pub fn runtime_materialization_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 500, "RUNTIME_MATERIALIZATION_ERROR")
}

pub fn preparation_unavailable_error(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 503, "PREPARATION_UNAVAILABLE")
}

pub fn validate_sha256(value: &str) -> ServiceResult<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ServiceError::bad_request("Invalid SHA-256 digest"));
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn draft_version_id(project_id: &str, idempotency_key: &str) -> String {
    let digest = sha256_hex(format!("{project_id}:{idempotency_key}").as_bytes());
    format!("import-{}", &digest[..32])
}

pub fn binding_digest(bindings: &[(String, String, String)]) -> ServiceResult<String> {
    let rows: Vec<Value> = bindings
        .iter()
        .map(|(datasource, manifest_sha256, dataset_name)| {
            Value::Array(vec![
                Value::String(datasource.clone()),
                Value::String(manifest_sha256.clone()),
                Value::String(dataset_name.clone()),
            ])
        })
        .collect();
    let bytes = canonical_json_bytes(&Value::Array(rows))?;
    Ok(sha256_hex(&bytes))
}

pub fn canonical_json_bytes(value: &Value) -> ServiceResult<Vec<u8>> {
    let mut out = Vec::new();
    write_canonical_json(value, &mut out)?;
    Ok(out)
}

fn write_canonical_json(value: &Value, out: &mut Vec<u8>) -> ServiceResult<()> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => write_canonical_number(number, out)?,
        Value::String(text) => write_json_string(text, out),
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(key, val)| (key.as_str(), val)).collect();
            out.push(b'{');
            for (index, (key, val)) in sorted.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_json_string(key, out);
                out.push(b':');
                write_canonical_json(val, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn write_canonical_number(number: &Number, out: &mut Vec<u8>) -> ServiceResult<()> {
    let text = number.to_string();
    if text.contains('.') || text.contains('e') || text.contains('E') {
        let parsed = text
            .parse::<f64>()
            .map_err(|_| ServiceError::bad_request("Invalid JSON number."))?;
        if !parsed.is_finite() {
            return Err(ServiceError::bad_request(
                "Out of range float values are not JSON compliant.",
            ));
        }
        out.extend_from_slice(dataviz_pycompat::float_repr(parsed).as_bytes());
    } else {
        out.extend_from_slice(text.as_bytes());
    }
    Ok(())
}

fn write_json_string(text: &str, out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    for byte in text.bytes() {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x09 => out.extend_from_slice(b"\\t"),
            0x0a => out.extend_from_slice(b"\\n"),
            0x0c => out.extend_from_slice(b"\\f"),
            0x0d => out.extend_from_slice(b"\\r"),
            0x00..=0x1f => {
                out.extend_from_slice(&[
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(byte >> 4) as usize],
                    HEX[(byte & 0x0f) as usize],
                ]);
            }
            _ => out.push(byte),
        }
    }
    out.push(b'"');
}

pub fn format_decimal_i128(value: i128, scale: u8) -> String {
    if value == 0 {
        return if scale == 0 {
            "0".into()
        } else {
            format!("0.{}", "0".repeat(usize::from(scale)))
        };
    }
    let negative = value < 0;
    let mag = value.unsigned_abs();
    let sign = if negative { "-" } else { "" };
    if scale == 0 {
        return format!("{sign}{mag}");
    }
    let div = 10_u128.pow(u32::from(scale));
    let whole = mag / div;
    let frac = mag % div;
    let width = usize::from(scale);
    format!("{sign}{whole}.{frac:0width$}")
}

pub fn format_date_days(days_since_epoch: i32) -> ServiceResult<String> {
    let ce_days = days_since_epoch
        .checked_add(UNIX_EPOCH_CE_DAYS)
        .ok_or_else(|| {
            ServiceError::bad_request("Date outside the representable calendar range")
        })?;
    let date = NaiveDate::from_num_days_from_ce_opt(ce_days).ok_or_else(|| {
        ServiceError::bad_request("Date outside the representable calendar range")
    })?;
    let year = date.year();
    if !(1..=9999).contains(&year) {
        return Err(ServiceError::bad_request(
            "Date outside the representable calendar range",
        ));
    }
    Ok(format!("{year:04}-{:02}-{:02}", date.month(), date.day()))
}

pub fn format_timestamp_scalar(
    utc_naive: NaiveDateTime,
    unit: TimestampUnit,
    aware: bool,
) -> ServiceResult<String> {
    let year = utc_naive.year();
    if !(1..=9999).contains(&year) {
        return Err(ServiceError::bad_request(
            "Timestamp outside the representable calendar range",
        ));
    }
    let nanos = utc_naive.nanosecond();
    let frac = match unit {
        TimestampUnit::Us => {
            if !nanos.is_multiple_of(1000) {
                return Err(ServiceError::bad_request("Timestamp precision loss"));
            }
            format!("{:06}", nanos / 1000)
        }
        TimestampUnit::Ns => format!("{nanos:09}"),
    };
    let suffix = if aware { "Z" } else { "" };
    Ok(format!(
        "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{frac}{suffix}",
        utc_naive.month(),
        utc_naive.day(),
        utc_naive.hour(),
        utc_naive.minute(),
        utc_naive.second(),
    ))
}

pub fn canonical_schema_frame(schema: &[PhysicalField]) -> ServiceResult<Vec<u8>> {
    let fields: Vec<Value> = schema.iter().map(PhysicalField::to_full_json).collect();
    let schema_bytes = canonical_json_bytes(&Value::Array(fields))?;
    let mut frame = Vec::with_capacity(8 + schema_bytes.len());
    frame.extend_from_slice(&(schema_bytes.len() as u64).to_be_bytes());
    frame.extend_from_slice(&schema_bytes);
    Ok(frame)
}

pub fn canonical_frames_header_len(schema: &[PhysicalField]) -> ServiceResult<usize> {
    let schema_frame = canonical_schema_frame(schema)?;
    Ok(CANONICAL_FRAME_MAGIC.len() + schema_frame.len())
}

pub fn canonical_frames_digest(
    schema: &[PhysicalField],
    batches: &[RecordBatch],
) -> ServiceResult<(String, usize)> {
    digest_batches(schema, batches.iter().map(Ok), None).map(|(hash, bytes, _)| (hash, bytes))
}

pub fn stored_frames_digest(
    schema: &[PhysicalField],
    stored: &[PhysicalField],
    batches: impl IntoIterator<Item = ServiceResult<RecordBatch>>,
) -> ServiceResult<(String, usize)> {
    digest_batches(schema, batches, Some(arrow_schema(stored)?)).map(|(hash, _, rows)| (hash, rows))
}

fn digest_batches<B: std::borrow::Borrow<RecordBatch>>(
    schema: &[PhysicalField],
    batches: impl IntoIterator<Item = ServiceResult<B>>,
    stored: Option<Schema>,
) -> ServiceResult<(String, usize, usize)> {
    let mut rows = 0usize;
    let mut hasher = Sha256::new();
    let mut total_bytes = 0usize;
    hasher.update(CANONICAL_FRAME_MAGIC);
    total_bytes = total_bytes.saturating_add(CANONICAL_FRAME_MAGIC.len());
    let schema_frame = canonical_schema_frame(schema)?;
    hasher.update(&schema_frame);
    total_bytes = total_bytes.saturating_add(schema_frame.len());
    let mut row_buf = Vec::new();
    for batch in batches {
        let batch = batch?;
        let batch = batch.borrow();
        if let Some(expected) = &stored {
            validate_batch(batch, expected)?;
        }
        rows = rows.saturating_add(batch.num_rows());
        total_bytes = total_bytes.saturating_add(hash_batch_frames(
            schema,
            batch,
            &mut hasher,
            &mut row_buf,
        )?);
    }
    Ok((hex::encode(hasher.finalize()), total_bytes, rows))
}

pub fn hash_batch_canonical_bytes(
    schema: &[PhysicalField],
    batch: &RecordBatch,
) -> ServiceResult<usize> {
    let mut hasher = Sha256::new();
    let mut row_buf = Vec::new();
    hash_batch_frames(schema, batch, &mut hasher, &mut row_buf)
}

fn hash_batch_frames(
    schema: &[PhysicalField],
    batch: &RecordBatch,
    hasher: &mut Sha256,
    row_buf: &mut Vec<u8>,
) -> ServiceResult<usize> {
    if batch.num_columns() != schema.len() {
        return Err(ServiceError::bad_request("Dataset row/schema mismatch"));
    }
    let mut total_bytes = 0usize;
    for row_idx in 0..batch.num_rows() {
        row_buf.clear();
        row_buf.push(b'[');
        for (col_idx, field) in schema.iter().enumerate() {
            if col_idx > 0 {
                row_buf.push(b',');
            }
            let column = batch.column(col_idx);
            if column.is_null(row_idx) {
                if !field.nullable {
                    return Err(ServiceError::bad_request(format!(
                        "Non-nullable field {:?}",
                        field.name
                    )));
                }
                row_buf.extend_from_slice(b"null");
                continue;
            }
            write_arrow_canonical_cell(field, column.as_ref(), row_idx, row_buf)?;
        }
        row_buf.push(b']');
        let len_prefix = (row_buf.len() as u64).to_be_bytes();
        hasher.update(len_prefix);
        hasher.update(&*row_buf);
        total_bytes = total_bytes
            .saturating_add(len_prefix.len())
            .saturating_add(row_buf.len());
    }
    Ok(total_bytes)
}

fn write_arrow_canonical_cell(
    field: &PhysicalField,
    column: &dyn Array,
    row_idx: usize,
    out: &mut Vec<u8>,
) -> ServiceResult<()> {
    match field.physical_type {
        PhysicalType::Boolean => {
            let arr = column
                .as_any()
                .downcast_ref::<BooleanArray>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with boolean"))?;
            out.extend_from_slice(if arr.value(row_idx) {
                b"true"
            } else {
                b"false"
            });
        }
        PhysicalType::Int64 => {
            let arr = column
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with int64"))?;
            write_json_string(&arr.value(row_idx).to_string(), out);
        }
        PhysicalType::Float64 => {
            let arr = column
                .as_any()
                .downcast_ref::<Float64Array>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with float64"))?;
            let val = arr.value(row_idx);
            if !val.is_finite() {
                return Err(ServiceError::bad_request("Non-finite float"));
            }
            let normalized = if val == 0.0 { 0.0 } else { val };
            write_json_string(&hex::encode(normalized.to_be_bytes()), out);
        }
        PhysicalType::Decimal => {
            let arr = column
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with decimal"))?;
            let scale = field
                .scale
                .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            let precision = field
                .precision
                .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            let val = arr.value(row_idx);
            let limit = 10_i128.checked_pow(u32::from(precision));
            if let Some(bound) = limit
                && val.unsigned_abs() >= bound.unsigned_abs()
            {
                return Err(ServiceError::bad_request(
                    "Decimal precision/scale overflow",
                ));
            }
            write_json_string(&format_decimal_i128(val, scale), out);
        }
        PhysicalType::String => {
            let arr = column
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with string"))?;
            write_json_string(arr.value(row_idx), out);
        }
        PhysicalType::Date => {
            let arr = column
                .as_any()
                .downcast_ref::<Date32Array>()
                .ok_or_else(|| ServiceError::bad_request("Value incompatible with date"))?;
            write_json_string(&format_date_days(arr.value(row_idx))?, out);
        }
        PhysicalType::Timestamp => {
            let unit = field
                .time_unit
                .ok_or_else(|| ServiceError::bad_request("Invalid timestamp semantics"))?;
            let aware = field.timezone.as_deref() == Some("UTC");
            let dt = match unit {
                TimestampUnit::Us => {
                    let arr = column
                        .as_any()
                        .downcast_ref::<TimestampMicrosecondArray>()
                        .ok_or_else(|| {
                            ServiceError::bad_request("Value incompatible with timestamp")
                        })?;
                    let micros = arr.value(row_idx);
                    let secs = micros.div_euclid(1_000_000);
                    let rem_us = micros.rem_euclid(1_000_000) as u32;
                    chrono::DateTime::from_timestamp(secs, rem_us * 1000)
                        .map(|d| d.naive_utc())
                        .ok_or_else(|| {
                            ServiceError::bad_request(
                                "Timestamp outside the representable calendar range",
                            )
                        })?
                }
                TimestampUnit::Ns => {
                    let arr = column
                        .as_any()
                        .downcast_ref::<TimestampNanosecondArray>()
                        .ok_or_else(|| {
                            ServiceError::bad_request("Value incompatible with timestamp")
                        })?;
                    let nanos = arr.value(row_idx);
                    let secs = nanos.div_euclid(1_000_000_000);
                    let rem_ns = nanos.rem_euclid(1_000_000_000) as u32;
                    chrono::DateTime::from_timestamp(secs, rem_ns)
                        .map(|d| d.naive_utc())
                        .ok_or_else(|| {
                            ServiceError::bad_request(
                                "Timestamp outside the representable calendar range",
                            )
                        })?
                }
            };
            write_json_string(&format_timestamp_scalar(dt, unit, aware)?, out);
        }
    }
    Ok(())
}

pub fn uuid_v5_url(name: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, name.as_bytes())
        .hyphenated()
        .to_string()
}

pub fn is_pgsrc_id(datasource: &str) -> bool {
    datasource
        .strip_prefix("pgsrc_")
        .is_some_and(|hex| validate_sha256(hex).is_ok())
}

pub fn is_valid_source_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= 128
        && !name.chars().any(|ch| (ch as u32) < 32)
}

#[async_trait]
pub trait AuthorizeGuard: Send + Sync {
    async fn authorize(&self) -> ServiceResult<()>;
}

#[async_trait]
pub trait CancelGuard: Send + Sync {
    async fn is_cancelled(&self) -> bool;
}

pub struct SyncAuthorizeGuard<F>(pub F)
where
    F: Fn() -> ServiceResult<()> + Send + Sync;

#[async_trait]
impl<F> AuthorizeGuard for SyncAuthorizeGuard<F>
where
    F: Fn() -> ServiceResult<()> + Send + Sync,
{
    async fn authorize(&self) -> ServiceResult<()> {
        (self.0)()
    }
}

pub struct SyncCancelGuard<F>(pub F)
where
    F: Fn() -> bool + Send + Sync;

#[async_trait]
impl<F> CancelGuard for SyncCancelGuard<F>
where
    F: Fn() -> bool + Send + Sync,
{
    async fn is_cancelled(&self) -> bool {
        (self.0)()
    }
}

pub struct AlwaysAuthorized;

#[async_trait]
impl AuthorizeGuard for AlwaysAuthorized {
    async fn authorize(&self) -> ServiceResult<()> {
        Ok(())
    }
}

pub struct NeverCancelled;

#[async_trait]
impl CancelGuard for NeverCancelled {
    async fn is_cancelled(&self) -> bool {
        false
    }
}
