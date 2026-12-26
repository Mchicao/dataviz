use dataviz_service_core::{ServiceError, ServiceResult};
use std::time::Instant;
pub(crate) fn material(message: &str) -> ServiceError {
    ServiceError::new(message, 500, "RUNTIME_MATERIALIZATION_ERROR")
}
pub(crate) fn changed(message: &str) -> ServiceError {
    ServiceError::new(message, 412, "RUNTIME_MATERIALIZATION_CHANGED")
}
pub(crate) fn denied(message: &str) -> ServiceError {
    ServiceError::new(message, 403, "SEMANTIC_RLS_UNAVAILABLE")
}
pub(crate) fn role_required() -> ServiceError {
    ServiceError::new(
        "The rows are hidden because the viewer has no data role.",
        403,
        "DATA_ROLE_REQUIRED",
    )
}
pub(crate) fn insecure() -> ServiceError {
    denied("Secured query cannot be evaluated safely.")
}
pub(crate) fn input(message: &str) -> ServiceError {
    ServiceError::new(message, 413, "QUERY_INPUT_TOO_LARGE")
}
pub(crate) fn deadline() -> ServiceError {
    ServiceError::new("Query deadline exceeded.", 504, "QUERY_DEADLINE_EXCEEDED")
}
pub(crate) fn check(end: Instant) -> ServiceResult<()> {
    if Instant::now() >= end {
        Err(deadline())
    } else {
        Ok(())
    }
}
pub(crate) fn unsupported() -> ServiceError {
    ServiceError::new(
        "Query is incompatible with the snapshot schema.",
        422,
        "UNSUPPORTED_QUERY",
    )
}
pub(crate) fn invalid() -> ServiceError {
    material("Invalid snapshot manifest.")
}
pub(crate) fn io(_: impl std::fmt::Display) -> ServiceError {
    ServiceError::internal("snapshot I/O failure")
}
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ServiceError::internal("query worker failed"))?
}
