use serde_json::{Map, Value};
use std::collections::HashMap;
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.pbip_dax.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 200;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_EXPR_DEPTH: usize = 64;
pub const MAX_EXPR_NODES: usize = 100_000;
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

pub fn value_error(message: impl Into<String>) -> Fail {
    Fail::Oracle {
        class: "ValueError",
        message: message.into(),
    }
}

pub fn assertion_error(message: impl Into<String>) -> Fail {
    Fail::Oracle {
        class: "AssertionError",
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
    pub fn py_str(&self) -> Res<String> {
        match self {
            Self::Null => Ok("None".to_owned()),
            Self::Bool(true) => Ok("True".to_owned()),
            Self::Bool(false) => Ok("False".to_owned()),
            Self::Int(s) => Ok(s.clone()),
            Self::Float(v) => Ok(python_repr_f64(*v)),
            Self::NonFinite(nf) => Ok(nf.as_str().to_owned()),
            Self::Str(s) => Ok(s.clone()),
            _ => reject("unsupported_scalar_str"),
        }
    }

    pub fn is_zero_literal(&self) -> bool {
        match self {
            Self::Int(s) => s == "0",
            Self::Float(v) => *v == 0.0,
            Self::Bool(false) => true,
            _ => false,
        }
    }

    pub fn sequence_items(&self) -> Option<&[Scalar]> {
        match self {
            Self::List(items) | Self::Tuple(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn dict_entries(&self) -> Option<&[(Scalar, Scalar)]> {
        match self {
            Self::Dict(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub fn mapping_entries(&self) -> Option<&[(Scalar, Scalar)]> {
        match self {
            Self::Dict(entries) | Self::Mapping(entries) => Some(entries.as_slice()),
            _ => None,
        }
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

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: String,
    pub value: Scalar,
    pub data_type: String,
    pub name: String,
    pub entity: String,
    pub op: String,
    pub children: Vec<Expr>,
}

pub struct Request {
    pub default_entity: String,
    pub expr: Expr,
    pub escapes: HashMap<char, String>,
}

fn validate_int_text(raw: &str) -> Res<String> {
    if raw == "-0" {
        return reject("invalid_int_encoding");
    }
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty()
        || digits.len() > MAX_INT_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return reject("invalid_int_encoding");
    }
    Ok(raw.to_owned())
}

fn parse_scalar(value: &Value, depth: usize, nodes: &mut usize, work: &mut Work) -> Res<Scalar> {
    work.tick()?;
    if depth > MAX_VALUE_DEPTH {
        return reject("scalar_depth_budget");
    }
    *nodes += 1;
    if *nodes > MAX_SCALAR_NODES {
        return reject("scalar_node_budget");
    }
    let Some(pair) = value.as_array() else {
        return reject("invalid_tagged_scalar");
    };
    if pair.len() != 2 {
        return reject("invalid_tagged_scalar");
    }
    let Some(tag) = pair[0].as_str() else {
        return reject("invalid_scalar_tag");
    };
    let payload = &pair[1];
    match tag {
        "null" if payload.is_null() => Ok(Scalar::Null),
        "bool" => payload
            .as_bool()
            .map(Scalar::Bool)
            .ok_or(Fail::Reject("invalid_bool_scalar")),
        "int" => {
            let raw = payload.as_str().ok_or(Fail::Reject("invalid_int_scalar"))?;
            Ok(Scalar::Int(validate_int_text(raw)?))
        }
        "float" => {
            let num = payload
                .as_f64()
                .ok_or(Fail::Reject("invalid_float_scalar"))?;
            if !num.is_finite() {
                return reject("nonfinite_float_scalar");
            }
            Ok(Scalar::Float(num))
        }
        "nonfinite" => match payload.as_str() {
            Some("nan") => Ok(Scalar::NonFinite(NonFinite::Nan)),
            Some("inf") => Ok(Scalar::NonFinite(NonFinite::Inf)),
            Some("-inf") => Ok(Scalar::NonFinite(NonFinite::NegInf)),
            _ => reject("invalid_nonfinite_scalar"),
        },
        "str" => payload
            .as_str()
            .map(|s| Scalar::Str(s.to_owned()))
            .ok_or(Fail::Reject("invalid_str_scalar")),
        "list" | "tuple" => {
            let Some(items) = payload.as_array() else {
                return reject("invalid_sequence_scalar");
            };
            if items.len() > MAX_ITEMS {
                return reject("collection_budget");
            }
            let mut decoded = Vec::with_capacity(items.len());
            for item in items {
                decoded.push(parse_scalar(item, depth + 1, nodes, work)?);
            }
            if tag == "tuple" {
                Ok(Scalar::Tuple(decoded))
            } else {
                Ok(Scalar::List(decoded))
            }
        }
        "dict" | "mapping" => {
            let Some(items) = payload.as_array() else {
                return reject("invalid_mapping_scalar");
            };
            if items.len() > MAX_ITEMS {
                return reject("collection_budget");
            }
            let mut entries = Vec::with_capacity(items.len());
            for item in items {
                let Some(entry) = item.as_array() else {
                    return reject("invalid_mapping_entry");
                };
                if entry.len() != 2 {
                    return reject("invalid_mapping_entry");
                }
                let k = parse_scalar(&entry[0], depth + 1, nodes, work)?;
                let v = parse_scalar(&entry[1], depth + 1, nodes, work)?;
                entries.push((k, v));
            }
            if tag == "dict" {
                Ok(Scalar::Dict(entries))
            } else {
                Ok(Scalar::Mapping(entries))
            }
        }
        _ => reject("unknown_scalar_tag"),
    }
}

fn expect_str(map: &Map<String, Value>, key: &str) -> Res<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Fail::Reject("invalid_request_field"))
}

fn parse_expr(root: &Value, scalar_nodes: &mut usize, work: &mut Work) -> Res<Expr> {
    enum Step<'a> {
        Enter(&'a Value, usize),
        Build {
            kind: String,
            value: Scalar,
            data_type: String,
            name: String,
            entity: String,
            op: String,
            count: usize,
        },
    }

    let mut stack = vec![Step::Enter(root, 1)];
    let mut out: Vec<Expr> = Vec::new();
    let mut visits = 0usize;

    while let Some(step) = stack.pop() {
        work.tick()?;
        match step {
            Step::Enter(val, depth) => {
                visits += 1;
                if depth > MAX_EXPR_DEPTH {
                    return reject("expr_depth_budget");
                }
                if visits > MAX_EXPR_NODES {
                    return reject("expr_node_budget");
                }
                let Value::Object(map) = val else {
                    return reject("invalid_expression_node");
                };
                if map.len() != 8 {
                    return reject("invalid_expression_node");
                }
                let kind = expect_str(map, "kind")?;
                let data_type = expect_str(map, "data_type")?;
                let name = expect_str(map, "name")?;
                let entity = expect_str(map, "entity")?;
                let op = expect_str(map, "op")?;
                if !map.get("distinct").is_some_and(Value::is_boolean) {
                    return reject("invalid_expression_node");
                }
                let raw_value = map
                    .get("value")
                    .ok_or(Fail::Reject("invalid_expression_node"))?;
                let value = parse_scalar(raw_value, 0, scalar_nodes, work)?;
                let children = map
                    .get("children")
                    .and_then(Value::as_array)
                    .ok_or(Fail::Reject("invalid_expression_node"))?;
                if children.len() > MAX_ITEMS {
                    return reject("collection_budget");
                }
                let count = children.len();
                stack.push(Step::Build {
                    kind,
                    value,
                    data_type,
                    name,
                    entity,
                    op,
                    count,
                });
                for child in children.iter().rev() {
                    stack.push(Step::Enter(child, depth + 1));
                }
            }
            Step::Build {
                kind,
                value,
                data_type,
                name,
                entity,
                op,
                count,
            } => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                out.push(Expr {
                    kind,
                    value,
                    data_type,
                    name,
                    entity,
                    op,
                    children,
                });
            }
        }
    }
    out.pop().ok_or(Fail::Reject("invalid_expression_node"))
}

fn parse_escapes(value: Option<&Value>) -> Res<HashMap<char, String>> {
    let Some(Value::Object(map)) = value else {
        return reject("invalid_escapes_table");
    };
    if map.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        let mut chars = k.chars();
        let Some(ch) = chars.next() else {
            return reject("invalid_escapes_table");
        };
        if chars.next().is_some() {
            return reject("invalid_escapes_table");
        }
        let Some(s) = v.as_str() else {
            return reject("invalid_escapes_table");
        };
        if s.len() > 32 {
            return reject("invalid_escapes_table");
        }
        out.insert(ch, s.to_owned());
    }
    Ok(out)
}

pub fn parse_request(root: Value, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    let Value::Object(obj) = root else {
        return reject("request_must_be_object");
    };
    if obj.len() != 4 {
        return reject("invalid_request_shape");
    }
    if obj.get("protocol").and_then(Value::as_str) != Some(expected_protocol) {
        return reject("protocol_mismatch");
    }
    let default_entity = expect_str(&obj, "default_entity")?;
    let escapes = parse_escapes(obj.get("escapes"))?;
    let raw_expr = obj.get("expr").ok_or(Fail::Reject("missing_expr"))?;
    let mut scalar_nodes = 0usize;
    let expr = parse_expr(raw_expr, &mut scalar_nodes, work)?;
    Ok(Request {
        default_entity,
        expr,
        escapes,
    })
}
