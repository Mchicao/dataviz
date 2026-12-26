use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::sync::Arc;

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, Int64Builder, NullBuilder, StringBuilder,
    TimestampNanosecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use chrono::{NaiveDate, NaiveTime, Timelike};
use dataviz_pycompat::float_repr;
use dataviz_service_core::{ServiceError, ServiceResult};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use sha2::{Digest, Sha256};

use crate::model::{
    DatasetColumn, MaterializedDataset, ParquetDatasetMeta, dataset_parquet_filename,
    format_arrow_type,
};
use crate::scalar::{Scalar, format_naive_datetime, format_utc_datetime};

const UNIX_EPOCH_DAYS: i32 = 719_163;

pub struct BoundTable {
    pub name: String,
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<Scalar>>,
    pub aliases: BTreeMap<String, String>,
    pub whole_day_columns: BTreeSet<String>,
}

pub fn write_bound_table(
    output_dir: &Path,
    index: usize,
    table: &BoundTable,
) -> ServiceResult<(MaterializedDataset, ParquetDatasetMeta)> {
    let filename = dataset_parquet_filename(&table.name, index);
    let path = output_dir.join(filename);
    std::fs::create_dir_all(output_dir).map_err(ServiceError::internal)?;

    let mut fields = Vec::with_capacity(table.columns.len());
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(table.columns.len());
    for (col_idx, (col_name, col_type)) in table.columns.iter().zip(&table.types).enumerate() {
        let (data_type, array) = build_column_array(table, col_idx, col_type)?;
        fields.push(Field::new(col_name.clone(), data_type, true));
        arrays.push(array);
    }

    let schema_meta: Vec<DatasetColumn> = fields
        .iter()
        .map(|field| DatasetColumn {
            name: field.name().clone(),
            data_type: format_arrow_type(field.data_type()),
            nullable: field.is_nullable(),
        })
        .collect();
    let schema = Arc::new(Schema::new(fields));

    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("dataset"),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let write_res = (|| -> ServiceResult<()> {
        let file = File::create(&tmp_path).map_err(ServiceError::internal)?;
        let buffered = BufWriter::new(file);
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer = ArrowWriter::try_new(buffered, Arc::clone(&schema), Some(props))
            .map_err(ServiceError::internal)?;
        if !table.rows.is_empty() {
            let batch = RecordBatch::try_new(Arc::clone(&schema), arrays)
                .map_err(ServiceError::internal)?;
            writer.write(&batch).map_err(ServiceError::internal)?;
        }
        writer.close().map_err(ServiceError::internal)?;
        std::fs::rename(&tmp_path, &path).map_err(ServiceError::internal)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    use std::io::Read;
    let mut reader = File::open(&path).map_err(ServiceError::internal)?;
    let mut hasher = Sha256::new();
    let mut file_bytes = 0_usize;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer).map_err(ServiceError::internal)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        file_bytes = file_bytes.saturating_add(count);
    }
    let file_sha256 = hex::encode(hasher.finalize());

    let dataset = MaterializedDataset {
        name: table.name.clone(),
        parquet_path: path,
        schema: schema_meta,
        row_count: table.rows.len(),
        aliases: table.aliases.clone(),
    };
    let meta = ParquetDatasetMeta {
        file_sha256,
        file_bytes,
        column_types: table.types.clone(),
        whole_day_columns: table.whole_day_columns.iter().cloned().collect(),
    };
    Ok((dataset, meta))
}

fn infer_any_type(rows: &[Vec<Scalar>], col_idx: usize) -> &'static str {
    let mut saw_int = false;
    let mut saw_float = false;
    let mut saw_bool = false;
    let mut saw_text = false;
    let mut saw_date = false;
    let mut saw_dt = false;
    let mut saw_dtz = false;
    for row in rows {
        match &row[col_idx] {
            Scalar::Null => {}
            Scalar::Int(_) => saw_int = true,
            Scalar::Float(_) => saw_float = true,
            Scalar::Bool(_) => saw_bool = true,
            Scalar::Text(_) => saw_text = true,
            Scalar::Date(_) => saw_date = true,
            Scalar::DateTime(_) => saw_dt = true,
            Scalar::DateTimeZone(_) => saw_dtz = true,
        }
    }
    let kinds = u8::from(saw_int || saw_float)
        + u8::from(saw_bool)
        + u8::from(saw_text)
        + u8::from(saw_date)
        + u8::from(saw_dt)
        + u8::from(saw_dtz);
    if kinds == 0 {
        return "null";
    }
    if kinds > 1 {
        return "text";
    }
    if saw_float {
        "number"
    } else if saw_int {
        "int64"
    } else if saw_bool {
        "logical"
    } else if saw_text {
        "text"
    } else if saw_date {
        "date"
    } else if saw_dt {
        "datetime"
    } else {
        "datetimezone"
    }
}

fn build_column_array(
    table: &BoundTable,
    col_idx: usize,
    declared_type: &str,
) -> ServiceResult<(DataType, ArrayRef)> {
    let resolved = if declared_type == "any" {
        infer_any_type(&table.rows, col_idx)
    } else {
        declared_type
    };
    let count = table.rows.len();
    match resolved {
        "null" => {
            let mut builder = NullBuilder::new();
            for _ in 0..count {
                builder.append_null();
            }
            Ok((DataType::Null, Arc::new(builder.finish())))
        }
        "int64" => {
            let mut builder = Int64Builder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Int(v) => builder.append_value(*v),
                    Scalar::Float(f) if f.is_finite() && f.fract() == 0.0 => {
                        builder.append_value(*f as i64)
                    }
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected int64 scalar: {other:?}"
                        )));
                    }
                }
            }
            Ok((DataType::Int64, Arc::new(builder.finish())))
        }
        "number" => {
            let mut builder = Float64Builder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Int(v) => builder.append_value(*v as f64),
                    Scalar::Float(v) => builder.append_value(*v),
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected number scalar: {other:?}"
                        )));
                    }
                }
            }
            Ok((DataType::Float64, Arc::new(builder.finish())))
        }
        "logical" => {
            let mut builder = BooleanBuilder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Bool(v) => builder.append_value(*v),
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected logical scalar: {other:?}"
                        )));
                    }
                }
            }
            Ok((DataType::Boolean, Arc::new(builder.finish())))
        }
        "date" => {
            let mut builder = Date32Builder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Date(d) => builder.append_value(naive_date_to_days(*d)),
                    Scalar::DateTime(dt) => builder.append_value(naive_date_to_days(dt.date())),
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected date scalar: {other:?}"
                        )));
                    }
                }
            }
            Ok((DataType::Date32, Arc::new(builder.finish())))
        }
        "datetime" => {
            let mut builder = TimestampNanosecondBuilder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Date(d) => {
                        let nanos = naive_datetime_to_nanos(&d.and_time(NaiveTime::MIN))?;
                        builder.append_value(nanos);
                    }
                    Scalar::DateTime(dt) => {
                        builder.append_value(naive_datetime_to_nanos(dt)?);
                    }
                    Scalar::DateTimeZone(dt) => {
                        builder.append_value(naive_datetime_to_nanos(&dt.naive_utc())?);
                    }
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected datetime scalar: {other:?}"
                        )));
                    }
                }
            }
            Ok((
                DataType::Timestamp(TimeUnit::Nanosecond, None),
                Arc::new(builder.finish()),
            ))
        }
        "datetimezone" => {
            let mut builder = TimestampNanosecondBuilder::with_capacity(count);
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::DateTimeZone(dt) => {
                        let nanos = dt
                            .timestamp_nanos_opt()
                            .ok_or_else(|| ServiceError::internal("timestamp out of range"))?;
                        builder.append_value(nanos);
                    }
                    other => {
                        return Err(ServiceError::internal(format!(
                            "unexpected datetimezone scalar: {other:?}"
                        )));
                    }
                }
            }
            let tz: Arc<str> = Arc::from("UTC");
            Ok((
                DataType::Timestamp(TimeUnit::Nanosecond, Some(tz)),
                Arc::new(builder.finish()),
            ))
        }
        _ => {
            let mut builder = StringBuilder::new();
            for row in &table.rows {
                match &row[col_idx] {
                    Scalar::Null => builder.append_null(),
                    Scalar::Text(s) => builder.append_value(s),
                    Scalar::Bool(true) => builder.append_value("true"),
                    Scalar::Bool(false) => builder.append_value("false"),
                    Scalar::Int(i) => builder.append_value(i.to_string()),
                    Scalar::Float(f) => builder.append_value(float_repr(*f)),
                    Scalar::Date(d) => builder.append_value(d.format("%Y-%m-%d").to_string()),
                    Scalar::DateTime(dt) => builder.append_value(format_naive_datetime(dt)),
                    Scalar::DateTimeZone(dt) => builder.append_value(format_utc_datetime(dt)),
                }
            }
            Ok((DataType::Utf8, Arc::new(builder.finish())))
        }
    }
}

fn naive_date_to_days(date: NaiveDate) -> i32 {
    use chrono::Datelike;
    date.num_days_from_ce() - UNIX_EPOCH_DAYS
}

fn naive_datetime_to_nanos(dt: &chrono::NaiveDateTime) -> ServiceResult<i64> {
    let seconds = dt.and_utc().timestamp();
    let nanos = seconds
        .checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(i64::from(dt.nanosecond())))
        .ok_or_else(|| ServiceError::internal("timestamp out of nanosecond range"))?;
    Ok(nanos)
}
