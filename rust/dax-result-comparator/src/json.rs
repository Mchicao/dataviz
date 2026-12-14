use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq)]
pub enum JVal {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
    Array(Vec<JVal>),
    Object(Vec<(String, JVal)>),
}

impl JVal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, JVal)]> {
        match self {
            Self::Object(pairs) => Some(pairs),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JVal]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JVal> {
        self.as_object()
            .and_then(|pairs| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v))
    }
}

pub struct Limits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_string: usize,
    pub max_items: usize,
    pub max_int_digits: usize,
}

enum Frame {
    Array(Vec<JVal>),
    Object(Vec<(String, JVal)>, HashSet<String>, Option<String>),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Value,
    ValueOrEnd,
    KeyOrEnd,
    Key,
    CommaOrEnd,
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    limits: &'a Limits,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Result<u8, &'static str> {
        self.bytes.get(self.pos).copied().ok_or("json_truncated")
    }

    fn hex4(&mut self) -> Result<u32, &'static str> {
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("json_truncated")?;
        let mut value = 0u32;
        for byte in digits {
            let digit = (*byte as char).to_digit(16).ok_or("json_bad_escape")?;
            value = value * 16 + digit;
        }
        self.pos += 4;
        Ok(value)
    }

    fn string(&mut self) -> Result<String, &'static str> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(byte) = self.bytes.get(self.pos) {
                if *byte == b'"' || *byte == b'\\' || *byte < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            let chunk =
                std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "json_utf8")?;
            out.push_str(chunk);
            if out.len() > self.limits.max_string {
                return Err("json_string_budget");
            }
            match self.peek()? {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let escape = self.peek()?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let scalar = if (0xd800..0xdc00).contains(&first) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err("json_lone_surrogate");
                                }
                                self.pos += 2;
                                let second = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&second) {
                                    return Err("json_lone_surrogate");
                                }
                                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                            } else if (0xdc00..0xe000).contains(&first) {
                                return Err("json_lone_surrogate");
                            } else {
                                first
                            };
                            out.push(char::from_u32(scalar).ok_or("json_bad_escape")?);
                        }
                        _ => return Err("json_bad_escape"),
                    }
                    if out.len() > self.limits.max_string {
                        return Err("json_string_budget");
                    }
                }
                _ => return Err("json_control_character"),
            }
        }
    }

    fn digits(&mut self) -> Result<(), &'static str> {
        let start = self.pos;
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err("json_bad_number");
        }
        Ok(())
    }

    fn number(&mut self) -> Result<JVal, &'static str> {
        let start = self.pos;
        if self.peek()? == b'-' {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => self.digits()?,
            _ => return Err("json_bad_number"),
        }
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "json_utf8")?;
        if is_float {
            if text.len() > self.limits.max_int_digits + 128 {
                return Err("json_number_budget");
            }
            let mut val: f64 = serde_json::from_str(text).map_err(|_| "json_bad_number")?;
            if !val.is_finite() {
                return Err("json_nonfinite_number");
            }
            if val == 0.0 && text.starts_with('-') {
                val = -0.0;
            }
            Ok(JVal::Float(val))
        } else {
            let digits = text.strip_prefix('-').unwrap_or(text);
            if digits.len() > self.limits.max_int_digits {
                return Err("json_number_budget");
            }
            if text == "-0" {
                Ok(JVal::Int("0".to_owned()))
            } else {
                Ok(JVal::Int(text.to_owned()))
            }
        }
    }

    fn literal(&mut self, word: &[u8], value: JVal) -> Result<JVal, &'static str> {
        if self.bytes.get(self.pos..self.pos + word.len()) == Some(word) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err("json_bad_literal")
        }
    }
}

fn deliver(
    stack: &mut [Frame],
    value: JVal,
    result: &mut Option<JVal>,
    state: &mut State,
    max_items: usize,
) -> Result<(), &'static str> {
    match stack.last_mut() {
        None => *result = Some(value),
        Some(Frame::Array(items)) => {
            if items.len() >= max_items {
                return Err("json_collection_budget");
            }
            items.push(value);
            *state = State::CommaOrEnd;
        }
        Some(Frame::Object(pairs, seen, pending_key)) => {
            if pairs.len() >= max_items {
                return Err("json_collection_budget");
            }
            let key = pending_key.take().ok_or("json_internal")?;
            if !seen.insert(key.clone()) {
                return Err("json_duplicate_key");
            }
            pairs.push((key, value));
            *state = State::CommaOrEnd;
        }
    }
    Ok(())
}

pub fn parse(bytes: &[u8], limits: &Limits) -> Result<JVal, &'static str> {
    std::str::from_utf8(bytes).map_err(|_| "json_utf8")?;
    let mut parser = Parser {
        bytes,
        pos: 0,
        limits,
    };
    let mut stack: Vec<Frame> = Vec::new();
    let mut result: Option<JVal> = None;
    let mut state = State::Value;
    let mut count = 0usize;
    while result.is_none() {
        parser.skip_ws();
        let byte = parser.peek()?;
        let mut produced: Option<JVal> = None;
        match state {
            State::Value | State::ValueOrEnd => {
                if state == State::ValueOrEnd && byte == b']' {
                    parser.pos += 1;
                    let Some(Frame::Array(items)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(JVal::Array(items));
                } else {
                    count += 1;
                    if count > limits.max_nodes {
                        return Err("json_node_budget");
                    }
                    match byte {
                        b'{' | b'[' => {
                            if stack.len() >= limits.max_depth {
                                return Err("json_depth_budget");
                            }
                            parser.pos += 1;
                            if byte == b'{' {
                                stack.push(Frame::Object(Vec::new(), HashSet::new(), None));
                                state = State::KeyOrEnd;
                            } else {
                                stack.push(Frame::Array(Vec::new()));
                                state = State::ValueOrEnd;
                            }
                        }
                        b'"' => produced = Some(JVal::Str(parser.string()?)),
                        b't' => produced = Some(parser.literal(b"true", JVal::Bool(true))?),
                        b'f' => produced = Some(parser.literal(b"false", JVal::Bool(false))?),
                        b'n' => produced = Some(parser.literal(b"null", JVal::Null)?),
                        b'-' | b'0'..=b'9' => produced = Some(parser.number()?),
                        _ => return Err("json_unexpected_token"),
                    }
                }
            }
            State::KeyOrEnd | State::Key => {
                if state == State::KeyOrEnd && byte == b'}' {
                    parser.pos += 1;
                    let Some(Frame::Object(pairs, _, _)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(JVal::Object(pairs));
                } else if byte == b'"' {
                    let key = parser.string()?;
                    parser.skip_ws();
                    if parser.peek()? != b':' {
                        return Err("json_unexpected_token");
                    }
                    parser.pos += 1;
                    let Some(Frame::Object(_, _, pending)) = stack.last_mut() else {
                        return Err("json_internal");
                    };
                    *pending = Some(key);
                    state = State::Value;
                } else {
                    return Err("json_unexpected_token");
                }
            }
            State::CommaOrEnd => match (byte, stack.last()) {
                (b',', Some(Frame::Array(_))) => {
                    parser.pos += 1;
                    state = State::Value;
                }
                (b',', Some(Frame::Object(..))) => {
                    parser.pos += 1;
                    state = State::Key;
                }
                (b']', Some(Frame::Array(_))) => {
                    parser.pos += 1;
                    let Some(Frame::Array(items)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(JVal::Array(items));
                }
                (b'}', Some(Frame::Object(..))) => {
                    parser.pos += 1;
                    let Some(Frame::Object(pairs, _, _)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(JVal::Object(pairs));
                }
                _ => return Err("json_unexpected_token"),
            },
        }
        if let Some(value) = produced {
            deliver(&mut stack, value, &mut result, &mut state, limits.max_items)?;
        }
    }
    parser.skip_ws();
    if parser.pos != bytes.len() {
        return Err("json_trailing_data");
    }
    result.ok_or("json_internal")
}

pub fn write_jval(value: &JVal, out: &mut Vec<u8>, max_bytes: usize) -> Result<(), &'static str> {
    match value {
        JVal::Null => out.extend_from_slice(b"null"),
        JVal::Bool(true) => out.extend_from_slice(b"true"),
        JVal::Bool(false) => out.extend_from_slice(b"false"),
        JVal::Int(raw) => out.extend_from_slice(raw.as_bytes()),
        JVal::Float(num) => {
            if !num.is_finite() {
                return Err("json_nonfinite_number");
            }
            serde_json::to_writer(&mut *out, num).map_err(|_| "json_serialize")?;
        }
        JVal::Str(text) => {
            serde_json::to_writer(&mut *out, text).map_err(|_| "json_serialize")?;
        }
        JVal::Array(items) => {
            out.push(b'[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                write_jval(item, out, max_bytes)?;
                if out.len() > max_bytes {
                    return Err("output_budget");
                }
            }
            out.push(b']');
        }
        JVal::Object(pairs) => {
            out.push(b'{');
            for (idx, (key, val)) in pairs.iter().enumerate() {
                if idx > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key).map_err(|_| "json_serialize")?;
                out.push(b':');
                write_jval(val, out, max_bytes)?;
                if out.len() > max_bytes {
                    return Err("output_budget");
                }
            }
            out.push(b'}');
        }
    }
    if out.len() > max_bytes {
        return Err("output_budget");
    }
    Ok(())
}
