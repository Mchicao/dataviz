use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;

use crate::snapshot::AnalysisSnapshot;
use crate::test_support::*;
use crate::worker::{MotionWorker, MotionWorkerOptions, SnapshotAuthorizer};

struct Gate {
    blocked: AtomicBool,
    entered: Notify,
}

#[async_trait]
impl SnapshotAuthorizer for Gate {
    async fn authorize(&self, _snapshot: &AnalysisSnapshot) -> bool {
        if self.blocked.load(Ordering::SeqCst) {
            self.entered.notify_one();
            std::future::pending::<()>().await;
        }
        true
    }
}

fn single_job(fixture: &Fixture) -> MotionWorkerOptions {
    MotionWorkerOptions {
        max_jobs: 1,
        ..fixture.options()
    }
}

async fn wait_for_jobs(worker: &MotionWorker, count: usize) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while worker.state.lock().await.jobs.len() != count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dropping_prepare_during_authorization_releases_its_capacity() {
    let fixture = Fixture::new(Probe::Video);
    let gate = Arc::new(Gate {
        blocked: AtomicBool::new(true),
        entered: Notify::new(),
    });
    let worker = MotionWorker::new(single_job(&fixture), gate.clone(), fixture.approval.clone())
        .await
        .unwrap();
    let snapshot = snapshot();
    let spec = spec(&snapshot);
    let mut abandoned = Box::pin(worker.prepare(&spec, &snapshot, None));
    tokio::select! {
        _ = &mut abandoned => panic!("prepare finished while authorization was blocked"),
        () = gate.entered.notified() => {}
    }
    let refused = worker.prepare(&spec, &snapshot, None).await.unwrap_err();
    assert_eq!(refused.status, 503);
    drop(abandoned);
    gate.blocked.store(false, Ordering::SeqCst);
    worker.prepare(&spec, &snapshot, None).await.unwrap();
}

#[tokio::test]
async fn dropping_prepare_during_persistence_discards_the_unfinished_job() {
    let fixture = Fixture::new(Probe::Video);
    let options = single_job(&fixture);
    let worker = fixture.worker(options.clone(), 0).await;
    let snapshot = snapshot();
    let spec = spec(&snapshot);
    let persistence = worker.persistence.lock().await;
    let mut abandoned = Box::pin(worker.prepare(&spec, &snapshot, None));
    tokio::select! {
        _ = &mut abandoned => panic!("prepare finished while persistence was blocked"),
        () = wait_for_jobs(&worker, 1) => {}
    }
    drop(abandoned);
    drop(persistence);
    wait_for_jobs(&worker, 0).await;
    assert_eq!(std::fs::read_dir(&options.root).unwrap().count(), 0);
    worker.prepare(&spec, &snapshot, None).await.unwrap();
}
