use crate::{MAX_DEPTH, MAX_NODES};
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

pub fn within_scan_budget(input: &[u8]) -> bool {
    let (mut depth, mut marks, mut quoted, mut escaped) = (0usize, 0usize, false, false);
    for &byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    marks += 1;
                }
                b'}' | b']' => depth = depth.saturating_sub(1),
                b',' | b':' => marks += 1,
                _ => {}
            }
            if depth > MAX_DEPTH + 1 || marks > 2 * MAX_NODES {
                return false;
            }
        }
    }
    true
}

pub fn within_tree_budget(value: &Value) -> bool {
    let mut stack = vec![(value, 0)];
    let mut nodes = 0;
    while let Some((value, depth)) = stack.pop() {
        nodes += 1;
        let entries = match value {
            Value::Object(map) => 2 * map.len(),
            Value::Array(items) => items.len(),
            _ => 0,
        };
        if nodes + entries + stack.len() > MAX_NODES || depth > MAX_DEPTH {
            return false;
        }
        match value {
            Value::Object(map) => {
                nodes += map.len();
                stack.extend(map.values().map(|child| (child, depth + 1)));
            }
            Value::Array(items) => stack.extend(items.iter().map(|child| (child, depth + 1))),
            _ => {}
        }
    }
    true
}

enum FirstKey {
    Number,
    Name(String),
}

struct KeyVisitor;

impl<'de> Visitor<'de> for KeyVisitor {
    type Value = FirstKey;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object key or number marker")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<FirstKey, E> {
        if value == "$serde_json::private::Number" {
            Ok(FirstKey::Number)
        } else {
            Err(E::custom("invalid number marker"))
        }
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<FirstKey, D::Error> {
        String::deserialize(deserializer).map(FirstKey::Name)
    }
}

impl<'de> DeserializeSeed<'de> for KeyVisitor {
    type Value = FirstKey;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<FirstKey, D::Error> {
        deserializer.deserialize_newtype_struct("strict_key", self)
    }
}

#[derive(Clone, Copy)]
struct JsonVisitor {
    unique_keys: bool,
}

impl<'de> DeserializeSeed<'de> for JsonVisitor {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite float"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut entries = Map::new();
        match map.next_key_seed(KeyVisitor)? {
            None => return Ok(Value::Object(entries)),
            Some(FirstKey::Number) => {
                let token: String = map.next_value()?;
                let number: Number = token.parse().map_err(de::Error::custom)?;
                if token.contains(['.', 'e', 'E']) && number.as_f64().is_none_or(|n| !n.is_finite())
                {
                    return Err(de::Error::custom("non-finite float"));
                }
                return Ok(Value::Number(number));
            }
            Some(FirstKey::Name(key)) => entries.insert(key, map.next_value_seed(self)?),
        };
        while let Some((key, value)) = map.next_entry_seed(StringSeed, self)? {
            if entries.insert(key, value).is_some() && self.unique_keys {
                return Err(de::Error::custom("duplicate JSON object key"));
            }
        }
        Ok(Value::Object(entries))
    }
}

struct StringSeed;

impl<'de> DeserializeSeed<'de> for StringSeed {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        String::deserialize(deserializer)
    }
}

fn parse_with_keys(input: &[u8], unique_keys: bool) -> serde_json::Result<Value> {
    let mut parser = serde_json::Deserializer::from_slice(input);
    let value = JsonVisitor { unique_keys }.deserialize(&mut parser)?;
    parser.end()?;
    Ok(value)
}

pub fn parse(input: &[u8]) -> serde_json::Result<Value> {
    parse_with_keys(input, true)
}

pub fn parse_embedded(input: &[u8]) -> Option<Value> {
    within_scan_budget(input)
        .then(|| parse_with_keys(input, false).ok())
        .flatten()
        .filter(within_tree_budget)
}
