use crate::{Deadline, ErrorKind, IngestError, PROTOCOL_VERSION};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

pub const JSON_PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_MAX_JSON_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_JSON_ROWS: usize = 100_000;
pub const DEFAULT_MAX_JSON_COLUMNS: usize = 1_024;
pub const MAX_JSON_COLUMNS_CAP: usize = 4_096;
pub const DEFAULT_MAX_JSON_CELLS: usize = 2_000_000;
pub const DEFAULT_MAX_JSON_NODES: usize = 2_000_000;
pub const DEFAULT_MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_DEPTH_CAP: usize = 128;
pub const DEFAULT_MAX_JSON_STRING_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_JSON_INT_BITS: usize = 14_284;
pub const MAX_JSON_INT_DIGITS: usize = 4_300;
pub const DEFAULT_MAX_JSON_WORK_UNITS: usize = 4_000_000;
pub const MAX_JSON_WORK_UNITS_CAP: usize = 8_000_000;
pub const DEFAULT_MAX_JSON_MEMORY_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_MAX_JSON_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_JSON_DEADLINE_MS: u64 = 10_000;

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
    pub max_output_bytes: usize,
    pub deadline_ms: u64,
}

impl Default for JsonLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_JSON_BYTES,
            max_rows: DEFAULT_MAX_JSON_ROWS,
            max_columns: DEFAULT_MAX_JSON_COLUMNS,
            max_cells: DEFAULT_MAX_JSON_CELLS,
            max_nodes: DEFAULT_MAX_JSON_NODES,
            max_depth: DEFAULT_MAX_JSON_DEPTH,
            max_string_bytes: DEFAULT_MAX_JSON_STRING_BYTES,
            max_int_bits: DEFAULT_MAX_JSON_INT_BITS,
            max_work_units: DEFAULT_MAX_JSON_WORK_UNITS,
            max_memory_bytes: DEFAULT_MAX_JSON_MEMORY_BYTES,
            max_output_bytes: DEFAULT_MAX_JSON_OUTPUT_BYTES,
            deadline_ms: DEFAULT_JSON_DEADLINE_MS,
        }
    }
}

pub fn parse_json_limits(obj: Option<&Map<String, Value>>) -> Result<JsonLimits, IngestError> {
    let mut limits = JsonLimits::default();
    let Some(map) = obj else {
        return Ok(limits);
    };
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "max_bytes"
                | "max_rows"
                | "max_columns"
                | "max_cells"
                | "max_nodes"
                | "max_depth"
                | "max_string_bytes"
                | "max_int_bits"
                | "max_work_units"
                | "max_memory_bytes"
                | "max_output_bytes"
                | "deadline_ms"
        ) {
            return Err(IngestError::invalid(
                "protocol_invalid",
                "Invalid JSON limits field.",
            ));
        }
    }
    if let Some(v) = map.get("max_bytes") {
        let n = parse_usize_limit(v, "Invalid max_bytes.")?;
        if n == 0 || n > DEFAULT_MAX_JSON_BYTES {
            return Err(IngestError::budget("byte_budget", "Invalid max_bytes."));
        }
        limits.max_bytes = n;
    }
    if let Some(v) = map.get("max_rows") {
        let n = parse_usize_limit(v, "Invalid max_rows.")?;
        if n > DEFAULT_MAX_JSON_ROWS {
            return Err(IngestError::budget("row_budget", "Invalid max_rows."));
        }
        limits.max_rows = n;
    }
    if let Some(v) = map.get("max_columns") {
        let n = parse_usize_limit(v, "Invalid max_columns.")?;
        if n == 0 || n > MAX_JSON_COLUMNS_CAP {
            return Err(IngestError::budget("column_budget", "Invalid max_columns."));
        }
        limits.max_columns = n;
    }
    if let Some(v) = map.get("max_cells") {
        let n = parse_usize_limit(v, "Invalid max_cells.")?;
        if n > DEFAULT_MAX_JSON_CELLS {
            return Err(IngestError::budget("cell_budget", "Invalid max_cells."));
        }
        limits.max_cells = n;
    }
    if let Some(v) = map.get("max_nodes") {
        let n = parse_usize_limit(v, "Invalid max_nodes.")?;
        if n == 0 || n > DEFAULT_MAX_JSON_NODES {
            return Err(IngestError::budget("node_budget", "Invalid max_nodes."));
        }
        limits.max_nodes = n;
    }
    if let Some(v) = map.get("max_depth") {
        let n = parse_usize_limit(v, "Invalid max_depth.")?;
        if n == 0 || n > MAX_JSON_DEPTH_CAP {
            return Err(IngestError::budget("depth_budget", "Invalid max_depth."));
        }
        limits.max_depth = n;
    }
    if let Some(v) = map.get("max_string_bytes") {
        let n = parse_usize_limit(v, "Invalid max_string_bytes.")?;
        if n == 0 || n > DEFAULT_MAX_JSON_BYTES {
            return Err(IngestError::budget(
                "string_budget",
                "Invalid max_string_bytes.",
            ));
        }
        limits.max_string_bytes = n;
    }
    if let Some(v) = map.get("max_int_bits") {
        let n = parse_usize_limit(v, "Invalid max_int_bits.")?;
        if n == 0 || n > DEFAULT_MAX_JSON_INT_BITS {
            return Err(IngestError::budget(
                "int_bit_budget",
                "Invalid max_int_bits.",
            ));
        }
        limits.max_int_bits = n;
    }
    if let Some(v) = map.get("max_work_units") {
        let n = parse_usize_limit(v, "Invalid max_work_units.")?;
        if n == 0 || n > MAX_JSON_WORK_UNITS_CAP {
            return Err(IngestError::budget(
                "work_budget",
                "Invalid max_work_units.",
            ));
        }
        limits.max_work_units = n;
    }
    if let Some(v) = map.get("max_memory_bytes") {
        let n = parse_usize_limit(v, "Invalid max_memory_bytes.")?;
        if !(256..=DEFAULT_MAX_JSON_MEMORY_BYTES).contains(&n) {
            return Err(IngestError::budget(
                "memory_budget",
                "Invalid max_memory_bytes.",
            ));
        }
        limits.max_memory_bytes = n;
    }
    if let Some(v) = map.get("max_output_bytes") {
        let n = parse_usize_limit(v, "Invalid max_output_bytes.")?;
        if !(128..=DEFAULT_MAX_JSON_OUTPUT_BYTES).contains(&n) {
            return Err(IngestError::budget(
                "output_budget",
                "Invalid max_output_bytes.",
            ));
        }
        limits.max_output_bytes = n;
    }
    if let Some(v) = map.get("deadline_ms") {
        let n = v
            .as_u64()
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid deadline_ms."))?;
        if n == 0 || n > 30_000 {
            return Err(IngestError::budget(
                "deadline_exceeded",
                "Invalid deadline_ms.",
            ));
        }
        limits.deadline_ms = n;
    }
    Ok(limits)
}

fn parse_usize_limit(value: &Value, msg: &'static str) -> Result<usize, IngestError> {
    value
        .as_u64()
        .and_then(|x| usize::try_from(x).ok())
        .ok_or_else(|| IngestError::invalid("protocol_invalid", msg))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeutralType {
    String,
    Boolean,
    Integer,
    Float,
}

impl NeutralType {
    pub fn as_str(self) -> &'static str {
        match self {
            NeutralType::String => "string",
            NeutralType::Boolean => "boolean",
            NeutralType::Integer => "integer",
            NeutralType::Float => "float",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ColumnTypeTracker {
    has_bool: bool,
    has_int: bool,
    has_float: bool,
    has_string: bool,
}

impl ColumnTypeTracker {
    fn observe(&mut self, cell: &CanonicalScalar) {
        match cell {
            CanonicalScalar::Null => {}
            CanonicalScalar::Bool(_) => self.has_bool = true,
            CanonicalScalar::Int64(_) => self.has_int = true,
            CanonicalScalar::Float(_) => self.has_float = true,
            CanonicalScalar::Str(_) => self.has_string = true,
        }
    }

    fn infer(self) -> NeutralType {
        if self.has_string {
            return NeutralType::String;
        }
        if !self.has_bool && !self.has_int && !self.has_float {
            return NeutralType::String;
        }
        if self.has_bool && !self.has_int && !self.has_float {
            return NeutralType::Boolean;
        }
        if !self.has_float {
            return NeutralType::Integer;
        }
        NeutralType::Float
    }
}

#[derive(Debug, Clone)]
enum CanonicalScalar {
    Null,
    Bool(bool),
    Int64(i64),
    Float(f64),
    Str(String),
}

enum NestedValue {
    Null,
    Bool(bool),
    Int64(i64),
    BigInt(String),
    Float(f64),
    Str(String),
    Array(Vec<NestedValue>),
    Object(Vec<(String, NestedValue)>),
}

fn drop_nested_iteratively(root: NestedValue) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            NestedValue::Array(items) => {
                for item in items {
                    if matches!(item, NestedValue::Array(_) | NestedValue::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            NestedValue::Object(entries) => {
                for (_, item) in entries {
                    if matches!(item, NestedValue::Array(_) | NestedValue::Object(_)) {
                        stack.push(item);
                    }
                }
            }
            _ => {}
        }
    }
}

struct BudgetTracker<'a> {
    limits: &'a JsonLimits,
    deadline: Deadline,
    nodes: usize,
    work_units: usize,
    memory_bytes: usize,
}

impl<'a> BudgetTracker<'a> {
    fn new(input_len: usize, limits: &'a JsonLimits) -> Result<Self, IngestError> {
        let initial_work = input_len.div_ceil(64).max(1);
        if initial_work > limits.max_work_units {
            return Err(IngestError::budget(
                "work_budget",
                "JSON exceeds the import work budget.",
            ));
        }
        if input_len > limits.max_memory_bytes {
            return Err(IngestError::budget(
                "memory_budget",
                "JSON exceeds the import memory budget.",
            ));
        }
        Ok(Self {
            limits,
            deadline: Deadline::start(limits.deadline_ms),
            nodes: 0,
            work_units: initial_work,
            memory_bytes: input_len,
        })
    }

    fn charge_work(&mut self, units: usize) -> Result<(), IngestError> {
        self.work_units = self.work_units.saturating_add(units);
        if self.work_units > self.limits.max_work_units {
            return Err(IngestError::budget(
                "work_budget",
                "JSON exceeds the import work budget.",
            ));
        }
        if self.work_units.is_multiple_of(1024) {
            self.deadline.check().map_err(|_| {
                IngestError::budget("deadline_exceeded", "JSON exceeds the import time budget.")
            })?;
        }
        Ok(())
    }

    fn admit_node(&mut self, extra_mem: usize) -> Result<(), IngestError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.limits.max_nodes {
            return Err(IngestError::budget(
                "node_budget",
                "JSON exceeds the import node budget.",
            ));
        }
        self.admit_memory(extra_mem)?;
        self.charge_work(1)
    }

    fn admit_memory(&mut self, extra_mem: usize) -> Result<(), IngestError> {
        self.memory_bytes = self.memory_bytes.saturating_add(extra_mem);
        if self.memory_bytes > self.limits.max_memory_bytes {
            return Err(IngestError::budget(
                "memory_budget",
                "JSON exceeds the import memory budget.",
            ));
        }
        Ok(())
    }

    fn admit_pending(&self, pending: usize, additional: usize) -> Result<(), IngestError> {
        let total_pending = pending.saturating_add(additional);
        if total_pending.saturating_add(self.nodes) > self.limits.max_nodes {
            return Err(IngestError::budget(
                "node_budget",
                "JSON exceeds the import node budget.",
            ));
        }
        let pending_mem = total_pending.saturating_mul(64);
        if self.memory_bytes.saturating_add(pending_mem) > self.limits.max_memory_bytes {
            return Err(IngestError::budget(
                "memory_budget",
                "JSON exceeds the import memory budget.",
            ));
        }
        Ok(())
    }
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScanner<'a> {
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

    fn parse_string(&mut self, max_string_bytes: usize) -> Result<String, IngestError> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: expected string",
            ));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: unescaped control character",
                ));
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err(IngestError::invalid(
                        "json_malformed",
                        "invalid JSON: unterminated escape",
                    ));
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => push_str_bounded(&mut out, "\"", max_string_bytes)?,
                    b'\\' => push_str_bounded(&mut out, "\\", max_string_bytes)?,
                    b'/' => push_str_bounded(&mut out, "/", max_string_bytes)?,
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
                                return Err(IngestError::invalid(
                                    "json_invalid_surrogate",
                                    "JSON contains an unpaired UTF-16 surrogate.",
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(IngestError::invalid(
                                    "json_invalid_surrogate",
                                    "JSON contains an unpaired UTF-16 surrogate.",
                                ));
                            }
                            let cp =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(cp).ok_or_else(|| {
                                IngestError::invalid(
                                    "json_invalid_surrogate",
                                    "JSON contains an invalid Unicode scalar.",
                                )
                            })?;
                            push_char_bounded(&mut out, ch, max_string_bytes)?;
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(IngestError::invalid(
                                "json_invalid_surrogate",
                                "JSON contains an unpaired UTF-16 surrogate.",
                            ));
                        } else {
                            let ch = char::from_u32(code as u32).ok_or_else(|| {
                                IngestError::invalid(
                                    "json_invalid_surrogate",
                                    "JSON contains an invalid Unicode scalar.",
                                )
                            })?;
                            push_char_bounded(&mut out, ch, max_string_bytes)?;
                        }
                    }
                    _ => {
                        return Err(IngestError::invalid(
                            "json_malformed",
                            "invalid JSON: invalid escape sequence",
                        ));
                    }
                }
                continue;
            }
            if b < 0x80 {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let ch = self.bytes[self.pos];
                    if !(0x20..0x80).contains(&ch) || ch == b'"' || ch == b'\\' {
                        break;
                    }
                    self.pos += 1;
                }
                let slice = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
                    IngestError::invalid("json_invalid_utf8", "JSON file is not valid UTF-8")
                })?;
                push_str_bounded(&mut out, slice, max_string_bytes)?;
            } else {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos] & 0b1100_0000) == 0b1000_0000
                {
                    self.pos += 1;
                }
                let slice = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
                    IngestError::invalid("json_invalid_utf8", "JSON file is not valid UTF-8")
                })?;
                push_str_bounded(&mut out, slice, max_string_bytes)?;
            }
        }
        Err(IngestError::invalid(
            "json_malformed",
            "invalid JSON: unterminated string",
        ))
    }

    fn parse_hex4(&mut self) -> Result<u16, IngestError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: incomplete unicode escape",
            ));
        }
        let mut val: u16 = 0;
        for &b in &self.bytes[self.pos..self.pos + 4] {
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(IngestError::invalid(
                        "json_malformed",
                        "invalid JSON: invalid hex digit in unicode escape",
                    ));
                }
            };
            val = (val << 4) | digit;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_literal(&mut self, literal: &[u8]) -> Result<(), IngestError> {
        if self.bytes[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: unexpected literal",
            ))
        }
    }

    fn parse_number(&mut self, max_int_bits: usize) -> Result<ParsedNumber, IngestError> {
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
                return Err(IngestError::unsupported(
                    "json_nonfinite_number",
                    "non-finite JSON number is unsupported in native ingest",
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
                    return Err(IngestError::invalid(
                        "json_malformed",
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
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: malformed number",
                ));
            }
        }
        let int_end = self.pos;
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(IngestError::invalid(
                    "json_malformed",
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
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: expected exponent digits",
                ));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
            IngestError::invalid("json_invalid_utf8", "JSON file is not valid UTF-8")
        })?;
        if is_float {
            let val: f64 = token.parse().map_err(|_| {
                IngestError::invalid("json_malformed", "invalid JSON: malformed float")
            })?;
            if !val.is_finite() {
                return Err(IngestError::unsupported(
                    "json_nonfinite_number",
                    "non-finite JSON number is unsupported in native ingest",
                ));
            }
            Ok(ParsedNumber::Float(val))
        } else {
            let digits = std::str::from_utf8(&self.bytes[int_start..int_end]).map_err(|_| {
                IngestError::invalid("json_invalid_utf8", "JSON file is not valid UTF-8")
            })?;
            let bits = exact_int_bit_length(digits, max_int_bits)?;
            if bits > max_int_bits {
                return Err(IngestError::budget(
                    "int_bit_budget",
                    "JSON integer exceeds bit budget.",
                ));
            }
            if let Ok(n) = token.parse::<i64>() {
                Ok(ParsedNumber::Int64(n))
            } else {
                Ok(ParsedNumber::BigInt(token.to_string()))
            }
        }
    }
}

enum ParsedNumber {
    Int64(i64),
    BigInt(String),
    Float(f64),
}

fn push_str_bounded(out: &mut String, s: &str, max_bytes: usize) -> Result<(), IngestError> {
    if out.len().saturating_add(s.len()) > max_bytes {
        return Err(IngestError::budget(
            "string_budget",
            "JSON string exceeds the import string byte budget.",
        ));
    }
    out.push_str(s);
    Ok(())
}

fn push_char_bounded(out: &mut String, ch: char, max_bytes: usize) -> Result<(), IngestError> {
    if out.len().saturating_add(ch.len_utf8()) > max_bytes {
        return Err(IngestError::budget(
            "string_budget",
            "JSON string exceeds the import string byte budget.",
        ));
    }
    out.push(ch);
    Ok(())
}

fn exact_int_bit_length(digits: &str, max_int_bits: usize) -> Result<usize, IngestError> {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Ok(0);
    }
    if trimmed.len() > MAX_JSON_INT_DIGITS {
        return Err(IngestError::budget(
            "int_bit_budget",
            "JSON integer exceeds bit budget.",
        ));
    }
    let min_bits = ((trimmed.len() - 1) * 332_192) / 100_000 + 1;
    if min_bits > max_int_bits {
        return Err(IngestError::budget(
            "int_bit_budget",
            "JSON integer exceeds bit budget.",
        ));
    }
    let mut limbs: Vec<u32> = Vec::with_capacity(trimmed.len().div_ceil(9));
    let mut idx = 0;
    while idx < trimmed.len() {
        let end = (idx + 9).min(trimmed.len());
        let chunk = &trimmed[idx..end];
        let chunk_val: u64 = chunk.parse().map_err(|_| {
            IngestError::invalid("json_malformed", "invalid JSON: malformed integer")
        })?;
        let mul = 10_u64.pow((end - idx) as u32);
        let mut carry = chunk_val;
        for limb in &mut limbs {
            let prod = (*limb as u64) * mul + carry;
            *limb = prod as u32;
            carry = prod >> 32;
        }
        if carry > 0 {
            limbs.push(carry as u32);
        }
        if limbs.len() > max_int_bits.div_ceil(32) + 1 {
            return Err(IngestError::budget(
                "int_bit_budget",
                "JSON integer exceeds bit budget.",
            ));
        }
        idx = end;
    }
    let top = *limbs.last().unwrap_or(&0);
    if top == 0 {
        return Ok(0);
    }
    let bits = (limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize);
    Ok(bits)
}

enum BuildFrame {
    Array(Vec<NestedValue>),
    Object {
        entries: Vec<(String, NestedValue)>,
        seen: HashSet<String>,
        pending_key: Option<String>,
    },
}

fn parse_nested_container(
    scanner: &mut JsonScanner<'_>,
    tracker: &mut BudgetTracker<'_>,
    limits: &JsonLimits,
    first_byte: u8,
) -> Result<NestedValue, IngestError> {
    let mut frames: Vec<BuildFrame> = Vec::new();
    let initial_depth = 3usize;
    if initial_depth > limits.max_depth {
        return Err(IngestError::budget(
            "depth_budget",
            "JSON exceeds the import nesting depth budget.",
        ));
    }
    tracker.admit_pending(0, 1)?;
    tracker.admit_node(48)?;
    scanner.pos += 1;
    frames.push(match first_byte {
        b'[' => BuildFrame::Array(Vec::new()),
        b'{' => BuildFrame::Object {
            entries: Vec::new(),
            seen: HashSet::new(),
            pending_key: None,
        },
        _ => {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: expected container",
            ));
        }
    });

    let attach_value = |frames: &mut Vec<BuildFrame>,
                        val: NestedValue|
     -> Result<Option<NestedValue>, IngestError> {
        let Some(parent) = frames.last_mut() else {
            return Ok(Some(val));
        };
        match parent {
            BuildFrame::Array(items) => items.push(val),
            BuildFrame::Object {
                entries,
                pending_key,
                ..
            } => {
                let key = pending_key.take().ok_or_else(|| {
                    IngestError::invalid("json_malformed", "invalid JSON: missing object key")
                })?;
                entries.push((key, val));
            }
        }
        Ok(None)
    };

    let outcome: Result<NestedValue, IngestError> = (|| loop {
        let (is_array, need_comma, close_byte) = match frames.last() {
            Some(BuildFrame::Array(items)) => (true, !items.is_empty(), b']'),
            Some(BuildFrame::Object { entries, .. }) => (false, !entries.is_empty(), b'}'),
            None => {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: empty container stack",
                ));
            }
        };
        let Some(next) = scanner.peek() else {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: unterminated container",
            ));
        };
        if next == close_byte {
            scanner.pos += 1;
            let completed = match frames.pop() {
                Some(BuildFrame::Array(items)) => NestedValue::Array(items),
                Some(BuildFrame::Object { entries, .. }) => NestedValue::Object(entries),
                None => unreachable!(),
            };
            if let Some(root) = attach_value(&mut frames, completed)? {
                return Ok(root);
            }
            continue;
        }
        if need_comma {
            if next != b',' {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: expected comma",
                ));
            }
            scanner.pos += 1;
        }
        if !is_array {
            if scanner.peek() != Some(b'"') {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: expected object key",
                ));
            }
            let key = scanner.parse_string(limits.max_string_bytes)?;
            tracker.admit_node(24 + key.len())?;
            if scanner.peek() != Some(b':') {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: expected colon",
                ));
            }
            scanner.pos += 1;
            match frames.last_mut() {
                Some(BuildFrame::Object {
                    seen, pending_key, ..
                }) => {
                    if !seen.insert(key.clone()) {
                        return Err(IngestError::unsupported(
                            "json_duplicate_key",
                            "duplicate JSON object key is unsupported in native ingest",
                        ));
                    }
                    *pending_key = Some(key);
                }
                _ => unreachable!(),
            }
        }

        let Some(val_byte) = scanner.peek() else {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: expected value",
            ));
        };
        let val = match val_byte {
            b'{' | b'[' => {
                let next_depth = 2 + frames.len() + 1;
                if next_depth > limits.max_depth {
                    return Err(IngestError::budget(
                        "depth_budget",
                        "JSON exceeds the import nesting depth budget.",
                    ));
                }
                tracker.admit_pending(frames.len(), 1)?;
                tracker.admit_node(48)?;
                scanner.pos += 1;
                frames.push(if val_byte == b'[' {
                    BuildFrame::Array(Vec::new())
                } else {
                    BuildFrame::Object {
                        entries: Vec::new(),
                        seen: HashSet::new(),
                        pending_key: None,
                    }
                });
                continue;
            }
            b'"' => {
                let s = scanner.parse_string(limits.max_string_bytes)?;
                tracker.admit_node(24 + s.len())?;
                NestedValue::Str(s)
            }
            b't' => {
                scanner.parse_literal(b"true")?;
                tracker.admit_node(16)?;
                NestedValue::Bool(true)
            }
            b'f' => {
                scanner.parse_literal(b"false")?;
                tracker.admit_node(16)?;
                NestedValue::Bool(false)
            }
            b'n' => {
                scanner.parse_literal(b"null")?;
                tracker.admit_node(16)?;
                NestedValue::Null
            }
            _ => match scanner.parse_number(limits.max_int_bits)? {
                ParsedNumber::Int64(n) => {
                    tracker.admit_node(16)?;
                    NestedValue::Int64(n)
                }
                ParsedNumber::BigInt(s) => {
                    tracker.admit_node(24 + s.len())?;
                    NestedValue::BigInt(s)
                }
                ParsedNumber::Float(f) => {
                    tracker.admit_node(16)?;
                    NestedValue::Float(f)
                }
            },
        };
        if attach_value(&mut frames, val)?.is_some() {
            return Err(IngestError::invalid(
                "json_malformed",
                "invalid JSON: unexpected root attachment",
            ));
        }
    })();

    if outcome.is_err() {
        while let Some(frame) = frames.pop() {
            match frame {
                BuildFrame::Array(items) => {
                    for item in items {
                        drop_nested_iteratively(item);
                    }
                }
                BuildFrame::Object { entries, .. } => {
                    for (_, item) in entries {
                        drop_nested_iteratively(item);
                    }
                }
            }
        }
    }
    outcome
}

enum CanonFrame {
    Value(NestedValue),
    Array {
        items: std::vec::IntoIter<NestedValue>,
        first: bool,
    },
    Object {
        entries: std::vec::IntoIter<(String, NestedValue)>,
        first: bool,
    },
    Key(String),
}

fn push_output_bytes(out: &mut Vec<u8>, bytes: &[u8], max_bytes: usize) -> Result<(), IngestError> {
    if out.len().saturating_add(bytes.len()) > max_bytes {
        return Err(IngestError::budget(
            "string_budget",
            "JSON canonicalized string exceeds string byte budget.",
        ));
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_python_json_string(
    out: &mut Vec<u8>,
    text: &str,
    max_bytes: usize,
) -> Result<(), IngestError> {
    push_output_bytes(out, b"\"", max_bytes)?;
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
            push_output_bytes(out, &bytes[start..idx], max_bytes)?;
        }
        push_output_bytes(out, esc, max_bytes)?;
        start = idx + 1;
    }
    if start < bytes.len() {
        push_output_bytes(out, &bytes[start..], max_bytes)?;
    }
    push_output_bytes(out, b"\"", max_bytes)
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

fn canonicalize_nested_value(
    root: NestedValue,
    tracker: &mut BudgetTracker<'_>,
    max_string_bytes: usize,
) -> Result<String, IngestError> {
    let mut out: Vec<u8> = Vec::new();
    let mut stack = vec![CanonFrame::Value(root)];
    let res: Result<(), IngestError> = (|| {
        while let Some(frame) = stack.pop() {
            match frame {
                CanonFrame::Key(key) => {
                    write_python_json_string(&mut out, &key, max_string_bytes)?;
                    push_output_bytes(&mut out, b":", max_string_bytes)?;
                }
                CanonFrame::Value(val) => {
                    tracker.charge_work(1)?;
                    match val {
                        NestedValue::Null => {
                            push_output_bytes(&mut out, b"null", max_string_bytes)?
                        }
                        NestedValue::Bool(true) => {
                            push_output_bytes(&mut out, b"true", max_string_bytes)?;
                        }
                        NestedValue::Bool(false) => {
                            push_output_bytes(&mut out, b"false", max_string_bytes)?;
                        }
                        NestedValue::Int64(n) => {
                            let s = n.to_string();
                            push_output_bytes(&mut out, s.as_bytes(), max_string_bytes)?;
                        }
                        NestedValue::BigInt(s) => {
                            push_output_bytes(&mut out, s.as_bytes(), max_string_bytes)?;
                        }
                        NestedValue::Float(f) => {
                            let s = python_repr_f64(f);
                            push_output_bytes(&mut out, s.as_bytes(), max_string_bytes)?;
                        }
                        NestedValue::Str(s) => {
                            write_python_json_string(&mut out, &s, max_string_bytes)?;
                        }
                        NestedValue::Array(items) => {
                            push_output_bytes(&mut out, b"[", max_string_bytes)?;
                            if items.is_empty() {
                                push_output_bytes(&mut out, b"]", max_string_bytes)?;
                            } else {
                                stack.push(CanonFrame::Array {
                                    items: items.into_iter(),
                                    first: true,
                                });
                            }
                        }
                        NestedValue::Object(mut entries) => {
                            push_output_bytes(&mut out, b"{", max_string_bytes)?;
                            if entries.is_empty() {
                                push_output_bytes(&mut out, b"}", max_string_bytes)?;
                            } else {
                                entries.sort_by(|left, right| left.0.cmp(&right.0));
                                stack.push(CanonFrame::Object {
                                    entries: entries.into_iter(),
                                    first: true,
                                });
                            }
                        }
                    }
                }
                CanonFrame::Array { mut items, first } => {
                    if let Some(next_item) = items.next() {
                        if !first {
                            push_output_bytes(&mut out, b",", max_string_bytes)?;
                        }
                        stack.push(CanonFrame::Array {
                            items,
                            first: false,
                        });
                        stack.push(CanonFrame::Value(next_item));
                    } else {
                        push_output_bytes(&mut out, b"]", max_string_bytes)?;
                    }
                }
                CanonFrame::Object { mut entries, first } => {
                    if let Some((k, v)) = entries.next() {
                        if !first {
                            push_output_bytes(&mut out, b",", max_string_bytes)?;
                        }
                        stack.push(CanonFrame::Object {
                            entries,
                            first: false,
                        });
                        stack.push(CanonFrame::Value(v));
                        stack.push(CanonFrame::Key(k));
                    } else {
                        push_output_bytes(&mut out, b"}", max_string_bytes)?;
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(err) = res {
        while let Some(frame) = stack.pop() {
            match frame {
                CanonFrame::Value(v) => drop_nested_iteratively(v),
                CanonFrame::Array { items, .. } => {
                    for v in items {
                        drop_nested_iteratively(v);
                    }
                }
                CanonFrame::Object { entries, .. } => {
                    for (_, v) in entries {
                        drop_nested_iteratively(v);
                    }
                }
                CanonFrame::Key(_) => {}
            }
        }
        return Err(err);
    }

    String::from_utf8(out)
        .map_err(|_| IngestError::invalid("json_invalid_utf8", "JSON file is not valid UTF-8"))
}

fn push_resp_bytes(
    out: &mut Vec<u8>,
    bytes: &[u8],
    max_output_bytes: usize,
) -> Result<(), IngestError> {
    if out.len().saturating_add(bytes.len()) > max_output_bytes {
        return Err(IngestError::budget(
            "output_budget",
            "JSON output exceeds the output byte budget.",
        ));
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_resp_json_str(
    out: &mut Vec<u8>,
    text: &str,
    max_output_bytes: usize,
) -> Result<(), IngestError> {
    push_resp_bytes(out, b"\"", max_output_bytes)?;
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
            push_resp_bytes(out, &bytes[start..idx], max_output_bytes)?;
        }
        push_resp_bytes(out, esc, max_output_bytes)?;
        start = idx + 1;
    }
    if start < bytes.len() {
        push_resp_bytes(out, &bytes[start..], max_output_bytes)?;
    }
    push_resp_bytes(out, b"\"", max_output_bytes)
}

pub fn prepare_json_response(
    body: &[u8],
    include_values: bool,
    limits: &JsonLimits,
) -> Result<Vec<u8>, IngestError> {
    if body.len() > limits.max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "JSON exceeds the import byte budget.",
        ));
    }
    if body.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(IngestError::invalid(
            "json_bom_unsupported",
            "invalid JSON: unexpected UTF-8 BOM",
        ));
    }
    if std::str::from_utf8(body).is_err() {
        return Err(IngestError::invalid(
            "json_invalid_utf8",
            "JSON file is not valid UTF-8",
        ));
    }

    let mut tracker = BudgetTracker::new(body.len(), limits)?;
    let mut scanner = JsonScanner::new(body);

    let Some(root_byte) = scanner.peek() else {
        return Err(IngestError::invalid(
            "json_malformed",
            "invalid JSON: empty document",
        ));
    };
    if root_byte != b'[' {
        return Err(IngestError::invalid(
            "json_root_not_array",
            "root JSON must be an array of objects",
        ));
    }
    if 1 > limits.max_depth {
        return Err(IngestError::budget(
            "depth_budget",
            "JSON exceeds the import nesting depth budget.",
        ));
    }
    tracker.admit_node(32)?;
    scanner.pos += 1;

    let mut columns: Vec<String> = Vec::new();
    let mut col_map: HashMap<String, usize> = HashMap::new();
    let mut col_trackers: Vec<ColumnTypeTracker> = Vec::new();
    let mut column_values: Vec<Vec<CanonicalScalar>> = Vec::new();
    let mut row_count: usize = 0;
    let mut parsed_cells: usize = 0;

    if scanner.peek() == Some(b']') {
        scanner.pos += 1;
    } else {
        loop {
            let Some(elem_byte) = scanner.peek() else {
                return Err(IngestError::invalid(
                    "json_malformed",
                    "invalid JSON: unterminated root array",
                ));
            };
            if elem_byte != b'{' {
                return Err(IngestError::invalid(
                    "json_element_not_object",
                    format!("element {row_count} is not a JSON object"),
                ));
            }
            if row_count >= limits.max_rows {
                return Err(IngestError::budget(
                    "row_budget",
                    "JSON exceeds the import row budget.",
                ));
            }
            if 2 > limits.max_depth {
                return Err(IngestError::budget(
                    "depth_budget",
                    "JSON exceeds the import nesting depth budget.",
                ));
            }
            tracker.admit_node(48)?;
            scanner.pos += 1;

            let mut row_seen: HashSet<String> = HashSet::new();
            let mut row_cells: Vec<(usize, CanonicalScalar)> = Vec::new();

            if scanner.peek() == Some(b'}') {
                scanner.pos += 1;
            } else {
                loop {
                    if scanner.peek() != Some(b'"') {
                        return Err(IngestError::invalid(
                            "json_malformed",
                            "invalid JSON: expected object key",
                        ));
                    }
                    let key = scanner.parse_string(limits.max_string_bytes)?;
                    tracker.admit_node(24 + key.len())?;
                    if !row_seen.insert(key.clone()) {
                        return Err(IngestError::unsupported(
                            "json_duplicate_key",
                            "duplicate JSON object key is unsupported in native ingest",
                        ));
                    }
                    if scanner.peek() != Some(b':') {
                        return Err(IngestError::invalid(
                            "json_malformed",
                            "invalid JSON: expected colon",
                        ));
                    }
                    scanner.pos += 1;

                    let col_idx = if let Some(&existing) = col_map.get(&key) {
                        existing
                    } else {
                        if columns.len() >= limits.max_columns {
                            return Err(IngestError::budget(
                                "column_budget",
                                "JSON exceeds the import column budget.",
                            ));
                        }
                        let new_idx = columns.len();
                        let projected_cells = (row_count + 1).saturating_mul(new_idx + 1);
                        if projected_cells > limits.max_cells {
                            return Err(IngestError::budget(
                                "cell_budget",
                                "JSON exceeds the import cell budget.",
                            ));
                        }
                        tracker.admit_memory(64 + key.len() + row_count.saturating_mul(16))?;
                        col_map.insert(key.clone(), new_idx);
                        columns.push(key);
                        col_trackers.push(ColumnTypeTracker::default());
                        if include_values {
                            column_values.push(vec![CanonicalScalar::Null; row_count]);
                        }
                        new_idx
                    };

                    parsed_cells = parsed_cells.saturating_add(1);
                    if parsed_cells > limits.max_cells {
                        return Err(IngestError::budget(
                            "cell_budget",
                            "JSON exceeds the import cell budget.",
                        ));
                    }

                    let Some(val_byte) = scanner.peek() else {
                        return Err(IngestError::invalid(
                            "json_malformed",
                            "invalid JSON: expected value",
                        ));
                    };
                    let scalar = match val_byte {
                        b'{' | b'[' => {
                            let nested = parse_nested_container(
                                &mut scanner,
                                &mut tracker,
                                limits,
                                val_byte,
                            )?;
                            let canon = canonicalize_nested_value(
                                nested,
                                &mut tracker,
                                limits.max_string_bytes,
                            )?;
                            CanonicalScalar::Str(canon)
                        }
                        b'"' => {
                            let s = scanner.parse_string(limits.max_string_bytes)?;
                            tracker.admit_node(24 + s.len())?;
                            CanonicalScalar::Str(s)
                        }
                        b't' => {
                            scanner.parse_literal(b"true")?;
                            tracker.admit_node(16)?;
                            CanonicalScalar::Bool(true)
                        }
                        b'f' => {
                            scanner.parse_literal(b"false")?;
                            tracker.admit_node(16)?;
                            CanonicalScalar::Bool(false)
                        }
                        b'n' => {
                            scanner.parse_literal(b"null")?;
                            tracker.admit_node(16)?;
                            CanonicalScalar::Null
                        }
                        _ => match scanner.parse_number(limits.max_int_bits)? {
                            ParsedNumber::Int64(n) => {
                                tracker.admit_node(16)?;
                                CanonicalScalar::Int64(n)
                            }
                            ParsedNumber::BigInt(s) => {
                                tracker.admit_node(24 + s.len())?;
                                CanonicalScalar::Str(s)
                            }
                            ParsedNumber::Float(f) => {
                                tracker.admit_node(16)?;
                                CanonicalScalar::Float(f)
                            }
                        },
                    };

                    col_trackers[col_idx].observe(&scalar);
                    if include_values {
                        row_cells.push((col_idx, scalar));
                    }

                    match scanner.peek() {
                        Some(b',') => {
                            scanner.pos += 1;
                        }
                        Some(b'}') => {
                            scanner.pos += 1;
                            break;
                        }
                        _ => {
                            return Err(IngestError::invalid(
                                "json_malformed",
                                "invalid JSON: expected comma or object end",
                            ));
                        }
                    }
                }
            }

            row_count += 1;
            let total_material_cells = row_count.saturating_mul(columns.len());
            if total_material_cells > limits.max_cells {
                return Err(IngestError::budget(
                    "cell_budget",
                    "JSON exceeds the import cell budget.",
                ));
            }
            if include_values {
                tracker.admit_memory(columns.len().saturating_mul(16))?;
                for col_vec in &mut column_values {
                    col_vec.push(CanonicalScalar::Null);
                }
                for (col_idx, scalar) in row_cells {
                    column_values[col_idx][row_count - 1] = scalar;
                }
            }

            match scanner.peek() {
                Some(b',') => {
                    scanner.pos += 1;
                }
                Some(b']') => {
                    scanner.pos += 1;
                    break;
                }
                _ => {
                    return Err(IngestError::invalid(
                        "json_malformed",
                        "invalid JSON: expected comma or array end",
                    ));
                }
            }
        }
    }

    if scanner.peek().is_some() {
        return Err(IngestError::invalid(
            "json_malformed",
            "invalid JSON: trailing data",
        ));
    }
    tracker.deadline.check().map_err(|_| {
        IngestError::budget("deadline_exceeded", "JSON exceeds the import time budget.")
    })?;

    let column_types: Vec<NeutralType> = col_trackers
        .iter()
        .copied()
        .map(ColumnTypeTracker::infer)
        .collect();

    let mut out = Vec::with_capacity(256);
    let max_out = limits.max_output_bytes;
    let header = format!(
        "{{\"protocol\":{},\"status\":\"ok\",\"op\":\"prepare_json\",\"json_version\":{},\"columns\":[",
        PROTOCOL_VERSION, JSON_PROTOCOL_VERSION
    );
    push_resp_bytes(&mut out, header.as_bytes(), max_out)?;
    for (idx, col) in columns.iter().enumerate() {
        if idx > 0 {
            push_resp_bytes(&mut out, b",", max_out)?;
        }
        write_resp_json_str(&mut out, col, max_out)?;
    }
    push_resp_bytes(&mut out, b"],\"column_types\":[", max_out)?;
    for (idx, ty) in column_types.iter().enumerate() {
        if idx > 0 {
            push_resp_bytes(&mut out, b",", max_out)?;
        }
        write_resp_json_str(&mut out, ty.as_str(), max_out)?;
    }
    let count_part = format!("],\"row_count\":{row_count},\"column_values\":[");
    push_resp_bytes(&mut out, count_part.as_bytes(), max_out)?;

    if include_values {
        for (col_idx, col_vec) in column_values.iter().enumerate() {
            if col_idx > 0 {
                push_resp_bytes(&mut out, b",", max_out)?;
            }
            push_resp_bytes(&mut out, b"[", max_out)?;
            let ty = column_types[col_idx];
            for (row_idx, scalar) in col_vec.iter().enumerate() {
                if row_idx > 0 {
                    push_resp_bytes(&mut out, b",", max_out)?;
                }
                if row_idx.is_multiple_of(1024) {
                    tracker.deadline.check().map_err(|_| {
                        IngestError::budget(
                            "deadline_exceeded",
                            "JSON exceeds the import time budget.",
                        )
                    })?;
                }
                match (scalar, ty) {
                    (CanonicalScalar::Null, _) => push_resp_bytes(&mut out, b"null", max_out)?,
                    (CanonicalScalar::Str(s), NeutralType::String) => {
                        write_resp_json_str(&mut out, s, max_out)?;
                    }
                    (CanonicalScalar::Bool(b), NeutralType::String) => {
                        let text = if *b { "\"true\"" } else { "\"false\"" };
                        push_resp_bytes(&mut out, text.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Int64(n), NeutralType::String) => {
                        let s = n.to_string();
                        write_resp_json_str(&mut out, &s, max_out)?;
                    }
                    (CanonicalScalar::Float(f), NeutralType::String) => {
                        let s = python_repr_f64(*f);
                        write_resp_json_str(&mut out, &s, max_out)?;
                    }
                    (CanonicalScalar::Bool(b), NeutralType::Boolean) => {
                        let text = if *b { "true" } else { "false" };
                        push_resp_bytes(&mut out, text.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Bool(b), NeutralType::Integer) => {
                        let text = if *b { "\"1\"" } else { "\"0\"" };
                        push_resp_bytes(&mut out, text.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Int64(n), NeutralType::Integer) => {
                        let s = format!("\"{n}\"");
                        push_resp_bytes(&mut out, s.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Bool(b), NeutralType::Float) => {
                        let text = if *b { "1.0" } else { "0.0" };
                        push_resp_bytes(&mut out, text.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Int64(n), NeutralType::Float) => {
                        let s = python_repr_f64(*n as f64);
                        push_resp_bytes(&mut out, s.as_bytes(), max_out)?;
                    }
                    (CanonicalScalar::Float(f), NeutralType::Float) => {
                        let s = python_repr_f64(*f);
                        push_resp_bytes(&mut out, s.as_bytes(), max_out)?;
                    }
                    _ => {
                        return Err(IngestError {
                            kind: ErrorKind::Invalid,
                            code: "json_internal_type_mismatch",
                            message: "JSON type inference invariant violated.".to_string(),
                        });
                    }
                }
            }
            push_resp_bytes(&mut out, b"]", max_out)?;
        }
    }

    push_resp_bytes(&mut out, b"]}", max_out)?;
    Ok(out)
}

pub fn decode_json_body_base64(
    value: Option<&Value>,
    max_bytes: usize,
) -> Result<Vec<u8>, IngestError> {
    let encoded = value
        .and_then(Value::as_str)
        .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing body_base64."))?;
    let max_encoded_len = max_bytes.div_ceil(3) * 4;
    if encoded.len() > max_encoded_len {
        return Err(IngestError::budget(
            "byte_budget",
            "JSON exceeds the import byte budget.",
        ));
    }
    let decoded = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| IngestError::invalid("protocol_invalid", "Invalid body_base64."))?;
    if decoded.len() > max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "JSON exceeds the import byte budget.",
        ));
    }
    Ok(decoded)
}
