use std::fmt::Write as _;

use dataviz_pycompat::float_repr;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonFormatError {
    pub message: String,
}

impl std::fmt::Display for JsonFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JsonFormatError {}

pub fn python_json_dumps(
    value: &Value,
    ensure_ascii: bool,
    sort_keys: bool,
) -> Result<String, JsonFormatError> {
    let mut out = String::new();
    write_value(value, ensure_ascii, sort_keys, &mut out)?;
    Ok(out)
}

fn write_value(
    value: &Value,
    ensure_ascii: bool,
    sort_keys: bool,
    out: &mut String,
) -> Result<(), JsonFormatError> {
    match value {
        Value::Null => {
            out.push_str("null");
            Ok(())
        }
        Value::Bool(flag) => {
            out.push_str(if *flag { "true" } else { "false" });
            Ok(())
        }
        Value::Number(num) => {
            let raw = num.to_string();
            if raw.contains('.') || raw.contains('e') || raw.contains('E') {
                let parsed = num.as_f64().ok_or_else(|| JsonFormatError {
                    message: "invalid floating point number".to_owned(),
                })?;
                if parsed.is_nan() {
                    out.push_str("NaN");
                } else if parsed.is_infinite() {
                    if parsed.is_sign_negative() {
                        out.push_str("-Infinity");
                    } else {
                        out.push_str("Infinity");
                    }
                } else {
                    out.push_str(&float_repr(parsed));
                }
            } else {
                out.push_str(&raw);
            }
            Ok(())
        }
        Value::String(text) => {
            write_string(text, ensure_ascii, out);
            Ok(())
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_value(item, ensure_ascii, sort_keys, out)?;
            }
            out.push(']');
            Ok(())
        }
        Value::Object(map) => {
            out.push('{');
            if sort_keys {
                let mut entries: Vec<(&str, &Value)> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                for (idx, (key, val)) in entries.into_iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_string(key, ensure_ascii, out);
                    out.push_str(": ");
                    write_value(val, ensure_ascii, sort_keys, out)?;
                }
            } else {
                for (idx, (key, val)) in map.iter().enumerate() {
                    if idx > 0 {
                        out.push_str(", ");
                    }
                    write_string(key, ensure_ascii, out);
                    out.push_str(": ");
                    write_value(val, ensure_ascii, sort_keys, out)?;
                }
            }
            out.push('}');
            Ok(())
        }
    }
}

fn write_string(text: &str, ensure_ascii: bool, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if ensure_ascii && (c as u32) >= 0x7f => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
