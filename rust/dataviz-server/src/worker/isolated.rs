pub mod child;
mod exchange;

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dataviz_process_sandbox as sandbox;
use dataviz_service_core::{Job, ServiceError, ServiceResult, SharedObjects};
use dataviz_service_migration::{
    CheckpointWriter, JobCompletion, JobDispatcher, JobFailure, JobHandler,
    dispatch::{
        JOB_TYPE_ENTERPRISE_REFRESH, JOB_TYPE_POWER_BI_IMPORT, JOB_TYPE_TABLEAU_IMPORT,
        JOB_TYPE_TABLEAU_TO_PBIP,
    },
    errors::{import_process_failed, import_sandbox_unavailable, import_timed_out},
    staging::{
        download_source, input_text, powerbi_suffix, stage_artifacts, tableau_suffix,
        temporary_directory, validate_migration_source,
    },
};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use super::blocking;
use exchange::Request;

pub const SUBCOMMAND: &str = "import-file";

const INPUT: &str = "input";
const WORK: &str = "work";
const STEPS: [&str; 3] = ["source_ast", "neutral_ir", "runtime_results"];
const FAILED: u8 = 3;
const NOT_CONFINED: u8 = 78;
const PANICKED: i32 = 101;
const MAX_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 3600;
const MAX_TIMEOUT_SECONDS: u64 = 24 * 3600;
const SANDBOX_VARIABLE: &str = "DATAVIZ_IMPORT_SANDBOX";
const TIMEOUT_VARIABLE: &str = "DATAVIZ_IMPORT_TIMEOUT_SECONDS";
const HYPERD_VARIABLE: &str = "DATAVIZ_HYPERD_PATH";
const PASSED_VARIABLES: [&str; 11] = [
    "MALLOC_ARENA_MAX",
    "RUST_LOG",
    "RUST_BACKTRACE",
    "TZ",
    "LANG",
    "LC_ALL",
    "LD_LIBRARY_PATH",
    "PATH",
    "SystemRoot",
    "SYSTEMROOT",
    "NUMBER_OF_PROCESSORS",
];
const PASSED_FAMILIES: [&str; 2] = ["DATAVIZ_DUCKDB_", "DATAVIZ_SNAPSHOT_"];
const HOST_FOLDERS: [&str; 2] = [
    "DATAVIZ_DUCKDB_WORK_DIR",
    "DATAVIZ_SNAPSHOT_STAGING_DIRECTORY",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox {
    Required,
    Development,
}

impl Sandbox {
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.map(str::trim) {
            None | Some("" | "required") => Ok(Self::Required),
            Some("development") => Ok(Self::Development),
            Some(_) => Err(format!(
                "{SANDBOX_VARIABLE} must be required or development"
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Development => "development",
        }
    }
}

pub struct IsolatedImports {
    program: PathBuf,
    objects: SharedObjects,
    timeout: Duration,
    sandbox: Sandbox,
}

impl IsolatedImports {
    pub fn new(
        program: PathBuf,
        objects: SharedObjects,
        timeout: Duration,
        sandbox: Sandbox,
    ) -> Self {
        if !cfg!(target_os = "linux") {
            tracing::warn!("import_sandbox_unsupported_on_this_system");
        } else if sandbox == Sandbox::Development {
            tracing::warn!("import_sandbox_not_required");
        }
        Self {
            program,
            objects,
            timeout,
            sandbox,
        }
    }

    pub(super) fn from_environment(objects: SharedObjects) -> Result<Self, String> {
        let sandbox = Sandbox::parse(std::env::var(SANDBOX_VARIABLE).ok().as_deref())?;
        let seconds = match std::env::var(TIMEOUT_VARIABLE) {
            Ok(value) => value
                .trim()
                .parse()
                .ok()
                .filter(|seconds| (1..=MAX_TIMEOUT_SECONDS).contains(seconds))
                .ok_or_else(|| {
                    format!("{TIMEOUT_VARIABLE} must be between 1 and {MAX_TIMEOUT_SECONDS}")
                })?,
            Err(_) => DEFAULT_TIMEOUT_SECONDS,
        };
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        Ok(Self::new(
            program,
            objects,
            Duration::from_secs(seconds),
            sandbox,
        ))
    }

    fn command(&self, folder: &Path) -> Command {
        let work = folder.join(WORK);
        let mut command = Command::new(&self.program);
        command
            .arg(SUBCOMMAND)
            .arg(folder)
            .arg(std::process::id().to_string())
            .env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| is_passed(name)))
            .env(SANDBOX_VARIABLE, self.sandbox.name())
            .current_dir(&work)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for name in ["TMPDIR", "TEMP", "TMP"] {
            command.env(name, &work);
        }
        if let Some(hyperd) = std::env::var_os(HYPERD_VARIABLE) {
            let absolute = std::path::absolute(&hyperd).map_or(hyperd, OsString::from);
            command.env(HYPERD_VARIABLE, absolute);
        }
        command
    }

    async fn run(
        &self,
        folder: &Path,
        checkpoint: &dyn CheckpointWriter,
    ) -> Result<(), JobFailure> {
        let command = self.command(folder);
        let (exit, exited) = oneshot::channel();
        let (reported, steps) = mpsc::unbounded_channel();
        let group = blocking(move || {
            let (group, output) = sandbox::start(command, move |status| {
                let _ = exit.send(status);
            })
            .map_err(ServiceError::internal)?;
            if let Some(output) = output {
                std::thread::Builder::new()
                    .name("import-steps".to_owned())
                    .spawn(move || forward_steps(output, &reported))
                    .map_err(ServiceError::internal)?;
            }
            Ok(group)
        })
        .await?;
        let status = finish_import(
            group,
            wait_for_import(self.timeout, exited, steps, checkpoint),
        )
        .await?;
        let work = folder.join(WORK);
        blocking(move || judge(status, &work)).await?;
        Ok(())
    }
}

async fn wait_for_import(
    timeout: Duration,
    mut exited: oneshot::Receiver<std::io::Result<ExitStatus>>,
    mut steps: mpsc::UnboundedReceiver<&'static str>,
    checkpoint: &dyn CheckpointWriter,
) -> Result<ExitStatus, JobFailure> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let status = loop {
        tokio::select! {
            biased;
            Some(step) = steps.recv() => save_step(checkpoint, step).await?,
            status = &mut exited => break status,
            () = &mut deadline => return Err(import_timed_out().into()),
        }
    };
    while let Some(step) = steps.recv().await {
        save_step(checkpoint, step).await?;
    }
    let status = status
        .map_err(ServiceError::internal)?
        .map_err(ServiceError::internal)?;
    Ok(status)
}

async fn finish_import<T: Send + 'static, O>(
    group: T,
    outcome: impl std::future::Future<Output = O>,
) -> O {
    let result = outcome.await;
    let _ = tokio::task::spawn_blocking(move || drop(group)).await;
    result
}

async fn save_step(checkpoint: &dyn CheckpointWriter, step: &str) -> Result<(), JobFailure> {
    checkpoint.checkpoint(json!({"step": step})).await
}

fn is_passed(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        PASSED_VARIABLES.contains(&name)
            || PASSED_FAMILIES
                .iter()
                .any(|family| name.starts_with(family))
                && !HOST_FOLDERS.contains(&name)
    })
}

fn forward_steps(mut output: impl Read, reported: &mpsc::UnboundedSender<&'static str>) {
    let longest = STEPS.iter().map(|step| step.len()).max().unwrap_or(0);
    let mut expected = STEPS.into_iter().peekable();
    let mut line = Vec::with_capacity(longest);
    let mut buffer = [0u8; 512];
    while let Ok(read @ 1..) = output.read(&mut buffer) {
        for byte in &buffer[..read] {
            if *byte != b'\n' {
                if line.len() <= longest {
                    line.push(*byte);
                }
                continue;
            }
            if let Some(step) = expected.next_if(|step| step.as_bytes() == line) {
                let _ = reported.send(step);
            }
            line.clear();
        }
    }
}

fn judge(status: ExitStatus, work: &Path) -> ServiceResult<()> {
    let code = status.code();
    if code == Some(0) {
        return Ok(());
    }
    if code == Some(FAILED.into()) {
        return Err(exchange::read_failure(work));
    }
    tracing::warn!(%status, "import_process_ended");
    Err(match code {
        Some(code) if code == i32::from(NOT_CONFINED) => import_sandbox_unavailable(),
        Some(PANICKED) => ServiceError::internal("the import process panicked"),
        _ => import_process_failed(),
    })
}

#[async_trait]
impl JobHandler for IsolatedImports {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        let source_key = validate_migration_source(
            &job.tenant_id,
            &job.project_id,
            input.get("source_key"),
            input.get("source_actor_id"),
        )?;
        let source_name = input_text(input, "source_name");
        let suffix = if job.job_type == JOB_TYPE_POWER_BI_IMPORT {
            powerbi_suffix(&source_name)?
        } else {
            tableau_suffix(&source_name)?
        };
        let folder = temporary_directory("dataviz-job-")?;
        let root = std::path::absolute(folder.path()).map_err(ServiceError::internal)?;
        for name in [INPUT, WORK] {
            std::fs::create_dir(root.join(name)).map_err(ServiceError::internal)?;
        }
        let source = format!("source{suffix}");
        download_source(
            &self.objects,
            source_key,
            &root.join(WORK).join(&source),
            MAX_SOURCE_BYTES,
        )
        .await?;
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get() as u64);
        Request {
            source,
            job_type: job.job_type.clone(),
            input: input
                .iter()
                .filter(|(name, _)| !matches!(name.as_str(), "source_key" | "source_actor_id"))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            is_resumed: resume.is_some(),
            cpu_seconds: self.timeout.as_secs().max(1).saturating_mul(cores),
        }
        .write(&root.join(INPUT))?;
        self.run(&root, checkpoint).await?;
        let work = root.join(WORK);
        let folder = Arc::new(folder);
        let files = Arc::clone(&folder);
        let (mut completion, staged) =
            blocking(move || exchange::read_completion(&work, files)).await?;
        let staged: Vec<(String, &[u8])> = staged
            .iter()
            .map(|(path, content)| (path.clone(), content.as_slice()))
            .collect();
        let keys = stage_artifacts(&self.objects, job, &staged).await?;
        checkpoint
            .checkpoint(json!({"step": "staged", "artifact_count": keys.len()}))
            .await?;
        completion.result["artifact_keys"] = json!(keys);
        Ok(JobCompletion::Version(Box::new(completion)))
    }
}

pub fn dispatcher(imports: IsolatedImports, refresh: Option<Arc<dyn JobHandler>>) -> JobDispatcher {
    let imports: Arc<dyn JobHandler> = Arc::new(imports);
    let mut dispatcher = JobDispatcher::default();
    for job_type in [
        JOB_TYPE_TABLEAU_IMPORT,
        JOB_TYPE_TABLEAU_TO_PBIP,
        JOB_TYPE_POWER_BI_IMPORT,
    ] {
        dispatcher.register(job_type, Arc::clone(&imports));
    }
    if let Some(refresh) = refresh {
        dispatcher.register(JOB_TYPE_ENTERPRISE_REFRESH, refresh);
    }
    dispatcher
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_only_reported_once_and_in_order() {
        let (reported, mut steps) = mpsc::unbounded_channel();
        let output = format!(
            "neutral_ir\nsource_ast\nsource_ast\n{}\nstaged\nneutral_ir\nruntime_results",
            "x".repeat(5000)
        );
        forward_steps(output.as_bytes(), &reported);
        drop(reported);
        let mut found = Vec::new();
        while let Some(step) = steps.blocking_recv() {
            found.push(step);
        }
        assert_eq!(found, ["source_ast", "neutral_ir"]);
    }

    #[test]
    fn only_settings_without_secrets_reach_the_import_process() {
        for name in [
            "DATAVIZ_DATABASE_URL",
            "DATAVIZ_DATABASE_URL_FILE",
            "DATAVIZ_S3_SECRET_ACCESS_KEY",
            "DATAVIZ_CONNECTOR_CREDENTIAL_KEY",
            "DATAVIZ_DUCKDB_WORK_DIR",
            "DATAVIZ_SNAPSHOT_STAGING_DIRECTORY",
            "PGPASSWORD",
            "HOME",
        ] {
            assert!(!is_passed(name.as_ref()), "{name}");
        }
        for name in ["DATAVIZ_DUCKDB_THREADS", "DATAVIZ_SNAPSHOT_MAX_BYTES", "TZ"] {
            assert!(is_passed(name.as_ref()), "{name}");
        }
    }

    #[test]
    fn a_weaker_sandbox_must_be_asked_for_by_name() {
        for value in [None, Some(""), Some("required")] {
            assert_eq!(Sandbox::parse(value), Ok(Sandbox::Required));
        }
        assert_eq!(
            Sandbox::parse(Some("development")),
            Ok(Sandbox::Development)
        );
        for value in ["off", "0", "false"] {
            assert!(Sandbox::parse(Some(value)).is_err());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn early_exits_drop_the_import_group_on_a_blocking_thread_before_returning() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct SlowGuard {
            async_thread: std::thread::ThreadId,
            dropped_off_async: Arc<AtomicBool>,
            dropped: Arc<AtomicBool>,
        }

        impl Drop for SlowGuard {
            fn drop(&mut self) {
                self.dropped_off_async.store(
                    std::thread::current().id() != self.async_thread,
                    Ordering::SeqCst,
                );
                std::thread::sleep(Duration::from_millis(80));
                self.dropped.store(true, Ordering::SeqCst);
            }
        }

        struct FailCheckpoint;

        #[async_trait]
        impl CheckpointWriter for FailCheckpoint {
            async fn checkpoint(&self, _: Value) -> Result<(), JobFailure> {
                Err(JobFailure::LeaseLost("lost"))
            }
        }

        let async_thread = std::thread::current().id();
        for lost_lease in [true, false] {
            let dropped_off_async = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicBool::new(false));
            let ticks = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&ticks);
            let ticker = tokio::spawn(async move {
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            });
            let (_exit, exited) = oneshot::channel();
            let (reported, steps) = mpsc::unbounded_channel();
            let timeout = if lost_lease {
                reported.send("source_ast").unwrap();
                Duration::from_secs(60)
            } else {
                Duration::from_millis(10)
            };
            let guard = SlowGuard {
                async_thread,
                dropped_off_async: Arc::clone(&dropped_off_async),
                dropped: Arc::clone(&dropped),
            };
            let outcome = finish_import(
                guard,
                wait_for_import(timeout, exited, steps, &FailCheckpoint),
            )
            .await;
            if lost_lease {
                assert!(matches!(outcome, Err(JobFailure::LeaseLost("lost"))));
            } else {
                assert!(matches!(
                    outcome,
                    Err(JobFailure::Service(ref error)) if error.code == "IMPORT_TIMED_OUT"
                ));
            }
            assert!(dropped.load(Ordering::SeqCst));
            assert!(dropped_off_async.load(Ordering::SeqCst));
            assert!(ticks.load(Ordering::SeqCst) > 0);
            ticker.abort();
        }
    }
}
