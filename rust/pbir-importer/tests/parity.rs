mod canonical;
mod fixtures;
mod golden;

use pbir_importer::{IMPORT_PROTOCOL, fixture_path, import_project, rejection_code};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const CANARY: &str = "hunter2-canary-7f3a";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let source = entry.unwrap().path();
        let target = target.join(source.file_name().unwrap());
        if source.is_dir() {
            copy_dir(&source, &target);
        } else {
            fs::copy(source, target).unwrap();
        }
    }
}

fn count_tags(node: &Value, tags: &mut HashMap<String, u64>) {
    if let Some(tag) = node["origin_tag"].as_str() {
        *tags.entry(tag.to_owned()).or_insert(0) += 1;
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            count_tags(child, tags);
        }
    }
}

fn has_security_role(node: &Value, name: &str) -> bool {
    if node["origin_tag"] == "security_role" && node["name"] == name {
        return true;
    }
    node["children"]
        .as_array()
        .is_some_and(|children| children.iter().any(|child| has_security_role(child, name)))
}

fn run_import(args: &[&Path]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_import"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
fn import_cli_emits_protocol_envelopes_without_error_text() {
    let (code, stdout) = run_import(&[]);
    assert_eq!(code, Some(2));
    let usage: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(usage["status"], "error");
    assert_eq!(usage["code"], "usage");

    let root = workspace();
    let (code, stdout) = run_import(&[&fixture_path().canonicalize().unwrap(), &root]);
    assert_eq!(code, Some(0));
    let envelope: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(envelope["protocol"], IMPORT_PROTOCOL);
    assert_eq!(envelope["status"], "ok");
    assert_eq!(envelope["source_ast"]["schema_version"], "2.0.0");

    let scratch = tempfile::tempdir().unwrap();
    let secret = scratch.path().join("SyntheticSales");
    copy_dir(&fixture_path(), &secret);
    let sales = secret.join("SyntheticSales.SemanticModel/definition/tables/Sales.tmdl");
    let tmdl = fs::read_to_string(&sales).unwrap();
    fs::write(
        &sales,
        tmdl.replace(
            "\"SyntheticDB\"",
            &format!("\"SyntheticDB;Password={CANARY}\""),
        ),
    )
    .unwrap();
    let (code, stdout) = run_import(&[&secret, &root]);
    assert_eq!(code, Some(0));
    let rejected: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(rejected["status"], "unsupported");
    assert_eq!(rejected["code"], "sensitive_input");
    assert!(!stdout.contains(CANARY));
    assert!(!stdout.contains("Sales.tmdl"));
}

#[test]
fn imported_projects_match_golden_asts_and_reject_secrets() {
    let root = workspace();
    let synthetic = golden::load("synthetic_sales");
    let showcase_dir = root.join("Demos/migration_showcase/powerbi");
    let before = [&fixture_path(), &showcase_dir].map(|path| fixtures::contents(path));
    let dir_ast = import_project(&fixture_path(), &root).unwrap();
    canonical::assert_ast(&dir_ast, &synthetic);
    let entry_ast = import_project(&fixture_path().join("SyntheticSales.pbip"), &root).unwrap();
    canonical::assert_ast(&entry_ast, &synthetic);

    let showcase_ast = import_project(&showcase_dir, &root).unwrap();
    canonical::assert_ast(&showcase_ast, &golden::load("showcase"));
    assert_eq!(
        [&fixture_path(), &showcase_dir].map(|path| fixtures::contents(path)),
        before
    );

    let scratch = tempfile::tempdir().unwrap();
    let realistic = golden::load("realistic");
    let realistic_dir = fixtures::write(scratch.path(), "RealisticProject", &realistic["files"]);
    let realistic_ast = import_project(&realistic_dir, scratch.path()).unwrap();
    canonical::assert_ast(&realistic_ast, &realistic);
    assert_eq!(fixtures::contents(&realistic_dir), realistic["files"]);
    let mut tags = HashMap::new();
    count_tags(&realistic_ast["root"], &mut tags);
    for (tag, minimum) in [
        ("filter", 5),
        ("relationship", 1),
        ("hierarchy", 1),
        ("calculated_column", 1),
        ("annotation", 1),
        ("changedProperty", 1),
        ("file", 2),
    ] {
        assert!(
            tags.get(tag).copied().unwrap_or(0) >= minimum,
            "{tag}: {tags:?}"
        );
    }

    let roles = golden::load("roles");
    let roles_dir = fixtures::write(scratch.path(), "RolesProject", &roles["files"]);
    let roles_ast = import_project(&roles_dir, scratch.path()).unwrap();
    canonical::assert_ast(&roles_ast, &roles);
    assert_eq!(fixtures::contents(&roles_dir), roles["files"]);
    assert!(has_security_role(&roles_ast["root"], "Readers"));

    let secret = scratch.path().join("SecretProject");
    copy_dir(&fixture_path(), &secret);
    let sales = secret.join("SyntheticSales.SemanticModel/definition/tables/Sales.tmdl");
    let tmdl = fs::read_to_string(&sales).unwrap();
    fs::write(
        &sales,
        tmdl.replace(
            "\"SyntheticDB\"",
            &format!("\"SyntheticDB;Password={CANARY}\""),
        ),
    )
    .unwrap();
    let error = import_project(&secret, scratch.path()).unwrap_err();
    assert_eq!(rejection_code(error.as_ref()), "sensitive_input");
    assert!(!error.to_string().contains(CANARY));
}
