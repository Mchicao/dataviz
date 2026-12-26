use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dataviz_service_core::ServiceError;
use serde::{Deserialize, Serialize};

pub const PROTOCOL: &str = "dataviz.pbix-model.v4";
pub const MAX_BATCH_ROWS: usize = 262_144;
pub const MAX_BATCH_BYTES: usize = 128 * 1024 * 1024;
pub const WORKER_CHUNK_ROWS: usize = 65_536;
pub const MEMORY_CAP_BYTES: usize = 2 * 1024 * 1024 * 1024;
pub const MAX_ARCHIVE_FILES: usize = 20_000;
pub const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_ZIP_DIRECTORY_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
pub const READ_CHUNK_BYTES: usize = 64 * 1024;
pub const ROW_GROUP_ROWS: usize = 122_880;
pub const ROW_GROUP_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_MODEL_DECODE_PAGES: usize = 1_000_000;
pub const MAX_DICTIONARY_STRINGS: usize = 50_000_000;
pub const MAX_IDF_SEGMENTS: usize = 1_000_000;

pub const INVALID_MEASURE_REASONS: &[&str] = &[
    "measure_state_no_data",
    "measure_state_calc_needed",
    "measure_state_semantic_error",
    "measure_state_evaluation_error",
    "measure_state_dependency_error",
    "measure_state_syntax_error",
    "measure_state_other",
    "measure_invalid_expression",
    "measure_invalid_format",
    "measure_invalid_metadata",
    "measure_calculation_group",
];

pub const SECURITY_DIAGNOSTICS: &[&str] = &[
    "security_role",
    "security_role_membership",
    "security_table_permission",
    "security_column_permission",
];

pub const BUDGET_DIAGNOSTICS: &[&str] = &[
    "max_tables",
    "max_rows",
    "max_cells",
    "output_limit",
    "timeout",
    "invalid_max_seconds",
    "MemoryError",
    "OSError",
];

pub const UNSUPPORTED_DIAGNOSTICS: &[&str] = &[
    "metadata_source",
    "model_mode_direct_query",
    "model_mode_push",
    "model_mode_dual",
    "model_mode_direct_lake",
    "model_mode_other",
    "model_no_tables",
    "model_no_data_tables",
    "table_no_columns",
    "table_no_partitions",
    "column_state_no_data",
    "column_state_calc_needed",
    "column_state_error",
    "column_state_other",
    "column_type_other",
    "column_data_type_binary",
    "column_data_type_variant",
    "column_data_type_unknown",
    "column_data_type_other",
    "column_summarize_by",
    "partition_type_query",
    "partition_type_none",
    "partition_type_entity",
    "partition_type_calc_group",
    "partition_type_inferred",
    "partition_type_other",
    "partition_mode_direct_query",
    "partition_mode_push",
    "partition_mode_dual",
    "partition_mode_direct_lake",
    "partition_mode_other",
    "partition_state_no_data",
    "partition_state_error",
    "partition_state_other",
    "measure_state_no_data",
    "measure_state_calc_needed",
    "measure_state_semantic_error",
    "measure_state_evaluation_error",
    "measure_state_dependency_error",
    "measure_state_syntax_error",
    "measure_state_other",
    "expression_kind_other",
    "relationship_type_other",
    "relationship_state_no_data",
    "relationship_state_error",
    "relationship_state_other",
    "relationship_active_other",
    "relationship_join_date_part_only",
    "relationship_join_on_date_other",
    "relationship_cardinality_other",
    "relationship_cross_filter_auto",
    "relationship_cross_filter_other",
    "value_encoded_base_id",
    "value_encoded_magnitude",
    "scalar_nonfinite_decimal",
    "scalar_decimal_precision",
    "scalar_bytes",
    "scalar_type_other",
];

pub const INVALID_DIAGNOSTICS: &[&str] = &[
    "invalid_path",
    "missing_data_model",
    "model_row_count",
    "empty_text",
    "duplicate_name",
    "missing_sort_by_column",
    "partition_record_count",
    "measure_unknown_table",
    "relationship_missing_endpoint",
    "schema_table_mismatch",
    "frame_column_mismatch",
    "value_encoded_id",
    "row_count_mismatch",
    "invalid_scan_report",
    "empty_tables",
    "model_roles",
    "invalid_table_schema",
    "invalid_measure_metadata",
    "row_count_overflow",
    "invalid_row_value",
    "empty_batch",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PbixRejectionCode {
    Invalid,
    Unsupported,
    Security,
    Budget,
    Failed,
}

impl PbixRejectionCode {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Unsupported => "unsupported",
            Self::Security => "security",
            Self::Budget => "budget",
            Self::Failed => "failed",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::Invalid => "pbix_model_invalid",
            Self::Unsupported => "pbix_model_unsupported",
            Self::Security => "pbix_model_security",
            Self::Budget => "pbix_model_budget",
            Self::Failed => "pbix_model_worker_failed",
        }
    }

    pub fn status_code(self) -> u16 {
        match self {
            Self::Failed => 503,
            Self::Budget => 413,
            _ => 422,
        }
    }
}

pub fn is_allowed_diagnostic(code: PbixRejectionCode, detail: &str) -> bool {
    match code {
        PbixRejectionCode::Security => SECURITY_DIAGNOSTICS.contains(&detail),
        PbixRejectionCode::Unsupported => UNSUPPORTED_DIAGNOSTICS.contains(&detail),
        PbixRejectionCode::Budget => BUDGET_DIAGNOSTICS.contains(&detail),
        PbixRejectionCode::Invalid => {
            INVALID_DIAGNOSTICS.contains(&detail) || is_exception_name(detail)
        }
        PbixRejectionCode::Failed => is_exception_name(detail),
    }
}

fn is_exception_name(name: &str) -> bool {
    if matches!(
        name,
        "BadZipFile" | "BadZipfile" | "LargeZipFile" | "ExecTraceAbort" | "error"
    ) {
        return true;
    }
    for suffix in ["Error", "Exception"] {
        if let Some(prefix) = name.strip_suffix(suffix)
            && (prefix.is_empty()
                || (prefix.len() <= 59
                    && prefix.as_bytes()[0].is_ascii_uppercase()
                    && prefix.bytes().all(|b| b.is_ascii_alphanumeric())))
        {
            return true;
        }
    }
    false
}

pub fn invalid_measure_expression(reason: &str) -> Result<String, PbixModelError> {
    if !INVALID_MEASURE_REASONS.contains(&reason) {
        return Err(PbixModelError::invalid("invalid_measure_metadata"));
    }
    Ok(format!("ERROR(\"pbix_invalid_measure:{reason}\")"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbixModelError {
    pub code: PbixRejectionCode,
    pub reason: String,
    pub detail: Option<String>,
}

impl PbixModelError {
    pub fn new(code: PbixRejectionCode, detail: Option<impl Into<String>>) -> Self {
        let detail = detail.map(Into::into);
        match (&code, detail.as_deref()) {
            (PbixRejectionCode::Failed, _) => {
                tracing::error!(
                    code = code.as_code(),
                    error = detail.as_deref().unwrap_or("-"),
                    "pbix_model_rejected"
                );
            }
            _ => {
                tracing::info!(
                    code = code.as_code(),
                    error = detail.as_deref().unwrap_or("-"),
                    "pbix_model_rejected"
                );
            }
        }
        Self {
            code,
            reason: code.reason().to_owned(),
            detail,
        }
    }

    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(PbixRejectionCode::Invalid, Some(detail))
    }

    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(PbixRejectionCode::Unsupported, Some(detail))
    }

    pub fn security(detail: impl Into<String>) -> Self {
        Self::new(PbixRejectionCode::Security, Some(detail))
    }

    pub fn budget(detail: impl Into<String>) -> Self {
        Self::new(PbixRejectionCode::Budget, Some(detail))
    }

    pub fn failed(detail: impl Into<String>) -> Self {
        Self::new(PbixRejectionCode::Failed, Some(detail))
    }

    pub fn into_service_error(self) -> ServiceError {
        ServiceError::new(self.reason.clone(), self.code.status_code(), self.reason)
    }
}

impl fmt::Display for PbixModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for PbixModelError {}

impl From<PbixModelError> for ServiceError {
    fn from(value: PbixModelError) -> Self {
        value.into_service_error()
    }
}

pub type PbixResult<T> = Result<T, PbixModelError>;

#[derive(Debug, Clone)]
pub struct HydrationLimits {
    pub max_rows: usize,
    pub max_cells: usize,
    pub max_decoder_calls: usize,
    pub max_output_bytes: usize,
    pub max_seconds: f64,
    pub max_memory_bytes: usize,
}

impl Default for HydrationLimits {
    fn default() -> Self {
        Self {
            max_rows: 50_000_000,
            max_cells: 2_000_000_000,
            max_decoder_calls: 256,
            max_output_bytes: 4 * 1024 * 1024 * 1024,
            max_seconds: 300.0,
            max_memory_bytes: MEMORY_CAP_BYTES,
        }
    }
}

impl HydrationLimits {
    pub fn validate(&self) -> PbixResult<()> {
        if self.max_rows == 0
            || self.max_cells == 0
            || self.max_decoder_calls == 0
            || self.max_output_bytes == 0
            || self.max_memory_bytes == 0
        {
            return Err(PbixModelError::budget("output_limit"));
        }
        if !self.max_seconds.is_finite() || self.max_seconds <= 0.0 {
            return Err(PbixModelError::budget("invalid_max_seconds"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct DecodeBudget {
    deadline: Instant,
    memory_cap: usize,
    allocated: Arc<AtomicUsize>,
}

impl DecodeBudget {
    pub fn new(limits: &HydrationLimits) -> PbixResult<Self> {
        limits.validate()?;
        let duration = Duration::from_secs_f64(limits.max_seconds);
        let deadline = Instant::now()
            .checked_add(duration)
            .ok_or_else(|| PbixModelError::budget("invalid_max_seconds"))?;
        Ok(Self {
            deadline,
            memory_cap: limits.max_memory_bytes.min(MEMORY_CAP_BYTES),
            allocated: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn check_deadline(&self) -> PbixResult<()> {
        if Instant::now() >= self.deadline {
            return Err(PbixModelError::budget("timeout"));
        }
        Ok(())
    }

    pub fn reserve_memory(&self, bytes: usize) -> PbixResult<MemoryReservation> {
        if bytes > self.memory_cap {
            return Err(PbixModelError::budget("MemoryError"));
        }
        let mut current = self.allocated.load(Ordering::Relaxed);
        loop {
            let next = current
                .checked_add(bytes)
                .filter(|&v| v <= self.memory_cap)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
            match self.allocated.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Ok(MemoryReservation {
                        bytes,
                        allocated: Arc::clone(&self.allocated),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub fn memory_cap(&self) -> usize {
        self.memory_cap
    }

    pub fn current_allocated(&self) -> usize {
        self.allocated.load(Ordering::Relaxed)
    }
}

pub struct MemoryReservation {
    bytes: usize,
    allocated: Arc<AtomicUsize>,
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.allocated.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }
}

impl fmt::Debug for MemoryReservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryReservation")
            .field("bytes", &self.bytes)
            .finish()
    }
}

pub fn check_memory_cap(size: usize, cap: usize) -> PbixResult<()> {
    if size > cap {
        return Err(PbixModelError::budget("MemoryError"));
    }
    Ok(())
}
