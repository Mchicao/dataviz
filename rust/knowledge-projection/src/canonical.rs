use crate::protocol::ProjectionError;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::Instant;

const DEFAULT_MAX_CANONICAL_BYTES: usize = 128 * 1024 * 1024;
const NUMBER_SENTINEL_KEY: &str = "$serde_json::private::Number";

pub struct StrictJson(pub Value);

struct StrictValueVisitor;

enum StrictKey {
    NumberSentinel,
    ObjectKey(String),
}

struct StrictKeyVisitor;

impl<'de> Visitor<'de> for StrictKeyVisitor {
    type Value = StrictKey;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object key or internal number marker")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value == NUMBER_SENTINEL_KEY {
            Ok(StrictKey::NumberSentinel)
        } else {
            Err(de::Error::custom("unexpected raw key string"))
        }
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(StrictKey::ObjectKey)
    }
}

struct StrictKeySeed;

impl<'de> de::DeserializeSeed<'de> for StrictKeySeed {
    type Value = StrictKey;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_newtype_struct("strict_json_key", StrictKeyVisitor)
    }
}

struct StrictObjectKeySeed;

impl<'de> de::DeserializeSeed<'de> for StrictObjectKeySeed {
    type Value = String;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)
    }
}

struct StrictValueSeed;

impl<'de> de::DeserializeSeed<'de> for StrictValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor)
    }
}

fn parse_checked_number<E: de::Error>(token: &str) -> Result<Number, E> {
    let number: Number = token
        .parse()
        .map_err(|_| de::Error::custom("invalid JSON number"))?;
    if is_float_token(token) {
        let parsed: f64 = token
            .parse()
            .map_err(|_| de::Error::custom("invalid JSON float"))?;
        if !parsed.is_finite() {
            return Err(de::Error::custom("non-finite JSON float"));
        }
    }
    Ok(number)
}

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a valid JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("non-finite JSON number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(StrictValueSeed)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let Some(first_key) = map.next_key_seed(StrictKeySeed)? else {
            return Ok(Value::Object(Map::new()));
        };
        match first_key {
            StrictKey::NumberSentinel => {
                let token: String = map.next_value()?;
                if map.next_key_seed(StrictKeySeed)?.is_some() {
                    return Err(de::Error::custom("unexpected trailing key in number"));
                }
                Ok(Value::Number(parse_checked_number(&token)?))
            }
            StrictKey::ObjectKey(key) => {
                let mut entries = Map::new();
                let first_value = map.next_value_seed(StrictValueSeed)?;
                entries.insert(key, first_value);
                while let Some((next_key, value)) =
                    map.next_entry_seed(StrictObjectKeySeed, StrictValueSeed)?
                {
                    if entries.contains_key(&next_key) {
                        return Err(de::Error::custom("duplicate JSON object key"));
                    }
                    entries.insert(next_key, value);
                }
                Ok(Value::Object(entries))
            }
        }
    }
}

impl<'de> Deserialize<'de> for StrictJson {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer
            .deserialize_any(StrictValueVisitor)
            .map(StrictJson)
    }
}

pub fn parse_strict_json(input: &[u8]) -> Result<Value, ProjectionError> {
    let mut deserializer = serde_json::Deserializer::from_slice(input);
    let StrictJson(value) = StrictJson::deserialize(&mut deserializer)
        .map_err(|_| ProjectionError::invalid("malformed_json", "request JSON is invalid"))?;
    deserializer
        .end()
        .map_err(|_| ProjectionError::invalid("trailing_json", "request contains trailing data"))?;
    Ok(value)
}

pub fn drop_value_iterative(root: Value) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            Value::Array(items) => {
                for item in items {
                    if matches!(item, Value::Array(_) | Value::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            Value::Object(entries) => {
                for (_, item) in entries {
                    if matches!(item, Value::Array(_) | Value::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn is_float_token(token: &str) -> bool {
    token.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'))
}

pub fn python_repr_f64(value: f64) -> String {
    let value = if value.is_finite() {
        value
    } else if value < 0.0 {
        -0.0
    } else {
        0.0
    };
    dataviz_pycompat::float_repr(value)
}

trait CanonicalSink {
    fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), ProjectionError>;
}

struct Sha256Sink {
    hasher: Sha256,
    bytes_written: usize,
    max_bytes: usize,
}

impl Sha256Sink {
    fn new(max_bytes: usize) -> Self {
        Self {
            hasher: Sha256::new(),
            bytes_written: 0,
            max_bytes,
        }
    }

    fn finalize_hex(self) -> String {
        hex::encode(self.hasher.finalize())
    }
}

impl CanonicalSink for Sha256Sink {
    fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), ProjectionError> {
        let next = self.bytes_written.saturating_add(bytes.len());
        if next > self.max_bytes {
            return Err(ProjectionError::bounds(
                "memory_budget",
                "canonical encoding exceeded byte budget",
            ));
        }
        self.bytes_written = next;
        self.hasher.update(bytes);
        Ok(())
    }
}

struct DualSha256Sink<'a> {
    primary: &'a mut Sha256Sink,
    secondary: &'a mut Sha256Sink,
}

impl CanonicalSink for DualSha256Sink<'_> {
    fn push_bytes(&mut self, bytes: &[u8]) -> Result<(), ProjectionError> {
        self.primary.push_bytes(bytes)?;
        self.secondary.push_bytes(bytes)
    }
}

fn write_json_string_to_sink<S: CanonicalSink>(
    sink: &mut S,
    text: &str,
) -> Result<(), ProjectionError> {
    sink.push_bytes(b"\"")?;
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut esc_buf: [u8; 6];
    for (idx, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0x08 => b"\\b",
            0x09 => b"\\t",
            0x0a => b"\\n",
            0x0c => b"\\f",
            0x0d => b"\\r",
            0x00..=0x1f => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                esc_buf = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(b >> 4) as usize],
                    HEX[(b & 0x0f) as usize],
                ];
                &esc_buf
            }
            _ => continue,
        };
        if idx > start {
            sink.push_bytes(&bytes[start..idx])?;
        }
        sink.push_bytes(esc)?;
        start = idx + 1;
    }
    if start < bytes.len() {
        sink.push_bytes(&bytes[start..])?;
    }
    sink.push_bytes(b"\"")
}

enum CanonicalFrame<'a> {
    Value(&'a Value),
    Array {
        items: &'a [Value],
        index: usize,
    },
    Object {
        entries: Vec<(&'a str, &'a Value)>,
        index: usize,
    },
}

fn check_step(
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
) -> Result<(), ProjectionError> {
    *work_units = work_units.saturating_add(1);
    if *work_units > max_work_units {
        return Err(ProjectionError::bounds(
            "work_budget_exceeded",
            "canonicalization exceeded work unit budget",
        ));
    }
    if *work_units & 1023 == 0 && Instant::now() >= deadline {
        return Err(ProjectionError::bounds(
            "deadline_exceeded",
            "canonicalization exceeded deadline",
        ));
    }
    Ok(())
}

fn stream_canonical_value<S: CanonicalSink>(
    sink: &mut S,
    root: &Value,
    spaced: bool,
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
) -> Result<(), ProjectionError> {
    let item_sep: &[u8] = if spaced { b", " } else { b"," };
    let kv_sep: &[u8] = if spaced { b": " } else { b":" };
    let mut stack = vec![CanonicalFrame::Value(root)];

    while let Some(frame) = stack.pop() {
        match frame {
            CanonicalFrame::Value(value) => {
                check_step(deadline, work_units, max_work_units)?;
                match value {
                    Value::Null => sink.push_bytes(b"null")?,
                    Value::Bool(true) => sink.push_bytes(b"true")?,
                    Value::Bool(false) => sink.push_bytes(b"false")?,
                    Value::Number(number) => {
                        let token = number.as_str();
                        if token == "-0" {
                            sink.push_bytes(b"0")?;
                        } else if is_float_token(token) {
                            let parsed: f64 = token.parse().map_err(|_| {
                                ProjectionError::invalid("invalid_number", "invalid float token")
                            })?;
                            if !parsed.is_finite() {
                                return Err(ProjectionError::invalid(
                                    "nonfinite_number",
                                    "non-finite float token is rejected",
                                ));
                            }
                            sink.push_bytes(python_repr_f64(parsed).as_bytes())?;
                        } else {
                            sink.push_bytes(token.as_bytes())?;
                        }
                    }
                    Value::String(text) => write_json_string_to_sink(sink, text)?,
                    Value::Array(items) => {
                        sink.push_bytes(b"[")?;
                        if items.is_empty() {
                            sink.push_bytes(b"]")?;
                        } else {
                            stack.push(CanonicalFrame::Array { items, index: 0 });
                        }
                    }
                    Value::Object(entries) => {
                        sink.push_bytes(b"{")?;
                        if entries.is_empty() {
                            sink.push_bytes(b"}")?;
                        } else {
                            let mut sorted: Vec<(&str, &Value)> =
                                entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
                            sorted.sort_by(|left, right| left.0.cmp(right.0));
                            stack.push(CanonicalFrame::Object {
                                entries: sorted,
                                index: 0,
                            });
                        }
                    }
                }
            }
            CanonicalFrame::Array { items, index } => {
                if index >= items.len() {
                    sink.push_bytes(b"]")?;
                } else {
                    if index > 0 {
                        sink.push_bytes(item_sep)?;
                    }
                    let next_item = &items[index];
                    stack.push(CanonicalFrame::Array {
                        items,
                        index: index + 1,
                    });
                    stack.push(CanonicalFrame::Value(next_item));
                }
            }
            CanonicalFrame::Object { entries, index } => {
                if index >= entries.len() {
                    sink.push_bytes(b"}")?;
                } else {
                    let (key, val) = entries[index];
                    if index > 0 {
                        sink.push_bytes(item_sep)?;
                    }
                    write_json_string_to_sink(sink, key)?;
                    sink.push_bytes(kv_sep)?;
                    stack.push(CanonicalFrame::Object {
                        entries,
                        index: index + 1,
                    });
                    stack.push(CanonicalFrame::Value(val));
                }
            }
        }
    }

    Ok(())
}

pub fn canonical_sha256_bounded(
    value: &Value,
    spaced: bool,
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
    max_bytes: usize,
) -> Result<String, ProjectionError> {
    let mut sink = Sha256Sink::new(max_bytes);
    stream_canonical_value(
        &mut sink,
        value,
        spaced,
        deadline,
        work_units,
        max_work_units,
    )?;
    Ok(sink.finalize_hex())
}

pub fn canonical_sha256(
    value: &Value,
    spaced: bool,
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
) -> Result<String, ProjectionError> {
    canonical_sha256_bounded(
        value,
        spaced,
        deadline,
        work_units,
        max_work_units,
        DEFAULT_MAX_CANONICAL_BYTES,
    )
}

pub fn canonical_pg_three_ir_sha256(
    semantic: &Value,
    presentation: &Value,
    interaction: &Value,
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
    max_bytes: usize,
) -> Result<String, ProjectionError> {
    check_step(deadline, work_units, max_work_units)?;
    let mut sink = Sha256Sink::new(max_bytes);
    sink.push_bytes(b"{\"interaction\":")?;
    stream_canonical_value(
        &mut sink,
        interaction,
        false,
        deadline,
        work_units,
        max_work_units,
    )?;
    sink.push_bytes(b",\"presentation\":")?;
    stream_canonical_value(
        &mut sink,
        presentation,
        false,
        deadline,
        work_units,
        max_work_units,
    )?;
    sink.push_bytes(b",\"semantic\":")?;
    stream_canonical_value(
        &mut sink,
        semantic,
        false,
        deadline,
        work_units,
        max_work_units,
    )?;
    sink.push_bytes(b"}")?;
    Ok(sink.finalize_hex())
}

pub fn canonical_entity_and_fields_sha256(
    entity_obj: &Map<String, Value>,
    fields: &[Value],
    deadline: Instant,
    work_units: &mut usize,
    max_work_units: usize,
    max_bytes: usize,
) -> Result<(String, Vec<String>), ProjectionError> {
    check_step(deadline, work_units, max_work_units)?;
    let mut entity_sink = Sha256Sink::new(max_bytes);
    let mut field_hashes = Vec::with_capacity(fields.len());
    let mut sorted: Vec<(&str, &Value)> = entity_obj.iter().map(|(k, v)| (k.as_str(), v)).collect();
    sorted.sort_by(|left, right| left.0.cmp(right.0));

    entity_sink.push_bytes(b"{")?;
    for (index, (key, value)) in sorted.into_iter().enumerate() {
        if index > 0 {
            entity_sink.push_bytes(b",")?;
        }
        write_json_string_to_sink(&mut entity_sink, key)?;
        entity_sink.push_bytes(b":")?;
        if key == "fields" {
            check_step(deadline, work_units, max_work_units)?;
            entity_sink.push_bytes(b"[")?;
            for (field_idx, field_val) in fields.iter().enumerate() {
                if field_idx > 0 {
                    entity_sink.push_bytes(b",")?;
                }
                let mut field_sink = Sha256Sink::new(max_bytes);
                let mut dual = DualSha256Sink {
                    primary: &mut entity_sink,
                    secondary: &mut field_sink,
                };
                stream_canonical_value(
                    &mut dual,
                    field_val,
                    false,
                    deadline,
                    work_units,
                    max_work_units,
                )?;
                field_hashes.push(field_sink.finalize_hex());
            }
            entity_sink.push_bytes(b"]")?;
        } else {
            stream_canonical_value(
                &mut entity_sink,
                value,
                false,
                deadline,
                work_units,
                max_work_units,
            )?;
        }
    }
    entity_sink.push_bytes(b"}")?;
    Ok((entity_sink.finalize_hex(), field_hashes))
}
