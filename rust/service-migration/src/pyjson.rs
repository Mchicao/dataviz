use std::fmt::Write;

use dataviz_pycompat::{float_repr, is_printable};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Number, Value};

#[derive(Debug, Clone, Copy)]
pub struct JsonStyle {
    pub ensure_ascii: bool,
    pub compact: bool,
}

pub const CONTRACT_JSON: JsonStyle = JsonStyle {
    ensure_ascii: false,
    compact: false,
};
pub const ASCII_JSON: JsonStyle = JsonStyle {
    ensure_ascii: true,
    compact: false,
};
pub const CANONICAL_JSON: JsonStyle = JsonStyle {
    ensure_ascii: false,
    compact: true,
};

pub fn sorted_json(value: &Value, style: JsonStyle) -> ServiceResult<String> {
    let mut output = String::new();
    write_value(value, style, &mut output)?;
    Ok(output)
}

fn write_value(value: &Value, style: JsonStyle, output: &mut String) -> ServiceResult<()> {
    let separator = if style.compact { "," } else { ", " };
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(flag) => output.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => output.push_str(&number_text(number)?),
        Value::String(text) => write_string(text, style.ensure_ascii, output),
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push_str(separator);
                }
                write_value(item, style, output)?;
            }
            output.push(']');
        }
        Value::Object(fields) => {
            let mut entries: Vec<_> = fields.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            output.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push_str(separator);
                }
                write_string(key, style.ensure_ascii, output);
                output.push_str(if style.compact { ":" } else { ": " });
                write_value(item, style, output)?;
            }
            output.push('}');
        }
    }
    Ok(())
}

fn number_text(number: &Number) -> ServiceResult<String> {
    let text = number.to_string();
    if text.contains(['.', 'e', 'E']) {
        return text
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(float_repr)
            .ok_or_else(|| ServiceError::internal("artifact number is not finite"));
    }
    Ok(if text == "-0" { "0".into() } else { text })
}

fn write_string(text: &str, ensure_ascii: bool, output: &mut String) {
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

pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut output = String::from(quote);
    for character in text.chars() {
        if character == quote {
            output.push('\\');
            output.push(character);
        } else {
            output.push_str(&repr_character(character));
        }
    }
    output.push(quote);
    output
}

pub fn repr_character(character: char) -> String {
    match character {
        '\\' => "\\\\".into(),
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        _ if is_printable(character) => character.into(),
        _ => match u32::from(character) {
            code @ 0..=0xff => format!("\\x{code:02x}"),
            code @ 0x100..=0xffff => format!("\\u{code:04x}"),
            code => format!("\\U{code:08x}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_text_matches_python_json_dumps() {
        let value: Value = serde_json::from_str(
            r#"{"b":[1,1.0,1e16,-0.0,-0,0.1],"a":"é\u0001\u007f😀\"\\\n","é":null,"Z":true}"#,
        )
        .unwrap();
        assert_eq!(
            sorted_json(&value, ASCII_JSON).unwrap(),
            r#"{"Z": true, "a": "\u00e9\u0001\u007f\ud83d\ude00\"\\\n", "b": [1, 1.0, 1e+16, -0.0, 0, 0.1], "\u00e9": null}"#
        );
        assert_eq!(
            sorted_json(&value, CONTRACT_JSON).unwrap(),
            "{\"Z\": true, \"a\": \"é\\u0001\u{7f}😀\\\"\\\\\\n\", \"b\": [1, 1.0, 1e+16, -0.0, 0, 0.1], \"é\": null}"
        );
        assert_eq!(
            sorted_json(&serde_json::json!({"b": 1, "a": [1, 2]}), CANONICAL_JSON).unwrap(),
            r#"{"a":[1,2],"b":1}"#
        );
    }

    #[test]
    fn text_representation_matches_python_repr() {
        assert_eq!(python_repr("Sales"), "'Sales'");
        assert_eq!(python_repr("it's"), "\"it's\"");
        assert_eq!(python_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(
            python_repr("a\n\u{1}\u{200b}\\é"),
            "'a\\n\\x01\\u200b\\\\é'"
        );
    }
}
