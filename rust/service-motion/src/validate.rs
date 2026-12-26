use serde_json::{Map, Value};

use crate::errors::invalid;
use dataviz_service_core::{ServiceError, ServiceResult};

pub fn fields<'a>(value: &'a Value, allowed: &[&str]) -> ServiceResult<&'a Map<String, Value>> {
    let Value::Object(fields) = value else {
        return Err(invalid("Input should be a valid mapping"));
    };
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("Extra inputs are not permitted"));
    }
    Ok(fields)
}

pub fn missing() -> ServiceError {
    invalid("Field required")
}

pub fn text(value: &Value) -> ServiceResult<&str> {
    value
        .as_str()
        .ok_or_else(|| invalid("Input should be a valid string"))
}

pub fn bounded(value: &Value, min: usize, max: usize) -> ServiceResult<String> {
    let text = text(value)?;
    if !(min..=max).contains(&text.chars().count()) {
        return Err(invalid(format!(
            "String should have between {min} and {max} characters"
        )));
    }
    Ok(text.to_owned())
}

pub fn reference(value: &Value) -> ServiceResult<String> {
    bounded(value, 1, 256)
}

pub fn sha256(value: &Value) -> ServiceResult<String> {
    let text = text(value)?;
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid("String should match pattern '^[0-9a-f]{64}$'"));
    }
    Ok(text.to_owned())
}

pub fn array(value: &Value) -> ServiceResult<&Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| invalid("Input should be a valid array"))
}

pub fn string_array(value: &Value, min: usize) -> ServiceResult<Vec<String>> {
    let items = array(value)?;
    if items.len() < min {
        return Err(invalid(format!("Array should have at least {min} items")));
    }
    items.iter().map(reference).collect()
}

pub fn lax_float(value: &Value) -> ServiceResult<f64> {
    let parsed = match value {
        Value::Number(number) => number.to_string().parse::<f64>().ok(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    parsed
        .filter(|float| float.is_finite())
        .ok_or_else(|| invalid("Input should be a valid number"))
}

pub fn bounded_float(value: &Value, min: f64, max: f64) -> ServiceResult<f64> {
    let float = lax_float(value)?;
    if float < min {
        return Err(invalid(format!(
            "Input should be greater than or equal to {min}"
        )));
    }
    if float > max {
        return Err(invalid(format!(
            "Input should be less than or equal to {max}"
        )));
    }
    Ok(float)
}

pub fn strict_int(value: &Value) -> ServiceResult<i64> {
    let Value::Number(number) = value else {
        return Err(invalid("Input should be a valid integer"));
    };
    let token = number.to_string();
    if token.contains(['.', 'e', 'E']) {
        return Err(invalid("Input should be a valid integer"));
    }
    token
        .parse::<i64>()
        .map_err(|_| invalid("Input should be a valid integer"))
}

pub fn literal_int(value: &Value, allowed: &[i64]) -> ServiceResult<i64> {
    let not_literal = || invalid("Input should be one of the allowed integer literals");
    let Value::Number(number) = value else {
        return Err(not_literal());
    };
    let token = number.to_string();
    let integer = if token.contains(['.', 'e', 'E']) {
        let float = token
            .parse::<f64>()
            .ok()
            .filter(|float| float.is_finite() && float.fract() == 0.0)
            .ok_or_else(not_literal)?;
        float as i64
    } else {
        token.parse::<i64>().map_err(|_| not_literal())?
    };
    if allowed.contains(&integer) {
        Ok(integer)
    } else {
        Err(not_literal())
    }
}

pub fn is_slug(text: &str) -> bool {
    if text.is_empty() || text.len() > 64 {
        return false;
    }
    let mut bytes = text.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub fn is_color(text: &str) -> bool {
    text.strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}
