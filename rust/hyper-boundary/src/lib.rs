use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "embedded")]
pub mod embedded;

pub const NULL_TOKEN: char = '\u{0}';
pub const FIELD_SEPARATOR: char = '\u{1f}';

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MType {
    Int64,
    Number,
    Text,
    Logical,
    Date,
    Datetime,
}

impl MType {
    pub fn parse(raw: &str) -> Result<MType, BoundaryError> {
        match raw.trim() {
            "Int64.Type" => Ok(MType::Int64),
            "type number" => Ok(MType::Number),
            "type text" => Ok(MType::Text),
            "type logical" => Ok(MType::Logical),
            "type date" => Ok(MType::Date),
            "type datetime" => Ok(MType::Datetime),
            other => Err(BoundaryError::UnknownMType(other.to_string())),
        }
    }

    fn empty_means_null(self) -> bool {
        !matches!(self, MType::Text)
    }
}

impl fmt::Display for MType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            MType::Int64 => "Int64.Type",
            MType::Number => "type number",
            MType::Text => "type text",
            MType::Logical => "type logical",
            MType::Date => "type date",
            MType::Datetime => "type datetime",
        };
        f.write_str(text)
    }
}

#[derive(Debug)]
pub enum BoundaryError {
    UnknownMType(String),
    MissingCsvSource,
    MissingColumnTypes,
    InvalidColumnName(String),
    InvalidRecordLength {
        expected: usize,
        actual: usize,
    },
    OutputIsInput(PathBuf),
    CsvPathMismatch {
        m_path: String,
        actual: String,
    },
    HeaderMismatch {
        m_columns: Vec<String>,
        csv_header: Vec<String>,
    },
    BadInt {
        column: String,
        value: String,
    },
    BadNumber {
        column: String,
        value: String,
    },
    BadBool {
        column: String,
        value: String,
    },
    BadDate {
        column: String,
        value: String,
    },
    MissingColumn {
        column: String,
    },
    Csv(csv::Error),
    Io(std::io::Error),
}

impl fmt::Display for BoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BoundaryError::UnknownMType(raw) => write!(f, "unknown M type token: {raw:?}"),
            BoundaryError::MissingCsvSource => {
                write!(f, "M expression declares no File.Contents source")
            }
            BoundaryError::MissingColumnTypes => {
                write!(
                    f,
                    "M expression declares no Table.TransformColumnTypes types"
                )
            }
            BoundaryError::InvalidColumnName(name) => {
                write!(f, "empty or duplicate column name: {name:?}")
            }
            BoundaryError::InvalidRecordLength { expected, actual } => {
                write!(f, "CSV record has {actual} cells; expected {expected}")
            }
            BoundaryError::OutputIsInput(path) => write!(
                f,
                "normalized output names an input file: {}",
                path.display()
            ),
            BoundaryError::CsvPathMismatch { m_path, actual } => {
                write!(
                    f,
                    "M File.Contents path {m_path:?} does not name CSV {actual:?}"
                )
            }
            BoundaryError::HeaderMismatch {
                m_columns,
                csv_header,
            } => {
                write!(
                    f,
                    "M columns {m_columns:?} do not match CSV header {csv_header:?}"
                )
            }
            BoundaryError::BadInt { column, value } => {
                write!(f, "column {column:?}: not an Int64 value: {value:?}")
            }
            BoundaryError::BadNumber { column, value } => {
                write!(f, "column {column:?}: not an f64 value: {value:?}")
            }
            BoundaryError::BadBool { column, value } => {
                write!(f, "column {column:?}: not a logical value: {value:?}")
            }
            BoundaryError::BadDate { column, value } => {
                write!(f, "column {column:?}: not an ISO date: {value:?}")
            }
            BoundaryError::MissingColumn { column } => {
                write!(f, "CSV record lacks column {column:?}")
            }
            BoundaryError::Csv(err) => write!(f, "CSV boundary read failed: {err}"),
            BoundaryError::Io(err) => write!(f, "normalized stream write failed: {err}"),
        }
    }
}

impl std::error::Error for BoundaryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BoundaryError::Csv(err) => Some(err),
            BoundaryError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<csv::Error> for BoundaryError {
    fn from(err: csv::Error) -> Self {
        BoundaryError::Csv(err)
    }
}

impl From<std::io::Error> for BoundaryError {
    fn from(err: std::io::Error) -> Self {
        BoundaryError::Io(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MExpression {
    pub csv_path: String,
    pub columns: Vec<(String, MType)>,
}

pub fn parse_m_expression(text: &str) -> Result<MExpression, BoundaryError> {
    Ok(MExpression {
        csv_path: extract_file_contents_path(text)?,
        columns: extract_transform_column_types(text)?,
    })
}

fn read_m_quoted(input: &str) -> Option<(String, &str)> {
    let mut rest = input.strip_prefix('"')?;
    let mut out = String::new();
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == '"' {
            match rest.strip_prefix('"') {
                Some(after_escape) => {
                    out.push('"');
                    rest = after_escape;
                }
                None => return Some((out, rest)),
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn extract_file_contents_path(text: &str) -> Result<String, BoundaryError> {
    const MARKER: &str = "File.Contents(";
    let start = find_m_call(text, MARKER).ok_or(BoundaryError::MissingCsvSource)?;
    let (path, rest) = read_m_quoted(start.trim_start()).ok_or(BoundaryError::MissingCsvSource)?;
    if !rest.trim_start().starts_with(')') {
        return Err(BoundaryError::MissingCsvSource);
    }
    Ok(path)
}

fn find_m_call<'a>(mut text: &'a str, marker: &str) -> Option<&'a str> {
    while !text.is_empty() {
        if let Some(rest) = text.strip_prefix(marker) {
            return Some(rest);
        }
        if text.starts_with('"') {
            text = read_m_quoted(text)?.1;
        } else {
            text = &text[text.chars().next()?.len_utf8()..];
        }
    }
    None
}

fn extract_transform_column_types(text: &str) -> Result<Vec<(String, MType)>, BoundaryError> {
    const MARKER: &str = "Table.TransformColumnTypes(";
    let Some(rest) = find_m_call(text, MARKER) else {
        return Ok(Vec::new());
    };
    let mut cursor = &rest[rest.find('{').ok_or(BoundaryError::MissingColumnTypes)? + 1..];
    let mut columns = Vec::new();
    loop {
        cursor = cursor.trim_start();
        if let Some(after) = cursor.strip_prefix('{') {
            cursor = after.trim_start();
        } else if let Some(after) = cursor.strip_prefix('}') {
            let mut after = after.trim_start();
            if let Some(culture) = after.strip_prefix(',') {
                after = read_m_quoted(culture.trim_start())
                    .ok_or(BoundaryError::MissingColumnTypes)?
                    .1
                    .trim_start();
            }
            if !after.starts_with(')') {
                return Err(BoundaryError::MissingColumnTypes);
            }
            break;
        } else {
            return Err(BoundaryError::MissingColumnTypes);
        }
        let (name, after_name) = read_m_quoted(cursor).ok_or(BoundaryError::MissingColumnTypes)?;
        cursor = after_name.trim_start();
        cursor = cursor
            .strip_prefix(',')
            .ok_or(BoundaryError::MissingColumnTypes)?
            .trim_start();
        let type_end = cursor.find('}').ok_or(BoundaryError::MissingColumnTypes)?;
        let m_type = MType::parse(cursor[..type_end].trim())?;
        columns.push((name, m_type));
        cursor = cursor[type_end + 1..].trim_start();
        if let Some(after_comma) = cursor.strip_prefix(',') {
            cursor = after_comma.trim_start();
            if !cursor.starts_with('{') {
                return Err(BoundaryError::MissingColumnTypes);
            }
        } else if !cursor.starts_with('}') {
            return Err(BoundaryError::MissingColumnTypes);
        }
    }
    validate_columns(&columns)?;
    Ok(columns)
}

fn validate_columns(columns: &[(String, MType)]) -> Result<(), BoundaryError> {
    let mut names = HashSet::with_capacity(columns.len());
    for (name, _) in columns {
        if name.is_empty() || !names.insert(name) {
            return Err(BoundaryError::InvalidColumnName(name.clone()));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    pub columns: Vec<(String, MType)>,
}

impl Schema {
    pub fn from_pairs(columns: Vec<(String, MType)>) -> Schema {
        Schema { columns }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityReport {
    pub row_count: usize,
    pub fnv1a64: u64,
}

pub fn fnv1a64_update(state: u64, bytes: &[u8]) -> u64 {
    let mut hash = state;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    fnv1a64_update(FNV_OFFSET_BASIS, bytes)
}

pub fn normalize_csv_typed<R: std::io::Read, W: Write>(
    reader: &mut csv::Reader<R>,
    schema: &Schema,
    mut out: W,
) -> Result<ParityReport, BoundaryError> {
    validate_columns(&schema.columns)?;
    let header = reader.headers()?.clone();
    let m_names: Vec<&str> = schema
        .columns
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    let csv_names: Vec<&str> = header.iter().collect();
    if m_names != csv_names {
        return Err(BoundaryError::HeaderMismatch {
            m_columns: m_names.iter().map(|name| name.to_string()).collect(),
            csv_header: csv_names.iter().map(|name| name.to_string()).collect(),
        });
    }
    let mut hash = FNV_OFFSET_BASIS;
    let mut row_count = 0usize;
    for record in reader.records() {
        let record = record?;
        if record.len() != schema.columns.len() {
            return Err(BoundaryError::InvalidRecordLength {
                expected: schema.columns.len(),
                actual: record.len(),
            });
        }
        let mut line = row_count.to_string();
        for (raw, (name, m_type)) in record.iter().zip(&schema.columns) {
            line.push(FIELD_SEPARATOR);
            line.push_str(&normalize_cell(raw, *m_type, name)?);
        }
        line.push('\n');
        let bytes = line.as_bytes();
        out.write_all(bytes)?;
        hash = fnv1a64_update(hash, bytes);
        row_count += 1;
    }
    out.flush()?;
    Ok(ParityReport {
        row_count,
        fnv1a64: hash,
    })
}

fn normalize_cell(raw: &str, m_type: MType, column: &str) -> Result<String, BoundaryError> {
    if raw.is_empty() && m_type.empty_means_null() {
        return Ok(NULL_TOKEN.to_string());
    }
    match m_type {
        MType::Int64 => raw
            .parse::<i64>()
            .map(|value| value.to_string())
            .map_err(|_| BoundaryError::BadInt {
                column: column.to_string(),
                value: raw.to_string(),
            }),
        MType::Number => raw
            .parse::<f64>()
            .map(|value| format!("{:016X}", value.to_bits()))
            .map_err(|_| BoundaryError::BadNumber {
                column: column.to_string(),
                value: raw.to_string(),
            }),
        MType::Logical => match raw {
            "True" => Ok("true".to_string()),
            "False" => Ok("false".to_string()),
            _ => Err(BoundaryError::BadBool {
                column: column.to_string(),
                value: raw.to_string(),
            }),
        },
        MType::Date => {
            if is_iso_date(raw) {
                Ok(raw.to_string())
            } else {
                Err(BoundaryError::BadDate {
                    column: column.to_string(),
                    value: raw.to_string(),
                })
            }
        }
        MType::Datetime => {
            let (date_part, _) = raw.split_once([' ', 'T']).unwrap_or((raw, ""));
            if is_iso_date(date_part) {
                Ok(raw.to_string())
            } else {
                Err(BoundaryError::BadDate {
                    column: column.to_string(),
                    value: raw.to_string(),
                })
            }
        }
        MType::Text => Ok(raw.to_string()),
    }
}

fn is_iso_date(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    if parts
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let year: i32 = parts[0].parse().unwrap_or(0);
    let month: u32 = parts[1].parse().unwrap_or(0);
    let day: u32 = parts[2].parse().unwrap_or(0);
    year > 0 && (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

pub fn consume_export(
    csv_path: &Path,
    m_path: &Path,
    emit: Option<&Path>,
) -> Result<(MExpression, ParityReport), BoundaryError> {
    if let Some(path) = emit {
        match path.canonicalize() {
            Ok(output)
                if output == csv_path.canonicalize()? || output == m_path.canonicalize()? =>
            {
                return Err(BoundaryError::OutputIsInput(path.to_path_buf()));
            }
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
    }
    let m_text = fs::read_to_string(m_path)?;
    let expression = parse_m_expression(&m_text)?;
    if expression.columns.is_empty() {
        return Err(BoundaryError::MissingColumnTypes);
    }
    let m_file_name = expression.csv_path.rsplit(['\\', '/']).next();
    if m_file_name.map(std::ffi::OsStr::new) != csv_path.file_name() {
        return Err(BoundaryError::CsvPathMismatch {
            m_path: expression.csv_path.clone(),
            actual: csv_path.display().to_string(),
        });
    }
    let mut reader = csv::Reader::from_path(csv_path)?;
    let schema = Schema::from_pairs(expression.columns.clone());
    let report = match emit {
        Some(path) => {
            let (temporary, file) = TemporaryOutput::create(path)?;
            let mut writer = BufWriter::new(file);
            let report = normalize_csv_typed(&mut reader, &schema, &mut writer)?;
            drop(writer);
            fs::rename(&temporary.0, path)?;
            report
        }
        None => normalize_csv_typed(&mut reader, &schema, std::io::sink())?,
    };
    Ok((expression, report))
}

struct TemporaryOutput(PathBuf);

impl TemporaryOutput {
    fn create(destination: &Path) -> std::io::Result<(Self, fs::File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        loop {
            let path = parent.join(format!(
                ".hyper-boundary-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((Self(path), file)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for TemporaryOutput {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
