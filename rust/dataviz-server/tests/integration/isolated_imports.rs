use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dataviz_server::local_migrate::LocalRuntime;
use dataviz_server::worker::isolated::{IsolatedImports, Sandbox};
use dataviz_server::worker::native_handlers_with_runtime;
use dataviz_service_core::{Job, MemoryObjects, SharedObjects};
use dataviz_service_migration::{
    CheckpointWriter, JobCompletion, JobFailure, JobHandler, VersionJobCompletion,
};
use serde_json::{Map, Value, json};
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::migration_demos::{load_source, repo_root};

#[derive(Default)]
struct Steps(Mutex<Vec<Value>>);

#[async_trait]
impl CheckpointWriter for Steps {
    async fn checkpoint(&self, value: Value) -> Result<(), JobFailure> {
        self.0.lock().unwrap().push(value);
        Ok(())
    }
}

struct Upload {
    job: Job,
    input: Map<String, Value>,
    objects: SharedObjects,
}

impl Upload {
    async fn new(name: &str, bytes: &[u8]) -> Self {
        let key = "tenant-1/uploads/project-1/source";
        let objects: SharedObjects = Arc::new(MemoryObjects::default());
        objects.put_if_absent(key, bytes).await.unwrap();
        let is_tableau = name.contains(".twb");
        let job = serde_json::from_value(json!({
            "id": "job-1", "tenant_id": "tenant-1", "project_id": "project-1",
            "version_id": "version-1", "status": "RUNNING", "idempotency_key": "request-1",
            "job_type": if is_tableau { "TABLEAU_TO_PBIP" } else { "POWER_BI_IMPORT" },
            "created_at": "2026-01-01T00:00:00Z", "started_at": null, "completed_at": null,
            "error_code": null, "error_message": null,
        }))
        .unwrap();
        let input = Map::from_iter([
            ("source_key".to_owned(), json!(key)),
            ("source_name".to_owned(), json!(name)),
        ]);
        Self {
            job,
            input,
            objects,
        }
    }

    async fn run(&self, handler: &dyn JobHandler) -> (Result<JobCompletion, JobFailure>, Steps) {
        let steps = Steps::default();
        let completion = handler.handle(&self.job, &self.input, &steps, None).await;
        (completion, steps)
    }

    fn isolated(&self) -> IsolatedImports {
        self.with_program(
            PathBuf::from(env!("CARGO_BIN_EXE_dataviz-server")),
            Duration::from_secs(300),
        )
    }

    fn with_program(&self, program: PathBuf, timeout: Duration) -> IsolatedImports {
        IsolatedImports::new(program, self.objects.clone(), timeout, Sandbox::Required)
    }
}

fn version(completion: Result<JobCompletion, JobFailure>) -> Box<VersionJobCompletion> {
    match completion {
        Ok(JobCompletion::Version(version)) => version,
        Ok(_) => panic!("expected a version"),
        Err(error) => panic!("{error:?}"),
    }
}

fn same_results(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_results(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, x)| b.get(key).is_some_and(|y| same_results(x, y)))
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() && b.is_f64() => {
            let x = a.as_f64().unwrap();
            let y = b.as_f64().unwrap();
            x == y || (x.is_normal() && y.is_normal() && x.to_bits().abs_diff(y.to_bits()) == 1)
        }
        _ => left == right,
    }
}

#[test]
fn migration_demos_allow_only_adjacent_floats_in_results() {
    let expected = json!({"rows": [1, 1.0]});
    let adjacent = 1.0_f64.next_up();
    assert!(same_results(&expected, &json!({"rows": [1, adjacent]})));
    for changed in [
        json!({"rows": [1, adjacent.next_up()]}),
        json!({"rows": [2, 1.0]}),
        json!({"rows": [1]}),
        json!({"other": [1, 1.0]}),
    ] {
        assert!(!same_results(&expected, &changed));
    }
}

async fn is_the_same_isolated(name: &str, bytes: &[u8]) {
    let work = tempfile::tempdir().unwrap();
    let direct = Upload::new(name, bytes).await;
    let runtime = Arc::new(LocalRuntime::new(work.path()).unwrap());
    let handlers =
        native_handlers_with_runtime(&direct.objects, runtime.clone(), runtime, None).unwrap();
    let (expected, expected_steps) = direct.run(&handlers).await;
    let expected = version(expected);

    let upload = Upload::new(name, bytes).await;
    let (found, steps) = upload.run(&upload.isolated()).await;
    let found = version(found);

    assert_eq!(found.result, expected.result, "{name}");
    assert_eq!(found.images, expected.images, "{name}");
    assert_eq!(
        *steps.0.lock().unwrap(),
        *expected_steps.0.lock().unwrap(),
        "{name}"
    );
    for key in expected.result["artifact_keys"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        let actual = upload.objects.get(key).await.unwrap();
        let reference = direct.objects.get(key).await.unwrap();
        if key.ends_with("/neutral/runtime_results.json") {
            assert!(
                same_results(
                    &serde_json::from_slice(&actual).unwrap(),
                    &serde_json::from_slice(&reference).unwrap()
                ),
                "{name}: {key}"
            );
        } else {
            assert_eq!(actual, reference, "{name}: {key}");
        }
    }
    let (found, expected) = (found.materialization, expected.materialization);
    assert_eq!(found.render_plan, expected.render_plan);
    assert!(
        same_results(&found.runtime_results, &expected.runtime_results),
        "{name}"
    );
    assert_eq!(found.semantic_model, expected.semantic_model);
    assert_eq!(found.presentation_ir, expected.presentation_ir);
    assert_eq!(found.interaction_ir, expected.interaction_ir);
    assert_eq!(found.credential_scan, expected.credential_scan);
    assert_eq!(found.sources, expected.sources);
    assert_eq!(
        found.datasets.keys().collect::<Vec<_>>(),
        expected.datasets.keys().collect::<Vec<_>>()
    );
    for (name, dataset) in &found.datasets {
        let same = &expected.datasets[name];
        assert_eq!(dataset.schema, same.schema);
        assert_eq!(dataset.row_count, same.row_count);
        assert!(dataset.parquet_path.is_file());
    }
}

fn powerbi_report() -> Vec<u8> {
    let layout = json!({"sections": [{"name": "page", "visualContainers": [{
        "x": 0, "y": 0, "width": 80, "height": 50,
        "config": {"name": "logo", "singleVisual": {"visualType": "image", "objects": {
            "general": [{"properties": {"imageUrl": {"expr": {"ResourcePackageItem": {
                "PackageName": "RegisteredResources", "ItemName": "logo.png"
            }}}}}]
        }}}
    }]}]});
    let svg =
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><circle r="1"/></svg>"#;
    let mut buffer = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buffer);
    for (name, body) in [
        ("Report/Layout", layout.to_string().as_bytes()),
        (
            "Report/StaticResources/RegisteredResources/logo.png",
            svg.as_slice(),
        ),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    buffer.into_inner()
}

fn tableau_workbook() -> Vec<u8> {
    std::fs::read(repo_root().join("Demos/migration_showcase/RetailOperations.twb")).unwrap()
}

fn packaged_workbook() -> Vec<u8> {
    let workbook = "<workbook version='18.1'><datasources>\
        <datasource caption='Orders' name='orders' inline='true'>\
        <connection class='federated'><named-connections><named-connection name='text'>\
        <connection class='textscan' directory='Data' filename='orders.csv'/>\
        </named-connection></named-connections>\
        <relation connection='text' name='orders.csv' table='[orders#csv]' type='table'/>\
        </connection>\
        <column name='[Region]' datatype='string' role='dimension' type='nominal'/>\
        <column name='[Amount]' datatype='integer' role='measure' type='quantitative'/>\
        </datasource></datasources><worksheets><worksheet name='Bars'><table><view><datasources>\
        <datasource caption='Orders' name='orders'/></datasources></view></table></worksheet>\
        </worksheets></workbook>";
    let mut buffer = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buffer);
    for (name, body) in [
        ("orders.twb", workbook),
        ("Data/orders.csv", "Region,Amount\nNorth,1\nSouth,2\n"),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    buffer.into_inner()
}

#[tokio::test]
async fn only_a_requested_export_builds_a_power_bi_project() {
    for (job_type, status) in [
        ("TABLEAU_IMPORT", "not_requested"),
        ("TABLEAU_TO_PBIP", "generated"),
    ] {
        let mut upload = Upload::new("orders.twbx", &packaged_workbook()).await;
        upload.job.job_type = job_type.to_owned();
        let found = version(upload.run(&upload.isolated()).await.0);
        assert_eq!(found.result["export_status"], status);
        assert_eq!(found.materialization.datasets.len(), 1);
        let keys = found.result["artifact_keys"].as_array().unwrap();
        let exported = keys
            .iter()
            .filter(|key| key.as_str().unwrap().contains("/pbip/"))
            .count();
        assert_eq!(keys.len() - exported, 8);
        assert_eq!(exported > 0, status == "generated");
    }
}

#[tokio::test]
async fn isolated_imports_give_the_same_result() {
    is_the_same_isolated("RetailOperations.twb", &tableau_workbook()).await;
    is_the_same_isolated("report.pbix", &powerbi_report()).await;
}

#[tokio::test]
#[ignore = "requires hyperd"]
async fn isolated_migration_demos_keep_their_tables() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/migration_demos.json");
    let fixture: Value = serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
    for relative in fixture.as_object().unwrap().keys() {
        let (name, bytes) = load_source(&repo_root(), relative);
        is_the_same_isolated(&name, &bytes).await;
    }
}

#[tokio::test]
async fn rejected_files_keep_their_error() {
    for (name, bytes, expected) in [
        ("book.twb", b"not xml".as_slice(), (500, "INTERNAL_ERROR")),
        ("book.twbx", b"not a zip", (422, "MIGRATION_INPUT_ARCHIVE")),
        ("book.pdf", b"", (422, "MIGRATION_INPUT_FORMAT")),
    ] {
        let upload = Upload::new(name, bytes).await;
        let (outcome, _) = upload.run(&upload.isolated()).await;
        let Err(JobFailure::Service(error)) = outcome else {
            panic!("{name} must be refused");
        };
        assert_eq!((error.status, error.code.as_str()), expected, "{name}");
    }
}

#[cfg(unix)]
mod hostile {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::*;

    struct Script {
        folder: TempDir,
    }

    impl Script {
        fn new(body: &str) -> Self {
            let folder = TempDir::new().unwrap();
            let notes = folder.path().display();
            let program = folder.path().join("program");
            let text = format!("#!/bin/sh\npwd > {notes}/pwd\nenv > {notes}/env\n{body}\n")
                .replace("NOTES", &notes.to_string());
            std::fs::write(&program, text).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { folder }
        }

        fn program(&self) -> PathBuf {
            self.folder.path().join("program")
        }

        fn note(&self, name: &str) -> String {
            std::fs::read_to_string(self.folder.path().join(name)).unwrap()
        }

        fn left_nothing_behind(&self) {
            assert!(!Path::new(self.note("pwd").trim()).exists());
            if let Ok(process) = std::fs::read_to_string(self.folder.path().join("process")) {
                let limit = Instant::now() + Duration::from_secs(10);
                while Command::new("/bin/sh")
                    .args(["-c", &format!("kill -0 {}", process.trim())])
                    .output()
                    .unwrap()
                    .status
                    .success()
                {
                    assert!(Instant::now() < limit, "a process is still running");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    async fn failure(script: &Script, timeout: Duration) -> String {
        let upload = Upload::new("book.twb", b"<workbook/>").await;
        let (outcome, _) = upload
            .run(&upload.with_program(script.program(), timeout))
            .await;
        match outcome {
            Err(JobFailure::Service(error)) => error.code,
            _ => panic!("the import must fail"),
        }
    }

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn an_import_that_ends_badly_only_fails_its_job() {
        let background = "sleep 120 & echo $! > NOTES/process";
        for (body, timeout, code) in [
            ("kill -9 $$", LONG, "IMPORT_PROCESS_FAILED"),
            ("exit 1", LONG, "IMPORT_PROCESS_FAILED"),
            ("exit 101", LONG, "INTERNAL_ERROR"),
            ("exit 78", LONG, "IMPORT_SANDBOX_UNAVAILABLE"),
            ("wait", Duration::from_secs(2), "IMPORT_TIMED_OUT"),
        ] {
            let script = Script::new(&format!("{background}\n{body}"));
            assert_eq!(failure(&script, timeout).await, code, "{body}");
            script.left_nothing_behind();
        }
    }

    #[tokio::test]
    async fn untrusted_results_are_refused() {
        for body in [
            "exit 0",
            "exit 3",
            "mkdir output; echo '{' > output/manifest.json",
            "mkdir output; ln -s /etc/passwd output/manifest.json",
            "mkfifo pipe; mkdir output; mv pipe output/manifest.json",
            "mkdir output; ln -s /etc/passwd output/failure.json; exit 3",
            "ln -s / output",
        ] {
            let script = Script::new(body);
            assert_eq!(failure(&script, LONG).await, "IMPORT_PROCESS_FAILED");
            script.left_nothing_behind();
        }
    }

    #[tokio::test]
    async fn the_import_environment_has_no_credentials() {
        let script = Script::new("exit 1");
        failure(&script, LONG).await;
        let environment = script.note("env");
        for line in environment.lines() {
            let name = line.split('=').next().unwrap_or("");
            assert!(
                ![
                    "DATABASE",
                    "S3",
                    "SECRET",
                    "PASSWORD",
                    "TOKEN",
                    "CREDENTIAL",
                    "KEY"
                ]
                .iter()
                .any(|part| name.contains(part)),
                "{name}"
            );
        }
        assert!(environment.contains("TMPDIR="));
        assert!(!environment.contains("CARGO_MANIFEST_DIR="));
    }

    #[tokio::test]
    async fn a_cancelled_import_ends_every_process() {
        let script = Script::new("sleep 120 & echo $! > NOTES/process; wait");
        let upload = Upload::new("book.twb", b"<workbook/>").await;
        let imports = upload.with_program(script.program(), LONG);
        let outcome = tokio::time::timeout(Duration::from_secs(2), upload.run(&imports)).await;
        assert!(outcome.is_err());
        script.left_nothing_behind();
    }

    #[tokio::test]
    async fn a_lost_lease_ends_every_process_and_removes_its_directory() {
        struct LostOnStep;

        #[async_trait]
        impl CheckpointWriter for LostOnStep {
            async fn checkpoint(&self, _: Value) -> Result<(), JobFailure> {
                Err(JobFailure::LeaseLost("lost"))
            }
        }

        let script = Script::new("sleep 120 & echo $! > NOTES/process\necho source_ast\nwait");
        let upload = Upload::new("book.twb", b"<workbook/>").await;
        let imports = upload.with_program(script.program(), LONG);
        let outcome = imports
            .handle(&upload.job, &upload.input, &LostOnStep, None)
            .await;
        assert!(matches!(outcome, Err(JobFailure::LeaseLost("lost"))));
        script.left_nothing_behind();
    }
}
