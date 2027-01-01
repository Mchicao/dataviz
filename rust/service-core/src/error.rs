use std::fmt;

use uuid::Uuid;

pub type ServiceResult<T> = Result<T, ServiceError>;

#[derive(Debug, Clone)]
pub struct ServiceError {
    pub message: String,
    pub status: u16,
    pub code: String,
    pub correlation_id: String,
}

impl ServiceError {
    pub fn new(message: impl Into<String>, status: u16, code: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status,
            code: code.into(),
            correlation_id: Uuid::new_v4().to_string(),
        }
    }

    pub fn concerns_one_query(&self) -> bool {
        self.code.starts_with("QUERY_")
            || matches!(
                self.code.as_str(),
                "UNSUPPORTED_QUERY"
                    | "BAD_REQUEST"
                    | "RUNTIME_MATERIALIZATION_ERROR"
                    | "DATASET_MAINTENANCE_ACTIVE"
            )
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(message, 400, "BAD_REQUEST")
    }

    pub fn access_denied() -> Self {
        Self::new(
            "Access denied. Insufficient permissions.",
            403,
            "ACCESS_DENIED",
        )
    }

    pub fn not_found(resource: &str, id: &str) -> Self {
        Self::new(
            format!("The resource '{resource}' with ID '{id}' was not found."),
            404,
            "RESOURCE_NOT_FOUND",
        )
    }

    pub fn idempotency_conflict(message: impl Into<String>) -> Self {
        Self::new(message, 409, "IDEMPOTENCY_CONFLICT")
    }

    pub fn database_busy() -> Self {
        Self::new(
            "Database capacity is temporarily unavailable.",
            503,
            "DATABASE_BUSY",
        )
    }

    pub fn dataset_maintenance(message: impl Into<String>) -> Self {
        Self::new(message, 503, "DATASET_MAINTENANCE_ACTIVE")
    }

    pub fn is_dataset_maintenance(&self) -> bool {
        self.code == "DATASET_MAINTENANCE_ACTIVE"
    }

    pub fn internal(error: impl fmt::Display) -> Self {
        let failure = Self::new("Internal service error.", 500, "INTERNAL_ERROR");
        tracing::error!(correlation_id = %failure.correlation_id, %error, "internal_error");
        failure
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

impl From<tokio_postgres::Error> for ServiceError {
    fn from(error: tokio_postgres::Error) -> Self {
        match error.as_db_error() {
            Some(database) => Self::internal(format!("postgres {}", database.code().code())),
            None => Self::internal("postgres transport"),
        }
    }
}
