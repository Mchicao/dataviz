use crate::{Error, INVALID, Result, array, boolean, integer, string};
use serde_json::{Value, json};

const MAX_FRAME: usize = 8 * 1024 * 1024;

fn ordered(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<_> = object.keys().collect();
            keys.sort_unstable();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), ordered(&object[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(ordered).collect()),
        _ => value.clone(),
    }
}

pub fn canonical(value: &Value) -> Result<String> {
    serde_json::to_string(&ordered(value)).map_err(|_| Error::Rejected("invalid_json_value"))
}

fn digits(bytes: &[u8]) -> Option<u32> {
    let mut value = 0_u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn valid_date(date: &[u8]) -> bool {
    let [a, b, c, d, b'-', e, f, b'-', g, h] = *date else {
        return false;
    };
    let (Some(year), Some(month), Some(day)) =
        (digits(&[a, b, c, d]), digits(&[e, f]), digits(&[g, h]))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let maximum = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => 0,
    };
    year > 0 && (1..=maximum).contains(&day)
}

fn valid_timestamp(mut raw: &[u8], aware: bool) -> bool {
    if aware {
        let Some(naive) = raw.strip_suffix(b"Z") else {
            return false;
        };
        raw = naive;
    }
    if raw.len() != 26 || !valid_date(&raw[..10]) {
        return false;
    }
    let [b'T', h, i, b':', m, n, b':', s, t, b'.', fraction @ ..] = &raw[10..] else {
        return false;
    };
    digits(&[*h, *i]).is_some_and(|v| v < 24)
        && digits(&[*m, *n]).is_some_and(|v| v < 60)
        && digits(&[*s, *t]).is_some_and(|v| v < 60)
        && digits(fraction).is_some()
}

fn valid_decimal(raw: &str, precision: i64, scale: i64) -> bool {
    if !(0..=precision).contains(&scale) || !(1..=38).contains(&precision) {
        return false;
    }
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    let (whole, fraction) = if scale > 0 {
        let Some(parts) = unsigned.split_once('.') else {
            return false;
        };
        parts
    } else {
        (unsigned, "")
    };
    let whole_digits = whole.trim_start_matches('0').len();
    whole.len() <= 38
        && !whole.is_empty()
        && (whole == "0" || !whole.starts_with('0'))
        && whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.len() == scale as usize
        && fraction.bytes().all(|b| b.is_ascii_digit())
        && whole_digits + fraction.len() <= precision as usize
        && (!raw.starts_with('-') || whole_digits > 0 || fraction.bytes().any(|b| b != b'0'))
}

fn valid_scalar(field: &Value, value: &Value) -> Result<bool> {
    if value.is_null() {
        return boolean(&field["nullable"]);
    }
    let kind = string(&field["physical_type"])?;
    if kind == "boolean" {
        return Ok(value.is_boolean());
    }
    let Some(raw) = value.as_str() else {
        return Ok(false);
    };
    Ok(match kind {
        "string" => true,
        "int64" => raw
            .parse::<i64>()
            .is_ok_and(|number| number.to_string() == raw),
        "decimal" => valid_decimal(
            raw,
            integer(&field["precision"])?,
            integer(&field["scale"])?,
        ),
        "date" => valid_date(raw.as_bytes()),
        "timestamp" => valid_timestamp(raw.as_bytes(), field["timezone"] == "UTC"),
        _ => false,
    })
}

fn row_values(body: &[u8], arity: usize) -> Option<Vec<Value>> {
    let mut remainder = body.strip_prefix(b"[")?;
    let mut values = Vec::with_capacity(arity);
    for index in 0..arity {
        if index != 0 {
            remainder = remainder.strip_prefix(b",")?;
        }
        let (value, consumed) = match remainder.first()? {
            b'"' => {
                let mut text =
                    serde_json::Deserializer::from_slice(remainder).into_iter::<String>();
                let value = text.next()?.ok()?;
                (Value::String(value), text.byte_offset())
            }
            b't' if remainder.starts_with(b"true") => (Value::Bool(true), 4),
            b'f' if remainder.starts_with(b"false") => (Value::Bool(false), 5),
            b'n' if remainder.starts_with(b"null") => (Value::Null, 4),
            _ => return None,
        };
        remainder = &remainder[consumed..];
        values.push(value);
    }
    (remainder == b"]").then_some(values)
}

pub fn validate(args: &Value) -> Result<Value> {
    let maximum = integer(&args["maximum"])?;
    let frame = hex::decode(string(&args["frame"])?).map_err(|_| INVALID)?;
    let Some((header, body)) = frame.split_first_chunk::<8>() else {
        return Ok(json!({"code": "protocol"}));
    };
    if maximum < 8
        || maximum > MAX_FRAME as i64
        || frame.len() > maximum as usize
        || u64::from_be_bytes(*header) != body.len() as u64
    {
        return Ok(json!({"code": "protocol"}));
    }
    let projection = array(&args["projection"])?;
    let Some(values) = row_values(body, projection.len()) else {
        return Ok(json!({"code": "schema"}));
    };
    for (field, value) in projection.iter().zip(&values) {
        if !valid_scalar(field, value)? {
            return Ok(json!({"code": "schema"}));
        }
    }
    if serde_json::to_vec(&values).map_err(|_| INVALID)? != body {
        return Ok(json!({"code": "schema"}));
    }
    Ok(json!({"values": values}))
}
