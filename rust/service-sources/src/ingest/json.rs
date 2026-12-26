use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use arrow_array::builder::{BooleanBuilder, Float64Builder, Int64Builder, StringBuilder};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, Field, Schema};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_tabular_ingest::json_ingest::{
    DEFAULT_JSON_DEADLINE_MS, DEFAULT_MAX_JSON_BYTES, DEFAULT_MAX_JSON_CELLS,
    DEFAULT_MAX_JSON_COLUMNS, DEFAULT_MAX_JSON_DEPTH, DEFAULT_MAX_JSON_INT_BITS,
    DEFAULT_MAX_JSON_MEMORY_BYTES, DEFAULT_MAX_JSON_NODES, DEFAULT_MAX_JSON_STRING_BYTES,
    DEFAULT_MAX_JSON_WORK_UNITS, MAX_JSON_COLUMNS_CAP, MAX_JSON_DEPTH_CAP, MAX_JSON_INT_DIGITS,
    MAX_JSON_WORK_UNITS_CAP, python_repr_f64,
};
use serde::{Deserialize, Serialize};

use crate::types::{PhysicalField, PhysicalType, TypedTable, budget_error};

pub const DEFAULT_MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_JSON_BATCH_SIZE: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonLimits {
    pub max_bytes: usize,
    pub max_rows: usize,
    pub max_columns: usize,
    pub max_cells: usize,
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_string_bytes: usize,
    pub max_int_bits: usize,
    pub max_work_units: usize,
    pub max_memory_bytes: usize,
    pub deadline_ms: u64,
    pub batch_size: usize,
}

impl Default for JsonLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_JSON_BYTES,
            max_rows: 100_000,
            max_columns: DEFAULT_MAX_JSON_COLUMNS,
            max_cells: DEFAULT_MAX_JSON_CELLS,
            max_nodes: DEFAULT_MAX_JSON_NODES,
            max_depth: DEFAULT_MAX_JSON_DEPTH,
            max_string_bytes: DEFAULT_MAX_JSON_STRING_BYTES,
            max_int_bits: DEFAULT_MAX_JSON_INT_BITS,
            max_work_units: DEFAULT_MAX_JSON_WORK_UNITS,
            max_memory_bytes: DEFAULT_MAX_JSON_MEMORY_BYTES,
            deadline_ms: DEFAULT_JSON_DEADLINE_MS,
            batch_size: DEFAULT_JSON_BATCH_SIZE,
        }
    }
}

impl JsonLimits {
    pub fn validate(&self) -> ServiceResult<()> {
        if self.max_bytes == 0 || self.max_bytes > DEFAULT_MAX_FILE_BYTES {
            return Err(budget_error("JSON max_bytes is out of bounds."));
        }
        if self.max_columns == 0 || self.max_columns > MAX_JSON_COLUMNS_CAP {
            return Err(budget_error("JSON max_columns is out of bounds."));
        }
        if self.max_depth == 0 || self.max_depth > MAX_JSON_DEPTH_CAP {
            return Err(budget_error("JSON max_depth is out of bounds."));
        }
        if self.max_work_units == 0 || self.max_work_units > MAX_JSON_WORK_UNITS_CAP {
            return Err(budget_error("JSON max_work_units is out of bounds."));
        }
        if self.max_string_bytes == 0 || self.max_string_bytes > DEFAULT_MAX_FILE_BYTES {
            return Err(budget_error("JSON max_string_bytes is out of bounds."));
        }
        if self.max_int_bits == 0 || self.max_int_bits > DEFAULT_MAX_JSON_INT_BITS {
            return Err(budget_error("JSON max_int_bits is out of bounds."));
        }
        if self.max_nodes == 0 || self.max_nodes > DEFAULT_MAX_JSON_NODES {
            return Err(budget_error("JSON max_nodes is out of bounds."));
        }
        if self.max_memory_bytes < 256 || self.max_memory_bytes > DEFAULT_MAX_JSON_MEMORY_BYTES {
            return Err(budget_error("JSON max_memory_bytes is out of bounds."));
        }
        if self.deadline_ms == 0 || self.deadline_ms > 30_000 {
            return Err(budget_error("JSON deadline_ms is out of bounds."));
        }
        if self.batch_size == 0 {
            return Err(ServiceError::bad_request("batch_size must be positive."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonNeutralType {
    String,
    Boolean,
    Integer,
    Float,
}

impl JsonNeutralType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Float => "float",
        }
    }

    pub fn to_physical(self) -> PhysicalType {
        match self {
            Self::String => PhysicalType::String,
            Self::Boolean => PhysicalType::Boolean,
            Self::Integer => PhysicalType::Int64,
            Self::Float => PhysicalType::Float64,
        }
    }

    fn to_arrow(self) -> DataType {
        match self {
            Self::String => DataType::Utf8,
            Self::Boolean => DataType::Boolean,
            Self::Integer => DataType::Int64,
            Self::Float => DataType::Float64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonPayloadInfo {
    pub columns: Vec<String>,
    pub row_count: usize,
}

#[derive(Debug, Clone)]
pub struct LocalJsonConnector {
    base_dir: PathBuf,
    relative_path: String,
    resolved: PathBuf,
    max_file_bytes: usize,
    limits: JsonLimits,
}

impl LocalJsonConnector {
    pub fn new(
        base_dir: impl Into<PathBuf>,
        relative_path: impl Into<String>,
        max_file_bytes: usize,
        batch_size: usize,
    ) -> ServiceResult<Self> {
        let limits = JsonLimits {
            max_bytes: max_file_bytes.min(DEFAULT_MAX_FILE_BYTES),
            batch_size,
            ..JsonLimits::default()
        };
        Self::with_limits(base_dir, relative_path, max_file_bytes, batch_size, limits)
    }

    pub fn with_limits(
        base_dir: impl Into<PathBuf>,
        relative_path: impl Into<String>,
        max_file_bytes: usize,
        batch_size: usize,
        limits: JsonLimits,
    ) -> ServiceResult<Self> {
        if max_file_bytes == 0 {
            return Err(ServiceError::bad_request(
                "max_file_bytes must be a positive int.",
            ));
        }
        if batch_size == 0 {
            return Err(ServiceError::bad_request(
                "batch_size must be a positive int.",
            ));
        }
        limits.validate()?;
        let base_dir = base_dir.into();
        let relative_path = relative_path.into();
        let resolved = resolve_within_sandbox(&base_dir, &relative_path)?;
        let ext = resolved
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if ext != "json" {
            return Err(ServiceError::bad_request(format!(
                "unsupported JSON extension '.{ext}'; expected .json"
            )));
        }
        let meta = std::fs::symlink_metadata(&resolved)
            .map_err(|_| ServiceError::bad_request("JSON file does not exist."))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(ServiceError::bad_request(
                "JSON file is not a regular file.",
            ));
        }
        let limit = max_file_bytes.min(limits.max_bytes);
        if meta.len() > limit as u64 {
            return Err(budget_error(
                "JSON file size exceeds the configured maximum.",
            ));
        }
        Ok(Self {
            base_dir,
            relative_path,
            resolved,
            max_file_bytes,
            limits,
        })
    }

    pub fn payload_info(&self) -> ServiceResult<JsonPayloadInfo> {
        let bytes = self.read_bytes()?;
        let parsed = parse_json_table(&bytes, false, &self.limits)?;
        Ok(JsonPayloadInfo {
            columns: parsed.columns,
            row_count: parsed.row_count,
        })
    }

    pub fn read_batches(&self, name: &str, columns: Option<&[&str]>) -> ServiceResult<TypedTable> {
        let bytes = self.read_bytes()?;
        read_json_bytes_batches(name, &bytes, columns, &self.limits)
    }

    fn read_bytes(&self) -> ServiceResult<Vec<u8>> {
        let resolved = resolve_within_sandbox(&self.base_dir, &self.relative_path)?;
        if resolved != self.resolved {
            return Err(ServiceError::bad_request(
                "JSON file path changed after initialization.",
            ));
        }
        let raw_target = self
            .base_dir
            .canonicalize()
            .map_err(|_| ServiceError::bad_request("JSON sandbox base directory is invalid."))?
            .join(&self.relative_path);
        if std::fs::symlink_metadata(&raw_target)
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false)
            || std::fs::symlink_metadata(&resolved)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false)
        {
            return Err(ServiceError::bad_request("JSON symlink path is forbidden."));
        }
        let read_limit = self.max_file_bytes.min(self.limits.max_bytes);
        let mut file = File::open(&resolved)
            .map_err(|_| ServiceError::bad_request("JSON file cannot be opened."))?;
        let meta = file
            .metadata()
            .map_err(|_| ServiceError::bad_request("JSON file cannot be opened."))?;
        if !meta.is_file() {
            return Err(ServiceError::bad_request(
                "JSON file is not a regular file.",
            ));
        }
        if meta.len() > read_limit as u64 {
            return Err(budget_error(
                "JSON file size exceeds the configured maximum.",
            ));
        }
        let mut buf = Vec::with_capacity((meta.len() as usize).min(read_limit));
        let mut chunk = [0u8; 65_536];
        loop {
            let remaining = read_limit.saturating_add(1).saturating_sub(buf.len());
            let cap = chunk.len().min(remaining);
            let read_now = file
                .read(&mut chunk[..cap])
                .map_err(|_| ServiceError::bad_request("JSON file cannot be read."))?;
            if read_now == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read_now]);
            if buf.len() > read_limit {
                return Err(budget_error(
                    "JSON file size exceeds the configured maximum.",
                ));
            }
        }
        Ok(buf)
    }
}

pub fn read_json_bytes_batches(
    name: &str,
    body: &[u8],
    selected_columns: Option<&[&str]>,
    limits: &JsonLimits,
) -> ServiceResult<TypedTable> {
    limits.validate()?;
    let parsed = parse_json_table(body, true, limits)?;
    let chosen: Vec<usize> = match selected_columns {
        None => (0..parsed.columns.len()).collect(),
        Some(names) => {
            let lookup: HashMap<&str, usize> = parsed
                .columns
                .iter()
                .enumerate()
                .map(|(idx, col)| (col.as_str(), idx))
                .collect();
            let mut indices = Vec::with_capacity(names.len());
            for wanted in names {
                let idx = lookup.get(wanted).ok_or_else(|| {
                    ServiceError::bad_request(format!(
                        "requested column not present in payload: {wanted:?}"
                    ))
                })?;
                indices.push(*idx);
            }
            indices
        }
    };
    let schema: Vec<PhysicalField> = chosen
        .iter()
        .map(|&idx| PhysicalField::new(&parsed.columns[idx], parsed.types[idx].to_physical(), true))
        .collect();
    let arrow_fields: Vec<Field> = chosen
        .iter()
        .map(|&idx| Field::new(&parsed.columns[idx], parsed.types[idx].to_arrow(), true))
        .collect();
    let built_arrow_schema = Arc::new(Schema::new(arrow_fields));
    let mut batches = Vec::new();
    let batch_size = limits.batch_size.max(1);
    let mut start = 0usize;
    while start < parsed.row_count {
        let end = (start + batch_size).min(parsed.row_count);
        let mut arrays: Vec<ArrayRef> = Vec::with_capacity(chosen.len());
        for &idx in &chosen {
            let ty = parsed.types[idx];
            let slice = &parsed.values[idx][start..end];
            arrays.push(build_json_array(slice, ty));
        }
        let batch = RecordBatch::try_new(Arc::clone(&built_arrow_schema), arrays)
            .map_err(ServiceError::internal)?;
        batches.push(batch);
        start = end;
    }
    Ok(TypedTable {
        name: name.to_owned(),
        schema,
        arrow_schema: built_arrow_schema,
        batches,
        row_count: parsed.row_count,
    })
}

fn build_json_array(values: &[Scalar], ty: JsonNeutralType) -> ArrayRef {
    match ty {
        JsonNeutralType::String => {
            let mut builder = StringBuilder::with_capacity(values.len(), values.len() * 8);
            for value in values {
                match value {
                    Scalar::Null => builder.append_null(),
                    Scalar::Str(text) => builder.append_value(text),
                    Scalar::Bool(flag) => {
                        builder.append_value(if *flag { "true" } else { "false" })
                    }
                    Scalar::Int(num) => builder.append_value(num.to_string()),
                    Scalar::Float(num) => builder.append_value(python_repr_f64(*num)),
                }
            }
            Arc::new(builder.finish())
        }
        JsonNeutralType::Boolean => {
            let mut builder = BooleanBuilder::with_capacity(values.len());
            for value in values {
                match value {
                    Scalar::Null => builder.append_null(),
                    Scalar::Bool(flag) => builder.append_value(*flag),
                    _ => builder.append_null(),
                }
            }
            Arc::new(builder.finish())
        }
        JsonNeutralType::Integer => {
            let mut builder = Int64Builder::with_capacity(values.len());
            for value in values {
                match value {
                    Scalar::Null => builder.append_null(),
                    Scalar::Bool(flag) => builder.append_value(i64::from(*flag)),
                    Scalar::Int(num) => builder.append_value(*num),
                    _ => builder.append_null(),
                }
            }
            Arc::new(builder.finish())
        }
        JsonNeutralType::Float => {
            let mut builder = Float64Builder::with_capacity(values.len());
            for value in values {
                match value {
                    Scalar::Null => builder.append_null(),
                    Scalar::Bool(flag) => builder.append_value(if *flag { 1.0 } else { 0.0 }),
                    Scalar::Int(num) => builder.append_value(*num as f64),
                    Scalar::Float(num) => builder.append_value(*num),
                    Scalar::Str(_) => builder.append_null(),
                }
            }
            Arc::new(builder.finish())
        }
    }
}

fn resolve_within_sandbox(base_dir: &Path, relative_path: &str) -> ServiceResult<PathBuf> {
    if relative_path.is_empty() || relative_path.contains('\0') {
        return Err(ServiceError::bad_request("JSON path must be non-empty."));
    }
    let rel = Path::new(relative_path);
    if rel.is_absolute() {
        return Err(ServiceError::bad_request(
            "Absolute paths are forbidden in JSON connector.",
        ));
    }
    for component in rel.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(ServiceError::bad_request(
                "Path traversal is forbidden in JSON connector.",
            ));
        }
    }
    let base = base_dir
        .canonicalize()
        .map_err(|_| ServiceError::bad_request("JSON sandbox base directory is invalid."))?;
    let candidate = base.join(rel);
    if std::fs::symlink_metadata(&candidate)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(ServiceError::bad_request("JSON symlink path is forbidden."));
    }
    let resolved = candidate
        .canonicalize()
        .map_err(|_| ServiceError::bad_request("JSON file does not exist."))?;
    if !resolved.starts_with(&base) {
        return Err(ServiceError::bad_request(
            "JSON path escapes the configured sandbox.",
        ));
    }
    Ok(resolved)
}

#[derive(Debug, Clone)]
enum Scalar {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Debug, Clone, Copy, Default)]
struct TypeTracker {
    has_bool: bool,
    has_int: bool,
    has_float: bool,
    has_string: bool,
}

impl TypeTracker {
    fn observe(&mut self, value: &Scalar) {
        match value {
            Scalar::Null => {}
            Scalar::Bool(_) => self.has_bool = true,
            Scalar::Int(_) => self.has_int = true,
            Scalar::Float(_) => self.has_float = true,
            Scalar::Str(_) => self.has_string = true,
        }
    }

    fn infer(self) -> JsonNeutralType {
        if self.has_string || (!self.has_bool && !self.has_int && !self.has_float) {
            return JsonNeutralType::String;
        }
        if self.has_bool && !self.has_int && !self.has_float {
            return JsonNeutralType::Boolean;
        }
        if !self.has_float {
            return JsonNeutralType::Integer;
        }
        JsonNeutralType::Float
    }
}

struct ParsedJsonTable {
    columns: Vec<String>,
    types: Vec<JsonNeutralType>,
    row_count: usize,
    values: Vec<Vec<Scalar>>,
}

struct Budget<'a> {
    limits: &'a JsonLimits,
    started: Instant,
    nodes: usize,
    work: usize,
    memory: usize,
}

impl<'a> Budget<'a> {
    fn new(input_len: usize, limits: &'a JsonLimits) -> ServiceResult<Self> {
        let work = input_len.div_ceil(64).max(1);
        if work > limits.max_work_units {
            return Err(budget_error("JSON exceeds the import work budget."));
        }
        if input_len > limits.max_memory_bytes {
            return Err(budget_error("JSON exceeds the import memory budget."));
        }
        Ok(Self {
            limits,
            started: Instant::now(),
            nodes: 0,
            work,
            memory: input_len,
        })
    }

    fn check_deadline(&self) -> ServiceResult<()> {
        if self.started.elapsed().as_millis() >= u128::from(self.limits.deadline_ms) {
            return Err(budget_error("JSON exceeds the import time budget."));
        }
        Ok(())
    }

    fn charge_work(&mut self, units: usize) -> ServiceResult<()> {
        self.work = self.work.saturating_add(units);
        if self.work > self.limits.max_work_units {
            return Err(budget_error("JSON exceeds the import work budget."));
        }
        if self.work.is_multiple_of(1024) {
            self.check_deadline()?;
        }
        Ok(())
    }

    fn admit_memory(&mut self, bytes: usize) -> ServiceResult<()> {
        self.memory = self.memory.saturating_add(bytes);
        if self.memory > self.limits.max_memory_bytes {
            return Err(budget_error("JSON exceeds the import memory budget."));
        }
        Ok(())
    }

    fn admit_node(&mut self, mem: usize) -> ServiceResult<()> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.limits.max_nodes {
            return Err(budget_error("JSON exceeds the import node budget."));
        }
        self.admit_memory(mem)?;
        self.charge_work(1)
    }
}

enum Nested {
    Null,
    Bool(bool),
    Int(i64),
    BigInt(String),
    Float(f64),
    Str(String),
    Array(Vec<Nested>),
    Object(Vec<(String, Nested)>),
}

enum ParsedNumber {
    Int(i64),
    BigInt(String),
    Float(f64),
}

struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_string(&mut self, max_string_bytes: usize) -> ServiceResult<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(ServiceError::bad_request("invalid JSON: expected string"));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if byte < 0x20 {
                return Err(ServiceError::bad_request(
                    "invalid JSON: unescaped control character",
                ));
            }
            if byte == b'\\' {
                self.pos += 1;
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err(ServiceError::bad_request(
                        "invalid JSON: unterminated escape",
                    ));
                };
                self.pos += 1;
                match esc {
                    b'"' => push_bounded(&mut out, "\"", max_string_bytes)?,
                    b'\\' => push_bounded(&mut out, "\\", max_string_bytes)?,
                    b'/' => push_bounded(&mut out, "/", max_string_bytes)?,
                    b'b' => push_char_bounded(&mut out, '\x08', max_string_bytes)?,
                    b'f' => push_char_bounded(&mut out, '\x0c', max_string_bytes)?,
                    b'n' => push_char_bounded(&mut out, '\n', max_string_bytes)?,
                    b'r' => push_char_bounded(&mut out, '\r', max_string_bytes)?,
                    b't' => push_char_bounded(&mut out, '\t', max_string_bytes)?,
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.pos + 2 > self.bytes.len()
                                || self.bytes[self.pos] != b'\\'
                                || self.bytes[self.pos + 1] != b'u'
                            {
                                return Err(ServiceError::bad_request(
                                    "JSON contains an unpaired UTF-16 surrogate.",
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(ServiceError::bad_request(
                                    "JSON contains an unpaired UTF-16 surrogate.",
                                ));
                            }
                            let cp = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(cp).ok_or_else(|| {
                                ServiceError::bad_request(
                                    "JSON contains an invalid Unicode scalar.",
                                )
                            })?;
                            push_char_bounded(&mut out, ch, max_string_bytes)?;
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(ServiceError::bad_request(
                                "JSON contains an unpaired UTF-16 surrogate.",
                            ));
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or_else(|| {
                                ServiceError::bad_request(
                                    "JSON contains an invalid Unicode scalar.",
                                )
                            })?;
                            push_char_bounded(&mut out, ch, max_string_bytes)?;
                        }
                    }
                    _ => {
                        return Err(ServiceError::bad_request(
                            "invalid JSON: invalid escape sequence",
                        ));
                    }
                }
                continue;
            }
            if byte < 0x80 {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let ch = self.bytes[self.pos];
                    if !(0x20..0x80).contains(&ch) || ch == b'"' || ch == b'\\' {
                        break;
                    }
                    self.pos += 1;
                }
                let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| ServiceError::bad_request("JSON file is not valid UTF-8"))?;
                push_bounded(&mut out, slice, max_string_bytes)?;
            } else {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos] & 0b1100_0000) == 0b1000_0000
                {
                    self.pos += 1;
                }
                let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| ServiceError::bad_request("JSON file is not valid UTF-8"))?;
                push_bounded(&mut out, slice, max_string_bytes)?;
            }
        }
        Err(ServiceError::bad_request(
            "invalid JSON: unterminated string",
        ))
    }

    fn parse_key(&mut self, max_string_bytes: usize) -> ServiceResult<String> {
        self.skip_ws();
        self.parse_string(max_string_bytes)
    }

    fn parse_hex4(&mut self) -> ServiceResult<u16> {
        if self.pos + 4 > self.bytes.len() {
            return Err(ServiceError::bad_request(
                "invalid JSON: incomplete unicode escape",
            ));
        }
        let mut value: u16 = 0;
        for &byte in &self.bytes[self.pos..self.pos + 4] {
            let digit = match byte {
                b'0'..=b'9' => u16::from(byte - b'0'),
                b'a'..=b'f' => u16::from(byte - b'a' + 10),
                b'A'..=b'F' => u16::from(byte - b'A' + 10),
                _ => {
                    return Err(ServiceError::bad_request(
                        "invalid JSON: invalid hex digit in unicode escape",
                    ));
                }
            };
            value = (value << 4) | digit;
        }
        self.pos += 4;
        Ok(value)
    }

    fn parse_literal(&mut self, literal: &[u8]) -> ServiceResult<()> {
        if self.bytes[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(ServiceError::bad_request(
                "invalid JSON: unexpected literal",
            ))
        }
    }

    fn parse_number(&mut self, max_int_bits: usize) -> ServiceResult<ParsedNumber> {
        let rest = &self.bytes[self.pos..];
        for kw in [
            b"NaN".as_slice(),
            b"Infinity".as_slice(),
            b"-Infinity".as_slice(),
        ] {
            if rest.starts_with(kw)
                && matches!(
                    rest.get(kw.len()),
                    None | Some(b' ' | b'\t' | b'\n' | b'\r' | b',' | b'}' | b']')
                )
            {
                return Err(ServiceError::bad_request(
                    "non-finite JSON number is unsupported",
                ));
            }
        }
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        match self.bytes.get(self.pos).copied() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                    return Err(ServiceError::bad_request(
                        "invalid JSON: leading zero in number",
                    ));
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(ServiceError::bad_request("invalid JSON: malformed number"));
            }
        }
        let int_end = self.pos;
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(ServiceError::bad_request(
                    "invalid JSON: expected fractional digits",
                ));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(ServiceError::bad_request(
                    "invalid JSON: expected exponent digits",
                ));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| ServiceError::bad_request("JSON file is not valid UTF-8"))?;
        if is_float {
            let value = token
                .parse::<f64>()
                .map_err(|_| ServiceError::bad_request("invalid JSON: malformed float"))?;
            if !value.is_finite() {
                return Err(ServiceError::bad_request(
                    "non-finite JSON number is unsupported",
                ));
            }
            Ok(ParsedNumber::Float(value))
        } else {
            let digits = std::str::from_utf8(&self.bytes[int_start..int_end])
                .map_err(|_| ServiceError::bad_request("JSON file is not valid UTF-8"))?;
            let bits = int_bit_length(digits, max_int_bits)?;
            if bits > max_int_bits {
                return Err(budget_error("JSON integer exceeds bit budget."));
            }
            if let Ok(value) = token.parse::<i64>() {
                Ok(ParsedNumber::Int(value))
            } else {
                Ok(ParsedNumber::BigInt(token.to_owned()))
            }
        }
    }
}

fn push_bounded(out: &mut String, text: &str, max_bytes: usize) -> ServiceResult<()> {
    if out.len().saturating_add(text.len()) > max_bytes {
        return Err(budget_error(
            "JSON string exceeds the import string byte budget.",
        ));
    }
    out.push_str(text);
    Ok(())
}

fn push_char_bounded(out: &mut String, ch: char, max_bytes: usize) -> ServiceResult<()> {
    if out.len().saturating_add(ch.len_utf8()) > max_bytes {
        return Err(budget_error(
            "JSON string exceeds the import string byte budget.",
        ));
    }
    out.push(ch);
    Ok(())
}

fn int_bit_length(digits: &str, max_bits: usize) -> ServiceResult<usize> {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Ok(0);
    }
    if trimmed.len() > MAX_JSON_INT_DIGITS {
        return Err(budget_error("JSON integer exceeds bit budget."));
    }
    let min_bits = ((trimmed.len() - 1) * 332_192) / 100_000 + 1;
    if min_bits > max_bits {
        return Err(budget_error("JSON integer exceeds bit budget."));
    }
    let mut limbs: Vec<u32> = Vec::with_capacity(trimmed.len().div_ceil(9));
    let mut idx = 0usize;
    while idx < trimmed.len() {
        let end = (idx + 9).min(trimmed.len());
        let chunk = trimmed[idx..end]
            .parse::<u64>()
            .map_err(|_| ServiceError::bad_request("invalid JSON: malformed integer"))?;
        let mul = 10_u64.pow((end - idx) as u32);
        let mut carry = chunk;
        for limb in &mut limbs {
            let prod = u64::from(*limb) * mul + carry;
            *limb = prod as u32;
            carry = prod >> 32;
        }
        if carry > 0 {
            limbs.push(carry as u32);
        }
        if limbs.len() > max_bits.div_ceil(32) + 1 {
            return Err(budget_error("JSON integer exceeds bit budget."));
        }
        idx = end;
    }
    let top = *limbs.last().unwrap_or(&0);
    if top == 0 {
        return Ok(0);
    }
    Ok((limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize))
}

fn parse_nested(
    scanner: &mut Scanner<'_>,
    budget: &mut Budget<'_>,
    limits: &JsonLimits,
    depth: usize,
) -> ServiceResult<Nested> {
    if depth > limits.max_depth {
        return Err(budget_error(
            "JSON exceeds the import nesting depth budget.",
        ));
    }
    let Some(byte) = scanner.peek() else {
        return Err(ServiceError::bad_request("invalid JSON: expected value"));
    };
    match byte {
        b'[' => {
            budget.admit_node(48)?;
            scanner.pos += 1;
            let mut items = Vec::new();
            if scanner.peek() == Some(b']') {
                scanner.pos += 1;
                return Ok(Nested::Array(items));
            }
            loop {
                items.push(parse_nested(scanner, budget, limits, depth + 1)?);
                match scanner.peek() {
                    Some(b',') => scanner.pos += 1,
                    Some(b']') => {
                        scanner.pos += 1;
                        return Ok(Nested::Array(items));
                    }
                    _ => {
                        return Err(ServiceError::bad_request(
                            "invalid JSON: expected comma or array end",
                        ));
                    }
                }
            }
        }
        b'{' => {
            budget.admit_node(48)?;
            scanner.pos += 1;
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            if scanner.peek() == Some(b'}') {
                scanner.pos += 1;
                return Ok(Nested::Object(entries));
            }
            loop {
                let key = scanner.parse_key(limits.max_string_bytes)?;
                budget.admit_node(24 + key.len())?;
                if !seen.insert(key.clone()) {
                    return Err(ServiceError::bad_request(
                        "duplicate JSON object key is unsupported",
                    ));
                }
                if scanner.peek() != Some(b':') {
                    return Err(ServiceError::bad_request("invalid JSON: expected colon"));
                }
                scanner.pos += 1;
                let value = parse_nested(scanner, budget, limits, depth + 1)?;
                entries.push((key, value));
                match scanner.peek() {
                    Some(b',') => scanner.pos += 1,
                    Some(b'}') => {
                        scanner.pos += 1;
                        return Ok(Nested::Object(entries));
                    }
                    _ => {
                        return Err(ServiceError::bad_request(
                            "invalid JSON: expected comma or object end",
                        ));
                    }
                }
            }
        }
        b'"' => {
            let text = scanner.parse_string(limits.max_string_bytes)?;
            budget.admit_node(24 + text.len())?;
            Ok(Nested::Str(text))
        }
        b't' => {
            scanner.parse_literal(b"true")?;
            budget.admit_node(16)?;
            Ok(Nested::Bool(true))
        }
        b'f' => {
            scanner.parse_literal(b"false")?;
            budget.admit_node(16)?;
            Ok(Nested::Bool(false))
        }
        b'n' => {
            scanner.parse_literal(b"null")?;
            budget.admit_node(16)?;
            Ok(Nested::Null)
        }
        _ => match scanner.parse_number(limits.max_int_bits)? {
            ParsedNumber::Int(value) => {
                budget.admit_node(16)?;
                Ok(Nested::Int(value))
            }
            ParsedNumber::BigInt(text) => {
                budget.admit_node(24 + text.len())?;
                Ok(Nested::BigInt(text))
            }
            ParsedNumber::Float(value) => {
                budget.admit_node(16)?;
                Ok(Nested::Float(value))
            }
        },
    }
}

fn canonicalize_nested(value: &Nested, out: &mut String, max_bytes: usize) -> ServiceResult<()> {
    match value {
        Nested::Null => push_bounded(out, "null", max_bytes),
        Nested::Bool(true) => push_bounded(out, "true", max_bytes),
        Nested::Bool(false) => push_bounded(out, "false", max_bytes),
        Nested::Int(num) => push_bounded(out, &num.to_string(), max_bytes),
        Nested::BigInt(text) => push_bounded(out, text, max_bytes),
        Nested::Float(num) => push_bounded(out, &python_repr_f64(*num), max_bytes),
        Nested::Str(text) => write_nested_str(text, out, max_bytes),
        Nested::Array(items) => {
            push_bounded(out, "[", max_bytes)?;
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    push_bounded(out, ",", max_bytes)?;
                }
                canonicalize_nested(item, out, max_bytes)?;
            }
            push_bounded(out, "]", max_bytes)
        }
        Nested::Object(entries) => {
            let sorted: BTreeMap<&str, &Nested> = entries
                .iter()
                .map(|(key, val)| (key.as_str(), val))
                .collect();
            push_bounded(out, "{", max_bytes)?;
            for (idx, (key, val)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    push_bounded(out, ",", max_bytes)?;
                }
                write_nested_str(key, out, max_bytes)?;
                push_bounded(out, ":", max_bytes)?;
                canonicalize_nested(val, out, max_bytes)?;
            }
            push_bounded(out, "}", max_bytes)
        }
    }
}

fn write_nested_str(text: &str, out: &mut String, max_bytes: usize) -> ServiceResult<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    push_bounded(out, "\"", max_bytes)?;
    for ch in text.chars() {
        match ch {
            '"' => push_bounded(out, "\\\"", max_bytes)?,
            '\\' => push_bounded(out, "\\\\", max_bytes)?,
            '\x08' => push_bounded(out, "\\b", max_bytes)?,
            '\t' => push_bounded(out, "\\t", max_bytes)?,
            '\n' => push_bounded(out, "\\n", max_bytes)?,
            '\x0c' => push_bounded(out, "\\f", max_bytes)?,
            '\r' => push_bounded(out, "\\r", max_bytes)?,
            c if (c as u32) < 0x20 => {
                let code = c as u8;
                let esc = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX[(code >> 4) as usize],
                    HEX[(code & 0x0f) as usize],
                ];
                let text = std::str::from_utf8(&esc).unwrap_or("");
                push_bounded(out, text, max_bytes)?;
            }
            c => push_char_bounded(out, c, max_bytes)?,
        }
    }
    push_bounded(out, "\"", max_bytes)
}

fn parse_json_table(
    body: &[u8],
    include_values: bool,
    limits: &JsonLimits,
) -> ServiceResult<ParsedJsonTable> {
    if body.len() > limits.max_bytes {
        return Err(budget_error("JSON exceeds the import byte budget."));
    }
    if body.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(ServiceError::bad_request(
            "invalid JSON: unexpected UTF-8 BOM",
        ));
    }
    if std::str::from_utf8(body).is_err() {
        return Err(ServiceError::bad_request("JSON file is not valid UTF-8"));
    }
    let mut budget = Budget::new(body.len(), limits)?;
    let mut scanner = Scanner::new(body);
    let Some(root) = scanner.peek() else {
        return Err(ServiceError::bad_request("invalid JSON: empty document"));
    };
    if root != b'[' {
        return Err(ServiceError::bad_request(
            "root JSON must be an array of objects",
        ));
    }
    budget.admit_node(32)?;
    scanner.pos += 1;

    let mut columns: Vec<String> = Vec::new();
    let mut col_map: HashMap<String, usize> = HashMap::new();
    let mut trackers: Vec<TypeTracker> = Vec::new();
    let mut values: Vec<Vec<Scalar>> = Vec::new();
    let mut row_count = 0usize;
    let mut parsed_cells = 0usize;

    if scanner.peek() == Some(b']') {
        scanner.pos += 1;
    } else {
        loop {
            let Some(elem) = scanner.peek() else {
                return Err(ServiceError::bad_request(
                    "invalid JSON: unterminated root array",
                ));
            };
            if elem != b'{' {
                return Err(ServiceError::bad_request(format!(
                    "element {row_count} is not a JSON object"
                )));
            }
            if row_count >= limits.max_rows {
                return Err(budget_error("JSON exceeds the import row budget."));
            }
            if 2 > limits.max_depth {
                return Err(budget_error(
                    "JSON exceeds the import nesting depth budget.",
                ));
            }
            budget.admit_node(48)?;
            scanner.pos += 1;

            let mut row_seen = HashSet::new();
            let mut row_cells: Vec<(usize, Scalar)> = Vec::new();
            if scanner.peek() == Some(b'}') {
                scanner.pos += 1;
            } else {
                loop {
                    let key = scanner.parse_key(limits.max_string_bytes)?;
                    budget.admit_node(24 + key.len())?;
                    if !row_seen.insert(key.clone()) {
                        return Err(ServiceError::bad_request(
                            "duplicate JSON object key is unsupported",
                        ));
                    }
                    if scanner.peek() != Some(b':') {
                        return Err(ServiceError::bad_request("invalid JSON: expected colon"));
                    }
                    scanner.pos += 1;
                    let col_idx = if let Some(&existing) = col_map.get(&key) {
                        existing
                    } else {
                        if columns.len() >= limits.max_columns {
                            return Err(budget_error("JSON exceeds the import column budget."));
                        }
                        let new_idx = columns.len();
                        let projected = (row_count + 1).saturating_mul(new_idx + 1);
                        if projected > limits.max_cells {
                            return Err(budget_error("JSON exceeds the import cell budget."));
                        }
                        budget.admit_memory(64 + key.len() + row_count.saturating_mul(16))?;
                        col_map.insert(key.clone(), new_idx);
                        columns.push(key);
                        trackers.push(TypeTracker::default());
                        if include_values {
                            values.push(vec![Scalar::Null; row_count]);
                        }
                        new_idx
                    };
                    parsed_cells = parsed_cells.saturating_add(1);
                    if parsed_cells > limits.max_cells {
                        return Err(budget_error("JSON exceeds the import cell budget."));
                    }
                    let Some(val_byte) = scanner.peek() else {
                        return Err(ServiceError::bad_request("invalid JSON: expected value"));
                    };
                    let scalar = match val_byte {
                        b'{' | b'[' => {
                            let nested = parse_nested(&mut scanner, &mut budget, limits, 3)?;
                            let mut canon = String::new();
                            canonicalize_nested(&nested, &mut canon, limits.max_string_bytes)?;
                            Scalar::Str(canon)
                        }
                        b'"' => {
                            let text = scanner.parse_string(limits.max_string_bytes)?;
                            budget.admit_node(24 + text.len())?;
                            Scalar::Str(text)
                        }
                        b't' => {
                            scanner.parse_literal(b"true")?;
                            budget.admit_node(16)?;
                            Scalar::Bool(true)
                        }
                        b'f' => {
                            scanner.parse_literal(b"false")?;
                            budget.admit_node(16)?;
                            Scalar::Bool(false)
                        }
                        b'n' => {
                            scanner.parse_literal(b"null")?;
                            budget.admit_node(16)?;
                            Scalar::Null
                        }
                        _ => match scanner.parse_number(limits.max_int_bits)? {
                            ParsedNumber::Int(num) => {
                                budget.admit_node(16)?;
                                Scalar::Int(num)
                            }
                            ParsedNumber::BigInt(text) => {
                                budget.admit_node(24 + text.len())?;
                                Scalar::Str(text)
                            }
                            ParsedNumber::Float(num) => {
                                budget.admit_node(16)?;
                                Scalar::Float(num)
                            }
                        },
                    };
                    trackers[col_idx].observe(&scalar);
                    if include_values {
                        row_cells.push((col_idx, scalar));
                    }
                    match scanner.peek() {
                        Some(b',') => scanner.pos += 1,
                        Some(b'}') => {
                            scanner.pos += 1;
                            break;
                        }
                        _ => {
                            return Err(ServiceError::bad_request(
                                "invalid JSON: expected comma or object end",
                            ));
                        }
                    }
                }
            }
            row_count += 1;
            if row_count.saturating_mul(columns.len()) > limits.max_cells {
                return Err(budget_error("JSON exceeds the import cell budget."));
            }
            if include_values {
                budget.admit_memory(columns.len().saturating_mul(16))?;
                for col in &mut values {
                    col.push(Scalar::Null);
                }
                for (col_idx, scalar) in row_cells {
                    values[col_idx][row_count - 1] = scalar;
                }
            }
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b']') => {
                    scanner.pos += 1;
                    break;
                }
                _ => {
                    return Err(ServiceError::bad_request(
                        "invalid JSON: expected comma or array end",
                    ));
                }
            }
        }
    }
    if scanner.peek().is_some() {
        return Err(ServiceError::bad_request("invalid JSON: trailing data"));
    }
    budget.check_deadline()?;
    let types = trackers.into_iter().map(TypeTracker::infer).collect();
    Ok(ParsedJsonTable {
        columns,
        types,
        row_count,
        values,
    })
}
