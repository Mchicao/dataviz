use serde_json::{Map, Number, Value};

pub struct Limits {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_string: usize,
}

enum Frame {
    Array(Vec<Value>),
    Object(Map<String, Value>, Option<String>),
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

    fn number(&mut self) -> Result<Value, &'static str> {
        let start = self.pos;
        if self.peek()? == b'-' {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => self.digits()?,
            _ => return Err("json_bad_number"),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "json_utf8")?;
        if text.len() > 4400 {
            return Err("json_number_budget");
        }
        serde_json::from_str::<Number>(text)
            .map(Value::Number)
            .map_err(|_| "json_bad_number")
    }

    fn literal(&mut self, word: &[u8], value: Value) -> Result<Value, &'static str> {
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
    value: Value,
    result: &mut Option<Value>,
    state: &mut State,
) -> Result<(), &'static str> {
    match stack.last_mut() {
        None => *result = Some(value),
        Some(Frame::Array(items)) => {
            items.push(value);
            *state = State::CommaOrEnd;
        }
        Some(Frame::Object(map, key)) => {
            let key = key.take().ok_or("json_internal")?;
            if map.contains_key(&key) {
                return Err("json_duplicate_key");
            }
            map.insert(key, value);
            *state = State::CommaOrEnd;
        }
    }
    Ok(())
}

pub fn parse(bytes: &[u8], limits: &Limits) -> Result<Value, &'static str> {
    std::str::from_utf8(bytes).map_err(|_| "json_utf8")?;
    let mut parser = Parser {
        bytes,
        pos: 0,
        limits,
    };
    let mut stack: Vec<Frame> = Vec::new();
    let mut result: Option<Value> = None;
    let mut state = State::Value;
    let mut count = 0usize;
    while result.is_none() {
        parser.skip_ws();
        let byte = parser.peek()?;
        let mut produced: Option<Value> = None;
        match state {
            State::Value | State::ValueOrEnd => {
                if state == State::ValueOrEnd && byte == b']' {
                    parser.pos += 1;
                    let Some(Frame::Array(items)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(Value::Array(items));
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
                                stack.push(Frame::Object(Map::new(), None));
                                state = State::KeyOrEnd;
                            } else {
                                stack.push(Frame::Array(Vec::new()));
                                state = State::ValueOrEnd;
                            }
                        }
                        b'"' => produced = Some(Value::String(parser.string()?)),
                        b't' => produced = Some(parser.literal(b"true", Value::Bool(true))?),
                        b'f' => produced = Some(parser.literal(b"false", Value::Bool(false))?),
                        b'n' => produced = Some(parser.literal(b"null", Value::Null)?),
                        b'-' | b'0'..=b'9' => produced = Some(parser.number()?),
                        _ => return Err("json_unexpected_token"),
                    }
                }
            }
            State::KeyOrEnd | State::Key => {
                if state == State::KeyOrEnd && byte == b'}' {
                    parser.pos += 1;
                    let Some(Frame::Object(map, _)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(Value::Object(map));
                } else if byte == b'"' {
                    let key = parser.string()?;
                    parser.skip_ws();
                    if parser.peek()? != b':' {
                        return Err("json_unexpected_token");
                    }
                    parser.pos += 1;
                    let Some(Frame::Object(_, pending)) = stack.last_mut() else {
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
                    produced = Some(Value::Array(items));
                }
                (b'}', Some(Frame::Object(..))) => {
                    parser.pos += 1;
                    let Some(Frame::Object(map, _)) = stack.pop() else {
                        return Err("json_internal");
                    };
                    produced = Some(Value::Object(map));
                }
                _ => return Err("json_unexpected_token"),
            },
        }
        if let Some(value) = produced {
            deliver(&mut stack, value, &mut result, &mut state)?;
        }
    }
    parser.skip_ws();
    if parser.pos != bytes.len() {
        return Err("json_trailing_data");
    }
    result.ok_or("json_internal")
}
