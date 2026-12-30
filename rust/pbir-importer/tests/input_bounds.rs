use pbir_importer::{InputLimits, fixture_path, import_project, import_project_with_limits};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_FIXTURE_ID: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn fixture() -> Self {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache/test_runs/rust-import-input-bounds/fixtures");
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!(
            "{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fn copy(source: &Path, target: &Path) {
            for entry in fs::read_dir(source).unwrap() {
                let source = entry.unwrap().path();
                let target = target.join(source.file_name().unwrap());
                if source.is_dir() {
                    fs::create_dir(&target).unwrap();
                    copy(&source, &target);
                } else {
                    fs::copy(source, target).unwrap();
                }
            }
        }
        copy(&fixture_path(), &path);
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let removed = fs::remove_dir_all(&self.0);
        if !std::thread::panicking() {
            removed.unwrap();
        }
    }
}

#[test]
fn oversized_ignored_file_is_rejected_before_import() {
    let scratch = Scratch::fixture();
    fs::File::create(scratch.0.join("ignored.bin"))
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(
        import_project(&scratch.0, &scratch.0).is_err(),
        "a file outside parsed JSON/TMDL must still be bounded"
    );
}

fn limits() -> InputLimits {
    InputLimits {
        max_file_bytes: 4096,
        max_total_bytes: 8192,
        max_entries: 128,
        max_depth: 16,
    }
}

fn all_entries(root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            paths.extend(all_entries(&path));
        }
        paths.push(path);
    }
    paths
}

fn old_hash(root: &Path) -> String {
    let mut paths: Vec<_> = all_entries(root)
        .into_iter()
        .filter(|p| p.is_file() && p.file_name().unwrap() != ".platform")
        .collect();
    paths.sort_by_cached_key(|p| {
        p.components()
            .map(|component| {
                let text = component.as_os_str().to_string_lossy();
                if cfg!(windows) {
                    text.to_lowercase()
                } else {
                    text.into_owned()
                }
            })
            .collect::<Vec<_>>()
    });
    let mut hash = Sha256::new();
    for path in paths {
        hash.update(
            path.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/"),
        );
        hash.update([0]);
        hash.update(fs::read(path).unwrap());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

#[test]
fn provenance_hash_orders_path_components_before_sibling_suffixes() {
    let scratch = Scratch::fixture();
    let report = scratch.0.join("SyntheticSales.Report");
    fs::write(report.join("definition.pbir"), b"{}").unwrap();
    let imported = import_project(&scratch.0, &scratch.0).unwrap();
    assert_eq!(
        imported["provenance"]["artifact_hash"],
        old_hash(&scratch.0)
    );
}

#[cfg(windows)]
#[test]
fn source_ast_sorts_supplementary_path_components_as_python_does() {
    let scratch = Scratch::fixture();
    let definition = scratch.0.join("SyntheticSales.SemanticModel/definition");
    let first = "\u{16ea0}Z.txt";
    let second = "\u{16ebb}A.txt";
    fs::write(definition.join(first), b"first").unwrap();
    fs::write(definition.join(second), b"second").unwrap();
    let ast = import_project(&scratch.0, &scratch.0).unwrap().to_string();
    let index = |name| ast.find(&format!("\"name\":\"{name}\"")).unwrap();
    assert!(index(first) < index(second));
}

#[test]
fn exact_limits_preserve_fixture_and_original_hash_algorithm() {
    let scratch = Scratch::fixture();
    let source = all_entries(&fixture_path());
    let copied = all_entries(&scratch.0);
    assert_eq!(source.len(), copied.len());
    let source_bytes: u64 = source
        .iter()
        .filter(|p| p.is_file())
        .map(|p| fs::metadata(p).unwrap().len())
        .sum();
    let copied_bytes: u64 = copied
        .iter()
        .filter(|p| p.is_file())
        .map(|p| fs::metadata(p).unwrap().len())
        .sum();
    assert_eq!(source_bytes, copied_bytes);
    assert_eq!(old_hash(&fixture_path()), old_hash(&scratch.0));
    let exact = InputLimits {
        max_file_bytes: copied
            .iter()
            .filter(|p| p.is_file())
            .map(|p| fs::metadata(p).unwrap().len())
            .max()
            .unwrap(),
        max_total_bytes: copied_bytes,
        max_entries: copied.len(),
        max_depth: copied
            .iter()
            .filter(|p| p.is_dir())
            .map(|p| p.strip_prefix(&scratch.0).unwrap().components().count())
            .max()
            .unwrap(),
    };
    let actual = import_project_with_limits(&scratch.0, &scratch.0, exact).unwrap();
    assert_eq!(actual, import_project(&scratch.0, &scratch.0).unwrap());
    assert_eq!(actual["provenance"]["artifact_hash"], old_hash(&scratch.0));
    for (ceiling, message) in [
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
        assert!(
            import_project_with_limits(&scratch.0, &scratch.0, ceiling)
                .unwrap_err()
                .to_string()
                .contains(message)
        );
    }
}

#[test]
fn oversized_invalid_utf8_entry_rejects_by_size_before_decoding() {
    let scratch = Scratch::fixture();
    let entry = scratch.0.join("SyntheticSales.pbip");
    fs::write(&entry, vec![0xff; 4097]).unwrap();
    let error = import_project_with_limits(&entry, &scratch.0, limits()).unwrap_err();
    assert!(error.to_string().contains("File byte limit exceeded"));
    fs::write(&entry, [0xff]).unwrap();
    let error = import_project_with_limits(&entry, &scratch.0, limits()).unwrap_err();
    assert!(error.to_string().contains("invalid utf-8"));
}

#[test]
fn hash_ignored_platform_files_still_consume_byte_budgets() {
    let scratch = Scratch::fixture();
    let before = import_project_with_limits(&scratch.0, &scratch.0, limits()).unwrap();
    fs::write(scratch.0.join(".platform"), [0xff; 4096]).unwrap();
    let actual = import_project_with_limits(&scratch.0, &scratch.0, limits()).unwrap();
    assert_eq!(before, actual);
    let error = import_project_with_limits(
        &scratch.0,
        &scratch.0,
        InputLimits {
            max_total_bytes: 4096,
            ..limits()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("Project byte limit exceeded"));
    fs::write(scratch.0.join(".platform"), [0xff; 4097]).unwrap();
    let error = import_project_with_limits(&scratch.0, &scratch.0, limits()).unwrap_err();
    assert!(error.to_string().contains("File byte limit exceeded"));
}

#[test]
fn ignored_binary_bytes_are_hashed_verbatim_across_stream_chunks() {
    let scratch = Scratch::fixture();
    fs::write(
        scratch.0.join("unparsed.bin"),
        (0..20003).map(|n| (n % 256) as u8).collect::<Vec<_>>(),
    )
    .unwrap();
    let actual = import_project(&scratch.0, &scratch.0).unwrap();
    assert_eq!(actual["provenance"]["artifact_hash"], old_hash(&scratch.0));
}

#[test]
fn broad_and_deep_ignored_directories_reject_before_entry_decoding() {
    let scratch = Scratch::fixture();
    fs::write(scratch.0.join("SyntheticSales.pbip"), [0xff]).unwrap();
    let ignored = scratch.0.join("ignored");
    fs::create_dir(&ignored).unwrap();
    for n in 0..32 {
        fs::write(ignored.join(format!("{n}.bin")), []).unwrap();
    }
    let error = import_project_with_limits(
        &scratch.0,
        &scratch.0,
        InputLimits {
            max_entries: 25,
            ..limits()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("Project entry limit exceeded"));
    let mut deepest = ignored;
    for _ in 0..17 {
        deepest = deepest.join("nested");
        fs::create_dir(&deepest).unwrap();
    }
    let error = import_project_with_limits(&scratch.0, &scratch.0, limits()).unwrap_err();
    assert!(error.to_string().contains("Directory depth limit exceeded"));
}

fn erase_hashes(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("artifact_hash");
            for value in object.values_mut() {
                erase_hashes(value);
            }
        }
        Value::Array(array) => {
            for value in array {
                erase_hashes(value);
            }
        }
        _ => {}
    }
}

#[test]
fn bom_crlf_and_whitespace_normalization_are_unchanged() {
    let scratch = Scratch::fixture();
    let mut before = import_project(&scratch.0, &scratch.0).unwrap();
    for path in all_entries(&scratch.0)
        .into_iter()
        .filter(|p| p.is_file() && p.file_name().unwrap() != ".platform")
    {
        let text = fs::read_to_string(&path).unwrap();
        let crlf = text.replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(path, format!("\u{feff}{crlf}")).unwrap();
    }
    let mut actual = import_project(&scratch.0, &scratch.0).unwrap();
    assert_ne!(
        before["provenance"]["artifact_hash"],
        actual["provenance"]["artifact_hash"]
    );
    assert_eq!(actual["provenance"]["artifact_hash"], old_hash(&scratch.0));
    erase_hashes(&mut before);
    erase_hashes(&mut actual);
    assert_eq!(before, actual);
    let entry = scratch.0.join("SyntheticSales.pbip");
    fs::write(&entry, "\u{feff} \r\n\t ").unwrap();
    assert!(import_project(&entry, &scratch.0).is_ok());
}

#[test]
fn missing_paths_and_outside_workspace_provenance_remain_supported() {
    let scratch = Scratch::fixture();
    let missing = scratch.0.join("missing.pbip");
    for (source, workspace) in [(&missing, &scratch.0), (&scratch.0, &missing)] {
        let error = import_project(source, workspace).unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
    }
    let actual = import_project(&scratch.0, &fixture_path()).unwrap();
    assert_eq!(
        actual["provenance"]["artifact_path"],
        scratch.0.file_name().unwrap().to_str().unwrap()
    );
    fs::remove_file(scratch.0.join("SyntheticSales.pbip")).unwrap();
    assert_eq!(
        import_project(&scratch.0, &scratch.0)
            .unwrap_err()
            .to_string(),
        "No .pbip entry"
    );
}

#[test]
fn uppercase_pbip_entry_file_is_found_when_importing_a_folder() {
    let scratch = Scratch::fixture();
    let lower = scratch.0.join("SyntheticSales.pbip");
    let upper = scratch.0.join("Sales.PBIP");
    fs::rename(&lower, &upper).unwrap();
    let imported = import_project(&scratch.0, &scratch.0).unwrap();
    assert_eq!(imported["origin_kind"], "power_bi");
    assert!(
        imported["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|child| child["name"] != "Sales.PBIP")
    );
    fs::write(scratch.0.join("Other.pbip"), b"{}").unwrap();
    assert_eq!(
        import_project(&scratch.0, &scratch.0)
            .unwrap_err()
            .to_string(),
        "Ambiguous PBIP project: multiple .pbip entry files found"
    );
}

#[cfg(windows)]
#[test]
fn internal_windows_junction_rejects_without_following_it() {
    use std::{os::windows::fs::MetadataExt, process::Command};
    let scratch = Scratch::fixture();
    let link = scratch.0.join("junction");
    let status = Command::new("pwsh").args(["-NoProfile", "-NonInteractive", "-Command", "New-Item -ItemType Junction -Path $env:IMPORT_TEST_LINK -Target $env:IMPORT_TEST_TARGET -ErrorAction Stop | Out-Null"])
        .env("IMPORT_TEST_LINK", &link).env("IMPORT_TEST_TARGET", scratch.0.join("SyntheticSales.Report")).status().unwrap();
    assert!(status.success());
    let metadata = fs::symlink_metadata(&link).unwrap();
    let actual = import_project(&scratch.0, &scratch.0);
    fs::remove_dir(&link).unwrap();
    assert_ne!(metadata.file_attributes() & 0x400, 0);
    eprintln!(
        "junction: reparse=true, Rust is_symlink={}",
        metadata.file_type().is_symlink()
    );
    assert!(
        actual
            .unwrap_err()
            .to_string()
            .contains("Symlinked/reparse artifacts")
    );
}

#[cfg(unix)]
#[test]
fn internal_symlink_rejects_without_following_it() {
    let scratch = Scratch::fixture();
    std::os::unix::fs::symlink(
        scratch.0.join("SyntheticSales.Report"),
        scratch.0.join("link"),
    )
    .unwrap();
    assert!(
        import_project(&scratch.0, &scratch.0)
            .unwrap_err()
            .to_string()
            .contains("Symlinked/reparse artifacts")
    );
}
