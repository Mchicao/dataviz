use crate::{
    PhysicalField, arrow, canonical_json, dataset::bad_scalar, errors::*, manifest::validate_schema,
};
use arrow_array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array, LargeStringArray,
    RecordBatch, StringArray, StringViewArray, TimestampMicrosecondArray, TimestampNanosecondArray,
};
use arrow_schema::{DataType as D, TimeUnit};
use chrono::DateTime;
use dataviz_dataset_snapshot::{Deadline, Limits, PrepareResult};
use dataviz_query_runtime::scalar::in_python_date_range;
use dataviz_service_core::{
    ServiceError, ServiceResult,
    time::{push_date, push_micros, push_nanos},
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_HASH_THREADS: usize = 8;
const CELLS_PER_THREAD: usize = 20_000;

pub struct ParquetDataset {
    pub name: String,
    pub parquet_path: PathBuf,
    pub schema: Vec<PhysicalField>,
    pub row_count: usize,
}
enum Column<'a> {
    Bool(&'a BooleanArray),
    Int(&'a Int64Array),
    Float(&'a Float64Array),
    Decimal(&'a Decimal128Array, u128),
    Text(&'a StringArray),
    LargeText(&'a LargeStringArray),
    TextView(&'a StringViewArray),
    Date(&'a Date32Array),
    Micros(&'a TimestampMicrosecondArray),
    Nanos(&'a TimestampNanosecondArray),
}
impl<'a> Column<'a> {
    fn new(field: &PhysicalField, col: &'a dyn Array) -> ServiceResult<Self> {
        let any = col.as_any();
        Ok(match col.data_type() {
            D::Boolean => Self::Bool(any.downcast_ref().ok_or_else(invalid)?),
            D::Int64 => Self::Int(any.downcast_ref().ok_or_else(invalid)?),
            D::Float64 => Self::Float(any.downcast_ref().ok_or_else(invalid)?),
            D::Decimal128(..) => Self::Decimal(
                any.downcast_ref().ok_or_else(invalid)?,
                10u128
                    .checked_pow(u32::from(field.precision.ok_or_else(invalid)?))
                    .ok_or_else(invalid)?,
            ),
            D::Utf8 => Self::Text(any.downcast_ref().ok_or_else(invalid)?),
            D::LargeUtf8 => Self::LargeText(any.downcast_ref().ok_or_else(invalid)?),
            D::Utf8View => Self::TextView(any.downcast_ref().ok_or_else(invalid)?),
            D::Date32 => Self::Date(any.downcast_ref().ok_or_else(invalid)?),
            D::Timestamp(TimeUnit::Microsecond, _) => {
                Self::Micros(any.downcast_ref().ok_or_else(invalid)?)
            }
            D::Timestamp(TimeUnit::Nanosecond, _) => {
                Self::Nanos(any.downcast_ref().ok_or_else(invalid)?)
            }
            _ => return Err(invalid()),
        })
    }
}
struct Cells<'a> {
    values: Column<'a>,
    array: &'a dyn Array,
    nullable: bool,
    suffix: &'static str,
}
impl<'a> Cells<'a> {
    fn new(field: &PhysicalField, col: &'a dyn Array) -> ServiceResult<Self> {
        Ok(Self {
            values: Column::new(field, col)?,
            array: col,
            nullable: field.nullable,
            suffix: if field.timezone.is_some() { "Z" } else { "" },
        })
    }
    fn write(
        &self,
        out: &mut Vec<u8>,
        scratch: &mut String,
        i: usize,
        max: usize,
    ) -> ServiceResult<()> {
        if self.array.is_null(i) {
            if !self.nullable {
                return Err(invalid());
            }
            out.extend_from_slice(b"null");
            return Ok(());
        }
        scratch.clear();
        match &self.values {
            Column::Bool(a) => {
                out.extend_from_slice(if a.value(i) { b"true" } else { b"false" });
                return Ok(());
            }
            Column::Text(a) => return write_text(out, a.value(i), max),
            Column::LargeText(a) => return write_text(out, a.value(i), max),
            Column::TextView(a) => return write_text(out, a.value(i), max),
            Column::Int(a) => {
                let start = out.len() + 1;
                out.push(b'"');
                serde_json::to_writer(&mut *out, &a.value(i)).map_err(|_| invalid())?;
                if out.len() - start > max {
                    return Err(oversized());
                }
                out.push(b'"');
                return Ok(());
            }
            Column::Float(a) => {
                let v = a.value(i);
                if !v.is_finite() {
                    return Err(bad_scalar());
                }
                let mut digits = [0; 16];
                hex::encode_to_slice(if v == 0.0 { 0f64 } else { v }.to_be_bytes(), &mut digits)
                    .map_err(|_| invalid())?;
                return write_plain(out, &digits, max);
            }
            Column::Decimal(a, limit) => {
                if a.value(i).unsigned_abs() >= *limit {
                    return Err(invalid());
                }
                return write_plain(out, a.value_as_string(i).as_bytes(), max);
            }
            Column::Date(a) => {
                let date = DateTime::from_timestamp(i64::from(a.value(i)) * 86400, 0)
                    .ok_or_else(bad_scalar)?
                    .date_naive();
                if !in_python_date_range(date) {
                    return Err(invalid());
                }
                push_date(scratch, date);
            }
            Column::Micros(a) => {
                let value = DateTime::from_timestamp_micros(a.value(i))
                    .ok_or_else(bad_scalar)?
                    .naive_utc();
                if !in_python_date_range(value.date()) {
                    return Err(invalid());
                }
                push_micros(scratch, value);
                scratch.push_str(self.suffix);
            }
            Column::Nanos(a) => {
                push_nanos(
                    scratch,
                    DateTime::from_timestamp_nanos(a.value(i)).naive_utc(),
                );
                scratch.push_str(self.suffix);
            }
        }
        write_plain(out, scratch.as_bytes(), max)
    }
}
fn oversized() -> ServiceError {
    input("Cell exceeds snapshot budget.")
}
fn write_plain(out: &mut Vec<u8>, text: &[u8], max: usize) -> ServiceResult<()> {
    if text.len() > max {
        return Err(oversized());
    }
    out.push(b'"');
    out.extend_from_slice(text);
    out.push(b'"');
    Ok(())
}
fn write_text(out: &mut Vec<u8>, text: &str, max: usize) -> ServiceResult<()> {
    if text.len() > max {
        return Err(oversized());
    }
    serde_json::to_writer(out, text).map_err(|_| invalid())
}
fn frame(digest: &mut Sha256, body: Vec<u8>) {
    digest.update((body.len() as u64).to_be_bytes());
    digest.update(body)
}
fn framed_rows(
    schema: &[PhysicalField],
    batch: &RecordBatch,
    rows: std::ops::Range<usize>,
    max_cell_bytes: usize,
    check: &(dyn Fn() -> ServiceResult<()> + Sync),
) -> ServiceResult<Vec<u8>> {
    let columns = schema
        .iter()
        .zip(batch.columns())
        .map(|(field, col)| Cells::new(field, col.as_ref()))
        .collect::<ServiceResult<Vec<_>>>()?;
    let mut out = Vec::new();
    let mut scratch = String::new();
    for i in rows {
        check()?;
        let start = out.len();
        out.extend_from_slice(&[0; 8]);
        out.push(b'[');
        for (n, column) in columns.iter().enumerate() {
            if n > 0 {
                out.push(b',');
            }
            column.write(&mut out, &mut scratch, i, max_cell_bytes)?;
        }
        out.push(b']');
        let size = (out.len() - start - 8) as u64;
        out[start..start + 8].copy_from_slice(&size.to_be_bytes());
    }
    Ok(out)
}
fn hash_rows(
    digest: &mut Sha256,
    schema: &[PhysicalField],
    batch: &RecordBatch,
    max_cell_bytes: usize,
    check: &(dyn Fn() -> ServiceResult<()> + Sync),
) -> ServiceResult<()> {
    let rows = batch.num_rows();
    let cells = rows.saturating_mul(schema.len());
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_HASH_THREADS)
        .min(cells / CELLS_PER_THREAD + 1);
    if threads == 1 {
        digest.update(framed_rows(schema, batch, 0..rows, max_cell_bytes, check)?);
        return Ok(());
    }
    let size = rows.div_ceil(threads);
    let parts = std::thread::scope(|scope| {
        let workers = (0..rows)
            .step_by(size)
            .map(|start| {
                let range = start..(start + size).min(rows);
                scope.spawn(move || framed_rows(schema, batch, range, max_cell_bytes, check))
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().map_err(|_| invalid())?)
            .collect::<ServiceResult<Vec<_>>>()
    })?;
    for part in parts {
        digest.update(part);
    }
    Ok(())
}
pub(crate) fn stage(
    dataset: &ParquetDataset,
    dir: &Path,
    limits: &Limits,
) -> ServiceResult<PrepareResult> {
    let clock = Deadline::start(limits.deadline_ms);
    let check = || clock.check().map_err(|_| deadline());
    validate_schema(&dataset.schema)?;
    if dataset.schema.len() > limits.max_columns || dataset.row_count > limits.max_rows {
        return Err(input("Dataset exceeds snapshot budget."));
    }
    let meta = std::fs::symlink_metadata(&dataset.parquet_path).map_err(io)?;
    if !meta.is_file() || meta.is_symlink() {
        return Err(invalid());
    }
    if meta.len() > limits.max_snapshot_bytes {
        return Err(input("Snapshot exceeds byte budget"));
    }
    let file_name = "source.parquet";
    let path = dir.join(file_name);
    let mut source = File::open(&dataset.parquet_path).map_err(io)?;
    let mut dest = File::create_new(&path).map_err(io)?;
    let mut buf = vec![0; 1 << 20];
    let mut physical = Sha256::new();
    let mut size = 0u64;
    loop {
        check()?;
        let n = source.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        size = size
            .checked_add(n as u64)
            .filter(|n| *n <= meta.len())
            .ok_or_else(invalid)?;
        physical.update(&buf[..n]);
        dest.write_all(&buf[..n]).map_err(io)?;
    }
    drop(dest);
    if size != meta.len() || size == 0 {
        return Err(invalid());
    }
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(&path).map_err(io)?)
        .map_err(|_| invalid())?;
    arrow::verify_fields(&reader, &dataset.schema, dataset.row_count)?;
    if reader.metadata().row_groups().iter().any(|group| {
        usize::try_from(group.total_byte_size()).map_or(true, |n| n > limits.max_memory_bytes)
    }) {
        return Err(input("Parquet row group exceeds memory budget."));
    }
    let mut logical = Sha256::new();
    logical.update(b"dataviz-dataset-v1\n");
    frame(&mut logical, canonical_json(&dataset.schema)?);
    let mut count = 0usize;
    for batch in reader
        .with_batch_size(limits.batch_rows)
        .build()
        .map_err(|_| invalid())?
    {
        check()?;
        let batch = batch.map_err(|_| invalid())?;
        if batch.get_array_memory_size() > limits.max_memory_bytes {
            return Err(input("Parquet batch exceeds memory budget."));
        }
        count = count
            .checked_add(batch.num_rows())
            .filter(|n| *n <= dataset.row_count)
            .ok_or_else(invalid)?;
        hash_rows(
            &mut logical,
            &dataset.schema,
            &batch,
            limits.max_cell_bytes,
            &check,
        )?;
    }
    if count != dataset.row_count {
        return Err(invalid());
    }
    Ok(PrepareResult {
        schema: dataset.schema.clone(),
        logical_content_sha256: hex::encode(logical.finalize()),
        row_count: count,
        source_row_count: count,
        file_name: file_name.to_owned(),
        file_sha256: hex::encode(physical.finalize()),
        file_bytes: size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cell, Scalar};
    use arrow_array::ArrayRef;
    use dataviz_dataset_snapshot::{ParsedTimestamp, PhysicalType, TimestampUnit};
    use dataviz_query_runtime::scalar::DateTimeKind;
    use serde_json::Value;
    use std::sync::Arc;

    fn encode(field: &PhysicalField, col: &dyn Array, i: usize) -> Value {
        Value::String(match arrow::cell(col, i, false).unwrap() {
            Cell::Scalar(Scalar::Null) => return Value::Null,
            Cell::Scalar(Scalar::Bool(b)) => return Value::Bool(b),
            Cell::Scalar(Scalar::Int(v)) => v.to_string(),
            Cell::Scalar(Scalar::Float(v)) => {
                hex::encode(if v == 0.0 { 0f64 } else { v }.to_be_bytes())
            }
            Cell::Scalar(Scalar::Decimal(_)) => col
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value_as_string(i),
            Cell::Scalar(Scalar::String(s)) => s,
            Cell::Scalar(Scalar::Date(v)) => v.to_string(),
            Cell::Scalar(Scalar::DateTime(v)) => {
                let dt = match v {
                    DateTimeKind::Naive(v) => v,
                    DateTimeKind::Fixed(v) => v.naive_utc(),
                };
                let zone = if field.timezone.is_some() { "Z" } else { "" };
                format!("{}{zone}", dt.format("%Y-%m-%dT%H:%M:%S%.6f"))
            }
            Cell::Timestamp(s) => {
                let ts = ParsedTimestamp::parse(&s, true).unwrap();
                let zone = if ts.aware { "Z" } else { "" };
                format!("{}{zone}", ts.utc_naive.format("%Y-%m-%dT%H:%M:%S%.9f"))
            }
            other => panic!("{other:?}"),
        })
    }

    fn field(name: &str, physical_type: PhysicalType) -> PhysicalField {
        PhysicalField {
            name: name.into(),
            nullable: true,
            physical_type,
            precision: None,
            scale: None,
            time_unit: None,
            timezone: None,
        }
    }

    #[test]
    fn typed_framing_matches_the_scalar_encoding() {
        let text = [
            Some("plain"),
            Some("quote \" slash \\ tab \t bell \u{7} caf\u{e9} \u{1f600}"),
            Some(""),
            None,
        ];
        let micros = [
            Some(-62_135_596_800_000_000),
            Some(253_402_300_799_999_999),
            Some(1_700_000_000_000_007),
            None,
        ];
        let nanos = [
            Some(i64::MIN),
            Some(i64::MAX),
            Some(1_700_000_000_000),
            None,
        ];
        let zoned = |physical, unit| PhysicalField {
            time_unit: Some(unit),
            timezone: Some("UTC".into()),
            ..field("zoned", physical)
        };
        let columns: Vec<(PhysicalField, ArrayRef)> = vec![
            (
                field("bool", PhysicalType::Boolean),
                Arc::new(BooleanArray::from(vec![
                    Some(true),
                    Some(false),
                    None,
                    None,
                ])),
            ),
            (
                field("int", PhysicalType::Int64),
                Arc::new(Int64Array::from(vec![
                    Some(i64::MIN),
                    Some(i64::MAX),
                    Some(0),
                    None,
                ])),
            ),
            (
                field("float", PhysicalType::Float64),
                Arc::new(Float64Array::from(vec![
                    Some(-0.0),
                    Some(f64::MIN_POSITIVE),
                    Some(-1.5e300),
                    None,
                ])),
            ),
            (
                PhysicalField {
                    precision: Some(38),
                    scale: Some(10),
                    ..field("decimal", PhysicalType::Decimal)
                },
                Arc::new(
                    Decimal128Array::from(vec![Some(-5), Some(10i128.pow(38) - 1), Some(0), None])
                        .with_precision_and_scale(38, 10)
                        .unwrap(),
                ),
            ),
            (
                field("text", PhysicalType::String),
                Arc::new(StringArray::from(text.to_vec())),
            ),
            (
                field("large", PhysicalType::String),
                Arc::new(LargeStringArray::from(text.to_vec())),
            ),
            (
                field("view", PhysicalType::String),
                Arc::new(StringViewArray::from(text.to_vec())),
            ),
            (
                field("date", PhysicalType::Date),
                Arc::new(Date32Array::from(vec![
                    Some(-719_162),
                    Some(2_932_896),
                    Some(0),
                    None,
                ])),
            ),
            (
                field("micros", PhysicalType::Timestamp),
                Arc::new(TimestampMicrosecondArray::from(micros.to_vec())),
            ),
            (
                zoned(PhysicalType::Timestamp, TimestampUnit::Us),
                Arc::new(TimestampMicrosecondArray::from(micros.to_vec()).with_timezone("UTC")),
            ),
            (
                field("nanos", PhysicalType::Timestamp),
                Arc::new(TimestampNanosecondArray::from(nanos.to_vec())),
            ),
            (
                zoned(PhysicalType::Timestamp, TimestampUnit::Ns),
                Arc::new(TimestampNanosecondArray::from(nanos.to_vec()).with_timezone("UTC")),
            ),
        ];
        for (field, array) in columns {
            let batch =
                RecordBatch::try_from_iter_with_nullable([("value", Arc::clone(&array), true)])
                    .unwrap();
            let schema = [field];
            let framed = framed_rows(&schema, &batch, 0..4, 1_000, &|| Ok(())).unwrap();
            let mut expected = Vec::new();
            for i in 0..4 {
                let body = serde_json::to_vec(&[encode(&schema[0], array.as_ref(), i)]).unwrap();
                expected.extend_from_slice(&(body.len() as u64).to_be_bytes());
                expected.extend_from_slice(&body);
            }
            assert_eq!(
                String::from_utf8_lossy(&framed),
                String::from_utf8_lossy(&expected),
                "{}",
                schema[0].name
            );
        }
    }

    #[test]
    fn framing_rejects_what_the_snapshot_cannot_hold() {
        let refused = |field: PhysicalField, array: ArrayRef, max: usize| {
            let batch = RecordBatch::try_from_iter_with_nullable([("value", array, true)]).unwrap();
            framed_rows(&[field], &batch, 0..1, max, &|| Ok(()))
                .unwrap_err()
                .status
        };
        let int = |n: Option<i64>| Arc::new(Int64Array::from(vec![n])) as ArrayRef;
        assert_eq!(
            refused(field("n", PhysicalType::Int64), int(Some(123)), 2),
            413
        );
        let strict = PhysicalField {
            nullable: false,
            ..field("n", PhysicalType::Int64)
        };
        assert_eq!(refused(strict, int(None), 64), 500);
        let nan = Arc::new(Float64Array::from(vec![f64::NAN]));
        assert_eq!(refused(field("n", PhysicalType::Float64), nan, 64), 400);
        let date = Arc::new(Date32Array::from(vec![2_932_897]));
        assert_eq!(refused(field("n", PhysicalType::Date), date, 64), 500);
        let text = Arc::new(StringArray::from(vec!["abc"]));
        assert_eq!(refused(field("n", PhysicalType::String), text, 2), 413);
    }

    #[test]
    fn shared_hashing_keeps_the_row_order() {
        let schema = [field("id", PhysicalType::Int64)];
        let values = Int64Array::from_iter((0..60_001).map(|n| (n % 7 != 0).then_some(n)));
        let batch = RecordBatch::try_from_iter_with_nullable([(
            "id",
            Arc::new(values) as Arc<dyn Array>,
            true,
        )])
        .unwrap();
        let mut shared = Sha256::new();
        hash_rows(&mut shared, &schema, &batch, 64, &|| Ok(())).unwrap();
        let mut serial = Sha256::new();
        for i in 0..batch.num_rows() {
            let cell = encode(&schema[0], batch.column(0).as_ref(), i);
            frame(&mut serial, serde_json::to_vec(&[cell]).unwrap());
        }
        assert_eq!(shared.finalize(), serial.finalize());
    }
}
