use crate::{MAX_BYTES, MAX_DEPTH, MAX_NODES, MAX_STRING, Result};
use serde_json::{Map, Number, Value};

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
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Result<u8> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "invalid JSON".into())
    }

    fn hex4(&mut self) -> Result<u32> {
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("invalid JSON")?;
        let mut value = 0u32;
        for byte in digits {
            let digit = (*byte as char).to_digit(16).ok_or("invalid escape")?;
            value = value * 16 + digit;
        }
        self.pos += 4;
        Ok(value)
    }

    fn string(&mut self) -> Result<String> {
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
            let chunk = std::str::from_utf8(&self.bytes[start..self.pos])?;
            out.push_str(chunk);
            if out.len() > MAX_STRING {
                return Err("string bound".into());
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
                                    return Err("lone surrogate".into());
                                }
                                self.pos += 2;
                                let second = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&second) {
                                    return Err("lone surrogate".into());
                                }
                                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                            } else if (0xdc00..0xe000).contains(&first) {
                                return Err("lone surrogate".into());
                            } else {
                                first
                            };
                            out.push(char::from_u32(scalar).ok_or("invalid escape")?);
                        }
                        _ => return Err("invalid escape".into()),
                    }
                    if out.len() > MAX_STRING {
                        return Err("string bound".into());
                    }
                }
                _ => return Err("control character".into()),
            }
        }
    }

    fn digits(&mut self) -> Result<()> {
        let start = self.pos;
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err("invalid number".into());
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value> {
        let start = self.pos;
        if self.peek()? == b'-' {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => self.digits()?,
            _ => return Err("invalid number".into()),
        }
        if matches!(self.bytes.get(self.pos), Some(b'.' | b'e' | b'E')) {
            return Err("integer number required".into());
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])?;
        let number = if text.starts_with('-') {
            Number::from(text.parse::<i64>().map_err(|_| "integer number required")?)
        } else {
            Number::from(text.parse::<u64>().map_err(|_| "integer number required")?)
        };
        Ok(Value::Number(number))
    }

    fn literal(&mut self, word: &[u8], value: Value) -> Result<Value> {
        if self.bytes.get(self.pos..self.pos + word.len()) == Some(word) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err("invalid JSON".into())
        }
    }
}

fn deliver(
    stack: &mut [Frame],
    value: Value,
    result: &mut Option<Value>,
    state: &mut State,
) -> Result<()> {
    match stack.last_mut() {
        None => *result = Some(value),
        Some(Frame::Array(items)) => {
            items.push(value);
            *state = State::CommaOrEnd;
        }
        Some(Frame::Object(map, key)) => {
            let key = key.take().ok_or("invalid object")?;
            if map.len() >= MAX_NODES || map.contains_key(&key) {
                return Err("invalid object".into());
            }
            map.insert(key, value);
            *state = State::CommaOrEnd;
        }
    }
    Ok(())
}

pub fn preflight(input: &[u8]) -> Result<()> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err("byte bound".into());
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    for byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth += 1;
                nodes += 1;
            }
            b'}' | b']' => depth = depth.checked_sub(1).ok_or("invalid nesting")?,
            b',' | b':' => nodes += 1,
            _ => {}
        }
        if depth > MAX_DEPTH || nodes > MAX_NODES {
            return Err("structural bound".into());
        }
    }
    if quoted || depth != 0 {
        return Err("invalid JSON".into());
    }
    Ok(())
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    std::str::from_utf8(input)?;
    let mut parser = Parser {
        bytes: input,
        pos: 0,
    };
    let mut stack: Vec<Frame> = Vec::new();
    let mut result: Option<Value> = None;
    let mut state = State::Value;
    let mut count = 0_usize;
    while result.is_none() {
        parser.skip_ws();
        let byte = parser.peek()?;
        let mut produced: Option<Value> = None;
        match state {
            State::Value | State::ValueOrEnd => {
                if state == State::ValueOrEnd && byte == b']' {
                    parser.pos += 1;
                    let Some(Frame::Array(items)) = stack.pop() else {
                        return Err("invalid JSON".into());
                    };
                    produced = Some(Value::Array(items));
                } else {
                    count += 1;
                    if count > MAX_NODES {
                        return Err("structural bound".into());
                    }
                    match byte {
                        b'{' | b'[' => {
                            if stack.len() >= MAX_DEPTH {
                                return Err("structural bound".into());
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
                        _ => return Err("invalid JSON".into()),
                    }
                }
            }
            State::KeyOrEnd | State::Key => {
                if state == State::KeyOrEnd && byte == b'}' {
                    parser.pos += 1;
                    let Some(Frame::Object(map, _)) = stack.pop() else {
                        return Err("invalid JSON".into());
                    };
                    produced = Some(Value::Object(map));
                } else if byte == b'"' {
                    let key = parser.string()?;
                    parser.skip_ws();
                    if parser.peek()? != b':' {
                        return Err("invalid JSON".into());
                    }
                    parser.pos += 1;
                    let Some(Frame::Object(_, pending)) = stack.last_mut() else {
                        return Err("invalid JSON".into());
                    };
                    *pending = Some(key);
                    state = State::Value;
                } else {
                    return Err("invalid JSON".into());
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
                        return Err("invalid JSON".into());
                    };
                    produced = Some(Value::Array(items));
                }
                (b'}', Some(Frame::Object(..))) => {
                    parser.pos += 1;
                    let Some(Frame::Object(map, _)) = stack.pop() else {
                        return Err("invalid JSON".into());
                    };
                    produced = Some(Value::Object(map));
                }
                _ => return Err("invalid JSON".into()),
            },
        }
        if let Some(value) = produced {
            deliver(&mut stack, value, &mut result, &mut state)?;
        }
    }
    parser.skip_ws();
    if parser.pos != input.len() {
        return Err("invalid JSON".into());
    }
    result.ok_or_else(|| "invalid JSON".into())
}
