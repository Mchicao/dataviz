use crate::{Cell, Dataset, DatasetManifest, dataset::bad_scalar, errors::*};
use arrow_array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array, Int8Array,
    Int16Array, Int32Array, Int64Array, LargeStringArray, RecordBatch, StringArray,
    StringViewArray, Time64MicrosecondArray, Time64NanosecondArray, TimestampMicrosecondArray,
    TimestampMillisecondArray, TimestampNanosecondArray, TimestampSecondArray, UInt8Array,
    UInt16Array, UInt32Array, UInt64Array,
};
use arrow_schema::{DataType as D, TimeUnit as U};
use chrono::{DateTime, Utc};
use dataviz_dataset_snapshot::{Deadline, Limits, PhysicalType as T, TimestampUnit};
use dataviz_query_runtime::scalar::{DateTimeKind, DecimalValue, Scalar};
use dataviz_service_core::ServiceResult;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::{fs::File, path::PathBuf};

pub(crate) fn verify_schema(paths: &[PathBuf], m: &DatasetManifest) -> ServiceResult<()> {
    for (path, f) in paths.iter().zip(&m.files) {
        let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).map_err(io)?)
            .map_err(|_| invalid())?;
        verify_fields(&reader, &m.schema, f.rows)?;
    }
    Ok(())
}
pub(crate) fn verify_fields(
    reader: &ParquetRecordBatchReaderBuilder<File>,
    schema: &[crate::PhysicalField],
    rows: usize,
) -> ServiceResult<()> {
    let fields = reader.schema().fields();
    if reader.metadata().file_metadata().num_rows() != i64::try_from(rows).map_err(|_| invalid())?
        || fields.len() != schema.len()
    {
        return Err(invalid());
    }
    for (a, b) in fields.iter().zip(schema) {
        let valid = match (a.data_type(), b.physical_type) {
            (D::Boolean, T::Boolean)
            | (D::Int64, T::Int64)
            | (D::Float64, T::Float64)
            | (D::Utf8 | D::LargeUtf8 | D::Utf8View, T::String)
            | (D::Date32, T::Date) => true,
            (D::Decimal128(p, s), T::Decimal) => {
                Some(*p) == b.precision && u8::try_from(*s).ok() == b.scale
            }
            (D::Timestamp(u, z), T::Timestamp) => {
                z.as_deref() == b.timezone.as_deref()
                    && matches!(
                        (u, b.time_unit),
                        (U::Microsecond, Some(TimestampUnit::Us))
                            | (U::Nanosecond, Some(TimestampUnit::Ns))
                    )
            }
            _ => false,
        };
        if !valid || a.name() != &b.name || a.is_nullable() != b.nullable {
            return Err(material("Invalid snapshot scalar schema or row count."));
        }
    }
    Ok(())
}
pub(crate) fn cell(a: &dyn Array, i: usize, huge: bool) -> ServiceResult<Cell> {
    if a.is_null(i) {
        return Ok(Cell::Scalar(Scalar::Null));
    }
    macro_rules! val {
        ($t:ty) => {
            a.as_any()
                .downcast_ref::<$t>()
                .ok_or_else(bad_scalar)?
                .value(i)
        };
    }
    let value = match a.data_type() {
        D::Null => Scalar::Null,
        D::Boolean => Scalar::Bool(val!(BooleanArray)),
        D::Int8 => Scalar::Int(val!(Int8Array).into()),
        D::Int16 => Scalar::Int(val!(Int16Array).into()),
        D::Int32 => Scalar::Int(val!(Int32Array).into()),
        D::Int64 => Scalar::Int(val!(Int64Array).into()),
        D::UInt8 => Scalar::Int(val!(UInt8Array).into()),
        D::UInt16 => Scalar::Int(val!(UInt16Array).into()),
        D::UInt32 => Scalar::Int(val!(UInt32Array).into()),
        D::UInt64 => Scalar::Int(val!(UInt64Array).into()),
        D::Utf8 => Scalar::String(val!(StringArray).into()),
        D::LargeUtf8 => Scalar::String(val!(LargeStringArray).into()),
        D::Utf8View => Scalar::String(val!(StringViewArray).into()),
        D::Float32 => Scalar::Float(f64::from(val!(Float32Array))),
        D::Float64 => Scalar::Float(val!(Float64Array)),
        D::Decimal128(_, s) => {
            let n = val!(Decimal128Array);
            if huge {
                Scalar::Int(n.into())
            } else {
                Scalar::Decimal(
                    DecimalValue::parse(&format!("{n}e{}", -i32::from(*s)))
                        .map_err(|_| bad_scalar())?,
                )
            }
        }
        D::Date32 => Scalar::Date(
            DateTime::from_timestamp(i64::from(val!(Date32Array)) * 86400, 0)
                .ok_or_else(bad_scalar)?
                .date_naive(),
        ),
        D::Timestamp(unit, tz) => {
            let dt: DateTime<Utc> = match unit {
                U::Second => DateTime::from_timestamp(val!(TimestampSecondArray), 0),
                U::Millisecond => DateTime::from_timestamp_millis(val!(TimestampMillisecondArray)),
                U::Microsecond => DateTime::from_timestamp_micros(val!(TimestampMicrosecondArray)),
                U::Nanosecond => Some(DateTime::from_timestamp_nanos(val!(
                    TimestampNanosecondArray
                ))),
            }
            .ok_or_else(bad_scalar)?;
            if unit == &U::Nanosecond {
                let fmt = if !dt.timestamp_subsec_nanos().is_multiple_of(1000) {
                    "%Y-%m-%dT%H:%M:%S%.9f"
                } else if dt.timestamp_subsec_micros() != 0 {
                    "%Y-%m-%dT%H:%M:%S%.6f"
                } else {
                    "%Y-%m-%dT%H:%M:%S"
                };
                let suffix = if tz.is_some() { "+00:00" } else { "" };
                return Ok(Cell::Timestamp(format!("{}{suffix}", dt.format(fmt))));
            }
            Scalar::DateTime(if tz.is_some() {
                DateTimeKind::Fixed(dt.fixed_offset())
            } else {
                DateTimeKind::Naive(dt.naive_utc())
            })
        }
        D::Time64(U::Microsecond) => Scalar::Time(
            DateTime::from_timestamp_micros(val!(Time64MicrosecondArray))
                .ok_or_else(bad_scalar)?
                .time(),
        ),
        D::Time64(U::Nanosecond) => {
            Scalar::Time(DateTime::from_timestamp_nanos(val!(Time64NanosecondArray)).time())
        }
        _ => return Err(unsupported()),
    };
    if matches!(value,Scalar::Float(f) if !f.is_finite()) {
        return Err(bad_scalar());
    }
    Ok(Cell::Scalar(value))
}
pub(crate) fn append(
    batch: &RecordBatch,
    rows: &mut Vec<Vec<Cell>>,
    huge: &[bool],
    limit: usize,
) -> ServiceResult<u64> {
    let start = rows.len();
    let mut bytes = 0u64;
    for i in 0..batch.num_rows().min(limit.saturating_sub(start)) {
        let mut row = Vec::with_capacity(batch.num_columns());
        for (j, col) in batch.columns().iter().enumerate() {
            let c = cell(col.as_ref(), i, huge.get(j).copied().unwrap_or_default())?;
            bytes += match &c {
                Cell::Scalar(Scalar::String(s)) | Cell::Timestamp(s) => s.len() as u64,
                _ => 32,
            };
            row.push(c);
        }
        bytes += (size_of::<Vec<Cell>>() + size_of::<Cell>() * row.len()) as u64;
        rows.push(row)
    }
    Ok(bytes)
}
pub(crate) fn read_dataset(
    name: String,
    m: &DatasetManifest,
    paths: &[PathBuf],
    limits: Limits,
    deadline: &Deadline,
) -> ServiceResult<(Dataset, u64)> {
    let mut rows = Vec::new();
    let mut size = 0;
    for p in paths {
        let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(p).map_err(io)?)
            .map_err(|_| invalid())?
            .with_batch_size(limits.batch_rows)
            .build()
            .map_err(|_| invalid())?;
        for b in reader {
            deadline.check().map_err(|_| crate::errors::deadline())?;
            size += append(&b.map_err(|_| invalid())?, &mut rows, &[], m.total_rows)?;
            if size > limits.max_memory_bytes as u64 {
                return Err(input("Decoded snapshot exceeds memory budget."));
            }
        }
    }
    if rows.len() != m.total_rows {
        return Err(invalid());
    }
    Ok((
        Dataset {
            name,
            columns: m.schema.iter().map(|f| f.name.clone()).collect(),
            rows,
            window: None,
        },
        size,
    ))
}
