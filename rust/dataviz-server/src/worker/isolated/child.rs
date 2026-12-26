use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_process_sandbox as sandbox;
use dataviz_service_core::{ObjectBackend, ServiceError, ServiceResult, SharedObjects};
use dataviz_service_migration::{CheckpointWriter, JobCompletion, JobFailure, JobHandler};
use serde_json::Value;

use super::exchange::{OUTPUT, Request, STAGED, write_completion, write_failure};
use super::{FAILED, HYPERD_VARIABLE, INPUT, NOT_CONFINED, SANDBOX_VARIABLE, STEPS, Sandbox, WORK};
use crate::local_migrate::{LocalRuntime, STAGING, UPLOADS, local_job, local_worker_settings};
use crate::worker::native_handlers_with_runtime;

struct JobFiles {
    source: PathBuf,
    folder: PathBuf,
    staged: Mutex<Vec<String>>,
}

impl JobFiles {
    fn staged(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.staged.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn position(&self, key: &str) -> Option<usize> {
        let relative = key.strip_prefix(STAGING)?;
        self.staged().iter().position(|known| known == relative)
    }
}

#[async_trait]
impl ObjectBackend for JobFiles {
    async fn put_if_absent(&self, key: &str, data: &[u8]) -> ServiceResult<bool> {
        let relative = key
            .strip_prefix(STAGING)
            .ok_or_else(ServiceError::access_denied)?;
        let mut staged = self.staged();
        if staged.iter().any(|known| known == relative) {
            return Ok(false);
        }
        std::fs::write(self.folder.join(staged.len().to_string()), data)
            .map_err(ServiceError::internal)?;
        staged.push(relative.to_owned());
        Ok(true)
    }

    async fn get(&self, key: &str) -> ServiceResult<Vec<u8>> {
        let index = self
            .position(key)
            .ok_or_else(|| ServiceError::not_found("object", key))?;
        std::fs::read(self.folder.join(index.to_string())).map_err(ServiceError::internal)
    }

    async fn delete(&self, _: &str) -> ServiceResult<()> {
        Err(ServiceError::access_denied())
    }

    async fn exists(&self, key: &str) -> ServiceResult<bool> {
        Ok(self.position(key).is_some())
    }

    async fn list(&self, _: &str) -> ServiceResult<Vec<String>> {
        Err(ServiceError::access_denied())
    }

    async fn list_uploaded(&self, _: &str) -> ServiceResult<BTreeMap<String, DateTime<Utc>>> {
        Err(ServiceError::access_denied())
    }

    async fn put_file_if_absent(&self, _: &str, _: &Path, _: u64) -> ServiceResult<bool> {
        Err(ServiceError::access_denied())
    }

    async fn download_to(&self, _: &str, destination: &Path, max_bytes: u64) -> ServiceResult<u64> {
        let size = std::fs::metadata(&self.source)
            .map_err(ServiceError::internal)?
            .len();
        if size > max_bytes {
            return Err(ServiceError::bad_request("Object exceeds download budget"));
        }
        if std::fs::rename(&self.source, destination).is_err() {
            std::fs::copy(&self.source, destination).map_err(ServiceError::internal)?;
        }
        Ok(size)
    }

    async fn ready(&self) -> bool {
        true
    }
}

struct Progress;

#[async_trait]
impl CheckpointWriter for Progress {
    async fn checkpoint(&self, payload: Value) -> Result<(), JobFailure> {
        if let Some(step) = payload["step"].as_str().filter(|step| STEPS.contains(step)) {
            println!("{step}");
        }
        Ok(())
    }
}

async fn import(work: &Path, request: Request) -> ServiceResult<()> {
    let folder = work.join(OUTPUT).join(STAGED);
    std::fs::create_dir(&folder).map_err(ServiceError::internal)?;
    let files = Arc::new(JobFiles {
        source: work.join(&request.source),
        folder,
        staged: Mutex::default(),
    });
    let objects: SharedObjects = files.clone();
    let runtime = Arc::new(LocalRuntime::for_jobs(work)?);
    local_worker_settings().map_err(ServiceError::internal)?;
    let handlers = native_handlers_with_runtime(&objects, runtime.clone(), runtime, None)?;
    let mut input = request.input;
    let key = format!("{UPLOADS}{}", request.source);
    input.insert("source_key".to_owned(), Value::String(key));
    let resume = request.is_resumed.then_some(Value::Null);
    let completion = handlers
        .handle(
            &local_job(&request.job_type),
            &input,
            &Progress,
            resume.as_ref(),
        )
        .await
        .map_err(|failure| match failure {
            JobFailure::Service(error) => error,
            JobFailure::LeaseLost(reason) => ServiceError::internal(reason),
        })?;
    let JobCompletion::Version(version) = completion else {
        return Err(ServiceError::internal("unexpected import completion"));
    };
    std::mem::forget(Arc::clone(&version.materialization.dataset_files));
    let staged = std::mem::take(&mut *files.staged());
    write_completion(work, *version, staged)
}

fn confine(folder: &Path, request: &Request) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let hyperd = std::env::var_os(HYPERD_VARIABLE)
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    let confined = sandbox::confine(&sandbox::Confinement {
        input: folder.join(INPUT),
        work: folder.join(WORK),
        programs: hyperd.into_iter().collect(),
        cpu_seconds: request.cpu_seconds,
    });
    let mode = Sandbox::parse(std::env::var(SANDBOX_VARIABLE).ok().as_deref())?;
    match confined {
        Err(reason) if mode == Sandbox::Development => {
            eprintln!("The import runs without a complete sandbox: {reason}");
            Ok(())
        }
        confined => confined,
    }
}

fn hide_panic_contents() {
    std::panic::set_hook(Box::new(|panic| {
        if let Some(place) = panic.location() {
            eprintln!("The import panicked at {}:{}", place.file(), place.line());
        }
    }));
}

pub fn run(folder: &Path, parent: u32) -> ExitCode {
    hide_panic_contents();
    if let Err(reason) = sandbox::end_with_parent(parent) {
        eprintln!("The import cannot follow its worker: {reason}");
        return ExitCode::FAILURE;
    }
    let request = match Request::read(&folder.join(INPUT)) {
        Ok(request) => request,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(reason) = confine(folder, &request) {
        eprintln!("The import sandbox cannot be applied: {reason}");
        return ExitCode::from(NOT_CONFINED);
    }
    let work = folder.join(WORK);
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("The import cannot start: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = std::fs::create_dir(work.join(OUTPUT)) {
        eprintln!("The import cannot write its result: {error}");
        return ExitCode::FAILURE;
    }
    let imported = runtime.block_on(import(&work, request));
    runtime.shutdown_background();
    match imported {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if write_failure(&work, &error).is_ok() => ExitCode::from(FAILED),
        Err(_) => ExitCode::FAILURE,
    }
}
