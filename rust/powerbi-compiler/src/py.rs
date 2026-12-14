pub use dataviz_pycompat::strip;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug)]
pub enum Fail {
    Py {
        class: &'static str,
        message: String,
    },
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn value_error(message: impl Into<String>) -> Fail {
    Fail::Py {
        class: "ValueError",
        message: message.into(),
    }
}

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

pub static NULL: Value = Value::Null;

pub struct Work {
    remaining: u64,
    deadline: Instant,
    ticks: u32,
}

impl Work {
    pub fn new(budget: u64, deadline: Instant) -> Self {
        Self {
            remaining: budget,
            deadline,
            ticks: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(256) && Instant::now() > self.deadline {
            return reject("deadline");
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Tables {
    pub fold: HashMap<char, String>,
    pub lower: HashMap<char, String>,
    pub escapes: HashMap<char, String>,
}

impl Tables {
    pub fn casefold(&self, value: &str) -> Res<String> {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else {
                out.push_str(
                    self.fold
                        .get(&c)
                        .ok_or(Fail::Reject("casefold_table_miss"))?,
                );
            }
        }
        Ok(out)
    }

    pub fn lower(&self, value: &str) -> Res<String> {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else if c == '\u{3a3}' {
                return reject("final_sigma_lower");
            } else {
                out.push_str(self.lower.get(&c).ok_or(Fail::Reject("lower_table_miss"))?);
            }
        }
        Ok(out)
    }

    pub fn repr(&self, value: &str) -> String {
        let quote = if value.contains('\'') && !value.contains('"') {
            '"'
        } else {
            '\''
        };
        let mut out = String::with_capacity(value.len() + 2);
        out.push(quote);
        for c in value.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c == quote => {
                    out.push('\\');
                    out.push(c);
                }
                c => {
                    if let Some(escaped) = self.escapes.get(&c) {
                        out.push_str(escaped);
                    } else if c.is_ascii_control() {
                        out.push_str(&format!("\\x{:02x}", c as u32));
                    } else {
                        out.push(c);
                    }
                }
            }
        }
        out.push(quote);
        out
    }
}

fn digit_part(text: &[u8], index: &mut usize) -> Option<String> {
    let mut out = String::new();
    let mut previous_digit = false;
    while let Some(byte) = text.get(*index) {
        match byte {
            b'0'..=b'9' => {
                out.push(*byte as char);
                previous_digit = true;
            }
            b'_' => {
                if !previous_digit || !matches!(text.get(*index + 1), Some(b'0'..=b'9')) {
                    return None;
                }
                previous_digit = false;
            }
            _ => break,
        }
        *index += 1;
    }
    if out.is_empty() { None } else { Some(out) }
}

fn normalized_int(negative: bool, digits: &str) -> String {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else if negative {
        format!("-{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

pub fn int_of_str(value: &str) -> Res<Option<String>> {
    let text = strip(value);
    if !text.is_ascii() {
        return reject("non_ascii_integer");
    }
    let bytes = text.as_bytes();
    let mut index = 0;
    let negative = match bytes.first() {
        Some(b'-') => {
            index = 1;
            true
        }
        Some(b'+') => {
            index = 1;
            false
        }
        _ => false,
    };
    let Some(digits) = digit_part(bytes, &mut index) else {
        return Ok(None);
    };
    if index != bytes.len() || digits.len() > 4300 {
        return Ok(None);
    }
    Ok(Some(normalized_int(negative, &digits)))
}

pub fn float_of_str(value: &str) -> Res<Option<f64>> {
    let text = strip(value);
    if !text.is_ascii() {
        return reject("non_ascii_number");
    }
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut cleaned = String::new();
    if let Some(sign @ (b'-' | b'+')) = bytes.first() {
        cleaned.push(*sign as char);
        index = 1;
    }
    let rest = text[index..].to_ascii_lowercase();
    if matches!(rest.as_str(), "inf" | "infinity" | "nan") {
        return reject("non_finite_number");
    }
    let integer = digit_part(bytes, &mut index);
    if let Some(digits) = &integer {
        cleaned.push_str(digits);
    } else if bytes.get(index) != Some(&b'.') {
        return Ok(None);
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        cleaned.push('.');
        match digit_part(bytes, &mut index) {
            Some(digits) => cleaned.push_str(&digits),
            None if integer.is_none() => return Ok(None),
            None => {
                if matches!(bytes.get(index), Some(b'_')) {
                    return Ok(None);
                }
            }
        }
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        cleaned.push('e');
        if let Some(sign @ (b'-' | b'+')) = bytes.get(index) {
            cleaned.push(*sign as char);
            index += 1;
        }
        match digit_part(bytes, &mut index) {
            Some(digits) => cleaned.push_str(&digits),
            None => return Ok(None),
        }
    }
    if index != bytes.len() {
        return Ok(None);
    }
    match cleaned.parse::<f64>() {
        Ok(parsed) if parsed.is_finite() => Ok(Some(parsed)),
        Ok(_) => reject("non_finite_number"),
        Err(_) => Ok(None),
    }
}

pub enum Num {
    Int(String),
    Float(f64),
}

pub fn classify(number: &serde_json::Number) -> Num {
    let text = number.to_string();
    if text.contains(['.', 'e', 'E']) {
        Num::Float(text.parse::<f64>().unwrap_or(f64::NAN))
    } else {
        let negative = text.starts_with('-');
        Num::Int(normalized_int(negative, text.trim_start_matches('-')))
    }
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => match classify(number) {
            Num::Int(text) => text != "0",
            Num::Float(parsed) => parsed != 0.0,
        },
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn py_str(value: &Value) -> Res<String> {
    match value {
        Value::Null => Ok("None".to_owned()),
        Value::Bool(true) => Ok("True".to_owned()),
        Value::Bool(false) => Ok("False".to_owned()),
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => match classify(number) {
            Num::Int(text) if text.len() <= 4300 => Ok(text),
            Num::Int(_) => reject("integer_string_budget"),
            Num::Float(_) => reject("float_repr_unsupported"),
        },
        Value::Array(_) | Value::Object(_) => reject("container_repr_unsupported"),
    }
}

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => match classify(number) {
            Num::Int(_) => "int",
            Num::Float(_) => "float",
        },
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

pub fn as_float(value: &Value) -> Res<Option<f64>> {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => Ok(None),
        Value::Bool(flag) => Ok(Some(if *flag { 1.0 } else { 0.0 })),
        Value::String(text) => float_of_str(text),
        Value::Number(number) => {
            let parsed = match classify(number) {
                Num::Int(text) => text.parse::<f64>().unwrap_or(f64::INFINITY),
                Num::Float(parsed) => parsed,
            };
            if parsed.is_finite() {
                Ok(Some(parsed))
            } else {
                reject("non_finite_number")
            }
        }
    }
}

fn scalar_number(value: &Value) -> Option<Num> {
    match value {
        Value::Bool(flag) => Some(Num::Int(if *flag { "1" } else { "0" }.to_owned())),
        Value::Number(number) => Some(classify(number)),
        _ => None,
    }
}

fn numbers_equal(left: &Num, right: &Num) -> bool {
    match (left, right) {
        (Num::Int(a), Num::Int(b)) => a == b,
        (Num::Float(a), Num::Float(b)) => a == b,
        (Num::Int(int), Num::Float(float)) | (Num::Float(float), Num::Int(int)) => {
            float.is_finite() && float.fract() == 0.0 && {
                let text = format!("{float:.0}");
                normalized_int(text.starts_with('-'), text.trim_start_matches('-')) == *int
            }
        }
    }
}

pub fn py_eq(left: &Value, right: &Value) -> bool {
    let mut pending: Vec<(&Value, &Value)> = vec![(left, right)];
    while let Some((a, b)) = pending.pop() {
        if let (Some(x), Some(y)) = (scalar_number(a), scalar_number(b)) {
            if !numbers_equal(&x, &y) {
                return false;
            }
            continue;
        }
        match (a, b) {
            (Value::Null, Value::Null) => {}
            (Value::String(x), Value::String(y)) if x == y => {}
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                pending.extend(x.iter().zip(y.iter()));
            }
            (Value::Object(x), Value::Object(y)) if x.len() == y.len() => {
                for (key, item) in x {
                    match y.get(key) {
                        Some(other) => pending.push((item, other)),
                        None => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

pub fn ci_get<'a>(map: &'a Map<String, Value>, key: &str, tables: &Tables) -> Res<&'a Value> {
    if let Some(value) = map.get(key) {
        return Ok(value);
    }
    let folded = tables.casefold(key)?;
    for (candidate, value) in map {
        if tables.casefold(candidate)? == folded {
            return Ok(value);
        }
    }
    Ok(&NULL)
}

pub fn ci_has_key(map: &Map<String, Value>, folded: &str, tables: &Tables) -> Res<bool> {
    for candidate in map.keys() {
        if tables.casefold(candidate)? == folded {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn float_value(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

pub fn int_value(text: &str) -> Value {
    serde_json::from_str::<serde_json::Number>(text).map_or(Value::Null, Value::Number)
}

pub fn trunc_int_text(value: f64) -> String {
    let text = format!("{:.0}", value.trunc());
    normalized_int(text.starts_with('-'), text.trim_start_matches('-'))
}
