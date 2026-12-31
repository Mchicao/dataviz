use pbir_importer::{InputLimits, read_semantic_model, read_semantic_model_with_limits};
use std::{
    fs,
    path::{Path, PathBuf},
};

const TABLE: &str = "table Sales\n\tcolumn Id\n\t\tdataType: int64\n";

fn model(base: &Path) -> PathBuf {
    let folder = base.join("Demo.SemanticModel");
    let tables = folder.join("definition/tables");
    fs::create_dir_all(&tables).unwrap();
    fs::write(folder.join("definition/model.tmdl"), "model Model\n").unwrap();
    fs::write(tables.join("Sales.tmdl"), TABLE).unwrap();
    folder
}

fn failure(folder: &Path, limits: InputLimits) -> String {
    read_semantic_model_with_limits(folder, limits)
        .unwrap_err()
        .to_string()
}

#[test]
fn each_limit_rejects_the_model_by_name() {
    let scratch = tempfile::tempdir().unwrap();
    let folder = model(scratch.path());
    let exact = InputLimits {
        max_file_bytes: TABLE.len() as u64,
        max_total_bytes: (TABLE.len() + "model Model\n".len()) as u64,
        max_entries: 3,
        max_depth: 1,
    };
    read_semantic_model_with_limits(&folder, exact).unwrap();
    for (limits, message) in [
        (
            InputLimits {
                max_file_bytes: exact.max_file_bytes - 1,
                ..exact
            },
            "File byte limit exceeded",
        ),
        (
            InputLimits {
                max_total_bytes: exact.max_total_bytes - 1,
                ..exact
            },
            "Project byte limit exceeded",
        ),
        (
            InputLimits {
                max_entries: exact.max_entries - 1,
                ..exact
            },
            "Project entry limit exceeded",
        ),
        (
            InputLimits {
                max_depth: exact.max_depth - 1,
                ..exact
            },
            "Directory depth limit exceeded",
        ),
    ] {
        let error = failure(&folder, limits);
        assert!(error.contains(message), "{message}: {error}");
    }
}

#[test]
fn byte_order_marks_and_windows_line_ends_do_not_change_the_tables() {
    let scratch = tempfile::tempdir().unwrap();
    let folder = model(scratch.path());
    let before = read_semantic_model(&folder).unwrap();
    let path = folder.join("definition/tables/Sales.tmdl");
    let windows = format!("\u{feff}{}", TABLE.replace('\n', "\r\n"));
    fs::write(path, windows).unwrap();
    assert_eq!(read_semantic_model(&folder).unwrap(), before);
}

#[test]
fn a_missing_model_is_an_input_error() {
    let scratch = tempfile::tempdir().unwrap();
    let error = read_semantic_model(&scratch.path().join("Lost.SemanticModel")).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
    let empty = scratch.path().join("Empty.SemanticModel");
    fs::create_dir(&empty).unwrap();
    let error = read_semantic_model(&empty).unwrap_err().to_string();
    assert_eq!(error, "The semantic model has no definition folder");
}

#[cfg(windows)]
#[test]
fn a_windows_junction_is_rejected_without_following_it() {
    use std::process::Command;
    let scratch = tempfile::tempdir().unwrap();
    let folder = model(scratch.path());
    let link = folder.join("definition/linked");
    let status = Command::new("pwsh")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "New-Item -ItemType Junction -Path $env:TEST_LINK -Target $env:TEST_TARGET -ErrorAction Stop | Out-Null",
        ])
        .env("TEST_LINK", &link)
        .env("TEST_TARGET", folder.join("definition/tables"))
        .status()
        .unwrap();
    assert!(status.success());
    let actual = read_semantic_model(&folder);
    fs::remove_dir(&link).unwrap();
    assert!(
        actual
            .unwrap_err()
            .to_string()
            .contains("Symlinked/reparse artifacts")
    );
}

#[cfg(unix)]
#[test]
fn a_symlink_is_rejected_without_following_it() {
    let scratch = tempfile::tempdir().unwrap();
    let folder = model(scratch.path());
    let link = folder.join("definition/linked");
    std::os::unix::fs::symlink(folder.join("definition/tables"), link).unwrap();
    let error = read_semantic_model(&folder).unwrap_err().to_string();
    assert!(error.contains("Symlinked/reparse artifacts"));
}
