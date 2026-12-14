use crate::json::JVal;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;

pub const PROTOCOL: &str = "dataviz.dax_table_result_comparator.v1";
pub const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 32;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_STRING: usize = 4 * 1024 * 1024;
pub const MAX_ITEMS: usize = 262_144;
pub const MAX_INT_DIGITS: usize = 4_300;
pub const WORK_BUDGET: u64 = 20_000_000;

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

pub use dataviz_pycompat::float_repr as python_repr_f64;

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

pub fn python_repr_str_list(items: &[String]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&python_repr_str(item));
    }
    out.push(']');
    out
}

#[derive(Clone, Debug)]
pub enum PyScalar {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
}

impl PyScalar {
    pub fn from_jval(val: &JVal) -> Res<Self> {
        match val {
            JVal::Null => Ok(Self::Null),
            JVal::Bool(b) => Ok(Self::Bool(*b)),
            JVal::Int(s) => Ok(Self::Int(s.clone())),
            JVal::Float(f) => Ok(Self::Float(*f)),
            JVal::Str(s) => Ok(Self::Str(s.clone())),
            JVal::Array(_) | JVal::Object(_) => reject("unhashable_group_key"),
        }
    }

    pub fn to_jval(&self) -> JVal {
        match self {
            Self::Null => JVal::Null,
            Self::Bool(b) => JVal::Bool(*b),
            Self::Int(s) => JVal::Int(s.clone()),
            Self::Float(f) => JVal::Float(*f),
            Self::Str(s) => JVal::Str(s.clone()),
        }
    }

    pub fn type_tag(&self) -> u8 {
        match self {
            Self::Null => 0,
            Self::Bool(_) => 1,
            Self::Int(_) => 2,
            Self::Float(_) => 3,
            Self::Str(_) => 4,
        }
    }

    pub fn py_repr(&self) -> String {
        match self {
            Self::Null => "None".to_owned(),
            Self::Bool(true) => "True".to_owned(),
            Self::Bool(false) => "False".to_owned(),
            Self::Int(s) => s.clone(),
            Self::Float(f) => python_repr_f64(*f),
            Self::Str(s) => python_repr_str(s),
        }
    }

    pub fn py_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Bool(a), Self::Int(b)) | (Self::Int(b), Self::Bool(a)) => {
                b == if *a { "1" } else { "0" }
            }
            (Self::Bool(a), Self::Float(b)) | (Self::Float(b), Self::Bool(a)) => {
                *b == if *a { 1.0 } else { 0.0 }
            }
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Int(a), Self::Float(b)) | (Self::Float(b), Self::Int(a)) => {
                b.is_finite() && b.fract() == 0.0 && a == &exact_int_string_of_f64(*b)
            }
            _ => false,
        }
    }
}

pub fn python_repr_scalar_list(items: &[PyScalar]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&item.py_repr());
    }
    out.push(']');
    out
}

pub fn exact_int_string_of_f64(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let bits = value.to_bits();
    let neg = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & ((1u64 << 52) - 1);
    let mantissa = (1u64 << 52) | frac_bits;
    let shift = exp_bits - 1023 - 52;
    if shift < 0 {
        let val = mantissa >> ((-shift) as u32);
        return if neg {
            format!("-{val}")
        } else {
            val.to_string()
        };
    }
    if shift <= 75 {
        let val = (mantissa as u128) << (shift as u32);
        return if neg {
            format!("-{val}")
        } else {
            val.to_string()
        };
    }
    let mut limbs = vec![mantissa % 1_000_000_000, mantissa / 1_000_000_000];
    let mut rem = shift as u32;
    while rem > 0 {
        let step = rem.min(30);
        let factor = 1u64 << step;
        let mut carry = 0u64;
        for limb in &mut limbs {
            let prod = (*limb as u128) * (factor as u128) + (carry as u128);
            *limb = (prod % 1_000_000_000) as u64;
            carry = (prod / 1_000_000_000) as u64;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
        rem -= step;
    }
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if let Some(&last) = limbs.last() {
        out.push_str(&last.to_string());
    }
    for &limb in limbs.iter().rev().skip(1) {
        let _ = write!(out, "{limb:09}");
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonicalNum {
    Int(String),
    FloatBits(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PyKey {
    Null,
    Num(CanonicalNum),
    Str(String),
}

impl PyKey {
    pub fn from_scalar(scalar: &PyScalar) -> Self {
        match scalar {
            PyScalar::Null => Self::Null,
            PyScalar::Bool(false) => Self::Num(CanonicalNum::Int("0".to_owned())),
            PyScalar::Bool(true) => Self::Num(CanonicalNum::Int("1".to_owned())),
            PyScalar::Int(s) => Self::Num(CanonicalNum::Int(s.clone())),
            PyScalar::Float(f) => {
                if *f == 0.0 {
                    Self::Num(CanonicalNum::Int("0".to_owned()))
                } else if f.fract() == 0.0 {
                    Self::Num(CanonicalNum::Int(exact_int_string_of_f64(*f)))
                } else {
                    Self::Num(CanonicalNum::FloatBits(f.to_bits()))
                }
            }
            PyScalar::Str(s) => Self::Str(s.clone()),
        }
    }
}

pub fn make_py_key_vec(scalars: &[PyScalar]) -> Vec<PyKey> {
    scalars.iter().map(PyKey::from_scalar).collect()
}

pub struct PyDict<V> {
    pub entries: Vec<(Vec<PyScalar>, Vec<PyKey>, V)>,
    pub index: HashMap<Vec<PyKey>, usize>,
}

impl<V> PyDict<V> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn contains_key(&self, key: &[PyScalar]) -> bool {
        let canon = make_py_key_vec(key);
        self.index.contains_key(&canon)
    }

    pub fn contains_canon(&self, canon: &[PyKey]) -> bool {
        self.index.contains_key(canon)
    }

    pub fn get_by_canon(&self, canon: &[PyKey]) -> Option<&(Vec<PyScalar>, Vec<PyKey>, V)> {
        self.index.get(canon).map(|&idx| &self.entries[idx])
    }

    pub fn insert_or_update(&mut self, key: Vec<PyScalar>, value: V) -> bool {
        let canon = make_py_key_vec(&key);
        if let Some(&idx) = self.index.get(&canon) {
            self.entries[idx].2 = value;
            true
        } else {
            let idx = self.entries.len();
            self.index.insert(canon.clone(), idx);
            self.entries.push((key, canon, value));
            false
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonDecimal {
    Zero,
    NonZero { neg: bool, digits: String, exp: i64 },
}

pub fn parse_canon_decimal(raw: &str) -> Res<Option<CanonDecimal>> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut pos = 0usize;
    let mut neg = false;
    if bytes[pos] == b'-' {
        neg = true;
        pos += 1;
    } else if bytes[pos] == b'+' {
        pos += 1;
    }
    let int_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let int_digits = &bytes[int_start..pos];
    let mut frac_digits: &[u8] = &[];
    if pos < bytes.len() && bytes[pos] == b'.' {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        frac_digits = &bytes[frac_start..pos];
    }
    if int_digits.is_empty() && frac_digits.is_empty() {
        return Ok(None);
    }
    let mut exp_part: i64 = 0;
    if pos < bytes.len() && (bytes[pos] == b'e' || bytes[pos] == b'E') {
        pos += 1;
        let mut exp_neg = false;
        if pos < bytes.len() && (bytes[pos] == b'-' || bytes[pos] == b'+') {
            exp_neg = bytes[pos] == b'-';
            pos += 1;
        }
        let exp_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if exp_start == pos {
            return Ok(None);
        }
        let exp_str =
            std::str::from_utf8(&bytes[exp_start..pos]).map_err(|_| Fail::Reject("bad_decimal"))?;
        let Ok(parsed) = exp_str.parse::<i64>() else {
            return reject("decimal_overflow");
        };
        exp_part = if exp_neg { -parsed } else { parsed };
    }
    if pos != bytes.len() {
        return Ok(None);
    }
    let mut digits = Vec::with_capacity(int_digits.len() + frac_digits.len());
    let mut seen_nonzero = false;
    for &b in int_digits.iter().chain(frac_digits.iter()) {
        if b != b'0' {
            seen_nonzero = true;
        }
        if seen_nonzero {
            digits.push(b);
        }
    }
    if digits.is_empty() {
        return Ok(Some(CanonDecimal::Zero));
    }
    let mut exp = exp_part
        .checked_sub(frac_digits.len() as i64)
        .ok_or(Fail::Reject("decimal_overflow"))?;
    if digits.len() > 28 {
        let dropped = digits.len() - 28;
        let round_digit = digits[28];
        let rest_nonzero = digits[29..].iter().any(|&b| b != b'0');
        let round_up = round_digit > b'5'
            || (round_digit == b'5' && (rest_nonzero || (digits[27] - b'0') % 2 == 1));
        digits.truncate(28);
        exp = exp
            .checked_add(dropped as i64)
            .ok_or(Fail::Reject("decimal_overflow"))?;
        if round_up {
            let mut carry = true;
            for b in digits.iter_mut().rev() {
                if *b == b'9' {
                    *b = b'0';
                } else {
                    *b += 1;
                    carry = false;
                    break;
                }
            }
            if carry {
                digits.clear();
                digits.push(b'1');
                exp = exp
                    .checked_add(28)
                    .ok_or(Fail::Reject("decimal_overflow"))?;
            }
        }
    }
    while digits.last() == Some(&b'0') {
        digits.pop();
        exp = exp.checked_add(1).ok_or(Fail::Reject("decimal_overflow"))?;
    }
    let adjusted_exp = exp
        .checked_add(digits.len() as i64 - 1)
        .ok_or(Fail::Reject("decimal_overflow"))?;
    if adjusted_exp > 999_999 {
        return reject("decimal_overflow");
    }
    let digits_str = String::from_utf8(digits).map_err(|_| Fail::Reject("bad_decimal"))?;
    Ok(Some(CanonDecimal::NonZero {
        neg,
        digits: digits_str,
        exp,
    }))
}

pub fn py_jval_eq(a: &JVal, b: &JVal) -> bool {
    match (a, b) {
        (JVal::Null, JVal::Null) => true,
        (JVal::Str(x), JVal::Str(y)) => x == y,
        (
            JVal::Bool(_) | JVal::Int(_) | JVal::Float(_),
            JVal::Bool(_) | JVal::Int(_) | JVal::Float(_),
        ) => {
            let Ok(sa) = PyScalar::from_jval(a) else {
                return false;
            };
            let Ok(sb) = PyScalar::from_jval(b) else {
                return false;
            };
            sa.py_eq(&sb)
        }
        (JVal::Array(xs), JVal::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| py_jval_eq(x, y))
        }
        (JVal::Object(xs), JVal::Object(ys)) => {
            if xs.len() != ys.len() {
                return false;
            }
            xs.iter().all(|(k, vx)| {
                ys.iter()
                    .find(|(ky, _)| ky == k)
                    .is_some_and(|(_, vy)| py_jval_eq(vx, vy))
            })
        }
        _ => false,
    }
}

pub struct Request {
    pub visual_id: String,
    pub measure: String,
    pub visual: JVal,
    pub expected_result: HashMap<String, JVal>,
    pub actual_rows: Vec<JVal>,
    pub relative_tolerance: f64,
    pub absolute_tolerance: f64,
    pub blank_false_group_fields: HashSet<String>,
    pub blank_empty_string_group_fields: HashSet<String>,
    pub case_surrogate_group_fields: HashMap<String, String>,
}

fn require_string_field<'a>(pairs: &'a [(String, JVal)], name: &str) -> Res<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.as_str())
        .ok_or(Fail::Reject("invalid_request_field"))
}

fn require_tolerance(pairs: &[(String, JVal)], name: &str) -> Res<f64> {
    let val = pairs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
        .ok_or(Fail::Reject("invalid_tolerance"))?;
    let num = match val {
        JVal::Float(f) => *f,
        JVal::Int(s) => s.parse::<f64>().unwrap_or(f64::INFINITY),
        _ => return reject("invalid_tolerance"),
    };
    if !num.is_finite() || num < 0.0 {
        return reject("invalid_tolerance");
    }
    Ok(num)
}

fn parse_string_set(pairs: &[(String, JVal)], name: &str, work: &mut Work) -> Res<HashSet<String>> {
    let arr = pairs
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.as_array())
        .ok_or(Fail::Reject("invalid_field_set"))?;
    let mut set = HashSet::with_capacity(arr.len());
    for item in arr {
        work.tick()?;
        let s = item.as_str().ok_or(Fail::Reject("invalid_field_set"))?;
        set.insert(s.to_owned());
    }
    Ok(set)
}

pub fn parse_request(root: JVal, protocol: &str, work: &mut Work) -> Res<Request> {
    let JVal::Object(pairs) = root else {
        return reject("request_must_be_object");
    };
    let req_protocol = pairs
        .iter()
        .find(|(k, _)| k == "protocol")
        .and_then(|(_, v)| v.as_str())
        .ok_or(Fail::Reject("protocol_mismatch"))?;
    if req_protocol != protocol {
        return reject("protocol_mismatch");
    }
    let expected_keys = [
        "protocol",
        "visual_id",
        "measure",
        "visual",
        "expected_result",
        "actual_rows",
        "relative_tolerance",
        "absolute_tolerance",
        "blank_false_group_fields",
        "blank_empty_string_group_fields",
        "case_surrogate_group_fields",
    ];
    if pairs.len() != expected_keys.len()
        || !expected_keys
            .iter()
            .all(|k| pairs.iter().any(|(pk, _)| pk == k))
    {
        return reject("invalid_request_schema");
    }
    let visual_id = require_string_field(&pairs, "visual_id")?.to_owned();
    let measure = require_string_field(&pairs, "measure")?.to_owned();
    let relative_tolerance = require_tolerance(&pairs, "relative_tolerance")?;
    let absolute_tolerance = require_tolerance(&pairs, "absolute_tolerance")?;
    let blank_false_group_fields = parse_string_set(&pairs, "blank_false_group_fields", work)?;
    let blank_empty_string_group_fields =
        parse_string_set(&pairs, "blank_empty_string_group_fields", work)?;

    let surrogates_val = pairs
        .iter()
        .find(|(k, _)| k == "case_surrogate_group_fields")
        .and_then(|(_, v)| v.as_object())
        .ok_or(Fail::Reject("invalid_case_surrogates"))?;
    let mut case_surrogate_group_fields = HashMap::with_capacity(surrogates_val.len());
    for (k, v) in surrogates_val {
        work.tick()?;
        let sv = v.as_str().ok_or(Fail::Reject("invalid_case_surrogates"))?;
        case_surrogate_group_fields.insert(k.clone(), sv.to_owned());
    }

    let mut visual_opt = None;
    let mut expected_opt = None;
    let mut actual_opt = None;
    for (k, v) in pairs {
        match k.as_str() {
            "visual" => visual_opt = Some(v),
            "expected_result" => expected_opt = Some(v),
            "actual_rows" => actual_opt = Some(v),
            _ => {}
        }
    }
    let visual = visual_opt.ok_or(Fail::Reject("invalid_visual"))?;
    if !matches!(visual, JVal::Object(_)) {
        return reject("invalid_visual");
    }
    let JVal::Object(expected_pairs) =
        expected_opt.ok_or(Fail::Reject("invalid_expected_result"))?
    else {
        return reject("invalid_expected_result");
    };
    let mut expected_result = HashMap::with_capacity(expected_pairs.len());
    for (k, v) in expected_pairs {
        work.tick()?;
        expected_result.insert(k, v);
    }
    let JVal::Array(actual_rows) = actual_opt.ok_or(Fail::Reject("invalid_actual_rows"))? else {
        return reject("invalid_actual_rows");
    };
    for row in &actual_rows {
        work.tick()?;
        if !matches!(row, JVal::Object(_)) {
            return reject("invalid_actual_rows");
        }
    }

    Ok(Request {
        visual_id,
        measure,
        visual,
        expected_result,
        actual_rows,
        relative_tolerance,
        absolute_tolerance,
        blank_false_group_fields,
        blank_empty_string_group_fields,
        case_surrogate_group_fields,
    })
}
