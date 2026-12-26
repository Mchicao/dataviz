use arrow_array::array::{
    Array, BooleanArray, Date32Array, Decimal128Array, Float64Array, Int64Array, StringArray,
    TimestampMicrosecondArray, TimestampNanosecondArray,
};
use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Decimal128Builder, Float64Builder, Int64Builder, StringBuilder,
    TimestampMicrosecondBuilder, TimestampNanosecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_ipc::writer::StreamWriter;
use arrow_schema::{DataType, Field, Schema, TimeUnit as ArrowTimeUnit};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub const PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_INPUT_BYTES_HARD: usize = 128 * 1024 * 1024;
pub const DEFAULT_MAX_ROWS: usize = 250_000;
pub const DEFAULT_MAX_COLUMNS: usize = 512;
pub const DEFAULT_MAX_CELL_BYTES: usize = 1_048_576;
pub const DEFAULT_MAX_NODES: usize = 20_000_000;
pub const DEFAULT_MAX_DEPTH: usize = 16;
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 256 * 1024 * 1024;
pub const DEFAULT_MAX_SNAPSHOT_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_048_576;
pub const DEFAULT_BATCH_ROWS: usize = 8192;
pub const DEFAULT_DEADLINE_MS: u64 = 30_000;
const STAGED_PARQUET_NAME: &str = "data.parquet";
const CANONICAL_MAGIC: &[u8] = b"dataviz-dataset-v1\n";
const UNIX_EPOCH_CE_DAYS: i32 = 719_163;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Budget,
    Invalid,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
}

impl SnapshotError {
    pub fn budget(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Budget,
            code,
            message: message.into(),
        }
    }

    pub fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Invalid,
            code,
            message: message.into(),
        }
    }

    pub fn unsupported(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Unsupported,
            code,
            message: message.into(),
        }
    }

    fn status_str(&self) -> &'static str {
        match self.kind {
            ErrorKind::Budget => "budget",
            ErrorKind::Invalid => "invalid",
            ErrorKind::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalType {
    Boolean,
    Int64,
    Float64,
    Decimal,
    String,
    Date,
    Timestamp,
}

impl PhysicalType {
    pub fn as_str(self) -> &'static str {
        match self {
            PhysicalType::Boolean => "boolean",
            PhysicalType::Int64 => "int64",
            PhysicalType::Float64 => "float64",
            PhysicalType::Decimal => "decimal",
            PhysicalType::String => "string",
            PhysicalType::Date => "date",
            PhysicalType::Timestamp => "timestamp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimestampUnit {
    Us,
    Ns,
}

impl TimestampUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            TimestampUnit::Us => "us",
            TimestampUnit::Ns => "ns",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhysicalField {
    pub name: String,
    pub nullable: bool,
    pub physical_type: PhysicalType,
    pub precision: Option<u8>,
    pub scale: Option<u8>,
    pub time_unit: Option<TimestampUnit>,
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_input_bytes: usize,
    pub max_rows: usize,
    pub max_columns: usize,
    pub max_cell_bytes: usize,
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_memory_bytes: usize,
    pub max_snapshot_bytes: u64,
    pub max_output_bytes: usize,
    pub batch_rows: usize,
    pub row_group_rows: Option<usize>,
    pub row_group_bytes: Option<usize>,
    pub deadline_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_rows: DEFAULT_MAX_ROWS,
            max_columns: DEFAULT_MAX_COLUMNS,
            max_cell_bytes: DEFAULT_MAX_CELL_BYTES,
            max_nodes: DEFAULT_MAX_NODES,
            max_depth: DEFAULT_MAX_DEPTH,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_snapshot_bytes: DEFAULT_MAX_SNAPSHOT_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            batch_rows: DEFAULT_BATCH_ROWS,
            row_group_rows: None,
            row_group_bytes: None,
            deadline_ms: DEFAULT_DEADLINE_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDecimal {
    pub neg: bool,
    pub digits: Vec<u8>,
    pub exp: i32,
}

impl ParsedDecimal {
    pub fn parse(raw: &str) -> Result<Self, SnapshotError> {
        let err = || SnapshotError::invalid("invalid_decimal", "Invalid decimal scalar.");
        if raw.is_empty() || raw.trim() != raw {
            return Err(err());
        }
        let (neg, rest) = if let Some(r) = raw.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = raw.strip_prefix('+') {
            (false, r)
        } else {
            (false, raw)
        };
        if rest.is_empty() {
            return Err(err());
        }
        let (mantissa, exp_part) = match rest.find(['e', 'E']) {
            Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
            None => (rest, None),
        };
        let (int_digits, frac_digits) = match mantissa.split_once('.') {
            Some((i, f)) => {
                if f.contains('.') {
                    return Err(err());
                }
                (i, f)
            }
            None => (mantissa, ""),
        };
        if (int_digits.is_empty() && frac_digits.is_empty())
            || !int_digits.bytes().all(|b| b.is_ascii_digit())
            || !frac_digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(err());
        }
        let explicit_exp: i32 = match exp_part {
            Some(e_str) => {
                let (e_neg, e_digits) = if let Some(r) = e_str.strip_prefix('-') {
                    (true, r)
                } else if let Some(r) = e_str.strip_prefix('+') {
                    (false, r)
                } else {
                    (false, e_str)
                };
                if e_digits.is_empty() || !e_digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(err());
                }
                let mag: i32 = e_digits.parse().map_err(|_| err())?;
                if e_neg { -mag } else { mag }
            }
            None => 0,
        };
        let frac_len = i32::try_from(frac_digits.len()).map_err(|_| err())?;
        let raw_exp = explicit_exp.checked_sub(frac_len).ok_or_else(err)?;
        let mut digits = Vec::with_capacity(int_digits.len() + frac_digits.len());
        let mut saw_nonzero = false;
        for &b in int_digits.as_bytes().iter().chain(frac_digits.as_bytes()) {
            let d = b - b'0';
            if d != 0 || saw_nonzero {
                saw_nonzero = true;
                digits.push(d);
            }
        }
        if digits.is_empty() {
            digits.push(0);
        }
        Ok(Self {
            neg,
            digits,
            exp: raw_exp,
        })
    }

    pub fn is_zero(&self) -> bool {
        self.digits.len() == 1 && self.digits[0] == 0
    }

    pub fn adjusted(&self) -> Result<i32, SnapshotError> {
        let len_minus_one = i32::try_from(self.digits.len().saturating_sub(1)).map_err(|_| {
            SnapshotError::invalid("invalid_decimal", "Decimal precision overflow.")
        })?;
        self.exp
            .checked_add(len_minus_one)
            .ok_or_else(|| SnapshotError::invalid("invalid_decimal", "Decimal exponent overflow."))
    }

    pub fn quantize_exact(
        &self,
        precision: u8,
        scale: u8,
    ) -> Result<(i128, String), SnapshotError> {
        let err = || SnapshotError::invalid("decimal_overflow", "Decimal precision/scale overflow");
        if !(1..=38).contains(&precision) || scale > precision {
            return Err(err());
        }
        if self.is_zero() {
            let text = if scale == 0 {
                "0".to_string()
            } else {
                format!("0.{}", "0".repeat(scale as usize))
            };
            return Ok((0, text));
        }
        let trailing_zeros = self.digits.iter().rev().take_while(|&&d| d == 0).count();
        let sig = &self.digits[..self.digits.len() - trailing_zeros];
        let tz_i32 = i32::try_from(trailing_zeros).map_err(|_| err())?;
        let min_exp = self.exp.checked_add(tz_i32).ok_or_else(err)?;
        let target_exp = -(scale as i32);
        if min_exp < target_exp {
            return Err(err());
        }
        let shift = usize::try_from(min_exp - target_exp).map_err(|_| err())?;
        let total_digits = sig.len().checked_add(shift).ok_or_else(err)?;
        if total_digits > precision as usize {
            return Err(err());
        }
        let mut coeff: i128 = 0;
        for &d in sig {
            coeff = coeff
                .checked_mul(10)
                .and_then(|v| v.checked_add(d as i128))
                .ok_or_else(err)?;
        }
        for _ in 0..shift {
            coeff = coeff.checked_mul(10).ok_or_else(err)?;
        }
        let signed = if self.neg { -coeff } else { coeff };
        let sign = if self.neg { "-" } else { "" };
        if scale == 0 {
            return Ok((signed, format!("{sign}{coeff}")));
        }
        let div = 10_i128.pow(scale as u32);
        let whole = coeff / div;
        let frac = coeff % div;
        let width = scale as usize;
        Ok((signed, format!("{sign}{whole}.{frac:0width$}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTimestamp {
    pub origin_ns: bool,
    pub aware: bool,
    pub utc_naive: NaiveDateTime,
}

impl ParsedTimestamp {
    pub fn parse(raw: &str, origin_ns: bool) -> Result<Self, SnapshotError> {
        let err = || SnapshotError::invalid("invalid_timestamp", "Invalid timestamp scalar.");
        if raw.is_empty() || raw.trim() != raw {
            return Err(err());
        }
        let bytes = raw.as_bytes();
        if bytes.len() < 19 || (bytes[10] != b'T' && bytes[10] != b' ') {
            return Err(err());
        }
        let date = parse_naive_date(&raw[0..10]).map_err(|_| err())?;
        if bytes[13] != b':'
            || bytes[16] != b':'
            || !bytes[11..13].iter().all(u8::is_ascii_digit)
            || !bytes[14..16].iter().all(u8::is_ascii_digit)
            || !bytes[17..19].iter().all(u8::is_ascii_digit)
        {
            return Err(err());
        }
        let hour: u32 = raw[11..13].parse().map_err(|_| err())?;
        let minute: u32 = raw[14..16].parse().map_err(|_| err())?;
        let second: u32 = raw[17..19].parse().map_err(|_| err())?;
        let mut idx = 19usize;
        let mut nanos: u32 = 0;
        if idx < bytes.len() && bytes[idx] == b'.' {
            idx += 1;
            let frac_start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            let frac_len = idx - frac_start;
            if frac_len == 0 || frac_len > 9 {
                return Err(err());
            }
            let frac_str = &raw[frac_start..idx];
            let parsed_frac: u32 = frac_str.parse().map_err(|_| err())?;
            let multiplier = 10_u32.pow((9 - frac_len) as u32);
            nanos = parsed_frac * multiplier;
        }
        let time = NaiveTime::from_hms_nano_opt(hour, minute, second, nanos).ok_or_else(err)?;
        let naive = NaiveDateTime::new(date, time);
        if idx == bytes.len() {
            if !(1..=9999).contains(&naive.year()) {
                return Err(SnapshotError::invalid(
                    "timestamp_calendar_range",
                    "Timestamp outside the representable calendar range",
                ));
            }
            return Ok(Self {
                origin_ns,
                aware: false,
                utc_naive: naive,
            });
        }
        let tz_str = &raw[idx..];
        let offset_secs: i32 = if tz_str == "Z" || tz_str == "z" {
            0
        } else {
            let tz_bytes = tz_str.as_bytes();
            let sign: i32 = match tz_bytes.first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return Err(err()),
            };
            let rest = &tz_str[1..];
            let rbytes = rest.as_bytes();
            if rbytes.len() == 5
                && rbytes[2] == b':'
                && rbytes[0..2].iter().all(u8::is_ascii_digit)
                && rbytes[3..5].iter().all(u8::is_ascii_digit)
            {
                let oh: i32 = rest[0..2].parse().map_err(|_| err())?;
                let om: i32 = rest[3..5].parse().map_err(|_| err())?;
                if oh > 23 || om > 59 {
                    return Err(err());
                }
                sign * (oh * 3600 + om * 60)
            } else if rbytes.len() == 8
                && rbytes[2] == b':'
                && rbytes[5] == b':'
                && rbytes[0..2].iter().all(u8::is_ascii_digit)
                && rbytes[3..5].iter().all(u8::is_ascii_digit)
                && rbytes[6..8].iter().all(u8::is_ascii_digit)
            {
                let oh: i32 = rest[0..2].parse().map_err(|_| err())?;
                let om: i32 = rest[3..5].parse().map_err(|_| err())?;
                let os: i32 = rest[6..8].parse().map_err(|_| err())?;
                if oh > 23 || om > 59 || os > 59 {
                    return Err(err());
                }
                sign * (oh * 3600 + om * 60 + os)
            } else {
                return Err(err());
            }
        };
        let offset = FixedOffset::east_opt(offset_secs).ok_or_else(err)?;
        let utc_naive = naive - offset;
        if !(1..=9999).contains(&utc_naive.year()) {
            return Err(SnapshotError::invalid(
                "timestamp_calendar_range",
                "Timestamp outside the representable calendar range",
            ));
        }
        Ok(Self {
            origin_ns,
            aware: true,
            utc_naive,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CellInput {
    Null,
    Boolean(bool),
    Int64(i64),
    Float64(f64),
    Decimal(ParsedDecimal),
    String(String),
    Date(NaiveDate),
    Timestamp(ParsedTimestamp),
}

impl CellInput {
    fn physical_type(&self) -> Option<PhysicalType> {
        match self {
            CellInput::Null => None,
            CellInput::Boolean(_) => Some(PhysicalType::Boolean),
            CellInput::Int64(_) => Some(PhysicalType::Int64),
            CellInput::Float64(_) => Some(PhysicalType::Float64),
            CellInput::Decimal(_) => Some(PhysicalType::Decimal),
            CellInput::String(_) => Some(PhysicalType::String),
            CellInput::Date(_) => Some(PhysicalType::Date),
            CellInput::Timestamp(_) => Some(PhysicalType::Timestamp),
        }
    }

    fn estimated_bytes(&self) -> usize {
        match self {
            CellInput::Null => 8,
            CellInput::Boolean(_) => 16,
            CellInput::Int64(_) => 16,
            CellInput::Float64(_) => 16,
            CellInput::Decimal(d) => 32 + d.digits.len(),
            CellInput::String(s) => 32 + s.len(),
            CellInput::Date(_) => 16,
            CellInput::Timestamp(_) => 24,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrepareResult {
    pub schema: Vec<PhysicalField>,
    pub logical_content_sha256: String,
    pub row_count: usize,
    pub source_row_count: usize,
    pub file_name: String,
    pub file_sha256: String,
    pub file_bytes: u64,
}

pub struct Deadline {
    started: Instant,
    limit_ms: u64,
}

impl Deadline {
    pub fn start(limit_ms: u64) -> Self {
        Self {
            started: Instant::now(),
            limit_ms,
        }
    }

    pub fn check(&self) -> Result<(), SnapshotError> {
        if self.started.elapsed().as_millis() >= self.limit_ms as u128 {
            return Err(SnapshotError::budget(
                "deadline_exceeded",
                "Snapshot preparation exceeded time budget.",
            ));
        }
        Ok(())
    }
}

fn parse_naive_date(raw: &str) -> Result<NaiveDate, SnapshotError> {
    let err = || SnapshotError::invalid("invalid_date", "Invalid date scalar.");
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(err());
    }
    let year: i32 = raw[0..4].parse().map_err(|_| err())?;
    let month: u32 = raw[5..7].parse().map_err(|_| err())?;
    let day: u32 = raw[8..10].parse().map_err(|_| err())?;
    if !(1..=9999).contains(&year) {
        return Err(err());
    }
    NaiveDate::from_ymd_opt(year, month, day).ok_or_else(err)
}

fn check_json_budgets(
    bytes: &[u8],
    max_depth: usize,
    max_nodes: usize,
) -> Result<(), SnapshotError> {
    let mut depth: usize = 0;
    let mut nodes: usize = 0;
    let mut in_str = false;
    let mut escaped = false;
    for &b in bytes {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                nodes += 1;
                if nodes > max_nodes {
                    return Err(SnapshotError::budget(
                        "node_budget",
                        "Snapshot request exceeds JSON node budget.",
                    ));
                }
            }
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return Err(SnapshotError::budget(
                        "depth_budget",
                        "Snapshot request exceeds JSON depth budget.",
                    ));
                }
                nodes += 1;
                if nodes > max_nodes {
                    return Err(SnapshotError::budget(
                        "node_budget",
                        "Snapshot request exceeds JSON node budget.",
                    ));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            b',' | b':' => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err(SnapshotError::budget(
                        "node_budget",
                        "Snapshot request exceeds JSON node budget.",
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_staging_dir(raw: &str) -> Result<PathBuf, SnapshotError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(SnapshotError::invalid(
            "invalid_staging_dir",
            "Invalid staging directory.",
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(SnapshotError::invalid(
            "invalid_staging_dir",
            "Staging directory must be absolute.",
        ));
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(SnapshotError::invalid(
                "invalid_staging_dir",
                "Path traversal is forbidden in staging directory.",
            ));
        }
    }
    let meta = fs::symlink_metadata(path).map_err(|_| {
        SnapshotError::invalid("invalid_staging_dir", "Staging directory does not exist.")
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(SnapshotError::invalid(
            "invalid_staging_dir",
            "Staging directory must be a real non-symlink directory.",
        ));
    }
    let mut entries = fs::read_dir(path).map_err(|_| {
        SnapshotError::invalid("invalid_staging_dir", "Staging directory is unreadable.")
    })?;
    if entries.next().is_some() {
        return Err(SnapshotError::invalid(
            "invalid_staging_dir",
            "Staging directory must be empty.",
        ));
    }
    Ok(path.to_path_buf())
}

fn parse_limits(obj: Option<&Map<String, Value>>) -> Result<Limits, SnapshotError> {
    let mut limits = Limits::default();
    let Some(map) = obj else {
        return Ok(limits);
    };
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "max_input_bytes"
                | "max_rows"
                | "max_columns"
                | "max_cell_bytes"
                | "max_nodes"
                | "max_depth"
                | "max_memory_bytes"
                | "max_snapshot_bytes"
                | "max_output_bytes"
                | "batch_rows"
                | "deadline_ms"
        ) {
            return Err(SnapshotError::invalid(
                "protocol_invalid",
                "Invalid limits field.",
            ));
        }
    }
    if let Some(v) = map.get("max_input_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Invalid max_input_bytes.")
            })?;
        if n == 0 || n > MAX_INPUT_BYTES_HARD {
            return Err(SnapshotError::budget(
                "input_budget",
                "Invalid max_input_bytes.",
            ));
        }
        limits.max_input_bytes = n;
    }
    if let Some(v) = map.get("max_rows") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid max_rows."))?;
        if n > 1_000_000 {
            return Err(SnapshotError::budget("row_budget", "Invalid max_rows."));
        }
        limits.max_rows = n;
    }
    if let Some(v) = map.get("max_columns") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid max_columns."))?;
        if n == 0 || n > 2048 {
            return Err(SnapshotError::budget(
                "column_budget",
                "Invalid max_columns.",
            ));
        }
        limits.max_columns = n;
    }
    if let Some(v) = map.get("max_cell_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid max_cell_bytes."))?;
        if n == 0 || n > MAX_INPUT_BYTES_HARD {
            return Err(SnapshotError::budget(
                "cell_budget",
                "Invalid max_cell_bytes.",
            ));
        }
        limits.max_cell_bytes = n;
    }
    if let Some(v) = map.get("max_nodes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid max_nodes."))?;
        if !(16..=100_000_000).contains(&n) {
            return Err(SnapshotError::budget("node_budget", "Invalid max_nodes."));
        }
        limits.max_nodes = n;
    }
    if let Some(v) = map.get("max_depth") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid max_depth."))?;
        if !(5..=64).contains(&n) {
            return Err(SnapshotError::budget("depth_budget", "Invalid max_depth."));
        }
        limits.max_depth = n;
    }
    if let Some(v) = map.get("max_memory_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Invalid max_memory_bytes.")
            })?;
        if !(1024..=1024 * 1024 * 1024).contains(&n) {
            return Err(SnapshotError::budget(
                "memory_budget",
                "Invalid max_memory_bytes.",
            ));
        }
        limits.max_memory_bytes = n;
    }
    if let Some(v) = map.get("max_snapshot_bytes") {
        let n = v.as_u64().ok_or_else(|| {
            SnapshotError::invalid("protocol_invalid", "Invalid max_snapshot_bytes.")
        })?;
        if n == 0 || n > 2 * 1024 * 1024 * 1024 {
            return Err(SnapshotError::budget(
                "snapshot_byte_budget",
                "Invalid max_snapshot_bytes.",
            ));
        }
        limits.max_snapshot_bytes = n;
    }
    if let Some(v) = map.get("max_output_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Invalid max_output_bytes.")
            })?;
        if !(128..=16 * 1024 * 1024).contains(&n) {
            return Err(SnapshotError::budget(
                "output_budget",
                "Invalid max_output_bytes.",
            ));
        }
        limits.max_output_bytes = n;
    }
    if let Some(v) = map.get("batch_rows") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid batch_rows."))?;
        if n == 0 || n > 1_000_000 {
            return Err(SnapshotError::invalid(
                "protocol_invalid",
                "Invalid batch_rows.",
            ));
        }
        limits.batch_rows = n;
    }
    if let Some(v) = map.get("deadline_ms") {
        let n = v
            .as_u64()
            .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid deadline_ms."))?;
        if n == 0 || n > 60_000 {
            return Err(SnapshotError::budget(
                "deadline_exceeded",
                "Invalid deadline_ms.",
            ));
        }
        limits.deadline_ms = n;
    }
    Ok(limits)
}

fn parse_schema_list(raw: &Value, max_columns: usize) -> Result<Vec<PhysicalField>, SnapshotError> {
    let items = raw
        .as_array()
        .ok_or_else(|| SnapshotError::invalid("schema_invalid", "Invalid physical field"))?;
    if items.is_empty() {
        return Err(SnapshotError::invalid(
            "schema_invalid",
            "Dataset manifest identity/schema/files required",
        ));
    }
    if items.len() > max_columns {
        return Err(SnapshotError::budget(
            "column_budget",
            "Dataset exceeds column budget.",
        ));
    }
    let mut fields = Vec::with_capacity(items.len());
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| SnapshotError::invalid("schema_invalid", "Invalid physical field"))?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "name"
                    | "physical_type"
                    | "nullable"
                    | "precision"
                    | "scale"
                    | "time_unit"
                    | "timezone"
            ) {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Invalid physical field",
                ));
            }
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| SnapshotError::invalid("schema_invalid", "Invalid physical field"))?;
        if name.is_empty() {
            return Err(SnapshotError::invalid(
                "schema_invalid",
                "Invalid physical field",
            ));
        }
        let nullable = obj
            .get("nullable")
            .and_then(Value::as_bool)
            .ok_or_else(|| SnapshotError::invalid("schema_invalid", "Invalid physical field"))?;
        let kind_str = obj
            .get("physical_type")
            .and_then(Value::as_str)
            .ok_or_else(|| SnapshotError::invalid("schema_invalid", "Invalid physical field"))?;
        let physical_type = match kind_str {
            "boolean" => PhysicalType::Boolean,
            "int64" => PhysicalType::Int64,
            "float64" => PhysicalType::Float64,
            "decimal" => PhysicalType::Decimal,
            "string" => PhysicalType::String,
            "date" => PhysicalType::Date,
            "timestamp" => PhysicalType::Timestamp,
            _ => {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Invalid physical field",
                ));
            }
        };
        let (precision, scale) = if physical_type == PhysicalType::Decimal {
            let p = obj
                .get("precision")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    SnapshotError::invalid("schema_invalid", "Invalid decimal precision/scale")
                })?;
            let s = obj.get("scale").and_then(Value::as_i64).ok_or_else(|| {
                SnapshotError::invalid("schema_invalid", "Invalid decimal precision/scale")
            })?;
            if !(1..=38).contains(&p) || !(0..=p).contains(&s) {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Invalid decimal precision/scale",
                ));
            }
            (Some(p as u8), Some(s as u8))
        } else {
            if obj.get("precision").is_some_and(|v| !v.is_null())
                || obj.get("scale").is_some_and(|v| !v.is_null())
            {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Only decimal fields declare precision/scale",
                ));
            }
            (None, None)
        };
        let (time_unit, timezone) = if physical_type == PhysicalType::Timestamp {
            let unit_str = obj
                .get("time_unit")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SnapshotError::invalid("schema_invalid", "Invalid timestamp semantics")
                })?;
            let unit = match unit_str {
                "us" => TimestampUnit::Us,
                "ns" => TimestampUnit::Ns,
                _ => {
                    return Err(SnapshotError::invalid(
                        "schema_invalid",
                        "Invalid timestamp semantics",
                    ));
                }
            };
            let tz = match obj.get("timezone") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s == "UTC" => Some("UTC".to_string()),
                _ => {
                    return Err(SnapshotError::invalid(
                        "schema_invalid",
                        "Invalid timestamp semantics",
                    ));
                }
            };
            (Some(unit), tz)
        } else {
            if obj.get("time_unit").is_some_and(|v| !v.is_null())
                || obj.get("timezone").is_some_and(|v| !v.is_null())
            {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Only timestamps declare time unit/timezone",
                ));
            }
            (None, None)
        };
        if !seen.insert(name.to_string()) {
            return Err(SnapshotError::invalid(
                "schema_invalid",
                "Duplicate physical field",
            ));
        }
        fields.push(PhysicalField {
            name: name.to_string(),
            nullable,
            physical_type,
            precision,
            scale,
            time_unit,
            timezone,
        });
    }
    Ok(fields)
}

fn parse_cell(value: &Value, max_cell_bytes: usize) -> Result<CellInput, SnapshotError> {
    if value.is_null() {
        return Ok(CellInput::Null);
    }
    let arr = value.as_array().ok_or_else(|| {
        SnapshotError::invalid("protocol_invalid", "Cell must be null or tagged array.")
    })?;
    if arr.len() < 2 || arr.len() > 3 {
        return Err(SnapshotError::invalid(
            "protocol_invalid",
            "Cell array length is invalid.",
        ));
    }
    let tag = arr[0].as_str().ok_or_else(|| {
        SnapshotError::invalid("protocol_invalid", "Cell type tag must be string.")
    })?;
    match tag {
        "boolean" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid boolean cell.",
                ));
            }
            let b = arr[1].as_bool().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Boolean value must be bool.")
            })?;
            Ok(CellInput::Boolean(b))
        }
        "int64" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid int64 cell.",
                ));
            }
            let raw = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Int64 value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            if raw.is_empty() || raw.trim() != raw || raw.starts_with('+') {
                return Err(SnapshotError::invalid(
                    "invalid_int64",
                    "Invalid int64 scalar.",
                ));
            }
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(SnapshotError::invalid(
                    "invalid_int64",
                    "Invalid int64 scalar.",
                ));
            }
            let parsed = raw.parse::<i64>().map_err(|_| {
                SnapshotError::invalid("invalid_int64", "Int64 scalar out of range.")
            })?;
            Ok(CellInput::Int64(parsed))
        }
        "float64" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid float64 cell.",
                ));
            }
            let raw = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Float64 value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            if raw.is_empty() || raw.trim() != raw {
                return Err(SnapshotError::invalid(
                    "invalid_float64",
                    "Invalid float64 scalar.",
                ));
            }
            let parsed = raw.parse::<f64>().map_err(|_| {
                SnapshotError::invalid("invalid_float64", "Invalid float64 scalar.")
            })?;
            if !parsed.is_finite() {
                return Err(SnapshotError::invalid(
                    "non_finite_float",
                    "Non-finite float",
                ));
            }
            let normalized = if parsed == 0.0 { 0.0 } else { parsed };
            Ok(CellInput::Float64(normalized))
        }
        "decimal" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid decimal cell.",
                ));
            }
            let raw = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Decimal value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            Ok(CellInput::Decimal(ParsedDecimal::parse(raw)?))
        }
        "string" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid string cell.",
                ));
            }
            let raw = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "String value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            Ok(CellInput::String(raw.to_string()))
        }
        "date" => {
            if arr.len() != 2 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid date cell.",
                ));
            }
            let raw = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Date value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            Ok(CellInput::Date(parse_naive_date(raw)?))
        }
        "timestamp" => {
            if arr.len() != 3 {
                return Err(SnapshotError::invalid(
                    "protocol_invalid",
                    "Invalid timestamp cell.",
                ));
            }
            let unit = arr[1].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Timestamp unit must be string.")
            })?;
            let origin_ns = match unit {
                "us" => false,
                "ns" => true,
                _ => {
                    return Err(SnapshotError::invalid(
                        "protocol_invalid",
                        "Timestamp unit must be us or ns.",
                    ));
                }
            };
            let raw = arr[2].as_str().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Timestamp value must be string.")
            })?;
            if raw.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            Ok(CellInput::Timestamp(ParsedTimestamp::parse(
                raw, origin_ns,
            )?))
        }
        _ => Err(SnapshotError::invalid(
            "unsupported_scalar",
            "Unsupported dataset scalar type",
        )),
    }
}

pub fn infer_schema(
    columns: &[String],
    rows: &[Vec<CellInput>],
) -> Result<Vec<PhysicalField>, SnapshotError> {
    if columns.is_empty() {
        return Err(SnapshotError::invalid(
            "schema_invalid",
            "Dataset manifest identity/schema/files required",
        ));
    }
    let mut fields = Vec::with_capacity(columns.len());
    for (col_idx, name) in columns.iter().enumerate() {
        let mut non_null_count = 0usize;
        let mut kind: Option<PhysicalType> = None;
        let mut max_scale: i32 = 0;
        let mut max_integral: i32 = 0;
        let mut saw_aware = false;
        let mut saw_naive = false;
        let mut saw_ns = false;

        for row in rows {
            let cell = &row[col_idx];
            let Some(cell_kind) = cell.physical_type() else {
                continue;
            };
            non_null_count += 1;
            if let Some(existing) = kind {
                if existing != cell_kind {
                    return Err(SnapshotError::invalid(
                        "mixed_types",
                        format!("Mixed physical types in {name:?}; explicit schema required"),
                    ));
                }
            } else {
                kind = Some(cell_kind);
            }
            match cell {
                CellInput::Decimal(d) => {
                    let scale = (-d.exp).max(0);
                    let adj = d.adjusted()?;
                    let integral = (adj + 1).max(0);
                    if scale > max_scale {
                        max_scale = scale;
                    }
                    if integral > max_integral {
                        max_integral = integral;
                    }
                }
                CellInput::Timestamp(ts) => {
                    if ts.aware {
                        saw_aware = true;
                    } else {
                        saw_naive = true;
                    }
                    if saw_aware && saw_naive {
                        return Err(SnapshotError::invalid(
                            "mixed_timezones",
                            "Mixed naive and aware timestamps",
                        ));
                    }
                    if ts.origin_ns {
                        saw_ns = true;
                    }
                }
                _ => {}
            }
        }
        let nullable = non_null_count < rows.len() || non_null_count == 0;
        let physical_type = kind.unwrap_or(PhysicalType::String);
        let (precision, scale, time_unit, timezone) = match physical_type {
            PhysicalType::Decimal => {
                let p = max_integral
                    .checked_add(max_scale)
                    .ok_or_else(|| {
                        SnapshotError::invalid("schema_invalid", "Invalid decimal precision/scale")
                    })?
                    .max(1);
                if p > 38 || max_scale > p {
                    return Err(SnapshotError::invalid(
                        "schema_invalid",
                        "Invalid decimal precision/scale",
                    ));
                }
                (Some(p as u8), Some(max_scale as u8), None, None)
            }
            PhysicalType::Timestamp => (
                None,
                None,
                Some(if saw_ns {
                    TimestampUnit::Ns
                } else {
                    TimestampUnit::Us
                }),
                if saw_aware {
                    Some("UTC".to_string())
                } else {
                    None
                },
            ),
            _ => (None, None, None, None),
        };
        fields.push(PhysicalField {
            name: name.clone(),
            nullable,
            physical_type,
            precision,
            scale,
            time_unit,
            timezone,
        });
    }
    Ok(fields)
}

fn arrow_schema_from_fields(fields: &[PhysicalField]) -> Schema {
    let arrow_fields: Vec<Field> = fields
        .iter()
        .map(|f| {
            let dtype = match f.physical_type {
                PhysicalType::Boolean => DataType::Boolean,
                PhysicalType::Int64 => DataType::Int64,
                PhysicalType::Float64 => DataType::Float64,
                PhysicalType::Decimal => {
                    DataType::Decimal128(f.precision.unwrap_or(38), f.scale.unwrap_or(0) as i8)
                }
                PhysicalType::String => DataType::Utf8,
                PhysicalType::Date => DataType::Date32,
                PhysicalType::Timestamp => {
                    let unit = match f.time_unit.unwrap_or(TimestampUnit::Us) {
                        TimestampUnit::Us => ArrowTimeUnit::Microsecond,
                        TimestampUnit::Ns => ArrowTimeUnit::Nanosecond,
                    };
                    let tz = f.timezone.as_deref().map(Arc::<str>::from);
                    DataType::Timestamp(unit, tz)
                }
            };
            Field::new(&f.name, dtype, f.nullable)
        })
        .collect();
    Schema::new(arrow_fields)
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

enum ColumnBuilder {
    Boolean(BooleanBuilder),
    Int64(Int64Builder),
    Float64(Float64Builder),
    Decimal(Decimal128Builder, u8, u8),
    String(StringBuilder),
    Date(Date32Builder),
    TimestampUs(TimestampMicrosecondBuilder, Option<Arc<str>>),
    TimestampNs(TimestampNanosecondBuilder, Option<Arc<str>>),
}

impl ColumnBuilder {
    fn from_field(field: &PhysicalField, capacity: usize) -> Self {
        match field.physical_type {
            PhysicalType::Boolean => {
                ColumnBuilder::Boolean(BooleanBuilder::with_capacity(capacity))
            }
            PhysicalType::Int64 => ColumnBuilder::Int64(Int64Builder::with_capacity(capacity)),
            PhysicalType::Float64 => {
                ColumnBuilder::Float64(Float64Builder::with_capacity(capacity))
            }
            PhysicalType::Decimal => ColumnBuilder::Decimal(
                Decimal128Builder::with_capacity(capacity),
                field.precision.unwrap_or(38),
                field.scale.unwrap_or(0),
            ),
            PhysicalType::String => {
                ColumnBuilder::String(StringBuilder::with_capacity(capacity, capacity * 16))
            }
            PhysicalType::Date => ColumnBuilder::Date(Date32Builder::with_capacity(capacity)),
            PhysicalType::Timestamp => {
                let tz = field.timezone.as_deref().map(Arc::<str>::from);
                match field.time_unit.unwrap_or(TimestampUnit::Us) {
                    TimestampUnit::Us => ColumnBuilder::TimestampUs(
                        TimestampMicrosecondBuilder::with_capacity(capacity),
                        tz,
                    ),
                    TimestampUnit::Ns => ColumnBuilder::TimestampNs(
                        TimestampNanosecondBuilder::with_capacity(capacity),
                        tz,
                    ),
                }
            }
        }
    }

    fn finish(self) -> Result<ArrayRef, SnapshotError> {
        match self {
            ColumnBuilder::Boolean(mut b) => Ok(Arc::new(b.finish())),
            ColumnBuilder::Int64(mut b) => Ok(Arc::new(b.finish())),
            ColumnBuilder::Float64(mut b) => Ok(Arc::new(b.finish())),
            ColumnBuilder::Decimal(mut b, p, s) => {
                let arr = b
                    .finish()
                    .with_precision_and_scale(p, s as i8)
                    .map_err(|_| {
                        SnapshotError::invalid("decimal_overflow", "Invalid decimal metadata")
                    })?;
                Ok(Arc::new(arr))
            }
            ColumnBuilder::String(mut b) => Ok(Arc::new(b.finish())),
            ColumnBuilder::Date(mut b) => Ok(Arc::new(b.finish())),
            ColumnBuilder::TimestampUs(mut b, tz) => {
                let arr = match tz {
                    Some(t) => b.finish().with_timezone(t),
                    None => b.finish(),
                };
                Ok(Arc::new(arr))
            }
            ColumnBuilder::TimestampNs(mut b, tz) => {
                let arr = match tz {
                    Some(t) => b.finish().with_timezone(t),
                    None => b.finish(),
                };
                Ok(Arc::new(arr))
            }
        }
    }

    fn push_and_encode(
        &mut self,
        field: &PhysicalField,
        cell: &CellInput,
        row_buf: &mut Vec<u8>,
    ) -> Result<(), SnapshotError> {
        if matches!(cell, CellInput::Null) {
            if !field.nullable {
                return Err(SnapshotError::invalid(
                    "nullability_error",
                    format!("Non-nullable field {:?}", field.name),
                ));
            }
            match self {
                ColumnBuilder::Boolean(b) => b.append_null(),
                ColumnBuilder::Int64(b) => b.append_null(),
                ColumnBuilder::Float64(b) => b.append_null(),
                ColumnBuilder::Decimal(b, _, _) => b.append_null(),
                ColumnBuilder::String(b) => b.append_null(),
                ColumnBuilder::Date(b) => b.append_null(),
                ColumnBuilder::TimestampUs(b, _) => b.append_null(),
                ColumnBuilder::TimestampNs(b, _) => b.append_null(),
            }
            row_buf.extend_from_slice(b"null");
            return Ok(());
        }
        match (self, cell) {
            (ColumnBuilder::Boolean(b), CellInput::Boolean(v)) => {
                b.append_value(*v);
                row_buf.extend_from_slice(if *v { b"true" } else { b"false" });
                Ok(())
            }
            (ColumnBuilder::Int64(b), CellInput::Int64(v)) => {
                b.append_value(*v);
                row_buf.push(b'"');
                row_buf.extend_from_slice(v.to_string().as_bytes());
                row_buf.push(b'"');
                Ok(())
            }
            (ColumnBuilder::Float64(b), CellInput::Float64(v)) => {
                let normalized = if *v == 0.0 { 0.0 } else { *v };
                b.append_value(normalized);
                row_buf.push(b'"');
                row_buf.extend_from_slice(hex_encode_lower(&normalized.to_be_bytes()).as_bytes());
                row_buf.push(b'"');
                Ok(())
            }
            (ColumnBuilder::Decimal(b, precision, scale), CellInput::Decimal(d)) => {
                let (val_i128, text) = d.quantize_exact(*precision, *scale)?;
                b.append_value(val_i128);
                row_buf.push(b'"');
                row_buf.extend_from_slice(text.as_bytes());
                row_buf.push(b'"');
                Ok(())
            }
            (ColumnBuilder::String(b), CellInput::String(s)) => {
                b.append_value(s);
                serde_json::to_writer(&mut *row_buf, s).map_err(|_| {
                    SnapshotError::invalid("protocol_invalid", "Failed canonical JSON encoding.")
                })?;
                Ok(())
            }
            (ColumnBuilder::Date(b), CellInput::Date(d)) => {
                let days = d
                    .num_days_from_ce()
                    .checked_sub(UNIX_EPOCH_CE_DAYS)
                    .ok_or_else(|| SnapshotError::invalid("invalid_date", "Date out of range."))?;
                b.append_value(days);
                let formatted = format!("\"{:04}-{:02}-{:02}\"", d.year(), d.month(), d.day());
                row_buf.extend_from_slice(formatted.as_bytes());
                Ok(())
            }
            (ColumnBuilder::TimestampUs(b, _), CellInput::Timestamp(ts)) => {
                let expect_aware = field.timezone.as_deref() == Some("UTC");
                if ts.aware != expect_aware {
                    return Err(SnapshotError::invalid(
                        "timezone_mismatch",
                        "Timestamp timezone mismatch",
                    ));
                }
                let dt = ts.utc_naive;
                if !(1..=9999).contains(&dt.year()) {
                    return Err(SnapshotError::invalid(
                        "timestamp_calendar_range",
                        "Timestamp outside the representable calendar range",
                    ));
                }
                if !dt.nanosecond().is_multiple_of(1_000) {
                    return Err(SnapshotError::invalid(
                        "timestamp_precision_loss",
                        "Timestamp precision loss",
                    ));
                }
                let secs = dt.and_utc().timestamp();
                let subsec_us = (dt.nanosecond() / 1_000) as i64;
                let total_us = secs
                    .checked_mul(1_000_000)
                    .and_then(|v| v.checked_add(subsec_us))
                    .ok_or_else(|| {
                        SnapshotError::invalid(
                            "timestamp_calendar_range",
                            "Timestamp outside representable range",
                        )
                    })?;
                b.append_value(total_us);
                let suffix = if expect_aware { "Z" } else { "" };
                let formatted = format!(
                    "\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}{}\"",
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    dt.hour(),
                    dt.minute(),
                    dt.second(),
                    dt.nanosecond() / 1_000,
                    suffix
                );
                row_buf.extend_from_slice(formatted.as_bytes());
                Ok(())
            }
            (ColumnBuilder::TimestampNs(b, _), CellInput::Timestamp(ts)) => {
                let expect_aware = field.timezone.as_deref() == Some("UTC");
                if ts.aware != expect_aware {
                    return Err(SnapshotError::invalid(
                        "timezone_mismatch",
                        "Timestamp timezone mismatch",
                    ));
                }
                let dt = ts.utc_naive;
                if !(1..=9999).contains(&dt.year()) {
                    return Err(SnapshotError::invalid(
                        "timestamp_calendar_range",
                        "Timestamp outside the representable calendar range",
                    ));
                }
                let secs = dt.and_utc().timestamp();
                let subsec_ns = dt.nanosecond() as i64;
                let total_ns = secs
                    .checked_mul(1_000_000_000)
                    .and_then(|v| v.checked_add(subsec_ns))
                    .ok_or_else(|| {
                        SnapshotError::invalid(
                            "timestamp_calendar_range",
                            "Timestamp outside representable nanosecond range",
                        )
                    })?;
                b.append_value(total_ns);
                let suffix = if expect_aware { "Z" } else { "" };
                let formatted = format!(
                    "\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}{}\"",
                    dt.year(),
                    dt.month(),
                    dt.day(),
                    dt.hour(),
                    dt.minute(),
                    dt.second(),
                    dt.nanosecond(),
                    suffix
                );
                row_buf.extend_from_slice(formatted.as_bytes());
                Ok(())
            }
            _ => Err(SnapshotError::invalid(
                "schema_value_mismatch",
                format!(
                    "Value incompatible with physical field {:?}: {}",
                    field.name,
                    field.physical_type.as_str()
                ),
            )),
        }
    }
}

const VERIFIED_IPC_NAME: &str = "verified.ipc";

fn estimate_builder_capacity_bytes(field: &PhysicalField, capacity: usize) -> usize {
    let null_bitmap = capacity.div_ceil(8).saturating_add(64);
    let data = match field.physical_type {
        PhysicalType::Boolean => capacity.div_ceil(8),
        PhysicalType::Int64 | PhysicalType::Float64 | PhysicalType::Timestamp => {
            capacity.saturating_mul(8)
        }
        PhysicalType::Decimal => capacity.saturating_mul(16),
        PhysicalType::Date => capacity.saturating_mul(4),
        PhysicalType::String => capacity
            .saturating_mul(16)
            .saturating_add(capacity.saturating_add(1).saturating_mul(4)),
    };
    null_bitmap.saturating_add(data)
}

fn estimate_input_residency(
    columns: &[String],
    schema: &[PhysicalField],
    rows: &[Vec<CellInput>],
    schema_json_len: usize,
) -> usize {
    let col_bytes: usize = columns
        .iter()
        .map(|c| 24usize.saturating_add(c.len()))
        .fold(0usize, usize::saturating_add);
    let schema_bytes = schema
        .len()
        .saturating_mul(64)
        .saturating_add(schema_json_len);
    let mut row_bytes = rows.len().saturating_mul(24);
    for row in rows {
        row_bytes = row_bytes.saturating_add(row.len().saturating_mul(24));
        for cell in row {
            row_bytes = row_bytes.saturating_add(cell.estimated_bytes());
        }
    }
    col_bytes
        .saturating_add(schema_bytes)
        .saturating_add(row_bytes)
}

pub fn prepare_snapshot_internal(
    staging_dir: &Path,
    columns: &[String],
    explicit_schema: Option<&[PhysicalField]>,
    rows: &[Vec<CellInput>],
    limits: &Limits,
    deadline: &Deadline,
) -> Result<PrepareResult, SnapshotError> {
    if columns.is_empty() {
        return Err(SnapshotError::invalid(
            "schema_invalid",
            "Dataset manifest identity/schema/files required",
        ));
    }
    if columns.len() > limits.max_columns {
        return Err(SnapshotError::budget(
            "column_budget",
            "Dataset exceeds column budget.",
        ));
    }
    if rows.len() > limits.max_rows {
        return Err(SnapshotError::budget(
            "row_budget",
            "Dataset exceeds row budget.",
        ));
    }
    let mut seen_cols = HashSet::with_capacity(columns.len());
    for col in columns {
        if col.is_empty() || !seen_cols.insert(col.as_str()) {
            return Err(SnapshotError::invalid(
                "schema_invalid",
                "Columns must be unique and non-empty.",
            ));
        }
    }
    let schema = match explicit_schema {
        Some(explicit) => {
            if explicit.len() != columns.len()
                || explicit
                    .iter()
                    .zip(columns.iter())
                    .any(|(f, c)| &f.name != c)
            {
                return Err(SnapshotError::invalid(
                    "schema_mismatch",
                    "Physical schema must match ordered dataset columns",
                ));
            }
            explicit.to_vec()
        }
        None => infer_schema(columns, rows)?,
    };
    deadline.check()?;

    let mut logical_hasher = Sha256::new();
    logical_hasher.update(CANONICAL_MAGIC);
    let schema_json = serde_json::to_vec(&schema).map_err(|_| {
        SnapshotError::invalid("protocol_invalid", "Failed canonical schema serialization.")
    })?;
    let input_residency = estimate_input_residency(columns, &schema, rows, schema_json.len());
    if input_residency > limits.max_memory_bytes {
        return Err(SnapshotError::budget(
            "memory_budget",
            "Dataset exceeds aggregate memory budget.",
        ));
    }
    logical_hasher.update((schema_json.len() as u64).to_be_bytes());
    logical_hasher.update(&schema_json);

    let arrow_schema = Arc::new(arrow_schema_from_fields(&schema));
    let parquet_path = staging_dir.join(STAGED_PARQUET_NAME);

    let write_res = (|| -> Result<u64, SnapshotError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&parquet_path)
            .map_err(|_| {
                SnapshotError::invalid(
                    "staging_write_failed",
                    "Failed creating staged Parquet file.",
                )
            })?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .set_max_row_group_row_count(limits.row_group_rows)
            .set_max_row_group_bytes(limits.row_group_bytes)
            .build();
        let mut writer = ArrowWriter::try_new(file, Arc::clone(&arrow_schema), Some(props))
            .map_err(|_| {
                SnapshotError::invalid("parquet_init_failed", "Failed initializing Parquet writer.")
            })?;
        let mut row_buf = Vec::with_capacity(256);
        let mut output_bytes: u64 = 0;

        if rows.is_empty() {
            let empty_batch = RecordBatch::new_empty(Arc::clone(&arrow_schema));
            writer.write(&empty_batch).map_err(|_| {
                SnapshotError::invalid(
                    "parquet_write_failed",
                    "Failed writing empty Parquet batch.",
                )
            })?;
        } else {
            for chunk in rows.chunks(limits.batch_rows) {
                deadline.check()?;
                let prealloc_batch_mem: usize = schema
                    .iter()
                    .map(|f| estimate_builder_capacity_bytes(f, chunk.len()))
                    .fold(0usize, usize::saturating_add);
                let output_mem = usize::try_from(output_bytes).unwrap_or(usize::MAX);
                let aggregate_prealloc = input_residency
                    .saturating_add(prealloc_batch_mem)
                    .saturating_add(writer.in_progress_size())
                    .saturating_add(output_mem)
                    .saturating_add(row_buf.capacity());
                if aggregate_prealloc > limits.max_memory_bytes {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Snapshot batch exceeds aggregate memory budget.",
                    ));
                }
                let mut builders: Vec<ColumnBuilder> = schema
                    .iter()
                    .map(|f| ColumnBuilder::from_field(f, chunk.len()))
                    .collect();
                let mut batch_mem = prealloc_batch_mem;
                for (row_idx, row) in chunk.iter().enumerate() {
                    if row.len() != schema.len() {
                        return Err(SnapshotError::invalid(
                            "row_width_mismatch",
                            "Dataset row/schema mismatch",
                        ));
                    }
                    row_buf.clear();
                    row_buf.push(b'[');
                    for (col_idx, (field, cell)) in schema.iter().zip(row.iter()).enumerate() {
                        if col_idx > 0 {
                            row_buf.push(b',');
                        }
                        let cell_extra = match cell {
                            CellInput::String(s) => s.len().saturating_sub(16),
                            _ => 0,
                        };
                        batch_mem = batch_mem.saturating_add(cell_extra);
                        let total_mem = input_residency
                            .saturating_add(batch_mem)
                            .saturating_add(writer.in_progress_size())
                            .saturating_add(output_mem)
                            .saturating_add(row_buf.capacity());
                        if total_mem > limits.max_memory_bytes {
                            return Err(SnapshotError::budget(
                                "memory_budget",
                                "Snapshot batch exceeds aggregate memory budget.",
                            ));
                        }
                        builders[col_idx].push_and_encode(field, cell, &mut row_buf)?;
                    }
                    row_buf.push(b']');
                    logical_hasher.update((row_buf.len() as u64).to_be_bytes());
                    logical_hasher.update(&row_buf);
                    if row_idx.is_multiple_of(256) {
                        deadline.check()?;
                    }
                }
                let arrays: Vec<ArrayRef> = builders
                    .into_iter()
                    .map(ColumnBuilder::finish)
                    .collect::<Result<Vec<_>, _>>()?;
                let batch =
                    RecordBatch::try_new(Arc::clone(&arrow_schema), arrays).map_err(|_| {
                        SnapshotError::invalid(
                            "parquet_batch_failed",
                            "Failed constructing RecordBatch.",
                        )
                    })?;
                writer.write(&batch).map_err(|_| {
                    SnapshotError::invalid("parquet_write_failed", "Failed writing Parquet batch.")
                })?;
                output_bytes = fs::metadata(&parquet_path).map(|m| m.len()).unwrap_or(0);
                if output_bytes > limits.max_snapshot_bytes {
                    return Err(SnapshotError::budget(
                        "snapshot_byte_budget",
                        "Snapshot exceeds byte budget",
                    ));
                }
                let total_after_write = input_residency
                    .saturating_add(writer.in_progress_size())
                    .saturating_add(usize::try_from(output_bytes).unwrap_or(usize::MAX))
                    .saturating_add(row_buf.capacity());
                if total_after_write > limits.max_memory_bytes {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Snapshot writer exceeds aggregate memory budget.",
                    ));
                }
            }
        }
        writer.close().map_err(|_| {
            SnapshotError::invalid("parquet_close_failed", "Failed finalizing Parquet file.")
        })?;
        let final_size = fs::metadata(&parquet_path)
            .map_err(|_| {
                SnapshotError::invalid("staging_stat_failed", "Failed reading staged Parquet size.")
            })?
            .len();
        if final_size > limits.max_snapshot_bytes {
            return Err(SnapshotError::budget(
                "snapshot_byte_budget",
                "Snapshot exceeds byte budget",
            ));
        }
        Ok(final_size)
    })();

    let file_bytes = match write_res {
        Ok(sz) => sz,
        Err(e) => {
            let _ = fs::remove_file(&parquet_path);
            return Err(e);
        }
    };

    deadline.check()?;
    let (file_sha256, hashed_bytes) = hash_file_bounded(&parquet_path, limits.max_snapshot_bytes)
        .inspect_err(|_| {
        let _ = fs::remove_file(&parquet_path);
    })?;
    if hashed_bytes != file_bytes {
        let _ = fs::remove_file(&parquet_path);
        return Err(SnapshotError::invalid(
            "staging_size_mismatch",
            "Staged Parquet size mismatch.",
        ));
    }

    let logical_content_sha256 = hex_encode_lower(&logical_hasher.finalize());
    Ok(PrepareResult {
        schema,
        logical_content_sha256,
        row_count: rows.len(),
        source_row_count: rows.len(),
        file_name: STAGED_PARQUET_NAME.to_string(),
        file_sha256,
        file_bytes,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFileInput {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoadResult {
    pub schema: Vec<PhysicalField>,
    pub logical_content_sha256: String,
    pub row_count: usize,
    pub ipc_name: String,
    pub ipc_sha256: String,
    pub ipc_bytes: u64,
}

fn is_valid_hex_sha256(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_input_file_path(raw: &str) -> Result<PathBuf, SnapshotError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(SnapshotError::invalid(
            "invalid_input_path",
            "Invalid snapshot input file path.",
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(SnapshotError::invalid(
            "invalid_input_path",
            "Snapshot input file path must be absolute.",
        ));
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(SnapshotError::invalid(
                "invalid_input_path",
                "Path traversal is forbidden in snapshot input file path.",
            ));
        }
    }
    let meta = fs::symlink_metadata(path).map_err(|_| {
        SnapshotError::invalid("invalid_input_path", "Snapshot input file does not exist.")
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(SnapshotError::invalid(
            "invalid_input_path",
            "Snapshot input file must be a real non-symlink file.",
        ));
    }
    Ok(path.to_path_buf())
}

fn arrow_fields_match(actual: &Schema, expected: &Schema) -> bool {
    if actual.fields().len() != expected.fields().len() {
        return false;
    }
    actual
        .fields()
        .iter()
        .zip(expected.fields().iter())
        .all(|(a, e)| {
            a.name() == e.name()
                && a.is_nullable() == e.is_nullable()
                && a.data_type() == e.data_type()
        })
}

fn encode_arrow_cell_and_validate(
    field: &PhysicalField,
    col: &ArrayRef,
    row_idx: usize,
    max_cell_bytes: usize,
    row_buf: &mut Vec<u8>,
) -> Result<(), SnapshotError> {
    if col.is_null(row_idx) {
        if !field.nullable {
            return Err(SnapshotError::invalid(
                "nullability_error",
                format!("Non-nullable field {:?}", field.name),
            ));
        }
        row_buf.extend_from_slice(b"null");
        return Ok(());
    }
    match field.physical_type {
        PhysicalType::Boolean => {
            let arr = col.as_any().downcast_ref::<BooleanArray>().ok_or_else(|| {
                SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
            })?;
            row_buf.extend_from_slice(if arr.value(row_idx) {
                b"true"
            } else {
                b"false"
            });
            Ok(())
        }
        PhysicalType::Int64 => {
            let arr = col.as_any().downcast_ref::<Int64Array>().ok_or_else(|| {
                SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
            })?;
            row_buf.push(b'"');
            row_buf.extend_from_slice(arr.value(row_idx).to_string().as_bytes());
            row_buf.push(b'"');
            Ok(())
        }
        PhysicalType::Float64 => {
            let arr = col.as_any().downcast_ref::<Float64Array>().ok_or_else(|| {
                SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
            })?;
            let v = arr.value(row_idx);
            if !v.is_finite() {
                return Err(SnapshotError::invalid(
                    "non_finite_float",
                    "Non-finite float",
                ));
            }
            let normalized = if v == 0.0 { 0.0 } else { v };
            row_buf.push(b'"');
            row_buf.extend_from_slice(hex_encode_lower(&normalized.to_be_bytes()).as_bytes());
            row_buf.push(b'"');
            Ok(())
        }
        PhysicalType::Decimal => {
            let arr = col
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .ok_or_else(|| {
                    SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
                })?;
            let precision = field.precision.unwrap_or(38);
            let scale = field.scale.unwrap_or(0);
            let val = arr.value(row_idx);
            let max_abs = 10_u128.pow(precision as u32) - 1;
            if val.unsigned_abs() > max_abs {
                return Err(SnapshotError::invalid(
                    "decimal_overflow",
                    "Decimal precision/scale overflow",
                ));
            }
            if val == 0 {
                if scale == 0 {
                    row_buf.extend_from_slice(b"\"0\"");
                } else {
                    row_buf.extend_from_slice(b"\"0.");
                    for _ in 0..scale {
                        row_buf.push(b'0');
                    }
                    row_buf.push(b'"');
                }
            } else {
                let sign = if val < 0 { "-" } else { "" };
                let abs = val.unsigned_abs();
                if scale == 0 {
                    let s = format!("\"{sign}{abs}\"");
                    if s.len().saturating_sub(2) > max_cell_bytes {
                        return Err(SnapshotError::budget(
                            "cell_budget",
                            "Cell exceeds byte budget.",
                        ));
                    }
                    row_buf.extend_from_slice(s.as_bytes());
                } else {
                    let div = 10_u128.pow(scale as u32);
                    let whole = abs / div;
                    let frac = abs % div;
                    let width = scale as usize;
                    let s = format!("\"{sign}{whole}.{frac:0width$}\"");
                    if s.len().saturating_sub(2) > max_cell_bytes {
                        return Err(SnapshotError::budget(
                            "cell_budget",
                            "Cell exceeds byte budget.",
                        ));
                    }
                    row_buf.extend_from_slice(s.as_bytes());
                }
            }
            Ok(())
        }
        PhysicalType::String => {
            let arr = col.as_any().downcast_ref::<StringArray>().ok_or_else(|| {
                SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
            })?;
            let s = arr.value(row_idx);
            if s.len() > max_cell_bytes {
                return Err(SnapshotError::budget(
                    "cell_budget",
                    "Cell exceeds byte budget.",
                ));
            }
            serde_json::to_writer(&mut *row_buf, s).map_err(|_| {
                SnapshotError::invalid("protocol_invalid", "Failed canonical JSON encoding.")
            })?;
            Ok(())
        }
        PhysicalType::Date => {
            let arr = col.as_any().downcast_ref::<Date32Array>().ok_or_else(|| {
                SnapshotError::invalid("schema_mismatch", "Snapshot physical schema mismatch.")
            })?;
            let ce_days = arr
                .value(row_idx)
                .checked_add(UNIX_EPOCH_CE_DAYS)
                .ok_or_else(|| SnapshotError::invalid("invalid_date", "Date out of range."))?;
            let d = NaiveDate::from_num_days_from_ce_opt(ce_days)
                .ok_or_else(|| SnapshotError::invalid("invalid_date", "Date out of range."))?;
            if !(1..=9999).contains(&d.year()) {
                return Err(SnapshotError::invalid(
                    "invalid_date",
                    "Date outside representable calendar range.",
                ));
            }
            let formatted = format!("\"{:04}-{:02}-{:02}\"", d.year(), d.month(), d.day());
            row_buf.extend_from_slice(formatted.as_bytes());
            Ok(())
        }
        PhysicalType::Timestamp => {
            let expect_aware = field.timezone.as_deref() == Some("UTC");
            let suffix = if expect_aware { "Z" } else { "" };
            match field.time_unit.unwrap_or(TimestampUnit::Us) {
                TimestampUnit::Us => {
                    let arr = col
                        .as_any()
                        .downcast_ref::<TimestampMicrosecondArray>()
                        .ok_or_else(|| {
                            SnapshotError::invalid(
                                "schema_mismatch",
                                "Snapshot physical schema mismatch.",
                            )
                        })?;
                    let total_us = arr.value(row_idx);
                    let secs = total_us.div_euclid(1_000_000);
                    let rem_us = total_us.rem_euclid(1_000_000) as u32;
                    let dt = DateTime::from_timestamp(secs, rem_us * 1_000)
                        .ok_or_else(|| {
                            SnapshotError::invalid(
                                "timestamp_calendar_range",
                                "Timestamp outside representable range",
                            )
                        })?
                        .naive_utc();
                    if !(1..=9999).contains(&dt.year()) {
                        return Err(SnapshotError::invalid(
                            "timestamp_calendar_range",
                            "Timestamp outside the representable calendar range",
                        ));
                    }
                    let formatted = format!(
                        "\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}{}\"",
                        dt.year(),
                        dt.month(),
                        dt.day(),
                        dt.hour(),
                        dt.minute(),
                        dt.second(),
                        rem_us,
                        suffix
                    );
                    row_buf.extend_from_slice(formatted.as_bytes());
                    Ok(())
                }
                TimestampUnit::Ns => {
                    let arr = col
                        .as_any()
                        .downcast_ref::<TimestampNanosecondArray>()
                        .ok_or_else(|| {
                            SnapshotError::invalid(
                                "schema_mismatch",
                                "Snapshot physical schema mismatch.",
                            )
                        })?;
                    let total_ns = arr.value(row_idx);
                    let secs = total_ns.div_euclid(1_000_000_000);
                    let rem_ns = total_ns.rem_euclid(1_000_000_000) as u32;
                    let dt = DateTime::from_timestamp(secs, rem_ns)
                        .ok_or_else(|| {
                            SnapshotError::invalid(
                                "timestamp_calendar_range",
                                "Timestamp outside representable range",
                            )
                        })?
                        .naive_utc();
                    if !(1..=9999).contains(&dt.year()) {
                        return Err(SnapshotError::invalid(
                            "timestamp_calendar_range",
                            "Timestamp outside the representable calendar range",
                        ));
                    }
                    let formatted = format!(
                        "\"{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}{}\"",
                        dt.year(),
                        dt.month(),
                        dt.day(),
                        dt.hour(),
                        dt.minute(),
                        dt.second(),
                        rem_ns,
                        suffix
                    );
                    row_buf.extend_from_slice(formatted.as_bytes());
                    Ok(())
                }
            }
        }
    }
}

pub fn load_snapshot_internal(
    output_dir: &Path,
    schema: &[PhysicalField],
    expected_logical_sha256: &str,
    expected_total_rows: usize,
    files: &[LoadFileInput],
    limits: &Limits,
    deadline: &Deadline,
) -> Result<LoadResult, SnapshotError> {
    if schema.is_empty() {
        return Err(SnapshotError::invalid(
            "schema_invalid",
            "Dataset manifest identity/schema/files required",
        ));
    }
    if schema.len() > limits.max_columns {
        return Err(SnapshotError::budget(
            "column_budget",
            "Dataset exceeds column budget.",
        ));
    }
    if expected_total_rows > limits.max_rows {
        return Err(SnapshotError::budget(
            "row_budget",
            "Dataset exceeds row budget.",
        ));
    }
    if !is_valid_hex_sha256(expected_logical_sha256) {
        return Err(SnapshotError::invalid(
            "invalid_digest",
            "Expected lowercase SHA-256",
        ));
    }
    if files.is_empty() {
        return Err(SnapshotError::invalid(
            "files_required",
            "Dataset manifest identity/schema/files required",
        ));
    }

    let mut total_file_bytes: u64 = 0;
    let mut total_file_rows: usize = 0;
    for f in files {
        if f.bytes == 0 || !is_valid_hex_sha256(&f.sha256) {
            return Err(SnapshotError::invalid(
                "invalid_file_ref",
                "Invalid dataset file reference",
            ));
        }
        total_file_bytes = total_file_bytes.saturating_add(f.bytes);
        if total_file_bytes > limits.max_snapshot_bytes {
            return Err(SnapshotError::budget(
                "snapshot_byte_budget",
                "Snapshot exceeds byte budget",
            ));
        }
        total_file_rows = total_file_rows
            .checked_add(f.rows)
            .ok_or_else(|| SnapshotError::budget("row_budget", "Dataset exceeds row budget."))?;
    }
    if total_file_rows != expected_total_rows {
        return Err(SnapshotError::invalid(
            "row_count_mismatch",
            "Dataset manifest row count mismatch",
        ));
    }

    let expected_arrow_schema = Arc::new(arrow_schema_from_fields(schema));
    let mut total_uncompressed_bytes: u64 = 0;
    for f in files {
        deadline.check()?;
        let (actual_sha, actual_bytes) = hash_file_bounded(&f.path, f.bytes)?;
        if actual_bytes != f.bytes || actual_sha != f.sha256 {
            return Err(SnapshotError::invalid(
                "object_integrity_mismatch",
                "Dataset object integrity mismatch",
            ));
        }
        let handle = fs::File::open(&f.path).map_err(|_| {
            SnapshotError::invalid("staging_read_failed", "Failed opening Parquet file.")
        })?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(handle).map_err(|_| {
            SnapshotError::invalid("parquet_invalid", "Failed parsing Parquet metadata.")
        })?;
        let metadata = builder.metadata();
        let file_rows = metadata.file_metadata().num_rows();
        if file_rows < 0 || file_rows as usize != f.rows {
            return Err(SnapshotError::invalid(
                "physical_count_mismatch",
                "Snapshot physical schema/count mismatch",
            ));
        }
        if !arrow_fields_match(builder.schema(), &expected_arrow_schema) {
            return Err(SnapshotError::invalid(
                "physical_schema_mismatch",
                "Snapshot physical schema/count mismatch",
            ));
        }
        for rg in metadata.row_groups() {
            if rg.num_rows() < 0 || rg.num_rows() as usize > limits.max_rows {
                return Err(SnapshotError::budget(
                    "row_budget",
                    "Parquet row group exceeds row budget.",
                ));
            }
            if rg.total_byte_size() < 0
                || rg.total_byte_size() as u64 > limits.max_memory_bytes as u64
            {
                return Err(SnapshotError::budget(
                    "memory_budget",
                    "Parquet uncompressed row group exceeds memory budget.",
                ));
            }
            if rg.columns().len() != schema.len() {
                return Err(SnapshotError::invalid(
                    "physical_schema_mismatch",
                    "Snapshot physical schema/count mismatch",
                ));
            }
            let mut rg_col_uncompressed: u64 = 0;
            for col in rg.columns() {
                if col.compressed_size() < 0 || col.compressed_size() as u64 > f.bytes {
                    return Err(SnapshotError::invalid(
                        "parquet_invalid",
                        "Invalid Parquet column compressed size.",
                    ));
                }
                if col.uncompressed_size() < 0
                    || col.uncompressed_size() as u64 > limits.max_memory_bytes as u64
                {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Parquet uncompressed column exceeds memory budget.",
                    ));
                }
                if col.num_values() < 0 || col.num_values() as usize > limits.max_rows {
                    return Err(SnapshotError::budget(
                        "row_budget",
                        "Parquet column values exceed row budget.",
                    ));
                }
                rg_col_uncompressed =
                    rg_col_uncompressed.saturating_add(col.uncompressed_size() as u64);
                if rg_col_uncompressed > limits.max_memory_bytes as u64 {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Parquet uncompressed size exceeds memory budget.",
                    ));
                }
            }
            total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(rg_col_uncompressed);
            if total_uncompressed_bytes > limits.max_memory_bytes as u64 {
                return Err(SnapshotError::budget(
                    "memory_budget",
                    "Parquet total uncompressed size exceeds memory budget.",
                ));
            }
        }
    }

    let mut logical_hasher = Sha256::new();
    logical_hasher.update(CANONICAL_MAGIC);
    let schema_json = serde_json::to_vec(schema).map_err(|_| {
        SnapshotError::invalid("protocol_invalid", "Failed canonical schema serialization.")
    })?;
    logical_hasher.update((schema_json.len() as u64).to_be_bytes());
    logical_hasher.update(&schema_json);

    let ipc_path = output_dir.join(VERIFIED_IPC_NAME);
    let stream_res = (|| -> Result<usize, SnapshotError> {
        let ipc_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&ipc_path)
            .map_err(|_| {
                SnapshotError::invalid(
                    "staging_write_failed",
                    "Failed creating staged Arrow IPC file.",
                )
            })?;
        let mut ipc_writer = StreamWriter::try_new(
            BufWriter::new(ipc_file),
            &expected_arrow_schema,
        )
        .map_err(|_| {
            SnapshotError::invalid("ipc_init_failed", "Failed initializing Arrow IPC writer.")
        })?;
        let mut row_buf = Vec::with_capacity(256);
        let mut decoded_rows: usize = 0;
        let mut decoded_mem: usize = schema_json.len();

        for f in files {
            deadline.check()?;
            let handle = fs::File::open(&f.path).map_err(|_| {
                SnapshotError::invalid("staging_read_failed", "Failed opening Parquet file.")
            })?;
            let builder = ParquetRecordBatchReaderBuilder::try_new(handle).map_err(|_| {
                SnapshotError::invalid("parquet_invalid", "Failed parsing Parquet metadata.")
            })?;
            let reader = builder
                .with_batch_size(limits.batch_rows)
                .build()
                .map_err(|_| {
                    SnapshotError::invalid("parquet_read_failed", "Failed reading Parquet batches.")
                })?;

            for batch_res in reader {
                deadline.check()?;
                let batch = batch_res.map_err(|_| {
                    SnapshotError::invalid("parquet_read_failed", "Failed decoding Parquet batch.")
                })?;
                if !arrow_fields_match(&batch.schema(), &expected_arrow_schema) {
                    return Err(SnapshotError::invalid(
                        "physical_schema_mismatch",
                        "Snapshot physical schema/count mismatch",
                    ));
                }
                let batch_mem = batch.get_array_memory_size();
                decoded_mem = decoded_mem.saturating_add(batch_mem);
                if decoded_mem > limits.max_memory_bytes {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Decoded snapshot exceeds memory budget.",
                    ));
                }
                decoded_rows = decoded_rows.saturating_add(batch.num_rows());
                if decoded_rows > expected_total_rows || decoded_rows > limits.max_rows {
                    return Err(SnapshotError::invalid(
                        "logical_content_mismatch",
                        "Snapshot logical content mismatch",
                    ));
                }
                for row_idx in 0..batch.num_rows() {
                    row_buf.clear();
                    row_buf.push(b'[');
                    for (col_idx, field) in schema.iter().enumerate() {
                        if col_idx > 0 {
                            row_buf.push(b',');
                        }
                        encode_arrow_cell_and_validate(
                            field,
                            batch.column(col_idx),
                            row_idx,
                            limits.max_cell_bytes,
                            &mut row_buf,
                        )?;
                    }
                    row_buf.push(b']');
                    logical_hasher.update((row_buf.len() as u64).to_be_bytes());
                    logical_hasher.update(&row_buf);
                    if row_idx.is_multiple_of(256) {
                        deadline.check()?;
                    }
                }
                let canonical_batch = RecordBatch::try_new(
                    Arc::clone(&expected_arrow_schema),
                    batch.columns().to_vec(),
                )
                .map_err(|_| {
                    SnapshotError::invalid(
                        "ipc_batch_failed",
                        "Failed normalizing Arrow IPC batch.",
                    )
                })?;
                ipc_writer.write(&canonical_batch).map_err(|_| {
                    SnapshotError::invalid("ipc_write_failed", "Failed writing Arrow IPC batch.")
                })?;
            }
        }
        ipc_writer.finish().map_err(|_| {
            SnapshotError::invalid("ipc_close_failed", "Failed finalizing Arrow IPC file.")
        })?;
        Ok(decoded_rows)
    })();

    let decoded_rows = match stream_res {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&ipc_path);
            return Err(e);
        }
    };

    if decoded_rows != expected_total_rows {
        let _ = fs::remove_file(&ipc_path);
        return Err(SnapshotError::invalid(
            "logical_content_mismatch",
            "Snapshot logical content mismatch",
        ));
    }

    let actual_logical_sha256 = hex_encode_lower(&logical_hasher.finalize());
    if actual_logical_sha256 != expected_logical_sha256 {
        let _ = fs::remove_file(&ipc_path);
        return Err(SnapshotError::invalid(
            "logical_content_mismatch",
            "Snapshot logical content mismatch",
        ));
    }

    deadline.check()?;
    let (ipc_sha256, ipc_bytes) = hash_file_bounded(&ipc_path, limits.max_memory_bytes as u64)
        .inspect_err(|_| {
            let _ = fs::remove_file(&ipc_path);
        })?;

    Ok(LoadResult {
        schema: schema.to_vec(),
        logical_content_sha256: actual_logical_sha256,
        row_count: decoded_rows,
        ipc_name: VERIFIED_IPC_NAME.to_string(),
        ipc_sha256,
        ipc_bytes,
    })
}

fn hash_file_bounded(path: &Path, max_bytes: u64) -> Result<(String, u64), SnapshotError> {
    let mut file = fs::File::open(path).map_err(|_| {
        SnapshotError::invalid("staging_read_failed", "Failed opening staged Parquet file.")
    })?;
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 65_536];
    loop {
        let n = file.read(&mut buf).map_err(|_| {
            SnapshotError::invalid("staging_read_failed", "Failed reading staged Parquet file.")
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(SnapshotError::budget(
                "snapshot_byte_budget",
                "Snapshot exceeds byte budget",
            ));
        }
        hasher.update(&buf[..n]);
    }
    Ok((hex_encode_lower(&hasher.finalize()), total))
}

fn render_error(err: &SnapshotError) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": PROTOCOL_VERSION,
        "status": err.status_str(),
        "code": err.code,
        "message": err.message,
    }))
    .unwrap_or_else(|_| {
        b"{\"protocol\":1,\"status\":\"invalid\",\"code\":\"protocol_invalid\",\"message\":\"error\"}"
            .to_vec()
    })
}

fn handle_request(input: &[u8]) -> Result<Vec<u8>, SnapshotError> {
    if input.len() > MAX_INPUT_BYTES_HARD {
        return Err(SnapshotError::budget(
            "input_budget",
            "Request exceeds input byte budget.",
        ));
    }
    check_json_budgets(input, DEFAULT_MAX_DEPTH, DEFAULT_MAX_NODES)?;
    let mut root: Value = serde_json::from_slice(input)
        .map_err(|_| SnapshotError::invalid("protocol_invalid", "Invalid JSON request."))?;
    let obj = root.as_object_mut().ok_or_else(|| {
        SnapshotError::invalid("protocol_invalid", "Request must be JSON object.")
    })?;
    let protocol = obj
        .get("protocol")
        .and_then(Value::as_u64)
        .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing protocol version."))?;
    if protocol != PROTOCOL_VERSION as u64 {
        return Err(SnapshotError::unsupported(
            "unsupported_protocol",
            "Unsupported protocol version.",
        ));
    }
    let op = obj
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing operation."))?
        .to_string();
    let limits_obj =
        match obj.get("limits") {
            None => None,
            Some(v) => Some(v.as_object().ok_or_else(|| {
                SnapshotError::invalid("protocol_invalid", "Invalid limits object.")
            })?),
        };
    let limits = parse_limits(limits_obj)?;
    if input.len() > limits.max_input_bytes {
        return Err(SnapshotError::budget(
            "input_budget",
            "Request exceeds input byte budget.",
        ));
    }
    check_json_budgets(input, limits.max_depth, limits.max_nodes)?;
    let deadline = Deadline::start(limits.deadline_ms);

    let bytes = match op.as_str() {
        "prepare" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "protocol" | "op" | "staging_dir" | "columns" | "schema" | "rows" | "limits"
                ) {
                    return Err(SnapshotError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let staging_raw = obj
                .get("staging_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "Missing staging_dir.")
                })?;
            let staging_dir = validate_staging_dir(staging_raw)?;

            let raw_cols = obj
                .get("columns")
                .and_then(Value::as_array)
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing columns."))?;
            if raw_cols.is_empty() {
                return Err(SnapshotError::invalid(
                    "schema_invalid",
                    "Dataset manifest identity/schema/files required",
                ));
            }
            if raw_cols.len() > limits.max_columns {
                return Err(SnapshotError::budget(
                    "column_budget",
                    "Dataset exceeds column budget.",
                ));
            }
            let mut columns = Vec::with_capacity(raw_cols.len());
            for item in raw_cols {
                let s = item.as_str().ok_or_else(|| {
                    SnapshotError::invalid("schema_invalid", "Column name must be string.")
                })?;
                if s.len() > limits.max_cell_bytes {
                    return Err(SnapshotError::budget(
                        "cell_budget",
                        "Column name exceeds cell budget.",
                    ));
                }
                columns.push(s.to_string());
            }

            let explicit_schema = match obj.get("schema") {
                None | Some(Value::Null) => None,
                Some(raw_schema) => Some(parse_schema_list(raw_schema, limits.max_columns)?),
            };

            let raw_rows = obj
                .get("rows")
                .and_then(Value::as_array)
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing rows."))?;
            if raw_rows.len() > limits.max_rows {
                return Err(SnapshotError::budget(
                    "row_budget",
                    "Dataset exceeds row budget.",
                ));
            }
            let mut rows = Vec::with_capacity(raw_rows.len());
            let mut estimated_mem: usize = raw_rows.len().saturating_mul(24);
            if estimated_mem > limits.max_memory_bytes {
                return Err(SnapshotError::budget(
                    "memory_budget",
                    "Dataset exceeds memory budget.",
                ));
            }
            for (idx, raw_row) in raw_rows.iter().enumerate() {
                let row_arr = raw_row.as_array().ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "Row must be JSON array.")
                })?;
                if row_arr.len() != columns.len() {
                    return Err(SnapshotError::invalid(
                        "row_width_mismatch",
                        "Dataset row/schema mismatch",
                    ));
                }
                estimated_mem = estimated_mem.saturating_add(row_arr.len().saturating_mul(24));
                if estimated_mem > limits.max_memory_bytes {
                    return Err(SnapshotError::budget(
                        "memory_budget",
                        "Dataset exceeds memory budget.",
                    ));
                }
                let mut cells = Vec::with_capacity(row_arr.len());
                for raw_cell in row_arr {
                    let cell = parse_cell(raw_cell, limits.max_cell_bytes)?;
                    estimated_mem = estimated_mem.saturating_add(cell.estimated_bytes());
                    if estimated_mem > limits.max_memory_bytes {
                        return Err(SnapshotError::budget(
                            "memory_budget",
                            "Dataset exceeds memory budget.",
                        ));
                    }
                    cells.push(cell);
                }
                rows.push(cells);
                if idx.is_multiple_of(256) {
                    deadline.check()?;
                }
            }
            drop(root);
            let result = prepare_snapshot_internal(
                &staging_dir,
                &columns,
                explicit_schema.as_deref(),
                &rows,
                &limits,
                &deadline,
            )?;
            serde_json::to_vec(&json!({
                "protocol": PROTOCOL_VERSION,
                "status": "ok",
                "schema": result.schema,
                "logical_content_sha256": result.logical_content_sha256,
                "row_count": result.row_count,
                "source_row_count": result.source_row_count,
                "file_name": result.file_name,
                "file_sha256": result.file_sha256,
                "file_bytes": result.file_bytes,
            }))
            .map_err(|_| SnapshotError::invalid("protocol_invalid", "Serialization failed."))?
        }
        "load" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "protocol"
                        | "op"
                        | "output_dir"
                        | "schema"
                        | "logical_content_sha256"
                        | "total_rows"
                        | "files"
                        | "limits"
                ) {
                    return Err(SnapshotError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let output_raw = obj
                .get("output_dir")
                .and_then(Value::as_str)
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing output_dir."))?;
            let output_dir = validate_staging_dir(output_raw)?;

            let raw_schema = obj
                .get("schema")
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing schema."))?;
            let schema = parse_schema_list(raw_schema, limits.max_columns)?;

            let logical_sha = obj
                .get("logical_content_sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "Missing logical_content_sha256.")
                })?
                .to_string();

            let total_rows = obj
                .get("total_rows")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Invalid total_rows."))?;

            let raw_files = obj
                .get("files")
                .and_then(Value::as_array)
                .ok_or_else(|| SnapshotError::invalid("protocol_invalid", "Missing files."))?;
            if raw_files.is_empty() {
                return Err(SnapshotError::invalid(
                    "files_required",
                    "Dataset manifest identity/schema/files required",
                ));
            }
            let mut files = Vec::with_capacity(raw_files.len());
            for item in raw_files {
                let fobj = item.as_object().ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "File entry must be object.")
                })?;
                for key in fobj.keys() {
                    if !matches!(key.as_str(), "path" | "sha256" | "bytes" | "rows") {
                        return Err(SnapshotError::invalid(
                            "protocol_invalid",
                            "Unexpected file entry key.",
                        ));
                    }
                }
                let path_raw = fobj.get("path").and_then(Value::as_str).ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "Missing file path.")
                })?;
                let path = validate_input_file_path(path_raw)?;
                let sha256 = fobj
                    .get("sha256")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        SnapshotError::invalid("protocol_invalid", "Missing file sha256.")
                    })?
                    .to_string();
                let fbytes = fobj.get("bytes").and_then(Value::as_u64).ok_or_else(|| {
                    SnapshotError::invalid("protocol_invalid", "Missing file bytes.")
                })?;
                let frows = fobj
                    .get("rows")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(|| {
                        SnapshotError::invalid("protocol_invalid", "Missing file rows.")
                    })?;
                files.push(LoadFileInput {
                    path,
                    sha256,
                    bytes: fbytes,
                    rows: frows,
                });
            }
            drop(root);
            let result = load_snapshot_internal(
                &output_dir,
                &schema,
                &logical_sha,
                total_rows,
                &files,
                &limits,
                &deadline,
            )?;
            serde_json::to_vec(&json!({
                "protocol": PROTOCOL_VERSION,
                "status": "ok",
                "schema": result.schema,
                "logical_content_sha256": result.logical_content_sha256,
                "row_count": result.row_count,
                "ipc_name": result.ipc_name,
                "ipc_sha256": result.ipc_sha256,
                "ipc_bytes": result.ipc_bytes,
            }))
            .map_err(|_| SnapshotError::invalid("protocol_invalid", "Serialization failed."))?
        }
        _ => {
            return Err(SnapshotError::unsupported(
                "unsupported_op",
                "Unsupported snapshot operation.",
            ));
        }
    };
    if bytes.len() > limits.max_output_bytes {
        return Err(SnapshotError::budget(
            "output_budget",
            "Snapshot output exceeds output byte budget.",
        ));
    }
    Ok(bytes)
}

pub fn process_bytes(input: &[u8]) -> Vec<u8> {
    match handle_request(input) {
        Ok(bytes) => bytes,
        Err(err) => render_error(&err),
    }
}
