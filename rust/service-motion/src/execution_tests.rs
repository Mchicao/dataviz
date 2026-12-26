use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::test_support::*;
use crate::{MotionTimeouts, MotionWorkerOptions};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_failures_are_recorded_and_mark_the_job_failed() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        build_environment: [("DATAVIZ_FAKE_MODE".to_owned(), "fail".to_owned())]
            .into_iter()
            .collect(),
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, false).await.unwrap_err();
    assert_eq!(
        shape(error),
        (
            503,
            "MOTION_DEPENDENCY_UNAVAILABLE".into(),
            "FFrames no pudo compilar offline/locked; revisar dependencias locales".into()
        )
    );
    let failed = worker.metadata(&job.job_id).await.unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(
        failed["error"],
        "FFrames no pudo compilar offline/locked; revisar dependencias locales"
    );
    assert!(job.directory.join("build.log").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_timeouts_end_the_whole_child_tree() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        build_environment: [("DATAVIZ_FAKE_MODE".to_owned(), "sleep".to_owned())]
            .into_iter()
            .collect(),
        timeouts: MotionTimeouts {
            build: Duration::from_secs(2),
            ..MotionTimeouts::default()
        },
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let started = Instant::now();
    let error = worker.execute(&job.job_id, false).await.unwrap_err();
    assert_eq!(error.message, "FFrames excedió el tiempo de ejecución");
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(status(&worker, &job.job_id).await, "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_ends_the_child_tree_and_keeps_the_job_cancelled() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        build_environment: [("DATAVIZ_FAKE_MODE".to_owned(), "sleep".to_owned())]
            .into_iter()
            .collect(),
        ..fixture.options()
    };
    let worker = Arc::new(fixture.worker(options, 0).await);
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let task = tokio::spawn({
        let worker = worker.clone();
        let job_id = job.job_id.clone();
        async move { worker.execute(&job_id, false).await }
    });
    let mut running = false;
    for _ in 0..500 {
        if worker
            .state
            .lock()
            .await
            .processes
            .contains_key(&job.job_id)
        {
            running = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(running, "the child was never registered");
    let started = Instant::now();
    let cancelled = worker.cancel(&job.job_id).await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    let error = task.await.unwrap().unwrap_err();
    assert_eq!(error.message, "job cancelado");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    let metadata = worker.metadata(&job.job_id).await.unwrap();
    assert_eq!(metadata["status"], "cancelled");
    assert_eq!(metadata["attempts"].as_u64(), Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_beyond_the_budget_fails_closed() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        build_environment: [("DATAVIZ_FAKE_MODE".to_owned(), "flood".to_owned())]
            .into_iter()
            .collect(),
        max_output_bytes: 1024,
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, false).await.unwrap_err();
    assert_eq!(error.message, "FFrames excedió el límite de salida");
    assert_eq!(status(&worker, &job.job_id).await, "failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_cargo_lock_is_refused() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        cargo_lock: None,
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, false).await.unwrap_err();
    assert_eq!(
        error.message,
        "falta Cargo.lock revisado; no se resolverán dependencias online"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_environment_is_inherited_or_limited_by_configuration() {
    let fixture = Fixture::new(Probe::Video);
    let build_environment: std::collections::BTreeMap<_, _> = [
        ("DATAVIZ_FAKE_MODE".to_owned(), "env".to_owned()),
        (
            "DATAVIZ_FAKE_PROBE".to_owned(),
            "from-build-environment".to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    let snapshot = snapshot();
    let options = MotionWorkerOptions {
        build_environment: build_environment.clone(),
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    worker.execute(&job.job_id, false).await.unwrap_err();
    let inherited = std::fs::read_to_string(job.directory.join("env.txt"))
        .unwrap()
        .replace('\'', "")
        .to_ascii_uppercase();

    let options = MotionWorkerOptions {
        build_environment,
        inherit_environment: false,
        ..fixture.options()
    };
    let worker = fixture.worker(options, 0).await;
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    worker.execute(&job.job_id, false).await.unwrap_err();
    let limited = std::fs::read_to_string(job.directory.join("env.txt"))
        .unwrap()
        .replace('\'', "")
        .to_ascii_uppercase();

    assert!(inherited.contains("DATAVIZ_FAKE_PROBE=FROM-BUILD-ENVIRONMENT"));
    assert!(inherited.contains("PATH="));
    assert!(limited.contains("DATAVIZ_FAKE_PROBE=FROM-BUILD-ENVIRONMENT"));
    assert!(!limited.contains("PATH="), "{limited}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_fake_engine_completes_the_render_pipeline() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.worker(fixture.options(), 2).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let metadata = worker.execute(&job.job_id, true).await.unwrap();
    assert_eq!(metadata["status"], "completed");
    assert_eq!(metadata["render_verified"], true);
    assert_eq!(metadata["output_sha256"], digest(b"fake video").as_str());
    assert_eq!(
        std::fs::read(worker.get_output(&job.job_id).await.unwrap()).unwrap(),
        b"fake video"
    );
}

#[tokio::test]
async fn scripted_render_is_verified_recorded_and_delivered() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.scripted(fixture.options(), 2, scripted()).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, Some("owner"))
        .await
        .unwrap();
    worker.claim(&job.job_id).await.unwrap();
    let metadata = worker.execute(&job.job_id, true).await.unwrap();
    assert_eq!(metadata["status"], "completed");
    assert_eq!(metadata["render_verified"], true);
    assert_eq!(metadata["inspection_passed"], true);
    assert_eq!(metadata["engine"], "fframes");
    assert_eq!(metadata["output"], "out.mp4");
    assert_eq!(
        metadata["output_sha256"],
        digest(b"scripted video").as_str()
    );
    assert_eq!(
        metadata["probe"]["streams"][0]["width"].as_u64(),
        Some(1920)
    );
    assert_eq!(metadata["attempts"].as_u64(), Some(1));
    let keys: Vec<&str> = metadata
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        &keys[keys.len() - 11..],
        [
            "audio",
            "annotation_semantics",
            "job_id",
            "principal_id",
            "spec_hash",
            "status",
            "attempts",
            "inspection_passed",
            "output",
            "output_sha256",
            "probe"
        ]
    );
    let output = worker.get_output(&job.job_id).await.unwrap();
    assert_eq!(std::fs::read(output).unwrap(), b"scripted video");
    assert_eq!(
        std::fs::read_to_string(job.directory.join("inspection.json")).unwrap(),
        if cfg!(windows) { "{}\r\n" } else { "{}\n" }
    );
    let report = std::fs::read_to_string(job.directory.join("render.json")).unwrap();
    assert!(report.contains("\"render_verified\": true"));
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(job.directory.join("state.json")).unwrap())
            .unwrap();
    assert_eq!(state["result"]["status"], "completed");
    assert!(worker.release_claim(&job.job_id).await.is_ok());
    assert_eq!(status(&worker, &job.job_id).await, "completed");
}

#[tokio::test]
async fn scripted_probe_mismatch_or_missing_video_fails_closed() {
    let fixture = Fixture::new(Probe::Mismatch);
    let worker = fixture.scripted(fixture.options(), 2, scripted()).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, true).await.unwrap_err();
    assert_eq!(
        error.message,
        "MP4 no coincide con dimensiones y frames declarados"
    );
    let metadata = worker.metadata(&job.job_id).await.unwrap();
    assert_eq!(metadata["status"], "failed");
    assert!(!metadata.as_object().unwrap().contains_key("output_sha256"));

    let fixture = Fixture::new(Probe::Video);
    let worker = fixture
        .scripted(
            fixture.options(),
            2,
            Scripted {
                render: Render::Nothing,
            },
        )
        .await;
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, true).await.unwrap_err();
    assert_eq!(error.message, "FFrames no produjo un MP4 verificable");
    assert_eq!(
        shape(worker.get_output(&job.job_id).await.unwrap_err()),
        (
            503,
            "MOTION_DEPENDENCY_UNAVAILABLE".into(),
            "el job no contiene un vídeo aprobado".into()
        )
    );
}

#[tokio::test]
async fn revoked_approval_between_the_checks_stops_the_render() {
    let fixture = Fixture::new(Probe::Video);
    let worker = fixture.scripted(fixture.options(), 1, scripted()).await;
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let error = worker.execute(&job.job_id, true).await.unwrap_err();
    assert_eq!(
        shape(error),
        (
            403,
            "PERMISSION_DENIED".into(),
            "aprobación revocada".into()
        )
    );
    let metadata = worker.metadata(&job.job_id).await.unwrap();
    assert_eq!(metadata["status"], "failed");
    assert_eq!(metadata["error"], "aprobación revocada");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_execute_future_releases_the_job_slot() {
    let fixture = Fixture::new(Probe::Video);
    let options = MotionWorkerOptions {
        build_environment: [("DATAVIZ_FAKE_MODE".to_owned(), "sleep".to_owned())]
            .into_iter()
            .collect(),
        ..fixture.options()
    };
    let worker = Arc::new(fixture.worker(options, 0).await);
    let snapshot = snapshot();
    let job = worker
        .prepare(&spec(&snapshot), &snapshot, None)
        .await
        .unwrap();
    let task = tokio::spawn({
        let worker = Arc::clone(&worker);
        let job_id = job.job_id.clone();
        async move { worker.execute(&job_id, false).await }
    });
    let mut running = false;
    for _ in 0..500 {
        if worker
            .state
            .lock()
            .await
            .processes
            .contains_key(&job.job_id)
        {
            running = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(running, "the child was never registered");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!worker.executing.lock().await.contains(&job.job_id));
    let error = worker.execute(&job.job_id, false).await.unwrap_err();
    assert_eq!(
        error.message,
        "el job no está preparado; use retry o regenerate"
    );
}
