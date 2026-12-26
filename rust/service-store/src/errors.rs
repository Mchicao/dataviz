use dataviz_service_core::ServiceError;

pub const RUNTIME_MATERIALIZATION_ERROR: &str = "RUNTIME_MATERIALIZATION_ERROR";
pub const RUNTIME_MATERIALIZATION_CHANGED: &str = "RUNTIME_MATERIALIZATION_CHANGED";
pub const SEMANTIC_RLS_UNAVAILABLE: &str = "SEMANTIC_RLS_UNAVAILABLE";
pub const PUBLICATION_CONFLICT: &str = "PUBLICATION_CONFLICT";
pub const PUBLICATION_APPROVAL_REQUIRED: &str = "PUBLICATION_APPROVAL_REQUIRED";

pub fn access_denied(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 403, "ACCESS_DENIED")
}

pub fn quota_exceeded(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 429, "QUOTA_EXCEEDED")
}

pub fn publication_conflict(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 409, PUBLICATION_CONFLICT)
}

pub fn publication_approval(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 412, PUBLICATION_APPROVAL_REQUIRED)
}

pub fn runtime_materialization(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 500, RUNTIME_MATERIALIZATION_ERROR)
}

pub fn runtime_changed(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 412, RUNTIME_MATERIALIZATION_CHANGED)
}

pub fn semantic_rls_unavailable(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 403, SEMANTIC_RLS_UNAVAILABLE)
}
