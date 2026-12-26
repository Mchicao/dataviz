use dataviz_service_core::ServiceError;

pub const INVALID_MOTION_REQUEST: &str = "INVALID_MOTION_REQUEST";
pub const PERMISSION_DENIED: &str = "PERMISSION_DENIED";
pub const MOTION_DEPENDENCY_UNAVAILABLE: &str = "MOTION_DEPENDENCY_UNAVAILABLE";

pub const MISSING_JOB: &str = "'job inexistente para este worker'";
const UNEXPECTED_WORKER_FAILURE: &str = "fallo inesperado del worker";

pub fn invalid(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 400, INVALID_MOTION_REQUEST)
}

pub fn denied(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 403, PERMISSION_DENIED)
}

pub fn unavailable(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 503, MOTION_DEPENDENCY_UNAVAILABLE)
}

pub fn from_io(error: std::io::Error) -> ServiceError {
    unavailable(error.to_string())
}

pub fn is_expected(error: &ServiceError) -> bool {
    matches!(
        error.code.as_str(),
        INVALID_MOTION_REQUEST | PERMISSION_DENIED | MOTION_DEPENDENCY_UNAVAILABLE
    )
}

pub fn worker_error(error: &ServiceError) -> String {
    if is_expected(error) {
        error.message.clone()
    } else {
        UNEXPECTED_WORKER_FAILURE.to_owned()
    }
}
