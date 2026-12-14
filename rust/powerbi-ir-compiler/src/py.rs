pub use dataviz_pycompat::{is_space as is_py_space, strip};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Instant;

#[derive(Debug)]
pub enum Fail {
    Py {
        class: &'static str,
        message: String,
    },
    Reject(&'static str),
}

pub type Res<T> = Result<T, Fail>;

pub fn value_error(message: impl Into<String>) -> Fail {
    Fail::Py {
        class: "ValueError",
        message: message.into(),
    }
}

pub fn dax_error(code: impl Into<String>) -> Fail {
    Fail::Py {
        class: "DaxEngineError",
        message: code.into(),
    }
}

pub fn reject<T>(code: &'static str) -> Res<T> {
    Err(Fail::Reject(code))
}

pub struct Work {
    remaining: u64,
    deadline: Instant,
    ticks: u32,
}

impl Work {
    pub fn new(budget: u64, deadline: Instant) -> Self {
        Self {
            remaining: budget,
            deadline,
            ticks: 0,
        }
    }

    pub fn tick(&mut self) -> Res<()> {
        if self.remaining == 0 {
            return reject("work_budget");
        }
        self.remaining -= 1;
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks.is_multiple_of(256) && Instant::now() > self.deadline {
            return reject("deadline");
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Tables {
    pub fold: HashMap<char, String>,
    pub lower: HashMap<char, String>,
    pub escapes: HashMap<char, String>,
    pub digits: HashMap<char, char>,
}

impl Tables {
    pub fn casefold(&self, value: &str) -> Res<String> {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else {
                out.push_str(
                    self.fold
                        .get(&c)
                        .ok_or(Fail::Reject("casefold_table_miss"))?,
                );
            }
        }
        Ok(out)
    }

    pub fn lower(&self, value: &str) -> Res<String> {
        let mut out = String::with_capacity(value.len());
        for c in value.chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else if c == '\u{3a3}' {
                return reject("final_sigma_lower");
            } else {
                out.push_str(self.lower.get(&c).ok_or(Fail::Reject("lower_table_miss"))?);
            }
        }
        Ok(out)
    }

    pub fn repr(&self, value: &str) -> String {
        let quote = if value.contains('\'') && !value.contains('"') {
            '"'
        } else {
            '\''
        };
        let mut out = String::with_capacity(value.len() + 2);
        out.push(quote);
        for c in value.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c == quote => {
                    out.push('\\');
                    out.push(c);
                }
                c => {
                    if let Some(escaped) = self.escapes.get(&c) {
                        out.push_str(escaped);
                    } else if c.is_ascii_control() {
                        out.push_str(&format!("\\x{:02x}", c as u32));
                    } else {
                        out.push(c);
                    }
                }
            }
        }
        out.push(quote);
        out
    }

    pub fn ascii_digit(&self, c: char) -> Option<char> {
        if c.is_ascii_digit() {
            Some(c)
        } else {
            self.digits.get(&c).copied()
        }
    }
}

pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains('.') || text.contains('e') || text.contains('E') {
                text.parse::<f64>().map(|v| v != 0.0).unwrap_or(true)
            } else {
                !text
                    .trim_start_matches('-')
                    .trim_start_matches('0')
                    .is_empty()
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn py_str(value: &Value) -> Res<String> {
    match value {
        Value::Null => Ok("None".to_owned()),
        Value::Bool(true) => Ok("True".to_owned()),
        Value::Bool(false) => Ok("False".to_owned()),
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        _ => reject("unsupported_str_value"),
    }
}
