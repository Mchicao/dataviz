mod casefold;
mod printable;
mod tables;
mod unicode;
mod unicode_tables;

pub use casefold::casefold;
pub use unicode::{py_isalpha, py_islower, py_isnumeric, py_isupper, py_lower, py_upper};

use serde_json::{Number, Value};
use tables::{ALNUM, DECIMAL, DIGIT};

fn find_range(table: &[u32], width: usize, code: u32) -> Option<usize> {
    let (mut low, mut high) = (0usize, table.len() / width);
    while low < high {
        let middle = (low + high) / 2;
        let start = table[middle * width];
        let end = table[middle * width + 1];
        if code < start {
            high = middle;
        } else if code > end {
            low = middle + 1;
        } else {
            return Some(middle * width);
        }
    }
    None
}

pub fn is_printable(c: char) -> bool {
    let code = c as u32;
    let index = printable::NON_PRINTABLE.partition_point(|&(_, end)| end < code);
    printable::NON_PRINTABLE
        .get(index)
        .is_none_or(|&(start, _)| code < start)
}

pub fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r' | '\u{1c}'..=' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

pub fn is_alnum(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric()
    } else {
        find_range(ALNUM, 2, u32::from(c)).is_some()
    }
}

pub use is_alnum as py_isalnum;

pub fn is_digit(c: char) -> bool {
    find_range(DIGIT, 2, u32::from(c)).is_some()
}

fn decimal(c: char) -> Option<u32> {
    let code = u32::from(c);
    find_range(DECIMAL, 3, code).map(|index| DECIMAL[index + 2] + code - DECIMAL[index])
}

pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn split_whitespace(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|part| !part.is_empty())
}

pub fn strip_brackets(text: &str) -> &str {
    text.trim_matches(['[', ']'])
}

pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        let sep_len = match ch {
            '\r' => {
                if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                    2
                } else {
                    1
                }
            }
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{0085}' | '\u{2028}'
            | '\u{2029}' => ch.len_utf8(),
            _ => 0,
        };
        if sep_len > 0 {
            lines.push(&text[start..idx]);
            start = idx + sep_len;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn number_text(number: &Number) -> String {
    if number.is_f64() {
        float_repr(number.as_f64().unwrap_or(f64::NAN))
    } else {
        number.to_string()
    }
}

pub fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("None".to_owned()),
        Value::Bool(true) => Some("True".to_owned()),
        Value::Bool(false) => Some("False".to_owned()),
        Value::Number(number) => Some(number_text(number)),
        Value::String(text) => Some(text.clone()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn even_shortest_tie(value: f64, digits: &str, exponent: i32) -> Option<(String, i32)> {
    if !matches!(
        digits.as_bytes().last(),
        Some(b'1' | b'3' | b'5' | b'7' | b'9')
    ) {
        return None;
    }
    let decimal_power = exponent - digits.len() as i32 + 1;
    if decimal_power >= 0 {
        return None;
    }

    let bits = value.to_bits();
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let significand = (bits & ((1 << 52) - 1)) | (u64::from(raw_exponent != 0) << 52);
    let trailing_zeroes = significand.trailing_zeros();
    let binary_power = raw_exponent.max(1) - 1075 + trailing_zeroes as i32;
    if binary_power != decimal_power - 1 {
        return None;
    }

    let odd_significand = significand >> trailing_zeroes;
    let midpoint = odd_significand.checked_mul(5_u64.checked_pow(decimal_power.unsigned_abs())?)?;
    let twice_coefficient = 2 * digits.parse::<u64>().ok()?;
    if midpoint.abs_diff(twice_coefficient) != 1 {
        return None;
    }
    let even_coefficient = midpoint.div_ceil(2) & !1;
    if format!("{even_coefficient}e{decimal_power}")
        .parse::<f64>()
        .ok()?
        != value
    {
        return None;
    }

    let even_digits = even_coefficient.to_string();
    let exponent = decimal_power + even_digits.len() as i32 - 1;
    Some((even_digits.trim_end_matches('0').to_owned(), exponent))
}

pub fn float_repr(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            "nan"
        } else if value.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        }
        .to_owned();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_owned();
    }
    let magnitude = value.abs();
    let scientific = format!("{magnitude:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let (digits, exponent) =
        even_shortest_tie(magnitude, &digits, exponent).unwrap_or((digits, exponent));
    let sign = if value < 0.0 { "-" } else { "" };
    let body = if (-4..16).contains(&exponent) {
        if exponent >= 0 {
            let split = exponent.unsigned_abs() as usize + 1;
            if digits.len() <= split {
                format!("{digits}{}.0", "0".repeat(split - digits.len()))
            } else {
                format!("{}.{}", &digits[..split], &digits[split..])
            }
        } else {
            let zeros = exponent.unsigned_abs() as usize - 1;
            format!("0.{}{digits}", "0".repeat(zeros))
        }
    } else {
        let (head, tail) = digits.split_at(1);
        let fraction = if tail.is_empty() {
            String::new()
        } else {
            format!(".{tail}")
        };
        let marker = if exponent < 0 { '-' } else { '+' };
        format!("{head}{fraction}e{marker}{:02}", exponent.unsigned_abs())
    };
    format!("{sign}{body}")
}

pub fn parse_float(raw: &str) -> Option<f64> {
    let mut ascii = String::with_capacity(raw.len());
    for c in raw.chars() {
        if u32::from(c) < 127 {
            ascii.push(c);
        } else if is_space(c) {
            ascii.push(' ');
        } else {
            ascii.push(char::from_digit(decimal(c)?, 10)?);
        }
    }
    let trimmed = ascii.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut previous = '\0';
    for c in trimmed.chars() {
        if c == '_' {
            if !previous.is_ascii_digit() {
                return None;
            }
        } else {
            if previous == '_' && !c.is_ascii_digit() {
                return None;
            }
            cleaned.push(c);
        }
        previous = c;
    }
    if previous == '_' {
        return None;
    }
    cleaned.parse::<f64>().ok()
}
