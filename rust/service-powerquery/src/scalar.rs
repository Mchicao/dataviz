use std::sync::LazyLock;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dataviz_pycompat::{float_repr, py_lower, strip};
use regex::Regex;
use serde_json::{Number, Value};

use crate::model::{MAX_EXACT_INTEGER, PowerQueryError};

static NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$")
        .unwrap_or_else(|_| unreachable!())
});
static ISO_DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap_or_else(|_| unreachable!()));
static ISO_DATETIME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?)?$")
        .unwrap_or_else(|_| unreachable!())
});
static ISO_DATETIMEZONE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?(?:Z|[+]00:00)$",
    )
    .unwrap_or_else(|_| unreachable!())
});

#[derive(Debug, Clone, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Date(NaiveDate),
    DateTime(NaiveDateTime),
    DateTimeZone(DateTime<FixedOffset>),
}

impl Scalar {
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::Int(_) | Self::Float(_))
    }

    pub fn is_exact_int64(&self) -> bool {
        matches!(self, Self::Null)
            || matches!(self, Self::Int(i) if i.unsigned_abs() <= MAX_EXACT_INTEGER as u64)
    }

    pub fn to_json_value(&self) -> Result<Value, PowerQueryError> {
        match self {
            Self::Null => Ok(Value::Null),
            Self::Bool(b) => Ok(Value::Bool(*b)),
            Self::Int(i) => Ok(Value::Number(Number::from(*i))),
            Self::Float(f) => Number::from_f64(*f).map(Value::Number).ok_or_else(invalid),
            Self::Text(s) => Ok(Value::String(s.clone())),
            Self::Date(d) => Ok(Value::String(d.format("%Y-%m-%d").to_string())),
            Self::DateTime(dt) => Ok(Value::String(format_naive_datetime(dt))),
            Self::DateTimeZone(dt) => Ok(Value::String(format_utc_datetime(dt))),
        }
    }

    pub fn display_len_estimate(&self) -> usize {
        match self {
            Self::Null => 4,
            Self::Bool(true) => 4,
            Self::Bool(false) => 5,
            Self::Int(i) => i.to_string().len(),
            Self::Float(f) => float_repr(*f).len(),
            Self::Text(s) => s.len() + 2,
            Self::Date(_) => 12,
            Self::DateTime(_) => 32,
            Self::DateTimeZone(_) => 34,
        }
    }

    pub fn to_key_string(&self) -> Option<String> {
        match self {
            Self::Null => Some("null".to_owned()),
            Self::Bool(b) => Some(format!("bool:{b}")),
            Self::Int(i) => Some(format!("num:{}", (*i as f64).to_bits())),
            Self::Float(f) => {
                if !f.is_finite() {
                    return None;
                }
                let normalized = if *f == 0.0 { 0.0 } else { *f };
                Some(format!("num:{}", normalized.to_bits()))
            }
            Self::Text(s) => Some(format!("text:{s}")),
            Self::Date(d) => Some(format!("date:{}", d.format("%Y-%m-%d"))),
            Self::DateTime(dt) => Some(format!("dt:{}", format_naive_datetime(dt))),
            Self::DateTimeZone(dt) => Some(format!("dtz:{}", format_utc_datetime(dt))),
        }
    }
}

pub fn format_naive_datetime(dt: &NaiveDateTime) -> String {
    let nanos = dt.nanosecond();
    if nanos == 0 {
        dt.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        let frac = format!("{nanos:09}");
        let trimmed = frac.trim_end_matches('0');
        format!("{}.{trimmed}", dt.format("%Y-%m-%dT%H:%M:%S"))
    }
}

pub fn format_utc_datetime(dt: &DateTime<FixedOffset>) -> String {
    let naive = dt.naive_utc();
    let base = format_naive_datetime(&naive);
    if dt.offset().local_minus_utc() == 0 {
        format!("{base}+00:00")
    } else {
        dt.to_rfc3339()
    }
}

pub fn invalid() -> PowerQueryError {
    PowerQueryError::new("m_invalid")
}

pub fn unsupported() -> PowerQueryError {
    PowerQueryError::new("m_unsupported")
}

pub fn validate_number(value: f64) -> Result<f64, PowerQueryError> {
    if value.is_finite() && value.abs() <= MAX_EXACT_INTEGER as f64 {
        Ok(value)
    } else {
        Err(invalid())
    }
}

pub fn validate_int(value: i64) -> Result<i64, PowerQueryError> {
    if value.unsigned_abs() <= MAX_EXACT_INTEGER as u64 {
        Ok(value)
    } else {
        Err(invalid())
    }
}

pub fn validate_scalar(value: &Scalar) -> Result<(), PowerQueryError> {
    match value {
        Scalar::Int(i) => {
            validate_int(*i)?;
            Ok(())
        }
        Scalar::Float(f) => {
            validate_number(*f)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn parse_iso_timestamp_naive(value: &str) -> Result<NaiveDateTime, PowerQueryError> {
    if let Ok(d) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Ok(d.and_time(NaiveTime::MIN));
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f") {
        return Ok(dt);
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f") {
        return Ok(dt);
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M") {
        return Ok(dt);
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M") {
        return Ok(dt);
    }
    Err(invalid())
}

pub fn parse_iso_timestamp_utc(value: &str) -> Result<DateTime<FixedOffset>, PowerQueryError> {
    let dt = DateTime::parse_from_rfc3339(value).map_err(|_| invalid())?;
    if dt.offset().local_minus_utc() != 0 {
        return Err(invalid());
    }
    Ok(dt)
}

pub fn parse_iso_timestamp(value: &str) -> Result<Scalar, PowerQueryError> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Ok(Scalar::DateTimeZone(dt));
    }
    let naive = parse_iso_timestamp_naive(value)?;
    Ok(Scalar::DateTime(naive))
}

pub fn type_name_from_m(name: &str) -> Result<&'static str, PowerQueryError> {
    match name {
        "Int64.Type" => Ok("int64"),
        "text" => Ok("text"),
        "logical" => Ok("logical"),
        "number" => Ok("number"),
        "date" => Ok("date"),
        "datetime" => Ok("datetime"),
        "datetimezone" => Ok("datetimezone"),
        "any" => Ok("any"),
        _ => Err(unsupported()),
    }
}

pub fn convert_scalar(value: Scalar, kind: &str) -> Result<Scalar, PowerQueryError> {
    if matches!(value, Scalar::Null) || kind == "any" {
        return Ok(value);
    }
    match kind {
        "text" => match value {
            Scalar::Bool(true) => Ok(Scalar::Text("true".to_owned())),
            Scalar::Bool(false) => Ok(Scalar::Text("false".to_owned())),
            Scalar::Float(f) if f.is_finite() && f.fract() == 0.0 => {
                Ok(Scalar::Text((f as i64).to_string()))
            }
            Scalar::Float(f) => Ok(Scalar::Text(float_repr(f))),
            Scalar::Int(i) => Ok(Scalar::Text(i.to_string())),
            Scalar::Text(s) => Ok(Scalar::Text(s)),
            _ => Err(invalid()),
        },
        "int64" | "number" => {
            let numeric = match value {
                Scalar::Text(s) => {
                    let trimmed = strip(&s);
                    if !NUMBER_RE.is_match(trimmed) {
                        return Err(invalid());
                    }
                    let parsed = trimmed.parse::<f64>().map_err(|_| invalid())?;
                    Scalar::Float(validate_number(parsed)?)
                }
                Scalar::Bool(b) => Scalar::Int(i64::from(b)),
                Scalar::Int(i) => Scalar::Int(validate_int(i)?),
                Scalar::Float(f) => Scalar::Float(validate_number(f)?),
                _ => return Err(invalid()),
            };
            if kind == "int64" {
                let rounded = match numeric {
                    Scalar::Int(i) => i,
                    Scalar::Float(f) => f.round_ties_even() as i64,
                    _ => return Err(invalid()),
                };
                Ok(Scalar::Int(validate_int(rounded)?))
            } else {
                Ok(numeric)
            }
        }
        "logical" => match value {
            Scalar::Text(s) => {
                let lowered = py_lower(&s);
                if lowered == "true" {
                    Ok(Scalar::Bool(true))
                } else if lowered == "false" {
                    Ok(Scalar::Bool(false))
                } else {
                    Err(invalid())
                }
            }
            Scalar::Int(i) => Ok(Scalar::Bool(i != 0)),
            Scalar::Float(f) => Ok(Scalar::Bool(f != 0.0)),
            Scalar::Bool(b) => Ok(Scalar::Bool(b)),
            _ => Err(invalid()),
        },
        "date" => match value {
            Scalar::DateTime(dt) => Ok(Scalar::Date(dt.date())),
            Scalar::DateTimeZone(dt) => Ok(Scalar::Date(dt.date_naive())),
            Scalar::Date(d) => Ok(Scalar::Date(d)),
            Scalar::Text(s) if ISO_DATE_RE.is_match(&s) => {
                let d = NaiveDate::parse_from_str(&s, "%Y-%m-%d").map_err(|_| invalid())?;
                Ok(Scalar::Date(d))
            }
            _ => Err(invalid()),
        },
        "datetime" => match value {
            Scalar::DateTime(dt) => Ok(Scalar::DateTime(dt)),
            Scalar::DateTimeZone(dt) => Ok(Scalar::DateTimeZone(dt)),
            Scalar::Date(d) => Ok(Scalar::DateTime(d.and_time(NaiveTime::MIN))),
            Scalar::Text(s) if ISO_DATETIME_RE.is_match(&s) => {
                Ok(Scalar::DateTime(parse_iso_timestamp_naive(&s)?))
            }
            _ => Err(invalid()),
        },
        "datetimezone" => match value {
            Scalar::Text(s) if ISO_DATETIMEZONE_RE.is_match(&s) => {
                Ok(Scalar::DateTimeZone(parse_iso_timestamp_utc(&s)?))
            }
            _ => Err(invalid()),
        },
        _ => Err(invalid()),
    }
}

pub fn ensure_typed_value(value: Scalar, kind: &str) -> Result<Scalar, PowerQueryError> {
    validate_scalar(&value)?;
    if matches!(value, Scalar::Null) || kind == "any" {
        return Ok(value);
    }
    match (kind, &value) {
        ("int64", Scalar::Int(_))
        | ("number", Scalar::Int(_) | Scalar::Float(_))
        | ("text", Scalar::Text(_))
        | ("logical", Scalar::Bool(_))
        | ("date", Scalar::Date(_))
        | ("datetime", Scalar::DateTime(_)) => Ok(value),
        ("datetimezone", Scalar::DateTimeZone(dt)) if dt.offset().local_minus_utc() == 0 => {
            Ok(value)
        }
        _ => Err(invalid()),
    }
}

pub fn scalars_equal(left: &Scalar, right: &Scalar) -> bool {
    match (left, right) {
        (Scalar::Int(a), Scalar::Int(b)) => a == b,
        (Scalar::Float(a), Scalar::Float(b)) => a == b,
        (Scalar::Int(a), Scalar::Float(b)) => (*a as f64) == *b,
        (Scalar::Float(a), Scalar::Int(b)) => *a == (*b as f64),
        (Scalar::Null, Scalar::Null) => true,
        (Scalar::Bool(a), Scalar::Bool(b)) => a == b,
        (Scalar::Text(a), Scalar::Text(b)) => a == b,
        (Scalar::Date(a), Scalar::Date(b)) => a == b,
        (Scalar::DateTime(a), Scalar::DateTime(b)) => a == b,
        (Scalar::DateTimeZone(a), Scalar::DateTimeZone(b)) => a.to_utc() == b.to_utc(),
        _ => false,
    }
}

pub fn scalar_order(op: &str, left: &Scalar, right: &Scalar) -> Result<bool, PowerQueryError> {
    if let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) {
        validate_number(a)?;
        validate_number(b)?;
        return Ok(match op {
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            ">=" => a >= b,
            _ => return Err(unsupported()),
        });
    }
    match (left, right) {
        (Scalar::DateTime(a), Scalar::DateTime(b)) => Ok(match op {
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            ">=" => a >= b,
            _ => return Err(unsupported()),
        }),
        (Scalar::DateTimeZone(a), Scalar::DateTimeZone(b)) => Ok(match op {
            "<" => a.to_utc() < b.to_utc(),
            ">" => a.to_utc() > b.to_utc(),
            "<=" => a.to_utc() <= b.to_utc(),
            ">=" => a.to_utc() >= b.to_utc(),
            _ => return Err(unsupported()),
        }),
        (Scalar::Date(a), Scalar::Date(b)) => Ok(match op {
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            ">=" => a >= b,
            _ => return Err(unsupported()),
        }),
        _ => Err(unsupported()),
    }
}
