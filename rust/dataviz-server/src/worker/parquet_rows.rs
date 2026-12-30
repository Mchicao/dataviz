use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use arrow_array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array, Int8Array,
    Int16Array, Int32Array, Int64Array, LargeStringArray, StringArray, StringViewArray,
    TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray, UInt8Array, UInt16Array, UInt32Array, UInt64Array,
};
use arrow_schema::{DataType as ArrowType, TimeUnit};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use dataviz_service_sources::format_decimal_i128;
use parquet::arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder};
use pbip_exporter::rows::RowSource;
use serde_json::{Value, json};

const BATCH_ROWS: usize = 1024;

fn arrow_cell_json(col: &dyn Array, row: usize) -> Value {
    if col.is_null(row) {
        return Value::Null;
    }
    macro_rules! cell {
        ($array:ty) => {
            col.as_any().downcast_ref::<$array>().unwrap().value(row)
        };
    }
    let finite = |value: f64| {
        if value.is_finite() {
            json!(value)
        } else {
            Value::Null
        }
    };
    match col.data_type() {
        ArrowType::Boolean => json!(cell!(BooleanArray)),
        ArrowType::Int8 => json!(cell!(Int8Array)),
        ArrowType::Int16 => json!(cell!(Int16Array)),
        ArrowType::Int32 => json!(cell!(Int32Array)),
        ArrowType::Int64 => json!(cell!(Int64Array)),
        ArrowType::UInt8 => json!(cell!(UInt8Array)),
        ArrowType::UInt16 => json!(cell!(UInt16Array)),
        ArrowType::UInt32 => json!(cell!(UInt32Array)),
        ArrowType::UInt64 => json!(cell!(UInt64Array)),
        ArrowType::Float32 => finite(f64::from(cell!(Float32Array))),
        ArrowType::Float64 => finite(cell!(Float64Array)),
        ArrowType::Utf8 => json!(cell!(StringArray)),
        ArrowType::LargeUtf8 => json!(cell!(LargeStringArray)),
        ArrowType::Utf8View => json!(cell!(StringViewArray)),
        ArrowType::Date32 => NaiveDate::from_ymd_opt(1970, 1, 1)
            .and_then(|epoch| {
                epoch.checked_add_signed(TimeDelta::days(i64::from(cell!(Date32Array))))
            })
            .map_or(Value::Null, |d| json!(d.format("%Y-%m-%d").to_string())),
        ArrowType::Decimal128(_, scale) => json!(format_decimal_i128(
            cell!(Decimal128Array),
            u8::try_from(*scale).unwrap_or(0)
        )),
        ArrowType::Timestamp(unit, tz) => {
            let dt = match unit {
                TimeUnit::Second => DateTime::<Utc>::from_timestamp(cell!(TimestampSecondArray), 0),
                TimeUnit::Millisecond => {
                    DateTime::<Utc>::from_timestamp_millis(cell!(TimestampMillisecondArray))
                }
                TimeUnit::Microsecond => {
                    DateTime::<Utc>::from_timestamp_micros(cell!(TimestampMicrosecondArray))
                }
                TimeUnit::Nanosecond => Some(DateTime::<Utc>::from_timestamp_nanos(cell!(
                    TimestampNanosecondArray
                ))),
            };
            dt.map_or(Value::Null, |ts| {
                let text = if tz.is_some() {
                    ts.to_rfc3339()
                } else {
                    ts.naive_utc().format("%Y-%m-%dT%H:%M:%S%.f").to_string()
                };
                json!(text)
            })
        }
        _ => Value::Null,
    }
}

type Reader = ParquetRecordBatchReaderBuilder<File>;

fn reader(path: &Path) -> io::Result<Reader> {
    Ok(Reader::try_new(File::open(path)?)?.with_batch_size(BATCH_ROWS))
}

pub(super) struct ParquetRows {
    path: PathBuf,
    columns: Vec<String>,
    rows: usize,
}

impl ParquetRows {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let found = reader(path)?;
        let rows = usize::try_from(found.metadata().file_metadata().num_rows())
            .map_err(io::Error::other)?;
        let fields = found.schema().fields();
        Ok(Self {
            path: path.to_owned(),
            columns: fields.iter().map(|field| field.name().clone()).collect(),
            rows,
        })
    }

    pub(super) fn columns(&self) -> Vec<String> {
        self.columns.clone()
    }
}

impl RowSource for ParquetRows {
    fn row_count(&self) -> usize {
        self.rows
    }

    fn read(
        &self,
        wanted: Option<&[usize]>,
        each: &mut dyn FnMut(&[Value]) -> bool,
    ) -> io::Result<()> {
        let mut places: Vec<usize> = match wanted {
            Some(wanted) => wanted
                .iter()
                .copied()
                .filter(|index| *index < self.columns.len())
                .collect(),
            None => (0..self.columns.len()).collect(),
        };
        places.sort_unstable();
        places.dedup();
        let found = reader(&self.path)?;
        let mask = ProjectionMask::roots(found.parquet_schema(), places.iter().copied());
        let mut row = vec![Value::Null; self.columns.len()];
        for batch in found.with_projection(mask).build()? {
            let batch = batch.map_err(io::Error::other)?;
            for at in 0..batch.num_rows() {
                for (column, &place) in batch.columns().iter().zip(&places) {
                    row[place] = arrow_cell_json(column.as_ref(), at);
                }
                if !each(&row) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::{ArrayRef, RecordBatch};
    use parquet::arrow::ArrowWriter;

    use super::*;

    #[test]
    fn rows_are_read_in_batches_and_can_be_read_again() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rows.parquet");
        let numbers: ArrayRef = Arc::new(Int64Array::from_iter_values(0..3000));
        let texts: ArrayRef = Arc::new(StringArray::from_iter_values(
            (0..3000).map(|number| format!("row {number}")),
        ));
        let batch = RecordBatch::try_from_iter([("n", numbers), ("s", texts)]).unwrap();
        let mut writer =
            ArrowWriter::try_new(File::create(&path).unwrap(), batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        let source = ParquetRows::open(&path).unwrap();
        assert_eq!(
            (source.columns(), source.row_count()),
            (vec!["n".into(), "s".into()], 3000)
        );
        let read = |wanted: Option<&[usize]>, limit: usize| {
            let mut rows = Vec::new();
            source
                .read(wanted, &mut |row| {
                    rows.push(row.to_vec());
                    rows.len() < limit
                })
                .unwrap();
            rows
        };
        let all = read(None, usize::MAX);
        assert_eq!(all.len(), 3000);
        assert_eq!(all[2999], [json!(2999), json!("row 2999")]);
        assert_eq!(
            read(Some(&[1, 7]), 2),
            [[Value::Null, json!("row 0")], [Value::Null, json!("row 1")]]
        );
    }

    #[test]
    fn exported_decimals_and_dates_keep_their_sign_and_day() {
        let decimals = |scale: i8| {
            Decimal128Array::from(vec![-5, 12_345])
                .with_precision_and_scale(38, scale)
                .unwrap()
        };
        let cents = decimals(2);
        assert_eq!(arrow_cell_json(&cents, 0), "-0.05");
        assert_eq!(arrow_cell_json(&cents, 1), "123.45");
        assert_eq!(arrow_cell_json(&decimals(0), 0), "-5");
        assert_eq!(
            arrow_cell_json(&Date32Array::from(vec![-1]), 0),
            "1969-12-31"
        );
    }
}
