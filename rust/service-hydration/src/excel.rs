use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
use calamine::{Data, Reader, Xlsx, open_workbook};
use dataviz_pycompat::strip;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};

use crate::excel_tables::{
    InferredKind, build_column_for_kind, cell_to_display_string, empty_column_for_kind,
    infer_column_kind,
};
use crate::model::write_parquet_batches;
use crate::table::{ColumnData, TypedTable};

pub use crate::excel_tables::{
    HyperExport, export_excel_table, list_excel_sheet_names, load_excel_sheets,
    normalized_table_name,
};

const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const NULL_TYPE_LOOKAHEAD_ROWS: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcelConnectorError {
    pub message: String,
}

impl ExcelConnectorError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ExcelConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExcelConnectorError {}

impl From<ExcelConnectorError> for ServiceError {
    fn from(value: ExcelConnectorError) -> Self {
        ServiceError::new(value.message, 400, "EXCEL_CONNECTOR_ERROR")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcelSheetInfo {
    pub sheet_name: String,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ConnectorLimits {
    pub max_rows: Option<usize>,
    pub max_seconds: Option<f64>,
    pub batch_size: usize,
}

impl Default for ConnectorLimits {
    fn default() -> Self {
        Self {
            max_rows: None,
            max_seconds: None,
            batch_size: 10_000,
        }
    }
}

impl ConnectorLimits {
    pub fn validate(&self) -> Result<(), ExcelConnectorError> {
        if let Some(secs) = self.max_seconds
            && (!secs.is_finite() || secs < 0.0)
        {
            return Err(ExcelConnectorError::new(format!(
                "max_seconds must be >= 0, got {secs}"
            )));
        }
        if self.batch_size < 1 {
            return Err(ExcelConnectorError::new(format!(
                "batch_size must be a positive int, got {}",
                self.batch_size
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug)]
pub struct MaterializedExcelResult {
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    pub rows_emitted: usize,
    pub stopped_reason: &'static str,
    pub elapsed_seconds: f64,
}

pub fn resolve_within_sandbox(
    base_dir: &Path,
    relative_path: &str,
) -> Result<PathBuf, ExcelConnectorError> {
    if strip(relative_path).is_empty() {
        return Err(ExcelConnectorError::new("relative_path is empty"));
    }
    let candidate_in = Path::new(relative_path);
    if candidate_in.is_absolute() {
        return Err(ExcelConnectorError::new(format!(
            "absolute paths are forbidden: '{relative_path}'"
        )));
    }
    let bytes = relative_path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ExcelConnectorError::new(format!(
            "drive letters are forbidden: '{relative_path}'"
        )));
    }
    let posix = relative_path.replace('\\', "/");
    if posix.starts_with("//") {
        return Err(ExcelConnectorError::new(format!(
            "UNC paths are forbidden: '{relative_path}'"
        )));
    }
    for component in candidate_in.components() {
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            return Err(ExcelConnectorError::new(format!(
                "absolute paths are forbidden: '{relative_path}'"
            )));
        }
    }
    let base = base_dir
        .canonicalize()
        .map_err(|err| ExcelConnectorError::new(format!("invalid sandbox base: {err}")))?;
    let joined = base.join(candidate_in);
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized != base && !normalized.starts_with(&base) {
        return Err(ExcelConnectorError::new(format!(
            "path escapes the connector sandbox: '{relative_path}'"
        )));
    }
    if normalized.exists() {
        let resolved = normalized
            .canonicalize()
            .map_err(|err| ExcelConnectorError::new(format!("failed to resolve path: {err}")))?;
        if resolved != base && !resolved.starts_with(&base) {
            return Err(ExcelConnectorError::new(format!(
                "path escapes the connector sandbox: '{relative_path}'"
            )));
        }
        return Ok(resolved);
    }
    Ok(normalized)
}

#[derive(Debug, Clone)]
pub struct LocalExcelConnector {
    resolved: PathBuf,
    sheet_name: Option<String>,
    batch_size: usize,
}

impl LocalExcelConnector {
    pub fn new(
        base_dir: &Path,
        relative_path: &str,
        sheet_name: Option<String>,
        max_file_bytes: Option<u64>,
        batch_size: Option<usize>,
    ) -> Result<Self, ExcelConnectorError> {
        let limit = max_file_bytes.unwrap_or(DEFAULT_MAX_FILE_BYTES);
        if limit == 0 {
            return Err(ExcelConnectorError::new(
                "max_file_bytes must be a positive int",
            ));
        }
        let batch = batch_size.unwrap_or(10_000);
        if batch < 1 {
            return Err(ExcelConnectorError::new(
                "batch_size must be a positive int",
            ));
        }
        let resolved = resolve_within_sandbox(base_dir, relative_path)?;
        let ext = resolved
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        match ext.as_str() {
            ".xls" => {
                return Err(ExcelConnectorError::new(
                    "legacy .xls (BIFF) is not supported; save the workbook as .xlsx",
                ));
            }
            ".xlsm" => {
                return Err(ExcelConnectorError::new(
                    "macro-enabled .xlsm workbooks are not ingested (no executable macros)",
                ));
            }
            ".xltm" => {
                return Err(ExcelConnectorError::new(
                    "macro-enabled .xltm templates are not ingested (no executable macros)",
                ));
            }
            ".xlsx" | ".xltx" => {}
            other => {
                return Err(ExcelConnectorError::new(format!(
                    "unsupported workbook extension '{other}'; expected .xlsx or .xltx"
                )));
            }
        }
        if !resolved.is_file() {
            let name = resolved.file_name().and_then(|n| n.to_str()).unwrap_or("");
            return Err(ExcelConnectorError::new(format!(
                "workbook does not exist: {name}"
            )));
        }
        let size = std::fs::metadata(&resolved)
            .map_err(|err| ExcelConnectorError::new(format!("cannot stat workbook: {err}")))?
            .len();
        if size > limit {
            return Err(ExcelConnectorError::new(format!(
                "workbook size {size} bytes exceeds the configured maximum {limit}"
            )));
        }
        Ok(Self {
            resolved,
            sheet_name,
            batch_size: batch,
        })
    }

    pub fn sheet_info(&self) -> Result<ExcelSheetInfo, ExcelConnectorError> {
        let mut workbook: Xlsx<_> = open_workbook(&self.resolved)
            .map_err(|err| ExcelConnectorError::new(format!("failed to open workbook: {err}")))?;
        let sheet_names = workbook.sheet_names();
        let target = self.select_sheet(&sheet_names)?;
        let range = workbook
            .worksheet_range(&target)
            .map_err(|err| ExcelConnectorError::new(format!("failed to read sheet: {err}")))?;
        let mut rows = range.rows();
        let columns = normalize_headers(rows.next())?;
        Ok(ExcelSheetInfo {
            sheet_name: target,
            columns,
        })
    }

    pub fn materialize(
        &self,
        columns: Option<&[String]>,
        limits: Option<&ConnectorLimits>,
        cancel: Option<&CancelToken>,
    ) -> Result<MaterializedExcelResult, ExcelConnectorError> {
        let start = Instant::now();
        let active_limits = limits.cloned().unwrap_or_default();
        active_limits.validate()?;

        let mut workbook: Xlsx<_> = open_workbook(&self.resolved)
            .map_err(|err| ExcelConnectorError::new(format!("failed to open workbook: {err}")))?;
        let sheet_names = workbook.sheet_names();
        let target = self.select_sheet(&sheet_names)?;
        let range = workbook
            .worksheet_range(&target)
            .map_err(|err| ExcelConnectorError::new(format!("failed to read sheet: {err}")))?;
        let mut row_iter = range.rows();
        let header = normalize_headers(row_iter.next())?;
        let index_of: BTreeMap<&str, usize> = header
            .iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect();
        let chosen: Vec<String> = match columns {
            Some(requested) => {
                let missing: Vec<&str> = requested
                    .iter()
                    .filter(|name| !index_of.contains_key(name.as_str()))
                    .map(String::as_str)
                    .collect();
                if !missing.is_empty() {
                    return Err(ExcelConnectorError::new(format!(
                        "requested columns not present in sheet: {missing:?}"
                    )));
                }
                requested.to_vec()
            }
            None => header.clone(),
        };
        let positions: Vec<usize> = chosen
            .iter()
            .filter_map(|name| index_of.get(name.as_str()).copied())
            .collect();

        let all_rows: Vec<&[Data]> = row_iter.collect();
        let mut stopped_reason = "complete";

        if cancel.is_some_and(CancelToken::is_cancelled) {
            stopped_reason = "cancelled";
        } else if active_limits
            .max_seconds
            .is_some_and(|max_s| start.elapsed().as_secs_f64() >= max_s)
        {
            stopped_reason = "time_limit";
        } else if active_limits.max_rows == Some(0) {
            stopped_reason = "row_limit";
        }

        if stopped_reason != "complete" || all_rows.is_empty() {
            let empty_cols = chosen
                .iter()
                .map(|_| ColumnData::Utf8(Vec::new()))
                .collect();
            let table = TypedTable::new(chosen, empty_cols, 0);
            let schema = table.schema();
            return Ok(MaterializedExcelResult {
                schema,
                batches: Vec::new(),
                rows_emitted: 0,
                stopped_reason,
                elapsed_seconds: start.elapsed().as_secs_f64(),
            });
        }

        let effective_rows = match active_limits.max_rows {
            Some(limit) if all_rows.len() > limit => &all_rows[..limit],
            _ => &all_rows[..],
        };
        let sample_end = effective_rows
            .len()
            .min(self.batch_size.saturating_add(NULL_TYPE_LOOKAHEAD_ROWS));
        let col_kinds: Vec<InferredKind> = positions
            .iter()
            .map(|&pos| infer_column_kind(&effective_rows[..sample_end], pos, false))
            .collect();

        let schema_table_cols = col_kinds
            .iter()
            .map(|kind| empty_column_for_kind(*kind))
            .collect();
        let schema = TypedTable::new(chosen.clone(), schema_table_cols, 0).schema();

        let mut batches = Vec::new();
        let mut emitted = 0usize;
        let mut offset = 0usize;
        while offset < all_rows.len() {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                stopped_reason = "cancelled";
                break;
            }
            if active_limits
                .max_seconds
                .is_some_and(|max_s| start.elapsed().as_secs_f64() >= max_s)
            {
                stopped_reason = "time_limit";
                break;
            }
            if let Some(max_r) = active_limits.max_rows
                && emitted >= max_r
            {
                stopped_reason = "row_limit";
                break;
            }
            let remaining = active_limits.max_rows.map_or(self.batch_size, |max_r| {
                self.batch_size.min(max_r - emitted)
            });
            let end = (offset + remaining).min(all_rows.len());
            let slice = &all_rows[offset..end];
            let mut cols = Vec::with_capacity(positions.len());
            for (&pos, &kind) in positions.iter().zip(col_kinds.iter()) {
                cols.push(build_column_for_kind(slice, pos, kind, false)?);
            }
            let batch = TypedTable::new(chosen.clone(), cols, slice.len())
                .to_record_batch()
                .map_err(|err| ExcelConnectorError::new(err.message))?;
            emitted += slice.len();
            offset = end;
            batches.push(batch);
            if let Some(max_r) = active_limits.max_rows
                && emitted >= max_r
            {
                stopped_reason = "row_limit";
                break;
            }
        }

        Ok(MaterializedExcelResult {
            schema,
            batches,
            rows_emitted: emitted,
            stopped_reason,
            elapsed_seconds: start.elapsed().as_secs_f64(),
        })
    }

    pub fn materialize_to_parquet(
        &self,
        output_path: &Path,
        columns: Option<&[String]>,
        limits: Option<&ConnectorLimits>,
        cancel: Option<&CancelToken>,
    ) -> ServiceResult<MaterializedExcelResult> {
        let result = self.materialize(columns, limits, cancel)?;
        write_parquet_batches(output_path, Arc::clone(&result.schema), &result.batches)?;
        Ok(result)
    }

    fn select_sheet(&self, sheet_names: &[String]) -> Result<String, ExcelConnectorError> {
        if sheet_names.is_empty() {
            return Err(ExcelConnectorError::new("workbook contains no sheets"));
        }
        match &self.sheet_name {
            Some(wanted) => {
                if sheet_names.iter().any(|name| name == wanted) {
                    Ok(wanted.clone())
                } else {
                    Err(ExcelConnectorError::new(format!(
                        "sheet '{wanted}' not found; available: {sheet_names:?}"
                    )))
                }
            }
            None => Ok(sheet_names[0].clone()),
        }
    }
}

pub fn normalize_headers(header_row: Option<&[Data]>) -> Result<Vec<String>, ExcelConnectorError> {
    let Some(row) = header_row else {
        return Err(ExcelConnectorError::new("workbook sheet has no header row"));
    };
    let mut columns = Vec::with_capacity(row.len());
    let mut seen = BTreeSet::new();
    for (index, cell) in row.iter().enumerate() {
        let raw = match cell {
            Data::Empty => {
                return Err(ExcelConnectorError::new(format!(
                    "empty header at column {}; headers are required",
                    index + 1
                )));
            }
            Data::String(s) if strip(s).is_empty() => {
                return Err(ExcelConnectorError::new(format!(
                    "empty header at column {}; headers are required",
                    index + 1
                )));
            }
            other => cell_to_display_string(other),
        };
        let name = strip(&raw).to_owned();
        if name.is_empty() {
            return Err(ExcelConnectorError::new(format!(
                "empty header at column {}; headers are required",
                index + 1
            )));
        }
        if !seen.insert(name.clone()) {
            return Err(ExcelConnectorError::new(format!(
                "duplicated header '{name}'; column names must be unique"
            )));
        }
        columns.push(name);
    }
    Ok(columns)
}
