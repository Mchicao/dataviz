use crate::unicode_tables::NON_PRINTABLE;

pub use dataviz_pycompat::strip as py_strip;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exc {
    Type,
    Index,
    Key,
    Attribute,
    ValueErr,
    Overflow,
    Unsupported(&'static str),
}

impl Exc {
    pub fn reason(self) -> String {
        match self {
            Exc::Type => "python_type_error".to_owned(),
            Exc::Index => "python_index_error".to_owned(),
            Exc::Key => "python_key_error".to_owned(),
            Exc::Attribute => "python_attribute_error".to_owned(),
            Exc::ValueErr => "python_value_error".to_owned(),
            Exc::Overflow => "python_overflow_error".to_owned(),
            Exc::Unsupported(what) => format!("unsupported_{what}"),
        }
    }
}

pub type R<T> = Result<T, Exc>;

#[derive(Debug, Clone)]
pub enum Py<'a> {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Cow<'a, str>),
    List(&'a [Value]),
    Dict(&'a Map<String, Value>),
}

#[derive(Debug, Clone, Copy)]
pub enum Num {
    I(i64),
    F(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HKey {
    None,
    Int(i64),
    Float(u64),
    Str(String),
}

pub const EMPTY_LIST: Py<'static> = Py::List(&[]);
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
const TWO_POW_53: i64 = 9_007_199_254_740_992;

pub fn py(value: &Value) -> Py<'_> {
    match value {
        Value::Null => Py::None,
        Value::Bool(flag) => Py::Bool(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(int) => Py::Int(int),
            None => Py::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(text) => Py::Str(Cow::Borrowed(text)),
        Value::Array(items) => Py::List(items),
        Value::Object(map) => Py::Dict(map),
    }
}

pub fn field<'a>(map: &'a Map<String, Value>, key: &str) -> Py<'a> {
    map.get(key).map_or(Py::None, py)
}

pub fn field_or<'a>(map: &'a Map<String, Value>, key: &str, default: Py<'a>) -> Py<'a> {
    map.get(key).map_or(default, py)
}

pub fn owned<'a>(text: String) -> Py<'a> {
    Py::Str(Cow::Owned(text))
}

impl<'a> Py<'a> {
    pub fn is_none(&self) -> bool {
        matches!(self, Py::None)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Py::Str(text) => Some(text),
            _ => None,
        }
    }

    pub fn eq_str(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }

    pub fn is_nan(&self) -> bool {
        matches!(self, Py::Float(value) if value.is_nan())
    }

    pub fn num(&self) -> Option<Num> {
        match self {
            Py::Int(value) => Some(Num::I(*value)),
            Py::Float(value) => Some(Num::F(*value)),
            _ => None,
        }
    }

    pub fn any_num(&self) -> Option<Num> {
        match self {
            Py::Bool(flag) => Some(Num::I(i64::from(*flag))),
            _ => self.num(),
        }
    }

    pub fn truthy(&self) -> bool {
        match self {
            Py::None => false,
            Py::Bool(flag) => *flag,
            Py::Int(value) => *value != 0,
            Py::Float(value) => *value != 0.0,
            Py::Str(text) => !text.is_empty(),
            Py::List(items) => !items.is_empty(),
            Py::Dict(map) => !map.is_empty(),
        }
    }

    pub fn is_hashable(&self) -> bool {
        !matches!(self, Py::List(_) | Py::Dict(_))
    }
}

impl Num {
    pub fn to_f64(self) -> f64 {
        match self {
            Num::I(value) => value as f64,
            Num::F(value) => value,
        }
    }
}

pub fn is_num(value: &Py) -> bool {
    value.num().is_some()
}

pub fn get_attr<'a>(value: &Py<'a>, key: &str) -> R<Py<'a>> {
    match value {
        Py::Dict(map) => Ok(field(map, key)),
        _ => Err(Exc::Attribute),
    }
}

pub fn get_attr_or<'a>(value: &Py<'a>, key: &str, default: Py<'a>) -> R<Py<'a>> {
    match value {
        Py::Dict(map) => Ok(field_or(map, key, default)),
        _ => Err(Exc::Attribute),
    }
}

pub fn str_key<'k>(key: &'k Py) -> R<Option<&'k str>> {
    if !key.is_hashable() {
        return Err(Exc::Type);
    }
    Ok(key.as_str())
}

pub fn py_len(value: &Py) -> R<usize> {
    match value {
        Py::Str(text) => Ok(text.chars().count()),
        Py::List(items) => Ok(items.len()),
        Py::Dict(map) => Ok(map.len()),
        _ => Err(Exc::Type),
    }
}

pub fn py_index<'a>(value: &Py<'a>, index: usize) -> R<Py<'a>> {
    match value {
        Py::List(items) => items.get(index).map(py).ok_or(Exc::Index),
        Py::Str(text) => text
            .chars()
            .nth(index)
            .map(|ch| owned(ch.to_string()))
            .ok_or(Exc::Index),
        Py::Dict(_) => Err(Exc::Key),
        _ => Err(Exc::Type),
    }
}

pub fn py_iter<'a>(value: &Py<'a>) -> R<Vec<Py<'a>>> {
    match value {
        Py::List(items) => Ok(items.iter().map(py).collect()),
        Py::Dict(map) => Ok(map
            .keys()
            .map(|key| Py::Str(Cow::Borrowed(key.as_str())))
            .collect()),
        Py::Str(text) => Ok(text.chars().map(|ch| owned(ch.to_string())).collect()),
        _ => Err(Exc::Type),
    }
}

fn in_ranges(table: &[(u32, u32)], cp: u32) -> bool {
    table
        .binary_search_by(|&(low, high)| {
            if high < cp {
                Ordering::Less
            } else if low > cp {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

fn is_printable(ch: char) -> bool {
    !in_ranges(NON_PRINTABLE, ch as u32)
}

pub fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    let shortest = format!("{:e}", value.abs());
    let length = shortest
        .split('e')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_digit)
        .count();
    let closest = format!("{:.*e}", length.saturating_sub(1), value.abs());
    let sci = if closest.parse::<f64>() == Ok(value.abs()) {
        closest
    } else {
        shortest
    };
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let mut out = String::new();
    if value.is_sign_negative() {
        out.push('-');
    }
    if (-4..16).contains(&exponent) {
        if exponent >= 0 {
            let int_len = usize::try_from(exponent).unwrap_or(0) + 1;
            if digits.len() <= int_len {
                out.push_str(&digits);
                out.push_str(&"0".repeat(int_len - digits.len()));
                out.push_str(".0");
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        } else {
            out.push_str("0.");
            out.push_str(&"0".repeat(usize::try_from(-exponent - 1).unwrap_or(0)));
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "e{sign}{:02}", exponent.abs());
    }
    out
}

pub fn str_repr(text: &str, out: &mut String) {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    out.push(quote);
    for ch in text.chars() {
        let cp = ch as u32;
        if ch == quote || ch == '\\' {
            out.push('\\');
            out.push(ch);
        } else if ch == '\t' {
            out.push_str("\\t");
        } else if ch == '\n' {
            out.push_str("\\n");
        } else if ch == '\r' {
            out.push_str("\\r");
        } else if cp < 0x20 || cp == 0x7f {
            let _ = write!(out, "\\x{cp:02x}");
        } else if cp < 0x7f || is_printable(ch) {
            out.push(ch);
        } else if cp <= 0xff {
            let _ = write!(out, "\\x{cp:02x}");
        } else if cp <= 0xffff {
            let _ = write!(out, "\\u{cp:04x}");
        } else {
            let _ = write!(out, "\\U{cp:08x}");
        }
    }
    out.push(quote);
}

pub fn write_repr(value: &Py, out: &mut String) {
    match value {
        Py::None => out.push_str("None"),
        Py::Bool(true) => out.push_str("True"),
        Py::Bool(false) => out.push_str("False"),
        Py::Int(int) => {
            let _ = write!(out, "{int}");
        }
        Py::Float(float) => out.push_str(&float_repr(*float)),
        Py::Str(text) => str_repr(text, out),
        Py::List(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_repr(&py(item), out);
            }
            out.push(']');
        }
        Py::Dict(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                str_repr(key, out);
                out.push_str(": ");
                write_repr(&py(item), out);
            }
            out.push('}');
        }
    }
}

pub fn repr(value: &Py) -> String {
    let mut out = String::new();
    write_repr(value, &mut out);
    out
}

pub fn repr_text(text: &str) -> String {
    let mut out = String::new();
    str_repr(text, &mut out);
    out
}

pub fn repr_seq(items: &[Py], open: char, close: char, tuple: bool) -> String {
    let mut out = String::new();
    out.push(open);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        write_repr(item, &mut out);
    }
    if tuple && items.len() == 1 {
        out.push(',');
    }
    out.push(close);
    out
}

pub fn repr_tuple(items: &[Py]) -> String {
    repr_seq(items, '(', ')', true)
}

pub fn repr_list(items: &[Py]) -> String {
    repr_seq(items, '[', ']', false)
}

pub fn py_str(value: &Py) -> String {
    match value {
        Py::Str(text) => text.to_string(),
        _ => repr(value),
    }
}

pub fn or_empty_str(value: &Py) -> String {
    if value.truthy() {
        py_str(value)
    } else {
        String::new()
    }
}

pub fn num_cmp(left: Num, right: Num) -> Option<Ordering> {
    match (left, right) {
        (Num::I(a), Num::I(b)) => Some(a.cmp(&b)),
        (Num::F(a), Num::F(b)) => a.partial_cmp(&b),
        (Num::I(a), Num::F(b)) => int_float_cmp(a, b),
        (Num::F(a), Num::I(b)) => int_float_cmp(b, a).map(Ordering::reverse),
    }
}

fn int_float_cmp(int: i64, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float >= TWO_POW_63 {
        return Some(Ordering::Less);
    }
    if float < -TWO_POW_63 {
        return Some(Ordering::Greater);
    }
    let truncated = float.trunc();
    match int.cmp(&(truncated as i64)) {
        Ordering::Equal => (0.0f64).partial_cmp(&(float - truncated)),
        other => Some(other),
    }
}

pub fn py_eq(left: &Py, right: &Py) -> bool {
    if let (Some(a), Some(b)) = (left.any_num(), right.any_num()) {
        return num_cmp(a, b) == Some(Ordering::Equal);
    }
    match (left, right) {
        (Py::None, Py::None) => true,
        (Py::Str(a), Py::Str(b)) => a == b,
        (Py::List(a), Py::List(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| py_eq(&py(x), &py(y)))
        }
        (Py::Dict(a), Py::Dict(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, x)| b.get(key).is_some_and(|y| py_eq(&py(x), &py(y))))
        }
        _ => false,
    }
}

pub fn py_order(left: &Py, right: &Py) -> R<Option<Ordering>> {
    if let (Some(a), Some(b)) = (left.any_num(), right.any_num()) {
        return Ok(num_cmp(a, b));
    }
    match (left, right) {
        (Py::Str(a), Py::Str(b)) => Ok(Some(a.as_ref().cmp(b.as_ref()))),
        (Py::List(a), Py::List(b)) => {
            for (x, y) in a.iter().zip(b.iter()) {
                let (x, y) = (py(x), py(y));
                if !py_eq(&x, &y) {
                    return py_order(&x, &y);
                }
            }
            Ok(Some(a.len().cmp(&b.len())))
        }
        _ => Err(Exc::Type),
    }
}

pub fn py_cmp(left: &Py, right: &Py, op: CmpOp) -> R<bool> {
    let ordering = py_order(left, right)?;
    Ok(match (ordering, op) {
        (None, _) => false,
        (Some(order), CmpOp::Lt) => order == Ordering::Less,
        (Some(order), CmpOp::Le) => order != Ordering::Greater,
        (Some(order), CmpOp::Gt) => order == Ordering::Greater,
        (Some(order), CmpOp::Ge) => order != Ordering::Less,
    })
}

pub fn hkey(value: &Py) -> R<HKey> {
    match value {
        Py::None => Ok(HKey::None),
        Py::Bool(flag) => Ok(HKey::Int(i64::from(*flag))),
        Py::Int(int) => Ok(HKey::Int(*int)),
        Py::Float(float) => {
            if float.is_nan() {
                Err(Exc::Unsupported("nan_key"))
            } else if float.fract() == 0.0 && *float >= -TWO_POW_63 && *float < TWO_POW_63 {
                Ok(HKey::Int(*float as i64))
            } else {
                Ok(HKey::Float(float.to_bits()))
            }
        }
        Py::Str(text) => Ok(HKey::Str(text.to_string())),
        Py::List(_) | Py::Dict(_) => Err(Exc::Type),
    }
}

pub fn hkeys(values: &[Py]) -> R<Vec<HKey>> {
    values.iter().map(hkey).collect()
}

pub fn normalize_date<'a>(value: Py<'a>) -> Py<'a> {
    if let Py::Str(text) = &value {
        let mut bounds = text.char_indices().map(|(offset, _)| offset);
        let start = bounds.nth(10);
        let end = bounds
            .nth(8)
            .or_else(|| (text.chars().count() == 19).then_some(text.len()));
        if let (Some(start), Some(end)) = (start, end) {
            let middle = &text[start..end];
            if middle == " 00:00:00" || middle == "T00:00:00" {
                return match value {
                    Py::Str(Cow::Borrowed(borrowed)) => Py::Str(Cow::Borrowed(&borrowed[..start])),
                    _ => owned(text[..start].to_owned()),
                };
            }
        }
    }
    value
}

pub fn comparable<'a>(left: Py<'a>, right: Py<'a>) -> (Py<'a>, Py<'a>) {
    if let (Some(a), Some(b)) = (left.num(), right.num()) {
        return (Py::Float(a.to_f64()), Py::Float(b.to_f64()));
    }
    (normalize_date(left), normalize_date(right))
}

pub fn py_neg<'a>(value: &Py<'a>) -> R<Py<'a>> {
    match value {
        Py::Bool(flag) => Ok(Py::Int(-i64::from(*flag))),
        Py::Int(int) => int
            .checked_neg()
            .map(Py::Int)
            .ok_or(Exc::Unsupported("big_int")),
        Py::Float(float) => Ok(Py::Float(-float)),
        _ => Err(Exc::Type),
    }
}

pub fn py_abs<'a>(value: &Py<'a>) -> R<Py<'a>> {
    match value {
        Py::Bool(flag) => Ok(Py::Int(i64::from(*flag))),
        Py::Int(int) => int
            .checked_abs()
            .map(Py::Int)
            .ok_or(Exc::Unsupported("big_int")),
        Py::Float(float) => Ok(Py::Float(float.abs())),
        _ => Err(Exc::Type),
    }
}

pub fn py_int(value: &Py) -> R<i128> {
    match value {
        Py::Bool(flag) => Ok(i128::from(*flag)),
        Py::Int(int) => Ok(i128::from(*int)),
        Py::Float(float) => {
            if float.is_nan() {
                Err(Exc::ValueErr)
            } else if float.is_infinite() {
                Err(Exc::Overflow)
            } else {
                Ok(float.trunc() as i128)
            }
        }
        Py::Str(text) => parse_int(text),
        _ => Err(Exc::Type),
    }
}

fn parse_int(text: &str) -> R<i128> {
    let body = py_strip(text);
    if !body.is_ascii() {
        return Err(Exc::Unsupported("int_text"));
    }
    let (negative, digits) = match body.as_bytes().first() {
        Some(b'-') => (true, &body[1..]),
        Some(b'+') => (false, &body[1..]),
        _ => (false, body),
    };
    let bytes = digits.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() || !bytes[bytes.len() - 1].is_ascii_digit() {
        return Err(Exc::ValueErr);
    }
    let mut result: i128 = 0;
    let mut previous_underscore = false;
    for &byte in bytes {
        if byte == b'_' {
            if previous_underscore {
                return Err(Exc::ValueErr);
            }
            previous_underscore = true;
            continue;
        }
        if !byte.is_ascii_digit() {
            return Err(Exc::ValueErr);
        }
        previous_underscore = false;
        result = result
            .saturating_mul(10)
            .saturating_add(i128::from(byte - b'0'));
    }
    Ok(if negative { -result } else { result })
}

pub fn arith<'a>(op: &str, left: Num, right: Num) -> R<Py<'a>> {
    match (left, right) {
        (Num::I(a), Num::I(b)) => {
            let result = match op {
                "add" => a.checked_add(b),
                "sub" => a.checked_sub(b),
                _ => a.checked_mul(b),
            };
            result.map(Py::Int).ok_or(Exc::Unsupported("big_int"))
        }
        _ => {
            let (a, b) = (left.to_f64(), right.to_f64());
            Ok(Py::Float(match op {
                "add" => a + b,
                "sub" => a - b,
                _ => a * b,
            }))
        }
    }
}

pub fn true_div<'a>(left: Num, right: Num) -> R<Py<'a>> {
    if let (Num::I(a), Num::I(b)) = (left, right)
        && (a.unsigned_abs() > TWO_POW_53 as u64 || b.unsigned_abs() > TWO_POW_53 as u64)
    {
        return Err(Exc::Unsupported("big_int_division"));
    }
    Ok(Py::Float(left.to_f64() / right.to_f64()))
}

pub fn py_sum(values: &[f64]) -> f64 {
    let Some((first, rest)) = values.split_first() else {
        return 0.0;
    };
    let mut total = 0.0 + first;
    let mut compensation = 0.0;
    for &item in rest {
        let next = total + item;
        if total.abs() >= item.abs() {
            compensation += (total - next) + item;
        } else {
            compensation += (item - next) + total;
        }
        total = next;
    }
    if compensation != 0.0 && compensation.is_finite() {
        total += compensation;
    }
    total
}

pub fn py_median(values: &[f64]) -> R<f64> {
    if values.iter().any(|value| value.is_nan()) {
        return Err(Exc::Unsupported("nan_median"));
    }
    let mut data = values.to_vec();
    data.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let count = data.len();
    if count % 2 == 1 {
        Ok(data[count / 2])
    } else {
        Ok((data[count / 2 - 1] + data[count / 2]) / 2.0)
    }
}

pub fn py_extreme(values: &[f64], minimum: bool) -> f64 {
    let mut current = values[0];
    for &item in &values[1..] {
        if (minimum && item < current) || (!minimum && item > current) {
            current = item;
        }
    }
    current
}
