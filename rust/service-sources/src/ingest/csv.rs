use std::sync::Arc;
use std::time::Instant;

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Decimal128Builder, Int64Builder, StringBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use chrono::{Datelike, NaiveDate};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_tabular_ingest::{
    CellValue, ErrorKind, IngestError, Limits as IngestLimits, PhysicalType as IngestPhysicalType,
    preview_csv_bytes, validate_schema_value, visit_csv_rows,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{PhysicalField, TypedTable, UNIX_EPOCH_CE_DAYS, arrow_schema, budget_error};

pub use dataviz_service_core::{
    MAX_CSV_BYTES as MAX_IMPORT_BYTES, MAX_CSV_ROWS as MAX_IMPORT_ROWS,
};
const MAX_ARROW_BYTES: usize = 192 * 1024 * 1024;
pub const MAX_IMPORT_SECONDS: u64 = 60;
pub const MAX_IMPORT_COLUMNS: usize = 128;
pub const MAX_CELL_BYTES: usize = 1_048_576;
pub const DEFAULT_BATCH_ROWS: usize = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabularLimits {
    pub max_bytes: usize,
    pub max_rows: usize,
    pub max_columns: usize,
    pub max_cell_bytes: usize,
    pub deadline_ms: u64,
    pub batch_rows: usize,
}

impl Default for TabularLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_IMPORT_BYTES,
            max_rows: MAX_IMPORT_ROWS,
            max_columns: MAX_IMPORT_COLUMNS,
            max_cell_bytes: MAX_CELL_BYTES,
            deadline_ms: MAX_IMPORT_SECONDS * 1000,
            batch_rows: DEFAULT_BATCH_ROWS,
        }
    }
}

impl TabularLimits {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.max_bytes == 0 || self.max_bytes > MAX_IMPORT_BYTES {
            return Err(ServiceError::bad_request(
                "Tabular ingest max_bytes is out of bounds.",
            ));
        }
        if self.max_rows > MAX_IMPORT_ROWS {
            return Err(ServiceError::bad_request(
                "Tabular ingest max_rows is out of bounds.",
            ));
        }
        if self.max_columns == 0 || self.max_columns > MAX_IMPORT_COLUMNS {
            return Err(ServiceError::bad_request(
                "Tabular ingest max_columns is out of bounds.",
            ));
        }
        if self.max_cell_bytes == 0 || self.max_cell_bytes > MAX_CELL_BYTES {
            return Err(ServiceError::bad_request(
                "Tabular ingest max_cell_bytes is out of bounds.",
            ));
        }
        if self.deadline_ms == 0 || self.deadline_ms > MAX_IMPORT_SECONDS * 1000 {
            return Err(ServiceError::bad_request(
                "Tabular ingest deadline_ms is out of bounds.",
            ));
        }
        if self.batch_rows == 0 || self.batch_rows > MAX_IMPORT_ROWS {
            return Err(ServiceError::bad_request(
                "Tabular ingest batch_rows is out of bounds.",
            ));
        }
        Ok(())
    }

    pub(super) fn to_ingest(self, max_rows: usize) -> IngestLimits {
        IngestLimits {
            max_bytes: self.max_bytes,
            max_rows,
            max_columns: self.max_columns,
            max_cell_bytes: self.max_cell_bytes,
            max_output_bytes: 256 * 1024 * 1024,
            deadline_ms: self.deadline_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvPreview {
    pub schema: Vec<PhysicalField>,
    pub row_count: usize,
}

impl CsvPreview {
    pub fn to_json_value(&self) -> Value {
        let schema: Vec<Value> = self
            .schema
            .iter()
            .map(PhysicalField::to_compact_json)
            .collect();
        serde_json::json!({
            "schema": schema,
            "row_count": self.row_count,
        })
    }
}

fn map_ingest_error(error: IngestError) -> ServiceError {
    match error.kind {
        ErrorKind::Budget => budget_error(error.message),
        ErrorKind::Invalid | ErrorKind::Unsupported => ServiceError::bad_request(error.message),
    }
}

pub fn validate_schema(raw: &Value) -> ServiceResult<Vec<PhysicalField>> {
    validate_schema_with_limits(raw, &TabularLimits::default())
}

pub fn validate_schema_with_limits(
    raw: &Value,
    limits: &TabularLimits,
) -> ServiceResult<Vec<PhysicalField>> {
    limits.validate()?;
    let validated = validate_schema_value(raw, limits.max_columns).map_err(map_ingest_error)?;
    let fields: Vec<PhysicalField> = validated.iter().map(PhysicalField::from_ingest).collect();
    let _ = arrow_schema(&fields)?;
    Ok(fields)
}

pub fn preview_csv(body: &[u8]) -> ServiceResult<CsvPreview> {
    preview_csv_with_limits(body, &TabularLimits::default())
}

pub fn preview_csv_with_limits(body: &[u8], limits: &TabularLimits) -> ServiceResult<CsvPreview> {
    limits.validate()?;
    let started = Instant::now();
    let ingest_limits = limits.to_ingest(limits.max_rows);
    let preview = preview_csv_bytes(body, &ingest_limits).map_err(map_ingest_error)?;
    if started.elapsed().as_millis() > u128::from(limits.deadline_ms) {
        return Err(budget_error("CSV exceeds the import time budget."));
    }
    let schema = preview
        .schema
        .iter()
        .map(PhysicalField::from_ingest)
        .collect();
    Ok(CsvPreview {
        schema,
        row_count: preview.row_count,
    })
}

pub fn read_csv_batches(
    body: &[u8],
    name: &str,
    schema: &[PhysicalField],
    max_rows: usize,
) -> ServiceResult<TypedTable> {
    read_csv_batches_with_limits(body, name, schema, max_rows, &TabularLimits::default())
}

pub fn read_csv_batches_with_limits(
    body: &[u8],
    name: &str,
    schema: &[PhysicalField],
    max_rows: usize,
    limits: &TabularLimits,
) -> ServiceResult<TypedTable> {
    limits.validate()?;
    if body.is_empty() {
        return Err(ServiceError::bad_request("CSV is empty."));
    }
    if body.len() > limits.max_bytes {
        return Err(budget_error("CSV exceeds the import byte budget."));
    }
    if max_rows > MAX_IMPORT_ROWS {
        return Err(budget_error("CSV exceeds the import row budget."));
    }
    if schema.is_empty() || schema.len() > MAX_IMPORT_COLUMNS {
        return Err(ServiceError::bad_request(
            "Between 1 and 128 columns are required.",
        ));
    }
    if schema.len() > limits.max_columns {
        return Err(budget_error("CSV exceeds the import column budget."));
    }
    let mut ingest_schema = Vec::with_capacity(schema.len());
    for field in schema {
        field.validate()?;
        ingest_schema.push(field.to_ingest()?);
    }
    let built_arrow_schema = Arc::new(arrow_schema(schema)?);
    let started = Instant::now();
    let effective_rows = limits.max_rows.min(max_rows);
    let ingest_limits = limits.to_ingest(effective_rows);
    let (source_rows, batches) = read_batches(
        body,
        &ingest_schema,
        &ingest_limits,
        limits.batch_rows,
        |rows| {
            let columns = ingest_schema
                .iter()
                .enumerate()
                .map(|(index, field)| build_column_array(rows, index, field))
                .collect::<ServiceResult<Vec<_>>>()?;
            RecordBatch::try_new(built_arrow_schema.clone(), columns)
                .map_err(ServiceError::internal)
        },
    )?;
    if started.elapsed().as_millis() > u128::from(limits.deadline_ms) {
        return Err(budget_error("CSV exceeds the import time budget."));
    }
    let row_count: usize = batches.iter().map(RecordBatch::num_rows).sum();
    if row_count != source_rows {
        return Err(ServiceError::bad_request(
            "CSV source and target row counts differ.",
        ));
    }
    Ok(TypedTable {
        name: name.to_owned(),
        schema: schema.to_vec(),
        arrow_schema: built_arrow_schema,
        batches,
        row_count,
    })
}

pub(super) fn read_batches(
    body: &[u8],
    schema: &[dataviz_tabular_ingest::PhysicalField],
    limits: &IngestLimits,
    batch_rows: usize,
    mut build: impl FnMut(&[Vec<CellValue>]) -> ServiceResult<RecordBatch>,
) -> ServiceResult<(usize, Vec<RecordBatch>)> {
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let mut batches = Vec::new();
    let mut flush = |rows: &mut Vec<Vec<CellValue>>| -> ServiceResult<()> {
        let batch = build(rows)?;
        bytes = bytes.saturating_add(batch.get_array_memory_size());
        if bytes > MAX_ARROW_BYTES {
            return Err(budget_error("CSV exceeds the 192 MiB decoded data limit."));
        }
        batches.push(batch);
        rows.clear();
        Ok(())
    };
    let mut failure = None;
    let count = visit_csv_rows(body, schema, limits, |row| {
        rows.push(row);
        if rows.len() >= batch_rows.min(DEFAULT_BATCH_ROWS)
            && let Err(error) = flush(&mut rows)
        {
            failure = Some(error);
            return Err(IngestError {
                kind: ErrorKind::Invalid,
                code: "batch_failed",
                message: String::new(),
            });
        }
        Ok(())
    })
    .map_err(|error| failure.unwrap_or_else(|| map_ingest_error(error)))?;
    if !rows.is_empty() {
        flush(&mut rows)?;
    }
    Ok((count, batches))
}

fn build_column_array(
    rows: &[Vec<CellValue>],
    col_idx: usize,
    field: &dataviz_tabular_ingest::PhysicalField,
) -> ServiceResult<ArrayRef> {
    let invalid = || {
        ServiceError::bad_request(
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    };
    match field.physical_type {
        IngestPhysicalType::String => {
            let mut builder = StringBuilder::with_capacity(rows.len(), rows.len() * 8);
            for row in rows {
                match row.get(col_idx) {
                    Some(CellValue::Null) => builder.append_null(),
                    Some(CellValue::String(value)) => builder.append_value(value),
                    _ => return Err(invalid()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        IngestPhysicalType::Int64 => {
            let mut builder = Int64Builder::with_capacity(rows.len());
            for row in rows {
                match row.get(col_idx) {
                    Some(CellValue::Null) => builder.append_null(),
                    Some(CellValue::Int64(value)) => builder.append_value(*value),
                    _ => return Err(invalid()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        IngestPhysicalType::Boolean => {
            let mut builder = BooleanBuilder::with_capacity(rows.len());
            for row in rows {
                match row.get(col_idx) {
                    Some(CellValue::Null) => builder.append_null(),
                    Some(CellValue::Boolean(value)) => builder.append_value(*value),
                    _ => return Err(invalid()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        IngestPhysicalType::Date => {
            let mut builder = Date32Builder::with_capacity(rows.len());
            for row in rows {
                match row.get(col_idx) {
                    Some(CellValue::Null) => builder.append_null(),
                    Some(CellValue::Date(text)) => {
                        builder.append_value(parse_iso_date_days(text)?);
                    }
                    _ => return Err(invalid()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        IngestPhysicalType::Decimal => {
            let precision = field.precision.ok_or_else(invalid)?;
            let scale = field.scale.ok_or_else(invalid)?;
            let scale_i8 = i8::try_from(scale).map_err(|_| invalid())?;
            let mut builder = Decimal128Builder::with_capacity(rows.len())
                .with_precision_and_scale(precision, scale_i8)
                .map_err(|_| invalid())?;
            for row in rows {
                match row.get(col_idx) {
                    Some(CellValue::Null) => builder.append_null(),
                    Some(CellValue::Decimal(text)) => {
                        builder.append_value(parse_decimal_to_i128(text, precision, scale)?);
                    }
                    _ => return Err(invalid()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
    }
}

pub fn parse_iso_date_days(text: &str) -> ServiceResult<i32> {
    let date = NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| {
        ServiceError::bad_request(
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })?;
    let year = date.year();
    if !(1..=9999).contains(&year) {
        return Err(ServiceError::bad_request(
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    Ok(date.num_days_from_ce() - UNIX_EPOCH_CE_DAYS)
}

pub fn parse_decimal_to_i128(text: &str, precision: u8, scale: u8) -> ServiceResult<i128> {
    let invalid = || {
        ServiceError::bad_request(
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    };
    if !(1..=38).contains(&precision) || scale > precision {
        return Err(invalid());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(invalid());
    }
    let (negative, rest) = if let Some(body) = trimmed.strip_prefix('-') {
        (true, body)
    } else if let Some(body) = trimmed.strip_prefix('+') {
        (false, body)
    } else {
        (false, trimmed)
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => {
            if f.contains('.') {
                return Err(invalid());
            }
            (i, f)
        }
        None => (rest, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let frac_trimmed = frac_part.trim_end_matches('0');
    if frac_trimmed.len() > usize::from(scale) {
        return Err(invalid());
    }
    let mut mag: i128 = 0;
    for byte in int_part.bytes().chain(frac_trimmed.bytes()) {
        mag = mag
            .checked_mul(10)
            .and_then(|value| value.checked_add(i128::from(byte - b'0')))
            .ok_or_else(invalid)?;
    }
    let pad = usize::from(scale) - frac_trimmed.len();
    for _ in 0..pad {
        mag = mag.checked_mul(10).ok_or_else(invalid)?;
    }
    if let Some(limit) = 10_i128.checked_pow(u32::from(precision))
        && mag >= limit
    {
        return Err(invalid());
    }
    if negative && mag != 0 {
        mag.checked_neg().ok_or_else(invalid)
    } else {
        Ok(mag)
    }
}
