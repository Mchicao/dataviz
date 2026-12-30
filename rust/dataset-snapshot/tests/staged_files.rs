use std::fs;
use std::path::Path;

use dataviz_dataset_snapshot::{
    CellInput, Deadline, Limits, LoadFileInput, LoadResult, PrepareResult, SnapshotError,
    load_snapshot_internal, prepare_snapshot_internal,
};
use tempfile::tempdir;

const PARQUET: &str = "data.parquet";
const IPC: &str = "verified.ipc";

fn prepare(directory: &Path, limits: &Limits) -> Result<PrepareResult, SnapshotError> {
    let rows = vec![vec![CellInput::Int64(1)], vec![CellInput::Int64(2)]];
    prepare_snapshot_internal(
        directory,
        &["n".to_owned()],
        None,
        &rows,
        limits,
        &Deadline::start(30_000),
    )
}

fn load(
    source: &Path,
    output: &Path,
    made: &PrepareResult,
    logical: &str,
) -> Result<LoadResult, SnapshotError> {
    let files = [LoadFileInput {
        path: source.join(PARQUET),
        sha256: made.file_sha256.clone(),
        bytes: made.file_bytes,
        rows: made.row_count,
    }];
    load_snapshot_internal(
        output,
        &made.schema,
        logical,
        made.row_count,
        &files,
        &Limits::default(),
        &Deadline::start(30_000),
    )
}

#[test]
fn typed_snapshot_rejects_invalid_columns_and_row_overflow_before_staging() {
    let directory = tempdir().unwrap();
    let limits = Limits {
        max_rows: 1,
        ..Limits::default()
    };
    assert_eq!(
        prepare(directory.path(), &limits).unwrap_err().code,
        "row_budget"
    );
    let invalid = prepare_snapshot_internal(
        directory.path(),
        &["n".into(), "n".into()],
        None,
        &[],
        &limits,
        &Deadline::start(30_000),
    )
    .unwrap_err();
    assert_eq!(invalid.code, "schema_invalid");
    assert!(!directory.path().join(PARQUET).exists());
}

#[test]
fn prepare_only_removes_the_file_it_created() {
    let directory = tempdir().unwrap();
    let staged = directory.path().join(PARQUET);
    fs::write(&staged, b"kept").unwrap();
    let refused = prepare(directory.path(), &Limits::default()).unwrap_err();
    assert_eq!(refused.code, "staging_write_failed");
    assert_eq!(fs::read(&staged).unwrap(), b"kept");

    fs::remove_file(&staged).unwrap();
    let small = Limits {
        max_snapshot_bytes: 1,
        ..Limits::default()
    };
    let refused = prepare(directory.path(), &small).unwrap_err();
    assert_eq!(refused.code, "snapshot_byte_budget");
    assert!(!staged.exists());
}

#[test]
fn load_only_removes_the_file_it_created() {
    let source = tempdir().unwrap();
    let output = tempdir().unwrap();
    let made = prepare(source.path(), &Limits::default()).unwrap();
    let verified = output.path().join(IPC);
    fs::write(&verified, b"kept").unwrap();
    let refused = load(
        source.path(),
        output.path(),
        &made,
        &made.logical_content_sha256,
    )
    .unwrap_err();
    assert_eq!(refused.code, "staging_write_failed");
    assert_eq!(fs::read(&verified).unwrap(), b"kept");

    fs::remove_file(&verified).unwrap();
    let refused = load(source.path(), output.path(), &made, &"0".repeat(64)).unwrap_err();
    assert_eq!(refused.code, "logical_content_mismatch");
    assert!(!verified.exists());

    load(
        source.path(),
        output.path(),
        &made,
        &made.logical_content_sha256,
    )
    .unwrap();
    assert!(verified.exists());
}
