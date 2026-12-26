use std::fmt::Write as _;

use dataviz_pycompat::float_repr;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatStyle {
    Python,
    Pydantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub indent: Option<usize>,
    pub compact: bool,
    pub ensure_ascii: bool,
    pub floats: FloatStyle,
}

impl Layout {
    pub const PYTHON: Self = Self {
        indent: None,
        compact: false,
        ensure_ascii: false,
        floats: FloatStyle::Python,
    };
    pub const CANONICAL: Self = Self {
        indent: None,
        compact: true,
        ensure_ascii: false,
        floats: FloatStyle::Python,
    };
    pub const PYDANTIC: Self = Self {
        indent: None,
        compact: true,
        ensure_ascii: false,
        floats: FloatStyle::Pydantic,
    };
    pub const PYDANTIC_PRETTY: Self = Self {
        indent: Some(2),
        compact: true,
        ensure_ascii: false,
        floats: FloatStyle::Pydantic,
    };
    pub const MANIFEST: Self = Self {
        indent: Some(2),
        compact: true,
        ensure_ascii: false,
        floats: FloatStyle::Python,
    };
    pub const REPORT: Self = Self {
        indent: Some(2),
        compact: true,
        ensure_ascii: true,
        floats: FloatStyle::Python,
    };
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Text(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

impl FromIterator<Node> for Node {
    fn from_iter<I: IntoIterator<Item = Node>>(items: I) -> Self {
        Self::Array(items.into_iter().collect())
    }
}

impl FromIterator<(String, Node)> for Node {
    fn from_iter<I: IntoIterator<Item = (String, Node)>>(items: I) -> Self {
        Self::Object(items.into_iter().collect())
    }
}

impl Node {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub fn int(value: i64) -> Self {
        Self::Int(value.to_string())
    }

    pub fn float(value: f64) -> Self {
        Self::Float(value)
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Null),
            Value::Bool(flag) => Some(Self::Bool(*flag)),
            Value::Number(number) => {
                let token = number.to_string();
                if token.contains(['.', 'e', 'E']) {
                    let float = token
                        .parse::<f64>()
                        .ok()
                        .filter(|float| float.is_finite())?;
                    Some(Self::Float(float))
                } else {
                    Some(Self::Int(if token == "-0" {
                        "0".to_owned()
                    } else {
                        token
                    }))
                }
            }
            Value::String(text) => Some(Self::Text(text.clone())),
            Value::Array(items) => items.iter().map(Self::from_value).collect(),
            Value::Object(entries) => entries
                .iter()
                .map(|(key, item)| Some((key.clone(), Self::from_value(item)?)))
                .collect(),
        }
    }

    pub fn from_map(entries: &Map<String, Value>) -> Option<Self> {
        entries
            .iter()
            .map(|(key, item)| Some((key.clone(), Self::from_value(item)?)))
            .collect()
    }

    pub fn render(&self, layout: Layout) -> String {
        let mut output = String::new();
        self.write(&mut output, layout, 0);
        output
    }

    fn write(&self, output: &mut String, layout: Layout, depth: usize) {
        match self {
            Self::Null => output.push_str("null"),
            Self::Bool(flag) => output.push_str(if *flag { "true" } else { "false" }),
            Self::Int(digits) => output.push_str(digits),
            Self::Float(value) => output.push_str(&float_text(*value, layout.floats)),
            Self::Text(text) => write_string(text, layout.ensure_ascii, output),
            Self::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    separator(output, layout, depth + 1, index);
                    item.write(output, layout, depth + 1);
                }
                closing(output, layout, depth, items.is_empty(), ']');
            }
            Self::Object(entries) => {
                output.push('{');
                for (index, (key, item)) in entries.iter().enumerate() {
                    separator(output, layout, depth + 1, index);
                    write_string(key, layout.ensure_ascii, output);
                    output.push_str(if layout.compact && layout.indent.is_none() {
                        ":"
                    } else {
                        ": "
                    });
                    item.write(output, layout, depth + 1);
                }
                closing(output, layout, depth, entries.is_empty(), '}');
            }
        }
    }
}

fn separator(output: &mut String, layout: Layout, depth: usize, index: usize) {
    match layout.indent {
        Some(width) => {
            output.push_str(if index == 0 { "\n" } else { ",\n" });
            output.push_str(&" ".repeat(width * depth));
        }
        None if index > 0 => output.push_str(if layout.compact { "," } else { ", " }),
        None => {}
    }
}

fn closing(output: &mut String, layout: Layout, depth: usize, empty: bool, bracket: char) {
    if let Some(width) = layout.indent
        && !empty
    {
        output.push('\n');
        output.push_str(&" ".repeat(width * depth));
    }
    output.push(bracket);
}

fn float_text(value: f64, style: FloatStyle) -> String {
    match style {
        FloatStyle::Python => float_repr(value),
        FloatStyle::Pydantic => pydantic_float(value),
    }
}

pub fn pydantic_float(value: f64) -> String {
    let text = float_repr(value);
    if value == 0.0 {
        return text;
    }
    let sign = if text.starts_with('-') { "-" } else { "" };
    let body = text.strip_prefix('-').unwrap_or(&text);
    let (digits, exponent) = digits_and_exponent(body);
    let length = digits.len() as i32;
    if (-5..=15).contains(&exponent) {
        if exponent >= length - 1 {
            return format!(
                "{sign}{digits}{}.0",
                "0".repeat((exponent - length + 1) as usize)
            );
        }
        if exponent >= 0 {
            let split = exponent as usize + 1;
            return format!("{sign}{}.{}", &digits[..split], &digits[split..]);
        }
        return format!("{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize));
    }
    let tail = if length > 1 {
        format!(".{}", &digits[1..])
    } else {
        String::new()
    };
    let direction = if exponent < 0 { '-' } else { '+' };
    format!("{sign}{}{tail}e{direction}{}", &digits[..1], exponent.abs())
}

fn digits_and_exponent(body: &str) -> (String, i32) {
    let (mantissa, exponent) = match body.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().unwrap_or(0)),
        None => (body, 0),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (mantissa, ""),
    };
    let (significant, exponent) = if whole != "0" {
        (
            format!("{whole}{fraction}"),
            exponent + whole.len() as i32 - 1,
        )
    } else {
        let stripped = fraction.trim_start_matches('0');
        (
            stripped.to_owned(),
            exponent - (fraction.len() - stripped.len()) as i32 - 1,
        )
    };
    (significant.trim_end_matches('0').to_owned(), exponent)
}

pub fn write_string(text: &str, ensure_ascii: bool, output: &mut String) {
    output.push('"');
    for character in text.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            ' '..='~' => output.push(character),
            _ if ensure_ascii || character < ' ' => {
                let mut units = [0_u16; 2];
                for unit in character.encode_utf16(&mut units) {
                    let _ = write!(output, "\\u{unit:04x}");
                }
            }
            _ => output.push(character),
        }
    }
    output.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pydantic_floats_match_pydantic_model_dump_json() {
        let cases = [
            (1e-5, "0.00001"),
            (1e-6, "1e-6"),
            (9.999999e-5, "0.00009999999"),
            (9.9999999e-6, "9.9999999e-6"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e15, "1500000000000000.0"),
            (1.5e16, "1.5e+16"),
            (9999999999999998.0, "9999999999999998.0"),
            (2.5e-7, "2.5e-7"),
            (5e-324, "5e-324"),
            (1e308, "1e+308"),
            (-0.0, "-0.0"),
            (0.0, "0.0"),
            (0.1, "0.1"),
            (100.0, "100.0"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1234567890123456.0, "1234567890123456.0"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (-42.0, "-42.0"),
            (-2.5, "-2.5"),
            (1e-323, "1e-323"),
        ];
        for (value, expected) in cases {
            assert_eq!(pydantic_float(value), expected, "{value}");
        }
        for (value, expected) in [(1e-5, "1e-05"), (2.5e-7, "2.5e-07"), (1e16, "1e+16")] {
            assert_eq!(float_repr(value), expected, "{value}");
        }
    }

    #[test]
    fn layouts_match_python_json_dumps_and_pydantic_indent() {
        let value = Node::Object(vec![
            (
                "b".into(),
                Node::Array(vec![
                    Node::int(1),
                    Node::float(1.0),
                    Node::float(1e16),
                    Node::float(-0.0),
                    Node::int(0),
                ]),
            ),
            ("a".into(), Node::text("é\u{1}\u{7f}😀\"\\\n")),
            ("empty".into(), Node::Array(vec![])),
            ("none".into(), Node::Null),
        ]);
        assert_eq!(
            value.render(Layout::PYTHON),
            "{\"b\": [1, 1.0, 1e+16, -0.0, 0], \"a\": \"é\\u0001\u{7f}😀\\\"\\\\\\n\", \"empty\": [], \"none\": null}".to_owned()
        );
        assert_eq!(
            value.render(Layout::REPORT),
            "{\n  \"b\": [\n    1,\n    1.0,\n    1e+16,\n    -0.0,\n    0\n  ],\n  \"a\": \"\\u00e9\\u0001\\u007f\\ud83d\\ude00\\\"\\\\\\n\",\n  \"empty\": [],\n  \"none\": null\n}".to_owned()
        );
        assert_eq!(
            Node::from_value(&serde_json::from_str("1e400").unwrap()),
            None
        );
        assert_eq!(
            Node::from_value(&serde_json::json!([-0, 1.5, "x"])),
            Some(Node::Array(vec![
                Node::int(0),
                Node::float(1.5),
                Node::text("x")
            ]))
        );
    }
}
