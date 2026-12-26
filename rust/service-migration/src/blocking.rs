use dataviz_service_core::{ServiceError, ServiceResult};

const STACK_BYTES: usize = 64 * 1024 * 1024;

pub async fn run_blocking<T, F>(work: F) -> ServiceResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> ServiceResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        std::thread::Builder::new()
            .name("dataviz-migration".into())
            .stack_size(STACK_BYTES)
            .spawn(work)
            .map_err(ServiceError::internal)?
            .join()
            .map_err(|_| ServiceError::internal("migration step panicked"))?
    })
    .await
    .map_err(ServiceError::internal)?
}
