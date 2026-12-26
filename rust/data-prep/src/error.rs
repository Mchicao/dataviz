pub mod code {
    pub const INVALID_REQUEST: &str = "invalid_request";
    pub const SOURCE_TOO_LARGE: &str = "source_too_large";
    pub const OUTPUT_TOO_LARGE: &str = "output_too_large";
    pub const INVALID_CSV: &str = "invalid_csv";
    pub const ROW_LIMIT: &str = "row_limit_exceeded";
    pub const COLUMN_LIMIT: &str = "column_limit_exceeded";
    pub const STEP_LIMIT: &str = "step_limit_exceeded";
    pub const MEMORY_LIMIT: &str = "memory_limit_exceeded";
    pub const UNKNOWN_COLUMN: &str = "unknown_column";
    pub const DUPLICATE_COLUMN: &str = "duplicate_column";
    pub const INVALID_COLUMN_NAME: &str = "invalid_column_name";
    pub const UNKNOWN_TABLE: &str = "unknown_table";
    pub const INVALID_STEP: &str = "invalid_step";
    pub const TYPE_MISMATCH: &str = "type_mismatch";
    pub const INVALID_FILTER_VALUE: &str = "invalid_filter_value";
    pub const CONVERSION_FAILED: &str = "conversion_failed";
    pub const NULL_VIOLATION: &str = "null_violation";
    pub const ARITHMETIC_OVERFLOW: &str = "arithmetic_overflow";
    pub const PIVOT_CONFLICT: &str = "pivot_conflict";
    pub const INTERNAL: &str = "internal_error";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepError {
    pub code: &'static str,
    pub message: &'static str,
    pub step_index: Option<usize>,
}

impl PrepError {
    pub const fn new(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            step_index: None,
        }
    }

    pub fn at_step(mut self, index: usize) -> Self {
        if self.step_index.is_none() {
            self.step_index = Some(index);
        }
        self
    }
}

pub fn unknown_column() -> PrepError {
    PrepError::new(code::UNKNOWN_COLUMN, "A referenced column does not exist.")
}

pub fn duplicate_column() -> PrepError {
    PrepError::new(
        code::DUPLICATE_COLUMN,
        "A column name would appear more than once.",
    )
}

pub fn invalid_column_name() -> PrepError {
    PrepError::new(
        code::INVALID_COLUMN_NAME,
        "Column names must be non-blank, at most 128 characters and free of control characters.",
    )
}

pub fn invalid_step(message: &'static str) -> PrepError {
    PrepError::new(code::INVALID_STEP, message)
}

pub fn type_mismatch() -> PrepError {
    PrepError::new(
        code::TYPE_MISMATCH,
        "The step does not support the column type.",
    )
}

pub fn conversion_failed() -> PrepError {
    PrepError::new(
        code::CONVERSION_FAILED,
        "A value cannot be represented in the target column type.",
    )
}

pub fn null_violation() -> PrepError {
    PrepError::new(
        code::NULL_VIOLATION,
        "A non-nullable column would receive a null value.",
    )
}

pub fn arithmetic_overflow() -> PrepError {
    PrepError::new(
        code::ARITHMETIC_OVERFLOW,
        "A calculated value exceeds the supported numeric range.",
    )
}

pub fn row_limit() -> PrepError {
    PrepError::new(code::ROW_LIMIT, "The table would exceed 100000 rows.")
}

pub fn column_limit() -> PrepError {
    PrepError::new(code::COLUMN_LIMIT, "The table would exceed 128 columns.")
}

pub fn memory_limit() -> PrepError {
    PrepError::new(
        code::MEMORY_LIMIT,
        "The table would exceed the working memory budget.",
    )
}

pub fn invalid_csv() -> PrepError {
    PrepError::new(
        code::INVALID_CSV,
        "The CSV text is malformed or has rows with inconsistent field counts.",
    )
}

pub fn unknown_table() -> PrepError {
    PrepError::new(
        code::UNKNOWN_TABLE,
        "A referenced table alias does not exist.",
    )
}

pub fn internal() -> PrepError {
    PrepError::new(code::INTERNAL, "The response could not be produced.")
}
