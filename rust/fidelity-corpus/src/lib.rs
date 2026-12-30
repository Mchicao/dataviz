use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dataviz_pycompat::strip;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Write};

pub const PROTOCOL: &str = "dataviz.fidelity_corpus.v1";
pub const CORPUS_SCHEMA_VERSION: &str = "2.0.0";
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_B64_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 64;
pub const MAX_STRING: usize = 16_384;
pub const MAX_FILES: usize = 4_096;
pub const MAX_ITEMS: usize = 8_192;

const SORTED_VISUAL_STATUSES: [&str; 4] = ["blocked", "missing", "not_evaluated", "observed"];
const REQUIRED_COMPLEXITIES_SORTED: [&str; 3] = ["complex", "medium", "simple"];
const REQUIRED_DIMENSIONS: [&str; 5] = [
    "numeric",
    "semantic",
    "visual",
    "interactive",
    "operational",
];
const RUNTIME_DIMENSIONS: [&str; 3] = ["visual", "interactive", "operational"];
const REQUIRED_FIDELITY_FIELDS: [&str; 9] = [
    "axes", "colors", "layout", "filters", "actions", "timings", "dom", "cpu", "heap",
];

#[derive(Debug)]
pub enum CorpusError {
    InvalidInput(String),
    Budget(String),
    Internal(String),
}

impl fmt::Display for CorpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) | Self::Budget(msg) | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for CorpusError {}

pub type Result<T> = std::result::Result<T, CorpusError>;

struct ParseState {
    nodes: usize,
    budget_exceeded: bool,
}

impl ParseState {
    fn bump_node(&mut self) -> std::result::Result<(), &'static str> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            self.budget_exceeded = true;
            return Err("structural bound");
        }
        Ok(())
    }
}

const PRECISE_NUMBER: &str = "$serde_json::private::Number";

fn parsed_number(text: &str) -> Option<Value> {
    if let Ok(value) = text.parse::<i64>() {
        return Some(value.into());
    }
    if let Ok(value) = text.parse::<u64>() {
        return Some(value.into());
    }
    let value = text.parse::<f64>().ok().filter(|value| value.is_finite())?;
    Number::from_f64(value).map(Value::Number)
}

struct StrictNode<'a> {
    state: &'a mut ParseState,
    depth: usize,
    max_string: usize,
    in_files: bool,
    in_file_entry: bool,
}

impl<'de, 'a> DeserializeSeed<'de> for StrictNode<'a> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, 'a> Visitor<'de> for StrictNode<'a> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded strict JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if !value.is_finite() {
            return Err(de::Error::custom("nonfinite float"));
        }
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("nonfinite float"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if value.len() > self.max_string {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("string bound"));
        }
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        if value.len() > self.max_string {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("string bound"));
        }
        Ok(Value::String(value))
    }

    fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Null)
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        self.state.bump_node().map_err(de::Error::custom)?;
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut access: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        self.state.bump_node().map_err(de::Error::custom)?;
        let next_depth = self.depth + 1;
        if next_depth > MAX_DEPTH {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("nesting bound"));
        }
        let mut items = Vec::new();
        while let Some(elem) = access.next_element_seed(StrictNode {
            state: self.state,
            depth: next_depth,
            max_string: MAX_STRING,
            in_files: false,
            in_file_entry: false,
        })? {
            if items.len() >= MAX_ITEMS {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("collection bound"));
            }
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut access: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        self.state.bump_node().map_err(de::Error::custom)?;
        let next_depth = self.depth + 1;
        if next_depth > MAX_DEPTH {
            self.state.budget_exceeded = true;
            return Err(de::Error::custom("nesting bound"));
        }
        let cap = if self.in_files { MAX_FILES } else { MAX_ITEMS };
        let mut map = Map::new();
        while let Some(key) = access.next_key::<String>()? {
            if key.len() > MAX_STRING {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("string bound"));
            }
            if map.len() >= cap {
                self.state.budget_exceeded = true;
                return Err(de::Error::custom("collection bound"));
            }
            if key == PRECISE_NUMBER && map.is_empty() {
                let text = access.next_value::<String>()?;
                return parsed_number(&text).ok_or_else(|| de::Error::custom("nonfinite float"));
            }
            if map.contains_key(&key) {
                return Err(de::Error::custom("duplicate key"));
            }
            let child_in_files = self.depth == 0 && key == "files";
            let child_in_entry = self.in_files;
            let child_max_str = if self.in_file_entry && key == "raw_b64" {
                MAX_B64_BYTES
            } else {
                MAX_STRING
            };
            let value = access.next_value_seed(StrictNode {
                state: self.state,
                depth: next_depth,
                max_string: child_max_str,
                in_files: child_in_files,
                in_file_entry: child_in_entry,
            })?;
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }
}

pub fn preflight(input: &[u8]) -> Result<()> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err(CorpusError::Budget("byte bound".into()));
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
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    nodes += 1;
                }
                b'}' | b']' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| CorpusError::Internal("invalid JSON".into()))?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err(CorpusError::Budget("structural bound".into()));
            }
        }
    }
    if quoted || depth != 0 {
        return Err(CorpusError::Internal("invalid JSON".into()));
    }
    Ok(())
}

fn parse_document(input: &[u8], invalid: impl FnOnce() -> CorpusError) -> Result<Value> {
    let mut state = ParseState {
        nodes: 0,
        budget_exceeded: false,
    };
    let mut de = serde_json::Deserializer::from_slice(input);
    let parsed = StrictNode {
        state: &mut state,
        depth: 0,
        max_string: MAX_STRING,
        in_files: false,
        in_file_entry: false,
    }
    .deserialize(&mut de)
    .and_then(|value| {
        de.end()?;
        Ok(value)
    });
    parsed.map_err(|err| {
        if state.budget_exceeded {
            CorpusError::Budget(err.to_string())
        } else {
            invalid()
        }
    })
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    parse_document(input, || CorpusError::Internal("invalid JSON".into()))
}

fn parse_artifact_json(bytes: &[u8], error_msg: &str) -> Result<Value> {
    let invalid = || CorpusError::InvalidInput(error_msg.to_owned());
    if bytes.is_empty() {
        return Err(invalid());
    }
    preflight(bytes).map_err(|err| match err {
        CorpusError::Budget(msg) => CorpusError::Budget(msg),
        _ => invalid(),
    })?;
    if std::str::from_utf8(bytes).is_err() {
        return Err(invalid());
    }
    parse_document(bytes, invalid)
}

fn mapping<'a>(value: Option<&'a Value>, label: &str) -> Result<&'a Map<String, Value>> {
    value
        .and_then(Value::as_object)
        .ok_or_else(|| CorpusError::InvalidInput(format!("{label} must be an object")))
}

fn required_text<'a>(value: Option<&'a Value>, label: &str) -> Result<&'a str> {
    let text = value
        .and_then(Value::as_str)
        .ok_or_else(|| CorpusError::InvalidInput(format!("{label} must be a non-empty string")))?;
    if strip(text).is_empty() {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be a non-empty string"
        )));
    }
    Ok(text)
}

fn status<'a>(value: Option<&'a Value>, label: &str) -> Result<&'a str> {
    let result = required_text(value, label)?;
    if !SORTED_VISUAL_STATUSES.contains(&result) {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be one of {}",
            py_str_list_repr(&SORTED_VISUAL_STATUSES)
        )));
    }
    Ok(result)
}

fn py_str_list_repr(items: &[&str]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push('\'');
        out.push_str(item);
        out.push('\'');
    }
    out.push(']');
    out
}

fn relative_path(value: Option<&Value>, label: &str) -> Result<String> {
    let raw = required_text(value, label)?;
    let bytes = raw.as_bytes();
    if bytes.contains(&0)
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be relative to the corpus root"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(CorpusError::InvalidInput(format!(
                "{label} must be relative to the corpus root"
            )));
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(parts.join("/"))
    }
}

fn digest(value: Option<&Value>, label: &str) -> Result<String> {
    let result = required_text(value, label)?.to_ascii_lowercase();
    if result.len() != 64
        || !result
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be a lowercase SHA-256 digest"
        )));
    }
    Ok(result)
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct FileEntry {
    is_file: bool,
    raw_bytes: Option<Vec<u8>>,
}

fn parse_files(value: &Value) -> Result<HashMap<String, FileEntry>> {
    let obj = value
        .as_object()
        .ok_or_else(|| CorpusError::Internal("files must be an object".into()))?;
    if obj.len() > MAX_FILES {
        return Err(CorpusError::Budget("file count bound".into()));
    }
    let mut files = HashMap::with_capacity(obj.len());
    for (key, entry_val) in obj {
        let entry = entry_val
            .as_object()
            .ok_or_else(|| CorpusError::Internal("file entry must be an object".into()))?;
        if entry.len() != 2 || !entry.contains_key("is_file") || !entry.contains_key("raw_b64") {
            return Err(CorpusError::Internal("file entry shape invalid".into()));
        }
        let is_file = entry["is_file"]
            .as_bool()
            .ok_or_else(|| CorpusError::Internal("is_file must be boolean".into()))?;
        let raw_bytes = match &entry["raw_b64"] {
            Value::Null => {
                if is_file {
                    return Err(CorpusError::Internal(
                        "file entry missing raw_b64 for regular file".into(),
                    ));
                }
                None
            }
            Value::String(b64) => {
                if !is_file {
                    return Err(CorpusError::Internal(
                        "file entry provided raw_b64 for non-file".into(),
                    ));
                }
                let decoded = STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|_| CorpusError::Internal("invalid base64 payload".into()))?;
                if decoded.len() > MAX_FILE_BYTES {
                    return Err(CorpusError::Budget("file size bound".into()));
                }
                Some(decoded)
            }
            _ => {
                return Err(CorpusError::Internal(
                    "raw_b64 must be string or null".into(),
                ));
            }
        };
        files.insert(key.clone(), FileEntry { is_file, raw_bytes });
    }
    Ok(files)
}

fn read_file_bytes<'a>(
    files: &'a HashMap<String, FileEntry>,
    posix_path: &str,
) -> Result<Option<&'a [u8]>> {
    match files.get(posix_path) {
        Some(entry) if entry.is_file => Ok(entry.raw_bytes.as_deref()),
        _ => Ok(None),
    }
}

fn read_hashed_json(
    relative: Option<&Value>,
    digest_val: Option<&Value>,
    files: &HashMap<String, FileEntry>,
    label: &str,
) -> Result<Map<String, Value>> {
    let path_label = format!("{label}.path");
    let sha_label = format!("{label}.sha256");
    let path = relative_path(relative, &path_label)?;
    let expected_digest = digest(digest_val, &sha_label)?;
    let bytes = read_file_bytes(files, &path)?
        .ok_or_else(|| CorpusError::InvalidInput(format!("{label}.path does not exist: {path}")))?;
    if sha256_lower_hex(bytes) != expected_digest {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.sha256 mismatch for {path}"
        )));
    }
    let payload = parse_artifact_json(bytes, &format!("{label}.path must contain JSON"))?;
    let payload_label = format!("{label}.payload");
    mapping(Some(&payload), &payload_label).cloned()
}

fn number_value(value: Option<&Value>, label: &str) -> Result<f64> {
    let Some(val) = value else {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be numeric"
        )));
    };
    let Some(num) = val.as_number() else {
        return Err(CorpusError::InvalidInput(format!(
            "{label} must be numeric"
        )));
    };
    let Some(result) = num.as_f64() else {
        return Err(CorpusError::InvalidInput(format!("{label} must be finite")));
    };
    if !result.is_finite() {
        return Err(CorpusError::InvalidInput(format!("{label} must be finite")));
    }
    Ok(result)
}

fn num_as_i128(n: &Number) -> Option<i128> {
    if let Some(i) = n.as_i64() {
        Some(i128::from(i))
    } else {
        n.as_u64().map(i128::from)
    }
}

fn py_number_eq(left: &Number, right: &Number) -> bool {
    match (num_as_i128(left), num_as_i128(right)) {
        (Some(a), Some(b)) => a == b,
        (Some(i), None) => {
            if let Some(f) = right.as_f64() {
                float_eq_i128(f, i)
            } else {
                false
            }
        }
        (None, Some(i)) => {
            if let Some(f) = left.as_f64() {
                float_eq_i128(f, i)
            } else {
                false
            }
        }
        (None, None) => left.as_f64() == right.as_f64(),
    }
}

fn float_eq_i128(f: f64, i: i128) -> bool {
    if !f.is_finite() || f.fract() != 0.0 {
        return false;
    }
    if !(-170_141_183_460_469_231_731_687_303_715_884_105_728.0
        ..170_141_183_460_469_231_731_687_303_715_884_105_728.0)
        .contains(&f)
    {
        return false;
    }
    let truncated = f as i128;
    truncated == i && (truncated as f64) == f
}

fn py_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Bool(b), Value::Number(n)) | (Value::Number(n), Value::Bool(b)) => {
            let target = if *b { 1_i64 } else { 0_i64 };
            py_number_eq(n, &Number::from(target))
        }
        (Value::Number(a), Value::Number(b)) => py_number_eq(a, b),
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| py_eq(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|bv| py_eq(v, bv)))
        }
        _ => false,
    }
}

fn is_close(a: f64, b: f64, rel_tol: f64, abs_tol: f64) -> bool {
    if a == b {
        return true;
    }
    if a.is_infinite() || b.is_infinite() {
        return false;
    }
    let diff = (b - a).abs();
    diff <= (rel_tol * b).abs() || diff <= (rel_tol * a).abs() || diff <= abs_tol
}

fn whole_number(number: &Number) -> Option<i128> {
    const LIMIT: f64 = 85_070_591_730_234_615_865_843_651_857_942_052_864.0;
    num_as_i128(number).or_else(|| {
        number
            .as_f64()
            .filter(|value| value.fract() == 0.0 && value.abs() < LIMIT)
            .map(|value| value as i128)
    })
}

fn numbers_close(left: &Number, right: &Number, rel_tol: f64, abs_tol: f64) -> bool {
    let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) else {
        return false;
    };
    let (Some(exact_a), Some(exact_b)) = (whole_number(left), whole_number(right)) else {
        return is_close(a, b, rel_tol, abs_tol);
    };
    let diff = exact_a.abs_diff(exact_b) as f64;
    diff == 0.0 || diff <= (rel_tol * b).abs() || diff <= (rel_tol * a).abs() || diff <= abs_tol
}

fn matches_value(
    expected: &Value,
    observed: &Value,
    tolerance: &Map<String, Value>,
    label: &str,
) -> Result<bool> {
    if let Value::Number(wanted) = expected {
        number_value(Some(expected), label)?;
        let obs_label = format!("{label}.observed");
        number_value(Some(observed), &obs_label)?;
        let abs_label = format!("{label}.tolerance.absolute");
        let rel_label = format!("{label}.tolerance.relative");
        let absolute = match tolerance.get("absolute") {
            Some(v) => number_value(Some(v), &abs_label)?,
            None => 0.0,
        };
        let relative = match tolerance.get("relative") {
            Some(v) => number_value(Some(v), &rel_label)?,
            None => 0.0,
        };
        if absolute < 0.0 || relative < 0.0 {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.tolerance values must be non-negative"
            )));
        }
        return Ok(observed
            .as_number()
            .is_some_and(|actual| numbers_close(wanted, actual, relative, absolute)));
    }
    if let Some(exp_map) = expected.as_object() {
        let Some(obs_map) = observed.as_object() else {
            return Ok(false);
        };
        if exp_map.len() != obs_map.len() || !exp_map.keys().all(|k| obs_map.contains_key(k)) {
            return Ok(false);
        }
        for (key, exp_item) in exp_map {
            let child_label = format!("{label}.{key}");
            if !matches_value(exp_item, &obs_map[key], tolerance, &child_label)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some(exp_list) = expected.as_array() {
        let Some(obs_list) = observed.as_array() else {
            return Ok(false);
        };
        if exp_list.len() != obs_list.len() {
            return Ok(false);
        }
        for (index, (left, right)) in exp_list.iter().zip(obs_list.iter()).enumerate() {
            let child_label = format!("{label}[{index}]");
            if !matches_value(left, right, tolerance, &child_label)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    Ok(py_eq(expected, observed))
}

type JsonRow = Map<String, Value>;
type SourceValidation = (String, Option<Vec<JsonRow>>);
type FidelityFieldResult<'a> = (&'a str, String, Option<JsonRow>);

fn validate_source(
    source: &Map<String, Value>,
    has_root: bool,
    files: &HashMap<String, FileEntry>,
    demo_id: &str,
) -> Result<SourceValidation> {
    let kind = required_text(source.get("kind"), "source.kind")?;
    if kind != "public" && kind != "synthetic" {
        return Err(CorpusError::InvalidInput(
            "source.kind must be 'public' or 'synthetic'".into(),
        ));
    }
    let source_path = relative_path(source.get("path"), "source.path")?;
    let source_digest = digest(source.get("sha256"), "source.sha256")?;
    if !has_root {
        return Ok((source_digest, None));
    }
    let bytes = read_file_bytes(files, &source_path)?.ok_or_else(|| {
        CorpusError::InvalidInput(format!("source.path does not exist: {source_path}"))
    })?;
    if sha256_lower_hex(bytes) != source_digest {
        return Err(CorpusError::InvalidInput(format!(
            "source.sha256 mismatch for {source_path}"
        )));
    }
    if kind != "synthetic" {
        return Ok((source_digest, None));
    }
    let display_path = if cfg!(windows) {
        source_path.replace('/', "\\")
    } else {
        source_path.clone()
    };
    let payload_val = parse_artifact_json(
        bytes,
        &format!("synthetic source must contain JSON: {display_path}"),
    )?;
    let payload_label = format!("{demo_id}.source.payload");
    let payload = mapping(Some(&payload_val), &payload_label)?;
    if payload.get("demo_id").and_then(Value::as_str) != Some(demo_id) {
        return Err(CorpusError::InvalidInput(format!(
            "{demo_id}.source.payload.demo_id must match the demo"
        )));
    }
    let raw_rows = payload
        .get("rows")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty() && arr.iter().all(Value::is_object))
        .ok_or_else(|| {
            CorpusError::InvalidInput(format!(
                "{demo_id}.source.payload.rows must contain row objects"
            ))
        })?;
    let expected_count = Value::Number(Number::from(raw_rows.len() as u64));
    let actual_count = payload.get("row_count").unwrap_or(&Value::Null);
    if !py_eq(actual_count, &expected_count) {
        return Err(CorpusError::InvalidInput(format!(
            "{demo_id}.source.payload.row_count does not match rows"
        )));
    }
    let rows = raw_rows
        .iter()
        .map(|row| row.as_object().cloned().unwrap_or_default())
        .collect();
    Ok((source_digest, Some(rows)))
}

fn recompute(
    check: &Map<String, Value>,
    rows: &[Map<String, Value>],
    label: &str,
) -> Result<Value> {
    let recipe_label = format!("{label}.recompute");
    let recipe = mapping(check.get("recompute"), &recipe_label)?;
    let op_label = format!("{label}.recompute.operation");
    let operation = required_text(recipe.get("operation"), &op_label)?;
    if operation == "sum" {
        let field_label = format!("{label}.recompute.field");
        let field = required_text(recipe.get("field"), &field_label)?;
        let val_label = format!("{label}.source.{field}");
        let mut total = 0.0_f64;
        let mut whole_total = Some(0_i128);
        for row in rows {
            let Some(cell) = row.get(field) else {
                return Err(CorpusError::InvalidInput(format!(
                    "{label}.recompute.field is absent from synthetic source rows"
                )));
            };
            total += number_value(Some(cell), &val_label)?;
            whole_total = whole_total
                .zip(cell.as_number().and_then(whole_number))
                .and_then(|(sum, value)| sum.checked_add(value));
        }
        if total.is_finite()
            && let Some(exact) = whole_total
            && exact != total as i128
        {
            if let Ok(value) = i64::try_from(exact) {
                return Ok(value.into());
            }
            if let Ok(value) = u64::try_from(exact) {
                return Ok(value.into());
            }
        }
        let num = Number::from_f64(total)
            .ok_or_else(|| CorpusError::InvalidInput(format!("{label} must be finite")))?;
        return Ok(Value::Number(num));
    }
    if operation == "fields" {
        let Some(fields) = recipe.get("fields").and_then(Value::as_array) else {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.recompute.fields must be a non-empty string list"
            )));
        };
        if fields.is_empty() || fields.iter().any(|field| !field.is_string()) {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.recompute.fields must be a non-empty string list"
            )));
        }
        for row in rows {
            for field in fields {
                let key = field.as_str().unwrap_or_default();
                if !row.contains_key(key) {
                    return Err(CorpusError::InvalidInput(format!(
                        "{label}.recompute.fields are absent from synthetic source rows"
                    )));
                }
            }
        }
        return Ok(Value::Array(fields.clone()));
    }
    Err(CorpusError::InvalidInput(format!(
        "{label}.recompute.operation is unsupported: {operation}"
    )))
}

struct CheckContext<'a> {
    demo_id: &'a str,
    visual_id: &'a str,
    source_digest: &'a str,
    rows: Option<&'a [Map<String, Value>]>,
    has_root: bool,
    files: &'a HashMap<String, FileEntry>,
}

fn validate_observation(
    check: &Map<String, Value>,
    label: &str,
    dimension: &str,
    ctx: &CheckContext<'_>,
) -> Result<Option<Value>> {
    if check.get("status").and_then(Value::as_str) != Some("observed") {
        return Ok(None);
    }
    let tol_label = format!("{label}.tolerance");
    let tolerance = mapping(check.get("tolerance"), &tol_label)?;
    if RUNTIME_DIMENSIONS.contains(&dimension) {
        if !ctx.has_root {
            return Err(CorpusError::InvalidInput(format!(
                "{label} observed runtime checks require rooted evidence"
            )));
        }
        let ev_label = format!("{label}.evidence");
        let evidence_map = mapping(check.get("evidence"), &ev_label)?;
        let artifact = read_hashed_json(
            evidence_map.get("path"),
            evidence_map.get("sha256"),
            ctx.files,
            &ev_label,
        )?;
        if artifact.get("demo_id").and_then(Value::as_str) != Some(ctx.demo_id)
            || artifact.get("source_sha256").and_then(Value::as_str) != Some(ctx.source_digest)
        {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.evidence is not bound to the demo source"
            )));
        }
        let obs_label = format!("{label}.evidence.observations");
        let observations = mapping(artifact.get("observations"), &obs_label)?;
        let vis_label = format!("{label}.evidence.visual");
        let visual_observations = mapping(observations.get(ctx.visual_id), &vis_label)?;
        let chk_label = format!("{label}.evidence.check");
        let artifact_check = mapping(visual_observations.get(dimension), &chk_label)?;
        let Some(artifact_observed) = artifact_check.get("observed") else {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.evidence.check must contain observed"
            )));
        };
        if !matches_value(&check["observed"], artifact_observed, tolerance, label)? {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.observed differs from the hashed observation artifact"
            )));
        }
        if !matches_value(&check["expected"], artifact_observed, tolerance, label)? {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.evidence does not match expected within tolerance"
            )));
        }
        return Ok(Some(json!({
            "demo_id": ctx.demo_id,
            "visual_id": ctx.visual_id,
            "dimension": dimension,
            "source_sha256": ctx.source_digest,
            "observation_path": evidence_map["path"],
            "observation_sha256": evidence_map["sha256"],
            "recomputed": Value::Null,
            "expected": check["expected"],
            "observed": check["observed"],
            "within_tolerance": true,
        })));
    }
    if dimension == "semantic" {
        if !matches_value(&check["expected"], &check["observed"], tolerance, label)? {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.observed does not match expected semantic bindings"
            )));
        }
        return Ok(None);
    }
    let Some(rows) = ctx.rows else {
        return Err(CorpusError::InvalidInput(format!(
            "{label} observed numeric checks require rooted synthetic evidence"
        )));
    };
    if !ctx.has_root {
        return Err(CorpusError::InvalidInput(format!(
            "{label} observed numeric checks require rooted synthetic evidence"
        )));
    }
    let recomputed = recompute(check, rows, label)?;
    if !matches_value(&recomputed, &check["expected"], tolerance, label)? {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.expected does not match the recomputed synthetic source value"
        )));
    }
    if !matches_value(&recomputed, &check["observed"], tolerance, label)? {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.observed does not match the recomputed synthetic source value"
        )));
    }
    if !matches_value(&check["expected"], &check["observed"], tolerance, label)? {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.observed does not match expected within tolerance"
        )));
    }
    let evidence = check.get("evidence");
    if evidence.is_none() || matches!(evidence, Some(Value::Null)) {
        return Ok(Some(json!({
            "demo_id": ctx.demo_id,
            "visual_id": ctx.visual_id,
            "dimension": dimension,
            "source_sha256": ctx.source_digest,
            "observation_path": Value::Null,
            "observation_sha256": Value::Null,
            "recomputed": recomputed,
            "expected": check["expected"],
            "observed": check["observed"],
            "within_tolerance": true,
        })));
    }
    let ev_label = format!("{label}.evidence");
    let evidence_map = mapping(evidence, &ev_label)?;
    let artifact = read_hashed_json(
        evidence_map.get("path"),
        evidence_map.get("sha256"),
        ctx.files,
        &ev_label,
    )?;
    if artifact.get("demo_id").and_then(Value::as_str) != Some(ctx.demo_id)
        || artifact.get("source_sha256").and_then(Value::as_str) != Some(ctx.source_digest)
    {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.evidence is not bound to the demo source"
        )));
    }
    let obs_label = format!("{label}.evidence.observations");
    let observations = mapping(artifact.get("observations"), &obs_label)?;
    let vis_label = format!("{label}.evidence.visual");
    let visual_observations = mapping(observations.get(ctx.visual_id), &vis_label)?;
    let chk_label = format!("{label}.evidence.check");
    let artifact_check = mapping(visual_observations.get(dimension), &chk_label)?;
    let artifact_obs = artifact_check.get("observed").unwrap_or(&Value::Null);
    let check_obs = check.get("observed").unwrap_or(&Value::Null);
    if !py_eq(artifact_obs, check_obs) {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.observed differs from the hashed observation artifact"
        )));
    }
    Ok(Some(json!({
        "demo_id": ctx.demo_id,
        "visual_id": ctx.visual_id,
        "dimension": dimension,
        "source_sha256": ctx.source_digest,
        "observation_path": evidence_map["path"],
        "observation_sha256": evidence_map["sha256"],
        "recomputed": recomputed,
        "expected": check["expected"],
        "observed": check["observed"],
        "within_tolerance": true,
    })))
}

fn validate_check(
    check: &Map<String, Value>,
    label: &str,
    dimension: &str,
    ctx: &CheckContext<'_>,
) -> Result<(String, Option<Value>)> {
    let status_label = format!("{label}.status");
    let state = status(check.get("status"), &status_label)?;
    let cause_label = format!("{label}.cause");
    required_text(check.get("cause"), &cause_label)?;
    let tol_label = format!("{label}.tolerance");
    let tolerance = mapping(check.get("tolerance"), &tol_label)?;
    if tolerance.is_empty() {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.tolerance must not be empty"
        )));
    }
    if state == "observed" && (!check.contains_key("expected") || !check.contains_key("observed")) {
        return Err(CorpusError::InvalidInput(format!(
            "{label} observed checks require expected and observed values"
        )));
    }
    if state != "observed" && check.contains_key("observed") {
        return Err(CorpusError::InvalidInput(format!(
            "{label} non-observed checks must not contain observed values"
        )));
    }
    if state == "observed"
        && !matches!(dimension, "numeric" | "semantic")
        && !matches_value(&check["expected"], &check["observed"], tolerance, label)?
    {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.observed does not match expected within tolerance"
        )));
    }
    let obs = validate_observation(check, label, dimension, ctx)?;
    Ok((state.to_owned(), obs))
}

fn validate_fidelity_field(
    value: &Value,
    label: &str,
    field_name: &str,
) -> Result<(String, Option<Map<String, Value>>)> {
    let field = mapping(Some(value), label)?;
    let status_label = format!("{label}.status");
    let state = status(field.get("status"), &status_label)?;
    let oracle_label = format!("{label}.oracle");
    required_text(field.get("oracle"), &oracle_label)?;
    let cause_label = format!("{label}.cause");
    required_text(field.get("cause"), &cause_label)?;
    let tol_label = format!("{label}.tolerance");
    let tolerance = mapping(field.get("tolerance"), &tol_label)?;
    if tolerance.is_empty() {
        return Err(CorpusError::InvalidInput(format!(
            "{label}.tolerance must not be empty"
        )));
    }
    if state == "observed" {
        if !field.contains_key("expected") || !field.contains_key("observed") {
            return Err(CorpusError::InvalidInput(format!(
                "{label} observed fields require expected and observed values"
            )));
        }
        if !matches_value(&field["expected"], &field["observed"], tolerance, label)? {
            return Err(CorpusError::InvalidInput(format!(
                "{label}.observed does not match expected within tolerance"
            )));
        }
        let mut obs = Map::new();
        obs.insert("field".into(), Value::String(field_name.to_owned()));
        obs.insert("expected".into(), field["expected"].clone());
        obs.insert("observed".into(), field["observed"].clone());
        obs.insert("within_tolerance".into(), Value::Bool(true));
        return Ok((state.to_owned(), Some(obs)));
    }
    if field.contains_key("observed") {
        return Err(CorpusError::InvalidInput(format!(
            "{label} non-observed fields must not contain observed values"
        )));
    }
    Ok((state.to_owned(), None))
}

pub fn validate_corpus_request(request: &Value) -> Result<Value> {
    let req_obj = request
        .as_object()
        .ok_or_else(|| CorpusError::Internal("request must be an object".into()))?;
    let expected_keys: [&str; 4] = ["protocol", "manifest", "has_root", "files"];
    if req_obj.len() != expected_keys.len()
        || expected_keys.iter().any(|key| !req_obj.contains_key(*key))
    {
        return Err(CorpusError::Internal("closed shape".into()));
    }
    if req_obj["protocol"].as_str() != Some(PROTOCOL) {
        return Err(CorpusError::Internal("protocol mismatch".into()));
    }
    let has_root = req_obj["has_root"]
        .as_bool()
        .ok_or_else(|| CorpusError::Internal("has_root must be boolean".into()))?;
    let files = parse_files(&req_obj["files"])?;
    let manifest = req_obj["manifest"]
        .as_object()
        .ok_or_else(|| CorpusError::Internal("manifest must be an object".into()))?;
    validate_manifest(manifest, has_root, &files)
}

fn validate_manifest(
    manifest: &Map<String, Value>,
    has_root: bool,
    files: &HashMap<String, FileEntry>,
) -> Result<Value> {
    if manifest.get("schema_version").and_then(Value::as_str) != Some(CORPUS_SCHEMA_VERSION) {
        return Err(CorpusError::InvalidInput(format!(
            "schema_version must be '{CORPUS_SCHEMA_VERSION}'"
        )));
    }
    let corpus_id = required_text(manifest.get("corpus_id"), "corpus_id")?;
    let scope_complete = manifest
        .get("scope_complete")
        .and_then(Value::as_bool)
        .ok_or_else(|| CorpusError::InvalidInput("scope_complete must be a boolean".into()))?;
    let acceptance = required_text(manifest.get("acceptance"), "acceptance")?;
    if !matches!(acceptance, "blocked" | "not_evaluated" | "accepted") {
        return Err(CorpusError::InvalidInput(
            "acceptance must be blocked, not_evaluated or accepted".into(),
        ));
    }
    let acceptance_reason = required_text(manifest.get("acceptance_reason"), "acceptance_reason")?;
    let demos = manifest
        .get("demos")
        .and_then(Value::as_array)
        .filter(|arr| arr.len() == 3)
        .ok_or_else(|| {
            CorpusError::InvalidInput("demos must contain exactly three entries".into())
        })?;

    let mut seen_demo_ids: HashSet<String> = HashSet::new();
    let mut seen_sources: HashSet<String> = HashSet::new();
    let mut visual_states: Vec<String> = Vec::new();
    let mut observations: Vec<Value> = Vec::new();
    let mut visual_reports: Vec<Value> = Vec::new();
    let mut fidelity_counts: HashMap<&str, HashMap<&str, usize>> = HashMap::new();
    for field in REQUIRED_FIDELITY_FIELDS {
        let mut inner = HashMap::new();
        for state in SORTED_VISUAL_STATUSES {
            inner.insert(state, 0_usize);
        }
        fidelity_counts.insert(field, inner);
    }
    let mut dimension_counts: HashMap<&str, HashMap<&str, usize>> = HashMap::new();
    for dim in REQUIRED_DIMENSIONS {
        let mut inner = HashMap::new();
        for state in SORTED_VISUAL_STATUSES {
            inner.insert(state, 0_usize);
        }
        dimension_counts.insert(dim, inner);
    }

    for (demo_index, raw_demo) in demos.iter().enumerate() {
        let demo_label = format!("demos[{demo_index}]");
        let demo = mapping(Some(raw_demo), &demo_label)?;
        let demo_id_label = format!("demos[{demo_index}].id");
        let demo_id = required_text(demo.get("id"), &demo_id_label)?;
        if !seen_demo_ids.insert(demo_id.to_owned()) {
            return Err(CorpusError::InvalidInput(format!(
                "duplicate demo id: {demo_id}"
            )));
        }
        let complexity_label = format!("demos[{demo_index}].complexity");
        let complexity = required_text(demo.get("complexity"), &complexity_label)?;
        if !REQUIRED_COMPLEXITIES_SORTED.contains(&complexity) {
            return Err(CorpusError::InvalidInput(
                "demo complexity must be simple, medium or complex".into(),
            ));
        }
        let source_label = format!("demos[{demo_index}].source");
        let source = mapping(demo.get("source"), &source_label)?;
        let (source_digest, rows) = validate_source(source, has_root, files, demo_id)?;
        let source_path = relative_path(source.get("path"), "source.path")?;
        if !seen_sources.insert(source_path.clone()) {
            return Err(CorpusError::InvalidInput(format!(
                "duplicate source path: {source_path}"
            )));
        }
        let visuals = demo
            .get("visuals")
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
            .ok_or_else(|| {
                CorpusError::InvalidInput(format!("demos[{demo_index}].visuals must not be empty"))
            })?;

        let mut seen_visual_ids: HashSet<String> = HashSet::new();
        for (visual_index, raw_visual) in visuals.iter().enumerate() {
            let vis_label = format!("demos[{demo_index}].visuals[{visual_index}]");
            let visual = mapping(Some(raw_visual), &vis_label)?;
            let vis_id_label = format!("demos[{demo_index}].visuals[{visual_index}].id");
            let visual_id = required_text(visual.get("id"), &vis_id_label)?;
            if !seen_visual_ids.insert(visual_id.to_owned()) {
                return Err(CorpusError::InvalidInput(format!(
                    "duplicate visual id in {demo_id}: {visual_id}"
                )));
            }
            let vis_status_label = format!("{demo_id}.{visual_id}.status");
            let visual_state = status(visual.get("status"), &vis_status_label)?;
            let vis_cause_label = format!("{demo_id}.{visual_id}.cause");
            required_text(visual.get("cause"), &vis_cause_label)?;
            let vis_oracle_label = format!("{demo_id}.{visual_id}.oracle");
            required_text(visual.get("oracle"), &vis_oracle_label)?;
            let vis_tol_label = format!("{demo_id}.{visual_id}.tolerance");
            if mapping(visual.get("tolerance"), &vis_tol_label)?.is_empty() {
                return Err(CorpusError::InvalidInput(format!(
                    "{demo_id}.{visual_id}.tolerance must not be empty"
                )));
            }
            let fidelity_label = format!("{demo_id}.{visual_id}.fidelity");
            let fidelity = mapping(visual.get("fidelity"), &fidelity_label)?;
            let missing_fields: Vec<&str> = REQUIRED_FIDELITY_FIELDS
                .iter()
                .copied()
                .filter(|field| !fidelity.contains_key(*field))
                .collect();
            if !missing_fields.is_empty() {
                return Err(CorpusError::InvalidInput(format!(
                    "{demo_id}.{visual_id}.fidelity missing fields: {}",
                    py_str_list_repr(&missing_fields)
                )));
            }
            let mut fidelity_results: Vec<FidelityFieldResult<'_>> =
                Vec::with_capacity(REQUIRED_FIDELITY_FIELDS.len());
            for field in REQUIRED_FIDELITY_FIELDS {
                let field_label = format!("{demo_id}.{visual_id}.fidelity.{field}");
                let (f_state, f_obs) =
                    validate_fidelity_field(&fidelity[field], &field_label, field)?;
                fidelity_results.push((field, f_state, f_obs));
            }
            if visual_state == "observed"
                && fidelity_results
                    .iter()
                    .any(|(_, f_state, _)| f_state != "observed")
            {
                return Err(CorpusError::InvalidInput(format!(
                    "{demo_id}.{visual_id}.observed requires every fidelity field to be observed"
                )));
            }
            let mut fidelity_status_map = Map::new();
            for (field, f_state, f_obs) in &fidelity_results {
                if let Some(inner) = fidelity_counts.get_mut(*field)
                    && let Some(slot) = inner.get_mut(f_state.as_str())
                {
                    *slot += 1;
                }
                if let Some(obs) = f_obs {
                    let mut entry = Map::new();
                    entry.insert("demo_id".into(), Value::String(demo_id.to_owned()));
                    entry.insert("visual_id".into(), Value::String(visual_id.to_owned()));
                    entry.insert("source_sha256".into(), Value::String(source_digest.clone()));
                    for (k, v) in obs {
                        entry.insert(k.clone(), v.clone());
                    }
                    observations.push(Value::Object(entry));
                }
                fidelity_status_map.insert((*field).to_owned(), Value::String(f_state.clone()));
            }

            let checks_label = format!("{demo_id}.{visual_id}.checks");
            let checks = mapping(visual.get("checks"), &checks_label)?;
            let missing_dimensions: Vec<&str> = REQUIRED_DIMENSIONS
                .iter()
                .copied()
                .filter(|dim| !checks.contains_key(*dim))
                .collect();
            if !missing_dimensions.is_empty() {
                return Err(CorpusError::InvalidInput(format!(
                    "{demo_id}.{visual_id}.checks missing dimensions: {}",
                    py_str_list_repr(&missing_dimensions)
                )));
            }

            let ctx = CheckContext {
                demo_id,
                visual_id,
                source_digest: &source_digest,
                rows: rows.as_deref(),
                has_root,
                files,
            };
            let mut check_results: Vec<(&str, String, Option<Value>)> =
                Vec::with_capacity(REQUIRED_DIMENSIONS.len());
            for dimension in REQUIRED_DIMENSIONS {
                let dim_label = format!("{demo_id}.{visual_id}.{dimension}");
                let check_map = mapping(checks.get(dimension), &dim_label)?;
                let (c_state, c_obs) = validate_check(check_map, &dim_label, dimension, &ctx)?;
                check_results.push((dimension, c_state, c_obs));
            }
            if visual_state == "observed"
                && check_results
                    .iter()
                    .any(|(_, c_state, _)| c_state != "observed")
            {
                return Err(CorpusError::InvalidInput(format!(
                    "{demo_id}.{visual_id}.observed requires every check to be observed"
                )));
            }
            for (dimension, c_state, c_obs) in check_results {
                if let Some(obs) = c_obs {
                    observations.push(obs);
                }
                if let Some(inner) = dimension_counts.get_mut(dimension)
                    && let Some(slot) = inner.get_mut(c_state.as_str())
                {
                    *slot += 1;
                }
            }

            visual_states.push(visual_state.to_owned());
            visual_reports.push(json!({
                "demo_id": demo_id,
                "visual_id": visual_id,
                "status": visual_state,
                "oracle": visual["oracle"],
                "tolerance": visual["tolerance"],
                "cause": visual["cause"],
                "fidelity_status": Value::Object(fidelity_status_map),
            }));
        }
    }

    let mut present_complexities: HashSet<&str> = HashSet::new();
    for raw_demo in demos {
        let demo = mapping(Some(raw_demo), "demo")?;
        let complexity = required_text(demo.get("complexity"), "demo.complexity")?;
        present_complexities.insert(complexity);
    }
    let missing_complexities: Vec<&str> = REQUIRED_COMPLEXITIES_SORTED
        .iter()
        .copied()
        .filter(|tier| !present_complexities.contains(*tier))
        .collect();
    if !missing_complexities.is_empty() {
        return Err(CorpusError::InvalidInput(format!(
            "missing complexity tiers: {}",
            py_str_list_repr(&missing_complexities)
        )));
    }

    let mut counts_map = Map::new();
    let mut counts_lookup: HashMap<&str, usize> = HashMap::new();
    for state in SORTED_VISUAL_STATUSES {
        let c = visual_states.iter().filter(|s| s.as_str() == state).count();
        counts_lookup.insert(state, c);
        counts_map.insert(state.to_owned(), Value::Number(Number::from(c as u64)));
    }

    let derived_status = ["blocked", "missing", "not_evaluated"]
        .into_iter()
        .find(|state| counts_lookup.get(state).copied().unwrap_or(0) > 0)
        .unwrap_or("observed");

    let fully_observed = counts_lookup.get("observed").copied().unwrap_or(0) == visual_states.len();
    if acceptance == "accepted" && (!scope_complete || !fully_observed) {
        return Err(CorpusError::InvalidInput(
            "accepted corpus requires complete scope and all visuals observed".into(),
        ));
    }

    let blockers: Vec<Value> = if acceptance != "accepted" {
        let mut items = vec![Value::String(acceptance_reason.to_owned())];
        for state in ["missing", "blocked", "not_evaluated"] {
            let count = counts_lookup.get(state).copied().unwrap_or(0);
            if count > 0 {
                items.push(Value::String(format!("{state}_visuals={count}")));
            }
        }
        items
    } else {
        Vec::new()
    };

    let mut fidelity_counts_map = Map::new();
    for field in REQUIRED_FIDELITY_FIELDS {
        let mut inner = Map::new();
        for state in SORTED_VISUAL_STATUSES {
            let count = fidelity_counts[field][state];
            inner.insert(state.to_owned(), Value::Number(Number::from(count as u64)));
        }
        fidelity_counts_map.insert(field.to_owned(), Value::Object(inner));
    }

    let mut dimension_counts_map = Map::new();
    for dim in REQUIRED_DIMENSIONS {
        let mut inner = Map::new();
        for state in SORTED_VISUAL_STATUSES {
            let count = dimension_counts[dim][state];
            inner.insert(state.to_owned(), Value::Number(Number::from(count as u64)));
        }
        dimension_counts_map.insert(dim.to_owned(), Value::Object(inner));
    }

    Ok(json!({
        "schema_version": CORPUS_SCHEMA_VERSION,
        "corpus_id": corpus_id,
        "scope_complete": scope_complete,
        "acceptance": acceptance,
        "accepted": acceptance == "accepted",
        "corpus_status": derived_status,
        "demo_count": demos.len(),
        "visual_count": visual_states.len(),
        "counts": Value::Object(counts_map),
        "fidelity_counts": Value::Object(fidelity_counts_map),
        "visuals": visual_reports,
        "dimension_counts": Value::Object(dimension_counts_map),
        "observations": observations,
        "blockers": blockers,
    }))
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.len() + buf.len() > MAX_BYTES {
            return Err(io::Error::other("output bound"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    match parse(input).and_then(|request| validate_corpus_request(&request)) {
        Ok(report_value) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "ok", "report": report_value}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_corpus.v1","status":"error","code":"output_limit","message":"output exceeded budget"}"#.to_vec()
        }
        Err(CorpusError::InvalidInput(message)) => {
            let mut output = Output(Vec::new());
            if serde_json::to_writer(
                &mut output,
                &json!({"protocol": PROTOCOL, "status": "error", "code": "invalid_input", "message": message}),
            )
            .is_ok()
            {
                return output.0;
            }
            br#"{"protocol":"dataviz.fidelity_corpus.v1","status":"error","code":"invalid_input","message":"invalid input"}"#.to_vec()
        }
        Err(CorpusError::Budget(_)) => {
            br#"{"protocol":"dataviz.fidelity_corpus.v1","status":"error","code":"bounds","message":"request exceeded resource budget"}"#.to_vec()
        }
        Err(CorpusError::Internal(_)) => {
            br#"{"protocol":"dataviz.fidelity_corpus.v1","status":"error","code":"error","message":"fidelity corpus failed"}"#.to_vec()
        }
    }
}
