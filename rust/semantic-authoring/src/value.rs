use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;

pub type Object = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Rejected,
    Invalid,
    Bounds,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Rejected => "rejected",
            Status::Invalid => "invalid",
            Status::Bounds => "bounds",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    pub status: Status,
    pub code: &'static str,
    pub message: String,
}

impl EngineError {
    pub fn rejected(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Rejected,
            code,
            message: message.into(),
        }
    }

    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Invalid,
            code,
            message: message.into(),
        }
    }

    pub fn bounds(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: Status::Bounds,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}: {}",
            self.status.as_str(),
            self.code,
            self.message
        )
    }
}

impl std::error::Error for EngineError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Equality {
    Strict,
    Python,
}

pub fn values_equal(left: &Value, right: &Value, mode: Equality) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => numbers_equal(a.as_str(), b.as_str()),
        (Value::Bool(flag), Value::Number(number)) | (Value::Number(number), Value::Bool(flag)) => {
            mode == Equality::Python
                && numbers_equal(if *flag { "1" } else { "0" }, number.as_str())
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| values_equal(x, y, mode))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, x)| b.get(key).is_some_and(|y| values_equal(x, y, mode)))
        }
        _ => false,
    }
}

pub fn is_integer_text(text: &str) -> bool {
    !text.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E'))
}

pub fn normalized_integer(text: &str) -> &str {
    match text.strip_prefix('-') {
        Some(digits) if digits.bytes().all(|byte| byte == b'0') => digits,
        _ => text,
    }
}

fn integral_float_text(text: &str) -> Option<String> {
    let value: f64 = text.parse().ok()?;
    if !value.is_finite() || value.fract() != 0.0 {
        return None;
    }
    let rendered = format!("{value:.0}");
    Some(normalized_integer(&rendered).to_owned())
}

fn numbers_equal(left: &str, right: &str) -> bool {
    match (is_integer_text(left), is_integer_text(right)) {
        (true, true) => normalized_integer(left) == normalized_integer(right),
        (false, false) => match (left.parse::<f64>(), right.parse::<f64>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        (true, false) => {
            integral_float_text(right).is_some_and(|value| value == normalized_integer(left))
        }
        (false, true) => {
            integral_float_text(left).is_some_and(|value| value == normalized_integer(right))
        }
    }
}

pub fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

pub fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if is_integer_text(number.as_str()) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn python_printable(character: char) -> bool {
    let code = character as u32;
    !(character.is_control()
        || code == 0xad
        || (0x2028..=0x2029).contains(&code)
        || (0xd800..=0xdfff).contains(&code)
        || (character != ' ' && character.is_whitespace())
        || (0x200b..=0x200f).contains(&code)
        || (0x202a..=0x202e).contains(&code)
        || (0x2060..=0x2064).contains(&code)
        || code == 0xfeff
        || (0xe000..=0xf8ff).contains(&code))
}

pub fn py_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut rendered = String::with_capacity(text.len() + 2);
    rendered.push(quote);
    for character in text.chars() {
        match character {
            '\\' => rendered.push_str("\\\\"),
            '\n' => rendered.push_str("\\n"),
            '\r' => rendered.push_str("\\r"),
            '\t' => rendered.push_str("\\t"),
            _ if character == quote => {
                rendered.push('\\');
                rendered.push(character);
            }
            _ if python_printable(character) => rendered.push(character),
            _ => {
                let code = character as u32;
                if code <= 0xff {
                    rendered.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    rendered.push_str(&format!("\\u{code:04x}"));
                } else {
                    rendered.push_str(&format!("\\U{code:08x}"));
                }
            }
        }
    }
    rendered.push(quote);
    rendered
}

pub fn py_float(text: &str) -> String {
    let Ok(value) = text.parse::<f64>() else {
        return text.to_owned();
    };
    if value.is_infinite() {
        return if value > 0.0 {
            "inf".to_owned()
        } else {
            "-inf".to_owned()
        };
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if (-4..16).contains(&exponent) {
        let point = exponent + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat(point.unsigned_abs() as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            let (whole, fraction) = digits.split_at(point as usize);
            format!("{whole}.{fraction}")
        };
        format!("{sign}{body}")
    } else {
        let (first, rest) = digits.split_at(1);
        let fraction = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let exponent_sign = if exponent < 0 { '-' } else { '+' };
        format!(
            "{sign}{first}{fraction}e{exponent_sign}{:02}",
            exponent.unsigned_abs()
        )
    }
}

pub fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) if is_integer_text(number.as_str()) => {
            normalized_integer(number.as_str()).to_owned()
        }
        Value::Number(number) => py_float(number.as_str()),
        Value::String(text) => py_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, item)| format!("{}: {}", py_str(key), py_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub fn py_tuple(items: &[Value]) -> String {
    let body = items.iter().map(py_repr).collect::<Vec<_>>().join(", ");
    if items.len() == 1 {
        format!("({body},)")
    } else {
        format!("({body})")
    }
}

pub fn py_str_list<S: AsRef<str>>(items: &[S]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|item| py_str(item.as_ref()))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

pub fn sorted_py_list(items: &[&str]) -> String {
    let mut sorted = items.to_vec();
    sorted.sort_unstable();
    py_str_list(&sorted)
}

pub fn python_isspace(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

pub fn python_strip_is_empty(text: &str) -> bool {
    text.chars().all(python_isspace)
}

pub fn check_keys(object: &Object, allowed: &[&str], label: &str) -> Result<(), String> {
    let mut unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !allowed.contains(key))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    unknown.sort_unstable();
    Err(format!(
        "unknown {label} field(s): {}",
        py_str_list(&unknown)
    ))
}

pub fn required_str(object: &Object, key: &str, label: &str) -> Result<String, String> {
    match object.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{label} {key} must be a string")),
        None => Err(format!("{label} {key} is required")),
    }
}

pub fn optional_str(object: &Object, key: &str, label: &str) -> Result<String, String> {
    match object.get(key) {
        None => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{label} {key} must be a string")),
    }
}

pub fn optional_bool(
    object: &Object,
    key: &str,
    default: bool,
    label: &str,
) -> Result<bool, String> {
    match object.get(key) {
        None => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(format!("{label} {key} must be a boolean")),
    }
}

pub fn string_list(object: &Object, key: &str, label: &str) -> Result<Vec<Value>, String> {
    let items = match object.get(key) {
        None => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(format!("{label} {key} must be a list")),
    };
    if items.iter().any(|item| !item.is_string()) {
        return Err(format!("{label} {key} items must be strings"));
    }
    Ok(items.clone())
}

pub fn text<'a>(object: &'a Value, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn ordered(entries: Vec<(&str, Value)>) -> Value {
    let mut object = Map::with_capacity(entries.len());
    for (key, value) in entries {
        object.insert(key.to_owned(), value);
    }
    Value::Object(object)
}

pub fn string(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub max_input_bytes: usize,
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_operations: usize,
    pub max_work: usize,
    pub max_output_bytes: usize,
}

pub const DEFAULT_BUDGET: Budget = Budget {
    max_input_bytes: 32 * 1024 * 1024,
    max_depth: 256,
    max_nodes: 2_000_000,
    max_operations: 4096,
    max_work: 8_000_000,
    max_output_bytes: 64 * 1024 * 1024,
};

pub fn prescan(bytes: &[u8], budget: &Budget) -> Result<(), EngineError> {
    if bytes.len() > budget.max_input_bytes {
        return Err(EngineError::bounds(
            "input_bytes",
            "request exceeds the input byte budget",
        ));
    }
    let (mut depth, mut nodes) = (0usize, 1usize);
    let (mut in_string, mut escaped) = (false, false);
    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                nodes += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                nodes += 1;
                if depth > budget.max_depth {
                    return Err(EngineError::bounds(
                        "depth",
                        "request exceeds the nesting depth budget",
                    ));
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' => nodes += 1,
            _ => {}
        }
        if nodes > budget.max_nodes {
            return Err(EngineError::bounds(
                "nodes",
                "request exceeds the node budget",
            ));
        }
    }
    Ok(())
}

pub struct Work {
    used: usize,
    limit: usize,
}

impl Work {
    pub fn new(limit: usize) -> Self {
        Self { used: 0, limit }
    }

    pub fn spend(&mut self, amount: usize) -> Result<(), EngineError> {
        self.used = self.used.saturating_add(amount);
        if self.used > self.limit {
            return Err(EngineError::bounds(
                "work",
                "request exceeds the analysis work budget",
            ));
        }
        Ok(())
    }
}

pub struct Keyed {
    items: Vec<Option<Value>>,
    index: HashMap<String, usize>,
}

impl Keyed {
    pub fn new(items: &[Value], key: &str) -> Self {
        let mut index = HashMap::with_capacity(items.len());
        for (position, item) in items.iter().enumerate() {
            index.insert(text(item, key).to_owned(), position);
        }
        Self {
            items: items.iter().cloned().map(Some).collect(),
            index,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.index
            .get(name)
            .and_then(|position| self.items[*position].as_ref())
    }

    pub fn set(&mut self, name: &str, item: Value) {
        match self.index.get(name) {
            Some(position) => self.items[*position] = Some(item),
            None => {
                self.index.insert(name.to_owned(), self.items.len());
                self.items.push(Some(item));
            }
        }
    }

    pub fn remove(&mut self, name: &str) {
        if let Some(position) = self.index.remove(name) {
            self.items[position] = None;
        }
    }

    pub fn into_items(self) -> Vec<Value> {
        self.items.into_iter().flatten().collect()
    }
}
