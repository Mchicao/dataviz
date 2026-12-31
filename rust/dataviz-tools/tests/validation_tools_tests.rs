use std::fs;
use std::path::Path;

use dataviz_tools::cli::Streams;
use dataviz_tools::validate_migration::{
    canal_numerica, canal_structural, cargar_clasificaciones, decidir_veredicto, nombre_demo,
    validar_corpus,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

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

fn sha256_lower(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn write_dax_semantic_model(path: &Path) {
    write_file(
        path,
        &json!({
            "schema_version": "2.0.0",
            "name": "demo",
            "entities": [
                {
                    "name": "sales",
                    "fields": [
                        {"name": "region", "data_type": "string"},
                        {"name": "amount", "data_type": "decimal"}
                    ]
                }
            ],
            "metrics": [
                {
                    "name": "constant_ratio",
                    "expression": {"kind": "literal", "value": 42, "op": "", "children": []}
                },
                {
                    "name": "total_amount",
                    "expression": {
                        "kind": "agg",
                        "name": "sum",
                        "op": "",
                        "children": [
                            {"kind": "field_ref", "entity": "sales", "name": "amount", "op": "", "children": []}
                        ]
                    }
                }
            ]
        })
        .to_string(),
    );
}

fn write_render_plan(path: &Path, visuals: Value) {
    write_file(
        path,
        &json!({"schema_version": "1.0.0", "visuals": visuals}).to_string(),
    );
}

fn write_trace(path: &Path, lines: &[String]) {
    write_file(path, &format!("{}\n", lines.join("\n")));
}

fn trace_row(visual_id: &str, measure: &str, status: &str, value: Value, cause: Value) -> String {
    json!({
        "visual_id": visual_id,
        "measure": measure,
        "query": format!("EVALUATE ROW(\"value\", [{measure}])"),
        "status": status,
        "value": value,
        "cause": cause,
    })
    .to_string()
}

fn write_oracle_fixture(root: &Path, expected_rows: i64) -> std::path::PathBuf {
    let data_dir = root.join("Demo.SemanticModel").join("Data");
    write_file(
        &data_dir.join("Orders.csv"),
        "Category,Sales\nFurniture,10.5\nOffice,20.0\n",
    );
    let manifest_path = root.join("oracle.json");
    write_file(
        &manifest_path,
        &json!({
            "schemaVersion": 1,
            "tables": {
                "Orders.csv": {
                    "rowCount": expected_rows,
                    "columns": ["Category", "Sales"],
                    "numericSums": {"Sales": 30.5},
                    "nonNull": {"Category": 2, "Sales": 2},
                    "distinct": {"Category": 2, "Sales": 2}
                }
            }
        })
        .to_string(),
    );
    manifest_path
}

#[test]
fn check_postgres_validates_stdin_without_echoing_the_endpoint() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    for (dsn, allowed) in [
        ("host=db hostaddr=10.1.2.3", true),
        ("host=db hostaddr=203.0.113.4", false),
        ("hostaddr=10.1.2.3", false),
        ("hostaddr=203.0.113.4 sslmode=verify-full", false),
        ("host=db.example hostaddr=10.1.2.3", false),
        (
            "host=db.example hostaddr=203.0.113.4 sslmode=verify-full",
            true,
        ),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dataviz-tools"))
            .arg("check-postgres")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(dsn.as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.status.success(), allowed);
        assert!(result.stdout.is_empty());
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(!error.contains("db.example") && !error.contains("203.0.113.4"));
        assert_eq!(error.contains("sslmode=verify-full"), !allowed);
    }
}

#[test]
fn new_subcommands_advertise_help() {
    let commands = [
        "validate-migration-oracle",
        "migration-manifest",
        "check-postgres",
        "dax-queries",
        "dax-report",
        "validate-dax-numeric",
        "validate-dax-table",
        "rescore-visual",
        "compare-visual",
        "validate-fidelity-corpus",
        "validate-migration",
    ];
    for command in commands {
        let (code, out, err) = invoke(&[command, "--help"]);
        assert_eq!(code, 0, "help failed for {command}: {err}");
        assert!(out.contains("usage:"), "missing usage for {command}");
    }
}

#[test]
fn migration_oracle_accepts_matching_csv() {
    let dir = tempdir().unwrap();
    let manifest = write_oracle_fixture(dir.path(), 2);
    let (code, out, err) = invoke(&[
        "validate-migration-oracle",
        "--manifest",
        manifest.to_str().unwrap(),
        "--migration-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["success"], true);
    assert_eq!(report["tables"]["Orders.csv"]["errors"], json!([]));
}

#[test]
fn migration_oracle_rejects_row_count_mismatch() {
    let dir = tempdir().unwrap();
    let manifest = write_oracle_fixture(dir.path(), 3);
    let (code, out, _) = invoke(&[
        "validate-migration-oracle",
        "--manifest",
        manifest.to_str().unwrap(),
        "--migration-root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["success"], false);
    assert_eq!(
        report["tables"]["Orders.csv"]["errors"],
        json!(["rowCount esperado=3 actual=2"])
    );
}

#[test]
fn migration_oracle_verifies_pinned_source_hash() {
    let dir = tempdir().unwrap();
    let manifest_path = write_oracle_fixture(dir.path(), 2);
    let source_path = dir.path().join("demo.twbx");
    fs::write(&source_path, b"public tableau fixture").unwrap();
    let mut manifest: Value =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["source"] = json!({"sha256": sha256_lower(b"public tableau fixture")});
    write_file(&manifest_path, &manifest.to_string());

    let (code, out, err) = invoke(&[
        "validate-migration-oracle",
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--migration-root",
        dir.path().to_str().unwrap(),
        "--source",
        source_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["success"], true);
    assert_eq!(report["source"]["verified"], true);
}

#[test]
fn migration_manifest_emits_versions_and_legacy_digests() {
    let (code, out, err) = invoke(&["migration-manifest"]);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    let map = parsed.as_object().unwrap();
    assert_eq!(map.len(), 36);
    assert!(map.contains_key("37"));
    let v1 = map.get("1").unwrap();
    assert_eq!(
        v1["sha256"].as_str(),
        Some("daa68781a8b31e71d4ece1969520bb77cd01610dcba89883175c6f66302a29b2")
    );
    let legacy = v1["legacy_sha256"].as_array().unwrap();
    assert!(legacy.iter().any(|item| item.as_str()
        == Some("acef3cd5c876b4b06ce64b6cdb8a2bfb100962119bb48138fd76f420a7c7a277")));
}

#[test]
fn dax_report_flags_pending_execution_with_consistent_counts() {
    let dir = tempdir().unwrap();
    let plan = dir.path().join("plan.json");
    let model = dir.path().join("model.json");
    let out_path = dir.path().join("reports/report.json");
    write_render_plan(
        &plan,
        json!([
            {"name": "card_constant", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
            {"name": "card_total", "kind": "card", "data_roles": {"value": "measure:total_amount"}}
        ]),
    );
    write_dax_semantic_model(&model);

    let (code, _, err) = invoke(&[
        "dax-report",
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
        "--out",
        out_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(report["pending_execution"], true);
    assert_eq!(report["oracles"], 2);
    assert_eq!(report["queries"], 2);
    let comparisons = report["comparisons"].as_array().unwrap();
    assert_eq!(comparisons.len(), 2);
    assert_eq!(comparisons[0]["visual_id"], "card_constant");
    assert_eq!(comparisons[1]["visual_id"], "card_total");
    assert!(comparisons.iter().all(|c| c["status"] == "not_evaluable"));
    assert!(
        comparisons
            .iter()
            .all(|c| c["reason"] == "dax execution channel pending")
    );
}

#[test]
fn dax_report_dimensional_visuals_produce_empty_corpus() {
    let dir = tempdir().unwrap();
    let plan = dir.path().join("plan.json");
    let model = dir.path().join("model.json");
    let out_path = dir.path().join("report.json");
    write_render_plan(
        &plan,
        json!([
            {"name": "table_sales", "kind": "table", "data_roles": {"rows": "entity:sales.region"}}
        ]),
    );
    write_dax_semantic_model(&model);

    let (code, _, err) = invoke(&[
        "dax-report",
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
        "--out",
        out_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(report["oracles"], 0);
    assert_eq!(report["queries"], 0);
    assert_eq!(report["comparisons"], json!([]));
    assert_eq!(report["pending_execution"], true);
}

#[test]
fn dax_queries_emits_evaluate_queries() {
    let dir = tempdir().unwrap();
    let plan = dir.path().join("plan.json");
    let model = dir.path().join("model.json");
    write_render_plan(
        &plan,
        json!([
            {"name": "card_constant", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}
        ]),
    );
    write_dax_semantic_model(&model);

    let (code, out, err) = invoke(&[
        "dax-queries",
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let queries: Value = serde_json::from_str(&out).unwrap();
    let list = queries.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["visual_id"], "card_constant");
    assert_eq!(list[0]["measure"], "constant_ratio");
    assert!(list[0]["dax"].as_str().unwrap().starts_with("EVALUATE"));
}

#[test]
fn dax_numeric_match_mismatch_error_skipped_invalid_and_missing_row() {
    let dir = tempdir().unwrap();
    let plan = dir.path().join("plan.json");
    let model = dir.path().join("model.json");
    let trace = dir.path().join("trace.jsonl");
    let report_path = dir.path().join("report.json");
    write_render_plan(
        &plan,
        json!([
            {"name": "card_match", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
            {"name": "card_mismatch", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}},
            {"name": "card_error", "kind": "card", "data_roles": {"value": "measure:total_amount"}},
            {"name": "card_skipped", "kind": "card", "data_roles": {"value": "measure:total_amount"}},
            {"name": "card_missing", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}
        ]),
    );
    write_dax_semantic_model(&model);
    write_trace(
        &trace,
        &[
            trace_row(
                "card_match",
                "constant_ratio",
                "executed",
                json!(42.0),
                Value::Null,
            ),
            trace_row(
                "card_mismatch",
                "constant_ratio",
                "executed",
                json!(99.0),
                Value::Null,
            ),
            trace_row(
                "card_error",
                "total_amount",
                "error",
                Value::Null,
                json!("timeout PBID"),
            ),
            trace_row(
                "card_skipped",
                "total_amount",
                "skipped",
                Value::Null,
                json!("sin canal"),
            ),
            "{no es json".to_owned(),
            trace_row(
                "card_badstatus",
                "constant_ratio",
                "weird",
                json!(42.0),
                Value::Null,
            ),
            trace_row(
                "card_no_value",
                "constant_ratio",
                "executed",
                Value::Null,
                Value::Null,
            ),
        ],
    );

    let (code, _, err) = invoke(&[
        "validate-dax-numeric",
        "--trace",
        trace.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["pending_execution"], false);
    assert!(report["generated_at"].as_str().unwrap().contains('T'));
    assert_eq!(report["counts"]["match"], 1);
    assert_eq!(report["counts"]["mismatch"], 1);
    assert_eq!(report["counts"]["not_evaluable"], 3);
    assert_eq!(report["counts"]["input_errors"], 3);
    let by_id = |id: &str| {
        report["comparisons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["visual_id"] == id)
            .cloned()
    };
    assert_eq!(by_id("card_match").unwrap()["status"], "match");
    assert_eq!(by_id("card_mismatch").unwrap()["status"], "mismatch");
    assert!(
        by_id("card_mismatch").unwrap()["detail"]
            .as_str()
            .unwrap()
            .contains("expected=42.0")
    );
    assert_eq!(by_id("card_error").unwrap()["status"], "not_evaluable");
    assert_eq!(by_id("card_error").unwrap()["reason"], "timeout PBID");
    assert_eq!(by_id("card_skipped").unwrap()["reason"], "sin canal");
    assert_eq!(by_id("card_missing").unwrap()["status"], "not_evaluable");
    assert_eq!(
        by_id("card_missing").unwrap()["reason"],
        "missing trace row"
    );
    assert!(by_id("card_badstatus").is_none());
    assert!(by_id("card_no_value").is_none());
}

#[test]
fn dax_numeric_edge_cases_and_arg_validation() {
    let dir = tempdir().unwrap();
    let trace = dir.path().join("trace.jsonl");
    let report_path = dir.path().join("report.json");
    write_trace(
        &trace,
        &[trace_row(
            "card_match",
            "constant_ratio",
            "executed",
            json!(42.0),
            Value::Null,
        )],
    );

    let (code, _, err) = invoke(&[
        "validate-dax-numeric",
        "--trace",
        trace.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(
        report["counts"],
        json!({"match": 0, "mismatch": 0, "not_evaluable": 1, "input_errors": 0})
    );
    assert!(
        report["comparisons"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("oráculo")
    );

    let (code, _, err) = invoke(&[
        "validate-dax-numeric",
        "--trace",
        trace.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
        "--render-plan",
        "plan.json",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("--render-plan y --semantic-ir"));

    let plan = dir.path().join("plan.json");
    let model = dir.path().join("model.json");
    write_render_plan(
        &plan,
        json!([{"name": "card_a", "kind": "card", "data_roles": {"value": "measure:constant_ratio"}}]),
    );
    write_dax_semantic_model(&model);
    write_trace(
        &trace,
        &[
            trace_row(
                "card_a",
                "constant_ratio",
                "executed",
                json!(42.0),
                Value::Null,
            ),
            trace_row(
                "card_a",
                "total_amount",
                "executed",
                json!(7.0),
                Value::Null,
            ),
        ],
    );
    let (code, _, _) = invoke(&[
        "validate-dax-numeric",
        "--trace",
        trace.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["comparisons"][0]["status"], "not_evaluable");
    assert!(
        report["comparisons"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("ambiguous")
    );

    write_trace(
        &trace,
        &[trace_row(
            "card_a",
            "total_amount",
            "executed",
            json!(42.0),
            Value::Null,
        )],
    );
    let (code, _, _) = invoke(&[
        "validate-dax-numeric",
        "--trace",
        trace.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
        "--render-plan",
        plan.to_str().unwrap(),
        "--semantic-ir",
        model.to_str().unwrap(),
    ]);
    assert_eq!(code, 0);
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["comparisons"][0]["status"], "not_evaluable");
    assert_eq!(report["comparisons"][0]["detail"], "measure mismatch");
}

#[test]
fn dax_numeric_g0_flow_generates_pending_dax_and_web_oracle() {
    let dir = tempdir().unwrap();
    let case_dir = dir.path().join("demo-fake");
    let plan = json!({
        "schema_version": "1.0.0",
        "visuals": [
            {
                "name": "card_a",
                "page": "p1",
                "kind": "card",
                "data_roles": {"value": "measure:total_amount"},
                "forecast": null,
                "geometry": {"x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0, "z_index": 0},
                "liveness_policy": "requires_marks",
                "title": "card_a",
                "query": {
                    "from_datasource": "sales",
                    "filters": [],
                    "group_by": [],
                    "select": [
                        {
                            "alias": "total_amount",
                            "expression": {
                                "kind": "measure_ref",
                                "name": "total_amount",
                                "children": [],
                                "entity": "",
                                "op": "",
                                "value": null,
                                "data_type": "unknown",
                                "distinct": false
                            }
                        }
                    ],
                    "sort_by": [],
                    "limit": null
                }
            }
        ]
    });
    let model = json!({
        "schema_version": "2.0.0",
        "name": "demo",
        "entities": [{"name": "sales", "fields": [{"name": "amount", "data_type": "decimal"}]}],
        "metrics": [
            {
                "name": "total_amount",
                "expression": {
                    "kind": "agg",
                    "name": "sum",
                    "children": [{"kind": "field_ref", "entity": "sales", "name": "amount", "children": []}]
                }
            }
        ]
    });
    write_file(
        &case_dir.join("payload.json"),
        &json!({"plan": plan, "results": {"visuals": {}}}).to_string(),
    );
    write_file(
        &case_dir.join("query_context.json"),
        &json!({
            "datasets": {"sales": {"rows": [{"amount": 10.0}, {"amount": 15.0}]}},
            "semantic_model": model
        })
        .to_string(),
    );
    let inventory = dir.path().join("inventory.json");
    write_file(
        &inventory,
        &json!({
            "package": "G0-CORPUS",
            "denominator": {"totals": {"demos": 1, "visuals_unique": 1}},
            "artifacts": [
                {
                    "case_id": "demo-fake",
                    "type": "web_payload",
                    "executable": true,
                    "path": case_dir.join("payload.json").to_string_lossy()
                }
            ]
        })
        .to_string(),
    );
    let web_report = dir.path().join("web_oracle.json");
    let dax_report = dir.path().join("dax_pending.json");
    let (code, _, err) = invoke(&[
        "validate-dax-numeric",
        "--g0-inventory",
        inventory.to_str().unwrap(),
        "--web-oracle-report",
        web_report.to_str().unwrap(),
        "--dax-pending-report",
        dax_report.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let web: Value = serde_json::from_str(&fs::read_to_string(&web_report).unwrap()).unwrap();
    assert_eq!(web["totals"]["visuals"], 1);
    assert_eq!(
        web["dax_side"]["operator_status"],
        "blocked_pending_operator"
    );
    let dax: Value = serde_json::from_str(&fs::read_to_string(&dax_report).unwrap()).unwrap();
    let demo = &dax["demos"]["demo-fake"];
    assert_eq!(dax["operator_status"], "blocked_pending_operator");
    assert_eq!(demo["status"], "blocked_pending_operator");
    assert_eq!(demo["queries"].as_array().unwrap().len(), 1);
    assert!(
        demo["queries"][0]["dax"]
            .as_str()
            .unwrap()
            .starts_with("EVALUATE")
    );
    assert_eq!(web["cases"][0]["case_id"], "demo-fake");

    let renamed = dir.path().join("renamed-folder");
    fs::rename(&case_dir, &renamed).unwrap();
    write_file(
        &inventory,
        &json!({
            "package": "G0-CORPUS",
            "denominator": {"totals": {"demos": 1, "visuals_unique": 1}},
            "artifacts": [
                {
                    "case_id": "demo-fake",
                    "type": "web_payload",
                    "executable": true,
                    "path": renamed.join("payload.json").to_string_lossy()
                }
            ]
        })
        .to_string(),
    );
    let (code, _, err) = invoke(&[
        "validate-dax-numeric",
        "--g0-inventory",
        inventory.to_str().unwrap(),
        "--web-oracle-report",
        web_report.to_str().unwrap(),
        "--dax-pending-report",
        dax_report.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let web: Value = serde_json::from_str(&fs::read_to_string(&web_report).unwrap()).unwrap();
    assert_eq!(web["cases"][0]["case_id"], "demo-fake");
    assert_eq!(web["totals"]["visuals"], 1);
}

#[test]
fn dax_table_validates_matching_grouped_rows() {
    let dir = tempdir().unwrap();
    let payload_path = dir.path().join("payload.json");
    let trace_path = dir.path().join("trace.jsonl");
    let report_path = dir.path().join("table_report.json");
    write_file(
        &payload_path,
        &json!({
            "plan": {
                "visuals": [
                    {
                        "name": "bar_sales",
                        "data_roles": {"value": "measure:total_amount"},
                        "query": {
                            "from_datasource": "sales",
                            "select": [
                                {"alias": "total_amount", "expression": {"kind": "measure_ref", "name": "total_amount"}}
                            ],
                            "group_by": [
                                {"kind": "field_ref", "entity": "sales", "name": "region"}
                            ],
                            "filters": []
                        }
                    }
                ]
            },
            "results": {
                "visuals": {
                    "bar_sales": {
                        "field:region": ["North", "South"],
                        "measure:total_amount": [10.0, 20.0]
                    }
                }
            }
        })
        .to_string(),
    );
    write_trace(
        &trace_path,
        &[json!({
            "visual_id": "bar_sales",
            "measure": "total_amount",
            "status": "executed",
            "row_count": 2,
            "rows": [
                {"sales[region]": "North", "[value]": 10.0},
                {"sales[region]": "South", "[value]": 20.0}
            ]
        })
        .to_string()],
    );
    let (code, _, err) = invoke(&[
        "validate-dax-table",
        "--case-id",
        "demo-case",
        "--payload",
        payload_path.to_str().unwrap(),
        "--trace",
        trace_path.to_str().unwrap(),
        "--report",
        report_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["counts"]["match"], 1);
    assert_eq!(report["counts"]["mismatch"], 0);
    assert_eq!(report["counts"]["not_evaluable"], 0);
    assert_eq!(report["checked_values"], 2);

    let empty_payload = dir.path().join("empty_payload.json");
    let empty_trace = dir.path().join("empty_trace.jsonl");
    let empty_report = dir.path().join("empty_report.json");
    write_file(
        &empty_payload,
        &json!({"plan": {"visuals": []}, "results": {"visuals": {}}}).to_string(),
    );
    write_file(&empty_trace, "");
    let (code, _, _) = invoke(&[
        "validate-dax-table",
        "--case-id",
        "empty-case",
        "--payload",
        empty_payload.to_str().unwrap(),
        "--trace",
        empty_trace.to_str().unwrap(),
        "--report",
        empty_report.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    let report: Value = serde_json::from_str(&fs::read_to_string(&empty_report).unwrap()).unwrap();
    assert_eq!(report["counts"]["match"], 0);
}

#[test]
fn rescore_visual_and_compare_visual_end_to_end() {
    let dir = tempdir().unwrap();
    let twb = dir.path().join("demo.twb");
    let twb_xml = concat!(
        r#"<?xml version="1.0" encoding="utf-8"?>"#,
        r#"<workbook version="18.1"><worksheets>"#,
        r#"<worksheet name="Sales"><table><view/><panes><pane><mark class="Bar"/></pane></panes></table></worksheet>"#,
        r#"</worksheets><dashboards><dashboard name="Overview"><size maxwidth="1000" maxheight="800"/>"#,
        r#"<zones><zone name="Sales" x="0" y="0" w="100000" h="100000"/></zones></dashboard></dashboards></workbook>"#
    );
    write_file(&twb, twb_xml);
    let payload_path = dir.path().join("payload.json");
    write_file(
        &payload_path,
        &json!({
            "plan": {
                "pages": [{"name": "Overview", "page_id": "Overview", "visuals_count": 1}],
                "visuals": [
                    {
                        "name": "Sales",
                        "kind": "bar",
                        "page": "Overview",
                        "title": "Sales",
                        "data_roles": {},
                        "geometry": {"x": 0.0, "y": 0.0, "width": 1000.0, "height": 800.0, "z_index": 0}
                    }
                ],
                "interactions": []
            },
            "results": {"visuals": {"Sales": {"amount": [10.0]}}}
        })
        .to_string(),
    );
    let pairings_path = dir.path().join("pairings.json");
    write_file(
        &pairings_path,
        &json!([
            {
                "case_id": "demo",
                "source_artifact": twb.to_string_lossy(),
                "actual_payload_path": payload_path.to_string_lossy()
            }
        ])
        .to_string(),
    );
    let oracle_dir = dir.path().join("oracles");
    let output_path = dir.path().join("rescore.json");
    let (code, _, err) = invoke(&[
        "rescore-visual",
        "--pairings",
        pairings_path.to_str().unwrap(),
        "--oracle-dir",
        oracle_dir.to_str().unwrap(),
        "--output",
        output_path.to_str().unwrap(),
        "--root",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let report: Value = serde_json::from_str(&fs::read_to_string(&output_path).unwrap()).unwrap();
    assert_eq!(report["summary"]["cases"], 1);
    assert!(oracle_dir.join("demo/reference_payload.json").is_file());

    let ref_buf = dir.path().join("ref.rgb");
    let act_buf = dir.path().join("act.rgb");
    let regions_path = dir.path().join("regions.json");
    let pixels = vec![100u8; 4 * 4 * 3];
    fs::write(&ref_buf, &pixels).unwrap();
    fs::write(&act_buf, &pixels).unwrap();
    write_file(
        &regions_path,
        &json!([
            {
                "name": "full",
                "x": 0,
                "y": 0,
                "width": 4,
                "height": 4,
                "max_mean_difference": 0.05,
                "max_changed_ratio": 0.05,
                "max_ink_loss": 0.05
            }
        ])
        .to_string(),
    );
    let (code, out, err) = invoke(&[
        "compare-visual",
        "--reference",
        ref_buf.to_str().unwrap(),
        "--actual",
        act_buf.to_str().unwrap(),
        "--width",
        "4",
        "--height",
        "4",
        "--regions",
        regions_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    let compared: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(compared["status"], "passed");

    let diff_pixels = vec![240u8; 4 * 4 * 3];
    fs::write(&act_buf, &diff_pixels).unwrap();
    let (code, out, _) = invoke(&[
        "compare-visual",
        "--reference",
        ref_buf.to_str().unwrap(),
        "--actual",
        act_buf.to_str().unwrap(),
        "--width",
        "4",
        "--height",
        "4",
        "--regions",
        regions_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    let compared: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(compared["status"], "failed");
}

#[test]
fn validate_fidelity_corpus_rejects_invalid_manifest() {
    let dir = tempdir().unwrap();
    let manifest_path = dir.path().join("manifest.json");
    write_file(
        &manifest_path,
        &json!({"schema_version": "0.0.0"}).to_string(),
    );
    let (code, _, err) = invoke(&[
        "validate-fidelity-corpus",
        "--manifest",
        manifest_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("ValueError"), "stderr: {err}");
}

#[test]
fn validate_migration_unit_rules_and_four_verdicts() {
    assert_eq!(
        nombre_demo("kpi-disponibilidad-cba99b656a"),
        "kpi-disponibilidad"
    );

    let missing_num = canal_numerica("demo-a", None);
    assert_eq!(missing_num["estado"], "not_evaluable");
    assert!(missing_num["causa"].as_str().unwrap().contains("ausente"));

    let dir = tempdir().unwrap();
    let dax_diff = dir.path().join("dax_diff.json");
    write_file(
        &dax_diff,
        &json!({"demos": [{"demo": "demo-a", "total": 10, "diferencias": 3}]}).to_string(),
    );
    let num_diff = canal_numerica("demo-a", Some(&dax_diff));
    assert_eq!(num_diff["estado"], "evaluada_con_diferencias");
    assert_eq!(num_diff["diferencias"], 3);

    let (v, c) = decidir_veredicto(
        &json!({"estado": "fallo", "causa": "errores"}),
        &json!({"estado": "evaluada_ok"}),
        &json!({}),
    );
    assert_eq!(v, "failed");
    assert!(!c.is_empty());

    let (v, _) = decidir_veredicto(
        &json!({"estado": "not_evaluable", "causa": "sin pbip"}),
        &json!({"estado": "not_evaluable", "causa": "sin reporte"}),
        &json!({}),
    );
    assert_eq!(v, "not_evaluable");

    let (v, c) = decidir_veredicto(
        &json!({"estado": "ok"}),
        &json!({"estado": "evaluada_ok"}),
        &json!({"recomendacion": "aceptar"}),
    );
    assert_eq!(v, "migrated_full");
    assert!(c.is_empty());

    let (v, c) = decidir_veredicto(
        &json!({"estado": "ok"}),
        &json!({"estado": "evaluada_ok"}),
        &json!({"recomendacion": "mejorar"}),
    );
    assert_eq!(v, "migrated_partial");
    assert!(c.iter().any(|item| item.contains("mejorar")));

    let corpus = dir.path().join("corpus");
    let neutral = dir.path().join("neutral");
    for demo in [
        "full-aaaa1111",
        "partial-bbbb2222",
        "failed-cccc3333",
        "sinpbip-dddd4444",
    ] {
        fs::create_dir_all(corpus.join(demo)).unwrap();
    }
    for (demo, exito) in [("full", true), ("partial", true), ("failed", false)] {
        let pbip_dir = neutral.join(format!("{demo}-20260801"));
        let vis_dir = pbip_dir.join(format!("{demo}.Report/definition/pages/p1/visuals/v1"));
        fs::create_dir_all(&vis_dir).unwrap();
        write_file(
            &pbip_dir.join(format!("{demo}.SemanticModel/definition/tables/t.tmdl")),
            "table t\n\tcolumn Id\n",
        );
        write_file(&pbip_dir.join(format!("{demo}.pbip")), "{}");
        write_file(
            &pbip_dir.join(format!("{demo}.Report/definition/pages/pages.json")),
            "[]",
        );
        if exito {
            write_file(
                &pbip_dir.join(format!("{demo}.Report/definition/pages/p1/page.json")),
                &json!({"displayName": "P1"}).to_string(),
            );
            write_file(
                &vis_dir.join("visual.json"),
                &json!({"visual": {"visualType": "barChart", "query": {"queryState": {
                    "Y": {"projections": [{"field": {"Column": {
                        "Expression": {"SourceRef": {"Entity": "t"}}, "Property": "Id"
                    }}}]}
                }}}})
                .to_string(),
            );
        }
    }
    let clasif_path = dir.path().join("classification.jsonl");
    write_trace(
        &clasif_path,
        &[
            json!({
                "demo": "full",
                "estado": "observado",
                "estetica": "alta",
                "parecido_dashboard_original": "alta",
                "recomendacion": "aceptar"
            })
            .to_string(),
            json!({
                "demo": "partial",
                "estado": "observado",
                "estetica": "baja",
                "parecido_dashboard_original": "baja",
                "recomendacion": "mejorar"
            })
            .to_string(),
        ],
    );
    let dax_path = dir.path().join("dax.json");
    write_file(
        &dax_path,
        &json!({"demos": {"full": {"total": 5, "diferencias": 0}}}).to_string(),
    );

    let clasifs = cargar_clasificaciones(&clasif_path).unwrap();
    let resultado = validar_corpus(&corpus, &neutral, Some(&dax_path), clasifs.as_ref());
    assert_eq!(
        resultado["summary"],
        json!({
            "migrated_full": 1,
            "migrated_partial": 1,
            "failed": 1,
            "not_evaluable": 1
        })
    );

    let without_dax = validar_corpus(&corpus, &neutral, None, clasifs.as_ref());
    let full = without_dax["demos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["demo"] == "full")
        .unwrap();
    assert_eq!(full["veredicto"], "migrated_partial");
    assert!(
        full["causas"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().contains("Numérica"))
    );

    let ok_struct = canal_structural("full", &neutral);
    assert_eq!(ok_struct["estado"], "ok");
    assert!(ok_struct["visuales"].as_u64().unwrap() >= 1);

    let missing_struct = canal_structural("sinpbip", &neutral);
    assert_eq!(missing_struct["estado"], "not_evaluable");
    assert!(missing_struct.get("causa").is_some());

    let cli_out = dir.path().join("mig_report.json");
    let (code, _, err) = invoke(&[
        "validate-migration",
        "--corpus",
        corpus.to_str().unwrap(),
        "--neutral-dir",
        neutral.to_str().unwrap(),
        "--dax-report",
        dax_path.to_str().unwrap(),
        "--classifications",
        clasif_path.to_str().unwrap(),
        "--out",
        cli_out.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(cli_out.is_file());
}
