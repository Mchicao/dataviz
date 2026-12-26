use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::process::CompletedProcess;
use crate::snapshot::AnalysisSnapshot;
use crate::spec::MotionSpec;
use crate::worker::{
    Clock, JobRunner, MotionWorker, MotionWorkerOptions, RenderApproval, SnapshotAuthorizer,
};
use dataviz_service_core::{ServiceError, ServiceResult};

pub(crate) const BASE_TIME: &str = "2026-10-08T00:00:00Z";

#[cfg(windows)]
const FAKE: &str = concat!(
    "@echo off\r\n",
    "if \"%1\"==\"build\" goto build\r\n",
    "if \"%1\"==\"-v\" goto probe\r\n",
    "exit /b 0\r\n",
    ":build\r\n",
    "if \"%DATAVIZ_FAKE_MODE%\"==\"fail\" exit /b 1\r\n",
    "if \"%DATAVIZ_FAKE_MODE%\"==\"sleep\" ping -n 120 127.0.0.1 >nul\r\n",
    "if \"%DATAVIZ_FAKE_MODE%\"==\"flood\" for /l %%i in (1,1,200) do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx 1>&2\r\n",
    "if \"%DATAVIZ_FAKE_MODE%\"==\"env\" set>env.txt\r\n",
    "exit /b 1\r\n",
    ":probe\r\n",
    "echo __PROBE__\r\n",
    "exit /b 0\r\n",
);

#[cfg(not(windows))]
const FAKE: &str = "#!/bin/sh
case \"$1\" in
  build)
    case \"$DATAVIZ_FAKE_MODE\" in
      fail) echo \"fake compile error\" >&2; exit 1 ;;
      sleep) sleep 120 & wait ;;
      flood) i=0; while [ $i -lt 200 ]; do echo \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\" >&2; i=$((i + 1)); done; exit 1 ;;
      env) env >env.txt; exit 1 ;;
      *) mkdir -p \"$6/release\" && cp \"$0\" \"$6/release/dataviz-motion\" ;;
    esac
    exit $?
    ;;
  inspect) echo '{}' ;;
  render) printf 'fake video' > out.mp4 ;;
  -v) echo '__PROBE__' ;;
esac
exit 0
";

#[derive(Debug, Clone, Copy)]
pub(crate) enum Probe {
    Video,
    Mismatch,
}

impl Probe {
    pub(crate) fn json(self) -> String {
        let video = r#"{"codec_type":"video","width":1920,"height":1080,"nb_frames":"120","duration":"4.000000"}"#;
        match self {
            Self::Video => format!(r#"{{"streams":[{video}]}}"#),
            Self::Mismatch => {
                r#"{"streams":[{"codec_type":"video","width":1280,"height":720,"nb_frames":"120","duration":"4.000000"}]}"#.to_owned()
            }
        }
    }
}

pub(crate) fn install_fake(directory: &Path, probe: Probe) {
    let names = if cfg!(windows) {
        ("cargo.cmd", "ffprobe.cmd")
    } else {
        ("cargo", "ffprobe")
    };
    let probe = probe.json();
    for name in [names.0, names.1] {
        let path = directory.join(name);
        std::fs::write(&path, FAKE.replace("__PROBE__", &probe)).unwrap();
        make_executable(&path);
    }
}

#[cfg(unix)]
pub(crate) fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
pub(crate) fn make_executable(_path: &Path) {}

pub(crate) struct Access(pub(crate) AtomicBool);

#[async_trait]
impl SnapshotAuthorizer for Access {
    async fn authorize(&self, _snapshot: &AnalysisSnapshot) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub(crate) struct Approval(pub(crate) AtomicUsize);

#[async_trait]
impl RenderApproval for Approval {
    async fn approve_render(&self, _job_id: &str) -> bool {
        self.0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
    }
}

pub(crate) struct Fixture {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) access: Arc<Access>,
    pub(crate) approval: Arc<Approval>,
}

impl Fixture {
    pub(crate) fn new(probe: Probe) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let programs = directory.path().join("bin");
        std::fs::create_dir_all(&programs).unwrap();
        install_fake(&programs, probe);
        std::fs::write(directory.path().join("font.ttf"), b"fixture font").unwrap();
        std::fs::write(directory.path().join("Cargo.lock"), b"version = 4\n").unwrap();
        Self {
            directory,
            access: Arc::new(Access(AtomicBool::new(true))),
            approval: Arc::new(Approval(AtomicUsize::new(0))),
        }
    }

    pub(crate) fn options(&self) -> MotionWorkerOptions {
        MotionWorkerOptions {
            root: self.directory.path().join("jobs"),
            font_file: self.directory.path().join("font.ttf"),
            cargo_lock: Some(self.directory.path().join("Cargo.lock")),
            program_directories: vec![self.directory.path().join("bin")],
            clock: Some(clock()),
            ..MotionWorkerOptions::default()
        }
    }

    pub(crate) async fn worker(
        &self,
        options: MotionWorkerOptions,
        approvals: usize,
    ) -> MotionWorker {
        self.approval.0.store(approvals, Ordering::SeqCst);
        MotionWorker::new(options, self.access.clone(), self.approval.clone())
            .await
            .unwrap()
    }

    pub(crate) async fn scripted(
        &self,
        options: MotionWorkerOptions,
        approvals: usize,
        scripted: Scripted,
    ) -> MotionWorker {
        self.approval.0.store(approvals, Ordering::SeqCst);
        MotionWorker::with_runner(
            options,
            self.access.clone(),
            self.approval.clone(),
            Some(Arc::new(scripted)),
        )
        .await
        .unwrap()
    }
}

pub(crate) fn clock() -> Clock {
    Arc::new(|| BASE_TIME.parse::<DateTime<Utc>>().unwrap())
}

pub(crate) fn offset_clock(offset: Arc<AtomicI64>) -> Clock {
    Arc::new(move || {
        BASE_TIME.parse::<DateTime<Utc>>().unwrap()
            + chrono::Duration::seconds(offset.load(Ordering::SeqCst))
    })
}

pub(crate) fn snapshot_value(expires_at: &str, freshness: &str) -> Value {
    json!({
        "snapshot_id": "snapshot-a", "tenant_id": "tenant-a", "project_id": "project-a",
        "query_hash": "a".repeat(64), "version_ref": "v1",
        "created_at": BASE_TIME, "expires_at": expires_at,
        "source_refs": ["dataset-a"], "policy_ref": "policy-1", "columns": ["revenue"],
        "rows": [{"revenue": 42}],
        "evidence": [{
            "evidence_id": "evidence-a", "source_ref": "dataset-a", "observed_at": BASE_TIME,
            "content_hash": "b".repeat(64)
        }],
        "freshness": freshness
    })
}

pub(crate) fn snapshot() -> AnalysisSnapshot {
    AnalysisSnapshot::from_value(&snapshot_value("2026-10-08T00:30:00Z", "fresh")).unwrap()
}

pub(crate) fn spec_value(snapshot: &AnalysisSnapshot) -> Value {
    json!({
        "motion_id": "revenue_video", "snapshot_id": "snapshot-a",
        "snapshot_hash": crate::snapshot_hash(snapshot), "title": "Resumen",
        "scenes": [{
            "scene_id": "revenue", "title": "Ingresos", "annotation": "Periodo observado",
            "binding": {"row": 0, "column": "revenue", "evidence_id": "evidence-a"}
        }]
    })
}

pub(crate) fn spec(snapshot: &AnalysisSnapshot) -> MotionSpec {
    MotionSpec::from_value(&spec_value(snapshot)).unwrap()
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn shape(error: ServiceError) -> (u16, String, String) {
    (error.status, error.code, error.message)
}

pub(crate) async fn status(worker: &MotionWorker, job_id: &str) -> String {
    worker.metadata(job_id).await.unwrap()["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[derive(Clone, Copy)]
pub(crate) enum Render {
    Video,
    Nothing,
}

pub(crate) struct Scripted {
    pub(crate) render: Render,
}

#[async_trait]
impl JobRunner for Scripted {
    async fn run(
        &self,
        directory: &Path,
        command: &[OsString],
        _timeout: Duration,
    ) -> ServiceResult<CompletedProcess> {
        let words: Vec<String> = command
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let done = |returncode: i32, stdout: &str, stderr: &str| {
            Ok(CompletedProcess {
                returncode,
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            })
        };
        match words.get(1).map(String::as_str) {
            Some("build") => {
                let target = PathBuf::from(words.last().unwrap());
                std::fs::create_dir_all(target.join("release")).unwrap();
                let engine = if cfg!(windows) {
                    "dataviz-motion.exe"
                } else {
                    "dataviz-motion"
                };
                std::fs::write(target.join("release").join(engine), b"scripted engine").unwrap();
                done(0, "", "scripted build")
            }
            Some("inspect") => done(0, "{}\n", ""),
            Some("render") => {
                if matches!(self.render, Render::Video) {
                    std::fs::write(directory.join("out.mp4"), b"scripted video").unwrap();
                }
                done(0, "", "")
            }
            _ => done(2, "", "unexpected command"),
        }
    }
}

pub(crate) fn scripted() -> Scripted {
    Scripted {
        render: Render::Video,
    }
}
