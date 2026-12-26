use std::sync::Arc;

use arrow_array::builder::StringBuilder;
use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, StringArray};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use dataviz_service_core::time::{push_micros, push_seconds};

use crate::error::{PbixModelError, PbixResult};
use crate::schema::decode_scaled_value;
use crate::vertipaq::{
    ColumnDecodeMode, ColumnDecoder, DictionaryValues, XM_DATA_ID_NULL, XM_FIRST_DATA_ID,
};

const EXCEL_EPOCH_UNIX_SECS: i128 = -2_209_161_600;
const MICROS_PER_SEC: i128 = 1_000_000;
const MICROS_PER_DAY: i128 = 86_400 * MICROS_PER_SEC;
const MICROS_PER_DAY_F64: f64 = 86_400_000_000.0;
const EXACT_F64_INTEGER: u128 = 1 << 53;
const MIN_TS_MICROS: i128 = -62_135_596_800 * MICROS_PER_SEC;
const MAX_TS_MICROS: i128 = 253_402_300_799 * MICROS_PER_SEC + 999_999;

fn arrow_type_for_pbix(kind: &str) -> PbixResult<DataType> {
    match kind {
        "int64" => Ok(DataType::Int64),
        "double" | "decimal" => Ok(DataType::Float64),
        "boolean" => Ok(DataType::Boolean),
        "string" | "dateTime" => Ok(DataType::Utf8),
        _ => Err(PbixModelError::invalid("invalid_table_schema")),
    }
}

pub(crate) fn build_arrow_schema(columns: &[(String, String)]) -> PbixResult<SchemaRef> {
    let mut fields = Vec::with_capacity(columns.len());
    for (name, kind) in columns {
        fields.push(Field::new(name.clone(), arrow_type_for_pbix(kind)?, true));
    }
    Ok(Arc::new(Schema::new(fields)))
}

fn currency_f64(raw: i128) -> PbixResult<f64> {
    if raw.unsigned_abs() <= EXACT_F64_INTEGER {
        return Ok(raw as f64 / 10_000.0);
    }
    parse_currency_f64(raw)
}

fn parse_currency_f64(raw: i128) -> PbixResult<f64> {
    let neg = raw < 0;
    let abs = raw.unsigned_abs();
    let whole = abs / 10_000;
    let frac = abs % 10_000;
    let text = if neg {
        format!("-{whole}.{frac:04}")
    } else {
        format!("{whole}.{frac:04}")
    };
    let parsed = text
        .parse::<f64>()
        .map_err(|_| PbixModelError::invalid("invalid_row_value"))?;
    if !parsed.is_finite() {
        return Err(PbixModelError::invalid("invalid_row_value"));
    }
    Ok(if parsed == 0.0 { 0.0 } else { parsed })
}

fn push_unix_micros(out: &mut String, micros: i128) -> PbixResult<()> {
    if !(MIN_TS_MICROS..=MAX_TS_MICROS).contains(&micros) {
        return Err(PbixModelError::invalid("invalid_row_value"));
    }
    let value = i64::try_from(micros)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_micros)
        .ok_or_else(|| PbixModelError::invalid("invalid_row_value"))?
        .naive_utc();
    if micros.rem_euclid(MICROS_PER_SEC) == 0 {
        push_seconds(out, value);
    } else {
        push_micros(out, value);
    }
    Ok(())
}

fn unix_micros_from_days_f64(days: f64) -> PbixResult<i128> {
    let delta = (days * MICROS_PER_DAY_F64).round_ties_even();
    if !delta.is_finite() {
        return Err(PbixModelError::invalid("invalid_row_value"));
    }
    (EXCEL_EPOCH_UNIX_SECS * MICROS_PER_SEC)
        .checked_add(delta as i128)
        .ok_or_else(|| PbixModelError::invalid("invalid_row_value"))
}

fn unix_micros_from_days_i64(days: i64) -> i128 {
    EXCEL_EPOCH_UNIX_SECS * MICROS_PER_SEC + i128::from(days) * MICROS_PER_DAY
}

pub fn is_valid_naive_temporal(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 19 {
        return false;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return false;
    }
    let digit_slice = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let (year_s, month_s, day_s, hour_s, min_s, sec_s) = (
        &value[0..4],
        &value[5..7],
        &value[8..10],
        &value[11..13],
        &value[14..16],
        &value[17..19],
    );
    if !digit_slice(year_s)
        || !digit_slice(month_s)
        || !digit_slice(day_s)
        || !digit_slice(hour_s)
        || !digit_slice(min_s)
        || !digit_slice(sec_s)
    {
        return false;
    }
    if bytes.len() > 19 {
        if bytes[19] != b'.' {
            return false;
        }
        let frac = &value[20..];
        if frac.is_empty() || frac.len() > 9 || !digit_slice(frac) {
            return false;
        }
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        year_s.parse::<i32>(),
        month_s.parse::<u32>(),
        day_s.parse::<u32>(),
    ) else {
        return false;
    };
    if !(1..=9999).contains(&year) {
        return false;
    }
    let (Ok(hour), Ok(min), Ok(sec)) = (
        hour_s.parse::<u32>(),
        min_s.parse::<u32>(),
        sec_s.parse::<u32>(),
    ) else {
        return false;
    };
    NaiveDate::from_ymd_opt(year, month, day).is_some()
        && NaiveTime::from_hms_opt(hour, min, sec).is_some()
}

fn datetime_column(
    ids: &[Option<u64>],
    whole_days: &mut bool,
    unix_micros: impl Fn(u64) -> PbixResult<Option<i128>>,
) -> PbixResult<ArrayRef> {
    let mut values = StringBuilder::with_capacity(ids.len(), ids.len() * 19);
    let mut text = String::with_capacity(26);
    for id in ids {
        let Some(micros) = id.map_or(Ok(None), &unix_micros)? else {
            *whole_days = false;
            values.append_null();
            continue;
        };
        text.clear();
        push_unix_micros(&mut text, micros)?;
        *whole_days &= micros.rem_euclid(MICROS_PER_DAY) == 0;
        values.append_value(&text);
    }
    Ok(Arc::new(values.finish()))
}

fn dictionary_value<T>(dict: &[T], id: Option<u64>) -> PbixResult<Option<&T>> {
    let Some(id) = id.filter(|&id| id != XM_DATA_ID_NULL) else {
        return Ok(None);
    };
    id.checked_sub(XM_FIRST_DATA_ID)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| dict.get(index))
        .map(Some)
        .ok_or_else(|| PbixModelError::invalid("invalid_row_value"))
}

pub(crate) fn materialize_column_slice(
    decoder: &ColumnDecoder,
    kind: &str,
    ids: &[Option<u64>],
    whole_day_flag: &mut bool,
) -> PbixResult<ArrayRef> {
    match kind {
        "int64" => {
            let mut values = Vec::with_capacity(ids.len());
            match &decoder.mode {
                ColumnDecodeMode::None => {
                    values.resize(ids.len(), None);
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Integers(dict)) => {
                    for id_opt in ids {
                        values.push(dictionary_value(dict, *id_opt)?.copied());
                    }
                }
                ColumnDecodeMode::Hidx {
                    base_id,
                    magnitude,
                    scaled,
                } => {
                    for id_opt in ids {
                        let Some(id) = *id_opt else {
                            values.push(None);
                            continue;
                        };
                        if let Some(offset) = *scaled {
                            values.push(Some(decode_scaled_value(id, offset)?));
                        } else {
                            let val = (id as f64 + *base_id) / *magnitude;
                            if !val.is_finite() || val.fract() != 0.0 {
                                return Err(PbixModelError::invalid("invalid_row_value"));
                            }
                            if val < (i64::MIN as f64) || val >= (i64::MAX as f64) {
                                return Err(PbixModelError::invalid("invalid_row_value"));
                            }
                            values.push(Some(val as i64));
                        }
                    }
                }
                _ => return Err(PbixModelError::invalid("invalid_row_value")),
            }
            Ok(Arc::new(Int64Array::from(values)))
        }
        "double" => {
            let mut values = Vec::with_capacity(ids.len());
            match &decoder.mode {
                ColumnDecodeMode::None => {
                    values.resize(ids.len(), None);
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Floats(dict)) => {
                    for id_opt in ids {
                        let v = match dictionary_value(dict, *id_opt)?.copied() {
                            None => None,
                            Some(f) if f.is_finite() => Some(if f == 0.0 { 0.0 } else { f }),
                            Some(_) => return Err(PbixModelError::invalid("invalid_row_value")),
                        };
                        values.push(v);
                    }
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Integers(dict)) => {
                    for id_opt in ids {
                        let value = dictionary_value(dict, *id_opt)?;
                        values.push(value.map(|&n| {
                            let f = n as f64;
                            if f == 0.0 { 0.0 } else { f }
                        }));
                    }
                }
                ColumnDecodeMode::Hidx {
                    base_id, magnitude, ..
                } => {
                    for id_opt in ids {
                        let Some(id) = *id_opt else {
                            values.push(None);
                            continue;
                        };
                        let f = (id as f64 + *base_id) / *magnitude;
                        if !f.is_finite() {
                            return Err(PbixModelError::invalid("invalid_row_value"));
                        }
                        values.push(Some(if f == 0.0 { 0.0 } else { f }));
                    }
                }
                _ => return Err(PbixModelError::invalid("invalid_row_value")),
            }
            Ok(Arc::new(Float64Array::from(values)))
        }
        "decimal" => {
            let mut values = Vec::with_capacity(ids.len());
            match &decoder.mode {
                ColumnDecodeMode::None => {
                    values.resize(ids.len(), None);
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Integers(dict)) => {
                    for id_opt in ids {
                        let v = match dictionary_value(dict, *id_opt)?.copied() {
                            None => None,
                            Some(raw) => Some(currency_f64(i128::from(raw))?),
                        };
                        values.push(v);
                    }
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Floats(dict)) => {
                    for id_opt in ids {
                        let v = match dictionary_value(dict, *id_opt)?.copied() {
                            None => None,
                            Some(f) if f.is_finite() => {
                                let scaled = f / 10_000.0;
                                if !scaled.is_finite() {
                                    return Err(PbixModelError::invalid("invalid_row_value"));
                                }
                                Some(if scaled == 0.0 { 0.0 } else { scaled })
                            }
                            Some(_) => return Err(PbixModelError::invalid("invalid_row_value")),
                        };
                        values.push(v);
                    }
                }
                ColumnDecodeMode::Hidx {
                    base_id,
                    magnitude,
                    scaled,
                } => {
                    for id_opt in ids {
                        let Some(id) = *id_opt else {
                            values.push(None);
                            continue;
                        };
                        if let Some(offset) = *scaled {
                            let raw = decode_scaled_value(id, offset)?;
                            values.push(Some(currency_f64(i128::from(raw))?));
                        } else if *magnitude == 1.0 && base_id.fract() == 0.0 {
                            let raw = i128::from(id) + (*base_id as i128);
                            values.push(Some(currency_f64(raw)?));
                        } else {
                            let scaled = (id as f64 + *base_id) / *magnitude / 10_000.0;
                            if !scaled.is_finite() {
                                return Err(PbixModelError::invalid("invalid_row_value"));
                            }
                            values.push(Some(if scaled == 0.0 { 0.0 } else { scaled }));
                        }
                    }
                }
                _ => return Err(PbixModelError::invalid("invalid_row_value")),
            }
            Ok(Arc::new(Float64Array::from(values)))
        }
        "boolean" => {
            let mut values = Vec::with_capacity(ids.len());
            match &decoder.mode {
                ColumnDecodeMode::None => {
                    values.resize(ids.len(), None);
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Integers(dict)) => {
                    for id_opt in ids {
                        values.push(dictionary_value(dict, *id_opt)?.map(|&n| n != 0));
                    }
                }
                ColumnDecodeMode::Hidx {
                    base_id, magnitude, ..
                } => {
                    for id_opt in ids {
                        let Some(id) = *id_opt else {
                            values.push(None);
                            continue;
                        };
                        let val = (id as f64 + *base_id) / *magnitude;
                        if !val.is_finite() {
                            return Err(PbixModelError::invalid("invalid_row_value"));
                        }
                        values.push(Some(val != 0.0));
                    }
                }
                _ => return Err(PbixModelError::invalid("invalid_row_value")),
            }
            Ok(Arc::new(BooleanArray::from(values)))
        }
        "string" => {
            let mut values: Vec<Option<&str>> = Vec::with_capacity(ids.len());
            match &decoder.mode {
                ColumnDecodeMode::None => {
                    values.resize(ids.len(), None);
                }
                ColumnDecodeMode::Dictionary(DictionaryValues::Strings(dict)) => {
                    for id_opt in ids {
                        values.push(dictionary_value(dict, *id_opt)?.map(String::as_str));
                    }
                }
                _ => return Err(PbixModelError::invalid("invalid_row_value")),
            }
            Ok(Arc::new(StringArray::from(values)))
        }
        "dateTime" => match &decoder.mode {
            ColumnDecodeMode::None => datetime_column(ids, whole_day_flag, |_| Ok(None)),
            ColumnDecodeMode::Dictionary(DictionaryValues::Floats(dict)) => {
                datetime_column(ids, whole_day_flag, |id| {
                    dictionary_value(dict, Some(id))?
                        .map(|&days| unix_micros_from_days_f64(days))
                        .transpose()
                })
            }
            ColumnDecodeMode::Dictionary(DictionaryValues::Integers(dict)) => {
                datetime_column(ids, whole_day_flag, |id| {
                    Ok(dictionary_value(dict, Some(id))?
                        .map(|&days| unix_micros_from_days_i64(days)))
                })
            }
            ColumnDecodeMode::Hidx {
                base_id, magnitude, ..
            } => datetime_column(ids, whole_day_flag, |id| {
                unix_micros_from_days_f64((id as f64 + *base_id) / *magnitude).map(Some)
            }),
            _ => Err(PbixModelError::invalid("invalid_row_value")),
        },
        _ => Err(PbixModelError::invalid("invalid_table_schema")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::ScaledOffset;

    #[test]
    fn exact_currency_division_matches_the_decimal_text() {
        let limit = EXACT_F64_INTEGER as i128;
        let near = (0..2_000).flat_map(|n| [n, limit - n, limit + n]);
        let spread = (0..200_000).map(|n: i128| n * n * 225_179 + n * 7);
        for raw in near.chain(spread) {
            for raw in [raw, -raw] {
                let expected = parse_currency_f64(raw).unwrap();
                assert_eq!(currency_f64(raw).unwrap().to_bits(), expected.to_bits());
            }
        }
    }

    fn materialized(mode: ColumnDecodeMode, kind: &str, ids: &[u64]) -> PbixResult<ArrayRef> {
        let decoder = ColumnDecoder {
            column_name: "A".to_owned(),
            data_type: 0,
            mode,
            segments: Vec::new(),
        };
        let ids: Vec<Option<u64>> = ids.iter().copied().map(Some).collect();
        materialize_column_slice(&decoder, kind, &ids, &mut true)
    }

    fn decimals(mode: ColumnDecodeMode, ids: &[u64]) -> Vec<Option<f64>> {
        let array = materialized(mode, "decimal", ids).unwrap();
        let array = array.as_any().downcast_ref::<Float64Array>().unwrap();
        array.iter().collect()
    }

    #[test]
    fn decimals_are_ten_thousandths_in_every_encoding() {
        let first = XM_FIRST_DATA_ID;
        let integers = DictionaryValues::Integers(vec![12_345, -5_000]);
        let floats = DictionaryValues::Floats(vec![12_345.0, -5_000.0]);
        for dictionary in [integers, floats] {
            assert_eq!(
                decimals(
                    ColumnDecodeMode::Dictionary(dictionary),
                    &[first, first + 1, XM_DATA_ID_NULL]
                ),
                [Some(1.2345), Some(-0.5), None]
            );
        }
        let encoded = |base_id, magnitude, scaled| ColumnDecodeMode::Hidx {
            base_id,
            magnitude,
            scaled,
        };
        assert_eq!(
            decimals(encoded(-20_005.0, 1.0, None), &[5, 32_505]),
            [Some(-2.0), Some(1.25)]
        );
        assert_eq!(decimals(encoded(-15_003.0, 0.5, None), &[3]), [Some(-3.0)]);
        let offset = ScaledOffset {
            base_id: -5,
            scale: 1_000,
        };
        assert_eq!(
            decimals(encoded(0.0, 1.0, Some(offset)), &[3, 7]),
            [Some(-0.2), Some(0.2)]
        );
    }

    #[test]
    fn whole_numbers_and_dates_add_the_base_id() {
        let encoded = |base_id| ColumnDecodeMode::Hidx {
            base_id,
            magnitude: 1.0,
            scaled: None,
        };
        let whole = materialized(encoded(-10.0), "int64", &[3, 14]).unwrap();
        let whole = whole.as_any().downcast_ref::<Int64Array>().unwrap();
        assert_eq!(whole.values().to_vec(), [-7, 4]);
        let dates = materialized(encoded(45_363.0), "dateTime", &[3]).unwrap();
        let dates = dates.as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!(dates.value(0), "2024-03-15T00:00:00");
    }

    #[test]
    fn dictionary_ids_out_of_range_are_refused_and_blanks_stay_blank() {
        let integers = || DictionaryValues::Integers(vec![1]);
        let floats = || DictionaryValues::Floats(vec![1.0]);
        let texts = || DictionaryValues::Strings(vec!["a".to_owned()]);
        let cases: [(&str, &dyn Fn() -> DictionaryValues); 9] = [
            ("int64", &integers),
            ("double", &floats),
            ("double", &integers),
            ("decimal", &integers),
            ("decimal", &floats),
            ("boolean", &integers),
            ("string", &texts),
            ("dateTime", &floats),
            ("dateTime", &integers),
        ];
        for (kind, dictionary) in cases {
            let decode =
                |ids: &[u64]| materialized(ColumnDecodeMode::Dictionary(dictionary()), kind, ids);
            let kept = decode(&[XM_DATA_ID_NULL, XM_FIRST_DATA_ID]).unwrap();
            assert!(kept.is_null(0) && kept.is_valid(1), "{kind}");
            for id in [0, 1, XM_FIRST_DATA_ID + 1, u64::MAX] {
                let error = decode(&[XM_FIRST_DATA_ID, id]).unwrap_err();
                assert_eq!(error.detail.as_deref(), Some("invalid_row_value"), "{kind}");
            }
        }
    }

    #[test]
    fn datetime_columns_keep_text_nulls_and_whole_days() {
        let build = |days: &[f64], ids: &[Option<u64>]| {
            let mut whole = true;
            let array = datetime_column(ids, &mut whole, |id| {
                dictionary_value(days, Some(id))?
                    .map(|&days| unix_micros_from_days_f64(days))
                    .transpose()
            })?;
            let array = array.as_any().downcast_ref::<StringArray>().unwrap();
            let texts = array.iter().map(|v| v.map(str::to_owned)).collect();
            Ok::<(Vec<Option<String>>, bool), PbixModelError>((texts, whole))
        };
        let first = XM_FIRST_DATA_ID;
        let (texts, whole) = build(&[0.0, 45_366.0], &[Some(first), Some(first + 1)]).unwrap();
        assert_eq!(
            texts,
            [
                Some("1899-12-30T00:00:00".to_owned()),
                Some("2024-03-15T00:00:00".to_owned())
            ]
        );
        assert!(whole);
        let (texts, whole) = build(
            &[45_366.5, 1.0 + 1.0 / 86_400_000_000.0],
            &[Some(first), Some(first + 1)],
        )
        .unwrap();
        assert_eq!(texts[0].as_deref(), Some("2024-03-15T12:00:00"));
        assert_eq!(texts[1].as_deref(), Some("1899-12-31T00:00:00.000001"));
        assert!(!whole);
        let (texts, whole) = build(&[1.0], &[None, Some(XM_DATA_ID_NULL), Some(first)]).unwrap();
        assert_eq!(texts[..2], [None, None]);
        assert!(!whole);
        for refused in [f64::NAN, f64::INFINITY, 2_958_466.0, -693_594.0] {
            assert!(build(&[refused], &[Some(first)]).is_err());
        }
        assert_eq!(unix_micros_from_days_i64(25_569), 0);
    }
}
