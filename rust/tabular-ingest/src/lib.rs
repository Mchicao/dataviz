pub mod json_ingest;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use csv_core::{ReadFieldResult, ReaderBuilder, Terminator};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};
use std::collections::HashSet;
use std::fmt;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMPORT_ROWS: usize = 100_000;
pub const MAX_IMPORT_COLUMNS: usize = 128;
pub const MAX_IMPORT_SECONDS: u64 = 10;
pub const DEFAULT_MAX_CELL_BYTES: usize = 1_048_576;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
pub const DEFAULT_DEADLINE_MS: u64 = MAX_IMPORT_SECONDS * 1000;
const MAX_JSON_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    Budget,
    Invalid,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestError {
    pub kind: ErrorKind,
    pub code: &'static str,
    pub message: String,
}

impl IngestError {
    fn budget(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Budget,
            code,
            message: message.into(),
        }
    }

    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Invalid,
            code,
            message: message.into(),
        }
    }

    fn unsupported(code: &'static str, message: impl Into<String>) -> Self {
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
    String,
    Int64,
    Decimal,
    Boolean,
    Date,
}

impl PhysicalType {
    pub fn as_str(self) -> &'static str {
        match self {
            PhysicalType::String => "string",
            PhysicalType::Int64 => "int64",
            PhysicalType::Decimal => "decimal",
            PhysicalType::Boolean => "boolean",
            PhysicalType::Date => "date",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhysicalField {
    pub name: String,
    pub physical_type: PhysicalType,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_rows: usize,
    pub max_columns: usize,
    pub max_cell_bytes: usize,
    pub max_output_bytes: usize,
    pub deadline_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_IMPORT_BYTES,
            max_rows: MAX_IMPORT_ROWS,
            max_columns: MAX_IMPORT_COLUMNS,
            max_cell_bytes: DEFAULT_MAX_CELL_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            deadline_ms: DEFAULT_DEADLINE_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewResult {
    pub schema: Vec<PhysicalField>,
    pub row_count: usize,
    pub source_row_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellValue {
    Null,
    String(String),
    Int64(i64),
    Decimal(String),
    Boolean(bool),
    Date(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadResult {
    pub columns: Vec<String>,
    pub row_count: usize,
    pub source_row_count: usize,
    pub rows: Vec<Vec<CellValue>>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Deadline {
    started: std::time::Instant,
    limit_ms: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Deadline {
    fn start(limit_ms: u64) -> Self {
        Self {
            started: std::time::Instant::now(),
            limit_ms,
        }
    }

    fn check(&self) -> Result<(), IngestError> {
        if self.started.elapsed().as_millis() >= self.limit_ms as u128 {
            return Err(IngestError::budget(
                "deadline_exceeded",
                "CSV exceeds the import time budget.",
            ));
        }
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
struct Deadline;

#[cfg(target_arch = "wasm32")]
impl Deadline {
    fn start(_limit_ms: u64) -> Self {
        Self
    }

    fn check(&self) -> Result<(), IngestError> {
        Ok(())
    }
}

fn check_json_depth(bytes: &[u8]) -> Result<(), IngestError> {
    let mut depth: usize = 0;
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
            b'"' => in_str = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(IngestError::invalid(
                        "schema_invalid",
                        "JSON nesting depth exceeded.",
                    ));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_column_name(name: &str) -> Result<(), IngestError> {
    if name.trim().is_empty()
        || name.chars().count() > 128
        || name.chars().any(|ch| (ch as u32) < 32)
    {
        return Err(IngestError::invalid(
            "schema_invalid",
            "Invalid column name or nullability.",
        ));
    }
    Ok(())
}

pub fn validate_schema_value(
    raw: &Value,
    max_columns: usize,
) -> Result<Vec<PhysicalField>, IngestError> {
    let items = raw.as_array().ok_or_else(|| {
        IngestError::invalid("schema_invalid", "Between 1 and 128 columns are required.")
    })?;
    if items.is_empty() || items.len() > MAX_IMPORT_COLUMNS {
        return Err(IngestError::invalid(
            "schema_invalid",
            "Between 1 and 128 columns are required.",
        ));
    }
    if items.len() > max_columns {
        return Err(IngestError::budget(
            "column_budget",
            "CSV exceeds the import column budget.",
        ));
    }
    let mut fields = Vec::with_capacity(items.len());
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| IngestError::invalid("schema_invalid", "Invalid column schema."))?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "name" | "physical_type" | "nullable" | "precision" | "scale"
            ) {
                return Err(IngestError::invalid(
                    "schema_invalid",
                    "Invalid column schema.",
                ));
            }
        }
        let name = obj.get("name").and_then(Value::as_str).ok_or_else(|| {
            IngestError::invalid("schema_invalid", "Invalid column name or nullability.")
        })?;
        let nullable = obj
            .get("nullable")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                IngestError::invalid("schema_invalid", "Invalid column name or nullability.")
            })?;
        validate_column_name(name)?;
        let kind_str = obj
            .get("physical_type")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                IngestError::invalid("schema_invalid", "Unsupported CSV column type.")
            })?;
        let physical_type = match kind_str {
            "string" => PhysicalType::String,
            "int64" => PhysicalType::Int64,
            "decimal" => PhysicalType::Decimal,
            "boolean" => PhysicalType::Boolean,
            "date" => PhysicalType::Date,
            _ => {
                return Err(IngestError::invalid(
                    "schema_invalid",
                    "Unsupported CSV column type.",
                ));
            }
        };
        let (precision, scale) = if physical_type == PhysicalType::Decimal {
            let p = obj
                .get("precision")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    IngestError::invalid("schema_invalid", "Invalid decimal precision/scale.")
                })?;
            let s = obj.get("scale").and_then(Value::as_i64).ok_or_else(|| {
                IngestError::invalid("schema_invalid", "Invalid decimal precision/scale.")
            })?;
            if !(1..=38).contains(&p) || !(0..=p).contains(&s) {
                return Err(IngestError::invalid(
                    "schema_invalid",
                    "Invalid decimal precision/scale.",
                ));
            }
            (Some(p as u8), Some(s as u8))
        } else {
            if obj.get("precision").is_some_and(|v| !v.is_null())
                || obj.get("scale").is_some_and(|v| !v.is_null())
            {
                return Err(IngestError::invalid(
                    "schema_invalid",
                    "Only decimal fields declare precision/scale.",
                ));
            }
            (None, None)
        };
        let folded = dataviz_pycompat::casefold(name);
        if !seen.insert(folded) {
            return Err(IngestError::invalid(
                "schema_invalid",
                "Duplicate column names.",
            ));
        }
        fields.push(PhysicalField {
            name: name.to_string(),
            physical_type,
            nullable,
            precision,
            scale,
        });
    }
    Ok(fields)
}

fn validate_schema_for_read(
    raw: &Value,
    max_columns: usize,
) -> Result<Vec<PhysicalField>, IngestError> {
    let items = raw
        .as_array()
        .ok_or_else(|| IngestError::invalid("schema_invalid", "Invalid column schema."))?;
    if items.is_empty() || items.len() > MAX_IMPORT_COLUMNS {
        return Err(IngestError::invalid(
            "schema_invalid",
            "Between 1 and 128 columns are required.",
        ));
    }
    if items.len() > max_columns {
        return Err(IngestError::budget(
            "column_budget",
            "CSV exceeds the import column budget.",
        ));
    }
    for item in items {
        if let Some(kind) = item
            .as_object()
            .and_then(|obj| obj.get("physical_type"))
            .and_then(Value::as_str)
            && matches!(kind, "float64" | "timestamp")
        {
            return Err(IngestError::unsupported(
                "unsupported_type",
                "Unsupported CSV column type for native ingest.",
            ));
        }
    }
    validate_schema_value(raw, max_columns)
}

fn check_strict_header_quotes(header_slice: &[u8]) -> Result<(), IngestError> {
    let mut i = 0;
    let len = header_slice.len();
    loop {
        if i >= len {
            return Ok(());
        }
        if header_slice[i] == b'"' {
            i += 1;
            let mut closed = false;
            while i < len {
                if header_slice[i] == b'"' {
                    if i + 1 < len && header_slice[i + 1] == b'"' {
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if !closed {
                return Err(IngestError::invalid(
                    "csv_header_invalid",
                    "CSV header is invalid.",
                ));
            }
            if i < len {
                if header_slice[i] == b',' {
                    i += 1;
                    continue;
                }
                if header_slice[i] == b'\r' || header_slice[i] == b'\n' {
                    return Ok(());
                }
                return Err(IngestError::invalid(
                    "csv_header_invalid",
                    "CSV header is invalid.",
                ));
            }
            return Ok(());
        }
        while i < len
            && header_slice[i] != b','
            && header_slice[i] != b'\r'
            && header_slice[i] != b'\n'
        {
            i += 1;
        }
        if i < len && header_slice[i] == b',' {
            i += 1;
            continue;
        }
        return Ok(());
    }
}

fn build_csv_reader() -> csv_core::Reader {
    ReaderBuilder::new()
        .terminator(Terminator::CRLF)
        .quoting(true)
        .double_quote(true)
        .build()
}

fn read_record_csv_core(
    reader: &mut csv_core::Reader,
    data: &[u8],
    pos: &mut usize,
    max_columns: usize,
    max_cell_bytes: usize,
    fields_out: &mut Vec<(Vec<u8>, bool)>,
) -> Result<Option<(usize, usize, bool)>, IngestError> {
    fields_out.clear();
    if *pos >= data.len() {
        return Ok(None);
    }
    let record_start = *pos;
    let rest = &data[*pos..];
    let eol_len = if rest.starts_with(b"\r\n") {
        2
    } else if rest[0] == b'\n' || rest[0] == b'\r' {
        1
    } else {
        0
    };
    if eol_len > 0 {
        *pos += eol_len;
        *reader = build_csv_reader();
        fields_out.push((Vec::new(), false));
        return Ok(Some((record_start, *pos, true)));
    }
    let mut ended_with_newline = false;
    loop {
        let field_start = *pos;
        let was_quoted = field_start < data.len() && data[field_start] == b'"';
        let mut cell = Vec::new();
        let mut scratch = [0u8; 4096];
        loop {
            let input = if *pos < data.len() {
                &data[*pos..]
            } else {
                &[]
            };
            let (res, nin, nout) = reader.read_field(input, &mut scratch);
            *pos += nin;
            if nout > 0 {
                if cell.len() + nout > max_cell_bytes {
                    return Err(IngestError::budget(
                        "cell_budget",
                        "CSV cell exceeds the import cell byte budget.",
                    ));
                }
                cell.extend_from_slice(&scratch[..nout]);
            }
            match res {
                ReadFieldResult::InputEmpty => {
                    if *pos < data.len() {
                        continue;
                    }
                    let (eof_res, _, eof_nout) = reader.read_field(&[], &mut scratch);
                    if eof_nout > 0 {
                        if cell.len() + eof_nout > max_cell_bytes {
                            return Err(IngestError::budget(
                                "cell_budget",
                                "CSV cell exceeds the import cell byte budget.",
                            ));
                        }
                        cell.extend_from_slice(&scratch[..eof_nout]);
                    }
                    match eof_res {
                        ReadFieldResult::Field { record_end } => {
                            if fields_out.len() >= max_columns {
                                return Err(IngestError::budget(
                                    "column_budget",
                                    "CSV exceeds the import column budget.",
                                ));
                            }
                            if record_end && *pos > record_start {
                                let last = data[*pos - 1];
                                if last == b'\r' || last == b'\n' {
                                    ended_with_newline = true;
                                    if last == b'\r' && data.get(*pos) == Some(&b'\n') {
                                        *pos += 1;
                                    }
                                }
                            }
                            fields_out.push((cell, was_quoted));
                            if record_end {
                                *reader = build_csv_reader();
                                return Ok(Some((record_start, *pos, ended_with_newline)));
                            }
                            break;
                        }
                        ReadFieldResult::End => {
                            if fields_out.is_empty() && cell.is_empty() {
                                return Ok(None);
                            }
                            *reader = build_csv_reader();
                            return Ok(Some((record_start, *pos, ended_with_newline)));
                        }
                        ReadFieldResult::OutputFull => {
                            continue;
                        }
                        ReadFieldResult::InputEmpty => {
                            return Err(IngestError::invalid("csv_malformed", "CSV is malformed."));
                        }
                    }
                }
                ReadFieldResult::OutputFull => {
                    continue;
                }
                ReadFieldResult::Field { record_end } => {
                    if fields_out.len() >= max_columns {
                        return Err(IngestError::budget(
                            "column_budget",
                            "CSV exceeds the import column budget.",
                        ));
                    }
                    if record_end && *pos > field_start {
                        let last = data[*pos - 1];
                        if last == b'\r' || last == b'\n' {
                            ended_with_newline = true;
                            if last == b'\r' && data.get(*pos) == Some(&b'\n') {
                                *pos += 1;
                            }
                        }
                    }
                    fields_out.push((cell, was_quoted));
                    if record_end {
                        *reader = build_csv_reader();
                        return Ok(Some((record_start, *pos, ended_with_newline)));
                    }
                    break;
                }
                ReadFieldResult::End => {
                    if fields_out.is_empty() && cell.is_empty() {
                        return Ok(None);
                    }
                    *reader = build_csv_reader();
                    return Ok(Some((record_start, *pos, ended_with_newline)));
                }
            }
        }
    }
}

fn parse_int64(raw: &str) -> Result<i64, IngestError> {
    let trimmed = raw.trim_matches(|c: char| matches!(c, ' ' | '\t'));
    if trimmed.is_empty() || trimmed.starts_with('+') {
        return Err(IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    trimmed.parse::<i64>().map_err(|_| {
        IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })
}

fn parse_boolean(raw: &str) -> Result<bool, IngestError> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )),
    }
}

fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_date(raw: &str) -> Result<String, IngestError> {
    let trimmed = raw.trim_matches(|c: char| matches!(c, ' ' | '\t'));
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    let year: u16 = trimmed[0..4].parse().map_err(|_| {
        IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })?;
    let month: u8 = trimmed[5..7].parse().map_err(|_| {
        IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })?;
    let day: u8 = trimmed[8..10].parse().map_err(|_| {
        IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })?;
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return Err(IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_decimal(raw: &str, precision: u8, scale: u8) -> Result<String, IngestError> {
    let err = || {
        IngestError::invalid(
            "csv_coercion_error",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    };
    let trimmed = raw.trim_matches(|c: char| matches!(c, ' ' | '\t'));
    if trimmed.is_empty() {
        return Err(err());
    }
    let (neg, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('+') {
        (false, r)
    } else {
        (false, trimmed)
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
    let exp: i32 = match exp_part {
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
    let int_trimmed = int_digits.trim_start_matches('0');
    let frac_trimmed = frac_digits.trim_end_matches('0');
    if int_trimmed.is_empty() && frac_trimmed.is_empty() {
        if scale == 0 {
            return Ok("0".to_string());
        }
        let mut zero = String::with_capacity(2 + scale as usize);
        zero.push_str("0.");
        for _ in 0..scale {
            zero.push('0');
        }
        return Ok(zero);
    }
    let sig_frac_len = i32::try_from(frac_trimmed.len()).map_err(|_| err())?;
    let significant_int = if frac_trimmed.is_empty() {
        int_trimmed.trim_end_matches('0')
    } else {
        int_trimmed
    };
    let integer_zeros =
        i32::try_from(int_trimmed.len() - significant_int.len()).map_err(|_| err())?;
    let int_trimmed = significant_int;
    let effective_exp = exp
        .checked_sub(sig_frac_len)
        .and_then(|value| value.checked_add(integer_zeros))
        .ok_or_else(err)?;
    let target_exp = -(scale as i32);
    if effective_exp < target_exp {
        return Err(err());
    }
    let shift = u32::try_from(effective_exp - target_exp).map_err(|_| err())?;
    let limit = 10_u128.pow(precision as u32);
    let mut coeff: u128 = 0;
    for &b in int_trimmed.as_bytes() {
        coeff = coeff
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as u128))
            .ok_or_else(err)?;
        if coeff >= limit {
            return Err(err());
        }
    }
    if int_trimmed.is_empty() {
        let leading_frac_zeros = frac_trimmed.len() - frac_trimmed.trim_start_matches('0').len();
        let nz = &frac_trimmed[leading_frac_zeros..];
        for &b in nz.as_bytes() {
            coeff = coeff
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u128))
                .ok_or_else(err)?;
            if coeff >= limit {
                return Err(err());
            }
        }
    } else {
        for &b in frac_trimmed.as_bytes() {
            coeff = coeff
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u128))
                .ok_or_else(err)?;
            if coeff >= limit {
                return Err(err());
            }
        }
    }
    for _ in 0..shift {
        coeff = coeff.checked_mul(10).ok_or_else(err)?;
        if coeff >= limit {
            return Err(err());
        }
    }
    let sign = if neg && coeff != 0 { "-" } else { "" };
    if scale == 0 {
        return Ok(format!("{sign}{coeff}"));
    }
    let div = 10_u128.pow(scale as u32);
    let whole = coeff / div;
    let frac = coeff % div;
    let width = scale as usize;
    Ok(format!("{sign}{whole}.{frac:0width$}"))
}

fn coerce_cell(
    field: &PhysicalField,
    bytes: &[u8],
    was_quoted: bool,
) -> Result<CellValue, IngestError> {
    if !was_quoted && bytes.is_empty() {
        if !field.nullable {
            return Err(IngestError::invalid(
                "csv_nullability_error",
                format!("Non-nullable field {:?}", field.name),
            ));
        }
        return Ok(CellValue::Null);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains values incompatible with the source schema.",
        )
    })?;
    if was_quoted && bytes.is_empty() {
        return match field.physical_type {
            PhysicalType::String => Ok(CellValue::String(String::new())),
            _ => Err(IngestError::invalid(
                "csv_coercion_error",
                "CSV is malformed or contains values incompatible with the source schema.",
            )),
        };
    }
    match field.physical_type {
        PhysicalType::String => Ok(CellValue::String(text.to_string())),
        PhysicalType::Int64 => Ok(CellValue::Int64(parse_int64(text)?)),
        PhysicalType::Decimal => {
            let precision = field.precision.ok_or_else(|| {
                IngestError::invalid("schema_invalid", "Invalid decimal precision/scale.")
            })?;
            let scale = field.scale.ok_or_else(|| {
                IngestError::invalid("schema_invalid", "Invalid decimal precision/scale.")
            })?;
            Ok(CellValue::Decimal(parse_decimal(text, precision, scale)?))
        }
        PhysicalType::Boolean => Ok(CellValue::Boolean(parse_boolean(text)?)),
        PhysicalType::Date => Ok(CellValue::Date(parse_date(text)?)),
    }
}

fn prepare_utf8_body<'a>(body: &'a [u8], limits: &Limits) -> Result<&'a [u8], IngestError> {
    if body.len() > limits.max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "CSV exceeds the import byte budget.",
        ));
    }
    let stripped = body.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(body);
    if std::str::from_utf8(stripped).is_err() {
        return Err(IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains invalid UTF-8.",
        ));
    }
    Ok(stripped)
}

fn estimate_cell_json_bytes(cell: &CellValue) -> usize {
    match cell {
        CellValue::Null => 4,
        CellValue::Boolean(true) => 28,
        CellValue::Boolean(false) => 29,
        CellValue::String(s) => 28 + s.len(),
        CellValue::Int64(_) => 48,
        CellValue::Decimal(s) => 30 + s.len(),
        CellValue::Date(_) => 37,
    }
}

pub fn preview_csv_bytes(body: &[u8], limits: &Limits) -> Result<PreviewResult, IngestError> {
    if body.is_empty() || body.len() > limits.max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "CSV exceeds the import byte budget or is empty.",
        ));
    }
    let deadline = Deadline::start(limits.deadline_ms);
    let data = prepare_utf8_body(body, limits)?;
    if data.is_empty() {
        return Err(IngestError::invalid(
            "csv_header_invalid",
            "CSV header is invalid.",
        ));
    }
    let mut reader = build_csv_reader();
    let mut pos = 0;
    let mut raw_fields = Vec::new();
    let Some((hdr_start, hdr_end, hdr_nl)) = read_record_csv_core(
        &mut reader,
        data,
        &mut pos,
        limits.max_columns,
        limits.max_cell_bytes,
        &mut raw_fields,
    )?
    else {
        return Err(IngestError::invalid(
            "csv_header_invalid",
            "CSV header is invalid.",
        ));
    };
    check_strict_header_quotes(&data[hdr_start..hdr_end])?;
    let hdr_slice = &data[hdr_start..hdr_end];
    if hdr_slice.ends_with(b"\r") && !hdr_slice.ends_with(b"\r\n") {
        let line_end = data[hdr_end..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(data.len(), |offset| hdr_end + offset);
        if data[hdr_end..line_end].iter().any(|&b| b != b'\r') {
            return Err(IngestError::invalid(
                "csv_header_invalid",
                "CSV header is invalid.",
            ));
        }
    }
    let mut raw_schema = Vec::with_capacity(raw_fields.len());
    for (bytes, _) in &raw_fields {
        let name = std::str::from_utf8(bytes)
            .map_err(|_| IngestError::invalid("csv_header_invalid", "CSV header is invalid."))?;
        raw_schema.push(json!({
            "name": name,
            "physical_type": "string",
            "nullable": true,
        }));
    }
    let schema = validate_schema_value(&Value::Array(raw_schema), limits.max_columns)?;
    if !hdr_nl {
        return Err(IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    let col_count = schema.len();
    let mut row_count = 0usize;
    while let Some((rec_start, rec_end, _)) = read_record_csv_core(
        &mut reader,
        data,
        &mut pos,
        limits.max_columns,
        limits.max_cell_bytes,
        &mut raw_fields,
    )? {
        if raw_fields.len() == 1
            && !raw_fields[0].1
            && raw_fields[0].0.is_empty()
            && matches!(&data[rec_start..rec_end], b"\n" | b"\r\n" | b"\r")
        {
            row_count += 1;
        } else {
            if raw_fields.len() != col_count {
                return Err(IngestError::invalid(
                    "csv_malformed",
                    "CSV is malformed or contains values incompatible with the source schema.",
                ));
            }
            row_count += 1;
        }
        if row_count > limits.max_rows {
            return Err(IngestError::budget(
                "row_budget",
                "CSV exceeds the import row or time budget.",
            ));
        }
        if row_count.is_multiple_of(256) {
            deadline.check()?;
        }
    }
    deadline.check()?;
    Ok(PreviewResult {
        schema,
        row_count,
        source_row_count: row_count,
    })
}

pub fn read_csv_bytes(
    body: &[u8],
    schema: &[PhysicalField],
    limits: &Limits,
) -> Result<ReadResult, IngestError> {
    let mut rows = Vec::new();
    let count = visit_csv_rows(body, schema, limits, |row| {
        rows.push(row);
        Ok(())
    })?;
    Ok(ReadResult {
        columns: schema.iter().map(|f| f.name.clone()).collect(),
        row_count: count,
        source_row_count: count,
        rows,
    })
}

pub fn visit_csv_rows(
    body: &[u8],
    schema: &[PhysicalField],
    limits: &Limits,
    mut visit: impl FnMut(Vec<CellValue>) -> Result<(), IngestError>,
) -> Result<usize, IngestError> {
    if body.is_empty() {
        return Err(IngestError::invalid("csv_empty", "CSV is empty."));
    }
    if body.len() > limits.max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "CSV exceeds the import byte budget.",
        ));
    }
    if schema.is_empty() || schema.len() > MAX_IMPORT_COLUMNS {
        return Err(IngestError::invalid(
            "schema_invalid",
            "Between 1 and 128 columns are required.",
        ));
    }
    if schema.len() > limits.max_columns {
        return Err(IngestError::budget(
            "column_budget",
            "CSV exceeds the import column budget.",
        ));
    }
    let deadline = Deadline::start(limits.deadline_ms);
    let data = prepare_utf8_body(body, limits)?;
    if data.is_empty() {
        return Err(IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    let mut reader = build_csv_reader();
    let mut pos = 0;
    let mut raw_fields = Vec::new();
    let Some((_, _, hdr_nl)) = read_record_csv_core(
        &mut reader,
        data,
        &mut pos,
        limits.max_columns,
        limits.max_cell_bytes,
        &mut raw_fields,
    )?
    else {
        return Err(IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    };
    if !hdr_nl {
        return Err(IngestError::invalid(
            "csv_malformed",
            "CSV is malformed or contains values incompatible with the source schema.",
        ));
    }
    if raw_fields.len() != schema.len() {
        return Err(IngestError::invalid(
            "csv_schema_mismatch",
            "CSV columns must exactly match the managed source schema and order.",
        ));
    }
    for (idx, field) in schema.iter().enumerate() {
        let header_name = std::str::from_utf8(&raw_fields[idx].0)
            .map_err(|_| IngestError::invalid("csv_malformed", "CSV header is invalid."))?;
        if header_name != field.name {
            return Err(IngestError::invalid(
                "csv_schema_mismatch",
                "CSV columns must exactly match the managed source schema and order.",
            ));
        }
    }
    let mut count = 0usize;
    let mut estimated_output = 256usize;
    let col_count = schema.len();
    while let Some((rec_start, rec_end, _)) = read_record_csv_core(
        &mut reader,
        data,
        &mut pos,
        limits.max_columns,
        limits.max_cell_bytes,
        &mut raw_fields,
    )? {
        let is_blank_line = raw_fields.len() == 1
            && !raw_fields[0].1
            && raw_fields[0].0.is_empty()
            && matches!(&data[rec_start..rec_end], b"\n" | b"\r\n" | b"\r");
        if count >= limits.max_rows {
            return Err(IngestError::budget(
                "row_budget",
                "CSV exceeds the import row or time budget.",
            ));
        }
        let mut row = Vec::with_capacity(col_count);
        if is_blank_line {
            for field in schema {
                if !field.nullable {
                    return Err(IngestError::invalid(
                        "csv_nullability_error",
                        format!("Non-nullable field {:?}", field.name),
                    ));
                }
                estimated_output += 5;
                row.push(CellValue::Null);
            }
        } else {
            if raw_fields.len() != col_count {
                return Err(IngestError::invalid(
                    "csv_malformed",
                    "CSV is malformed or contains values incompatible with the source schema.",
                ));
            }
            for (field, (bytes, was_quoted)) in schema.iter().zip(raw_fields.iter()) {
                let cell = coerce_cell(field, bytes, *was_quoted)?;
                estimated_output += estimate_cell_json_bytes(&cell) + 1;
                row.push(cell);
            }
        }
        if estimated_output > limits.max_output_bytes {
            return Err(IngestError::budget(
                "output_budget",
                "CSV output exceeds the output byte budget.",
            ));
        }
        visit(row)?;
        count += 1;
        if count.is_multiple_of(256) {
            deadline.check()?;
        }
    }
    deadline.check()?;
    Ok(count)
}

fn parse_limits(obj: Option<&Map<String, Value>>) -> Result<Limits, IngestError> {
    let mut limits = Limits::default();
    let Some(map) = obj else {
        return Ok(limits);
    };
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "max_bytes"
                | "max_rows"
                | "max_columns"
                | "max_cell_bytes"
                | "max_output_bytes"
                | "deadline_ms"
        ) {
            return Err(IngestError::invalid(
                "protocol_invalid",
                "Invalid limits field.",
            ));
        }
    }
    if let Some(v) = map.get("max_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid max_bytes."))?;
        if n == 0 || n > MAX_IMPORT_BYTES {
            return Err(IngestError::budget("byte_budget", "Invalid max_bytes."));
        }
        limits.max_bytes = n;
    }
    if let Some(v) = map.get("max_rows") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid max_rows."))?;
        if n > MAX_IMPORT_ROWS {
            return Err(IngestError::budget("row_budget", "Invalid max_rows."));
        }
        limits.max_rows = n;
    }
    if let Some(v) = map.get("max_columns") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid max_columns."))?;
        if n == 0 || n > MAX_IMPORT_COLUMNS {
            return Err(IngestError::budget("column_budget", "Invalid max_columns."));
        }
        limits.max_columns = n;
    }
    if let Some(v) = map.get("max_cell_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid max_cell_bytes."))?;
        if n == 0 || n > MAX_IMPORT_BYTES {
            return Err(IngestError::budget(
                "cell_budget",
                "Invalid max_cell_bytes.",
            ));
        }
        limits.max_cell_bytes = n;
    }
    if let Some(v) = map.get("max_output_bytes") {
        let n = v
            .as_u64()
            .and_then(|x| usize::try_from(x).ok())
            .ok_or_else(|| IngestError::invalid("protocol_invalid", "Invalid max_output_bytes."))?;
        if !(128..=DEFAULT_MAX_OUTPUT_BYTES).contains(&n) {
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

fn decode_body_base64(value: Option<&Value>, max_bytes: usize) -> Result<Vec<u8>, IngestError> {
    let encoded = value
        .and_then(Value::as_str)
        .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing body_base64."))?;
    let max_encoded_len = max_bytes.div_ceil(3) * 4;
    if encoded.len() > max_encoded_len {
        return Err(IngestError::budget(
            "byte_budget",
            "CSV exceeds the import byte budget.",
        ));
    }
    let decoded = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| IngestError::invalid("protocol_invalid", "Invalid body_base64."))?;
    if decoded.len() > max_bytes {
        return Err(IngestError::budget(
            "byte_budget",
            "CSV exceeds the import byte budget.",
        ));
    }
    Ok(decoded)
}

fn encode_cell(cell: &CellValue) -> Value {
    match cell {
        CellValue::Null => Value::Null,
        CellValue::String(s) => json!({"type": "string", "value": s}),
        CellValue::Int64(n) => json!({"type": "int64", "value": n.to_string()}),
        CellValue::Decimal(s) => json!({"type": "decimal", "value": s}),
        CellValue::Boolean(b) => json!({"type": "boolean", "value": b}),
        CellValue::Date(s) => json!({"type": "date", "value": s}),
    }
}

fn render_error(err: &IngestError) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "protocol": PROTOCOL_VERSION,
        "status": err.status_str(),
        "code": err.code,
        "message": err.message,
    }))
    .unwrap_or_else(|_| b"{\"protocol\":1,\"status\":\"invalid\",\"code\":\"protocol_invalid\",\"message\":\"error\"}".to_vec())
}

struct StrictJsonSeed;

impl<'de> DeserializeSeed<'de> for StrictJsonSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictJsonVisitor)
    }
}

struct StrictJsonVisitor;

impl<'de> Visitor<'de> for StrictJsonVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a valid JSON value without duplicate keys")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E>
    where
        E: de::Error,
    {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("non-finite float"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        StrictJsonSeed.deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(StrictJsonSeed)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut obj = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if obj.contains_key(&key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            let val = map.next_value_seed(StrictJsonSeed)?;
            obj.insert(key, val);
        }
        Ok(Value::Object(obj))
    }
}

fn parse_strict_request_json(input: &[u8]) -> Result<Value, IngestError> {
    let mut de = serde_json::Deserializer::from_slice(input);
    let value = StrictJsonSeed
        .deserialize(&mut de)
        .map_err(|_| IngestError::invalid("protocol_invalid", "Invalid JSON request."))?;
    de.end()
        .map_err(|_| IngestError::invalid("protocol_invalid", "Invalid JSON request."))?;
    Ok(value)
}

fn handle_request(input: &[u8]) -> Result<Vec<u8>, IngestError> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err(IngestError::budget(
            "request_budget",
            "Request exceeds input byte budget.",
        ));
    }
    check_json_depth(input)?;
    let root = parse_strict_request_json(input)?;
    let obj = root.as_object().ok_or_else(|| {
        IngestError::invalid("protocol_invalid", "Request must be a JSON object.")
    })?;
    let protocol = obj
        .get("protocol")
        .and_then(Value::as_u64)
        .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing protocol version."))?;
    if protocol != PROTOCOL_VERSION as u64 {
        return Err(IngestError::unsupported(
            "unsupported_protocol",
            "Unsupported protocol version.",
        ));
    }
    let op = obj
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing operation."))?;
    let limits_obj =
        match obj.get("limits") {
            None => None,
            Some(v) => Some(v.as_object().ok_or_else(|| {
                IngestError::invalid("protocol_invalid", "Invalid limits object.")
            })?),
        };
    let (bytes, max_output_bytes, output_budget_msg) = match op {
        "validate_schema" => {
            let limits = parse_limits(limits_obj)?;
            for key in obj.keys() {
                if !matches!(key.as_str(), "protocol" | "op" | "schema" | "limits") {
                    return Err(IngestError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let raw_schema = obj
                .get("schema")
                .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing schema."))?;
            let fields = validate_schema_value(raw_schema, limits.max_columns)?;
            let out = serde_json::to_vec(&json!({
                "protocol": PROTOCOL_VERSION,
                "status": "ok",
                "schema": fields,
            }))
            .map_err(|_| IngestError::invalid("protocol_invalid", "Serialization failed."))?;
            (
                out,
                limits.max_output_bytes,
                "CSV output exceeds the output byte budget.",
            )
        }
        "preview_csv" => {
            let limits = parse_limits(limits_obj)?;
            for key in obj.keys() {
                if !matches!(key.as_str(), "protocol" | "op" | "body_base64" | "limits") {
                    return Err(IngestError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let body = decode_body_base64(obj.get("body_base64"), limits.max_bytes)?;
            let preview = preview_csv_bytes(&body, &limits)?;
            let out = serde_json::to_vec(&json!({
                "protocol": PROTOCOL_VERSION,
                "status": "ok",
                "schema": preview.schema,
                "row_count": preview.row_count,
                "source_row_count": preview.source_row_count,
            }))
            .map_err(|_| IngestError::invalid("protocol_invalid", "Serialization failed."))?;
            (
                out,
                limits.max_output_bytes,
                "CSV output exceeds the output byte budget.",
            )
        }
        "read_csv" => {
            let limits = parse_limits(limits_obj)?;
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "protocol" | "op" | "body_base64" | "schema" | "limits"
                ) {
                    return Err(IngestError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let raw_schema = obj
                .get("schema")
                .ok_or_else(|| IngestError::invalid("protocol_invalid", "Missing schema."))?;
            let schema = validate_schema_for_read(raw_schema, limits.max_columns)?;
            let body = decode_body_base64(obj.get("body_base64"), limits.max_bytes)?;
            let result = read_csv_bytes(&body, &schema, &limits)?;
            let rows_json: Vec<Vec<Value>> = result
                .rows
                .iter()
                .map(|row| row.iter().map(encode_cell).collect())
                .collect();
            let out = serde_json::to_vec(&json!({
                "protocol": PROTOCOL_VERSION,
                "status": "ok",
                "columns": result.columns,
                "row_count": result.row_count,
                "source_row_count": result.source_row_count,
                "rows": rows_json,
            }))
            .map_err(|_| IngestError::invalid("protocol_invalid", "Serialization failed."))?;
            (
                out,
                limits.max_output_bytes,
                "CSV output exceeds the output byte budget.",
            )
        }
        "prepare_json" => {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "protocol"
                        | "op"
                        | "json_version"
                        | "body_base64"
                        | "include_values"
                        | "limits"
                ) {
                    return Err(IngestError::invalid(
                        "protocol_invalid",
                        "Unexpected request key.",
                    ));
                }
            }
            let json_version =
                obj.get("json_version")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        IngestError::invalid("protocol_invalid", "Missing or invalid json_version.")
                    })?;
            if json_version != json_ingest::JSON_PROTOCOL_VERSION as u64 {
                return Err(IngestError::unsupported(
                    "unsupported_json_version",
                    "Unsupported JSON protocol version.",
                ));
            }
            let include_values = obj
                .get("include_values")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    IngestError::invalid("protocol_invalid", "Missing or invalid include_values.")
                })?;
            let json_limits = json_ingest::parse_json_limits(limits_obj)?;
            let body = json_ingest::decode_json_body_base64(
                obj.get("body_base64"),
                json_limits.max_bytes,
            )?;
            let out = json_ingest::prepare_json_response(&body, include_values, &json_limits)?;
            (
                out,
                json_limits.max_output_bytes,
                "JSON output exceeds the output byte budget.",
            )
        }
        _ => {
            return Err(IngestError::unsupported(
                "unsupported_op",
                "Unsupported tabular ingest operation.",
            ));
        }
    };
    if bytes.len() > max_output_bytes {
        return Err(IngestError::budget("output_budget", output_budget_msg));
    }
    Ok(bytes)
}

pub fn process_bytes(input: &[u8]) -> Vec<u8> {
    match handle_request(input) {
        Ok(bytes) => bytes,
        Err(err) => render_error(&err),
    }
}
