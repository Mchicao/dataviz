use crate::value::{Object, py_str};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const FORBIDDEN_CARRIER_KEYS: &[&str] = &[
    "raw_sql",
    "query",
    "secret",
    "password",
    "token",
    "connection_string",
    "dsn",
    "sql",
];

static EXECUTABLE_SQL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)\b(select|insert|update|delete|merge|create|drop|alter|truncate)\b[^;\n]{0,60}?\b(from|into|table|values|set)\b",
    )
    .expect("static executable SQL pattern")
});
static USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"://[^\s/@]+:[^\s/@]+@").expect("static userinfo pattern"));
static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(password|passwd|pwd|secret|token|api[_-]?key|connection[_-]?string|dsn)\s*[:=]\s*\S+",
    )
    .expect("static secret assignment pattern")
});
static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN [^-]+ PRIVATE KEY-----").expect("static private key pattern")
});

fn casefold_ascii_relevant(key: &str) -> String {
    let mut folded = String::with_capacity(key.len());
    for character in key.chars() {
        match character {
            '\u{17f}' => folded.push('s'),
            '\u{df}' | '\u{1e9e}' => folded.push_str("ss"),
            '\u{212a}' => folded.push('k'),
            '\u{fb00}' => folded.push_str("ff"),
            '\u{fb01}' => folded.push_str("fi"),
            '\u{fb02}' => folded.push_str("fl"),
            '\u{fb03}' => folded.push_str("ffi"),
            '\u{fb04}' => folded.push_str("ffl"),
            '\u{fb05}' | '\u{fb06}' => folded.push_str("st"),
            other => folded.push(other.to_ascii_lowercase()),
        }
    }
    folded
}

pub fn is_forbidden_key(key: &str) -> bool {
    let folded = casefold_ascii_relevant(key);
    FORBIDDEN_CARRIER_KEYS.contains(&folded.as_str())
}

static PYTHON_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_]$").expect("static Python word class"));
static REGEX_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\w$").expect("static regex word class"));

fn python_regex_view(text: &str) -> String {
    let mut buffer = [0u8; 4];
    text.chars()
        .map(|character| match character {
            '\u{130}' | '\u{131}' => 'i',
            '\u{1c}'..='\u{1f}' => ' ',
            other if other.is_ascii() => other,
            other => {
                let encoded: &str = other.encode_utf8(&mut buffer);
                match (PYTHON_WORD.is_match(encoded), REGEX_WORD.is_match(encoded)) {
                    (true, false) => '0',
                    (false, true) => '#',
                    _ => other,
                }
            }
        })
        .collect()
}

fn scan_string(text: &str, context: &str) -> Result<(), String> {
    let folded = python_regex_view(text);
    if USERINFO.is_match(&folded) {
        return Err(format!(
            "{context} property value embeds userinfo credentials"
        ));
    }
    if SECRET_ASSIGNMENT.is_match(&folded) {
        return Err(format!(
            "{context} property value embeds a secret assignment"
        ));
    }
    if PRIVATE_KEY.is_match(&folded) {
        return Err(format!("{context} property value embeds a private key"));
    }
    if EXECUTABLE_SQL.is_match(&folded) {
        return Err(format!("{context} property value embeds executable SQL"));
    }
    Ok(())
}

enum Pending<'a> {
    Key(&'a str),
    Item(&'a Value),
}

fn push_entries<'a>(pending: &mut Vec<Pending<'a>>, entries: &'a Object) {
    for (key, value) in entries.iter().rev() {
        pending.push(Pending::Item(value));
        pending.push(Pending::Key(key));
    }
}

pub fn scan_properties(properties: &Value, context: &str) -> Result<(), String> {
    let object = properties
        .as_object()
        .ok_or_else(|| format!("{context} properties must be an object"))?;
    let mut pending = Vec::new();
    push_entries(&mut pending, object);
    while let Some(next) = pending.pop() {
        match next {
            Pending::Key(key) if is_forbidden_key(key) => {
                return Err(format!(
                    "{context} properties contains forbidden carrier key {}",
                    py_str(key)
                ));
            }
            Pending::Key(_) => {}
            Pending::Item(Value::String(text)) => scan_string(text, context)?,
            Pending::Item(Value::Array(items)) => {
                pending.extend(items.iter().rev().map(Pending::Item));
            }
            Pending::Item(Value::Object(entries)) => push_entries(&mut pending, entries),
            Pending::Item(_) => {}
        }
    }
    Ok(())
}
