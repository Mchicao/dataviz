use crate::Result;
use crate::tables::{CASEFOLD, DIGIT, LOWER, UPPER};

pub use dataviz_pycompat::{is_space, strip};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;

pub const MAX_VALUE_DEPTH: usize = 16;
pub const MAX_ITEMS: usize = 65_536;

#[derive(Clone, Debug)]
pub enum Py {
    None,
    Bool(bool),
    Int(String),
    Float(f64, String),
    Str(String),
    List(Vec<Py>),
    Tuple(Vec<Py>),
    Map(Vec<(Py, Py)>),
}

pub enum Int {
    Small(i128),
    Huge,
}

pub static NONE: Py = Py::None;
pub static EMPTY: Py = Py::Str(String::new());
pub static EMPTY_LIST: Py = Py::List(Vec::new());
pub static EMPTY_MAP: Py = Py::Map(Vec::new());

fn collection(value: &Value) -> Result<&[Value]> {
    let items = value.as_array().ok_or("value collection")?;
    if items.len() > MAX_ITEMS {
        return Err("value collection bound".into());
    }
    Ok(items)
}

impl Py {
    pub fn decode(value: &Value, depth: usize) -> Result<Py> {
        if depth > MAX_VALUE_DEPTH {
            return Err("value depth".into());
        }
        let pair = value
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or("tagged value")?;
        let payload = &pair[1];
        let decoded = match pair[0].as_str().ok_or("value tag")? {
            "null" if payload.is_null() => Py::None,
            "boolean" => Py::Bool(payload.as_bool().ok_or("boolean value")?),
            "integer" => {
                let raw = payload.as_str().ok_or("integer value")?;
                let digits = raw.strip_prefix('-').unwrap_or(raw);
                if digits.is_empty()
                    || digits.len() > 1300
                    || !digits.bytes().all(|byte| byte.is_ascii_digit())
                    || (digits.len() > 1 && digits.starts_with('0'))
                    || raw == "-0"
                {
                    return Err("integer encoding".into());
                }
                Py::Int(raw.to_owned())
            }
            "decimal" => {
                let raw = payload.as_str().ok_or("decimal value")?;
                let number = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite() && raw.len() <= 64)
                    .ok_or("decimal encoding")?;
                Py::Float(number, raw.to_owned())
            }
            "string" => Py::Str(payload.as_str().ok_or("string value")?.to_owned()),
            tag @ ("sequence" | "tuple") => {
                let values = collection(payload)?
                    .iter()
                    .map(|item| Py::decode(item, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                if tag == "tuple" {
                    Py::Tuple(values)
                } else {
                    Py::List(values)
                }
            }
            "mapping" => {
                let items = collection(payload)?;
                let mut seen = HashSet::new();
                let mut pairs = Vec::with_capacity(items.len());
                for item in items {
                    let entry = item
                        .as_array()
                        .filter(|entry| entry.len() == 2)
                        .ok_or("mapping entry")?;
                    if !seen.insert(serde_json::to_string(&entry[0])?) {
                        return Err("duplicate mapping key".into());
                    }
                    pairs.push((
                        Py::decode(&entry[0], depth + 1)?,
                        Py::decode(&entry[1], depth + 1)?,
                    ));
                }
                Py::Map(pairs)
            }
            _ => return Err("value tag".into()),
        };
        Ok(decoded)
    }

    pub fn encode(&self) -> Value {
        match self {
            Py::None => json!(["null", null]),
            Py::Bool(flag) => json!(["boolean", flag]),
            Py::Int(raw) => json!(["integer", raw]),
            Py::Float(_, raw) => json!(["decimal", raw]),
            Py::Str(text) => json!(["string", text]),
            Py::List(items) => {
                json!(["sequence", items.iter().map(Py::encode).collect::<Vec<_>>()])
            }
            Py::Tuple(items) => json!(["tuple", items.iter().map(Py::encode).collect::<Vec<_>>()]),
            Py::Map(pairs) => json!([
                "mapping",
                pairs
                    .iter()
                    .map(|(key, value)| json!([key.encode(), value.encode()]))
                    .collect::<Vec<_>>()
            ]),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Py> {
        match self {
            Py::Map(pairs) => pairs
                .iter()
                .find(|(name, _)| matches!(name, Py::Str(name) if name == key))
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn attr(&self, key: &str) -> &Py {
        self.get(key).unwrap_or(&NONE)
    }

    pub fn attr_or<'a>(&'a self, key: &str, default: &'a Py) -> &'a Py {
        self.get(key).unwrap_or(default)
    }

    pub fn is_map(&self) -> bool {
        matches!(self, Py::Map(_))
    }

    pub fn truthy(&self) -> bool {
        match self {
            Py::None => false,
            Py::Bool(flag) => *flag,
            Py::Int(raw) => raw != "0",
            Py::Float(number, _) => *number != 0.0,
            Py::Str(text) => !text.is_empty(),
            Py::List(items) | Py::Tuple(items) => !items.is_empty(),
            Py::Map(pairs) => !pairs.is_empty(),
        }
    }

    pub fn or<'a>(&'a self, other: &'a Py) -> &'a Py {
        if self.truthy() { self } else { other }
    }

    pub fn text(&self) -> Result<String> {
        match self {
            Py::None => Ok("None".to_owned()),
            Py::Bool(true) => Ok("True".to_owned()),
            Py::Bool(false) => Ok("False".to_owned()),
            Py::Int(raw) | Py::Float(_, raw) | Py::Str(raw) => Ok(raw.clone()),
            _ => Err("string conversion of a collection is unsupported".into()),
        }
    }

    pub fn iterate(&self) -> Result<Vec<Py>> {
        match self {
            Py::List(items) | Py::Tuple(items) => Ok(items.clone()),
            Py::Str(text) => Ok(text.chars().map(|item| Py::Str(item.to_string())).collect()),
            Py::Map(pairs) => Ok(pairs.iter().map(|(key, _)| key.clone()).collect()),
            _ => Err("value is not iterable".into()),
        }
    }
}

pub fn as_list(value: &Py) -> Result<Vec<String>> {
    let (Py::List(items) | Py::Tuple(items)) = value else {
        return Ok(Vec::new());
    };
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let text = item.text()?;
        if !strip(&text).is_empty() {
            result.push(text);
        }
    }
    Ok(result)
}

fn digit_run(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut index = start;
    let mut count = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'0'..=b'9' => {
                count += 1;
                index += 1;
            }
            b'_' if count > 0 && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) => {
                index += 1;
            }
            _ => break,
        }
    }
    (count, index)
}

fn parse_float(raw: &str) -> Result<f64> {
    let text = strip(raw);
    if !text.is_ascii() {
        return Err("non-ASCII float text is unsupported".into());
    }
    let bytes = text.as_bytes();
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let (whole, next) = digit_run(bytes, index);
    index = next;
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        let (count, next) = digit_run(bytes, index + 1);
        fraction = count;
        index = next;
    }
    if whole + fraction == 0 {
        return Err("float syntax".into());
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let (count, next) = digit_run(bytes, index);
        if count == 0 {
            return Err("float exponent".into());
        }
        index = next;
    }
    if index != bytes.len() {
        return Err("float syntax".into());
    }
    Ok(text.replace('_', "").parse::<f64>()?)
}

pub fn float(value: &Py) -> Result<f64> {
    let number = match value {
        Py::Bool(flag) => f64::from(u8::from(*flag)),
        Py::Int(raw) => raw.parse::<f64>()?,
        Py::Float(number, _) => *number,
        Py::Str(text) => parse_float(text)?,
        _ => return Err("float conversion".into()),
    };
    if number.is_finite() {
        Ok(number)
    } else {
        Err("nonfinite float is unsupported".into())
    }
}

fn whole(raw: &str) -> Int {
    raw.parse::<i128>().map_or(Int::Huge, Int::Small)
}

pub fn int(value: &Py) -> Result<Option<Int>> {
    Ok(match value {
        Py::Bool(flag) => Some(Int::Small(i128::from(*flag))),
        Py::Int(raw) => Some(whole(raw)),
        Py::Float(number, _) => {
            let truncated = number.trunc();
            Some(if truncated.abs() < 1e37 {
                Int::Small(truncated as i128)
            } else {
                Int::Huge
            })
        }
        Py::Str(raw) => {
            let text = strip(raw);
            if !text.is_ascii() {
                return Err("non-ASCII integer text is unsupported".into());
            }
            let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
            let (count, end) = digit_run(digits.as_bytes(), 0);
            if count == 0 || end != digits.len() {
                None
            } else if count > 4000 {
                return Err("integer text bound".into());
            } else {
                Some(whole(&text.replace('_', "")))
            }
        }
        _ => None,
    })
}

fn in_ranges(table: &[(char, char)], item: char) -> bool {
    table
        .binary_search_by(|(low, high)| {
            if *high < item {
                Ordering::Less
            } else if *low > item {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

pub fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|item| in_ranges(DIGIT, item))
}

fn view(text: &str, table: &[(char, &str)], ascii: fn(&char) -> char) -> String {
    let mut result = String::with_capacity(text.len());
    for item in text.chars() {
        if item.is_ascii() {
            result.push(ascii(&item));
        } else if let Ok(index) = table.binary_search_by_key(&item, |entry| entry.0) {
            result.push_str(table[index].1);
        } else {
            result.push('\u{fffd}');
        }
    }
    result
}

pub fn lower(text: &str) -> String {
    view(text, LOWER, char::to_ascii_lowercase)
}

pub fn upper(text: &str) -> String {
    view(text, UPPER, char::to_ascii_uppercase)
}

pub fn fold(text: &str) -> String {
    view(text, CASEFOLD, char::to_ascii_lowercase)
}
