use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use dataviz_server::local_migrate::{LocalRuntime, NoopCheckpoint};
use dataviz_server::worker::native_handlers_with_runtime;
use dataviz_service_core::{Job, JobStatus, MemoryObjects, SharedObjects};
use dataviz_service_migration::{JobCompletion, JobHandler};
use serde_json::{Map, Value};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn cells(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items.clone(),
        single => vec![single.clone()],
    }
}

fn mismatches(expected: &Value, results: &Value) -> Vec<String> {
    let mut found = Vec::new();
    for (visual, columns) in expected.as_object().unwrap() {
        for (column, facts) in columns.as_object().unwrap() {
            let actual = cells(&results["visuals"][visual][column]);
            if let Some(count) = facts["count"].as_u64()
                && actual.len() as u64 != count
            {
                found.push(format!(
                    "{visual} {column}: {} rows, want {count}",
                    actual.len()
                ));
            }
            if let Some(sum) = facts["sum"].as_f64() {
                let total: f64 = actual.iter().filter_map(Value::as_f64).sum();
                if (total - sum).abs() > 0.02 {
                    found.push(format!("{visual} {column}: total {total}, want {sum}"));
                }
            }
            if let Some(order) = facts["order"].as_array() {
                let mut distinct: Vec<Value> = Vec::new();
                for cell in actual {
                    if !distinct.contains(&cell) {
                        distinct.push(cell);
                    }
                }
                distinct.truncate(order.len());
                if distinct != *order {
                    found.push(format!(
                        "{visual} {column}: order {distinct:?}, want {order:?}"
                    ));
                }
            }
        }
    }
    found
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

pub fn load_source(root: &Path, rel: &str) -> (String, Vec<u8>) {
    let path = root.join(rel);
    if rel.ends_with(".pbip") {
        let folder = path.parent().unwrap();
        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut buffer);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let mut files = Vec::new();
            let mut stack = vec![folder.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(&dir).unwrap() {
                    let entry = entry.unwrap();
                    let p = entry.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.is_file() {
                        files.push(p);
                    }
                }
            }
            files.sort();
            for file in files {
                let rel_name = file
                    .strip_prefix(folder)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                zip.start_file(rel_name, options).unwrap();
                zip.write_all(&fs::read(&file).unwrap()).unwrap();
            }
            zip.finish().unwrap();
        }
        let stem = path.file_stem().unwrap().to_string_lossy();
        (format!("{stem}.zip"), buffer.into_inner())
    } else {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        (name, fs::read(&path).unwrap())
    }
}

#[tokio::test]
#[ignore = "requires hyperd"]
async fn migration_demos_keep_their_source_totals_and_order() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init();
    let root = repo_root();
    let fixture_text = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/migration_demos.json"),
    )
    .unwrap();
    let fixture: Value = serde_json::from_str(&fixture_text).unwrap();
    let files = fixture.as_object().unwrap();

    let work = tempfile::tempdir().unwrap();
    let runtime = Arc::new(LocalRuntime::new(work.path()).unwrap());
    let mut failures = Vec::new();
    let mut passed = Vec::new();

    for (rel, expected) in files {
        let objects: SharedObjects = Arc::new(MemoryObjects::default());
        let dispatcher =
            native_handlers_with_runtime(&objects, runtime.clone(), runtime.clone(), None).unwrap();
        let (source_name, bytes) = load_source(&root, rel);
        let key = format!("tenant-a/uploads/project-a/{source_name}");
        objects.put_if_absent(&key, &bytes).await.unwrap();
        let is_tableau = source_name.ends_with(".twb") || source_name.ends_with(".twbx");
        let job = Job {
            id: "job-a".to_owned(),
            tenant_id: "tenant-a".to_owned(),
            project_id: "project-a".to_owned(),
            version_id: "version-a".to_owned(),
            job_type: if is_tableau {
                "TABLEAU_TO_PBIP"
            } else {
                "POWER_BI_IMPORT"
            }
            .to_owned(),
            status: JobStatus::Running,
            idempotency_key: "request-a".to_owned(),
            created_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            started_at: Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()),
            completed_at: None,
            error_code: None,
            error_message: None,
        };
        let mut input = Map::new();
        input.insert("source_key".to_owned(), Value::String(key));
        input.insert("source_name".to_owned(), Value::String(source_name.clone()));
        match dispatcher.handle(&job, &input, &NoopCheckpoint, None).await {
            Ok(completion) => {
                let JobCompletion::Version(version) = completion else {
                    failures.push(format!("{rel}: expected Version completion"));
                    continue;
                };
                let mat = version.materialization;
                let mut actual_rows: BTreeMap<String, usize> = BTreeMap::new();
                for (ds_name, ds) in &mat.datasets {
                    actual_rows.insert(ds_name.clone(), ds.row_count);
                }
                let expected_rows: BTreeMap<String, usize> = expected["rows"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_u64().unwrap() as usize))
                    .collect();
                let mut diffs = mismatches(&expected["visuals"], &mat.runtime_results);
                let title = source_name.rsplit_once('.').unwrap().0;
                if mat.presentation_ir["title"] != title {
                    diffs.push(format!("title: got {}", mat.presentation_ir["title"]));
                }
                for (name, caption) in expected["descriptions"].as_object().into_iter().flatten() {
                    let metric = mat.semantic_model["metrics"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|metric| metric["name"] == *name);
                    if metric.is_none_or(|metric| metric["description"] != *caption) {
                        diffs.push(format!("{name}: metric {metric:?}, want {caption}"));
                    }
                }
                for visual in mat.render_plan["visuals"].as_array().unwrap() {
                    let name = visual["name"].as_str().unwrap();
                    let hidden = visual["geometry"]["visibility"] == "hidden";
                    if let Some(expected) = expected["hidden"].get(name)
                        && *expected != hidden
                    {
                        diffs.push(format!("{name}: hidden={hidden}"));
                    }
                    if let Some(labels) = expected["labels"].get(name)
                        && *labels != visual["role_labels"]
                    {
                        diffs.push(format!("{name}: labels={}", visual["role_labels"]));
                    }
                }
                if actual_rows != expected_rows {
                    diffs.push(format!("rows: got {actual_rows:?} want {expected_rows:?}"));
                }
                if diffs.is_empty() {
                    passed.push(rel.clone());
                } else {
                    failures.push(format!("{rel}: {}", diffs.join("; ")));
                }
            }
            Err(err) => failures.push(format!("{rel}: unexpected error {err:?}")),
        }
    }
    eprintln!("PASSED ({}): {passed:#?}", passed.len());
    eprintln!("FAILED ({}): {failures:#?}", failures.len());
    assert!(
        failures.is_empty(),
        "migration demo mismatches:\n{}",
        failures.join("\n")
    );
}
