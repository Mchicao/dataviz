use std::collections::{BTreeMap, HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dataviz_service_core::{Job, ServiceError, ServiceResult};
use dataviz_service_migration::errors::{JobFailure, invalid_migration_input};
use dataviz_service_migration::listener::{
    JobListenerFactory, JobNotificationListener, ListenerError,
};
use dataviz_service_migration::worker::{
    CheckpointWriter, DurableJobStore, JobCompletion, JobHandler, ProductionWorker,
    VersionJobCompletion, VersionMaterialization,
};
use dataviz_service_migration::worker_loop::{BeforePoll, WorkerClock, WorkerLoop};
use dataviz_service_migration::{JobDispatcher, dispatch};
use dataviz_service_migration::{TenantDirectory, Tenants};
use serde_json::{Map, Value, json};
use tokio::sync::Notify;

fn job(id: &str, tenant: &str, job_type: &str) -> Job {
    serde_json::from_value(json!({
        "id": id,
        "tenant_id": tenant,
        "project_id": "project-a",
        "version_id": "version-a",
        "job_type": job_type,
        "status": "RUNNING",
        "idempotency_key": "request-1",
        "created_at": "2026-01-01T00:00:00Z",
        "started_at": null,
        "completed_at": null,
        "error_code": null,
        "error_message": null,
    }))
    .unwrap()
}

#[derive(Default)]
struct FakeStore {
    events: Mutex<Vec<String>>,
    claims: Mutex<Vec<String>>,
    failures: Mutex<Vec<String>>,
    queues: Mutex<HashMap<String, VecDeque<Job>>>,
    persisted: Option<Value>,
    cancel_at_checkpoint: Option<usize>,
    lose_lease_on_complete: bool,
    lose_lease_on_failure: bool,
    cancelled: AtomicBool,
    maintenance: AtomicUsize,
}

impl FakeStore {
    fn with_job(job: Job) -> Self {
        let store = Self::default();
        store.enqueue(job);
        store
    }

    fn enqueue(&self, job: Job) {
        self.queues
            .lock()
            .unwrap()
            .entry(job.tenant_id.clone())
            .or_default()
            .push_back(job);
    }

    fn record(&self, event: impl Into<String>) {
        self.events.lock().unwrap().push(event.into());
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn held(&self) -> bool {
        !self.cancelled.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DurableJobStore for FakeStore {
    async fn recover_expired_jobs(&self, tenant_id: &str) -> ServiceResult<(u64, u64)> {
        self.record(format!("recover:{tenant_id}"));
        Ok((0, 0))
    }

    async fn claim_job(
        &self,
        tenant_id: &str,
        lease_seconds: u32,
    ) -> ServiceResult<Option<(Job, String)>> {
        self.record(format!("claim:{tenant_id}:{lease_seconds}"));
        self.claims.lock().unwrap().push(tenant_id.to_owned());
        let job = self
            .queues
            .lock()
            .unwrap()
            .get_mut(tenant_id)
            .and_then(VecDeque::pop_front);
        Ok(job.map(|job| (job, "lease".to_owned())))
    }

    async fn get_job_input(&self, _: &str, _: &str) -> ServiceResult<Map<String, Value>> {
        Ok(Map::from_iter([("source".to_owned(), json!("artifact-1"))]))
    }

    async fn get_job_checkpoint(
        &self,
        tenant_id: &str,
        job_id: &str,
    ) -> ServiceResult<Option<Value>> {
        self.record(format!("load_checkpoint:{tenant_id}:{job_id}"));
        Ok(self.persisted.clone())
    }

    async fn heartbeat_job(&self, _: &str, _: &str, _: &str, _: u32) -> ServiceResult<bool> {
        self.record("heartbeat");
        Ok(self.held())
    }

    async fn checkpoint_job(&self, _: &str, _: &str, _: &str, _: &Value) -> ServiceResult<bool> {
        self.record("checkpoint");
        let written = self
            .events()
            .iter()
            .filter(|event| *event == "checkpoint")
            .count();
        if Some(written) == self.cancel_at_checkpoint {
            self.cancelled.store(true, Ordering::SeqCst);
        }
        Ok(self.held())
    }

    async fn complete_job(&self, _: &str, _: &str, _: &str, _: &Value) -> ServiceResult<bool> {
        self.record("complete");
        Ok(!self.lose_lease_on_complete && self.held())
    }

    async fn complete_version_job(
        &self,
        _: &Job,
        _: &str,
        _: &VersionJobCompletion,
    ) -> ServiceResult<bool> {
        self.record("complete_version");
        let waiting = self.maintenance.load(Ordering::SeqCst);
        if waiting > 0 {
            self.maintenance.store(waiting - 1, Ordering::SeqCst);
            return Err(ServiceError::dataset_maintenance("Maintenance is active."));
        }
        Ok(!self.lose_lease_on_complete && self.held())
    }

    async fn fail_job(
        &self,
        _: &str,
        _: &str,
        _: &str,
        error_code: &str,
        error_message: &str,
        retryable: bool,
    ) -> ServiceResult<bool> {
        self.record(format!("fail:{error_code}:{retryable}"));
        self.failures.lock().unwrap().push(error_message.to_owned());
        Ok(!self.lose_lease_on_failure && self.held())
    }
}

type Outcome = Box<dyn Fn(&Job) -> Result<JobCompletion, JobFailure> + Send + Sync>;

struct ScriptedHandler {
    checkpoints: usize,
    resumed: Mutex<Vec<Option<Value>>>,
    outcome: Outcome,
}

impl ScriptedHandler {
    fn new(
        checkpoints: usize,
        outcome: impl Fn(&Job) -> Result<JobCompletion, JobFailure> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            checkpoints,
            resumed: Mutex::default(),
            outcome: Box::new(outcome),
        })
    }

    fn succeeding(checkpoints: usize) -> Arc<Self> {
        Self::new(checkpoints, |_| {
            Ok(JobCompletion::Result(json!({"ok": true})))
        })
    }
}

#[async_trait]
impl JobHandler for ScriptedHandler {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        assert_eq!(input["source"], "artifact-1");
        self.resumed.lock().unwrap().push(resume.cloned());
        for step in 0..self.checkpoints {
            checkpoint.checkpoint(json!({"step": step})).await?;
        }
        (self.outcome)(job)
    }
}

fn worker(store: &Arc<FakeStore>, handler: Arc<dyn JobHandler>) -> ProductionWorker {
    ProductionWorker::new(store.clone(), handler, 10, 1).unwrap()
}

fn lease_was_lost(outcome: Result<Option<Job>, JobFailure>) -> bool {
    matches!(outcome, Err(JobFailure::LeaseLost(_)))
}

#[tokio::test]
async fn worker_recovers_claims_checkpoints_and_completes() {
    let store = Arc::new(FakeStore::with_job(job("job-1", "tenant-a", "compile")));
    let completed = worker(&store, ScriptedHandler::succeeding(1))
        .run_once("tenant-a")
        .await
        .unwrap();
    assert_eq!(completed.unwrap().id, "job-1");
    assert_eq!(
        store.events(),
        [
            "recover:tenant-a",
            "claim:tenant-a:10",
            "load_checkpoint:tenant-a:job-1",
            "checkpoint",
            "complete",
        ]
    );
}

#[tokio::test]
async fn worker_retries_unexpected_failures_without_exposing_them() {
    for panics in [false, true] {
        let store = Arc::new(FakeStore::with_job(job("job-1", "tenant-a", "compile")));
        let handler = ScriptedHandler::new(0, move |_| {
            assert!(!panics, "secret detail");
            Err(ServiceError::internal("secret detail").into())
        });
        worker(&store, handler).run_once("tenant-a").await.unwrap();
        assert_eq!(
            store.events().last().unwrap(),
            "fail:INTERNAL_JOB_ERROR:true"
        );
        assert_eq!(
            *store.failures.lock().unwrap(),
            ["The job failed unexpectedly."]
        );
    }
}

fn imported() -> Result<JobCompletion, JobFailure> {
    Ok(JobCompletion::Version(Box::new(VersionJobCompletion {
        images: BTreeMap::new(),
        result: json!({}),
        materialization: VersionMaterialization {
            render_plan: json!({}),
            runtime_results: json!({}),
            datasets: BTreeMap::new(),
            semantic_model: json!({}),
            presentation_ir: json!({}),
            interaction_ir: json!({}),
            credential_scan: json!({}),
            sources: Vec::new(),
            dataset_files: Arc::new(tempfile::tempdir().unwrap()),
        },
    })))
}

#[tokio::test]
async fn a_finished_import_waits_for_dataset_maintenance() {
    for (busy, wait, last) in [
        (2, Duration::from_secs(60), "complete_version"),
        (9, Duration::ZERO, "fail:DATASET_MAINTENANCE_ACTIVE:true"),
    ] {
        let store = Arc::new(FakeStore {
            maintenance: AtomicUsize::new(busy),
            ..FakeStore::with_job(job("job-1", "tenant-a", "compile"))
        });
        worker(&store, ScriptedHandler::new(0, |_| imported()))
            .with_maintenance_wait(Duration::from_millis(1), wait)
            .run_once("tenant-a")
            .await
            .unwrap();
        assert_eq!(store.events().last().unwrap(), last);
        assert_eq!(store.failures.lock().unwrap().len(), usize::from(busy == 9));
    }
}

#[tokio::test]
async fn worker_does_not_retry_sanitized_failures() {
    let store = Arc::new(FakeStore::with_job(job("job-1", "tenant-a", "compile")));
    let handler = ScriptedHandler::new(0, |_| {
        Err(
            dataviz_service_migration::errors::migration_input_error("FORMAT", "Wrong file.")
                .into(),
        )
    });
    worker(&store, handler).run_once("tenant-a").await.unwrap();
    assert_eq!(
        store.events().last().unwrap(),
        "fail:MIGRATION_INPUT_FORMAT:false"
    );
    assert_eq!(*store.failures.lock().unwrap(), ["Wrong file."]);
}

#[tokio::test]
async fn worker_reports_lease_loss_when_failure_write_is_rejected() {
    for unexpected in [true, false] {
        let store = Arc::new(FakeStore {
            lose_lease_on_failure: true,
            ..FakeStore::with_job(job("job-1", "tenant-a", "compile"))
        });
        let handler = ScriptedHandler::new(0, move |_| {
            if unexpected {
                Err(ServiceError::internal("failure").into())
            } else {
                Err(invalid_migration_input("Wrong file.").into())
            }
        });
        assert!(lease_was_lost(
            worker(&store, handler).run_once("tenant-a").await
        ));
        assert_eq!(store.failures.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn worker_refuses_to_complete_after_lease_loss() {
    let store = Arc::new(FakeStore {
        lose_lease_on_complete: true,
        ..FakeStore::with_job(job("job-1", "tenant-a", "compile"))
    });
    let outcome = worker(&store, ScriptedHandler::succeeding(0))
        .run_once("tenant-a")
        .await;
    assert!(lease_was_lost(outcome));
    assert!(store.failures.lock().unwrap().is_empty());
}

#[tokio::test]
async fn worker_hands_the_persisted_checkpoint_to_the_handler() {
    for persisted in [None, Some(json!({"step": "neutral_ir"}))] {
        let store = Arc::new(FakeStore {
            persisted: persisted.clone(),
            ..FakeStore::with_job(job("job-1", "tenant-a", "compile"))
        });
        let handler = ScriptedHandler::succeeding(0);
        worker(&store, handler.clone())
            .run_once("tenant-a")
            .await
            .unwrap();
        assert_eq!(*handler.resumed.lock().unwrap(), [persisted]);
    }
}

#[tokio::test]
async fn cancellation_is_observed_at_the_next_checkpoint() {
    let store = Arc::new(FakeStore {
        cancel_at_checkpoint: Some(2),
        ..FakeStore::with_job(job("job-1", "tenant-a", "compile"))
    });
    let outcome = worker(&store, ScriptedHandler::succeeding(3))
        .run_once("tenant-a")
        .await;
    assert!(lease_was_lost(outcome));
    let events = store.events();
    assert_eq!(
        events.iter().filter(|event| *event == "checkpoint").count(),
        2
    );
    assert!(!events.contains(&"complete".to_owned()));
}

struct Endless {
    ended: Arc<AtomicBool>,
}

struct EndsWithJob(Arc<AtomicBool>);

impl Drop for EndsWithJob {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl JobHandler for Endless {
    async fn handle(
        &self,
        _: &Job,
        _: &Map<String, Value>,
        _: &dyn CheckpointWriter,
        _: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        let _running = EndsWithJob(self.ended.clone());
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_lost_lease_stops_the_running_job() {
    let store = Arc::new(FakeStore::with_job(job("job-1", "tenant-a", "compile")));
    store.cancelled.store(true, Ordering::SeqCst);
    let ended = Arc::new(AtomicBool::new(false));
    let handler = Arc::new(Endless {
        ended: ended.clone(),
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(8),
        worker(&store, handler).run_once("tenant-a"),
    )
    .await
    .unwrap();
    assert!(lease_was_lost(outcome));
    assert!(ended.load(Ordering::SeqCst));
    assert!(store.failures.lock().unwrap().is_empty());
}

#[test]
fn heartbeat_must_fit_inside_the_lease() {
    let store: Arc<dyn DurableJobStore> = Arc::new(FakeStore::default());
    for heartbeat in [0, 10, 11] {
        assert!(
            ProductionWorker::new(store.clone(), ScriptedHandler::succeeding(0), 10, heartbeat)
                .is_err()
        );
    }
}

#[tokio::test]
async fn dispatcher_routes_known_job_types_and_rejects_the_rest() {
    let mut dispatcher = JobDispatcher::default();
    dispatcher.register(
        dispatch::JOB_TYPE_TABLEAU_IMPORT,
        ScriptedHandler::succeeding(0),
    );
    assert_eq!(dispatcher.job_types(), ["TABLEAU_IMPORT"]);
    let dispatcher: Arc<dyn JobHandler> = Arc::new(dispatcher);
    for (job_type, event) in [
        ("TABLEAU_IMPORT", "complete"),
        ("OTHER", "fail:UNSUPPORTED_JOB_TYPE:false"),
    ] {
        let store = Arc::new(FakeStore::with_job(job("job-1", "tenant-a", job_type)));
        worker(&store, dispatcher.clone())
            .run_once("tenant-a")
            .await
            .unwrap();
        assert_eq!(store.events().last().unwrap(), event);
    }
}

#[derive(Default)]
struct FakeClock {
    now: Mutex<f64>,
    sleeps: Mutex<Vec<f64>>,
    interrupt: bool,
    stop: Arc<Notify>,
}

impl FakeClock {
    fn advance(&self, seconds: f64) -> f64 {
        let mut now = self.now.lock().unwrap();
        *now += seconds;
        *now
    }
}

async fn interrupt(stop: &Notify) -> Infallible {
    stop.notify_one();
    std::future::pending().await
}

#[async_trait]
impl WorkerClock for FakeClock {
    fn now(&self) -> f64 {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, seconds: f64) {
        self.sleeps.lock().unwrap().push(seconds);
        if self.interrupt {
            match interrupt(&self.stop).await {}
        }
        self.advance(seconds);
    }
}

async fn run(worker: WorkerLoop, stop: Arc<Notify>) -> Result<(), String> {
    tokio::time::timeout(
        Duration::from_secs(30),
        worker.run_worker_loop(async move { stop.notified().await }),
    )
    .await
    .unwrap()
}

fn tenants(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn loop_rotates_fairly_and_sleeps_only_when_idle() {
    let store = Arc::new(FakeStore::default());
    store.enqueue(job("job-a", "tenant-a", "compile"));
    store.enqueue(job("job-b", "tenant-b", "compile"));
    let clock = Arc::new(FakeClock {
        interrupt: true,
        ..FakeClock::default()
    });
    let worker = WorkerLoop {
        clock: clock.clone(),
        ..WorkerLoop::new(
            store.clone(),
            ScriptedHandler::succeeding(0),
            tenants(&["tenant-a", "tenant-b"]),
        )
    };
    run(worker, clock.stop.clone()).await.unwrap();
    assert_eq!(
        *store.claims.lock().unwrap(),
        ["tenant-a", "tenant-b", "tenant-b", "tenant-a"]
    );
    assert_eq!(*clock.sleeps.lock().unwrap(), [5.0]);
}

#[tokio::test]
async fn loop_continues_after_lease_loss() {
    let store = Arc::new(FakeStore {
        lose_lease_on_complete: true,
        ..FakeStore::with_job(job("job-a", "tenant-a", "compile"))
    });
    let clock = Arc::new(FakeClock {
        interrupt: true,
        ..FakeClock::default()
    });
    let worker = WorkerLoop {
        clock: clock.clone(),
        ..WorkerLoop::new(
            store.clone(),
            ScriptedHandler::succeeding(0),
            tenants(&["tenant-a"]),
        )
    };
    run(worker, clock.stop.clone()).await.unwrap();
    assert_eq!(*store.claims.lock().unwrap(), ["tenant-a"]);
    assert_eq!(*clock.sleeps.lock().unwrap(), [5.0]);
}

#[tokio::test]
async fn loop_rejects_missing_tenants_and_invalid_intervals() {
    let build = |names: &[&str]| {
        WorkerLoop::new(
            Arc::new(FakeStore::default()),
            ScriptedHandler::succeeding(0),
            tenants(names),
        )
    };
    let mut slow = build(&["tenant-a"]);
    slow.idle_seconds = 61.0;
    let mut unbounded = build(&["tenant-a"]);
    unbounded.fallback_seconds = f64::INFINITY;
    for worker in [build(&[]), slow, unbounded] {
        assert!(run(worker, Arc::new(Notify::new())).await.is_err());
    }
}

struct Directory(Mutex<VecDeque<Option<Vec<String>>>>);

#[async_trait]
impl TenantDirectory for Directory {
    async fn active_tenants(&self) -> ServiceResult<Vec<String>> {
        let answer = self.0.lock().unwrap().pop_front().unwrap();
        answer.ok_or_else(ServiceError::database_busy)
    }
}

#[tokio::test]
async fn loop_follows_companies_that_are_added_or_suspended_without_a_restart() {
    let store = Arc::new(FakeStore::default());
    let clock = Arc::new(FakeClock::default());
    let directory = Arc::new(Directory(Mutex::new(VecDeque::from([
        None,
        Some(Vec::new()),
        Some(tenants(&["tenant-a"])),
        Some(tenants(&["tenant-a", "tenant-new"])),
        Some(tenants(&["tenant-new"])),
    ]))));
    let waits = Mutex::new(VecDeque::from([
        (5.0, Vec::new()),
        (60.0, Vec::new()),
        (1.0, tenants(&["tenant-new"])),
        (60.0, Vec::new()),
    ]));
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let script: WaitScript = Arc::new({
        let (clock, timeouts) = (clock.clone(), timeouts.clone());
        move |timeout| {
            timeouts.lock().unwrap().push(timeout);
            let Some((elapsed, payloads)) = waits.lock().unwrap().pop_front() else {
                return Wait::Interrupt;
            };
            clock.advance(elapsed);
            Wait::Payloads(payloads)
        }
    });
    let factory = FakeFactory(Box::new({
        let stop = clock.stop.clone();
        move || {
            Ok(FakeListener {
                script: script.clone(),
                closed: Arc::default(),
                stop: stop.clone(),
            })
        }
    }));
    let worker = WorkerLoop {
        clock: clock.clone(),
        listener_factory: Some(Arc::new(factory)),
        ..WorkerLoop::new(
            store.clone(),
            ScriptedHandler::succeeding(0),
            Tenants::Active(directory),
        )
    };
    run(worker, clock.stop.clone()).await.unwrap();
    assert_eq!(
        *store.claims.lock().unwrap(),
        ["tenant-a", "tenant-a", "tenant-new", "tenant-new"]
    );
    assert_eq!(*timeouts.lock().unwrap(), [5.0, 60.0, 60.0, 60.0, 60.0]);
}

enum Wait {
    Payloads(Vec<String>),
    Fail,
    Interrupt,
}

type WaitScript = Arc<dyn Fn(f64) -> Wait + Send + Sync>;

struct FakeListener {
    script: WaitScript,
    closed: Arc<AtomicBool>,
    stop: Arc<Notify>,
}

#[async_trait]
impl JobNotificationListener for FakeListener {
    async fn wait(&mut self, timeout_seconds: f64) -> Result<Vec<String>, ListenerError> {
        match (self.script)(timeout_seconds) {
            Wait::Payloads(payloads) => Ok(payloads),
            Wait::Fail => Err(ListenerError::Disconnected),
            Wait::Interrupt => match interrupt(&self.stop).await {},
        }
    }

    async fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

type Connect = Box<dyn Fn() -> Result<FakeListener, ListenerError> + Send + Sync>;

struct FakeFactory(Connect);

#[async_trait]
impl JobListenerFactory for FakeFactory {
    async fn connect(&self) -> Result<Box<dyn JobNotificationListener>, ListenerError> {
        (self.0)().map(|listener| Box::new(listener) as Box<dyn JobNotificationListener>)
    }
}

#[derive(Default)]
struct Ticks(Mutex<Vec<String>>);

#[async_trait]
impl BeforePoll for Ticks {
    async fn before_poll(&self, tenant_id: &str) -> ServiceResult<()> {
        self.0.lock().unwrap().push(tenant_id.to_owned());
        Ok(())
    }
}

async fn drains_one_tenant_without_postponing_the_fallback(at_deadline: &[&str]) {
    let store = Arc::new(FakeStore::default());
    let clock = Arc::new(FakeClock::default());
    let timeouts = Arc::new(Mutex::new(Vec::new()));
    let responses = Mutex::new(VecDeque::from([
        (1.0, tenants(&["tenant-foreign", " tenant-a", ""])),
        (1.0, tenants(&["tenant-b", "tenant-b"])),
        (0.0, Vec::new()),
        (0.0, Vec::new()),
        (58.0, tenants(at_deadline)),
    ]));
    let script: WaitScript = Arc::new({
        let (store, clock, timeouts) = (store.clone(), clock.clone(), timeouts.clone());
        move |timeout| {
            timeouts.lock().unwrap().push(timeout);
            let Some((elapsed, payloads)) = responses.lock().unwrap().pop_front() else {
                return Wait::Interrupt;
            };
            let now = clock.advance(elapsed);
            if (now - 2.0).abs() < f64::EPSILON && !payloads.is_empty() {
                store.enqueue(job("one", "tenant-b", "compile"));
                store.enqueue(job("two", "tenant-b", "compile"));
            }
            Wait::Payloads(payloads)
        }
    });
    let closed = Arc::new(AtomicBool::new(false));
    let factory = FakeFactory(Box::new({
        let (closed, stop) = (closed.clone(), clock.stop.clone());
        move || {
            Ok(FakeListener {
                script: script.clone(),
                closed: closed.clone(),
                stop: stop.clone(),
            })
        }
    }));
    let handled = Arc::new(Mutex::new(Vec::new()));
    let handler = ScriptedHandler::new(0, {
        let (handled, clock) = (handled.clone(), clock.clone());
        move |job| {
            handled.lock().unwrap().push((job.id.clone(), clock.now()));
            Ok(JobCompletion::Result(json!({})))
        }
    });
    let ticks = Arc::new(Ticks::default());
    let worker = WorkerLoop {
        clock: clock.clone(),
        before_poll: Some(ticks.clone()),
        listener_factory: Some(Arc::new(factory)),
        ..WorkerLoop::new(store.clone(), handler, tenants(&["tenant-a", "tenant-b"]))
    };
    run(worker, clock.stop.clone()).await.unwrap();

    assert_eq!(
        *timeouts.lock().unwrap(),
        [60.0, 59.0, 0.0, 0.0, 58.0, 60.0]
    );
    let expected = [
        "tenant-a", "tenant-b", "tenant-b", "tenant-b", "tenant-b", "tenant-a", "tenant-b",
    ];
    assert_eq!(*store.claims.lock().unwrap(), expected);
    assert_eq!(*ticks.0.lock().unwrap(), expected);
    assert_eq!(
        *handled.lock().unwrap(),
        [("one".to_owned(), 2.0), ("two".to_owned(), 2.0)]
    );
    assert!(clock.sleeps.lock().unwrap().is_empty());
    assert!(closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn notifications_target_one_tenant_and_keep_the_fallback_deadline() {
    drains_one_tenant_without_postponing_the_fallback(&[]).await;
    drains_one_tenant_without_postponing_the_fallback(&["tenant-b"]).await;
}

#[tokio::test]
async fn loop_polls_while_disconnected_and_resubscribes_before_catching_up() {
    let store = Arc::new(FakeStore::default());
    let clock = Arc::new(FakeClock::default());
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let dropped = Arc::new(AtomicBool::new(false));
    let restored = Arc::new(AtomicBool::new(false));
    let factory = FakeFactory(Box::new({
        let (store, clock, attempts) = (store.clone(), clock.clone(), attempts.clone());
        let (dropped, restored) = (dropped.clone(), restored.clone());
        move || {
            let count = {
                let mut attempts = attempts.lock().unwrap();
                attempts.push(clock.now());
                attempts.len()
            };
            let listener = |closed: &Arc<AtomicBool>, script: WaitScript| FakeListener {
                script,
                closed: closed.clone(),
                stop: clock.stop.clone(),
            };
            if count == 1 {
                return Ok(listener(&dropped, Arc::new(|_| Wait::Fail)));
            }
            assert!(dropped.load(Ordering::SeqCst));
            if count < 4 {
                store.enqueue(job(&format!("offline-{count}"), "tenant-a", "compile"));
                return Err(ListenerError::Unreachable);
            }
            store.enqueue(job("missed-notification", "tenant-b", "compile"));
            Ok(listener(
                &restored,
                Arc::new(|timeout| {
                    if timeout > 0.0 {
                        Wait::Interrupt
                    } else {
                        Wait::Payloads(Vec::new())
                    }
                }),
            ))
        }
    }));
    let handled = Arc::new(Mutex::new(Vec::new()));
    let handler = ScriptedHandler::new(0, {
        let handled = handled.clone();
        move |job| {
            handled.lock().unwrap().push(job.id.clone());
            Ok(JobCompletion::Result(json!({})))
        }
    });
    let worker = WorkerLoop {
        clock: clock.clone(),
        idle_seconds: 1.0,
        listener_factory: Some(Arc::new(factory)),
        ..WorkerLoop::new(store, handler, tenants(&["tenant-a", "tenant-b"]))
    };
    run(worker, clock.stop.clone()).await.unwrap();

    assert_eq!(*attempts.lock().unwrap(), [0.0, 1.0, 3.0, 7.0]);
    assert_eq!(*clock.sleeps.lock().unwrap(), [1.0; 7]);
    assert_eq!(
        *handled.lock().unwrap(),
        ["offline-2", "offline-3", "missed-notification"]
    );
    assert!(restored.load(Ordering::SeqCst));
}
