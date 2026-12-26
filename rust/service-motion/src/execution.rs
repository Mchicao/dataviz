use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::errors::{MISSING_JOB, denied, from_io, invalid, unavailable, worker_error};
use crate::paths::{file_hash, is_file, is_within, resolve, write_text};
use crate::process::{
    ChildProcess, CompletedProcess, RunError, TERMINATE_TIMEOUT, argv, capture, terminate_tree,
};
use crate::pyjson::{Layout, Node};
use crate::worker::{MotionWorker, number_equals, py_float, py_int, status_of};
use dataviz_service_core::{ServiceError, ServiceResult};

struct ExecutingGuard {
    executing: Arc<tokio::sync::Mutex<HashSet<String>>>,
    job_id: String,
}

impl Drop for ExecutingGuard {
    fn drop(&mut self) {
        if let Ok(mut executing) = self.executing.try_lock() {
            executing.remove(&self.job_id);
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let executing = Arc::clone(&self.executing);
            let job_id = self.job_id.clone();
            drop(runtime.spawn(async move {
                executing.lock().await.remove(&job_id);
            }));
        }
    }
}

fn lossy(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.into_owned()
    }
}

fn terminate_failure(error: std::io::Error) -> ServiceError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        ServiceError::internal("taskkill deadline exceeded")
    } else {
        from_io(error)
    }
}

fn probe_failure(error: RunError) -> ServiceError {
    match error {
        RunError::Io(cause) => from_io(cause),
        RunError::TimedOut | RunError::OutputLimit => {
            ServiceError::internal("ffprobe did not finish within its budget")
        }
    }
}

fn probe_json(bytes: &[u8]) -> ServiceResult<Value> {
    serde_json::from_slice(bytes).map_err(|_| invalid("Expecting value"))
}

fn verify_video(metadata: &Value, report: &Value) -> ServiceResult<()> {
    let not_object = || ServiceError::internal("ffprobe report has an unexpected shape");
    let missing = || invalid("probe metadata is incomplete");
    let mismatch = || unavailable("MP4 no coincide con dimensiones y frames declarados");
    let empty = Vec::new();
    let Value::Object(fields) = report else {
        return Err(not_object());
    };
    let streams = match fields.get("streams") {
        None => &empty,
        Some(Value::Array(streams)) => streams,
        Some(_) => return Err(invalid("ffprobe report has an unexpected shape")),
    };
    let mut videos = Vec::new();
    for stream in streams {
        let Value::Object(stream) = stream else {
            return Err(not_object());
        };
        if stream.get("codec_type").and_then(Value::as_str) == Some("video") {
            videos.push(stream);
        }
    }
    let duration = py_float(metadata.get("duration_seconds")).ok_or_else(missing)?;
    let fps = py_int(metadata.get("fps")).ok_or_else(missing)?;
    let Some(video) = videos.first() else {
        return Err(mismatch());
    };
    let frames = match video.get("nb_frames") {
        None => -1,
        Some(value) => {
            py_int(Some(value)).ok_or_else(|| invalid("invalid literal for int() with base 10"))?
        }
    };
    let stream_duration = match video.get("duration") {
        None => 0.0,
        Some(value) => {
            py_float(Some(value)).ok_or_else(|| invalid("could not convert string to float"))?
        }
    };
    let expected_frames = (duration * fps as f64).round_ties_even();
    if videos.len() != 1
        || !number_equals(video.get("width"), metadata.get("width"))
        || !number_equals(video.get("height"), metadata.get("height"))
        || frames as f64 != expected_frames
        || (stream_duration - duration).abs() > 1.0 / fps as f64
    {
        return Err(mismatch());
    }
    Ok(())
}

#[cfg(unix)]
async fn mark_executable(path: &Path) -> ServiceResult<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = tokio::fs::metadata(path).await.map_err(from_io)?;
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() | 0o100);
    tokio::fs::set_permissions(path, permissions)
        .await
        .map_err(from_io)
}

#[cfg(not(unix))]
async fn mark_executable(_path: &Path) -> ServiceResult<()> {
    Ok(())
}

impl MotionWorker {
    pub(crate) async fn run_command(
        &self,
        job_id: &str,
        command: &[OsString],
        timeout: Duration,
    ) -> ServiceResult<CompletedProcess> {
        let (prepared, _) = self.job(job_id).await?;
        if self.status(job_id).await.as_deref() == Some("cancelled") {
            return Err(unavailable("job cancelado"));
        }
        if let Some(runner) = &self.runner {
            return runner.run(&prepared.directory, command, timeout).await;
        }
        let Some((program, arguments)) = command.split_first() else {
            return Err(ServiceError::internal("motion command is empty"));
        };
        let mut child = ChildProcess::spawn(
            Path::new(program),
            arguments,
            Some(&prepared.directory),
            &self.build_environment,
            self.inherit_environment,
            true,
        )
        .map_err(from_io)?;
        let running = child.running();
        let cancelled = {
            let mut state = self.state.lock().await;
            let cancelled = Self::cancelled_in(&state, job_id);
            if !cancelled {
                state.processes.insert(job_id.to_owned(), running);
            }
            cancelled
        };
        if cancelled {
            child.stop().await;
            let _ = child
                .communicate(TERMINATE_TIMEOUT, self.max_output_bytes)
                .await;
            return Err(unavailable("job cancelado"));
        }
        let outcome = child.communicate(timeout, self.max_output_bytes).await;
        self.state.lock().await.processes.remove(job_id);
        match outcome {
            Ok(completed) => {
                if self.status(job_id).await.as_deref() == Some("cancelled") {
                    return Err(unavailable("job cancelado"));
                }
                Ok(completed)
            }
            Err(RunError::TimedOut) => Err(unavailable("FFrames excedió el tiempo de ejecución")),
            Err(RunError::OutputLimit) => Err(unavailable("FFrames excedió el límite de salida")),
            Err(RunError::Io(error)) => Err(terminate_failure(error)),
        }
    }

    pub async fn claim(&self, job_id: &str) -> ServiceResult<()> {
        self.job(job_id).await?;
        self.begin(job_id, true).await
    }

    async fn begin(&self, job_id: &str, claim: bool) -> ServiceResult<()> {
        let attempts = {
            let mut guard = self.state.lock().await;
            let state = &mut *guard;
            let not_prepared = || invalid("el job no está preparado; use retry o regenerate");
            let Some(result) = state.results.get_mut(job_id) else {
                return Err(invalid(MISSING_JOB));
            };
            if status_of(result) != Some("prepared") || state.claimed.contains(job_id) {
                return Err(not_prepared());
            }
            let attempts = py_int(result.get("attempts")).unwrap_or(0);
            result.insert("attempts".into(), Value::from(attempts + 1));
            result.insert("status".into(), Value::String("building".into()));
            if claim {
                state.claimed.insert(job_id.to_owned());
            }
            attempts
        };
        if let Err(error) = self.persist(job_id).await {
            let mut state = self.state.lock().await;
            state.claimed.remove(job_id);
            if let Some(result) = state.results.get_mut(job_id)
                && status_of(result) == Some("building")
            {
                result.insert("attempts".into(), Value::from(attempts));
                result.insert("status".into(), Value::String("prepared".into()));
            }
            return Err(error);
        }
        Ok(())
    }

    pub async fn release_claim(&self, job_id: &str) -> ServiceResult<()> {
        let building = {
            let mut state = self.state.lock().await;
            if !state.claimed.remove(job_id) {
                false
            } else {
                match state.results.get_mut(job_id) {
                    Some(result) if status_of(result) == Some("building") => {
                        let attempts = py_int(result.get("attempts")).unwrap_or(0);
                        result.insert("attempts".into(), Value::from(attempts - 1));
                        result.insert("status".into(), Value::String("prepared".into()));
                        true
                    }
                    _ => false,
                }
            }
        };
        if building {
            self.persist(job_id).await?;
        }
        Ok(())
    }

    async fn transition(&self, job_id: &str, status: &str) -> ServiceResult<()> {
        {
            let mut state = self.state.lock().await;
            let Some(result) = state.results.get_mut(job_id) else {
                return Err(invalid(MISSING_JOB));
            };
            if status_of(result) == Some("cancelled") {
                return Err(unavailable("job cancelado"));
            }
            result.insert("status".into(), Value::String(status.to_owned()));
        }
        self.persist(job_id).await
    }

    async fn authorize_execution(&self, job_id: &str, render: bool) -> ServiceResult<()> {
        self.job(job_id).await?;
        if render && !self.approve_render.approve_render(job_id).await {
            return Err(denied("render requiere aprobación humana del job"));
        }
        Ok(())
    }

    async fn fail(&self, job_id: &str, error: &ServiceError) -> ServiceResult<()> {
        let failed = {
            let mut state = self.state.lock().await;
            match state.results.get_mut(job_id) {
                Some(result) if status_of(result) != Some("cancelled") => {
                    result.insert("status".into(), Value::String("failed".into()));
                    result.insert("error".into(), Value::String(worker_error(error)));
                    result.insert("render_verified".into(), Value::Bool(false));
                    true
                }
                _ => false,
            }
        };
        if failed {
            self.persist(job_id).await?;
        }
        Ok(())
    }

    pub async fn cancel(&self, job_id: &str) -> ServiceResult<Value> {
        self.job(job_id).await?;
        let (changed, process) = {
            let mut state = self.state.lock().await;
            let Some(result) = state.results.get_mut(job_id) else {
                return Err(invalid(MISSING_JOB));
            };
            let status = status_of(result).unwrap_or("");
            if matches!(status, "completed" | "failed" | "interrupted") {
                return Err(invalid("el job ya terminó; no se puede cancelar"));
            }
            let changed = status != "cancelled";
            if changed {
                result.insert("status".into(), Value::String("cancelled".into()));
                result.insert("render_verified".into(), Value::Bool(false));
            }
            (changed, state.processes.get(job_id).cloned())
        };
        if changed {
            self.persist(job_id).await?;
        }
        if let Some(process) = process
            && process.is_alive()
        {
            terminate_tree(process.pid)
                .await
                .map_err(terminate_failure)?;
        }
        self.metadata(job_id).await
    }

    pub async fn execute(&self, job_id: &str, render: bool) -> ServiceResult<Value> {
        {
            let mut executing = self.executing.lock().await;
            if executing.contains(job_id) {
                return Err(invalid("el job ya está en ejecución"));
            }
            executing.insert(job_id.to_owned());
        }
        let _guard = ExecutingGuard {
            executing: Arc::clone(&self.executing),
            job_id: job_id.to_owned(),
        };
        let claimed = self.state.lock().await.claimed.remove(job_id);
        self.execute_claimed(job_id, render, claimed).await
    }

    async fn execute_claimed(
        &self,
        job_id: &str,
        render: bool,
        claimed: bool,
    ) -> ServiceResult<Value> {
        if !claimed {
            self.authorize_execution(job_id, render).await?;
            self.begin(job_id, false).await?;
        }
        let outcome = async {
            if claimed {
                self.authorize_execution(job_id, render).await?;
            }
            self.pipeline(job_id, render).await
        }
        .await;
        match outcome {
            Ok(metadata) => Ok(metadata),
            Err(error) => {
                self.fail(job_id, &error).await?;
                Err(error)
            }
        }
    }

    async fn pipeline(&self, job_id: &str, render: bool) -> ServiceResult<Value> {
        let engine = if cfg!(windows) {
            "engine.exe"
        } else {
            "engine"
        };
        let engine_binary = if cfg!(windows) {
            "dataviz-motion.exe"
        } else {
            "dataviz-motion"
        };
        let (prepared, snapshot) = self.job(job_id).await?;
        let directory = prepared.directory;
        let cargo = self
            .which("cargo")
            .await
            .ok_or_else(|| unavailable("cargo no disponible"))?;
        if !is_file(&directory.join("Cargo.lock")).await {
            return Err(unavailable(
                "falta Cargo.lock revisado; no se resolverán dependencias online",
            ));
        }
        let target = self.target_directory.clone();
        let target_text = target.to_string_lossy().into_owned();
        let build_command = argv(
            &cargo,
            &[
                "build",
                "--release",
                "--locked",
                "--offline",
                "--target-dir",
                target_text.as_str(),
            ],
        );
        let binary = directory.join(engine);
        {
            let _build = self.build_lock.lock().await;
            let build = self
                .run_command(job_id, &build_command, self.timeouts.build)
                .await?;
            write_text(&directory.join("build.log"), &lossy(&build.stderr)).await?;
            if build.returncode != 0 {
                return Err(unavailable(
                    "FFrames no pudo compilar offline/locked; revisar dependencias locales",
                ));
            }
            let compiled = target.join("release").join(engine_binary);
            let resolved_target = resolve(&target).await;
            if !is_file(&compiled).await || !is_within(&resolve(&compiled).await, &resolved_target)
            {
                return Err(unavailable("FFrames no produjo el binario esperado"));
            }
            tokio::fs::copy(compiled, &binary).await.map_err(from_io)?;
            mark_executable(&binary).await?;
            let digest = file_hash(&binary).await?;
            {
                let mut state = self.state.lock().await;
                let job = state
                    .jobs
                    .get_mut(job_id)
                    .ok_or_else(|| invalid(MISSING_JOB))?;
                job.hashes.insert(engine.to_owned(), digest);
            }
            self.persist(job_id).await?;
        }
        self.job(job_id).await?;
        self.transition(job_id, "inspecting").await?;
        let inspect_command = argv(&binary, &["inspect", "--fail-on", "warning", "--json"]);
        let inspection = self
            .run_command(job_id, &inspect_command, self.timeouts.inspect)
            .await?;
        if inspection.returncode != 0 {
            return Err(unavailable(
                "inspect no aprobó el bundle; el vídeo no se renderizó",
            ));
        }
        self.check_snapshot(&snapshot).await?;
        write_text(
            &directory.join("inspection.json"),
            &lossy(&inspection.stdout),
        )
        .await?;
        let mut result = Map::new();
        result.insert("job_id".into(), Value::String(job_id.to_owned()));
        result.insert("engine".into(), Value::String("fframes".to_owned()));
        result.insert("inspection_passed".into(), Value::Bool(true));
        result.insert("render_verified".into(), Value::Bool(false));
        if render {
            if !self.approve_render.approve_render(job_id).await {
                return Err(denied("aprobación revocada"));
            }
            self.transition(job_id, "rendering").await?;
            let render_command = argv(&binary, &["render", "-o", "out.mp4"]);
            let process = self
                .run_command(job_id, &render_command, self.timeouts.render)
                .await?;
            self.check_snapshot(&snapshot).await?;
            let output = directory.join("out.mp4");
            let empty = tokio::fs::metadata(&output)
                .await
                .map_or(true, |metadata| metadata.len() == 0);
            if process.returncode != 0 || !is_file(&output).await || empty {
                return Err(unavailable("FFrames no produjo un MP4 verificable"));
            }
            let probe = self.which("ffprobe").await.ok_or_else(|| {
                unavailable("MP4 generado pero ffprobe no disponible para verificarlo")
            })?;
            let output_text = output.to_string_lossy().into_owned();
            let probe_command = argv(
                &probe,
                &[
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_type,width,height,nb_frames,duration",
                    "-of",
                    "json",
                    output_text.as_str(),
                ],
            );
            let checked = capture(&probe, &probe_command[1..], self.timeouts.probe)
                .await
                .map_err(probe_failure)?;
            if checked.returncode != 0 {
                return Err(unavailable("ffprobe no pudo verificar MP4"));
            }
            let metadata = self.metadata(job_id).await?;
            let report = probe_json(&checked.stdout)?;
            verify_video(&metadata, &report)?;
            result.insert("render_verified".into(), Value::Bool(true));
            result.insert("output".into(), Value::String("out.mp4".to_owned()));
            result.insert(
                "output_sha256".into(),
                Value::String(file_hash(&output).await?),
            );
            result.insert("probe".into(), report);
            let report = Node::from_map(&result)
                .ok_or_else(|| ServiceError::internal("render report is not closed JSON"))?;
            write_text(
                &directory.join("render.json"),
                &report.render(Layout::REPORT),
            )
            .await?;
        }
        {
            let mut state = self.state.lock().await;
            let current = state
                .results
                .get_mut(job_id)
                .ok_or_else(|| invalid(MISSING_JOB))?;
            if status_of(current) == Some("cancelled") {
                return Err(unavailable("job cancelado"));
            }
            for (key, value) in result {
                current.insert(key, value);
            }
            current.insert("status".into(), Value::String("completed".into()));
        }
        self.persist(job_id).await?;
        self.metadata(job_id).await
    }
}
