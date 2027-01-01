use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dataviz_service_core::ServiceResult;

use crate::errors::JobFailure;
use crate::listener::{
    JobListenerFactory, JobNotificationListener, ListenerError, valid_tenant_payload,
};
use crate::tenants::Tenants;
use crate::worker::{
    DEFAULT_HEARTBEAT_SECONDS, DEFAULT_LEASE_SECONDS, DurableJobStore, JobHandler, ProductionWorker,
};

pub const DEFAULT_IDLE_SECONDS: f64 = 5.0;
pub const DEFAULT_FALLBACK_SECONDS: f64 = 60.0;
pub const MAX_FALLBACK_SECONDS: f64 = 300.0;
const MAX_RECONNECT_SECONDS: f64 = 60.0;

#[async_trait]
pub trait WorkerClock: Send + Sync {
    fn now(&self) -> f64;
    async fn sleep(&self, seconds: f64);
}

pub struct MonotonicClock {
    origin: Instant,
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

#[async_trait]
impl WorkerClock for MonotonicClock {
    fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    async fn sleep(&self, seconds: f64) {
        tokio::time::sleep(Duration::try_from_secs_f64(seconds).unwrap_or_default()).await;
    }
}

#[async_trait]
pub trait BeforePoll: Send + Sync {
    async fn before_poll(&self, tenant_id: &str) -> ServiceResult<()>;
}

struct WorkerWakeup {
    tenants: BTreeSet<String>,
    factory: Option<Arc<dyn JobListenerFactory>>,
    idle_seconds: f64,
    fallback_seconds: f64,
    clock: Arc<dyn WorkerClock>,
    listener: Option<Box<dyn JobNotificationListener>>,
    full_sweep_at: f64,
    reconnect_at: f64,
    reconnect_delay: f64,
    follows_directory: bool,
    refresh_tenants: bool,
}

impl WorkerWakeup {
    async fn close(&mut self) {
        if let Some(mut listener) = self.listener.take() {
            listener.close().await;
        }
    }

    async fn listener_failed(&mut self, error: ListenerError) {
        self.close().await;
        self.reconnect_at = self.clock.now() + self.reconnect_delay;
        self.reconnect_delay = (self.reconnect_delay * 2.0).min(MAX_RECONNECT_SECONDS);
        tracing::warn!(%error, "worker_listener_failed");
    }

    fn full_sweep(&mut self) -> BTreeSet<String> {
        self.full_sweep_at = self.clock.now() + self.fallback_seconds;
        self.refresh_tenants = self.follows_directory;
        self.tenants.clone()
    }

    async fn next_sweep(&mut self, progressed: &BTreeSet<String>) -> BTreeSet<String> {
        if self.listener.is_none()
            && let Some(factory) = self.factory.clone()
            && self.clock.now() >= self.reconnect_at
        {
            match factory.connect().await {
                Ok(listener) => {
                    self.listener = Some(listener);
                    self.reconnect_delay = 1.0;
                    return self.full_sweep();
                }
                Err(error) => self.listener_failed(error).await,
            }
        }
        loop {
            let remaining = self.full_sweep_at - self.clock.now();
            let Some(listener) = self.listener.as_mut() else {
                if progressed.is_empty() {
                    self.clock.sleep(self.idle_seconds).await;
                }
                if self.clock.now() >= self.full_sweep_at {
                    return self.full_sweep();
                }
                return self.tenants.clone();
            };
            if remaining <= 0.0 {
                return self.full_sweep();
            }
            let timeout = if progressed.is_empty() {
                remaining
            } else {
                0.0
            };
            let payloads = match listener.wait(timeout).await {
                Ok(payloads) => payloads,
                Err(error) => {
                    self.listener_failed(error).await;
                    return self.tenants.clone();
                }
            };
            if self.follows_directory
                && payloads
                    .iter()
                    .any(|payload| !self.tenants.contains(payload) && valid_tenant_payload(payload))
            {
                return self.full_sweep();
            }
            let mut active: BTreeSet<String> = payloads
                .into_iter()
                .filter(|payload| self.tenants.contains(payload) && valid_tenant_payload(payload))
                .collect();
            active.extend(progressed.iter().cloned());
            if !active.is_empty() {
                if self.clock.now() >= self.full_sweep_at {
                    return self.full_sweep();
                }
                return active;
            }
        }
    }
}

pub struct WorkerLoop {
    pub store: Arc<dyn DurableJobStore>,
    pub handler: Arc<dyn JobHandler>,
    pub tenants: Tenants,
    pub idle_seconds: f64,
    pub fallback_seconds: f64,
    pub lease_seconds: u32,
    pub heartbeat_seconds: u32,
    pub before_poll: Option<Arc<dyn BeforePoll>>,
    pub listener_factory: Option<Arc<dyn JobListenerFactory>>,
    pub clock: Arc<dyn WorkerClock>,
}

impl WorkerLoop {
    pub fn new(
        store: Arc<dyn DurableJobStore>,
        handler: Arc<dyn JobHandler>,
        tenants: impl Into<Tenants>,
    ) -> Self {
        Self {
            store,
            handler,
            tenants: tenants.into(),
            idle_seconds: DEFAULT_IDLE_SECONDS,
            fallback_seconds: DEFAULT_FALLBACK_SECONDS,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            heartbeat_seconds: DEFAULT_HEARTBEAT_SECONDS,
            before_poll: None,
            listener_factory: None,
            clock: Arc::new(MonotonicClock::default()),
        }
    }

    pub async fn run_worker_loop<S>(self, shutdown: S) -> Result<(), String>
    where
        S: Future<Output = ()>,
    {
        if matches!(&self.tenants, Tenants::Listed(tenants) if tenants.is_empty()) {
            return Err("At least one tenant is required".into());
        }
        if !(self.idle_seconds > 0.0 && self.idle_seconds <= 60.0) {
            return Err("idle_seconds must be in (0, 60]".into());
        }
        if !(1.0..=MAX_FALLBACK_SECONDS).contains(&self.fallback_seconds) {
            return Err("fallback_seconds must be in [1, 300]".into());
        }
        let worker = ProductionWorker::new(
            Arc::clone(&self.store),
            Arc::clone(&self.handler),
            self.lease_seconds,
            self.heartbeat_seconds,
        )?;
        let (listed, follows_directory) = match &self.tenants {
            Tenants::Listed(tenants) => (tenants.clone(), false),
            Tenants::Active(_) => (Vec::new(), true),
        };
        let mut wakeup = WorkerWakeup {
            tenants: listed.iter().cloned().collect(),
            factory: self.listener_factory.clone(),
            idle_seconds: self.idle_seconds,
            fallback_seconds: self.fallback_seconds,
            clock: Arc::clone(&self.clock),
            listener: None,
            full_sweep_at: 0.0,
            reconnect_at: f64::NEG_INFINITY,
            reconnect_delay: 1.0,
            follows_directory,
            refresh_tenants: follows_directory,
        };
        tokio::select! {
            biased;
            () = shutdown => tracing::info!("worker_loop_stopped"),
            () = self.sweep(&worker, &mut wakeup, listed) => {}
        }
        wakeup.close().await;
        Ok(())
    }

    async fn sweep(
        &self,
        worker: &ProductionWorker,
        wakeup: &mut WorkerWakeup,
        mut tenants: Vec<String>,
    ) {
        let mut rotation = 0;
        let mut progressed: BTreeSet<String> = tenants.iter().cloned().collect();
        loop {
            let mut active = wakeup.next_sweep(&progressed).await;
            if wakeup.refresh_tenants {
                match self.tenants.current().await {
                    Ok(found) => {
                        wakeup.refresh_tenants = false;
                        wakeup.tenants = found.iter().cloned().collect();
                        active.clone_from(&wakeup.tenants);
                        tenants = found;
                    }
                    Err(error) => {
                        tracing::error!(error_code = %error.code, "worker_tenants_failed");
                        wakeup.full_sweep_at = self.clock.now() + self.idle_seconds;
                    }
                }
            }
            progressed.clear();
            for offset in 0..tenants.len() {
                let tenant_id = &tenants[(rotation + offset) % tenants.len()];
                if active.contains(tenant_id) && self.poll(worker, tenant_id).await {
                    progressed.insert(tenant_id.clone());
                }
            }
            rotation = (rotation + 1) % tenants.len().max(1);
            tokio::task::yield_now().await;
        }
    }

    async fn poll(&self, worker: &ProductionWorker, tenant_id: &str) -> bool {
        if let Some(before_poll) = &self.before_poll
            && let Err(error) = before_poll.before_poll(tenant_id).await
        {
            tracing::error!(tenant = tenant_id, error_code = %error.code, "worker_poll_failed");
            return false;
        }
        match worker.run_once(tenant_id).await {
            Ok(job) => job.is_some(),
            Err(JobFailure::LeaseLost(_)) => {
                tracing::warn!(tenant = tenant_id, "job_lease_lost_in_loop");
                false
            }
            Err(JobFailure::Service(error)) => {
                tracing::error!(tenant = tenant_id, error_code = %error.code, "worker_poll_failed");
                false
            }
        }
    }
}
