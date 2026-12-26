use dataviz_pycompat::float_repr;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Number, Value, json};
use sha2::{Digest, Sha256};

const HEX: &[u8; 16] = b"0123456789abcdef";

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn advisory_key(name: &str) -> i64 {
    let digest = Sha256::digest(name.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first)
}

pub fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_float(token: &str) -> bool {
    token
        .bytes()
        .any(|byte| matches!(byte, b'.' | b'e' | b'E' | b'n' | b'N' | b'i' | b'I'))
}

pub fn exact_integer(value: &Value) -> Option<i64> {
    let Value::Number(number) = value else {
        return None;
    };
    if is_float(number.as_str()) {
        return None;
    }
    number.as_str().parse().ok()
}

fn integer_text(token: &str) -> &str {
    if token == "-0" { "0" } else { token }
}

fn finite(token: &str) -> ServiceResult<f64> {
    token
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            ServiceError::bad_request("Out of range float values are not JSON compliant")
        })
}

fn number_text(number: &Number) -> ServiceResult<String> {
    let token = number.as_str();
    if is_float(token) {
        Ok(float_repr(finite(token)?))
    } else {
        Ok(integer_text(token).to_owned())
    }
}

fn stored_float(token: &str) -> Option<String> {
    let value = finite(token).ok()?;
    if value == 0.0 {
        return Some("0.0".to_owned());
    }
    if !token.contains(['e', 'E']) {
        return None;
    }
    let text = float_repr(value);
    let Some((mantissa, exponent)) = text.split_once('e') else {
        return Some(text);
    };
    let exponent: usize = exponent.strip_prefix('+')?.parse().ok()?;
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let zeros = "0".repeat(exponent.checked_sub(fraction.len())?);
    Some(format!("{whole}{fraction}{zeros}.0"))
}

pub(crate) fn normalize_stored_numbers(root: &mut Value) {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Number(number) => {
                if is_float(number.as_str())
                    && let Some(text) = stored_float(number.as_str())
                    && let Ok(stored) = text.parse::<Number>()
                {
                    *number = stored;
                }
            }
            Value::Array(items) => stack.extend(items),
            Value::Object(entries) => stack.extend(entries.values_mut()),
            Value::Null | Value::Bool(_) | Value::String(_) => {}
        }
    }
}

fn escape(text: &str, ascii: bool, out: &mut Vec<u8>) {
    out.push(b'"');
    for character in text.chars() {
        match character {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\r' => out.extend_from_slice(b"\\r"),
            control if u32::from(control) < 0x20 => unit(u32::from(control) as u16, out),
            '\u{7f}' if ascii => unit(0x7f, out),
            plain if plain.is_ascii() => out.push(plain as u8),
            wide if ascii => {
                let mut buffer = [0u16; 2];
                for code in wide.encode_utf16(&mut buffer) {
                    unit(*code, out);
                }
            }
            wide => {
                let mut buffer = [0u8; 4];
                out.extend_from_slice(wide.encode_utf8(&mut buffer).as_bytes());
            }
        }
    }
    out.push(b'"');
}

fn unit(code: u16, out: &mut Vec<u8>) {
    out.extend_from_slice(b"\\u");
    for shift in [12u16, 8, 4, 0] {
        out.push(HEX[usize::from((code >> shift) & 0x0f)]);
    }
}

enum Emit<'a> {
    Value(&'a Value),
    Array(&'a [Value], usize),
    Object(Vec<(&'a String, &'a Value)>, usize),
}

pub fn canonical_json(root: &Value) -> ServiceResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut stack = vec![Emit::Value(root)];
    while let Some(frame) = stack.pop() {
        match frame {
            Emit::Value(Value::Null) => out.extend_from_slice(b"null"),
            Emit::Value(Value::Bool(flag)) => {
                out.extend_from_slice(if *flag { b"true" } else { b"false" });
            }
            Emit::Value(Value::Number(number)) => {
                out.extend_from_slice(number_text(number)?.as_bytes());
            }
            Emit::Value(Value::String(text)) => escape(text, false, &mut out),
            Emit::Value(Value::Array(items)) => {
                out.push(b'[');
                stack.push(Emit::Array(items, 0));
            }
            Emit::Value(Value::Object(entries)) => {
                out.push(b'{');
                let mut sorted: Vec<(&String, &Value)> = entries.iter().collect();
                sorted.sort_by(|left, right| left.0.cmp(right.0));
                stack.push(Emit::Object(sorted, 0));
            }
            Emit::Array(items, index) => match items.get(index) {
                Some(item) => {
                    if index > 0 {
                        out.push(b',');
                    }
                    stack.push(Emit::Array(items, index + 1));
                    stack.push(Emit::Value(item));
                }
                None => out.push(b']'),
            },
            Emit::Object(entries, index) => match entries.get(index).copied() {
                Some((key, item)) => {
                    if index > 0 {
                        out.push(b',');
                    }
                    escape(key, false, &mut out);
                    out.push(b':');
                    stack.push(Emit::Object(entries, index + 1));
                    stack.push(Emit::Value(item));
                }
                None => out.push(b'}'),
            },
        }
    }
    Ok(out)
}

pub fn canonical_sha256(value: &Value) -> ServiceResult<String> {
    Ok(sha256_hex(&canonical_json(value)?))
}

pub fn runtime_materialization_token(
    tenant_id: &str,
    version_id: &str,
    runtime_revision: &str,
) -> String {
    let mut encoded = vec![b'['];
    for (index, part) in [tenant_id, version_id, runtime_revision]
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            encoded.extend_from_slice(b", ");
        }
        escape(part, true, &mut encoded);
    }
    encoded.push(b']');
    sha256_hex(&encoded)
}

fn shift_left(digits: &mut Vec<u32>, bits: u32) {
    for _ in 0..bits {
        let mut carry = 0;
        for digit in digits.iter_mut() {
            let doubled = *digit * 2 + carry;
            *digit = doubled % 1_000_000_000;
            carry = doubled / 1_000_000_000;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
}

fn scaled_decimal(mantissa: u64, bits: u32) -> String {
    let mut digits = Vec::new();
    let mut rest = mantissa;
    while rest > 0 {
        digits.push((rest % 1_000_000_000) as u32);
        rest /= 1_000_000_000;
    }
    if digits.is_empty() {
        return "0".to_owned();
    }
    shift_left(&mut digits, bits);
    let mut text = String::new();
    for (index, digit) in digits.iter().rev().enumerate() {
        if index == 0 {
            text.push_str(&digit.to_string());
        } else {
            text.push_str(&format!("{digit:09}"));
        }
    }
    text
}

fn integer_ratio(value: f64) -> (String, String) {
    if value == 0.0 {
        return ("0".to_owned(), "1".to_owned());
    }
    let bits = value.abs().to_bits();
    let raw = (bits >> 52) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mut mantissa, mut exponent) = if raw == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), raw - 1075)
    };
    let trailing = mantissa.trailing_zeros();
    mantissa >>= trailing;
    exponent += trailing as i32;
    let sign = if value < 0.0 { "-" } else { "" };
    if exponent >= 0 {
        (
            format!("{sign}{}", scaled_decimal(mantissa, exponent as u32)),
            "1".to_owned(),
        )
    } else {
        (
            format!("{sign}{mantissa}"),
            scaled_decimal(1, exponent.unsigned_abs()),
        )
    }
}

fn tagged(value: &Value) -> ServiceResult<Value> {
    Ok(match value {
        Value::Null => json!(["null"]),
        Value::String(text) => json!(["string", text]),
        Value::Bool(flag) => json!(["number", if *flag { "1" } else { "0" }, "1"]),
        Value::Number(number) => {
            let token = number.as_str();
            if is_float(token) {
                let parsed = finite(token).map_err(|_| {
                    ServiceError::bad_request("Job input fingerprint requires finite JSON numbers")
                })?;
                let (numerator, denominator) = integer_ratio(parsed);
                json!(["number", numerator, denominator])
            } else {
                json!(["number", integer_text(token), "1"])
            }
        }
        Value::Array(items) => {
            json!([
                "array",
                items
                    .iter()
                    .map(tagged)
                    .collect::<ServiceResult<Vec<_>>>()?
            ])
        }
        Value::Object(entries) => {
            let mut sorted: Vec<(&String, &Value)> = entries.iter().collect();
            sorted.sort_by(|left, right| left.0.cmp(right.0));
            let pairs = sorted
                .into_iter()
                .map(|(key, item)| Ok(json!([key, tagged(item)?])))
                .collect::<ServiceResult<Vec<_>>>()?;
            json!(["object", pairs])
        }
    })
}

pub fn job_input_sha256(value: &Value) -> ServiceResult<String> {
    canonical_sha256(&json!(["dataviz.job-input.v1", tagged(value)?]))
}

#[cfg(test)]
mod tests;
