use serde_json::Value;
use std::collections::HashMap;
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.dax_converter.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 200;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_VALUE_DEPTH: usize = 16;
pub const MAX_SCALAR_NODES: usize = 262_144;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 10_000_000;

#[derive(Debug)]
pub enum Fail {
    Oracle {
        class: &'static str,
        message: String,
    },
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn key_error(message: impl Into<String>) -> Fail {
    Fail::Oracle {
        class: "KeyError",
        message: message.into(),
    }
}

pub fn type_error(message: impl Into<String>) -> Fail {
    Fail::Oracle {
        class: "TypeError",
        message: message.into(),
    }
}

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonFinite {
    Nan,
    Inf,
    NegInf,
}

impl NonFinite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nan => "nan",
            Self::Inf => "inf",
            Self::NegInf => "-inf",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    NonFinite(NonFinite),
    Str(String),
    List(Vec<Scalar>),
    Tuple(Vec<Scalar>),
    Dict(Vec<(Scalar, Scalar)>),
    Mapping(Vec<(Scalar, Scalar)>),
}

impl Scalar {
    pub fn py_str(&self, escapes: &HashMap<char, String>) -> Res<String> {
        match self {
            Self::Null => Ok("None".to_owned()),
            Self::Bool(true) => Ok("True".to_owned()),
            Self::Bool(false) => Ok("False".to_owned()),
            Self::Int(s) => Ok(s.clone()),
            Self::Float(v) => Ok(python_repr_f64(*v)),
            Self::NonFinite(nf) => Ok(nf.as_str().to_owned()),
            Self::Str(s) => Ok(s.clone()),
            _ => self.py_repr(escapes),
        }
    }

    pub fn py_repr(&self, escapes: &HashMap<char, String>) -> Res<String> {
        match self {
            Self::Null => Ok("None".to_owned()),
            Self::Bool(true) => Ok("True".to_owned()),
            Self::Bool(false) => Ok("False".to_owned()),
            Self::Int(s) => Ok(s.clone()),
            Self::Float(v) => Ok(python_repr_f64(*v)),
            Self::NonFinite(nf) => Ok(nf.as_str().to_owned()),
            Self::Str(s) => Ok(py_repr_str(s, escapes)),
            Self::List(items) => {
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    parts.push(item.py_repr(escapes)?);
                }
                Ok(format!("[{}]", parts.join(", ")))
            }
            Self::Tuple(items) => {
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    parts.push(item.py_repr(escapes)?);
                }
                if parts.len() == 1 {
                    Ok(format!("({},)", parts[0]))
                } else {
                    Ok(format!("({})", parts.join(", ")))
                }
            }
            Self::Dict(entries) => {
                let mut parts = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    parts.push(format!("{}: {}", k.py_repr(escapes)?, v.py_repr(escapes)?));
                }
                Ok(format!("{{{}}}", parts.join(", ")))
            }
            Self::Mapping(_) => reject("unsupported_scalar_repr"),
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(s) => s != "0",
            Self::Float(v) => *v != 0.0,
            Self::NonFinite(_) => true,
            Self::Str(s) => !s.is_empty(),
            Self::List(items) | Self::Tuple(items) => !items.is_empty(),
            Self::Dict(entries) | Self::Mapping(entries) => !entries.is_empty(),
        }
    }

    pub fn mapping_entries(&self) -> Option<&[(Scalar, Scalar)]> {
        match self {
            Self::Dict(entries) | Self::Mapping(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub fn dict_get(&self, key: &str) -> Option<&Scalar> {
        let entries = self.mapping_entries()?;
        entries
            .iter()
            .rev()
            .find(|(k, _)| matches!(k, Scalar::Str(s) if s == key))
            .map(|(_, v)| v)
    }
}

pub use dataviz_pycompat::float_repr as python_repr_f64;

pub fn py_repr_str(value: &str, escapes: &HashMap<char, String>) -> String {
    let quote = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => {
                if let Some(escaped) = escapes.get(&c) {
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

pub fn parse_escapes(value: Option<&Value>, work: &mut Work) -> Res<HashMap<char, String>> {
    let Some(raw) = value else {
        return Ok(HashMap::new());
    };
    let Some(map) = raw.as_object() else {
        return reject("bad_escapes");
    };
    if map.len() > MAX_ITEMS {
        return reject("item_budget");
    }
    let mut escapes = HashMap::with_capacity(map.len());
    for (k, v) in map {
        work.tick()?;
        let mut chars = k.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return reject("bad_escapes");
        };
        let Some(escaped) = v.as_str() else {
            return reject("bad_escapes");
        };
        if escaped.len() > 64 {
            return reject("bad_escapes");
        }
        escapes.insert(ch, escaped.to_owned());
    }
    Ok(escapes)
}

pub fn parse_scalar(
    value: &Value,
    depth: usize,
    counter: &mut usize,
    work: &mut Work,
) -> Res<Scalar> {
    work.tick()?;
    if depth > MAX_VALUE_DEPTH {
        return reject("scalar_depth_budget");
    }
    *counter += 1;
    if *counter > MAX_SCALAR_NODES {
        return reject("scalar_node_budget");
    }
    let Some(pair) = value.as_array() else {
        return reject("bad_scalar_tag");
    };
    if pair.len() != 2 {
        return reject("bad_scalar_tag");
    }
    let Some(tag) = pair[0].as_str() else {
        return reject("bad_scalar_tag");
    };
    let payload = &pair[1];
    match tag {
        "null" => {
            if payload.is_null() {
                Ok(Scalar::Null)
            } else {
                reject("bad_scalar_null")
            }
        }
        "bool" => match payload.as_bool() {
            Some(b) => Ok(Scalar::Bool(b)),
            None => reject("bad_scalar_bool"),
        },
        "int" => {
            let Some(raw) = payload.as_str() else {
                return reject("bad_scalar_int");
            };
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            if digits.is_empty()
                || digits.len() > MAX_INT_DIGITS
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return reject("bad_scalar_int");
            }
            if (digits.len() > 1 && digits.starts_with('0')) || (raw == "-0") {
                return reject("bad_scalar_int");
            }
            Ok(Scalar::Int(raw.to_owned()))
        }
        "float" => match payload.as_f64() {
            Some(v) if v.is_finite() => Ok(Scalar::Float(v)),
            _ => reject("bad_scalar_float"),
        },
        "nonfinite" => match payload.as_str() {
            Some("nan") => Ok(Scalar::NonFinite(NonFinite::Nan)),
            Some("inf") => Ok(Scalar::NonFinite(NonFinite::Inf)),
            Some("-inf") => Ok(Scalar::NonFinite(NonFinite::NegInf)),
            _ => reject("bad_scalar_nonfinite"),
        },
        "str" => match payload.as_str() {
            Some(s) if s.len() <= MAX_STRING => Ok(Scalar::Str(s.to_owned())),
            _ => reject("bad_scalar_str"),
        },
        "list" | "tuple" => {
            let Some(items) = payload.as_array() else {
                return reject("bad_scalar_seq");
            };
            if items.len() > MAX_ITEMS {
                return reject("item_budget");
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(parse_scalar(item, depth + 1, counter, work)?);
            }
            if tag == "list" {
                Ok(Scalar::List(out))
            } else {
                Ok(Scalar::Tuple(out))
            }
        }
        "dict" | "mapping" => {
            let Some(entries) = payload.as_array() else {
                return reject("bad_scalar_map");
            };
            if entries.len() > MAX_ITEMS {
                return reject("item_budget");
            }
            let mut out = Vec::with_capacity(entries.len());
            for entry in entries {
                let Some(kv) = entry.as_array() else {
                    return reject("bad_scalar_map");
                };
                if kv.len() != 2 {
                    return reject("bad_scalar_map");
                }
                let k = parse_scalar(&kv[0], depth + 1, counter, work)?;
                let v = parse_scalar(&kv[1], depth + 1, counter, work)?;
                out.push((k, v));
            }
            if tag == "dict" {
                Ok(Scalar::Dict(out))
            } else {
                Ok(Scalar::Mapping(out))
            }
        }
        _ => reject("bad_scalar_tag"),
    }
}
