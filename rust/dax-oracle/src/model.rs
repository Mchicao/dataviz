use serde_json::{Map, Value};
use std::fmt::Write as _;
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.dax_oracle.v1";
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 200;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_EXPR_DEPTH: usize = 64;
pub const MAX_EXPR_NODES: usize = 200_000;
pub const MAX_SCALAR_NODES: usize = 262_144;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 10_000_000;

#[derive(Debug)]
pub enum Fail {
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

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

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    NonFinite(NonFinite),
    Str(String),
}

fn is_escaped_unicode(ch: char) -> bool {
    let code = ch as u32;
    if code < 0x20 || (0x7f..=0xa0).contains(&code) || code == 0xad {
        return true;
    }
    if ch.is_control() {
        return true;
    }
    matches!(
        code,
        0x200b..=0x200f | 0x2028..=0x202f | 0x2060..=0x206f | 0xfeff | 0xfff9..=0xfffb
    )
}

pub fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(quote);
            }
            c if is_escaped_unicode(c) => {
                let code = c as u32;
                if code <= 0xff {
                    let _ = write!(out, "\\x{code:02x}");
                } else if code <= 0xffff {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let _ = write!(out, "\\U{code:08x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: String,
    pub value: Scalar,
    pub op: String,
    pub children: Vec<Expr>,
}

#[derive(Clone, Debug)]
pub struct Metric {
    pub name: String,
    pub expression: Expr,
}

#[derive(Clone, Debug)]
pub struct Visual {
    pub name: String,
    pub data_roles: Vec<(String, String)>,
}

pub struct Request {
    pub visuals: Vec<Visual>,
    pub metrics: Vec<Metric>,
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

fn parse_scalar(value: &Value, nodes: &mut usize, work: &mut Work) -> Res<Scalar> {
    work.tick()?;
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
        _ => reject("unknown_scalar_tag"),
    }
}

fn expect_str(map: &Map<String, Value>, key: &str) -> Res<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Fail::Reject("invalid_request_field"))
}

fn parse_expr(
    root: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Expr> {
    enum Step<'a> {
        Enter(&'a Value, usize),
        Build {
            kind: String,
            value: Scalar,
            op: String,
            count: usize,
        },
    }

    let mut stack = vec![Step::Enter(root, 1)];
    let mut out: Vec<Expr> = Vec::new();

    while let Some(step) = stack.pop() {
        work.tick()?;
        match step {
            Step::Enter(val, depth) => {
                *expr_nodes += 1;
                if depth > MAX_EXPR_DEPTH {
                    return reject("expr_depth_budget");
                }
                if *expr_nodes > MAX_EXPR_NODES {
                    return reject("expr_node_budget");
                }
                let Value::Object(map) = val else {
                    return reject("invalid_expression_node");
                };
                if map.len() != 4 {
                    return reject("invalid_expression_node");
                }
                let kind = expect_str(map, "kind")?;
                let op = expect_str(map, "op")?;
                let raw_value = map
                    .get("value")
                    .ok_or(Fail::Reject("invalid_expression_node"))?;
                let value = parse_scalar(raw_value, scalar_nodes, work)?;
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
                op,
                count,
            } => {
                let start = out.len().saturating_sub(count);
                let children = out.split_off(start);
                out.push(Expr {
                    kind,
                    value,
                    op,
                    children,
                });
            }
        }
    }
    out.pop().ok_or(Fail::Reject("invalid_expression_node"))
}

fn parse_data_roles(val: &Value, work: &mut Work) -> Res<Vec<(String, String)>> {
    let Some(map) = val.as_object() else {
        return reject("invalid_data_roles");
    };
    if map.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let mut roles = Vec::with_capacity(map.len());
    for (k, v) in map {
        work.tick()?;
        let Some(s) = v.as_str() else {
            return reject("invalid_data_roles");
        };
        roles.push((k.clone(), s.to_owned()));
    }
    Ok(roles)
}

fn parse_visual(val: &Value, work: &mut Work) -> Res<Visual> {
    work.tick()?;
    let Some(map) = val.as_object() else {
        return reject("invalid_visual");
    };
    if map.len() != 2 {
        return reject("invalid_visual");
    }
    let name = expect_str(map, "name")?;
    let raw_roles = map
        .get("data_roles")
        .ok_or(Fail::Reject("invalid_visual"))?;
    let data_roles = parse_data_roles(raw_roles, work)?;
    Ok(Visual { name, data_roles })
}

fn parse_metric(
    val: &Value,
    expr_nodes: &mut usize,
    scalar_nodes: &mut usize,
    work: &mut Work,
) -> Res<Metric> {
    work.tick()?;
    let Some(map) = val.as_object() else {
        return reject("invalid_metric");
    };
    if map.len() != 2 {
        return reject("invalid_metric");
    }
    let name = expect_str(map, "name")?;
    let raw_expr = map
        .get("expression")
        .ok_or(Fail::Reject("invalid_metric"))?;
    let expression = parse_expr(raw_expr, expr_nodes, scalar_nodes, work)?;
    Ok(Metric { name, expression })
}

pub fn parse_request(root: Value, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    let Value::Object(obj) = root else {
        return reject("request_must_be_object");
    };
    if obj.len() != 3 {
        return reject("invalid_request_shape");
    }
    if obj.get("protocol").and_then(Value::as_str) != Some(expected_protocol) {
        return reject("protocol_mismatch");
    }
    let raw_visuals = obj
        .get("visuals")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_visuals"))?;
    if raw_visuals.len() > MAX_ITEMS {
        return reject("collection_budget");
    }
    let raw_metrics = obj
        .get("metrics")
        .and_then(Value::as_array)
        .ok_or(Fail::Reject("invalid_metrics"))?;
    if raw_metrics.len() > MAX_ITEMS {
        return reject("collection_budget");
    }

    let mut visuals = Vec::with_capacity(raw_visuals.len());
    for item in raw_visuals {
        visuals.push(parse_visual(item, work)?);
    }

    let mut expr_nodes = 0usize;
    let mut scalar_nodes = 0usize;
    let mut metrics = Vec::with_capacity(raw_metrics.len());
    for item in raw_metrics {
        metrics.push(parse_metric(
            item,
            &mut expr_nodes,
            &mut scalar_nodes,
            work,
        )?);
    }

    Ok(Request { visuals, metrics })
}
