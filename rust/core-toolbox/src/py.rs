use crate::args::Failure;
pub use dataviz_pycompat::{
    is_alnum, is_digit, is_space, parse_float, splitlines, strip, strip_brackets, truthy,
};
use dataviz_pycompat::{number_text, scalar_text};
use serde_json::{Number, Value};

pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

pub fn prefix(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

pub fn str_of(value: &Value) -> Result<String, Failure> {
    scalar_text(value).ok_or(Failure::Reject("unsupported_value"))
}

pub fn finite(value: f64) -> Result<Value, Failure> {
    Number::from_f64(value)
        .map(Value::Number)
        .ok_or(Failure::Reject("non_finite_number"))
}

pub fn dumps(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

fn write_string(out: &mut String, text: &str) {
    out.push_str(&serde_json::to_string(text).unwrap_or_default());
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_string(out, key);
                out.push_str(": ");
                write_value(out, item);
            }
            out.push('}');
        }
    }
}
