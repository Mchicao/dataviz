use std::cmp::Ordering;

use crate::{is_alnum, unicode_tables::*};

fn compare_range(point: u32, start: u32, end: u32) -> Ordering {
    if end < point {
        Ordering::Less
    } else if start > point {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

fn in_ranges(c: char, table: &[(u32, u32, u32)]) -> bool {
    let point = u32::from(c);
    table
        .binary_search_by(|&(start, end, _)| compare_range(point, start, end))
        .is_ok_and(|index| {
            let (start, _, step) = table[index];
            (point - start).is_multiple_of(step)
        })
}

fn is_cased(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic()
    } else {
        in_ranges(c, CASED)
    }
}

fn has_case(text: &str, matches_case: impl Fn(char) -> bool) -> bool {
    let mut cased = text.chars().filter(|&c| is_cased(c)).peekable();
    cased.peek().is_some() && cased.all(matches_case)
}

pub fn py_islower(text: &str) -> bool {
    has_case(text, |c| {
        if c.is_ascii() {
            c.is_ascii_lowercase()
        } else {
            in_ranges(c, LOWERCASE)
        }
    })
}

pub fn py_isupper(text: &str) -> bool {
    has_case(text, |c| {
        if c.is_ascii() {
            c.is_ascii_uppercase()
        } else {
            in_ranges(c, UPPERCASE)
        }
    })
}

pub fn py_isalpha(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphabetic()
    } else {
        is_alnum(c) && !in_ranges(c, NUMERIC_NON_ALPHA)
    }
}

pub fn py_isnumeric(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_digit()
    } else {
        in_ranges(c, NUMERIC)
    }
}

fn append_mapping(
    result: &mut String,
    c: char,
    deltas: &[(u32, u32, u32, i32)],
    expansions: &[(char, &str)],
) {
    let point = u32::from(c);
    if let Ok(index) =
        deltas.binary_search_by(|&(start, end, _, _)| compare_range(point, start, end))
    {
        let (start, _, step, delta) = deltas[index];
        if (point - start).is_multiple_of(step) {
            result.push(char::from_u32(point.wrapping_add_signed(delta)).unwrap_or(c));
            return;
        }
    }
    if let Ok(index) = expansions.binary_search_by_key(&c, |&(source, _)| source) {
        result.push_str(expansions[index].1);
    } else {
        result.push(c);
    }
}

pub fn py_upper(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_uppercase();
    }
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            result.push(c.to_ascii_uppercase());
        } else {
            append_mapping(&mut result, c, UPPER, UPPER_EXPANSIONS);
        }
    }
    result
}

fn cased_beyond_ignorables(mut chars: impl Iterator<Item = char>) -> bool {
    chars
        .find(|&c| !in_ranges(c, CASE_IGNORABLE))
        .is_some_and(is_cased)
}

pub fn py_lower(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut result = String::with_capacity(text.len());
    for (index, c) in text.char_indices() {
        if c.is_ascii() {
            result.push(c.to_ascii_lowercase());
        } else if c == 'Σ'
            && cased_beyond_ignorables(text[..index].chars().rev())
            && !cased_beyond_ignorables(text[index + c.len_utf8()..].chars())
        {
            result.push('ς');
        } else {
            append_mapping(&mut result, c, LOWER, LOWER_EXPANSIONS);
        }
    }
    result
}
