use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dataviz_service_core::ServiceError;
use serde::{Deserialize, Serialize};

pub const PROTOCOL: &str = "dataviz.pbix-model.v4";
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

    pub fn current_allocated(&self) -> usize {
        self.allocated.load(Ordering::Relaxed)
    }
}

pub struct MemoryReservation {
    bytes: usize,
    allocated: Arc<AtomicUsize>,
}

impl MemoryReservation {
    pub fn grow(&mut self, bytes: usize, budget: &DecodeBudget) -> PbixResult<()> {
        self.merge(budget.reserve_memory(bytes)?);
        Ok(())
    }

    pub fn merge(&mut self, mut other: Self) {
        self.bytes += std::mem::take(&mut other.bytes);
    }

    pub fn hold<T>(self, value: T) -> Reserved<T> {
        Reserved {
            value,
            memory: self,
        }
    }
}

#[derive(Debug)]
pub struct Reserved<T> {
    value: T,
    memory: MemoryReservation,
}

impl<T> Reserved<T> {
    pub fn grow(&mut self, bytes: usize, budget: &DecodeBudget) -> PbixResult<()> {
        self.memory.grow(bytes, budget)
    }

    pub fn into_parts(self) -> (T, MemoryReservation) {
        (self.value, self.memory)
    }
}

impl<T> Deref for Reserved<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Reserved<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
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
