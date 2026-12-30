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

fn name_start(parts: &[&str], level: usize) -> usize {
    let mut start = 1.min(level - 1);
    while start + 1 < level
        && matches!(
            lower(parts[start - 1]).as_str(),
            "pcto" | "cum" | "rank" | "diff" | "pcdf" | "win" | "fval"
        )
    {
        start += 1;
    }
    start
}

pub fn lists_measures(name: &str) -> bool {
    matches!(name, "Multiple Values" | "Measure Values")
}

pub fn logical(name: &str) -> String {
    let raw = strip(name);
    let tail = raw.rsplit_once("].[").map_or(raw, |(_, tail)| tail);
    let clean = tail.trim_matches(is_bracket).trim_start_matches(':');
    let parts: Vec<&str> = clean.split(':').collect();
    for index in (1..parts.len()).rev() {
        if matches!(lower(parts[index]).as_str(), "nk" | "ok" | "qk" | "uk") {
            return parts[name_start(&parts, index)..index].join(":");
        }
    }
    clean.to_owned()
}

pub fn tableau_field_title(segments: &str) -> String {
    let mut parts: Vec<&str> = segments
        .split(':')
        .map(strip)
        .filter(|part| !part.is_empty())
        .collect();
    let is_level = |part: &str| matches!(lower(part).as_str(), "nk" | "ok" | "qk");
    if parts.len() > 3 && is_digits(parts[parts.len() - 1]) && is_level(parts[parts.len() - 2]) {
        parts.pop();
    }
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

fn name_ends(chars: &[char]) -> Vec<usize> {
    let mut ends = vec![0; chars.len()];
    let (mut plain, mut first, mut last) = (0, 0, 0);
    let mut index = chars.len();
    while index > 0 {
        index -= 1;
        if chars[index] == '[' {
            ends[index] = if first < last {
                last
            } else if plain > index + 1 {
                plain
            } else {
                0
            };
            plain = 0;
        } else if chars[index] == ']' {
            let end = index;
            while index > 0 && chars[index - 1] == ']' {
                index -= 1;
            }
            if (end - index) & 1 == 0 {
                last = end;
            }
            first = index;
            plain = index;
        }
    }
    ends
}

fn bracket_end(ends: &[usize], start: usize) -> Option<usize> {
    ends.get(start).copied().filter(|end| *end > 0)
}

fn qualified_at(chars: &[char], ends: &[usize], start: usize) -> Option<Qualified> {
    let first = bracket_end(ends, start)?;
    if chars.get(first + 1) != Some(&'.') {
        return None;
    }
    let second = bracket_end(ends, first + 2)?;
    Some(Qualified {
        source: chars[start + 1..first].iter().collect(),
        field: chars[first + 3..second].iter().collect(),
        end: second + 1,
    })
}

pub fn qualified_matches(text: &str) -> Vec<Qualified> {
    let chars: Vec<char> = text.chars().collect();
    let ends = name_ends(&chars);
    let mut matches = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some(found) = qualified_at(&chars, &ends, index) {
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
    qualified_at(&chars, &name_ends(&chars), 0).filter(|found| found.end == chars.len())
}

fn substitute<F: Fn(&Qualified) -> String>(text: &str, qualified: bool, replace: F) -> String {
    let chars: Vec<char> = text.chars().collect();
    let ends = name_ends(&chars);
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let found = if qualified {
            qualified_at(&chars, &ends, index)
        } else {
            bracket_end(&ends, index).map(|end| Qualified {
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
    const PREFIXES: [&str; 17] = [
        "none", "yr", "mn", "wk", "dy", "sum", "avg", "min", "max", "attr", "cnt", "count", "cntd",
        "ctd", "usr", "med", "median",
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

pub fn pill_prefixes(pill: &str) -> Vec<String> {
    let clean = pill.rsplit("].[").next().unwrap_or(pill);
    let parts: Vec<&str> = clean.trim_matches(['[', ']']).split(':').collect();
    (2..parts.len())
        .rev()
        .find(|index| matches!(lower(parts[*index]).as_str(), "nk" | "ok" | "qk"))
        .map(|index| {
            parts[..name_start(&parts, index)]
                .iter()
                .map(|part| lower(part))
                .collect()
        })
        .unwrap_or_default()
}

pub fn is_quantitative(pill: &str) -> bool {
    let clean = pill.rsplit("].[").next().unwrap_or(pill);
    let parts: Vec<String> = clean
        .trim_matches(['[', ']'])
        .split(':')
        .map(lower)
        .collect();
    let adds = |part: &String| matches!(part.as_str(), "sum" | "avg" | "min" | "max");
    let level = (2..parts.len())
        .rev()
        .find(|index| matches!(parts[*index].as_str(), "nk" | "ok" | "qk"));
    match level {
        Some(index) => parts[index] == "qk" || pill_prefixes(pill).iter().any(adds),
        None => parts.len() > 1 && adds(&parts[0]),
    }
}

pub fn lod_keys(formula: &str) -> Option<(String, Vec<String>)> {
    let body: Vec<char> = strip(formula).strip_prefix('{')?.chars().collect();
    let ends = name_ends(&body);
    let mut end = 0;
    while end < body.len() && body[end] != ':' {
        if body[end] == '[' {
            end = bracket_end(&ends, end)?;
        }
        end += 1;
    }
    if end == body.len() {
        return Some(("fixed".to_owned(), Vec::new()));
    }
    let head: String = body[..end].iter().collect();
    if head.contains("//") || head.contains("/*") {
        return None;
    }
    let kind = head
        .split(|item: char| is_space(item) || item == '[')
        .find(|word| !word.is_empty())?;
    Some((lower(kind), bracketed(&head)))
}

fn quoted_end(chars: &[char], ends: &[usize], start: usize) -> usize {
    match chars[start] {
        '[' => bracket_end(ends, start).unwrap_or(start) + 1,
        quote @ ('\'' | '"') => {
            let mut index = start + 1;
            while index < chars.len() && chars[index] != quote {
                index += 1 + usize::from(chars[index] == '\\');
            }
            index + 1
        }
        _ => start + 1,
    }
}

fn comment_end(chars: &[char], start: usize) -> Option<usize> {
    let rest = &chars[start..];
    match rest {
        ['/', '/', ..] => Some(
            rest.iter()
                .position(|item| matches!(item, '\r' | '\n'))
                .map_or(chars.len(), |length| start + length),
        ),
        ['/', '*', ..] => Some(
            rest[2..]
                .windows(2)
                .position(|pair| pair == ['*', '/'])
                .map_or(chars.len(), |length| start + length + 4),
        ),
        _ => None,
    }
}

pub fn called_functions(formula: &str) -> Vec<String> {
    let chars: Vec<char> = formula.chars().collect();
    let ends = name_ends(&chars);
    let mut found = Vec::new();
    let mut name = String::new();
    let mut is_ended = false;
    let mut index = 0;
    while index < chars.len() {
        let item = chars[index];
        if item.is_ascii_alphanumeric() || item == '_' {
            if is_ended {
                name.clear();
                is_ended = false;
            }
            name.push(item.to_ascii_uppercase());
            index += 1;
        } else if is_space(item) {
            is_ended = true;
            index += 1;
        } else if let Some(end) = comment_end(&chars, index) {
            is_ended = true;
            index = end;
        } else {
            if item == '(' && !name.is_empty() {
                found.push(std::mem::take(&mut name));
            }
            name.clear();
            index = quoted_end(&chars, &ends, index);
        }
    }
    found
}

pub fn bracketed(formula: &str) -> Vec<String> {
    let chars: Vec<char> = formula.chars().collect();
    let ends = name_ends(&chars);
    let mut found = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some(end) = bracket_end(&ends, index) {
            found.push(chars[index + 1..end].iter().collect());
            index = end;
        }
        index += 1;
    }
    found
}

pub fn url_template(raw: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut rest = raw;
    while let Some((literal, tail)) = rest.split_once('<') {
        let (field, tail) = tail.split_once('>')?;
        if field.is_empty() {
            return None;
        }
        parts.push(literal.to_owned());
        parts.push(field.to_owned());
        rest = tail;
    }
    parts.push(rest.to_owned());
    let (scheme, address) = parts[0].split_once("://")?;
    let host = address.split(['/', '?', '#']).next()?;
    let is_safe = ["http", "https"].contains(&lower(scheme).as_str())
        && !host.is_empty()
        && !host.contains(|item: char| is_space(item) || matches!(item, '@' | '\\'))
        && (parts.len() == 1 || host.len() < address.len());
    is_safe.then_some(parts)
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

pub fn parameter_text(
    raw: &str,
    resolve: impl Fn(&str) -> Option<String>,
    caption: impl Fn(&str, &str) -> Option<String>,
) -> String {
    let raw = raw.replace("<[", "[").replace("]>", "]");
    substitute(&raw, true, |found| {
        let field = tableau_field_title(&found.field);
        if fold(strip(&found.source)) == "parameters" {
            resolve(&field).unwrap_or(field)
        } else {
            caption(&found.source, &field).unwrap_or(field)
        }
    })
}

pub fn display_title(
    raw: &str,
    fallback: &str,
    values: &HashMap<String, String>,
    caption: impl Fn(&str, &str) -> Option<String>,
) -> String {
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
        let field = strip(&field).to_owned();
        return caption("", &field).unwrap_or(field);
    }
    let resolved = substitute(unwrapped, true, |found| {
        let field = tableau_field_title(&found.field);
        let is_parameter = fold(strip(&found.source)) == "parameters";
        values
            .get(&field)
            .filter(|_| is_parameter)
            .cloned()
            .or_else(|| caption(&found.source, &field))
            .unwrap_or(field)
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
