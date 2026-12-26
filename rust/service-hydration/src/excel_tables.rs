use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use calamine::{Data, Reader, open_workbook_auto};
use chrono::{NaiveDate, NaiveDateTime, Timelike};
use csv::{Terminator, WriterBuilder};
use dataviz_pycompat::{casefold, float_repr};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};

use crate::excel::ExcelConnectorError;
use crate::model::PackagedDataError;
use crate::table::{ColumnData, TypedTable};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperExport {
    pub path: PathBuf,
    pub column_types: BTreeMap<String, String>,
}

pub fn normalized_table_name(value: &str) -> String {
    casefold(value.trim_matches(['[', ']', '$', '"', '\'']))
}

pub fn export_excel_table(
    excel_path: &Path,
    output_csv: &Path,
    preferred_sheet: Option<&str>,
) -> ServiceResult<HyperExport> {
    if let Some(parent) = output_csv.parent() {
        std::fs::create_dir_all(parent).map_err(ServiceError::internal)?;
    }
    let mut workbook = open_workbook_auto(excel_path).map_err(|err| {
        ServiceError::bad_request(format!("Failed to open Excel workbook: {err}"))
    })?;
    let sheet_names = workbook.sheet_names();
    if sheet_names.is_empty() {
        return Err(ServiceError::bad_request(
            "The workbook contains no data tables",
        ));
    }
    let preferred = normalized_table_name(preferred_sheet.unwrap_or(""));
    let selected_sheet = sheet_names
        .iter()
        .find(|sheet| !preferred.is_empty() && normalized_table_name(sheet) == preferred)
        .cloned()
        .or_else(|| (sheet_names.len() == 1).then(|| sheet_names[0].clone()))
        .ok_or_else(|| {
            let available = sheet_names.join(", ");
            ServiceError::bad_request(format!(
                "No se pudo asociar la hoja '{}' con Excel. Disponibles: {available}",
                preferred_sheet.unwrap_or("")
            ))
        })?;

    let range = workbook
        .worksheet_range(&selected_sheet)
        .map_err(|err| ServiceError::bad_request(format!("Failed to read Excel sheet: {err}")))?;
    let mut row_iter = range.rows();
    let headers = match row_iter.next() {
        Some(row) => pandas_headers(row),
        None => Vec::new(),
    };
    let data_rows: Vec<&[Data]> = row_iter.collect();

    let mut column_types = BTreeMap::new();
    let mut typed_columns = Vec::with_capacity(headers.len());
    for (col_idx, name) in headers.iter().enumerate() {
        let kind = infer_pandas_kind(&data_rows, col_idx);
        let m_type = match kind {
            InferredKind::Bool => "type logical",
            InferredKind::Int64 => "Int64.Type",
            InferredKind::Float64 | InferredKind::Null => "type number",
            InferredKind::TimestampMicros => "type datetime",
            InferredKind::Utf8 => "type text",
        };
        column_types.insert(name.clone(), m_type.to_owned());
        typed_columns.push(
            build_column_for_kind(&data_rows, col_idx, kind, true)
                .map_err(|err| ServiceError::bad_request(err.message))?,
        );
    }

    let file = File::create(output_csv).map_err(ServiceError::internal)?;
    let mut writer = WriterBuilder::new()
        .terminator(Terminator::Any(b'\n'))
        .from_writer(BufWriter::new(file));
    writer
        .write_record(&headers)
        .map_err(ServiceError::internal)?;

    let date_only_cols: Vec<bool> = typed_columns
        .iter()
        .map(is_date_only_timestamp_col)
        .collect();
    let mut record = Vec::with_capacity(headers.len());
    for row_idx in 0..data_rows.len() {
        record.clear();
        for (col_idx, col) in typed_columns.iter().enumerate() {
            record.push(format_csv_cell(col, row_idx, date_only_cols[col_idx]));
        }
        writer
            .write_record(&record)
            .map_err(ServiceError::internal)?;
    }
    writer.flush().map_err(ServiceError::internal)?;

    Ok(HyperExport {
        path: output_csv.to_path_buf(),
        column_types,
    })
}

pub fn load_excel_sheets(
    datasource_name: &str,
    path: &Path,
    sheet_names: &[String],
    max_rows: usize,
) -> Result<BTreeMap<String, TypedTable>, PackagedDataError> {
    let mut workbook = open_workbook_auto(path)
        .map_err(|err| PackagedDataError::new(format!("Failed to open Excel workbook: {err}")))?;
    let mut result = BTreeMap::new();
    for sheet_name in sheet_names {
        let range = workbook.worksheet_range(sheet_name).map_err(|err| {
            PackagedDataError::new(format!("Failed to read sheet '{sheet_name}': {err}"))
        })?;
        let mut row_iter = range.rows();
        let headers = match row_iter.next() {
            Some(row) => pandas_headers(row),
            None => Vec::new(),
        };
        let mut data_rows = Vec::new();
        for row in row_iter {
            if data_rows.len() >= max_rows {
                return Err(PackagedDataError::size_limit(format!(
                    "Datasource '{datasource_name}' exceeds the row limit"
                )));
            }
            data_rows.push(row);
        }
        let positions: Vec<usize> = (0..headers.len()).collect();
        let cols = sheet_columns(&data_rows, &positions)?;
        result.insert(
            sheet_name.clone(),
            TypedTable::new(headers, cols, data_rows.len()),
        );
    }
    Ok(result)
}

pub(crate) fn sheet_columns(
    rows: &[&[Data]],
    positions: &[usize],
) -> Result<Vec<ColumnData>, PackagedDataError> {
    positions
        .iter()
        .map(|&at| {
            build_column_for_kind(rows, at, infer_pandas_kind(rows, at), true)
                .map_err(|err| PackagedDataError::new(err.message))
        })
        .collect()
}

pub fn list_excel_sheet_names(path: &Path) -> Result<Vec<String>, PackagedDataError> {
    let workbook = open_workbook_auto(path)
        .map_err(|err| PackagedDataError::new(format!("Failed to open Excel workbook: {err}")))?;
    Ok(workbook.sheet_names())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InferredKind {
    Null,
    Bool,
    Int64,
    Float64,
    TimestampMicros,
    Utf8,
}

fn pandas_headers(row: &[Data]) -> Vec<String> {
    let bases: Vec<String> = row
        .iter()
        .enumerate()
        .map(|(idx, cell)| match cell {
            Data::Empty => format!("Unnamed: {idx}"),
            other => cell_to_display_string(other),
        })
        .collect();
    let reserved: BTreeSet<&str> = bases.iter().map(String::as_str).collect();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    bases
        .iter()
        .map(|base| {
            let count = seen.entry(base).or_insert(0);
            let mut name = base.clone();
            while *count > 0 {
                name = format!("{base}.{count}");
                if !reserved.contains(name.as_str()) {
                    break;
                }
                *count += 1;
            }
            *count += 1;
            name
        })
        .collect()
}

fn infer_pandas_kind(rows: &[&[Data]], col_idx: usize) -> InferredKind {
    let mut has_null = false;
    let mut has_bool = false;
    let mut has_num = false;
    let mut all_int = true;
    let mut has_dt = false;
    let mut has_str = false;

    for row in rows {
        let Some(cell) = row.get(col_idx) else {
            has_null = true;
            continue;
        };
        match cell {
            Data::Empty | Data::Error(_) => has_null = true,
            Data::Bool(_) => has_bool = true,
            Data::Int(_) => has_num = true,
            Data::Float(v) => {
                if v.is_nan() {
                    has_null = true;
                } else {
                    has_num = true;
                    if !is_exact_i64(*v) {
                        all_int = false;
                    }
                }
            }
            Data::DateTime(_) => has_dt = true,
            Data::DateTimeIso(s) => {
                if parse_iso_datetime(s).is_some() {
                    has_dt = true;
                } else {
                    has_str = true;
                }
            }
            Data::DurationIso(_) | Data::String(_) => has_str = true,
        }
    }

    if has_str {
        return InferredKind::Utf8;
    }
    if has_dt && !has_num && !has_bool {
        return InferredKind::TimestampMicros;
    }
    if has_bool && !has_num && !has_dt {
        return if has_null {
            InferredKind::Float64
        } else {
            InferredKind::Bool
        };
    }
    if has_num && !has_dt && !has_bool {
        return if !has_null && all_int {
            InferredKind::Int64
        } else {
            InferredKind::Float64
        };
    }
    if !has_num && !has_dt && !has_bool {
        return InferredKind::Null;
    }
    InferredKind::Utf8
}

pub(crate) fn infer_column_kind(
    rows: &[&[Data]],
    col_idx: usize,
    errors_as_null: bool,
) -> InferredKind {
    let mut has_bool = false;
    let mut has_num = false;
    let mut all_int = true;
    let mut has_dt = false;
    let mut has_str = false;

    for row in rows {
        let Some(cell) = row.get(col_idx) else {
            continue;
        };
        match cell {
            Data::Empty => {}
            Data::Error(_) if errors_as_null => {}
            Data::Error(_) => has_str = true,
            Data::Bool(_) => has_bool = true,
            Data::Int(_) => has_num = true,
            Data::Float(v) => {
                if !v.is_nan() {
                    has_num = true;
                    if !is_exact_i64(*v) {
                        all_int = false;
                    }
                }
            }
            Data::DateTime(_) => has_dt = true,
            Data::DateTimeIso(s) => {
                if parse_iso_datetime(s).is_some() {
                    has_dt = true;
                } else {
                    has_str = true;
                }
            }
            Data::DurationIso(_) | Data::String(_) => has_str = true,
        }
    }

    if has_str {
        return InferredKind::Utf8;
    }
    if has_dt && !has_num && !has_bool {
        return InferredKind::TimestampMicros;
    }
    if has_bool && !has_num && !has_dt {
        return InferredKind::Bool;
    }
    if has_num && !has_dt && !has_bool {
        return if all_int {
            InferredKind::Int64
        } else {
            InferredKind::Float64
        };
    }
    InferredKind::Utf8
}

pub(crate) fn empty_column_for_kind(kind: InferredKind) -> ColumnData {
    match kind {
        InferredKind::Null => ColumnData::Null(0),
        InferredKind::Bool => ColumnData::Bool(Vec::new()),
        InferredKind::Int64 => ColumnData::Int64(Vec::new()),
        InferredKind::Float64 => ColumnData::Float64(Vec::new()),
        InferredKind::TimestampMicros => ColumnData::TimestampMicros(Vec::new()),
        InferredKind::Utf8 => ColumnData::Utf8(Vec::new()),
    }
}

pub(crate) fn build_column_for_kind(
    rows: &[&[Data]],
    col_idx: usize,
    kind: InferredKind,
    errors_as_null: bool,
) -> Result<ColumnData, ExcelConnectorError> {
    match kind {
        InferredKind::Null => Ok(ColumnData::Null(rows.len())),
        InferredKind::Bool => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty) => None,
                    Some(Data::Error(_)) if errors_as_null => None,
                    Some(Data::Bool(b)) => Some(*b),
                    Some(other) => {
                        return Err(ExcelConnectorError::new(format!(
                            "cannot cast sheet values to a stable schema: expected bool, got {other}"
                        )));
                    }
                };
                out.push(value);
            }
            Ok(ColumnData::Bool(out))
        }
        InferredKind::Int64 => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty) => None,
                    Some(Data::Error(_)) if errors_as_null => None,
                    Some(Data::Int(v)) => Some(*v),
                    Some(Data::Float(v)) if is_exact_i64(*v) => Some(*v as i64),
                    Some(other) => {
                        return Err(ExcelConnectorError::new(format!(
                            "cannot cast sheet values to a stable schema: expected int, got {other}"
                        )));
                    }
                };
                out.push(value);
            }
            Ok(ColumnData::Int64(out))
        }
        InferredKind::Float64 => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty) => None,
                    Some(Data::Error(_)) if errors_as_null => None,
                    Some(Data::Int(v)) => Some(*v as f64),
                    Some(Data::Float(v)) if v.is_nan() => None,
                    Some(Data::Float(v)) => Some(*v),
                    Some(Data::Bool(b)) if errors_as_null => Some(if *b { 1.0 } else { 0.0 }),
                    Some(other) => {
                        return Err(ExcelConnectorError::new(format!(
                            "cannot cast sheet values to a stable schema: expected float, got {other}"
                        )));
                    }
                };
                out.push(value);
            }
            Ok(ColumnData::Float64(out))
        }
        InferredKind::TimestampMicros => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty) => None,
                    Some(Data::Error(_)) if errors_as_null => None,
                    Some(Data::DateTime(dt)) => {
                        dt.as_datetime().map(|v| v.and_utc().timestamp_micros())
                    }
                    Some(Data::DateTimeIso(s)) => {
                        parse_iso_datetime(s).map(|v| v.and_utc().timestamp_micros())
                    }
                    Some(other) => {
                        return Err(ExcelConnectorError::new(format!(
                            "cannot cast sheet values to a stable schema: expected datetime, got {other}"
                        )));
                    }
                };
                out.push(value);
            }
            Ok(ColumnData::TimestampMicros(out))
        }
        InferredKind::Utf8 => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty) => None,
                    Some(Data::Error(_)) if errors_as_null => None,
                    Some(other) => Some(cell_to_display_string(other)),
                };
                out.push(value);
            }
            Ok(ColumnData::Utf8(out))
        }
    }
}

fn is_exact_i64(value: f64) -> bool {
    value.is_finite()
        && value.fract() == 0.0
        && value >= (i64::MIN as f64)
        && value < 9_223_372_036_854_775_808.0
}

fn parse_iso_datetime(raw: &str) -> Option<NaiveDateTime> {
    let text = raw.trim();
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(text, fmt) {
            return Some(dt);
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
}

pub(crate) fn cell_to_display_string(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.clone(),
        Data::Int(v) => v.to_string(),
        Data::Float(v) => {
            if is_exact_i64(*v) {
                (*v as i64).to_string()
            } else {
                float_repr(*v)
            }
        }
        Data::Bool(true) => "True".to_owned(),
        Data::Bool(false) => "False".to_owned(),
        Data::DateTime(dt) => dt.as_datetime().map_or_else(
            || dt.to_string(),
            |v| v.format("%Y-%m-%d %H:%M:%S").to_string(),
        ),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => e.to_string(),
    }
}

fn is_date_only_timestamp_col(col: &ColumnData) -> bool {
    let ColumnData::TimestampMicros(values) = col else {
        return false;
    };
    let mut saw_any = false;
    for value in values.iter().flatten() {
        saw_any = true;
        if let Some(dt) = chrono::DateTime::from_timestamp_micros(*value) {
            let naive = dt.naive_utc();
            if naive.hour() != 0
                || naive.minute() != 0
                || naive.second() != 0
                || naive.nanosecond() != 0
            {
                return false;
            }
        }
    }
    saw_any
}

fn format_csv_cell(col: &ColumnData, row_idx: usize, date_only: bool) -> String {
    match col {
        ColumnData::Null(_) => String::new(),
        ColumnData::Bool(v) => match v[row_idx] {
            Some(true) => "True".to_owned(),
            Some(false) => "False".to_owned(),
            None => String::new(),
        },
        ColumnData::Int64(v) => v[row_idx].map_or_else(String::new, |n| n.to_string()),
        ColumnData::Float64(v) => match v[row_idx] {
            Some(n) if !n.is_nan() => float_repr(n),
            _ => String::new(),
        },
        ColumnData::Utf8(v) => v[row_idx].clone().unwrap_or_default(),
        ColumnData::Date32(v) => v[row_idx]
            .and_then(|days| {
                NaiveDate::from_ymd_opt(1970, 1, 1).and_then(|epoch| {
                    epoch.checked_add_signed(chrono::Duration::days(i64::from(days)))
                })
            })
            .map_or_else(String::new, |d| d.format("%Y-%m-%d").to_string()),
        ColumnData::TimestampMicros(v) => v[row_idx]
            .and_then(chrono::DateTime::from_timestamp_micros)
            .map_or_else(String::new, |dt| {
                let naive = dt.naive_utc();
                if date_only {
                    naive.format("%Y-%m-%d").to_string()
                } else {
                    naive.format("%Y-%m-%d %H:%M:%S").to_string()
                }
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_headers_never_repeat_a_name() {
        let named = |cells: &[&str]| {
            let row: Vec<Data> = cells
                .iter()
                .map(|cell| match *cell {
                    "" => Data::Empty,
                    text => Data::String(text.to_owned()),
                })
                .collect();
            pandas_headers(&row)
        };
        assert_eq!(named(&["A", "A", "A.1"]), ["A", "A.2", "A.1"]);
        assert_eq!(named(&["A.1", "A", "A"]), ["A.1", "A", "A.2"]);
        assert_eq!(
            named(&["A", "A", "A", "A.1", "A.1", "A.2"]),
            ["A", "A.3", "A.4", "A.1", "A.1.1", "A.2"]
        );
        assert_eq!(
            named(&["A", "", "A", "A"]),
            ["A", "Unnamed: 1", "A.1", "A.2"]
        );
        assert_eq!(named(&["", "Unnamed: 0"]), ["Unnamed: 0", "Unnamed: 0.1"]);
    }
}
