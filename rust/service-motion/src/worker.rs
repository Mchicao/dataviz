use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::errors::{denied, invalid};
use crate::paths::resolve;
use crate::process::{CompletedProcess, OUTPUT_LIMIT, Running};
use crate::snapshot::{AnalysisSnapshot, Freshness};
use dataviz_service_core::ServiceResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionTimeouts {
    pub build: Duration,
    pub inspect: Duration,
    pub render: Duration,
    pub probe: Duration,
}

impl Default for MotionTimeouts {
    fn default() -> Self {
        Self {
            build: Duration::from_secs(600),
            inspect: Duration::from_secs(120),
            render: Duration::from_secs(600),
            probe: Duration::from_secs(30),
        }
    }
}

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

#[derive(Clone)]
pub struct MotionWorkerOptions {
    pub root: PathBuf,
    pub font_file: PathBuf,
    pub font_family: String,
    pub cargo_lock: Option<PathBuf>,
    pub build_environment: BTreeMap<String, String>,
    pub inherit_environment: bool,
    pub target_directory: Option<PathBuf>,
    pub program_directories: Vec<PathBuf>,
    pub clock: Option<Clock>,
    pub max_jobs: usize,
    pub max_output_bytes: usize,
    pub timeouts: MotionTimeouts,
}

impl Default for MotionWorkerOptions {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            font_file: PathBuf::new(),
            font_family: "Inter".to_owned(),
            cargo_lock: None,
            build_environment: BTreeMap::new(),
            inherit_environment: true,
            target_directory: None,
            program_directories: Vec::new(),
            clock: None,
            max_jobs: 32,
            max_output_bytes: OUTPUT_LIMIT,
            timeouts: MotionTimeouts::default(),
        }
    }
}

#[async_trait]
pub trait SnapshotAuthorizer: Send + Sync {
    async fn authorize(&self, snapshot: &AnalysisSnapshot) -> bool;
}

#[async_trait]
pub trait RenderApproval: Send + Sync {
    async fn approve_render(&self, job_id: &str) -> bool;
}

#[async_trait]
pub(crate) trait JobRunner: Send + Sync {
    async fn run(
        &self,
        directory: &Path,
        command: &[OsString],
        timeout: Duration,
    ) -> ServiceResult<CompletedProcess>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMotion {
    pub job_id: String,
    pub directory: PathBuf,
    pub snapshot_id: String,
    pub snapshot_hash: String,
}

pub(crate) struct JobEntry {
    pub prepared: PreparedMotion,
    pub snapshot: Arc<AnalysisSnapshot>,
    pub hashes: BTreeMap<String, String>,
}

#[derive(Default)]
pub(crate) struct State {
    pub jobs: HashMap<String, JobEntry>,
    pub order: Vec<String>,
    pub results: HashMap<String, Map<String, Value>>,
    pub claimed: HashSet<String>,
    pub processes: HashMap<String, Running>,
    pub preparing: Arc<AtomicUsize>,
}

pub struct MotionWorker {
    pub(crate) root: PathBuf,
    pub(crate) font_file: PathBuf,
    pub(crate) font_family: String,
    pub(crate) cargo_lock: Option<PathBuf>,
    pub(crate) build_environment: BTreeMap<String, String>,
    pub(crate) inherit_environment: bool,
    pub(crate) target_directory: PathBuf,
    pub(crate) program_directories: Vec<PathBuf>,
    pub(crate) clock: Clock,
    pub(crate) max_jobs: usize,
    pub(crate) max_output_bytes: usize,
    pub(crate) timeouts: MotionTimeouts,
    pub(crate) authorize: Arc<dyn SnapshotAuthorizer>,
    pub(crate) approve_render: Arc<dyn RenderApproval>,
    pub(crate) runner: Option<Arc<dyn JobRunner>>,
    pub(crate) state: Arc<tokio::sync::Mutex<State>>,
    pub(crate) executing: Arc<tokio::sync::Mutex<HashSet<String>>>,
    pub(crate) persistence: tokio::sync::Mutex<()>,
    pub(crate) build_lock: tokio::sync::Mutex<()>,
}

impl MotionWorker {
    pub async fn new(
        options: MotionWorkerOptions,
        authorize: Arc<dyn SnapshotAuthorizer>,
        approve_render: Arc<dyn RenderApproval>,
    ) -> ServiceResult<Self> {
        Self::with_runner(options, authorize, approve_render, None).await
    }

    pub(crate) async fn with_runner(
        options: MotionWorkerOptions,
        authorize: Arc<dyn SnapshotAuthorizer>,
        approve_render: Arc<dyn RenderApproval>,
        runner: Option<Arc<dyn JobRunner>>,
    ) -> ServiceResult<Self> {
        if options.max_jobs == 0 {
            return Err(invalid("max_jobs must be positive"));
        }
        let root = resolve(&options.root).await;
        let font_file = resolve(&options.font_file).await;
        let cargo_lock = match options.cargo_lock {
            Some(path) => Some(resolve(&path).await),
            None => None,
        };
        let target_directory = match options.target_directory {
            Some(path) => resolve(&path).await,
            None => resolve(&root.join("cargo-target")).await,
        };
        let clock: Clock = match options.clock {
            Some(clock) => clock,
            None => Arc::new(Utc::now),
        };
        let worker = Self {
            root,
            font_file,
            font_family: options.font_family,
            cargo_lock,
            build_environment: options.build_environment,
            inherit_environment: options.inherit_environment,
            target_directory,
            program_directories: options.program_directories,
            clock,
            max_jobs: options.max_jobs,
            max_output_bytes: options.max_output_bytes,
            timeouts: options.timeouts,
            authorize,
            approve_render,
            runner,
            state: Arc::new(tokio::sync::Mutex::new(State::default())),
            executing: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
            persistence: tokio::sync::Mutex::new(()),
            build_lock: tokio::sync::Mutex::new(()),
        };
        worker.recover().await;
        let mut state = worker.state.lock().await;
        worker.prune(&mut state, false).await;
        drop(state);
        Ok(worker)
    }

    pub(crate) fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub(crate) async fn check_snapshot(&self, snapshot: &AnalysisSnapshot) -> ServiceResult<()> {
        if !self.authorize.authorize(snapshot).await {
            return Err(denied("snapshot revocado o inaccesible"));
        }
        if self.now() >= snapshot.expires_at.as_chrono() || snapshot.freshness != Freshness::Fresh {
            return Err(denied(
                "Motion requiere snapshot vigente y frescura demostrada",
            ));
        }
        Ok(())
    }

    pub(crate) async fn status(&self, job_id: &str) -> Option<String> {
        self.state
            .lock()
            .await
            .results
            .get(job_id)
            .and_then(|result| status_of(result))
            .map(str::to_owned)
    }

    pub(crate) fn cancelled_in(state: &State, job_id: &str) -> bool {
        state
            .results
            .get(job_id)
            .and_then(|result| status_of(result))
            == Some("cancelled")
    }

    pub(crate) async fn which(&self, program: &str) -> Option<PathBuf> {
        crate::process::which(program, &self.program_directories).await
    }
}

pub(crate) fn status_of(result: &Map<String, Value>) -> Option<&str> {
    result.get("status").and_then(Value::as_str)
}

pub fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(dataviz_pycompat::truthy)
}

pub fn py_float(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(number) => number.to_string().parse::<f64>().ok(),
        Value::String(text) => dataviz_pycompat::parse_float(text),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

pub fn py_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) => {
            let token = number.to_string();
            if token.contains(['.', 'e', 'E']) {
                token.parse::<f64>().ok().map(|float| float as i64)
            } else {
                token.parse::<i64>().ok()
            }
        }
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

pub fn number_equals(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(Value::Number(left)), Some(Value::Number(right))) => {
            let (left_text, right_text) = (left.to_string(), right.to_string());
            let integral = |text: &str| !text.contains(['.', 'e', 'E']);
            if integral(&left_text) && integral(&right_text) {
                left_text == right_text
            } else {
                left.as_f64() == right.as_f64()
            }
        }
        _ => false,
    }
}
