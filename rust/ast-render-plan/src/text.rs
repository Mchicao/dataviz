use crate::py::{fold, is_digits, is_space, lower, strip};
use std::collections::HashMap;

pub struct Qualified {
    pub source: String,
    pub field: String,
    pub end: usize,
}

fn is_bracket(item: char) -> bool {
    item == '[' || item == ']'
}

pub fn logical(name: &str) -> String {
    let raw = strip(name);
    let tail = raw.rsplit_once("].[").map_or(raw, |(_, tail)| tail);
    let clean = tail.trim_matches(is_bracket).trim_start_matches(':');
    let parts: Vec<&str> = clean.split(':').collect();
    for index in (1..parts.len()).rev() {
        if matches!(lower(parts[index]).as_str(), "nk" | "ok" | "qk" | "uk") {
            return parts[index - 1].to_owned();
        }
    }
    clean.to_owned()
}

pub fn tableau_field_title(segments: &str) -> String {
    let parts: Vec<&str> = segments
        .split(':')
        .map(strip)
        .filter(|part| !part.is_empty())
        .collect();
    match parts.len() {
        0 => String::new(),
        1 => parts[0].to_owned(),
        2 => parts[1].to_owned(),
        count => parts[1..count - 1].join(":"),
    }
}

fn last_meaningful_segment(value: &str) -> &str {
    let parts: Vec<&str> = value
        .split("::")
        .map(strip)
        .filter(|part| !part.is_empty())
        .collect();
    parts
        .into_iter()
        .rev()
        .find(|part| !is_digits(part))
        .unwrap_or(value)
}

fn bracket_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let mut index = start + 1;
    while index < chars.len() && !is_bracket(chars[index]) {
        index += 1;
    }
    (index < chars.len() && chars[index] == ']' && index > start + 1).then_some(index)
}

fn qualified_at(chars: &[char], start: usize) -> Option<Qualified> {
    let first = bracket_end(chars, start)?;
    if chars.get(first + 1) != Some(&'.') {
        return None;
    }
    let second = bracket_end(chars, first + 2)?;
    Some(Qualified {
        source: chars[start + 1..first].iter().collect(),
        field: chars[first + 3..second].iter().collect(),
        end: second + 1,
    })
}

pub fn qualified_matches(text: &str) -> Vec<Qualified> {
    let chars: Vec<char> = text.chars().collect();
    let mut matches = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some(found) = qualified_at(&chars, index) {
            index = found.end;
            matches.push(found);
        } else {
            index += 1;
        }
    }
    matches
}

pub fn qualified_full(text: &str) -> Option<Qualified> {
    let chars: Vec<char> = text.chars().collect();
    qualified_at(&chars, 0).filter(|found| found.end == chars.len())
}

fn substitute<F: Fn(&Qualified) -> String>(text: &str, qualified: bool, replace: F) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let found = if qualified {
            qualified_at(&chars, index)
        } else {
            bracket_end(&chars, index).map(|end| Qualified {
                source: chars[index + 1..end].iter().collect(),
                field: String::new(),
                end: end + 1,
            })
        };
        if let Some(found) = found {
            result.push_str(&replace(&found));
            index = found.end;
        } else {
            result.push(chars[index]);
            index += 1;
        }
    }
    result
}

fn skip_space(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && is_space(chars[index]) {
        index += 1;
    }
    index
}

fn closing(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'[') {
        return None;
    }
    let offset = chars[start + 1..].iter().position(|item| *item == ']')?;
    (offset > 0).then_some(start + 1 + offset)
}

fn technical_only(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut index = skip_space(&chars, 0);
    if chars.get(index) != Some(&'<') {
        return false;
    }
    index = skip_space(&chars, index + 1);
    let Some(first) = closing(&chars, index) else {
        return false;
    };
    if chars.get(first + 1) != Some(&'.') {
        return false;
    }
    let Some(second) = closing(&chars, first + 2) else {
        return false;
    };
    index = skip_space(&chars, second + 1);
    if chars.get(index) != Some(&'>') {
        return false;
    }
    skip_space(&chars, index + 1) == chars.len()
}

fn ignorecase(item: char, expected: char) -> bool {
    if item.is_ascii() {
        return item.to_ascii_lowercase() == expected;
    }
    matches!(
        (expected, item),
        ('i', '\u{130}' | '\u{131}') | ('k', '\u{212a}') | ('s', '\u{17f}')
    )
}

fn word_at(chars: &[char], start: usize, word: &str) -> bool {
    let count = word.chars().count();
    chars.len() >= start + count
        && word
            .chars()
            .zip(&chars[start..start + count])
            .all(|(expected, item)| ignorecase(*item, expected))
}

pub fn bare_field(text: &str) -> Option<String> {
    const PREFIXES: [&str; 13] = [
        "none", "yr", "mn", "wk", "dy", "sum", "avg", "min", "max", "attr", "cnt", "count", "cntd",
    ];
    let chars: Vec<char> = text.chars().collect();
    let prefix = PREFIXES
        .iter()
        .find(|word| word_at(&chars, 0, word) && chars.get(word.len()) == Some(&':'))?
        .len()
        + 1;
    let length = chars.len();
    if length < prefix + 4 || chars[length - 3] != ':' {
        return None;
    }
    if !["nk", "ok", "qk"]
        .iter()
        .any(|code| word_at(&chars, length - 2, code))
    {
        return None;
    }
    let middle = &chars[prefix..length - 3];
    (!middle.contains(&'\n')).then(|| middle.iter().collect())
}

pub fn function_caption(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let letters = chars
        .iter()
        .take_while(|item| item.is_ascii_alphabetic())
        .count();
    if letters == 0 || chars.get(letters) != Some(&'(') {
        return false;
    }
    chars[letters + 1..]
        .iter()
        .position(|item| *item == ')')
        .is_some_and(|offset| letters + 1 + offset == chars.len() - 1)
}

fn collapse_space(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut in_space = false;
    for item in text.chars() {
        if is_space(item) {
            if !in_space {
                result.push(' ');
            }
            in_space = true;
        } else {
            result.push(item);
            in_space = false;
        }
    }
    result
}

pub fn display_title(raw: &str, fallback: &str, values: &HashMap<String, String>) -> String {
    let raw_text = strip(raw);
    let placeholder = qualified_matches(raw_text).iter().any(|found| {
        fold(strip(&found.source)) == "parameters"
            && values.contains_key(&tableau_field_title(&found.field))
    });
    let technical = !fallback.is_empty() && technical_only(raw_text) && !placeholder;
    let source = if technical || raw_text.is_empty() {
        fallback
    } else {
        raw_text
    };
    let base = last_meaningful_segment(source);
    if base.is_empty() {
        return String::new();
    }
    let unwrapped = if base.starts_with('<') && base.ends_with('>') {
        strip(&base[1..base.len() - 1])
    } else {
        base
    };
    if let Some(field) = bare_field(unwrapped) {
        return strip(&field).to_owned();
    }
    let resolved = substitute(unwrapped, true, |found| {
        let field = tableau_field_title(&found.field);
        if fold(strip(&found.source)) == "parameters" {
            values.get(&field).cloned().unwrap_or(field)
        } else {
            field
        }
    });
    let resolved = substitute(&resolved, false, |found| {
        let field = tableau_field_title(&found.source);
        values.get(&field).cloned().unwrap_or(field)
    });
    let spaced: String = resolved
        .chars()
        .map(|item| {
            if item == '<' || item == '>' {
                ' '
            } else {
                item
            }
        })
        .collect();
    let collapsed = collapse_space(&spaced);
    let cleaned = collapsed.trim_matches(|item: char| " >+,;/|-<".contains(item));
    if cleaned.is_empty() {
        base.to_owned()
    } else {
        cleaned.to_owned()
    }
}
