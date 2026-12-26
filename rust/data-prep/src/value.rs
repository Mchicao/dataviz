use crate::limits::{MAX_DECIMAL_PRECISION, MAX_NAME_CHARS};
use crate::request::PhysicalType;
use serde::Serialize;
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnType {
    pub physical: PhysicalType,
    pub nullable: bool,
    pub precision: Option<u8>,
    pub scale: Option<u8>,
}

impl ColumnType {
    pub const STRING: Self = Self {
        physical: PhysicalType::String,
        nullable: true,
        precision: None,
        scale: None,
    };

    pub fn same_domain(&self, other: &Self) -> bool {
        self.physical == other.physical
            && self.precision == other.precision
            && self.scale == other.scale
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self.physical, PhysicalType::Int64 | PhysicalType::Decimal)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SuggestedType {
    pub physical_type: PhysicalType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u8>,
}

impl SuggestedType {
    pub fn of(ty: &ColumnType) -> Self {
        Self {
            physical_type: ty.physical,
            precision: ty.precision,
            scale: ty.scale,
        }
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && !name.chars().any(char::is_control)
}

pub fn canonicalize(text: &str, ty: &ColumnType) -> Option<String> {
    match ty.physical {
        PhysicalType::String => Some(text.to_owned()),
        PhysicalType::Int64 => parse_int64(text).map(|value| value.to_string()),
        PhysicalType::Decimal => canonical_decimal(text, ty.precision?, ty.scale?),
        PhysicalType::Date => parse_date(text).map(str::to_owned),
        PhysicalType::Boolean => parse_boolean(text).map(|value| value.to_string()),
    }
}

pub fn parse_int64(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

pub fn parse_boolean(text: &str) -> Option<bool> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn digits_value(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0_u32, |acc, &byte| acc * 10 + u32::from(byte - b'0')),
    )
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

pub fn parse_date(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits_value(&bytes[0..4])?;
    let month = digits_value(&bytes[5..7])?;
    let day = digits_value(&bytes[8..10])?;
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalParts<'a> {
    pub negative: bool,
    pub integer: &'a str,
    pub fraction: &'a str,
}

pub fn parse_decimal_parts(text: &str) -> Option<DecimalParts<'_>> {
    let trimmed = text.trim();
    let (negative, body) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let (integer, fraction) = body.split_once('.').unwrap_or((body, ""));
    if (integer.is_empty() && fraction.is_empty())
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let integer = integer.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    Some(DecimalParts {
        negative: negative && !(integer.is_empty() && fraction.is_empty()),
        integer,
        fraction,
    })
}

pub fn canonical_decimal(text: &str, precision: u8, scale: u8) -> Option<String> {
    let parts = parse_decimal_parts(text)?;
    let precision = usize::from(precision);
    let scale = usize::from(scale);
    if scale > precision || parts.fraction.len() > scale || parts.integer.len() > precision - scale
    {
        return None;
    }
    let mut out = String::with_capacity(parts.integer.len() + scale + 3);
    if parts.negative {
        out.push('-');
    }
    out.push_str(if parts.integer.is_empty() {
        "0"
    } else {
        parts.integer
    });
    if scale > 0 {
        out.push('.');
        out.push_str(parts.fraction);
        out.extend(std::iter::repeat_n('0', scale - parts.fraction.len()));
    }
    Some(out)
}

fn compare_magnitude(left: &DecimalParts<'_>, right: &DecimalParts<'_>) -> Ordering {
    left.integer
        .len()
        .cmp(&right.integer.len())
        .then_with(|| left.integer.cmp(right.integer))
        .then_with(|| left.fraction.cmp(right.fraction))
}

pub fn compare_decimal(left: &DecimalParts<'_>, right: &DecimalParts<'_>) -> Ordering {
    match (left.negative, right.negative) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => compare_magnitude(left, right),
        (true, true) => compare_magnitude(right, left),
    }
}

#[derive(Debug, Clone, Copy)]
pub enum TypedValue<'a> {
    Text(&'a str),
    Int(i64),
    Decimal(DecimalParts<'a>),
    Bool(bool),
}

pub fn typed_value(text: &str, physical: PhysicalType) -> Option<TypedValue<'_>> {
    match physical {
        PhysicalType::String => Some(TypedValue::Text(text)),
        PhysicalType::Date => parse_date(text).map(TypedValue::Text),
        PhysicalType::Int64 => parse_int64(text).map(TypedValue::Int),
        PhysicalType::Decimal => parse_decimal_parts(text).map(TypedValue::Decimal),
        PhysicalType::Boolean => parse_boolean(text).map(TypedValue::Bool),
    }
}

pub fn compare_typed(left: &TypedValue<'_>, right: &TypedValue<'_>) -> Ordering {
    match (left, right) {
        (TypedValue::Text(left), TypedValue::Text(right)) => left.cmp(right),
        (TypedValue::Int(left), TypedValue::Int(right)) => left.cmp(right),
        (TypedValue::Decimal(left), TypedValue::Decimal(right)) => compare_decimal(left, right),
        (TypedValue::Bool(left), TypedValue::Bool(right)) => left.cmp(right),
        _ => Ordering::Equal,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decimal {
    negative: bool,
    magnitude: u128,
    scale: u32,
}

fn pow10(exponent: u32) -> Option<u128> {
    10_u128.checked_pow(exponent)
}

fn round_div(numerator: u128, denominator: u128) -> u128 {
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    if remainder >= denominator - remainder {
        quotient + 1
    } else {
        quotient
    }
}

impl Decimal {
    pub fn parse(text: &str) -> Option<Self> {
        let parts = parse_decimal_parts(text)?;
        let mut magnitude: u128 = 0;
        for byte in parts.integer.bytes().chain(parts.fraction.bytes()) {
            magnitude = magnitude
                .checked_mul(10)?
                .checked_add(u128::from(byte - b'0'))?;
        }
        Some(Self {
            negative: parts.negative,
            magnitude,
            scale: u32::try_from(parts.fraction.len()).ok()?,
        })
    }

    fn rescaled(self, scale: u32) -> Option<u128> {
        self.magnitude
            .checked_mul(pow10(scale.checked_sub(self.scale)?)?)
    }

    pub fn negate(self) -> Self {
        Self {
            negative: !self.negative,
            ..self
        }
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        let scale = self.scale.max(other.scale);
        let left = self.rescaled(scale)?;
        let right = other.rescaled(scale)?;
        if self.negative == other.negative {
            return Some(Self {
                negative: self.negative,
                magnitude: left.checked_add(right)?,
                scale,
            });
        }
        if left >= right {
            Some(Self {
                negative: self.negative,
                magnitude: left - right,
                scale,
            })
        } else {
            Some(Self {
                negative: other.negative,
                magnitude: right - left,
                scale,
            })
        }
    }

    pub fn checked_mul(self, other: Self) -> Option<Self> {
        Some(Self {
            negative: self.negative != other.negative,
            magnitude: self.magnitude.checked_mul(other.magnitude)?,
            scale: self.scale.checked_add(other.scale)?,
        })
    }

    pub fn checked_div(self, other: Self, scale: u32) -> Option<Option<Self>> {
        if other.magnitude == 0 {
            return Some(None);
        }
        let common = self.scale.max(other.scale);
        let numerator = self.rescaled(common)?.checked_mul(pow10(scale)?)?;
        let denominator = other.rescaled(common)?;
        Some(Some(Self {
            negative: self.negative != other.negative,
            magnitude: round_div(numerator, denominator),
            scale,
        }))
    }

    pub fn with_scale(self, scale: u32) -> Option<Self> {
        if scale >= self.scale {
            return Some(Self {
                magnitude: self.rescaled(scale)?,
                scale,
                ..self
            });
        }
        let divisor = pow10(self.scale - scale)?;
        Some(Self {
            magnitude: round_div(self.magnitude, divisor),
            scale,
            ..self
        })
    }

    pub fn format(self, precision: u8) -> Option<String> {
        let digits = self.magnitude.to_string();
        let scale = usize::try_from(self.scale).ok()?;
        if digits.len().max(scale) > usize::from(precision) {
            return None;
        }
        let mut out = String::with_capacity(digits.len() + scale + 3);
        if self.negative && self.magnitude != 0 {
            out.push('-');
        }
        if scale == 0 {
            out.push_str(&digits);
        } else if digits.len() > scale {
            let (integer, fraction) = digits.split_at(digits.len() - scale);
            out.push_str(integer);
            out.push('.');
            out.push_str(fraction);
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', scale - digits.len()));
            out.push_str(&digits);
        }
        Some(out)
    }
}

fn plain_decimal_shape(text: &str) -> Option<(usize, usize)> {
    let body = text.strip_prefix('-').unwrap_or(text);
    let (integer, fraction) = match body.split_once('.') {
        Some((integer, fraction)) if !fraction.is_empty() => (integer, fraction),
        Some(_) => return None,
        None => (body, ""),
    };
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (integer.len() > 1 && integer.starts_with('0'))
    {
        return None;
    }
    let integer_digits = if integer == "0" { 0 } else { integer.len() };
    Some((integer_digits, fraction.len()))
}

pub fn infer_type<'a>(values: impl Iterator<Item = &'a str>) -> SuggestedType {
    let mut seen = false;
    let mut boolean = true;
    let mut int64 = true;
    let mut date = true;
    let mut decimal = true;
    let mut integer_digits = 0_usize;
    let mut scale = 0_usize;
    for value in values {
        seen = true;
        let trimmed = value.trim();
        boolean &= parse_boolean(trimmed).is_some();
        int64 &= parse_int64(trimmed).is_some_and(|parsed| parsed.to_string() == trimmed);
        date &= parse_date(trimmed).is_some();
        if decimal {
            match plain_decimal_shape(trimmed) {
                Some((digits, fraction)) => {
                    integer_digits = integer_digits.max(digits);
                    scale = scale.max(fraction);
                }
                None => decimal = false,
            }
        }
        if !(boolean || int64 || date || decimal) {
            break;
        }
    }
    let simple = |physical_type| SuggestedType {
        physical_type,
        precision: None,
        scale: None,
    };
    if !seen {
        return simple(PhysicalType::String);
    }
    if boolean {
        return simple(PhysicalType::Boolean);
    }
    if int64 {
        return simple(PhysicalType::Int64);
    }
    if date {
        return simple(PhysicalType::Date);
    }
    let precision = integer_digits.saturating_add(scale).max(1);
    match (u8::try_from(precision), u8::try_from(scale)) {
        (Ok(precision), Ok(scale)) if decimal && precision <= MAX_DECIMAL_PRECISION => {
            SuggestedType {
                physical_type: PhysicalType::Decimal,
                precision: Some(precision),
                scale: Some(scale),
            }
        }
        _ => simple(PhysicalType::String),
    }
}
