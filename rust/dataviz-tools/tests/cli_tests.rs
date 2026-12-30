use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use dataviz_tools::cli::Streams;
use serde_json::{Value, json};
use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn invoke(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = {
        let mut streams = Streams {
            out: &mut out,
            err: &mut err,
        };
        dataviz_tools::run(&owned, &mut streams)
    };
    (
        code,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_pbip_project(root: &Path, measure_expr: &str, visual_type: &str, page_name: &str) {
    write_file(
        &root.join("Demo.pbip"),
        &serde_json::to_string_pretty(&json!({
            "version": "1.0",
            "artifacts": [
                { "report": { "path": "Demo.Report" } }
            ]
        }))
        .unwrap(),
    );
    write_file(
        &root.join("Demo.Report/definition/pages/pages.json"),
        &serde_json::to_string_pretty(&json!({
            "pageOrder": ["page1"],
            "activePageName": "page1"
        }))
        .unwrap(),
    );
    write_file(
        &root.join("Demo.Report/definition/pages/page1/page.json"),
        &serde_json::to_string_pretty(&json!({
            "name": "page1",
            "displayName": page_name
        }))
        .unwrap(),
    );
    write_file(
        &root.join("Demo.Report/definition/pages/page1/visuals/vis1/visual.json"),
        &serde_json::to_string_pretty(&json!({
            "name": "vis1",
            "visual": {
                "visualType": visual_type,
                "query": {
                    "queryState": {
                        "Values": {
                            "projections": [
                                {
                                    "field": {
                                        "Measure": {
                                            "Expression": { "SourceRef": { "Entity": "Sales" } },
                                            "Property": "Total Sales"
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        }))
        .unwrap(),
    );
    write_file(
        &root.join("Demo.SemanticModel/definition/tables/Sales.tmdl"),
        &format!(
            "table Sales\n\tcolumn Amount\n\t\tdataType: double\n\tmeasure 'Total Sales' = {measure_expr}\n"
        ),
    );
}

fn minimal_twb() -> &'static str {
    concat!(
        r#"<?xml version="1.0" encoding="utf-8"?>"#,
        r#"<workbook version="18.1">"#,
        r#"<datasources>"#,
        r#"<datasource name="SalesDS">"#,
        r#"<column name="[Calc LOD]" caption="Calc LOD" datatype="real" role="measure">"#,
        r#"<calculation class="tableau" formula="{FIXED [Region] : SUM([Sales])}"/>"#,
        r#"</column>"#,
        r#"<column name="[Calc Running]" caption="Calc Running" datatype="real" role="measure">"#,
        r#"<calculation class="tableau" formula="RUNNING_SUM(SUM([Sales]))"/>"#,
        r#"</column>"#,
        r#"</datasource>"#,
        r#"</datasources>"#,
        r#"<worksheets>"#,
        r#"<worksheet name="Overview">"#,
        r#"<table><view><filter class="categorical" column="[SalesDS].[Region]"/></view></table>"#,
        r#"</worksheet>"#,
        r#"</worksheets>"#,
        r#"<dashboards>"#,
        r#"<dashboard name="Main"><zones><zone name="Overview"/></zones></dashboard>"#,
        r#"</dashboards>"#,
        r#"</workbook>"#
    )
}

#[test]
fn top_level_help_and_errors() {
    let (code, out, err) = invoke(&["--help"]);
    assert_eq!(code, 0);
    assert!(out.contains("scan-secrets"));
    assert!(out.contains("audit-semantic"));
    assert!(out.contains("gate0-coverage"));
    assert!(out.contains("validate-semantic"));
    assert!(out.contains("validate-fidelity"));
    assert!(out.contains("validate-pbip"));
    assert!(out.contains("migrate"));
    assert!(err.is_empty());

    let (code, _, err) = invoke(&[]);
    assert_eq!(code, 2);
    assert!(err.contains("a subcommand is required"));

    let (code, _, err) = invoke(&["unknown-cmd"]);
    assert_eq!(code, 2);
    assert!(err.contains("invalid choice: 'unknown-cmd'"));
}

#[test]
fn subcommand_help_and_invalid_flags() {
    let commands = [
        "scan-secrets",
        "audit-semantic",
        "gate0-coverage",
        "validate-semantic",
        "validate-fidelity",
        "validate-pbip",
        "migrate",
    ];
    for command in commands {
        let (code, out, err) = invoke(&[command, "--help"]);
        assert_eq!(code, 0, "help failed for {command}: {err}");
        assert!(out.contains("usage:"), "missing usage for {command}");
    }

    let (code, _, err) = invoke(&["audit-semantic"]);
    assert_eq!(code, 2);
    assert!(err.contains("required"));

    let (code, _, err) = invoke(&["scan-secrets", "--bogus"]);
    assert_eq!(code, 2);
    assert!(err.contains("unrecognized arguments: --bogus"));

    let (code, _, err) = invoke(&[
        "gate0-coverage",
        "--case",
        "only_left",
        "--json-output",
        "a",
        "--markdown-output",
        "b",
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("SOURCE=MIGRATION_ROOT"));

    let (code, _, err) = invoke(&["validate-fidelity"]);
    assert_eq!(code, 2);
    assert!(err.contains("required: command"));

    let (code, _, err) = invoke(&["validate-fidelity", "assess", "--bogus"]);
    assert_eq!(code, 2);
    assert!(err.contains("required"));

    let (code, _, err) = invoke(&["validate-fidelity", "verify", "--help"]);
    assert_eq!(code, 0);
    assert!(err.is_empty());

    let (code, _, err) = invoke(&["migrate", "--twb", "x.twb", "--pbir", "--pbirs"]);
    assert_eq!(code, 2);
    assert!(err.contains("not allowed with argument --pbir"));

    let (code, _, err) = invoke(&["validate-pbip"]);
    assert_eq!(code, 2);
    assert!(err.contains("required"));
}

#[test]
fn scan_secrets_clean_and_dirty_temp_dirs() {
    let clean = tempdir().unwrap();
    write_file(&clean.path().join("notes.md"), "no secrets here\n");
    write_file(
        &clean.path().join(".env.example"),
        "api_key=\"example_value\"\n",
    );
    write_file(
        &clean.path().join("node_modules/pkg/index.js"),
        "password = \"ignored\"\n",
    );
    let (code, out, err) = invoke(&["scan-secrets", clean.path().to_str().unwrap()]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("No hardcoded credentials found."));

    let dirty = tempdir().unwrap();
    let synthetic = "synthetic_token_value_for_test_999";
    write_file(
        &dirty.path().join("config.py"),
        &format!("api_key = \"{synthetic}\"\n"),
    );
    let (code, out, _) = invoke(&[
        "scan-secrets",
        "--path",
        dirty.path().to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 1);
    assert!(!out.contains(synthetic));
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["scanned_files"], 1);
    assert!(!parsed["findings"].as_array().unwrap().is_empty());
}

#[test]
fn scan_secrets_covers_source_and_env_files() {
    let synthetic = "synthetic_token_value_for_test_999";
    for (name, content) in [
        ("src/config.rs", format!("let api_key = \"{synthetic}\";\n")),
        (".env", format!("API_KEY={synthetic}\n")),
        (".env.production", format!("API_KEY={synthetic}\n")),
    ] {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join(name), &content);
        let (code, out, err) = invoke(&["scan-secrets", dir.path().to_str().unwrap(), "--json"]);
        assert_eq!(code, 1, "{name} stderr: {err}");
        assert!(!out.contains(synthetic), "{name}");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["scanned_files"], 1, "{name}");
        assert_eq!(parsed["skipped_files"], 0, "{name}");
        assert!(!parsed["findings"].as_array().unwrap().is_empty(), "{name}");
    }
}

#[test]
fn scan_secrets_reports_skipped_files() {
    let dir = tempdir().unwrap();
    write_file(&dir.path().join("notes.md"), "no secrets here\n");
    write_file(&dir.path().join("binary.rs"), "\0\0\0\0");
    let (code, out, err) = invoke(&["scan-secrets", dir.path().to_str().unwrap()]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.ends_with(
        "Skipped entries (unreadable, binary or too large): 1\nNo hardcoded credentials found in the scanned files.\n"
    ));
}

#[test]
fn audit_semantic_end_to_end() {
    let valid = tempdir().unwrap();
    write_pbip_project(valid.path(), "SUM(Sales[Amount])", "card", "Main");
    let report_path = valid.path().join("reports/audit.json");
    let (code, out, err) = invoke(&[
        "audit-semantic",
        valid.path().to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["summary"]["tables"], 1);
    assert!(report_path.is_file());

    let broken = tempdir().unwrap();
    write_pbip_project(broken.path(), "SUM(Sales[MissingCol])", "card", "Main");
    let (code, out, _) = invoke(&["audit-semantic", broken.path().to_str().unwrap()]);
    assert_eq!(code, 1);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["ok"], false);
    assert!(!report["errors"].as_array().unwrap().is_empty());

    let empty = tempdir().unwrap();
    let (code, out, _) = invoke(&["audit-semantic", empty.path().to_str().unwrap()]);
    assert_eq!(code, 1);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["errors"][0]["code"], "SEMANTIC_MODEL_COUNT");
}

#[test]
fn validate_pbip_end_to_end() {
    let valid = tempdir().unwrap();
    write_pbip_project(valid.path(), "SUM(Sales[Amount])", "card", "Main");
    let (code, out, err) = invoke(&[
        "validate-pbip",
        valid.path().to_str().unwrap(),
        "--expected-page",
        "Main",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["exito"], true);
    assert_eq!(parsed["total_creadas"], 1);
    assert_eq!(parsed["total_visuales"], 1);

    let (code, out, _) = invoke(&[
        "validate-pbip",
        valid.path().to_str().unwrap(),
        "--expected-page",
        "Missing Page",
    ]);
    assert_eq!(code, 1);
    assert!(out.contains("RESULTADO: FALLO"));
}

#[test]
fn validate_pbip_counts_a_referenced_report_once() {
    let dir = tempdir().unwrap();
    write_pbip_project(dir.path(), "SUM(Sales[Amount])", "card", "Main");
    let visual = dir
        .path()
        .join("Demo.Report/definition/pages/page1/visuals/vis1/visual.json");
    let mut content = fs::read_to_string(&visual).unwrap();
    content.push_str(&" ".repeat(13 * 512 * 1024));
    write_file(&visual, &content);
    let (code, out, err) = invoke(&["validate-pbip", dir.path().to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["total_visuales"], 1);
}

#[test]
fn validate_pbip_falls_back_to_the_first_root_report() {
    let dir = tempdir().unwrap();
    write_file(&dir.path().join("Zeta.Report/marker.txt"), "");
    write_pbip_project(dir.path(), "SUM(Sales[Amount])", "card", "Main");
    write_file(&dir.path().join("Demo.pbip"), "{}");
    let (code, out, err) = invoke(&["validate-pbip", dir.path().to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["total_visuales"], 1);
}

#[test]
fn migrate_analyze_only_twb_and_twbx() {
    let dir = tempdir().unwrap();
    let twb_path = dir.path().join("sample.twb");
    write_file(&twb_path, minimal_twb());

    let (code, out, err) = invoke(&[
        "migrate",
        "-t",
        twb_path.to_str().unwrap(),
        "--analyze-only",
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("Total Calculos: 2"));
    assert!(out.contains("LODs: 1"));
    assert!(out.contains("Table Calcs: 1"));

    let twbx_path = dir.path().join("sample.twbx");
    let file = File::create(&twbx_path).unwrap();
    let mut writer = ZipWriter::new(file);
    writer
        .start_file("sample.twb", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(minimal_twb().as_bytes()).unwrap();
    writer.finish().unwrap();

    let (code, out, err) = invoke(&[
        "migrate",
        "-t",
        twbx_path.to_str().unwrap(),
        "--analyze-only",
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("Total Calculos: 2"));

    let output = dir.path().join("output");
    let metadata = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Demos/migration_showcase/RetailOperations.twb");
    let (code, out, err) = invoke(&[
        "migrate",
        "-t",
        metadata.to_str().unwrap(),
        "-o",
        output.to_str().unwrap(),
    ]);
    if err.contains("Failed to launch") {
        assert_eq!(code, 1);
    } else {
        assert_eq!(code, 0, "{out} {err}");
        assert!(out.contains("Schema-only PBIP"));
        assert!(
            output
                .join("RetailOperations/pbip/schema-only.json")
                .is_file()
        );
    }
}

#[test]
fn gate0_coverage_end_to_end() {
    let dir = tempdir().unwrap();
    let twb_path = dir.path().join("sample.twb");
    write_file(&twb_path, minimal_twb());
    let migration_dir = dir.path().join("mig_run");
    write_pbip_project(&migration_dir, "SUM(Sales[Amount])", "card", "Main");
    let json_out = dir.path().join("out/gate0.json");
    let md_out = dir.path().join("out/gate0.md");
    let case_arg = format!("{}={}", twb_path.display(), migration_dir.display());
    let (code, out, err) = invoke(&[
        "gate0-coverage",
        "--case",
        &case_arg,
        "--json-output",
        json_out.to_str().unwrap(),
        "--markdown-output",
        md_out.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(out.contains("COV-CLI-03: casos=1"));
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(parsed["schemaVersion"], 1);
    assert_eq!(parsed["cases"].as_array().unwrap().len(), 1);
    assert!(!fs::read_to_string(&md_out).unwrap().is_empty());
}

#[test]
fn gate0_coverage_accepts_apostrophes_and_special_letters() {
    let dir = tempdir().unwrap();
    let twb_path = dir.path().join("sample.twb");
    let zones = r#"<zone name="Year's Straße" type-v2="filter" param="[SalesDS].[none:Straße:nk]" x="0" y="0" w="5" h="5"/>"#;
    let twb = minimal_twb()
        .replace(
            "</worksheets>",
            r#"<worksheet name="Year's Straße"><table><panes><pane><mark class="Bar"/></pane></panes></table></worksheet></worksheets>"#,
        )
        .replace("</zones>", &format!("{zones}</zones>"));
    write_file(&twb_path, &twb);
    let migration_dir = dir.path().join("mig_run");
    write_pbip_project(&migration_dir, "SUM(Sales[Amount])", "card", "Main");
    let json_out = dir.path().join("gate0.json");
    let md_out = dir.path().join("gate0.md");
    let (code, _, err) = invoke(&[
        "gate0-coverage",
        "--case",
        &format!("{}={}", twb_path.display(), migration_dir.display()),
        "--json-output",
        json_out.to_str().unwrap(),
        "--markdown-output",
        md_out.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(
        parsed["cases"][0]["source"]["expectedPageNames"],
        json!(["Main", "Year's Straße"])
    );
}

#[test]
fn validate_fidelity_assess_and_verify() {
    let dir = tempdir().unwrap();
    let model_path = dir.path().join("model.json");
    let project_path = dir.path().join("project.json");
    let report_path = dir.path().join("report.json");
    write_file(
        &model_path,
        &json!({
            "name": "SalesModel",
            "entities": [{"name": "Sales", "fields": [{"name": "Amount"}]}],
            "metrics": [],
            "relationships": [],
            "parameters": [],
            "filters": []
        })
        .to_string(),
    );
    write_file(
        &project_path,
        &json!({
            "files": [
                {
                    "relative_path": "Sales.SemanticModel/definition/tables/Sales.tmdl",
                    "kind": "tmdl",
                    "content": "table Sales\n\tcolumn Amount\n\t\tdataType: double\n"
                }
            ]
        })
        .to_string(),
    );

    let (code, out, err) = invoke(&[
        "validate-fidelity",
        "assess",
        "--model",
        model_path.to_str().unwrap(),
        "--project",
        project_path.to_str().unwrap(),
        "--origin",
        "tableau",
        "--out",
        report_path.to_str().unwrap(),
        "--strict",
    ]);
    assert_eq!(code, 1, "stdout: {out} stderr: {err}");
    assert!(report_path.is_file());

    let (code, out, err) = invoke(&[
        "validate-fidelity",
        "verify",
        "--report",
        report_path.to_str().unwrap(),
        "--require-accepted",
    ]);
    assert_eq!(code, 1, "stderr: {err}");
    assert!(out.contains("FAIL: report is not accepted"));
}

#[test]
fn validate_fidelity_rejects_unreadable_values() {
    let dir = tempdir().unwrap();
    let model = dir.path().join("model.json");
    let project = dir.path().join("project.json");
    let values = dir.path().join("values.json");
    let report = dir.path().join("report.json");
    write_file(
        &model,
        r#"{"name":"SalesModel","entities":[{"name":"Sales","fields":[{"name":"Amount"}]}]}"#,
    );
    write_file(
        &project,
        r#"{"files":[{"relative_path":"Sales.SemanticModel/definition/tables/Sales.tmdl","kind":"tmdl","content":"table Sales\n\tcolumn Amount\n"}]}"#,
    );
    let args = [
        "validate-fidelity",
        "assess",
        "--model",
        model.to_str().unwrap(),
        "--project",
        project.to_str().unwrap(),
        "--values",
        values.to_str().unwrap(),
        "--origin",
        "tableau",
        "--out",
        report.to_str().unwrap(),
    ];
    let expected_problem = "--values item 0 requires a finite JSON number in 'expected'";
    let actual_problem = "--values item 0 requires a finite JSON number in 'actual'";
    for (raw, problem) in [
        (
            r#"[{"name":"x","expected":"120","actual":"95"}]"#,
            expected_problem,
        ),
        (
            r#"[{"name":"x","expected":null,"actual":null}]"#,
            expected_problem,
        ),
        (r#"[{"name":"x"}]"#, expected_problem),
        (
            r#"[{"name":"x","expected":0,"actual":"0"}]"#,
            actual_problem,
        ),
        (r#"[{"name":"x","expected":0}]"#, actual_problem),
        (r#"["x"]"#, "--values item 0 must be a JSON object"),
    ] {
        write_file(&values, raw);
        let (code, _, err) = invoke(&args);
        assert_eq!(code, 1, "{raw}");
        assert!(err.contains(problem), "{raw}: {err}");
        assert!(!report.exists(), "{raw}");
    }

    write_file(&values, r#"[{"name":"x","expected":120,"actual":95}]"#);
    let (code, _, err) = invoke(&args);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(
        fs::read_to_string(&report)
            .unwrap()
            .contains("value outside tolerance (expected=120.0, actual=95.0)")
    );
}

#[test]
fn validate_semantic_refuses_python_execution_and_reports_empty() {
    let dir = tempdir().unwrap();
    let oracle_path = dir.path().join("oracle.json");
    let manifest_path = dir.path().join("PythonMeasures/measures.manifest.json");
    write_file(&dir.path().join("Demo.SemanticModel/Data/.keep"), "");
    write_file(
        &dir.path()
            .join("Demo.SemanticModel/definition/tables/Sales.tmdl"),
        "table Sales\n",
    );
    write_file(
        &oracle_path,
        &json!({"schemaVersion": 1, "measures": []}).to_string(),
    );
    write_file(&manifest_path, "[]");

    let (code, out, err) = invoke(&[
        "validate-semantic",
        "--oracle",
        oracle_path.to_str().unwrap(),
        "--migration-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["success"], false);

    write_file(
        &oracle_path,
        &json!({
            "schemaVersion": 1,
            "measures": [{"name": "M1", "expected": 10, "csv": "data.csv"}]
        })
        .to_string(),
    );
    write_file(
        &manifest_path,
        &json!([{"name": "M1", "status": "supported", "function": "m1"}]).to_string(),
    );
    let (code, _, err) = invoke(&[
        "validate-semantic",
        "--oracle",
        oracle_path.to_str().unwrap(),
        "--migration-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("Python/pandas runtime"));
    assert!(!err.contains("scripts/"));
}

#[test]
fn migrate_rejects_unsupported_flags_loudly() {
    let dir = tempdir().unwrap();
    let twb_path = dir.path().join("sample.twb");
    write_file(&twb_path, minimal_twb());

    let (code, _, err) = invoke(&["migrate", "--twb", twb_path.to_str().unwrap(), "--pbirs"]);
    assert_ne!(code, 0);
    assert!(err.contains("PBIRS"), "stderr: {err}");
    assert!(err.contains("out of scope"), "stderr: {err}");

    for blank in ["", "   ", "\u{3000}"] {
        let (code, out, err) = invoke(&[
            "migrate",
            "--twb",
            twb_path.to_str().unwrap(),
            "--output",
            dir.path().join("out").to_str().unwrap(),
            "--page",
            "Main",
            "--page",
            blank,
        ]);
        assert_ne!(code, 0);
        assert!(out.is_empty(), "stdout: {out}");
        assert!(err.contains("--page"), "stderr: {err}");
        assert!(err.contains("blank"), "stderr: {err}");
        assert!(!err.contains("not yet supported"), "stderr: {err}");
    }
    assert!(!dir.path().join("out").exists());
}

#[test]
fn migrate_and_rescore_refuse_symlink_tableau_sources() {
    let dir = tempdir().unwrap();
    let real_twb = dir.path().join("real.twb");
    write_file(&real_twb, minimal_twb());
    let link_twb = dir.path().join("link.twb");
    #[cfg(unix)]
    let link_result = std::os::unix::fs::symlink(&real_twb, &link_twb);
    #[cfg(windows)]
    let link_result = std::os::windows::fs::symlink_file(&real_twb, &link_twb);
    if let Err(error) = link_result {
        if error.kind() == std::io::ErrorKind::PermissionDenied
            || error.raw_os_error() == Some(1314)
        {
            return;
        }
        panic!("failed creating symlink fixture: {error}");
    }

    let (code, _, err) = invoke(&[
        "migrate",
        "--twb",
        link_twb.to_str().unwrap(),
        "--analyze-only",
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("symlink or junction"), "stderr: {err}");

    let payload_path = dir.path().join("payload.json");
    write_file(
        &payload_path,
        r#"{"plan":{"pages":[],"visuals":[],"interactions":[]},"results":{"visuals":{}}}"#,
    );
    let pairings_path = dir.path().join("pairings.json");
    write_file(
        &pairings_path,
        &json!([{
            "case_id": "linked",
            "source_artifact": "link.twb",
            "actual_payload_path": "payload.json"
        }])
        .to_string(),
    );
    let (code, _, err) = invoke(&[
        "rescore-visual",
        "--pairings",
        pairings_path.to_str().unwrap(),
        "--oracle-dir",
        dir.path().join("oracles").to_str().unwrap(),
        "--output",
        dir.path().join("rescore.json").to_str().unwrap(),
        "--root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("symlink or junction"), "stderr: {err}");
}
