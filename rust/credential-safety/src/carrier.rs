use std::sync::LazyLock;

use dataviz_pycompat::{casefold, is_alnum};
use regex::Regex;
use serde_json::{Map, Value};

use crate::{WS, compile, lit};

const FORBIDDEN_KEYS: [&str; 8] = [
    "raw_sql",
    "query",
    "secret",
    "password",
    "token",
    "connection_string",
    "dsn",
    "sql",
];
const MAX_SQL_GAP: usize = 60;

static USERINFO: LazyLock<Regex> = LazyLock::new(|| compile(&format!("://[^{WS}/@]+:[^{WS}/@]+@")));

static SECRET_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    let names = [
        lit("password"),
        lit("passwd"),
        lit("pwd"),
        lit("secret"),
        lit("token"),
        format!("{}[_-]?{}", lit("api"), lit("key")),
        format!("{}[_-]?{}", lit("connection"), lit("string")),
        lit("dsn"),
    ];
    compile(&format!("(?:{})[{WS}]*[:=][{WS}]*[^{WS}]", names.join("|")))
});

static PRIVATE_KEY: LazyLock<Regex> =
    LazyLock::new(|| compile("-----BEGIN [^-]+ PRIVATE KEY-----"));

static SQL_VERB: LazyLock<Regex> = LazyLock::new(|| {
    words(&[
        "select", "insert", "update", "delete", "merge", "create", "drop", "alter", "truncate",
    ])
});

static SQL_OBJECT: LazyLock<Regex> =
    LazyLock::new(|| words(&["from", "into", "table", "values", "set"]));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsafeCarrier {
    ForbiddenKey,
    Userinfo,
    SecretAssignment,
    PrivateKey,
    ExecutableSql,
    NotAnObject,
}

fn words(names: &[&str]) -> Regex {
    let names: Vec<_> = names.iter().map(|name| lit(name)).collect();
    compile(&names.join("|"))
}

fn is_word(character: char) -> bool {
    character == '_' || is_alnum(character)
}

fn starts_word(text: &str, offset: usize) -> bool {
    !text[..offset].chars().next_back().is_some_and(is_word)
}

fn ends_word(text: &str, offset: usize) -> bool {
    !text[offset..].chars().next().is_some_and(is_word)
}

fn word_starts(pattern: &Regex, text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut offset = 0;
    while let Some(matched) = pattern.find_at(text, offset) {
        if starts_word(text, matched.start()) {
            found.push((matched.start(), matched.end()));
        }
        offset = matched.start() + crate::next_char_len(text, matched.start());
    }
    found
}

fn whole_words(pattern: &Regex, text: &str) -> Vec<(usize, usize)> {
    let mut found = word_starts(pattern, text);
    found.retain(|(_, end)| ends_word(text, *end));
    found
}

fn has_executable_sql(text: &str) -> bool {
    let verbs = whole_words(&SQL_VERB, text);
    if verbs.is_empty() {
        return false;
    }
    let objects = whole_words(&SQL_OBJECT, text);
    verbs.iter().any(|(_, end)| {
        let next = objects.partition_point(|(start, _)| start < end);
        objects.get(next).is_some_and(|(start, _)| {
            let gap = &text[*end..*start];
            !gap.contains([';', '\n']) && gap.chars().count() <= MAX_SQL_GAP
        })
    })
}

pub fn scan_carrier_text(text: &str) -> Result<(), UnsafeCarrier> {
    if USERINFO.is_match(text) {
        return Err(UnsafeCarrier::Userinfo);
    }
    if !word_starts(&SECRET_ASSIGNMENT, text).is_empty() {
        return Err(UnsafeCarrier::SecretAssignment);
    }
    if PRIVATE_KEY.is_match(text) {
        return Err(UnsafeCarrier::PrivateKey);
    }
    if has_executable_sql(text) {
        return Err(UnsafeCarrier::ExecutableSql);
    }
    Ok(())
}

fn scan_entries(entries: &Map<String, Value>) -> Result<(), UnsafeCarrier> {
    for (key, value) in entries {
        if FORBIDDEN_KEYS.contains(&casefold(key).as_str()) {
            return Err(UnsafeCarrier::ForbiddenKey);
        }
        scan_property_value(value)?;
    }
    Ok(())
}

pub fn scan_property_value(value: &Value) -> Result<(), UnsafeCarrier> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
        Value::String(text) => scan_carrier_text(text),
        Value::Array(entries) => entries.iter().try_for_each(scan_property_value),
        Value::Object(entries) => scan_entries(entries),
    }
}

pub fn validate_safe_properties(value: &Value) -> Result<(), UnsafeCarrier> {
    value
        .as_object()
        .ok_or(UnsafeCarrier::NotAnObject)
        .and_then(scan_entries)
}

pub fn scan_request_strings(value: &Value) -> Result<(), UnsafeCarrier> {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
        Value::String(text) => scan_carrier_text(text),
        Value::Array(entries) => entries.iter().try_for_each(scan_request_strings),
        Value::Object(entries) => entries.iter().try_for_each(|(key, entry)| {
            scan_carrier_text(key)?;
            scan_request_strings(entry)
        }),
    }
}
