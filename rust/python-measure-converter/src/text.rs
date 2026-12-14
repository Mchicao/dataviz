use crate::tables;
pub use dataviz_pycompat::is_space;

fn in_ranges(ranges: &[(u32, u32)], c: char) -> bool {
    let code = c as u32;
    ranges
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn lookup(table: &'static [(u32, &'static str)], c: char) -> Option<&'static str> {
    table
        .binary_search_by_key(&(c as u32), |&(code, _)| code)
        .ok()
        .map(|index| table[index].1)
}

pub fn is_word(c: char) -> bool {
    in_ranges(tables::WORD, c)
}

pub fn is_decimal(c: char) -> bool {
    in_ranges(tables::DECIMAL, c)
}

pub fn decimal_value(c: char) -> Option<u32> {
    if !is_decimal(c) {
        return None;
    }
    let code = c as u32;
    let index = tables::DECIMAL_ZEROS.partition_point(|&zero| zero <= code);
    index
        .checked_sub(1)
        .map(|position| code - tables::DECIMAL_ZEROS[position])
}

pub fn case_variants(c: char) -> &'static [char] {
    let lower = c.to_ascii_lowercase();
    tables::CASE_VARIANTS
        .iter()
        .find(|(letter, _)| *letter == lower)
        .map_or(&[], |(_, variants)| variants)
}

pub fn ci_eq(pattern: char, c: char) -> bool {
    if pattern.is_ascii_alphabetic() {
        c.eq_ignore_ascii_case(&pattern) || case_variants(pattern).contains(&c)
    } else {
        c == pattern
    }
}

pub fn upper_equals(text: &[char], target: &str) -> bool {
    let mut upper = String::with_capacity(text.len());
    for &c in text {
        if c.is_ascii() {
            upper.push(c.to_ascii_uppercase());
        } else if let Some(mapped) = lookup(tables::UPPER_ASCII, c) {
            upper.push_str(mapped);
        } else {
            return false;
        }
        if upper.len() > target.len() {
            return false;
        }
    }
    upper == target
}

pub fn keyword_upper(text: &[char]) -> String {
    text.iter()
        .map(|&c| {
            if c.is_ascii() {
                c.to_ascii_uppercase().to_string()
            } else {
                lookup(tables::VARIANT_UPPER, c).map_or_else(|| c.to_string(), str::to_owned)
            }
        })
        .collect()
}

pub fn keyword_lower(text: &[char]) -> String {
    text.iter()
        .map(|&c| {
            if c.is_ascii() {
                c.to_ascii_lowercase().to_string()
            } else {
                lookup(tables::VARIANT_LOWER, c).map_or_else(|| c.to_string(), str::to_owned)
            }
        })
        .collect()
}

pub fn strip(text: &[char]) -> &[char] {
    let start = text
        .iter()
        .position(|&c| !is_space(c))
        .unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|&c| !is_space(c))
        .map_or(start, |i| i + 1);
    &text[start..end.max(start)]
}

pub fn strip_chars<'a>(text: &'a [char], set: &[char]) -> &'a [char] {
    let start = text
        .iter()
        .position(|c| !set.contains(c))
        .unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|c| !set.contains(c))
        .map_or(start, |i| i + 1);
    &text[start..end.max(start)]
}

pub fn strip_comments(text: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if text[index] == '/' && text.get(index + 1) == Some(&'/') {
            while index < text.len() && text[index] != '\r' && text[index] != '\n' {
                index += 1;
            }
        } else {
            out.push(text[index]);
            index += 1;
        }
    }
    out
}

pub fn slice(text: &[char], start: i64, end: Option<i64>) -> &[char] {
    let length = text.len() as i64;
    let clamp = |value: i64| -> usize {
        let adjusted = if value < 0 { value + length } else { value };
        adjusted.clamp(0, length) as usize
    };
    let begin = clamp(start);
    let finish = end.map_or(text.len(), clamp);
    if begin >= finish {
        &text[0..0]
    } else {
        &text[begin..finish]
    }
}

pub fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

pub fn string(text: &[char]) -> String {
    text.iter().collect()
}

fn is_printable(c: char) -> bool {
    !in_ranges(tables::NON_PRINTABLE, c)
}

pub fn repr(text: &[char]) -> String {
    let quote = if text.contains(&'\'') && !text.contains(&'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for &c in text {
        let code = c as u32;
        if c == quote || c == '\\' {
            out.push('\\');
            out.push(c);
        } else if c == '\t' {
            out.push_str("\\t");
        } else if c == '\n' {
            out.push_str("\\n");
        } else if c == '\r' {
            out.push_str("\\r");
        } else if code < 0x20 || code == 0x7f {
            out.push_str(&format!("\\x{code:02x}"));
        } else if code < 0x7f || is_printable(c) {
            out.push(c);
        } else if code <= 0xff {
            out.push_str(&format!("\\x{code:02x}"));
        } else if code <= 0xffff {
            out.push_str(&format!("\\u{code:04x}"));
        } else {
            out.push_str(&format!("\\U{code:08x}"));
        }
    }
    out.push(quote);
    out
}

pub fn repr_str(text: &str) -> String {
    repr(&chars(text))
}

pub fn ascii_digits(text: &[char]) -> Option<String> {
    text.iter()
        .map(|&c| match c {
            '-' | '.' => Some(c),
            _ => decimal_value(c).and_then(|value| char::from_digit(value, 10)),
        })
        .collect()
}

pub fn float_repr(text: &[char]) -> Option<String> {
    let ascii = ascii_digits(text)?;
    let value: f64 = ascii.parse().ok()?;
    Some(dataviz_pycompat::float_repr(value))
}

pub fn int_repr(text: &[char], max_digits: usize) -> Option<String> {
    let (negative, digits) = match text.split_first() {
        Some(('-', rest)) => (true, rest),
        _ => (false, text),
    };
    if digits.is_empty() || digits.len() > max_digits {
        return None;
    }
    let ascii = ascii_digits(digits)?;
    let trimmed = ascii.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some("0".to_owned());
    }
    Some(if negative {
        format!("-{trimmed}")
    } else {
        trimmed.to_owned()
    })
}

pub fn nfkd_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else if let Some(mapped) = lookup(tables::NFKD_ASCII, c) {
            out.push_str(mapped);
        }
    }
    out
}
