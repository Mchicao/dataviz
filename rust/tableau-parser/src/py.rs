pub use dataviz_pycompat::{py_lower as lower, strip, strip_brackets};

use dataviz_pycompat::{py_islower, py_isnumeric, py_isupper, py_upper};
use roxmltree::Node;

pub type Outcome<T> = Result<T, &'static str>;

pub fn nonempty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

pub fn is_named(node: Node, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

pub fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|item| item.namespace().is_none() && item.name() == name)
        .map(|item| item.value())
}

pub fn attr_or<'a>(node: Node<'a, '_>, name: &str, default: &'a str) -> &'a str {
    attr(node, name).unwrap_or(default)
}

pub fn text<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.text()
}

pub fn itertext(node: Node) -> String {
    node.descendants()
        .filter(|item| item.is_text())
        .filter_map(|item| item.text())
        .collect()
}

pub fn descendants<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Vec<Node<'a, 'i>> {
    node.descendants()
        .skip(1)
        .filter(|item| is_named(*item, name))
        .collect()
}

pub fn children<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Vec<Node<'a, 'i>> {
    node.children()
        .filter(|item| is_named(*item, name))
        .collect()
}

pub fn child_path<'a, 'i>(nodes: Vec<Node<'a, 'i>>, names: &[&str]) -> Vec<Node<'a, 'i>> {
    names.iter().fold(nodes, |current, name| {
        current
            .into_iter()
            .flat_map(|item| children(item, name))
            .collect()
    })
}

pub fn quoted(value: &str) -> Outcome<&str> {
    if value.contains('\'') {
        return Err("python_xpath_syntax");
    }
    Ok(value)
}

const TITLE_REJECTED: [char; 2] = ['\u{3a3}', '\u{130}'];

fn title_char(c: char, previous_cased: bool, out: &mut String) -> Outcome<bool> {
    if c.is_ascii() {
        if previous_cased {
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c.to_ascii_uppercase());
        }
        return Ok(c.is_ascii_alphabetic());
    }
    let digraph = ('\u{1c4}'..='\u{1cc}').contains(&c)
        || ('\u{1f1}'..='\u{1f3}').contains(&c)
        || ('\u{10d0}'..='\u{10ff}').contains(&c);
    let mut buffer = [0; 4];
    let text = c.encode_utf8(&mut buffer);
    let upper = py_upper(text);
    let lowered = lower(text);
    let single = upper.chars().count() == 1 && lowered.chars().count() == 1;
    if digraph || !single || TITLE_REJECTED.contains(&c) {
        return Err("unsupported_unicode_case");
    }
    out.push_str(if previous_cased { &lowered } else { &upper });
    Ok(py_islower(text) || py_isupper(text))
}

pub fn title(text: &str) -> Outcome<String> {
    let mut out = String::with_capacity(text.len());
    let mut previous_cased = false;
    for c in text.chars() {
        previous_cased = title_char(c, previous_cased, &mut out)?;
    }
    Ok(out)
}

fn reject_unicode_numeric(text: &str) -> Outcome<bool> {
    if text.is_ascii() {
        return Ok(true);
    }
    if text.chars().any(|c| !c.is_ascii() && py_isnumeric(c)) {
        return Err("unsupported_numeric_text");
    }
    Ok(false)
}

fn underscores_between_digits(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(index, byte)| {
        *byte != b'_'
            || (index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit))
    })
}

pub fn int_from_float_text(raw: &str) -> Outcome<Option<i64>> {
    let text = strip(raw);
    if !reject_unicode_numeric(text)? || !underscores_between_digits(text) {
        return Ok(None);
    }
    let Ok(value) = text.replace('_', "").parse::<f64>() else {
        return Ok(None);
    };
    if value.is_nan() {
        return Ok(None);
    }
    if value.is_infinite() {
        return Err("python_overflow");
    }
    let truncated = value.trunc();
    let minimum = i64::MIN as f64;
    if !(minimum..-minimum).contains(&truncated) {
        return Err("integer_overflow");
    }
    Ok(Some(truncated as i64))
}

pub fn int_text(raw: &str) -> Outcome<Option<i64>> {
    let text = strip(raw);
    if !reject_unicode_numeric(text)? {
        return Ok(None);
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let valid = digits.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_')
        && underscores_between_digits(digits);
    if !valid {
        return Ok(None);
    }
    text.replace('_', "")
        .parse::<i64>()
        .map(Some)
        .map_err(|_| "integer_overflow")
}

pub fn digit_value(text: &str) -> Outcome<Option<u64>> {
    if text.is_empty() {
        return Ok(None);
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return text
            .parse::<u64>()
            .map(Some)
            .map_err(|_| "integer_overflow");
    }
    if text.chars().any(|c| !c.is_ascii() && py_isnumeric(c)) {
        return Err("unsupported_numeric_text");
    }
    Ok(None)
}
