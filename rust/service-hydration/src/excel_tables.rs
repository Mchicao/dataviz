use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use calamine::{Data, Reader, open_workbook_auto};
use chrono::{NaiveDate, NaiveDateTime};
use dataviz_pycompat::{casefold, float_repr};

use crate::model::PackagedDataError;
use crate::table::{ColumnData, TypedTable};

pub fn normalized_table_name(value: &str) -> String {
    casefold(value.trim_matches(['[', ']', '$', '"', '\'']))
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
        .map(|&at| build_column_for_kind(rows, at, infer_pandas_kind(rows, at)))
        .collect()
}

pub fn list_excel_sheet_names(path: &Path) -> Result<Vec<String>, PackagedDataError> {
    let workbook = open_workbook_auto(path)
        .map_err(|err| PackagedDataError::new(format!("Failed to open Excel workbook: {err}")))?;
    Ok(workbook.sheet_names())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InferredKind {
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

fn build_column_for_kind(
    rows: &[&[Data]],
    col_idx: usize,
    kind: InferredKind,
) -> Result<ColumnData, PackagedDataError> {
    match kind {
        InferredKind::Null => Ok(ColumnData::Null(rows.len())),
        InferredKind::Bool => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let value = match row.get(col_idx) {
                    None | Some(Data::Empty | Data::Error(_)) => None,
                    Some(Data::Bool(b)) => Some(*b),
                    Some(other) => {
                        return Err(PackagedDataError::new(format!(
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
                    None | Some(Data::Empty | Data::Error(_)) => None,
                    Some(Data::Int(v)) => Some(*v),
                    Some(Data::Float(v)) if is_exact_i64(*v) => Some(*v as i64),
                    Some(other) => {
                        return Err(PackagedDataError::new(format!(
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
                    None | Some(Data::Empty | Data::Error(_)) => None,
                    Some(Data::Int(v)) => Some(*v as f64),
                    Some(Data::Float(v)) if v.is_nan() => None,
                    Some(Data::Float(v)) => Some(*v),
                    Some(Data::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
                    Some(other) => {
                        return Err(PackagedDataError::new(format!(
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
                    None | Some(Data::Empty | Data::Error(_)) => None,
                    Some(Data::DateTime(dt)) => {
                        dt.as_datetime().map(|v| v.and_utc().timestamp_micros())
                    }
                    Some(Data::DateTimeIso(s)) => {
                        parse_iso_datetime(s).map(|v| v.and_utc().timestamp_micros())
                    }
                    Some(other) => {
                        return Err(PackagedDataError::new(format!(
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
                    None | Some(Data::Empty | Data::Error(_)) => None,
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
            |v| v.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        ),
        Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Error(e) => e.to_string(),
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
