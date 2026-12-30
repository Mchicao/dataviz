use std::cmp::Ordering;

use arrow_array::cast::AsArray;
use arrow_array::types::{
    Date32Type, Decimal128Type, Float64Type, Int64Type, TimestampMicrosecondType,
};
use arrow_array::{Array, BooleanArray, RecordBatch};
use arrow_cast::cast::{can_cast_types, cast};
use arrow_schema::{DECIMAL128_MAX_PRECISION, DataType, Schema, TimeUnit};
use arrow_select::filter::filter_record_batch;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use dataviz_service_core::external_source::{Comparison, RowFilter, SourceLiteral};

use crate::model::PackagedDataError;

type Orderings = Vec<Option<Ordering>>;

const MICROSECONDS: DataType = DataType::Timestamp(TimeUnit::Microsecond, None);

fn invalid() -> PackagedDataError {
    PackagedDataError::new("A data source filter has an invalid value")
}

fn failed(error: impl std::fmt::Display) -> PackagedDataError {
    PackagedDataError::new(format!(
        "A data source filter could not be applied: {error}"
    ))
}

fn date(value: &str) -> Result<NaiveDate, PackagedDataError> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid())
}

fn moment(value: &str) -> Result<i64, PackagedDataError> {
    NaiveDateTime::parse_from_str(&value.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
        .map(|value| value.and_utc().timestamp_micros())
        .map_err(|_| invalid())
}

fn compared<T>(
    values: impl Iterator<Item = Option<T>>,
    order: impl Fn(T) -> Option<Ordering>,
) -> Orderings {
    values.map(|value| value.and_then(&order)).collect()
}

fn converted(
    column: &dyn Array,
    to: &DataType,
    read: impl Fn(&dyn Array) -> Orderings,
) -> Result<Orderings, PackagedDataError> {
    if !can_cast_types(column.data_type(), to) {
        return Ok(vec![None; column.len()]);
    }
    let column = cast(column, to).map_err(failed)?;
    Ok(read(column.as_ref()))
}

fn exact_scale(data_type: &DataType) -> Option<i8> {
    match data_type {
        DataType::Decimal32(_, scale)
        | DataType::Decimal64(_, scale)
        | DataType::Decimal128(_, scale) => Some(*scale),
        data_type if data_type.is_integer() => Some(0),
        _ => None,
    }
}

fn scaled(number: &str, scale: i8) -> Option<(i128, Ordering)> {
    let (sign, body) = match number.strip_prefix('-') {
        Some(body) => ("-", body),
        None => ("", number.strip_prefix('+').unwrap_or(number)),
    };
    let (mantissa, exponent) = body.split_once(['e', 'E']).unwrap_or((body, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some((0, Ordering::Equal));
    }
    let (limit, beyond) = if sign.is_empty() {
        (i128::MAX, Ordering::Less)
    } else {
        (i128::MIN, Ordering::Greater)
    };
    let exponent = exponent
        .parse::<i64>()
        .unwrap_or(if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        });
    let size = i64::try_from(digits.len())
        .ok()?
        .checked_sub(i64::try_from(fraction.len()).ok()?)?
        .checked_add(i64::from(scale))?
        .saturating_add(exponent)
        .clamp(0, 40);
    let size = usize::try_from(size).ok()?;
    let (kept, cut) = digits.split_at(size.min(digits.len()));
    let Ok(value) = format!("{sign}0{kept:0<size$}").parse() else {
        return Some((limit, beyond));
    };
    let is_whole = cut.bytes().all(|digit| digit == b'0');
    Some((value, if is_whole { Ordering::Equal } else { beyond }))
}

fn compare(column: &dyn Array, literal: &SourceLiteral) -> Result<Orderings, PackagedDataError> {
    match literal {
        SourceLiteral::Null => Ok(vec![None; column.len()]),
        SourceLiteral::Text(expected) => converted(column, &DataType::Utf8, |column| {
            compared(column.as_string::<i32>().iter(), |value| {
                Some(value.cmp(expected.as_str()))
            })
        }),
        SourceLiteral::Boolean(expected) => converted(column, &DataType::Boolean, |column| {
            compared(column.as_boolean().iter(), |value| {
                Some(value.cmp(expected))
            })
        }),
        SourceLiteral::Number(expected) => {
            if column.data_type().is_integer()
                && let Ok(expected) = expected.parse::<i64>()
            {
                return converted(column, &DataType::Int64, |column| {
                    compared(column.as_primitive::<Int64Type>().iter(), |value| {
                        Some(value.cmp(&expected))
                    })
                });
            }
            let real: f64 = expected.parse().map_err(|_| invalid())?;
            if let Some(scale) = exact_scale(column.data_type())
                && let Some((expected, rest)) = scaled(expected, scale)
            {
                let exact = DataType::Decimal128(DECIMAL128_MAX_PRECISION, scale);
                return converted(column, &exact, |column| {
                    compared(column.as_primitive::<Decimal128Type>().iter(), |value| {
                        Some(value.cmp(&expected).then(rest))
                    })
                });
            }
            converted(column, &DataType::Float64, |column| {
                compared(column.as_primitive::<Float64Type>().iter(), |value| {
                    value.partial_cmp(&real)
                })
            })
        }
        SourceLiteral::Date(expected) => {
            let expected = date(expected)?;
            if matches!(column.data_type(), DataType::Timestamp(_, _)) {
                let expected = expected
                    .and_time(NaiveTime::MIN)
                    .and_utc()
                    .timestamp_micros();
                return moments(column, expected);
            }
            let expected = Date32Type::from_naive_date(expected);
            converted(column, &DataType::Date32, |column| {
                compared(column.as_primitive::<Date32Type>().iter(), |value| {
                    Some(value.cmp(&expected))
                })
            })
        }
        SourceLiteral::DateTime(expected) => moments(column, moment(expected)?),
    }
}

fn moments(column: &dyn Array, expected: i64) -> Result<Orderings, PackagedDataError> {
    converted(column, &MICROSECONDS, |column| {
        compared(
            column.as_primitive::<TimestampMicrosecondType>().iter(),
            |value| Some(value.cmp(&expected)),
        )
    })
}

fn keeps(comparison: Comparison, order: Option<Ordering>) -> bool {
    match comparison {
        Comparison::Ne => order != Some(Ordering::Equal),
        Comparison::Eq => order == Some(Ordering::Equal),
        Comparison::Lt => order == Some(Ordering::Less),
        Comparison::Gt => order == Some(Ordering::Greater),
        Comparison::Le => order.is_some_and(Ordering::is_le),
        Comparison::Ge => order.is_some_and(Ordering::is_ge),
    }
}

fn kept(filter: &RowFilter, batch: &RecordBatch) -> Result<Vec<bool>, PackagedDataError> {
    let combined = |items: &[RowFilter], start: bool| {
        let mut rows = vec![start; batch.num_rows()];
        for item in items {
            for (row, keep) in rows.iter_mut().zip(kept(item, batch)?) {
                *row = if start { *row && keep } else { *row || keep };
            }
        }
        Ok(rows)
    };
    match filter {
        RowFilter::All { items } => combined(items, true),
        RowFilter::Any { items } => combined(items, false),
        RowFilter::Compare {
            column,
            comparison,
            literal,
        } => {
            let column = batch
                .column_by_name(&column.column)
                .ok_or_else(|| failed("its column is missing"))?;
            if *literal == SourceLiteral::Null {
                let wanted = match comparison {
                    Comparison::Eq => true,
                    Comparison::Ne => false,
                    _ => return Err(invalid()),
                };
                return Ok((0..column.len())
                    .map(|row| is_missing(column.as_ref(), row) == wanted)
                    .collect());
            }
            Ok(compare(column.as_ref(), literal)?
                .into_iter()
                .map(|order| keeps(*comparison, order))
                .collect())
        }
    }
}

fn is_missing(column: &dyn Array, row: usize) -> bool {
    *column.data_type() == DataType::Null || column.is_null(row)
}

pub fn keep_rows(
    schema: &Schema,
    batches: Vec<RecordBatch>,
    filters: &[RowFilter],
) -> Result<Vec<RecordBatch>, PackagedDataError> {
    let usable: Vec<_> = filters
        .iter()
        .filter(|filter| {
            filter
                .columns()
                .iter()
                .all(|column| schema.index_of(&column.column).is_ok())
        })
        .collect();
    if usable.is_empty() {
        return Ok(batches);
    }
    batches
        .into_iter()
        .map(|batch| {
            let mut rows = vec![true; batch.num_rows()];
            for filter in &usable {
                for (row, keep) in rows.iter_mut().zip(kept(filter, &batch)?) {
                    *row &= keep;
                }
            }
            filter_record_batch(&batch, &BooleanArray::from(rows)).map_err(failed)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::{
        ArrayRef, Date32Array, Decimal128Array, Float64Array, Int64Array, NullArray, StringArray,
        TimestampMicrosecondArray,
    };
    use dataviz_service_core::external_source::ColumnRef;

    use super::*;

    fn day(value: &str) -> i32 {
        Date32Type::from_naive_date(date(value).unwrap())
    }

    fn rows() -> RecordBatch {
        let columns: [(&str, ArrayRef); 7] = [
            ("Id", Arc::new(Int64Array::from(vec![1, 2, 3, 4]))),
            (
                "Region",
                Arc::new(StringArray::from(vec![
                    Some("West"),
                    Some("East"),
                    None,
                    Some("west"),
                ])),
            ),
            (
                "Sales",
                Arc::new(Float64Array::from(vec![
                    Some(10.0),
                    Some(20.5),
                    None,
                    Some(f64::NAN),
                ])),
            ),
            (
                "Price",
                Arc::new(
                    Decimal128Array::from(vec![Some(110), Some(250), None, Some(110)])
                        .with_precision_and_scale(10, 2)
                        .unwrap(),
                ),
            ),
            (
                "Day",
                Arc::new(Date32Array::from(vec![
                    Some(day("2024-01-01")),
                    Some(day("2024-06-30")),
                    None,
                    Some(day("2025-01-01")),
                ])),
            ),
            (
                "Moment",
                Arc::new(TimestampMicrosecondArray::from(vec![
                    Some(moment("2024-01-01 00:00:00").unwrap()),
                    Some(moment("2024-01-01 08:30:00").unwrap()),
                    None,
                    Some(moment("2025-01-01 00:00:00").unwrap()),
                ])),
            ),
            ("Empty", Arc::new(NullArray::new(4))),
        ];
        RecordBatch::try_from_iter_with_nullable(
            columns
                .into_iter()
                .map(|(name, column)| (name, column, true)),
        )
        .unwrap()
    }

    fn is(column: &str, comparison: Comparison, literal: SourceLiteral) -> RowFilter {
        RowFilter::Compare {
            column: ColumnRef {
                relation: String::new(),
                column: column.into(),
            },
            comparison,
            literal,
        }
    }

    fn ids(filters: &[RowFilter]) -> Vec<i64> {
        let batch = rows();
        keep_rows(&batch.schema(), vec![batch], filters)
            .unwrap()
            .iter()
            .flat_map(|batch| {
                batch
                    .column(0)
                    .as_primitive::<Int64Type>()
                    .values()
                    .to_vec()
            })
            .collect()
    }

    fn text(value: &str) -> SourceLiteral {
        SourceLiteral::Text(value.into())
    }

    fn number(value: &str) -> SourceLiteral {
        SourceLiteral::Number(value.into())
    }

    #[test]
    fn included_and_excluded_members_treat_missing_values_like_tableau() {
        assert_eq!(ids(&[is("Region", Comparison::Eq, text("West"))]), [1]);
        assert_eq!(
            ids(&[is("Region", Comparison::Ne, text("West"))]),
            [2, 3, 4]
        );
        assert_eq!(
            ids(&[is("Region", Comparison::Eq, SourceLiteral::Null)]),
            [3]
        );
        assert_eq!(
            ids(&[is("Region", Comparison::Ne, SourceLiteral::Null)]),
            [1, 2, 4]
        );
        assert_eq!(
            ids(&[is("Empty", Comparison::Eq, SourceLiteral::Null)]),
            [1, 2, 3, 4]
        );
    }

    #[test]
    fn ranges_drop_missing_values() {
        assert_eq!(ids(&[is("Sales", Comparison::Ge, number("10"))]), [1, 2]);
        assert_eq!(ids(&[is("Sales", Comparison::Lt, number("20.5"))]), [1]);
        assert_eq!(ids(&[is("Price", Comparison::Eq, number("1.1"))]), [1, 4]);
        assert_eq!(ids(&[is("Id", Comparison::Gt, number("2"))]), [3, 4]);
        assert_eq!(ids(&[is("Id", Comparison::Le, number("2.5"))]), [1, 2]);
    }

    fn passes(column: ArrayRef, comparison: Comparison, literal: &str) -> Vec<bool> {
        let batch = RecordBatch::try_from_iter([("Value", column)]).unwrap();
        kept(&is("Value", comparison, number(literal)), &batch).unwrap()
    }

    #[test]
    fn integers_compare_exactly_with_any_spelling() {
        let near: ArrayRef = Arc::new(Int64Array::from(vec![
            9_007_199_254_740_992,
            9_007_199_254_740_993,
        ]));
        for (comparison, literal, expected) in [
            (Comparison::Eq, "9007199254740992.0", [true, false]),
            (Comparison::Eq, "9.007199254740993e15", [false, true]),
            (Comparison::Eq, "90071992547409930E-1", [false, true]),
            (Comparison::Gt, "9007199254740992.5", [false, true]),
            (Comparison::Ne, "9007199254740992.5", [true, true]),
        ] {
            assert_eq!(
                passes(near.clone(), comparison, literal),
                expected,
                "{literal}"
            );
        }
        let limits: ArrayRef = Arc::new(Int64Array::from(vec![i64::MIN, i64::MAX]));
        for (comparison, literal, expected) in [
            (Comparison::Eq, "9223372036854775808", [false, false]),
            (Comparison::Lt, "9223372036854775808", [true, true]),
            (Comparison::Eq, "-9223372036854775808.0", [true, false]),
            (Comparison::Lt, "1e99999999999999999999", [true, true]),
            (Comparison::Gt, "-1e400", [true, true]),
            (Comparison::Gt, "1e-99999999999999999999", [false, true]),
            (Comparison::Gt, "-0.0", [false, true]),
            (Comparison::Lt, "inf", [true, true]),
        ] {
            assert_eq!(
                passes(limits.clone(), comparison, literal),
                expected,
                "{literal}"
            );
        }
        let below: ArrayRef = Arc::new(Int64Array::from(vec![-3, -2]));
        assert_eq!(passes(below.clone(), Comparison::Lt, "-2.5"), [true, false]);
        assert_eq!(passes(below, Comparison::Gt, "-2.5"), [false, true]);
    }

    #[test]
    fn decimals_compare_exactly() {
        let amounts: ArrayRef = Arc::new(
            Decimal128Array::from(vec![
                1_234_567_890_123_456_789_011,
                1_234_567_890_123_456_789_012,
            ])
            .with_precision_and_scale(38, 2)
            .unwrap(),
        );
        for (comparison, literal, expected) in [
            (Comparison::Eq, "12345678901234567890.12", [false, true]),
            (Comparison::Eq, "1234567890123456789011e-2", [true, false]),
            (Comparison::Gt, "12345678901234567890.115", [false, true]),
            (Comparison::Lt, "1e40", [true, true]),
        ] {
            assert_eq!(
                passes(amounts.clone(), comparison, literal),
                expected,
                "{literal}"
            );
        }
        let batch = rows();
        for literal in ["x", "", "1e", "1.2.3"] {
            let wrong = [is("Price", Comparison::Eq, number(literal))];
            assert!(keep_rows(&batch.schema(), vec![batch.clone()], &wrong).is_err());
        }
    }

    #[test]
    fn dates_compare_with_dates_and_moments() {
        let end = SourceLiteral::Date("2024-12-31".into());
        assert_eq!(ids(&[is("Day", Comparison::Le, end.clone())]), [1, 2]);
        assert_eq!(ids(&[is("Moment", Comparison::Le, end)]), [1, 2]);
        let start = SourceLiteral::Date("2024-01-01".into());
        assert_eq!(ids(&[is("Moment", Comparison::Eq, start)]), [1]);
        let morning = SourceLiteral::DateTime("2024-01-01 08:00:00".into());
        assert_eq!(ids(&[is("Moment", Comparison::Gt, morning)]), [2, 4]);
    }

    #[test]
    fn filters_combine_and_skip_columns_that_are_not_packaged() {
        let either = RowFilter::Any {
            items: vec![
                is("Region", Comparison::Eq, text("East")),
                is("Region", Comparison::Eq, SourceLiteral::Null),
            ],
        };
        assert_eq!(ids(std::slice::from_ref(&either)), [2, 3]);
        assert_eq!(
            ids(&[either, is("Sales", Comparison::Gt, number("0"))]),
            [2]
        );
        assert_eq!(
            ids(&[is("Gone", Comparison::Eq, number("1"))]),
            [1, 2, 3, 4]
        );
        assert_eq!(ids(&[RowFilter::Any { items: Vec::new() }]), [0; 0]);
    }

    #[test]
    fn a_value_of_another_type_matches_nothing() {
        assert_eq!(ids(&[is("Region", Comparison::Eq, number("1"))]), [0; 0]);
        assert_eq!(
            ids(&[is("Day", Comparison::Eq, SourceLiteral::Boolean(true))]),
            [0; 0]
        );
        let batch = rows();
        let wrong = [is("Day", Comparison::Eq, SourceLiteral::Date("x".into()))];
        assert!(keep_rows(&batch.schema(), vec![batch], &wrong).is_err());
    }
}
