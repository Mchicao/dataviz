use std::sync::Arc;

use arrow_array::array::{
    Array, ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float64Array,
    Int64Array, IntervalMonthDayNanoArray, LargeBinaryArray, StringArray, Time64MicrosecondArray,
    TimestampMicrosecondArray,
};
use arrow_array::{ArrowPrimitiveType, PrimitiveArray, RecordBatch};
use arrow_cast::{CastOptions, cast_with_options};
use arrow_schema::{DataType, Field, IntervalUnit, Schema, SchemaRef, TimeUnit};

const KIND_NULL: u8 = 0;
const KIND_BOOLEAN: u8 = 1;
const KIND_INT64: u8 = 2;
const KIND_FLOAT64: u8 = 3;
const KIND_TEXT: u8 = 4;
const KIND_DATE: u8 = 5;
const KIND_TIMESTAMP: u8 = 6;
const KIND_DECIMAL: u8 = 7;
const KIND_BINARY: u8 = 8;
const KIND_TIME: u8 = 9;
const KIND_TIMESTAMP_ZONED: u8 = 10;
const KIND_INTERVAL: u8 = 11;

#[derive(Default)]
pub struct Encoder {
    bytes: Vec<u8>,
}

impl Encoder {
    pub fn byte(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub fn flag(&mut self, value: bool) {
        self.byte(u8::from(value));
    }

    pub fn word(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn signed(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub fn size(&mut self, value: usize) -> Result<(), String> {
        let value = u32::try_from(value)
            .map_err(|_| format!("Hyper result is too large to transfer: {value}"))?;
        self.bytes.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    pub fn text(&mut self, value: &str) -> Result<(), String> {
        self.size(value.len())?;
        self.bytes.extend_from_slice(value.as_bytes());
        Ok(())
    }

    pub fn texts(&mut self, values: &[String]) -> Result<(), String> {
        self.size(values.len())?;
        values.iter().try_for_each(|value| self.text(value))
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }

    pub fn schema(&mut self, schema: &Schema) -> Result<(), String> {
        self.size(schema.fields().len())?;
        for field in schema.fields() {
            let (precision, scale) = match field.data_type() {
                DataType::Decimal128(precision, scale) => {
                    (*precision, u8::try_from(*scale).unwrap_or(0))
                }
                _ => (0, 0),
            };
            let zone = match field.data_type() {
                DataType::Timestamp(_, Some(zone)) => zone.as_ref(),
                _ => "",
            };
            self.byte(kind_of(field.data_type())?);
            self.flag(field.is_nullable());
            self.byte(precision);
            self.byte(scale);
            self.text(zone)?;
        }
        Ok(())
    }

    pub fn batch(&mut self, batch: &RecordBatch) -> Result<(), String> {
        self.word(batch.num_rows() as u64);
        self.size(batch.num_columns())?;
        batch
            .columns()
            .iter()
            .try_for_each(|column| self.column(column))
    }

    fn column(&mut self, column: &ArrayRef) -> Result<(), String> {
        let kind = kind_of(column.data_type())?;
        self.byte(kind);
        if kind == KIND_NULL {
            return Ok(());
        }
        self.validity(column.as_ref());
        match kind {
            KIND_BOOLEAN => {
                let values = downcast::<BooleanArray>(column)?;
                self.bytes
                    .extend(values.iter().map(|value| u8::from(value == Some(true))));
            }
            KIND_INT64 => self.fixed(downcast::<Int64Array>(column)?, i64::to_le_bytes),
            KIND_FLOAT64 => self.fixed(downcast::<Float64Array>(column)?, f64::to_le_bytes),
            KIND_DATE => self.fixed(downcast::<Date32Array>(column)?, i32::to_le_bytes),
            KIND_TIMESTAMP | KIND_TIMESTAMP_ZONED => self.fixed(
                downcast::<TimestampMicrosecondArray>(column)?,
                i64::to_le_bytes,
            ),
            KIND_TIME => self.fixed(
                downcast::<Time64MicrosecondArray>(column)?,
                i64::to_le_bytes,
            ),
            KIND_DECIMAL => self.fixed(downcast::<Decimal128Array>(column)?, i128::to_le_bytes),
            KIND_INTERVAL => self.fixed(downcast::<IntervalMonthDayNanoArray>(column)?, |value| {
                let mut out = [0; 16];
                out[..4].copy_from_slice(&value.months.to_le_bytes());
                out[4..8].copy_from_slice(&value.days.to_le_bytes());
                out[8..].copy_from_slice(&value.nanoseconds.to_le_bytes());
                out
            }),
            KIND_TEXT => {
                let values = downcast::<StringArray>(column)?;
                self.variable(values.iter().map(|value| value.map(str::as_bytes)))?;
            }
            _ => {
                if let Some(values) = column.as_any().downcast_ref::<LargeBinaryArray>() {
                    self.variable(values.iter())?;
                } else {
                    self.variable(downcast::<BinaryArray>(column)?.iter())?;
                }
            }
        }
        Ok(())
    }

    fn validity(&mut self, column: &dyn Array) {
        self.flag(column.null_count() > 0);
        if column.null_count() == 0 {
            return;
        }
        let start = self.bytes.len();
        self.bytes.resize(start + column.len().div_ceil(8), 0);
        for row in (0..column.len()).filter(|row| column.is_valid(*row)) {
            self.bytes[start + row / 8] |= 1 << (row % 8);
        }
    }

    fn fixed<T: ArrowPrimitiveType, const WIDTH: usize>(
        &mut self,
        column: &PrimitiveArray<T>,
        encode: impl Fn(T::Native) -> [u8; WIDTH],
    ) {
        self.bytes.reserve(column.len() * WIDTH);
        for (row, value) in column.values().iter().enumerate() {
            let known = if column.is_valid(row) {
                *value
            } else {
                T::Native::default()
            };
            self.bytes.extend_from_slice(&encode(known));
        }
    }

    fn variable<'a>(
        &mut self,
        values: impl Iterator<Item = Option<&'a [u8]>> + Clone,
    ) -> Result<(), String> {
        for value in values.clone() {
            self.size(value.map_or(0, <[u8]>::len))?;
        }
        for value in values.flatten() {
            self.bytes.extend_from_slice(value);
        }
        Ok(())
    }
}

fn downcast<T: 'static>(column: &ArrayRef) -> Result<&T, String> {
    column
        .as_any()
        .downcast_ref::<T>()
        .ok_or_else(|| unsupported(column.data_type()))
}

fn unsupported(source: &DataType) -> String {
    format!("Unsupported Hyper column type: {source}")
}

fn kind_of(source: &DataType) -> Result<u8, String> {
    Ok(match source {
        DataType::Null => KIND_NULL,
        DataType::Boolean => KIND_BOOLEAN,
        DataType::Int64 => KIND_INT64,
        DataType::Float64 => KIND_FLOAT64,
        DataType::Utf8 => KIND_TEXT,
        DataType::Date32 => KIND_DATE,
        DataType::Timestamp(TimeUnit::Microsecond, None) => KIND_TIMESTAMP,
        DataType::Timestamp(TimeUnit::Microsecond, Some(_)) => KIND_TIMESTAMP_ZONED,
        DataType::Decimal128(_, scale) if *scale >= 0 => KIND_DECIMAL,
        DataType::Binary | DataType::LargeBinary => KIND_BINARY,
        DataType::Time64(TimeUnit::Microsecond) => KIND_TIME,
        DataType::Interval(IntervalUnit::MonthDayNano) => KIND_INTERVAL,
        other => return Err(unsupported(other)),
    })
}

fn stored_type(source: &DataType) -> DataType {
    match source {
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32 => DataType::Int64,
        DataType::Float16 | DataType::Float32 => DataType::Float64,
        DataType::Date64 => DataType::Date32,
        DataType::LargeUtf8 | DataType::Utf8View => DataType::Utf8,
        DataType::Timestamp(_, zone) => DataType::Timestamp(TimeUnit::Microsecond, zone.clone()),
        other => other.clone(),
    }
}

pub fn stored_schema(source: &Schema) -> SchemaRef {
    let fields: Vec<Field> = source
        .fields()
        .iter()
        .map(|field| {
            Field::new(
                field.name().clone(),
                stored_type(field.data_type()),
                field.is_nullable(),
            )
        })
        .collect();
    Arc::new(Schema::new(fields))
}

pub fn stored_batch(schema: &SchemaRef, batch: &RecordBatch) -> Result<RecordBatch, String> {
    let strict = CastOptions {
        safe: false,
        ..CastOptions::default()
    };
    let columns = batch
        .columns()
        .iter()
        .zip(schema.fields())
        .map(|(column, field)| {
            if column.data_type() == field.data_type() {
                return Ok(Arc::clone(column));
            }
            cast_with_options(column, field.data_type(), &strict)
                .map_err(|err| format!("Unsupported Hyper column value: {err}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    RecordBatch::try_new(Arc::clone(schema), columns)
        .map_err(|err| format!("Arrow schema mismatch: {err}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::RecordBatch;
    use arrow_array::array::{
        ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, DurationSecondArray,
        Float32Array, Int16Array, IntervalMonthDayNanoArray, NullArray, StringArray,
        Time64MicrosecondArray, TimestampMicrosecondArray, TimestampSecondArray,
    };

    use arrow_array::types::IntervalMonthDayNano;

    use super::{Encoder, stored_batch, stored_schema};

    fn encoded(batch: &RecordBatch) -> Result<(String, String), String> {
        let schema = stored_schema(&batch.schema());
        let mut shape = Encoder::default();
        shape.schema(&schema)?;
        let mut rows = Encoder::default();
        rows.batch(&stored_batch(&schema, batch)?)?;
        Ok((hex(&shape.finish()), hex(&rows.finish())))
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn single(column: ArrayRef) -> RecordBatch {
        RecordBatch::try_from_iter_with_nullable([("c", column, true)]).expect("batch")
    }

    #[test]
    fn every_supported_type_has_a_fixed_layout() {
        let cases: Vec<(ArrayRef, &str, &str)> = vec![
            (Arc::new(NullArray::new(2)), "0001000000000000", "00"),
            (
                Arc::new(BooleanArray::from(vec![Some(true), None])),
                "0101000000000000",
                "0101010100",
            ),
            (
                Arc::new(Int16Array::from(vec![None, Some(-2)])),
                "0201000000000000",
                "0201020000000000000000feffffffffffffff",
            ),
            (
                Arc::new(Float32Array::from(vec![1.5, -0.5])),
                "0301000000000000",
                "0300000000000000f83f000000000000e0bf",
            ),
            (
                Arc::new(StringArray::from(vec![Some("ñ"), None])),
                "0401000000000000",
                "0401010200000000000000c3b1",
            ),
            (
                Arc::new(Date32Array::from(vec![-1, 1])),
                "0501000000000000",
                "0500ffffffff01000000",
            ),
            (
                Arc::new(TimestampSecondArray::from(vec![1, -1])),
                "0601000000000000",
                "060040420f0000000000c0bdf0ffffffffff",
            ),
            (
                Arc::new(
                    Decimal128Array::from(vec![Some(-5), None])
                        .with_precision_and_scale(20, 3)
                        .expect("decimal"),
                ),
                "0701140300000000",
                "070101fbffffffffffffffffffffffffffffff00000000000000000000000000000000",
            ),
            (
                Arc::new(BinaryArray::from(vec![b"\x00\xff".as_slice(), b""])),
                "0801000000000000",
                "0800020000000000000000ff",
            ),
            (
                Arc::new(Time64MicrosecondArray::from(vec![1, 2])),
                "0901000000000000",
                "090001000000000000000200000000000000",
            ),
            (
                Arc::new(TimestampMicrosecondArray::from(vec![1, 2]).with_timezone("UTC")),
                "0a01000003000000555443",
                "0a0001000000000000000200000000000000",
            ),
            (
                Arc::new(IntervalMonthDayNanoArray::from(vec![
                    None,
                    Some(IntervalMonthDayNano::new(1, -2, 3)),
                ])),
                "0b01000000000000",
                "0b01020000000000000000000000000000000001000000feffffff0300000000000000",
            ),
        ];
        for (column, shape, rows) in cases {
            let found = encoded(&single(column)).expect("encoded");
            assert_eq!(found.0, format!("01000000{shape}"));
            assert_eq!(found.1, format!("020000000000000001000000{rows}"));
        }
    }

    #[test]
    fn sliced_columns_keep_their_own_rows() {
        let batch = single(Arc::new(StringArray::from(vec![
            Some("skipped"),
            None,
            Some("b"),
        ])));
        let (_, rows) = encoded(&batch.slice(1, 2)).expect("encoded");
        assert_eq!(rows, "020000000000000001000000040102000000000100000062");
    }

    #[test]
    fn unsupported_types_and_values_are_named() {
        let duration = single(Arc::new(DurationSecondArray::new_null(1)));
        let refused = encoded(&duration).expect_err("duration");
        assert!(refused.starts_with("Unsupported Hyper column type: Duration"));
        let overflow = single(Arc::new(TimestampSecondArray::from(vec![i64::MAX])));
        let refused = encoded(&overflow).expect_err("overflow");
        assert!(refused.starts_with("Unsupported Hyper column value: "));
    }
}
