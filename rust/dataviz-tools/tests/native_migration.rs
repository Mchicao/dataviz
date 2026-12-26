use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

use dataviz_tools::build_showcase::{
    generate_sources, numeric_oracle, synthetic_rows, ui_artifact,
};
use dataviz_tools::validate_migration::{canal_numerica, canal_structural, pbip_mas_reciente};
use dataviz_tools::validate_runtime_numeric::validate_visual;
use serde_json::{Value, json};
use zip::{ZipWriter, write::SimpleFileOptions};

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dataviz-tools"))
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
}

fn read(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn inputs() -> (Value, Value, Value) {
    let field = json!({"kind":"field_ref","name":"Category"});
    let visual = json!({"name":"Sales by category","query":{"from_datasource":"demo","group_by":[field],"select":[
        {"alias":"Category","expression":field},{"alias":"Sales","expression":{"kind":"measure_ref","name":"Sales"}}
    ]}});
    let rows = json!({"demo":{"rows":[{"Category":"A","Sales":10.0},{"Category":"A","Sales":5.5},{"Category":"B","Sales":3.0}]}});
    let metrics = json!({"Sales":{"name":"Sales","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Sales"}]}}});
    (visual, rows, metrics)
}

#[test]
fn grouped_results_require_exact_coverage_and_projected_aliases() {
    let (mut v, rows, metrics) = inputs();
    v["query"]["select"][0]["alias"] = json!("demo.Category");
    let compare = |labels: Value, values: Value| {
        validate_visual(
            &v,
            &json!({"field:demo.Category":labels,"measure:Sales":values,"metadata:warning":["text"]}),
            &rows,
            &metrics,
        )
    };
    let pass = compare(json!(["B", "A"]), json!([3, 15.5]));
    assert_eq!(pass["status"], "passed");
    assert_eq!(pass["checked_values"], 2);
    for (labels, values) in [
        (json!(["A", "B"]), json!([3, 15.5])),
        (json!(["A", "B", "A"]), json!([15.5, 3, 15.5])),
        (json!(["A", "B", "C"]), json!([15.5, 3, 9])),
        (json!(["A"]), json!([15.5])),
        (json!([]), json!([])),
        (json!(["A", "B"]), json!([15.5])),
    ] {
        assert_eq!(compare(labels, values)["status"], "failed");
    }
    let wrong = compare(json!(["A", "B"]), json!([15.0, 3]));
    assert!(
        wrong["differences"][0]
            .as_str()
            .unwrap()
            .contains("actual=15.0 expected=15.5")
    );
    v["query"]["group_by"][0]["name"] = json!("Calculated Category");
    let blocked = validate_visual(&v, &json!({}), &rows, &metrics);
    assert_eq!(blocked["status"], "not_evaluable");
    assert_eq!(blocked["blockers"], json!(["computed group_by"]));
}

#[test]
fn filters_respect_ownership_and_count_only_present_text() {
    let (mut v, mut rows, mut metrics) = inputs();
    let actual = json!({"field:Category":["A"],"measure:Sales":[15.5]});
    for (op, value) in [("eq", "A"), ("in", "A"), ("ne", "B"), ("not_in", "B")] {
        v["query"]["filters"] = json!([{"expression":{"kind":"field_ref","name":"Category","entity":"demo"},"op":op,"values":[value]}]);
        assert_eq!(
            validate_visual(&v, &actual, &rows, &metrics)["status"],
            "passed"
        );
    }
    v["query"]["filters"][0]["expression"]["entity"] = json!("other");
    assert_eq!(
        validate_visual(&v, &actual, &rows, &metrics)["status"],
        "not_evaluable"
    );
    v["query"]["filters"] = json!([]);
    rows["demo"]["rows"] = Value::Array(
        [Some("same"), Some("same"), Some(""), None]
            .into_iter()
            .map(|value| json!({"Category":"A","Sales":value}))
            .collect(),
    );
    for (op, count) in [("count", 3), ("count_distinct", 2)] {
        metrics["Sales"]["expression"]["name"] = json!(op);
        let actual = json!({"field:Category":["A"],"measure:Sales":[count]});
        assert_eq!(
            validate_visual(&v, &actual, &rows, &metrics)["checked_values"],
            1
        );
        assert_eq!(
            validate_visual(&v, &actual, &rows, &metrics)["status"],
            "passed"
        );
        let wrong = json!({"field:Category":["A"],"measure:Sales":[4]});
        assert_eq!(
            validate_visual(&v, &wrong, &rows, &metrics)["status"],
            "failed"
        );
    }
}

#[test]
fn inline_aggregates_use_physical_columns_and_declared_output_roles() {
    let (mut v, rows, metrics) = inputs();
    v["query"]["select"][1] = json!({"alias":"Total","expression":metrics["Sales"]["expression"]});
    let actual = json!({"field:Category":["A","B"],"measure:Total":[15.5,3]});
    assert_eq!(
        validate_visual(&v, &actual, &rows, &json!({}))["checked_values"],
        2
    );
    v["data_roles"] = json!({"y_axis":["field:Total"]});
    let actual = json!({"field:Category":["A","B"],"field:Total":[15.5,3]});
    assert_eq!(
        validate_visual(&v, &actual, &rows, &json!({}))["status"],
        "passed"
    );
    v["data_roles"]["y_axis"] = json!(["measure:Total"]);
    assert_eq!(
        validate_visual(&v, &actual, &rows, &json!({}))["status"],
        "failed"
    );
    v["query"]["select"][1]["expression"]["children"][0]["entity"] = json!("other");
    assert_eq!(
        validate_visual(&v, &actual, &rows, &json!({}))["status"],
        "not_evaluable"
    );
    v["query"]["select"][1]["expression"] =
        json!({"kind":"opaque","value":"CALCULATE(SUM(Orders[Revenue]))"});
    assert_eq!(
        validate_visual(&v, &actual, &rows, &metrics)["status"],
        "not_evaluable"
    );
}

#[test]
fn scalar_kpis_compute_conditional_arithmetic_and_distinguish_blank_from_zero() {
    let (mut v, rows, mut metrics) = inputs();
    let sum = metrics["Sales"]["expression"].clone();
    let blank = json!({"kind":"literal","value":null});
    metrics["Sales"]["expression"] = json!({"kind":"conditional","children":[
        {"kind":"binary","op":"eq","children":[sum,blank]},blank,
        {"kind":"binary","op":"sub","children":[sum,{"kind":"literal","value":2}]}
    ]});
    v["query"]["group_by"] = json!([]);
    v["query"]["select"].as_array_mut().unwrap().remove(0);
    let actual = json!({"measure:Sales":16.5});
    assert_eq!(
        validate_visual(&v, &actual, &rows, &metrics)["status"],
        "passed"
    );
    v["query"]["filters"] = json!([{"expression":{"kind":"field_ref","name":"Category"},"op":"eq","values":["Missing"]}]);
    for (value, status) in [
        (Value::Null, "passed"),
        (json!(0), "failed"),
        (json!([]), "failed"),
    ] {
        assert_eq!(
            validate_visual(&v, &json!({"measure:Sales":value}), &rows, &metrics)["status"],
            status
        );
    }
}

#[test]
fn midnight_dates_match_but_forecast_estimates_are_never_certified() {
    let (mut v, mut rows, metrics) = inputs();
    rows["demo"]["rows"] = json!([{"Category":"2026-01-10 00:00:00","Sales":2}]);
    let actual = json!({"field:Category":["2026-01-10"],"measure:Sales":[2]});
    assert_eq!(
        validate_visual(&v, &actual, &rows, &metrics)["status"],
        "passed"
    );
    v["forecast"] = json!({"period":"month","time_field":"Category","ignore_last":1});
    rows["demo"]["rows"] = json!([{"Category":"2026-01-10T00:00:00","Sales":2},{"Category":"2026-01-20T00:00:00","Sales":3},{"Category":"2026-02-10T00:00:00","Sales":7}]);
    let actual = json!({"field:Category":["2026-01-01T00:00:00","2026-03-01T00:00:00"],"measure:Sales":[5,9]});
    let result = validate_visual(&v, &actual, &rows, &metrics);
    assert_eq!(result["status"], "partial");
    assert_eq!(result["checked_values"], 1);
    assert_eq!(
        result["limitations"],
        json!(["forecast estimates not independently evaluated"])
    );
}

#[test]
fn integer_and_float_spellings_match_in_filters_and_group_keys() {
    let (mut v, mut rows, metrics) = inputs();
    for (raw, other) in [(json!(5), json!(5.0)), (json!(5.0), json!(5))] {
        rows["demo"]["rows"] = json!([
            {"Category":raw,"Sales":2},{"Category":other,"Sales":3},{"Category":5.5,"Sales":7}
        ]);
        for (op, value, label, total) in [
            ("eq", &other, json!(5), 5),
            ("in", &raw, json!(5.0), 5),
            ("ne", &other, json!(5.5), 7),
            ("not_in", &raw, json!(5.5), 7),
        ] {
            v["query"]["filters"] = json!([{"expression":{"kind":"field_ref","name":"Category"},"op":op,"values":[value]}]);
            let actual = json!({"field:Category":[label],"measure:Sales":[total]});
            let result = validate_visual(&v, &actual, &rows, &metrics);
            assert_eq!(result["status"], "passed", "{op}: {result}");
        }
    }
}

#[test]
fn numeric_group_keys_keep_large_integers_and_text_distinct() {
    let (v, mut rows, metrics) = inputs();
    rows["demo"]["rows"] = json!([
        {"Category":9_007_199_254_740_992_u64,"Sales":2},
        {"Category":9_007_199_254_740_993_u64,"Sales":3},
        {"Category":"5","Sales":7}
    ]);
    let status = |labels: Value| {
        let actual = json!({"field:Category":labels,"measure:Sales":[2,3,7]});
        validate_visual(&v, &actual, &rows, &metrics)["status"].clone()
    };
    assert_eq!(
        status(json!([
            9_007_199_254_740_992.0,
            9_007_199_254_740_993_u64,
            "5"
        ])),
        "passed"
    );
    assert_eq!(
        status(json!([
            9_007_199_254_740_992_u64,
            9_007_199_254_740_993_u64,
            5
        ])),
        "failed"
    );
}

#[test]
fn similar_project_names_are_not_credited() {
    let root = tempfile::tempdir().unwrap();
    for name in [
        "kpi-disponibilidad-lineas-20260801",
        "kpi-disponibilidad-equipos-2-20260801",
    ] {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("demo.pbip"), "{}").unwrap();
    }
    let demo = "kpi-disponibilidad-equipos";
    assert_eq!(pbip_mas_reciente(demo, root.path()), None);
    assert_eq!(
        canal_structural(demo, root.path())["estado"],
        "not_evaluable"
    );
    let exact = root.path().join(format!("{demo}-20260802-r2"));
    fs::create_dir_all(&exact).unwrap();
    fs::write(exact.join("demo.pbip"), "{}").unwrap();
    assert_eq!(pbip_mas_reciente(demo, root.path()), Some(exact));
}

#[test]
fn numeric_reports_only_credit_the_demo_they_name() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("dax.json");
    let entry = json!({"demo":"demo-a","total":5,"diferencias":0});
    for (report, named) in [
        (
            json!({"demos":[entry],"total":5,"diferencias":0}),
            "evaluada_ok",
        ),
        (
            json!({"resultados":[entry],"checks":5,"mismatches":0}),
            "evaluada_ok",
        ),
        (entry.clone(), "evaluada_ok"),
        (json!({"total":5,"diferencias":0}), "not_evaluable"),
    ] {
        fs::write(&path, report.to_string()).unwrap();
        assert_eq!(canal_numerica("demo-a", Some(&path))["estado"], named);
        for absent in ["demo-b", "demo-a-2"] {
            let channel = canal_numerica(absent, Some(&path));
            assert_eq!(channel["estado"], "not_evaluable", "{report}");
        }
    }
}

#[test]
fn numeric_cli_detects_missing_and_mismatched_evidence() {
    let root = tempfile::tempdir().unwrap();
    let case = root.path().join("cases/demo");
    fs::create_dir_all(&case).unwrap();
    let (v, rows, metrics) = inputs();
    let run = || {
        invoke(
            root.path(),
            &[
                "validate-runtime-numeric",
                "--corpus-dir",
                "cases",
                "--report",
                "report.json",
            ],
        )
    };
    let status = || read(root.path().join("report.json"))["cases"][0]["status"].clone();
    assert!(!run().status.success());
    assert_eq!(status(), "blocked");
    fs::write(case.join("summary.json"), "{}").unwrap();
    fs::write(
        case.join("query_context.json"),
        json!({"datasets":rows,"semantic_model":{"metrics":[metrics["Sales"]]}}).to_string(),
    )
    .unwrap();
    for (sales, expected) in [(15.5, "passed"), (15.0, "failed")] {
        let payload = json!({"plan":{"visuals":[v]},"results":{"visuals":{"Sales by category":{"field:Category":["A","B"],"measure:Sales":[sales,3]}}}});
        fs::write(case.join("payload.json"), payload.to_string()).unwrap();
        assert_eq!(run().status.success(), expected == "passed");
        assert_eq!(status(), expected);
    }
}

#[test]
fn retained_sources_are_deterministic_and_protect_edits() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    let b = root.path().join("b");
    let manifest = generate_sources(&a).unwrap();
    assert_eq!(manifest, generate_sources(&b).unwrap());
    assert_eq!(manifest, generate_sources(&a).unwrap());
    let pbip = a.join("powerbi");
    let entry = read(pbip.join("RetailOperations.pbip"));
    let report = pbip.join(entry["artifacts"][0]["report"]["path"].as_str().unwrap());
    let pbir = read(report.join("definition.pbir"));
    let model = report.join(pbir["datasetReference"]["byPath"]["path"].as_str().unwrap());
    let table = fs::read_to_string(model.join("definition/tables/Orders.tmdl")).unwrap();
    assert!(table.contains("Binary.FromText"));
    fs::write(a.join("orders.csv"), "user change").unwrap();
    assert!(generate_sources(&a).is_err());
    assert_eq!(
        fs::read_to_string(a.join("orders.csv")).unwrap(),
        "user change"
    );
}

#[test]
fn independent_totals_and_grain_follow_the_actual_orders() {
    let mut rows = synthetic_rows().unwrap();
    for (region, n, revenue, profit) in [
        (None, 12, 3090, 1460),
        (Some("North"), 4, 790, 376),
        (Some("South"), 4, 1010, 472),
        (Some("West"), 4, 1290, 612),
        (Some("Missing"), 0, 0, 0),
    ] {
        let oracle = numeric_oracle(&rows, region).unwrap();
        assert_eq!(oracle["row_count"], n);
        assert_eq!(oracle["TotalRevenue"], revenue);
        assert_eq!(oracle["GrossProfit"], profit);
        assert_eq!(oracle["grain_unique"], true);
    }
    let north = numeric_oracle(&rows, Some("North")).unwrap();
    assert_eq!(
        north["revenue_by_category"],
        json!({"Hardware":400,"Supplies":90,"Services":300})
    );
    assert_eq!(
        north["profit_by_month"],
        json!({"2026-01":132,"2026-02":180,"2026-03":64})
    );
    rows[0]["Revenue"] = json!(257);
    let changed = numeric_oracle(&rows, Some("North")).unwrap();
    assert_eq!(changed["TotalRevenue"], 807);
    assert_eq!(changed["GrossProfit"], 393);
    rows[0]["OrderId"] = json!(2);
    assert!(numeric_oracle(&rows, None).is_err());
}

#[test]
fn corpus_rejects_unignored_checkout_reports_before_writing() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".git")).unwrap();
    fs::create_dir(root.path().join("cases")).unwrap();
    let report = root.path().join("report.json");
    fs::write(&report, "preserve").unwrap();
    let result = invoke(
        root.path(),
        &["validate-corpus", "cases", "-o", "report.json"],
    );
    assert!(!result.status.success());
    assert_eq!(fs::read_to_string(report).unwrap(), "preserve");
}

#[test]
fn all_four_formats_are_inventoried_without_echoing_private_input() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("cases/nested");
    fs::create_dir_all(&dir).unwrap();
    for ext in ["PBIX", "pbip", "twb", "csv"] {
        fs::write(dir.join(format!("PrivateReport.{ext}")), "private content").unwrap();
    }
    let mut archive = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive
        .start_file("sample.twb", SimpleFileOptions::default())
        .unwrap();
    archive.write_all(&[b'A'; 1024]).unwrap();
    let mut bytes = archive.finish().unwrap().into_inner();
    let central = bytes
        .windows(4)
        .position(|part| part == b"PK\x01\x02")
        .unwrap();
    bytes[central + 24..central + 28].copy_from_slice(&300_000_000u32.to_le_bytes());
    fs::write(dir.join("PrivateReport.twbx"), bytes).unwrap();
    let result = invoke(
        root.path(),
        &["validate-corpus", "cases", "--report", "report.json"],
    );
    assert_eq!(result.status.code(), Some(1));
    let report = read(root.path().join("report.json"));
    assert_eq!(report["case_count"], 4);
    for case in report["cases"].as_array().unwrap() {
        assert_eq!(case["id"].as_str().unwrap().len(), 64);
        for kind in ["numeric", "runtime", "visual", "structural"] {
            assert_eq!(case[kind], "blocked");
        }
    }
    assert!(!report.to_string().contains("PrivateReport"));
    assert!(!report.to_string().contains("private content"));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("PrivateReport"));
}

#[test]
#[ignore = "requires sibling dataviz-server binary"]
fn native_migrations_produce_verified_web_variants_and_private_verdicts() {
    let root = tempfile::tempdir().unwrap();
    let output = invoke(
        root.path(),
        &[
            "build-showcase",
            "--sources",
            "relative-input",
            "--output",
            "handoff.json",
            "--ui-output",
            "web.json",
            "--repetitions",
            "1",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut artifact = read(root.path().join("handoff.json"));
    let web = read(root.path().join("web.json"));
    assert_eq!(web["schema_version"], "migration-showcase/1");
    assert_eq!(web["kind"], "migration_artifact");
    assert_eq!(artifact["acceptance"]["visual"], "requires_manual_review");
    assert_eq!(artifact["acceptance"]["production"], "not_validated");
    assert_eq!(artifact["corpus"]["synthetic_sales"]["tables"], 2);
    assert_eq!(artifact["corpus"]["synthetic_sales"]["visuals"], 2);
    assert_eq!(
        artifact["corpus"]["synthetic_sales"]["row_hydration"],
        "unavailable; external source declared only"
    );
    let layout = &artifact["corpus"]["synthetic_layout.pbix"];
    assert_eq!(layout["mode"], "layout_only");
    assert_eq!(layout["layout"]["pages"], 1);
    assert_eq!(layout["layout"]["visuals"], 1);
    assert_eq!(layout["data_model_member_present"], false);
    for (i, origin) in ["power_bi", "tableau"].iter().enumerate() {
        let source = &artifact["sources"][i];
        let example = &web["examples"][i];
        assert_eq!(source["origin"], *origin);
        assert_eq!(
            source["semantic_model"]["entities"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        if i == 0 {
            let names: std::collections::BTreeSet<_> = source["semantic_model"]["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["name"].as_str().unwrap())
                .collect();
            assert_eq!(
                names,
                std::collections::BTreeSet::from(["GrossProfit", "TotalRevenue"])
            );
        }
        for title in ["Profit by month", "Revenue by category"] {
            assert!(
                source["imported_render_plan"]["visuals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["title"] == title)
            );
        }
        let reference = &example["evidence"][1]["reference"];
        assert_eq!(reference["sha256"], source["source_sha256"]);
        assert_eq!(reference["timestamp"], artifact["generated_at"]);
        assert!(
            example["evidence"][2]["detail"]["en"]
                .as_str()
                .unwrap()
                .contains("precomputed")
        );
        assert_eq!(source["source_row_count"], 12);
        assert_eq!(source["hydrated_row_count"], 12);
        assert_eq!(source["render_plan_derivation"], "three_ir_snapshot");
        assert_eq!(source["timings"]["filter_compile_and_query"]["samples"], 5);
        let visuals = source["render_plan"]["visuals"].as_array().unwrap();
        assert_eq!(visuals.len(), 4);
        assert_eq!(visuals.iter().filter(|v| v["kind"] == "kpi").count(), 2);
        assert!(visuals.iter().all(|v| v["query"].is_object()));
        assert_eq!(example["pages"][0]["title"]["en"], "Overview");
        assert_eq!(example["pages"].as_array().unwrap().len(), 2);
        for page in example["pages"].as_array().unwrap() {
            assert_eq!(
                page["width"].as_f64(),
                Some(if i == 0 { 1120.0 } else { 1280.0 })
            );
            assert_eq!(page["variants"].as_array().unwrap().len(), 5);
            for (index, variant) in page["variants"].as_array().unwrap().iter().enumerate() {
                let case = &source["cases"][index];
                let runtime = &variant["runtime"];
                for visual in runtime["plan"]["visuals"].as_array().unwrap() {
                    let name = visual["name"].as_str().unwrap();
                    assert_eq!(visual["page"], page["id"]);
                    assert_eq!(
                        runtime["results"]["visuals"][name],
                        case["runtime"]["results"]["visuals"][name]
                    );
                }
                let total: i64 = variant["sourceValues"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v["value"].as_i64().unwrap())
                    .sum();
                let metric = if page["title"]["en"] == "Overview" {
                    "TotalRevenue"
                } else {
                    "GrossProfit"
                };
                assert_eq!(case["oracle"][metric], total);
            }
        }
        let statuses = example["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["status"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            statuses,
            [
                "partial",
                "passed",
                "partial",
                "requires_manual_review",
                "not_run"
            ]
        );
    }
    artifact["sources"][0]["cases"][0]["verdict"] = json!("fail");
    assert!(ui_artifact(&artifact).is_err());
    let result = invoke(
        root.path(),
        &[
            "validate-corpus",
            "relative-input",
            "--report",
            "private.json",
        ],
    );
    let report = read(root.path().join("private.json"));
    assert!(result.status.success(), "{report}");
    assert_eq!(report["case_count"], 2);
    for case in report["cases"].as_array().unwrap() {
        assert_eq!(case["runtime"], "executed");
        assert_eq!(case["numeric"], "matched_supported_cells");
        assert_eq!(case["checked_values"], 8);
        assert_eq!(case["visual"], "blocked");
    }
    assert!(!report.to_string().contains("Orders"));
    let output = invoke(
        root.path(),
        &[
            "migrate",
            "--twb",
            "relative-input/RetailOperations.twb",
            "--output",
            "metadata",
        ],
    );
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        root.path()
            .join("metadata/RetailOperations/pbip/schema-only.json")
            .is_file()
    );
}
