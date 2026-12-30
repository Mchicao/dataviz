use std::fmt;

use dataviz_service_core::ServiceError;

#[derive(Debug, Clone)]
pub enum JobFailure {
    LeaseLost(&'static str),
    Service(ServiceError),
}

impl fmt::Display for JobFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeaseLost(message) => formatter.write_str(message),
            Self::Service(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for JobFailure {}

impl From<ServiceError> for JobFailure {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

pub fn is_unexpected(error: &ServiceError) -> bool {
    error.code == "INTERNAL_ERROR"
}

pub fn invalid_migration_input(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 422, "INVALID_MIGRATION_INPUT")
}

pub fn migration_input_error(reason: &str, message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 422, format!("MIGRATION_INPUT_{reason}"))
}

pub fn is_migration_input(code: &str) -> bool {
    code == "INVALID_MIGRATION_INPUT" || code.starts_with("MIGRATION_INPUT_")
}

pub fn invalid_migration_source() -> ServiceError {
    invalid_migration_input("The migration input is invalid.")
}

pub fn source_security_policy_unsupported() -> ServiceError {
    ServiceError::new(
        "The source contains a security policy that requires manual review before migration.",
        422,
        "SOURCE_SECURITY_POLICY_UNSUPPORTED",
    )
}

pub fn pbix_extraction_unavailable() -> ServiceError {
    ServiceError::new(
        "The PBIX import worker is unavailable.",
        503,
        "PBIX_EXTRACTION_UNAVAILABLE",
    )
}

pub fn pbix_extraction_failed() -> ServiceError {
    ServiceError::new(
        "The embedded PBIX model could not be decoded within the import limits.",
        422,
        "PBIX_EXTRACTION_FAILED",
    )
}

pub fn embedded_m_decoder_failed() -> ServiceError {
    ServiceError::new(
        "The configured embedded M decoder did not complete; retry the import later.",
        503,
        "EMBEDDED_M_DECODER_FAILED",
    )
}

pub fn render_plan_worker_failed() -> ServiceError {
    ServiceError::new(
        "The configured render-plan worker could not prepare the report.",
        503,
        "RENDER_PLAN_WORKER_FAILED",
    )
}

pub fn artifact_immutable() -> ServiceError {
    ServiceError::new(
        "An immutable migration artifact already exists.",
        409,
        "ARTIFACT_IMMUTABLE",
    )
}

pub fn import_process_failed() -> ServiceError {
    ServiceError::new(
        "The import stopped before finishing. The file may be damaged or too large.",
        422,
        "IMPORT_PROCESS_FAILED",
    )
}

pub fn import_timed_out() -> ServiceError {
    ServiceError::new(
        "The import took longer than the allowed time.",
        422,
        "IMPORT_TIMED_OUT",
    )
}

pub fn import_sandbox_unavailable() -> ServiceError {
    ServiceError::new(
        "Imports are disabled because the server cannot isolate uploaded files.",
        503,
        "IMPORT_SANDBOX_UNAVAILABLE",
    )
}

pub fn unsupported_job_type() -> ServiceError {
    ServiceError::new(
        "The job type is not supported.",
        422,
        "UNSUPPORTED_JOB_TYPE",
    )
}
