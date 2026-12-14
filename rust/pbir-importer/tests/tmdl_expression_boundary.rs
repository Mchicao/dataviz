use pbir_importer::import_source_ast;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

#[test]
fn expression_metadata_ownership_and_original_bytes() {
    let root = workspace()
        .join(".cache/test_runs/tmdl-expression-boundary")
        .join(format!(
            "rust-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let tables = root.join("Boundary.SemanticModel/definition/tables");
    fs::create_dir_all(&tables).unwrap();
    let entry = root.join("Boundary.pbip");
    fs::write(&entry, r#"{"version":"1.0"}"#).unwrap();
    let source = concat!(
        "table Facts\n",
        "\tcolumn Category\n\t\tdataType: string\n",
        "\tcolumn Segment =\n",
        "\t\t\tSWITCH(TRUE(), ISBLANK(Facts[Category]), \"Missing\", \"Present\")\n",
        "\n",
        "\t\tdataType: string\n",
        "\t\tsummarizeBy: none\n",
        "\t\textendedProperty GroupingMetadata =\n",
        "\t\t\t\t{\"groupedColumns\":[\"Category\"]}\n",
        "\t\tannotation Retained = dataType: SWITCH(TRUE(), 1, 2)\n",
    );
    let table_path = tables.join("Facts.tmdl");
    fs::write(&table_path, source).unwrap();
    let ast = import_source_ast(&root, &workspace()).unwrap();
    let column = &ast["root"]["children"][0]["children"][0]["children"][1];
    assert_eq!(column["origin_tag"], "calculated_column");
    assert_eq!(column["attributes"]["tmdl_data_type"], "string");
    assert_eq!(
        column["attributes"]["expression"],
        r#"SWITCH(TRUE(), ISBLANK(Facts[Category]), "Missing", "Present")"#
    );
    assert_eq!(
        column["raw_payload"]["children"],
        json!([
            {"keyword":"extendedProperty", "name":"GroupingMetadata", "properties":{},
             "expression":"{\"groupedColumns\":[\"Category\"]}"},
            {"keyword":"annotation", "name":"Retained", "properties":{},
             "expression":"dataType: SWITCH(TRUE(), 1, 2)"}
        ])
    );
    assert_eq!(
        column["raw_payload"]["raw_text"],
        source[source.find("\tcolumn Segment").unwrap()..].trim_end_matches('\n')
    );
    assert_eq!(fs::read(&table_path).unwrap(), source.as_bytes());
    assert_eq!(fs::read(&entry).unwrap(), br#"{"version":"1.0"}"#);
    fs::remove_file(table_path).unwrap();
    fs::remove_file(entry).unwrap();
    fs::remove_dir(&tables).unwrap();
    fs::remove_dir(tables.parent().unwrap()).unwrap();
    fs::remove_dir(root.join("Boundary.SemanticModel")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn exact_synthetic_public_parity_and_real_python_runtime() {
    let base = workspace()
        .join(".cache/test_runs/tmdl-expression-boundary")
        .join(format!("rust-pytest-{}", std::process::id()));
    let output = Command::new("uv")
        .args([
            "run",
            "--frozen",
            "--no-sync",
            "--offline",
            "pytest",
            "tests/importers/test_tmdl_expression_boundary.py",
            "-q",
            "--basetemp",
        ])
        .arg(base)
        .current_dir(workspace())
        .env("UV_OFFLINE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env(
            "DATAVIZ_POWERBI_RUST_IMPORTER_PATH",
            Path::new(env!("CARGO_BIN_EXE_import"))
                .canonicalize()
                .unwrap(),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
