use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};

use crate::MotionWorkerOptions;
use crate::snapshot::AnalysisSnapshot;
use crate::test_support::*;

#[tokio::test]
async fn prepare_writes_the_controlled_bundle_and_persists_its_state() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.worker(fixture.options(), 0).await;
    let snapshot = snapshot();
    let spec = spec(&snapshot);
    let prepared = worker
        .prepare(&spec, &snapshot, Some("owner"))
        .await
        .unwrap();
    let directory = &prepared.directory;
    assert_eq!(prepared.job_id.len(), 32);
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "captions.vtt",
        "motion.json",
        "manifest.json",
        "state.json",
        "src/main.rs",
        "media/font.ttf",
    ] {
        assert!(directory.join(name).is_file(), "{name}");
    }
    let captions = std::fs::read_to_string(directory.join("captions.vtt")).unwrap();
    let expected = crate::compile_motion(&spec, &snapshot, "Inter")
        .unwrap()
        .captions_vtt;
    if cfg!(windows) {
        assert_eq!(captions, expected.replace('\n', "\r\n"));
    } else {
        assert_eq!(captions, expected);
    }
    let metadata = worker.metadata(&prepared.job_id).await.unwrap();
    let keys: Vec<&str> = metadata
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        &keys[..4],
        ["schema_version", "engine", "engine_version", "motion_id"]
    );
    assert_eq!(
        &keys[keys.len() - 5..],
        ["job_id", "principal_id", "spec_hash", "status", "attempts"]
    );
    assert_eq!(metadata["status"], "prepared");
    assert_eq!(metadata["attempts"].as_u64(), Some(0));
    assert_eq!(metadata["principal_id"], "owner");
    assert_eq!(metadata["spec_hash"], crate::spec_hash(&spec).as_str());
    assert_eq!(worker.get_spec(&prepared.job_id).await.unwrap(), spec);
    assert_eq!(
        worker.get_snapshot(&prepared.job_id).await.unwrap(),
        snapshot
    );
    assert!(
        worker
            .get_captions(&prepared.job_id)
            .await
            .unwrap()
            .is_file()
    );
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(directory.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["result"]["status"], "prepared");
    assert_eq!(
        state["hashes"]["Cargo.lock"],
        digest(b"version = 4\n").as_str()
    );
    assert_eq!(
        state["hashes"]["media/font.ttf"],
        digest(b"fixture font").as_str()
    );
}

#[tokio::test]
async fn foreign_or_modified_bundle_files_fail_closed() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.worker(fixture.options(), 0).await;
    let snapshot = snapshot();
    let first = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let second = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let captions = first.directory.join("captions.vtt");
    let original = std::fs::read(&captions).unwrap();
    std::fs::write(&captions, b"tampered").unwrap();
    assert_eq!(
        shape(worker.metadata(&first.job_id).await.unwrap_err()),
        (
            403,
            "PERMISSION_DENIED".into(),
            "bundle modificado después de prepararlo".into()
        )
    );
    std::fs::write(&captions, original).unwrap();
    assert_eq!(status(&worker, &first.job_id).await, "prepared");
    std::fs::write(first.directory.join("intruder.txt"), b"x").unwrap();
    assert_eq!(
        shape(worker.get_spec(&first.job_id).await.unwrap_err()),
        (
            403,
            "PERMISSION_DENIED".into(),
            "archivo ajeno al bundle controlado".into()
        )
    );
    std::fs::write(second.directory.join("src").join("extra.rs"), b"x").unwrap();
    assert_eq!(
        shape(worker.get_output(&second.job_id).await.unwrap_err()),
        (
            403,
            "PERMISSION_DENIED".into(),
            "archivo ajeno a la plantilla controlada".into()
        )
    );
    std::fs::remove_file(second.directory.join("src").join("extra.rs")).unwrap();
    assert_eq!(status(&worker, &second.job_id).await, "prepared");
}

#[tokio::test]
async fn cancel_retry_and_approval_boundaries_follow_the_python_worker() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.worker(fixture.options(), 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, Some("owner"))
        .await
        .unwrap();
    let cancelled = worker.cancel(&job.job_id).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["render_verified"], false);
    assert_eq!(
        worker.cancel(&job.job_id).await.unwrap()["status"],
        "cancelled"
    );
    assert_eq!(
        shape(worker.get_output(&job.job_id).await.unwrap_err()),
        (
            503,
            "MOTION_DEPENDENCY_UNAVAILABLE".into(),
            "el job no contiene un vídeo aprobado".into()
        )
    );
    let retried = worker.retry(&job.job_id).await.unwrap();
    assert_ne!(retried.job_id, job.job_id);
    let metadata = worker.metadata(&retried.job_id).await.unwrap();
    assert_eq!(metadata["status"], "prepared");
    assert_eq!(metadata["principal_id"], "owner");
    assert_eq!(
        shape(worker.retry(&retried.job_id).await.unwrap_err()),
        (
            400,
            "INVALID_MOTION_REQUEST".into(),
            "retry requiere job fallido, cancelado o interrumpido".into()
        )
    );
    worker.claim(&retried.job_id).await.unwrap();
    let claimed = worker.metadata(&retried.job_id).await.unwrap();
    assert_eq!(
        (claimed["status"].clone(), claimed["attempts"].clone()),
        (json!("building"), json!(1))
    );
    worker.release_claim(&retried.job_id).await.unwrap();
    let released = worker.metadata(&retried.job_id).await.unwrap();
    assert_eq!(
        (released["status"].clone(), released["attempts"].clone()),
        (json!("prepared"), json!(0))
    );
    worker.claim(&retried.job_id).await.unwrap();
    let error = worker.execute(&retried.job_id, true).await.unwrap_err();
    assert_eq!(
        shape(error),
        (
            403,
            "PERMISSION_DENIED".into(),
            "render requiere aprobación humana del job".into()
        )
    );
    let failed = worker.metadata(&retried.job_id).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"], "render requiere aprobación humana del job");
    assert_eq!(failed["attempts"].as_u64(), Some(1));
    assert_eq!(
        shape(worker.cancel(&retried.job_id).await.unwrap_err()),
        (
            400,
            "INVALID_MOTION_REQUEST".into(),
            "el job ya terminó; no se puede cancelar".into()
        )
    );
    assert!(worker.release_claim(&retried.job_id).await.is_ok());
}

#[tokio::test]
async fn authorization_is_rechecked_before_every_read() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.worker(fixture.options(), 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    fixture.access.0.store(false, Ordering::SeqCst);
    let denied = "snapshot revocado o inaccesible".to_owned();
    for error in [
        worker.get_snapshot(&job.job_id).await.unwrap_err(),
        worker.get_spec(&job.job_id).await.unwrap_err(),
        worker.get_captions(&job.job_id).await.unwrap_err(),
        worker.get_output(&job.job_id).await.unwrap_err(),
        worker.metadata(&job.job_id).await.unwrap_err(),
        worker.cancel(&job.job_id).await.unwrap_err(),
        worker.claim(&job.job_id).await.unwrap_err(),
    ] {
        assert_eq!(
            shape(error),
            (403, "PERMISSION_DENIED".into(), denied.clone())
        );
    }
    fixture.access.0.store(true, Ordering::SeqCst);
    assert_eq!(status(&worker, &job.job_id).await, "prepared");
}

#[tokio::test]
async fn stale_or_expired_snapshots_are_refused_before_any_directory_is_created() {
    let fixture = Fixture::new(Probe::Video);
    let stale =
        AnalysisSnapshot::from_value(&snapshot_value("2026-10-08T00:00:30Z", "stale")).unwrap();
    let fresh =
        AnalysisSnapshot::from_value(&snapshot_value("2026-10-08T00:00:30Z", "fresh")).unwrap();
    let offset = Arc::new(AtomicI64::new(31));
    let options = MotionWorkerOptions {
        clock: Some(offset_clock(offset.clone())),
        ..fixture.options()
    };
    let worker = fixture.worker(options.clone(), 0).await;
    let error = worker
        .prepare(&spec(&stale), &stale, None)
        .await
        .unwrap_err();
    assert_eq!(
        shape(error),
        (
            403,
            "PERMISSION_DENIED".into(),
            "Motion requiere snapshot vigente y frescura demostrada".into()
        )
    );
    let error = worker
        .prepare(&spec(&fresh), &fresh, None)
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "Motion requiere snapshot vigente y frescura demostrada"
    );
    assert!(!options.root.exists());
    offset.store(0, Ordering::SeqCst);
    worker.prepare(&spec(&fresh), &fresh, None).await.unwrap();
}

#[tokio::test]
async fn jobs_are_recovered_and_interrupted_work_is_marked_after_a_restart() {
    let fixture = Fixture::new(Probe::Video);
    let snapshot = snapshot();
    let (first, second) = {
        let worker = fixture.worker(fixture.options(), 0).await;
        let first = worker
            .prepare(&spec(&snapshot), &snapshot, Some("owner"))
            .await
            .unwrap();
        let second = worker
            .prepare(&spec(&snapshot), &snapshot, None)
            .await
            .unwrap();
        worker.claim(&second.job_id).await.unwrap();
        (first, second)
    };
    let root = fixture.options().root;
    let foreign = root.join("0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("state.json"), b"{not json").unwrap();
    std::fs::create_dir_all(root.join("not-a-job")).unwrap();
    std::fs::write(root.join("not-a-job").join("state.json"), b"{}").unwrap();
    let restarted = fixture.worker(fixture.options(), 0).await;
    assert_eq!(status(&restarted, &first.job_id).await, "prepared");
    let interrupted = restarted.metadata(&second.job_id).await.unwrap();
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["render_verified"], false);
    assert_eq!(interrupted["attempts"].as_u64(), Some(1));
    assert_eq!(
        shape(restarted.claim(&second.job_id).await.unwrap_err()),
        (
            400,
            "INVALID_MOTION_REQUEST".into(),
            "el job no está preparado; use retry o regenerate".into()
        )
    );
    restarted.claim(&first.job_id).await.unwrap();
    let retried = restarted.retry(&second.job_id).await.unwrap();
    assert_eq!(retried.job_id.len(), 32);
    assert_eq!(
        restarted.metadata(&retried.job_id).await.unwrap()["status"],
        "prepared"
    );
}

#[tokio::test]
async fn pruning_removes_expired_jobs_and_terminal_jobs_only_when_full() {
    let fixture = Fixture::new(Probe::Video);
    let offset = Arc::new(AtomicI64::new(0));
    let options = MotionWorkerOptions {
        max_jobs: 2,
        clock: Some(offset_clock(offset.clone())),
        ..fixture.options()
    };
    let worker = fixture.worker(options.clone(), 0).await;
    let root = options.root;
    let soon =
        AnalysisSnapshot::from_value(&snapshot_value("2026-10-08T00:00:30Z", "fresh")).unwrap();
    let late = snapshot();
    let first = worker.prepare(&spec(&soon), &soon, None).await.unwrap();
    worker.prepare(&spec(&late), &late, None).await.unwrap();
    let error = worker.prepare(&spec(&late), &late, None).await.unwrap_err();
    assert_eq!(
        shape(error),
        (
            503,
            "MOTION_DEPENDENCY_UNAVAILABLE".into(),
            "límite de trabajos Motion alcanzado".into()
        )
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
    offset.store(31, Ordering::SeqCst);
    let third = worker.prepare(&spec(&late), &late, None).await.unwrap();
    assert!(!first.directory.exists());
    assert_eq!(
        shape(worker.metadata(&first.job_id).await.unwrap_err()),
        (
            400,
            "INVALID_MOTION_REQUEST".into(),
            "'job inexistente para este worker'".into()
        )
    );
    worker.cancel(&third.job_id).await.unwrap();
    let fourth = worker.prepare(&spec(&late), &late, None).await.unwrap();
    assert_ne!(fourth.job_id, third.job_id);
    assert!(!third.directory.exists());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}
