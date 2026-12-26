mod golden;
mod runtime;

use pbir_importer::compiler::{compile, resolve_entity_field};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn compiled_plan(source: &Path, workspace: &Path) -> Value {
    let ast = pbir_importer::import_project(source, workspace).unwrap();
    pbir_importer::compiler::compile_imported(&ast).unwrap()
}

fn model() -> Value {
    json!({"schema_version":"2.0.0","name":"demo","entities":[{"name":"sales","fields":[{"name":"region","data_type":"string"},{"name":"amount","data_type":"decimal"}]}],"metrics":[{"name":"total","data_type":"decimal","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"sales","name":"amount"}]}}],"parameters":[{"name":"threshold","data_type":"integer"}]})
}
fn presentation(bindings: Value) -> Value {
    json!({"schema_version":"1.0.0","doc_id":"demo","pages":[{"page_id":"p","name":"Page","visuals":[{"visual_id":"v","intent":"bar","title":"Revenue","geometry":{"x":0.0,"y":0.0,"width":100.0,"height":50.0,"z_index":0,"layout_mode":"tiled"},"bindings":bindings}]}]})
}
fn binding(id: &str, field: &str, role: &str, agg: Option<&str>) -> Value {
    json!({"binding_id":id,"field_name":field,"role":role,"aggregation":agg})
}

#[test]
fn preserved_query_failure_blocks_snapshot_execution() {
    let m = model();
    let mut p = presentation(json!([binding("x", "region", "x_axis", None)]));
    p["pages"][0]["visuals"][0]["properties"] =
        json!({"query_unavailable_reason":"source sort has no exact query translation"});
    let plan = compile(&m, Some(&p), None, "power_bi").unwrap();
    assert!(plan["body"]["visuals"][0]["query"].is_null());
    assert_eq!(
        plan["body"]["visuals"][0]["data_roles"],
        json!({"x_axis":"field:region"})
    );
    assert_eq!(plan, golden::load("unavailable"));
}

#[test]
fn number_formats_neutral_bindings_keep_explicit_precedence() {
    let mut m = model();
    m["metrics"][0]["format_string"] = json!("#,##0.00");
    let mut y = binding("y", "total", "y_axis", None);
    y["format_string"] = json!("0.0%");
    let mut value = binding("v", "total", "value", None);
    value["format_string"] = json!("$#,##0.00");
    let mut p = presentation(json!([y, value]));
    let expected_plans = golden::load("neutral_formats");
    for (intent, expected) in [("kpi_card", Some("$#,##0.00")), ("bar", None)] {
        p["pages"][0]["visuals"][0]["intent"] = json!(intent);
        let plan = compile(&m, Some(&p), None, "power_bi").unwrap();
        assert_eq!(
            plan["body"]["visuals"][0]["format_string"].as_str(),
            expected
        );
        assert_eq!(plan, expected_plans[intent]);
    }
}

#[test]
fn semantic_only_cards_preserve_metric_formats() {
    let expected_plans = golden::load("metric_formats");
    for format in ["$#,##0.00", "0.0%", ""] {
        let mut semantic = model();
        semantic["metrics"][0]["format_string"] = json!(format);
        let result = compile(&semantic, None, None, "power_bi").unwrap();
        assert_eq!(
            result["body"]["visuals"][0]["format_string"].as_str(),
            (!format.is_empty()).then_some(format)
        );
        assert_eq!(result, expected_plans[format]);
    }
}

#[test]
fn number_formats_imported_source_matches_durable_json_roundtrip() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("GlmBindings");
    write_pbir_fixture(&root);
    let card_path = root.join("GlmBindings.Report/definition/pages/p1/visuals/v20/visual.json");
    let mut card: Value = serde_json::from_slice(&std::fs::read(&card_path).unwrap()).unwrap();
    card["visual"]["query"]["queryState"] = json!({
        "Values":{"projections":[pbir_projection("Measure", "Sales", "TotalAmount")]},
        "Tooltips":{"projections":[pbir_projection("Measure", "Sales", "TotalUnits")]}
    });
    std::fs::write(&card_path, serde_json::to_vec(&card).unwrap()).unwrap();
    let table = root.join("GlmBindings.SemanticModel/definition/tables/Sales.tmdl");
    let original = std::fs::read_to_string(&table).unwrap();
    let snapshots = golden::load("imported_formats");
    for fmt in ["#,##0.00", "$#,##0.00", "0.0%", "", "#,##0.000"] {
        let text = original.replace("formatString: #,##0.00", &format!("formatString: {fmt}"));
        let text = if fmt.is_empty() {
            text.replace(
                "\t\tformatString: \n",
                "\t\tformatStringDefinition = IF(SUM(Sales[Amount]) < 0, \"0.0%\", \"$#,##0.00\")\n",
            )
        } else {
            text
        };
        std::fs::write(&table, text).unwrap();
        let ast = pbir_importer::import_source_ast(&root, scratch.path()).unwrap();
        let plan = pbir_importer::compiler::compile_imported(&ast).unwrap();
        let card = &plan["body"]["visuals"][1];
        assert_eq!(
            card["format_string"].as_str(),
            (!fmt.is_empty()).then_some(fmt)
        );
        assert_eq!(
            card["data_roles"],
            json!({"value":"measure:TotalAmount","tooltip":"measure:TotalUnits"})
        );
        let snapshot = &snapshots[fmt];
        assert_eq!(plan, snapshot["expected"], "source format {fmt}");
        let durable: Value =
            serde_json::from_str(&serde_json::to_string(snapshot).unwrap()).unwrap();
        assert_eq!(
            compile(
                &durable["model"],
                Some(&durable["presentation"]),
                Some(&durable["interaction"]),
                "power_bi"
            )
            .unwrap(),
            snapshot["expected"],
            "durable format {fmt}"
        );
    }
}

#[test]
fn compiler_resource_limits_reject_flat_dependency_chains() {
    for kind in ["field_ref", "measure_ref"] {
        let mut m = model();
        let chain: Vec<_> = (0..96)
            .map(|n| {
                json!({"name":format!("chain{n}"),"data_type":"decimal","expression":
                    if n == 95 { json!({"kind":"literal","value":1}) }
                    else { json!({"kind":kind,"name":format!("chain{}",n+1)}) }})
            })
            .collect();
        if kind == "field_ref" {
            m["entities"][0]["fields"]
                .as_array_mut()
                .unwrap()
                .extend(chain);
        } else {
            m["metrics"] = json!(chain);
        }
        let p = presentation(json!([binding("c", "chain0", "value", None)]));
        let error = compile(&m, Some(&p), None, "unknown").unwrap_err();
        assert!(error.to_string().contains("resource limit"), "{error}");
    }
}

#[test]
fn compiler_resource_work_budget_is_shared_across_visuals() {
    let mut m = model();
    m["metrics"] = json!(
        (0..15)
            .map(
                |n| json!({"name":format!("diamond{n}"),"data_type":"decimal","expression":
                    if n == 14 { json!({"kind":"field_ref","name":"amount"}) }
                    else { json!({"kind":"binary","children":[
                        {"kind":"measure_ref","name":format!("diamond{}",n+1)},
                        {"kind":"measure_ref","name":format!("diamond{}",n+1)}]}) }
                })
            )
            .collect::<Vec<_>>()
    );
    let mut p = presentation(json!([binding("d", "diamond0", "value", None)]));
    assert!(compile(&m, Some(&p), None, "unknown").is_ok());
    let template = p["pages"][0]["visuals"][0].clone();
    p["pages"][0]["visuals"] = json!(
        (0..100)
            .map(|n| {
                let mut visual = template.clone();
                visual["visual_id"] = json!(format!("v{n}"));
                visual
            })
            .collect::<Vec<_>>()
    );
    let error = compile(&m, Some(&p), None, "unknown").unwrap_err();
    assert!(error.to_string().contains("resource limit"), "{error}");
}

#[test]
fn compiler_resource_limits_cover_programmatic_json_nesting_and_size() {
    let mut m = model();
    let mut nested = Value::Null;
    for _ in 0..96 {
        nested = json!([nested]);
    }
    m["unused"] = nested;
    assert!(compile(&m, None, None, "unknown").is_err());
    m["unused"] = json!(vec![Value::Null; 10_000_001]);
    assert!(compile(&m, None, None, "unknown").is_err());
}

#[test]
fn calculated_field_cycles_and_missing_dependencies_fail_closed() {
    let p = presentation(json!([binding("c", "calculated", "value", None)]));
    for dependency in ["calculated", "missing"] {
        let mut m = model();
        m["entities"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "name":"calculated","data_type":"decimal",
                "expression":{"kind":"field_ref","name":dependency}
            }));
        let result = compile(&m, Some(&p), None, "unknown").unwrap();
        assert!(result["body"]["visuals"][0]["query"].is_null());
        let reason = result["body"]["metadata"]["diagnostics"][0]["reason"]
            .as_str()
            .unwrap();
        assert!(
            reason.contains(if dependency == "calculated" {
                "cyclic"
            } else {
                "missing"
            }),
            "{reason}"
        );
    }
}

#[test]
fn compiled_fixture_is_byte_identical() {
    let fixture = pbir_importer::fixture_path();
    let mut plan = compiled_plan(&fixture, fixture.parent().unwrap());
    plan.sort_all_objects();
    let actual = format!("{}\n", serde_json::to_string_pretty(&plan).unwrap());
    let expected = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/compiled_sales.json"),
    )
    .unwrap();
    assert_eq!(actual.as_bytes(), expected);
}

#[test]
fn imported_geometry_rejects_overflow_and_preserves_fractional_layers() {
    let mut ast = json!({
        "origin_kind":"power_bi", "schema_version":"2.0.0",
        "root":{"name":"geometry", "children":[
            {"origin_tag":"semantic_model", "children":[]},
            {"origin_tag":"report", "children":[{"kind":"page", "attributes":{"page_id":"p"},
                "children":[{"kind":"visual", "name":"Card", "attributes":{"visual_id":"v", "visual_type":"card"},
                    "raw_payload":{"position":{"x":1.5,"y":2.0,"width":100.0,"height":50.0,"z":0}}}]}]}
        ]}
    });
    for (literal, expected) in [("100.0", 100), ("1e2", 100), ("2.9", 2), ("-2.9", 0)] {
        ast["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["position"]["z"] =
            serde_json::from_str(literal).unwrap();
        let plan = pbir_importer::compiler::compile_imported(&ast).unwrap();
        let geometry = &plan["body"]["visuals"][0]["geometry"];
        assert_eq!(geometry["x"], json!(1.5));
        assert_eq!(geometry["z_index"], json!(expected));
    }
    for key in ["x", "y", "width", "height", "z"] {
        for literal in ["1e400", "-1e400"] {
            let mut invalid = ast.clone();
            invalid["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["position"]
                [key] = serde_json::from_str(literal).unwrap();
            assert!(
                pbir_importer::compiler::compile_imported(&invalid).is_err(),
                "{key}={literal}"
            );
        }
    }
    ast["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["position"]["z"] =
        serde_json::from_str("18446744073709551617").unwrap();
    assert!(pbir_importer::compiler::compile_imported(&ast).is_err());
}

#[test]
fn queries_and_fallback_match_golden_plans() {
    let m = model();
    let mut cases = vec![json!({"model":m})];
    for bindings in [
        json!([]),
        json!([
            binding("r", "region", "x_axis", None),
            binding("m", "total", "value", None)
        ]),
        json!([
            binding("a", "sales.amount", "value", None),
            binding("b", "sales.amount", "value", Some("sum")),
            binding("c", "sales.amount", "value", Some("avg")),
            binding("d", "sales.amount", "value", Some("sum"))
        ]),
        json!([binding("p", "threshold", "value", None)]),
        json!([binding("u", "missing", "x_axis", None)]),
        json!([binding("m", "total", "value", Some("sum"))]),
    ] {
        cases.push(json!({"model":m,"presentation":presentation(bindings)}));
    }
    let mut hidden = presentation(json!([]));
    hidden["pages"][0]["visuals"][0]["is_visible"] = json!(false);
    cases.push(json!({"model":m,"presentation":hidden}));
    let mut limited = presentation(json!([binding("r", "region", "x_axis", None)]));
    limited["pages"][0]["visuals"][0]["properties"] = json!({"query_limit":true});
    cases.push(json!({"model":m,"presentation":limited}));
    let filter = json!({"filter_id":"f","name":"Region","target_field":"region","operator":"equals","values":["West"],"scope":"page"});
    let mut p = presentation(json!([
        binding("r", "region", "x_axis", None),
        binding("m", "total", "value", None)
    ]));
    p["pages"][0]["visuals"][0]["properties"] = json!({"query_limit":0});
    let mut i = json!({"schema_version":"1.1.0","doc_id":"demo","global_filters":[],"pages":[{"page_id":"p","filters":[filter],"cross_filters":[{"rule_id":"cross","source_visual_id":"v","target_visual_ids":["v"],"behavior":"highlight"},{"rule_id":"disabled","source_visual_id":"v","target_visual_ids":["v"],"behavior":"none"}],"drills":[{"drill_id":"drill","target_visual_id":"v"}],"navigations":[{"action_id":"nav","trigger_source_id":"v","kind":"page_nav","target_page_id":"p"}]}]});
    cases.push(json!({"model":m,"presentation":p,"interaction":i}));
    i["pages"][0]["filters"][0]["scope"] = json!("visual");
    cases.push(json!({"model":m,"presentation":p,"interaction":i}));
    i["pages"][0]["filters"][0]["target_visual_ids"] = json!(["other"]);
    cases.push(json!({"model":m,"presentation":p,"interaction":i}));
    let mut second = p["pages"][0].clone();
    second["page_id"] = json!("second");
    second["visuals"][0]["visual_id"] = json!("second_v");
    p["pages"].as_array_mut().unwrap().push(second);
    i["pages"][0]["filters"][0]["scope"] = json!("workbook");
    i["pages"][0]["filters"][0]["target_visual_ids"] = json!([]);
    cases.push(json!({"model":m,"presentation":p,"interaction":i}));
    let expected = golden::load("queries");
    assert_eq!(cases.len(), expected.as_array().unwrap().len());
    for (index, c) in cases.iter().enumerate() {
        let mut actual = compile(
            &c["model"],
            c.get("presentation"),
            c.get("interaction"),
            "power_bi",
        )
        .unwrap();
        actual.sort_all_objects();
        let mut e = expected[index].clone();
        e.sort_all_objects();
        assert_eq!(
            serde_json::to_string_pretty(&actual).unwrap(),
            serde_json::to_string_pretty(&e).unwrap(),
            "case {index}"
        );
    }
}

#[test]
fn refuses_ambiguous_fields_and_incomplete_snapshot() {
    let mut m = model();
    let other = json!({"name":"targets","fields":[{"name":"region","data_type":"string"}]});
    m["entities"].as_array_mut().unwrap().push(other);
    assert!(resolve_entity_field(&m, "region").is_err());
    assert_eq!(
        resolve_entity_field(&m, "sales.region").unwrap(),
        ("sales".into(), "region".into())
    );
    assert!(compile(&m, None, Some(&json!({})), "power_bi").is_err());
    let mut p = presentation(json!([]));
    let duplicate = p["pages"][0]["visuals"][0].clone();
    p["pages"][0]["visuals"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(compile(&m, Some(&p), None, "power_bi").is_err());
}

#[test]
fn semantic_filter_is_not_dropped_or_coerced() {
    let mut m = model();
    m["filters"] = json!([{"name":"locked", "target":{"kind":"field_ref","entity":"sales","name":"amount","data_type":"decimal"},"operator":"between","values":[0.1,0.2],"viewer_hidden":true,"viewer_locked":true}]);
    let p = presentation(json!([binding("r", "region", "row", None)]));
    let plan = compile(&m, Some(&p), None, "power_bi").unwrap();
    let filters = &plan["body"]["visuals"][0]["query"]["filters"];
    assert_eq!(filters.as_array().unwrap().len(), 1);
    assert_eq!(filters[0]["values"], json!([0.1, 0.2]));
    assert_eq!(filters[0]["expression"]["data_type"], "decimal");
}

#[test]
fn malformed_filter_collections_are_rejected() {
    let p = presentation(json!([binding("r", "region", "row", None)]));
    for filters in [Value::Null, json!({"operator":"eq"}), json!("invalid")] {
        let mut m = model();
        m["filters"] = filters;
        assert!(compile(&m, Some(&p), None, "unknown").is_err());
    }
}

#[test]
fn filter_integer_literals_beyond_u64_remain_exact() {
    let p = presentation(json!([binding("r", "region", "row", None)]));
    for literal in ["18446744073709551617", "-18446744073709551617"] {
        let mut m = model();
        m["filters"] = serde_json::from_str(&format!(
            r#"[{{"name":"f","target":{{"kind":"field_ref","name":"amount"}},"operator":"eq","values":[{literal}]}}]"#
        )).unwrap();
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        assert_eq!(
            plan["body"]["visuals"][0]["query"]["filters"][0]["values"][0].to_string(),
            literal
        );
    }
}

#[test]
fn ascii_control_whitespace_in_scope_does_not_drop_predicates() {
    let p = presentation(json!([binding("r", "region", "row", None)]));
    for control in ['\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}'] {
        for scope in [
            format!("visual:{control}v"),
            format!("page:{control}p"),
            format!("report{control}"),
        ] {
            let mut m = model();
            m["filters"] = json!([{"name":"f","target":{"kind":"field_ref","name":"amount"},"operator":"eq","values":[1],"applies_to":[scope]}]);
            let plan = compile(&m, Some(&p), None, "unknown").unwrap();
            assert_eq!(
                plan["body"]["visuals"][0]["query"]["filters"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        let mut m = model();
        m["filters"] = json!([{"name":"f","target":{"kind":"field_ref","name":"amount"},"operator":"eq","values":[1],"applies_to":[format!("visual:{control}")]}]);
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        assert!(plan["body"]["visuals"][0]["query"].is_null());
        assert!(
            plan["body"]["metadata"]["diagnostics"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("unknown scope")
        );
    }
}

#[test]
fn invalid_filter_data_types_and_missing_calculated_metrics_fail_closed() {
    let p = presentation(json!([binding("r", "region", "row", None)]));
    for data_type in [json!({"x":1}), json!("not-a-type"), Value::Null] {
        let mut m = model();
        m["filters"] = json!([{"name":"f","target":{"kind":"field_ref","name":"amount","data_type":data_type},"operator":"eq","values":[1]}]);
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        assert!(plan["body"]["visuals"][0]["query"].is_null());
    }
    let mut m = model();
    m["entities"][0]["fields"].as_array_mut().unwrap().push(json!({"name":"calc","data_type":"decimal","expression":{"kind":"measure_ref","name":"missing"}}));
    m["filters"] = json!([{"name":"f","target":{"kind":"field_ref","name":"calc"},"operator":"eq","values":[1]}]);
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    assert!(plan["body"]["visuals"][0]["query"].is_null());
}

#[test]
fn unsupported_semantic_filters_fail_closed_and_preserve_canonical_diagnostics() {
    let p = presentation(json!([binding("r", "region", "row", None)]));
    let filter = json!({"name":"canonical","target":{"kind":"field_ref","entity":"sales","name":"amount"},"operator":"eq","values":[1]});
    for (key, value, reason) in [
        (
            "applies_to",
            json!(["z", "a", "z"]),
            "filter 'canonical' has unknown scope(s): ['a', 'z']",
        ),
        (
            "applies_to",
            json!(["report", " "]),
            "filter 'canonical' has an empty scope",
        ),
        (
            "applies_to",
            json!(["visual:"]),
            "filter 'canonical' has unknown scope(s): ['visual:']",
        ),
        (
            "target",
            json!({"kind":"agg"}),
            "filter 'canonical' has unsupported target kind 'agg'",
        ),
        ("values", json!([]), "eq requiere exactamente un valor"),
        (
            "applies_to",
            json!("report"),
            "semantic filter scopes must be an array",
        ),
        (
            "values",
            json!({}),
            "semantic filter values must be an array",
        ),
        (
            "values",
            json!([[1]]),
            "semantic filter values must contain scalars",
        ),
    ] {
        let mut f = filter.clone();
        f[key] = value;
        let mut m = model();
        m["filters"] = json!([f]);
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        assert!(plan["body"]["visuals"][0]["query"].is_null());
        assert_eq!(
            plan["body"]["metadata"]["diagnostics"][0]["reason"],
            format!("Executable query unavailable: {reason}")
        );
    }
}

#[test]
fn unicode_scope_resolution_is_bounded_but_operand_text_and_scalar_kinds_are_not_coerced() {
    let mut m = model();
    m["filters"] = json!([{"name":"canonical","target":{"kind":"field_ref","name":"region"},"operator":"in","values":["Straße",null,true,1,1.0,9007199254740993i64]}]);
    let mut p = presentation(json!([binding("r", "region", "row", None)]));
    p["pages"][0]["name"] = json!("ſummary");
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    assert_eq!(
        plan["body"]["visuals"][0]["query"]["filters"][0]["values"],
        m["filters"][0]["values"]
    );
    for scope in ["page:summary", "page:ſummary"] {
        m["filters"][0]["applies_to"] = json!([scope]);
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        assert!(plan["body"]["visuals"][0]["query"].is_null());
        assert!(
            plan["body"]["metadata"]["diagnostics"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("experimental compiler scope")
        );
    }
}

#[test]
#[ignore = "manual repeated synthetic compiler timing, not a performance gate"]
fn synthetic_compile_timing() {
    let m = model();
    for count in [1, 10, 100] {
        let mut p = presentation(json!([binding("r", "region", "row", None)]));
        let template = p["pages"][0]["visuals"][0].clone();
        p["pages"][0]["visuals"] = json!(
            (0..count)
                .map(|n| {
                    let mut v = template.clone();
                    v["visual_id"] = json!(format!("v{n}"));
                    v
                })
                .collect::<Vec<_>>()
        );
        let mut samples = Vec::new();
        for _ in 0..7 {
            let start = std::time::Instant::now();
            for _ in 0..50 {
                std::hint::black_box(compile(&m, Some(&p), None, "unknown").unwrap());
            }
            samples.push(start.elapsed().as_micros());
        }
        samples.sort();
        eprintln!("unoptimized no-filter visuals={count} 50-compiles-us={samples:?}");
    }
}

#[test]
fn semantic_filter_corpus_and_emitted_runtime_queries() {
    let fixture = golden::load("semantic_filters");
    let columns = &fixture["columns"];
    let rows = &fixture["rows"];
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 46, "{}", cases.len());
    let mut executed = 0usize;
    let mut blocked = 0usize;
    for (index, case) in cases.iter().enumerate() {
        let actual = compile(
            &case["model"],
            Some(&case["presentation"]),
            case.get("interaction").filter(|i| !i.is_null()),
            "unknown",
        )
        .unwrap();
        assert_eq!(actual, case["expected"], "canonical filter fixture {index}");
        let expected_visuals = case["expected"]["body"]["visuals"].as_array().unwrap();
        let actual_visuals = actual["body"]["visuals"].as_array().unwrap();
        let expected_rows = case["rows"].as_array().unwrap();
        assert_eq!(actual_visuals.len(), expected_visuals.len());
        assert_eq!(actual_visuals.len(), expected_rows.len());
        for (visual_index, ((expected_visual, actual_visual), expected_result)) in expected_visuals
            .iter()
            .zip(actual_visuals)
            .zip(expected_rows)
            .enumerate()
        {
            if expected_visual["query"].is_null() {
                assert!(
                    actual_visual["query"].is_null(),
                    "case {index} visual {visual_index}"
                );
                assert!(
                    expected_result.is_null(),
                    "case {index} visual {visual_index}"
                );
                blocked += 1;
                continue;
            }
            let actual_rows =
                runtime::execute(&case["model"], &actual_visual["query"], columns, rows).unwrap();
            assert_eq!(
                actual_rows, *expected_result,
                "case {index} visual {visual_index}"
            );
            executed += 1;
        }
    }
    assert!(executed > 0 && blocked > 0);
}

#[test]
#[ignore = "manual release lookup benchmark, not a performance gate"]
fn compiler_lookup_timing() {
    use sha2::{Digest, Sha256};
    for (label, fields, metrics, visuals, mode, iterations) in [
        ("small", 2, 1, 1, "mixed", 1000),
        ("wide_fields", 1500, 1000, 300, "fields", 3),
        ("wide_metrics", 1500, 1000, 300, "metrics", 3),
        ("wide_mixed", 1500, 1000, 300, "mixed", 3),
        ("semantic_only", 1500, 1000, 0, "mixed", 3),
    ] {
        let m = json!({"schema_version":"2.0.0","name":"lookup-benchmark",
            "entities":[{"name":"sales","fields":(0..fields).map(|n| json!({"name":format!("f{n}"),"data_type":"decimal"})).collect::<Vec<_>>()}],
            "metrics":(0..metrics).map(|n| json!({"name":format!("m{n}"),"data_type":"decimal","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"sales","name":format!("f{}",fields-1)}]}})).collect::<Vec<_>>(),
            "parameters":[{"name":"threshold"}]});
        let mut p = presentation(json!([]));
        let template = p["pages"][0]["visuals"][0].clone();
        p["pages"][0]["visuals"] = json!(
            (0..visuals)
                .map(|n| {
                    let mut v = template.clone();
                    v["visual_id"] = json!(format!("v{n}"));
                    v["bindings"] = json!(
                        (0..if fields == 2 { 2 } else { 8 })
                            .map(|b| {
                                let metric = mode == "metrics" || (mode == "mixed" && b % 2 == 1);
                                let name = if metric {
                                    format!("m{}", metrics - 1 - b % metrics)
                                } else {
                                    format!("sales.f{}", fields - 1 - b % fields)
                                };
                                binding(&format!("b{b}"), &name, "value", None)
                            })
                            .collect::<Vec<_>>()
                    );
                    v
                })
                .collect::<Vec<_>>()
        );
        let presentation = (visuals != 0).then_some(&p);
        let mut plan = compile(&m, presentation, None, "unknown").unwrap();
        assert!(plan["body"]["metadata"]["diagnostics"].is_null());
        if visuals != 0 {
            assert!(
                plan["body"]["visuals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| !v["query"].is_null())
            );
        }
        plan.sort_all_objects();
        let bytes = serde_json::to_vec(&plan).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            std::hint::black_box(compile(&m, presentation, None, "unknown").unwrap());
        }
        eprintln!(
            "lookup-bench {label} iterations={iterations} ns_per_compile={} bytes={} sha256={:x}",
            start.elapsed().as_nanos() / iterations,
            bytes.len(),
            Sha256::digest(&bytes)
        );
    }
}

#[test]
fn lookup_preserves_alias_collisions_and_metric_parameter_precedence() {
    let mut m = model();
    m["entities"] = json!([
        {"name":"a","fields":[{"name":"b"},{"name":"a.b"},{"name":"duplicate"},{"name":"duplicate"}]},
        {"name":"a.b","fields":[{"name":"c"}]},
        {"name":"a","fields":[{"name":"b.c"}]}
    ]);
    for name in [
        "b",
        "a.a.b",
        "a.b.c",
        "a.b",
        "duplicate",
        "a.duplicate",
        "missing",
    ] {
        let p = presentation(json!([binding("b", name, "value", None)]));
        let plan = compile(&m, Some(&p), None, "unknown").unwrap();
        if matches!(name, "b" | "a.a.b") {
            let field = if name == "b" { "b" } else { "a.b" };
            assert_eq!(
                resolve_entity_field(&m, name).unwrap(),
                ("a".into(), field.into())
            );
            if name == "b" {
                assert_eq!(
                    plan["body"]["metadata"]["diagnostics"][0]["reason"],
                    "Executable query unavailable: field 'a.b' is missing or ambiguous"
                );
                assert!(plan["body"]["visuals"][0]["query"].is_null());
            } else {
                assert_eq!(
                    plan["body"]["visuals"][0]["query"]["select"][0]["expression"]["name"],
                    field
                );
            }
        } else {
            assert!(resolve_entity_field(&m, name).is_err());
            assert!(plan["body"]["visuals"][0]["query"].is_null());
            assert_eq!(
                plan["body"]["metadata"]["diagnostics"][0]["reason"],
                format!("Executable query unavailable: field '{name}' is missing or ambiguous")
            );
        }
    }

    let mut m = model();
    let first = m["metrics"][0].clone();
    m["metrics"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"total","expression":{"kind":"measure_ref","name":"total"}}));
    m["parameters"]
        .as_array_mut()
        .unwrap()
        .extend([json!({"name":"total"}), json!({"name":"region"})]);
    let p = presentation(json!([
        binding("m", "total", "value", None),
        binding("p", "region", "row", None)
    ]));
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    let visual = &plan["body"]["visuals"][0];
    assert_eq!(visual["data_roles"]["value"], "measure:total");
    assert_eq!(visual["data_roles"]["row"], "parameter:region");
    assert_eq!(visual["query"]["select"].as_array().unwrap().len(), 1);
    assert_eq!(
        visual["query"]["select"][0]["expression"]["kind"],
        "measure_ref"
    );
    m["metrics"][0] = m["metrics"][1].clone();
    m["metrics"][1] = first;
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    assert_eq!(
        plan["body"]["metadata"]["diagnostics"][0]["reason"],
        "Executable query unavailable: cyclic metric dependency"
    );
}

#[test]
fn lookup_keeps_first_entity_expression_lookup_and_error_order() {
    let mut m = model();
    m["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"sales","fields":[{"name":"late","expression":{"kind":"agg"}}]}));
    let p = presentation(json!([
        binding("r", "region", "row", None),
        binding("l", "late", "value", None)
    ]));
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    let query = &plan["body"]["visuals"][0]["query"];
    let expected: Vec<_> = query["select"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["expression"].clone())
        .collect();
    assert_eq!(query["group_by"], json!(expected));
    assert!(!plan["body"]["visuals"][0]["query"].is_null());
    let p = presentation(json!([
        binding("a", "missing_first", "value", None),
        binding("b", "missing_second", "row", None)
    ]));
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    assert_eq!(
        plan["body"]["metadata"]["diagnostics"][0]["reason"],
        "Executable query unavailable: field 'missing_first' is missing or ambiguous"
    );
}

#[test]
fn lookup_preserves_long_dotted_entity_names() {
    let entity = ".".repeat(16_384);
    let mut m = model();
    m["entities"] = json!([{"name": entity, "fields": [{"name": "f"}]}]);
    m["metrics"] = json!([]);
    let p = presentation(json!([binding("b", &format!("{entity}.f"), "value", None)]));
    let plan = compile(&m, Some(&p), None, "unknown").unwrap();
    assert_eq!(
        plan["body"]["visuals"][0]["query"]["from_datasource"],
        entity
    );
    assert_eq!(
        plan["body"]["visuals"][0]["query"]["select"][0]["expression"]["name"],
        "f"
    );
    let empty = json!({"pages": []});
    m["entities"][0]["fields"] = json!(
        (0..4000)
            .map(|n| json!({"name": format!("f{n}")}))
            .collect::<Vec<_>>()
    );
    let plan = compile(&m, Some(&empty), None, "unknown").unwrap();
    assert_eq!(plan["body"]["visuals"], json!([]));
}

#[test]
fn compiler_input_budget_includes_exact_depth_and_visit_boundaries() {
    for (nodes, admitted) in [(9_999_998, true), (9_999_999, false)] {
        assert_eq!(
            compile(
                &json!({"unused":vec![Value::Null; nodes]}),
                None,
                None,
                "unknown"
            )
            .is_ok(),
            admitted
        );
    }
    for (depth, admitted) in [(63, true), (64, false)] {
        let mut nested = Value::Null;
        for _ in 0..depth {
            nested = json!([nested]);
        }
        assert_eq!(
            compile(&json!({"unused":nested}), None, None, "unknown").is_ok(),
            admitted
        );
    }
}

fn pbir_projection(kind: &str, entity: &str, name: &str) -> Value {
    let field = if kind == "Measure" {
        json!({"Measure": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}})
    } else {
        json!({"Column": {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}})
    };
    json!({"field": field, "queryRef": "presentation.alias", "nativeQueryRef": "caption"})
}

fn pbir_imported_ast(visual_type: &str, query_state: Value) -> Value {
    json!({
        "origin_kind":"power_bi", "schema_version":"2.0.0",
        "root":{"name":"demo","children":[
            {"origin_tag":"semantic_model","children":[
                {"origin_tag":"table","name":"Sales","children":[
                    {"origin_tag":"column","name":"Region","attributes":{}},
                    {"origin_tag":"column","name":"Units","attributes":{}},
                    {"origin_tag":"column","name":"Amount","attributes":{"summarize_by":"sum"}},
                    {"origin_tag":"measure","name":"Total","attributes":{"expression":"SUM(Sales[Amount])"}},
                    {"origin_tag":"measure","name":"UnitsTotal","attributes":{"expression":"SUM(Sales[Units])"}}
                ]}
            ]},
            {"origin_tag":"report","children":[{"kind":"page","attributes":{"page_id":"p1"},
                "children":[{"kind":"visual","name":visual_type,
                    "attributes":{"visual_id":"v1","visual_type":visual_type},
                    "raw_payload":{
                        "position":{"x":1.0,"y":2.0,"width":100.0,"height":50.0,"z":0},
                        "visual":{"visualType":visual_type,"query":{"queryState":query_state}}
                    }}]}
            ]}
        ]}
    })
}

fn pbir_sort(kind: &str, entity: &str, name: &str, direction: &str) -> Value {
    json!({"field":pbir_projection(kind, entity, name)["field"],"direction":direction})
}

#[test]
fn canonical_projection_config_preserves_queries_and_rejects_disagreement() {
    let ast = pbir_imported_ast(
        "columnChart",
        json!({
            "Category":{"projections":[pbir_projection("Column", "Sales", "Region")]},
            "Y":{"projections":[pbir_projection("Measure", "Sales", "Total")]}
        }),
    );
    let expected = pbir_importer::compiler::compile_imported(&ast).unwrap();
    let mut canonical = ast.clone();
    let raw = &mut canonical["root"]["children"][1]["children"][0]["children"][0]["raw_payload"];
    raw["config"] = json!({"singleVisual":{
        "visualType":"columnChart", "projections":{
            "Category":[{"queryRef":"'Sales'[Region]"}],
            "Y":[{"queryRef":"'Sales'[Total]"}]
        }
    }});
    assert_eq!(
        pbir_importer::compiler::compile_imported(&canonical).unwrap(),
        expected
    );
    for malformed in [
        Value::Null,
        json!("legacy"),
        json!({}),
        json!({"singleVisual":{"visualType":"columnChart","projections":{
            "Category":[{"queryRef":"'Other'[Region]"}],
            "Y":[{"queryRef":"'Sales'[Total]"}]
        }}}),
    ] {
        let mut changed = canonical.clone();
        changed["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["config"] =
            malformed;
        assert!(pbir_importer::compiler::compile_imported(&changed).is_err());
    }
    canonical["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]["query"]
        ["queryState"] = json!({});
    assert!(pbir_importer::compiler::compile_imported(&canonical).is_err());
}

#[test]
fn explicit_sort_source_and_neutral_priority_execute_independent_expected_rows() {
    let m = json!({"schema_version":"2.0.0","name":"sort-demo",
        "entities":[{"name":"Sales","fields":[
            {"name":"Region","data_type":"string"},
            {"name":"OrderDate","data_type":"datetime"},
            {"name":"Units","data_type":"integer"},
            {"name":"Amount","data_type":"decimal"}]}],
        "metrics":[{"name":"Total","data_type":"decimal","expression":{
            "kind":"agg","name":"sum","children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]}}]});
    let state = json!({
        "Category":{"projections":[pbir_projection("Column","Sales","Region")]},
        "Y":{"projections":[pbir_projection("Measure","Sales","Total")]},
        "Tooltips":{"projections":[pbir_projection("Column","Sales","OrderDate")]},
        "Size":{"projections":[pbir_projection("Column","Sales","Units")]}
    });
    let original_bindings = [
        binding("r", "Region", "y_axis", None),
        binding("t", "Total", "x_axis", None),
        binding("d", "OrderDate", "tooltip", None),
        binding("u", "Units", "size", None),
    ];
    let golden_plans = golden::load("sort_priority");
    let columns = json!(["Region", "OrderDate", "Units", "Amount"]);
    let dataset = json!([
        [{"type":"string","value":"West"}, {"type":"datetime","value":"2026-01-02T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"2"}],
        [{"type":"string","value":"East"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"10"}, {"type":"decimal","value":"10"}],
        [{"type":"string","value":"North"}, {"type":"datetime","value":"2026-01-02T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"10"}],
        [{"type":"string","value":"South"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"10"}],
        [{"type":"string","value":"Central"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"2"}],
        [{"type":"string","value":"Tie"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"10"}],
        [{"type":"string","value":"East"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"10"}, {"type":"decimal","value":"1"}],
        [{"type":"string","value":"Precision"}, {"type":"datetime","value":"2026-01-01T00:00:00"}, {"type":"int","value":"2"}, {"type":"decimal","value":"10.0000000000000000001"}]
    ]);
    let mut executed = 0usize;
    for (case_index, (keys, expected)) in [
        (
            vec![(1, "desc"), (2, "asc"), (0, "desc")],
            vec![
                "East",
                "Precision",
                "Tie",
                "South",
                "North",
                "Central",
                "West",
            ],
        ),
        (
            vec![(2, "desc"), (3, "asc")],
            vec![
                "West",
                "North",
                "South",
                "Central",
                "Tie",
                "Precision",
                "East",
            ],
        ),
        (
            vec![(3, "asc"), (1, "desc")],
            vec![
                "Precision",
                "North",
                "South",
                "Tie",
                "West",
                "Central",
                "East",
            ],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut ast = pbir_imported_ast("clusteredBarChart", state.clone());
        ast["root"]["children"][0]["children"][0]["children"]
            .as_array_mut()
            .unwrap()
            .push(json!({"origin_tag":"column","name":"OrderDate","attributes":{}}));
        let sort: Vec<_> = keys
            .iter()
            .map(|(index, direction)| {
                let b = &original_bindings[*index];
                pbir_sort(
                    if *index == 1 { "Measure" } else { "Column" },
                    "Sales",
                    b["field_name"].as_str().unwrap(),
                    if *direction == "asc" {
                        "Ascending"
                    } else {
                        "Descending"
                    },
                )
            })
            .collect();
        ast["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]["query"]
            ["sortDefinition"] = json!({"sort":sort});
        let source = pbir_importer::compiler::compile_imported(&ast).unwrap();
        let mut bindings = Vec::new();
        for (index, direction) in &keys {
            let mut b = original_bindings[*index].clone();
            b["sort_order"] = json!(direction);
            bindings.push(b);
        }
        bindings.extend(
            original_bindings
                .iter()
                .enumerate()
                .filter(|(index, _)| !keys.iter().any(|(sorted, _)| sorted == index))
                .map(|(_, b)| b.clone()),
        );
        let p = presentation(json!(bindings));
        let neutral = compile(&m, Some(&p), None, "power_bi").unwrap();
        assert_eq!(neutral, golden_plans[case_index]);
        let source_query = &source["body"]["visuals"][0]["query"];
        assert!(!source_query.is_null(), "{source}");
        assert_eq!(source_query, &neutral["body"]["visuals"][0]["query"]);
        for (priority, (index, direction)) in keys.iter().enumerate() {
            assert_eq!(source_query["sort_by"][priority]["direction"], *direction);
            assert_eq!(
                source_query["sort_by"][priority]["expression"],
                source_query["select"][priority]["expression"]
            );
            assert_eq!(
                source_query["select"][priority]["alias"],
                original_bindings[*index]["field_name"]
            );
        }
        for body in [&source["body"], &neutral["body"]] {
            let rows =
                runtime::execute(&m, &body["visuals"][0]["query"], &columns, &dataset).unwrap();
            let rows = rows.as_array().unwrap();
            let regions: Vec<&str> = rows
                .iter()
                .map(|row| row["Region"].as_str().unwrap())
                .collect();
            assert_eq!(regions, expected, "{rows:?}");
            let east = rows.iter().find(|row| row["Region"] == "East").unwrap();
            assert_eq!(east["Total"], "11");
            let precision = rows
                .iter()
                .find(|row| row["Region"] == "Precision")
                .unwrap();
            assert_eq!(precision["Total"], "10.0000000000000000001");
            assert!(
                rows.iter()
                    .all(|row| row["OrderDate"]["type"] == "datetime")
            );
            executed += 1;
        }
    }
    assert_eq!(executed, 6);
}

#[test]
fn explicit_sort_invalid_keys_block_the_whole_query() {
    let state = json!({
        "Category":{"projections":[pbir_projection("Column","Sales","Region")]},
        "Y":{"projections":[pbir_projection("Measure","Sales","Total")]}
    });
    let ast = pbir_imported_ast("clusteredBarChart", state);
    let baseline = pbir_importer::compiler::compile_imported(&ast).unwrap();
    let mut empty = ast.clone();
    empty["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]["query"]
        ["sortDefinition"] = json!({"sort":[]});
    assert_eq!(
        pbir_importer::compiler::compile_imported(&empty).unwrap(),
        baseline
    );
    let valid = pbir_sort("Measure", "Sales", "Total", "Descending");
    let mut unsupported = pbir_sort("Column", "Sales", "Region", "Ascending");
    unsupported["field"] = json!({"Aggregation":{"Function":0,"Expression":pbir_projection("Column","Sales","Units")["field"]}});
    let mut redirected = pbir_sort("Measure", "Sales", "UnitsTotal", "Ascending");
    redirected["queryRef"] = json!("Total");
    redirected["nativeQueryRef"] = json!("Total");
    let mut mixed = valid.clone();
    mixed["field"]["Column"] =
        pbir_projection("Column", "Sales", "Region")["field"]["Column"].clone();
    for invalid in [
        Value::Null,
        json!({}),
        json!({"field":valid["field"]}),
        json!({"field":valid["field"],"direction":true}),
        pbir_sort("Measure", "Sales", "Total", "desc"),
        pbir_sort("Measure", "Other", "Total", "Ascending"),
        pbir_sort("Column", "Sales", "Total", "Ascending"),
        pbir_sort("Measure", "Sales", "Missing", "Ascending"),
        pbir_sort("Column", "Sales", "Units", "Ascending"),
        pbir_sort("Column", "Sales", "caption", "Ascending"),
        valid.clone(),
        unsupported,
        redirected,
        mixed,
    ] {
        let mut invalid_ast = ast.clone();
        invalid_ast["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]
            ["query"]["sortDefinition"] = json!({"sort":[valid,invalid]});
        let error = pbir_importer::compiler::compile_imported(&invalid_ast).unwrap_err();
        assert!(error.to_string().contains("sort"), "{invalid}: {error}");
    }
    for malformed in [
        json!([]),
        json!({}),
        json!({"sort":null}),
        json!({"sort":{}}),
    ] {
        let mut invalid_ast = ast.clone();
        invalid_ast["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]
            ["query"]["sortDefinition"] = malformed;
        assert!(pbir_importer::compiler::compile_imported(&invalid_ast).is_err());
    }
    let mut unbound = pbir_imported_ast("card", json!({}));
    unbound["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]["query"]
        ["sortDefinition"] = json!({"sort":[valid]});
    assert!(pbir_importer::compiler::compile_imported(&unbound).is_err());
    for collision in [
        json!({"origin_tag":"column","name":"Region","attributes":{}}),
        json!({"origin_tag":"measure","name":"Total","attributes":{"expression":"SUM(Sales[Units])"}}),
        json!({"origin_tag":"measure","name":"Region","attributes":{"expression":"SUM(Sales[Units])"}}),
    ] {
        let mut ambiguous = empty.clone();
        ambiguous["root"]["children"][0]["children"][0]["children"]
            .as_array_mut()
            .unwrap()
            .push(collision);
        ambiguous["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]["query"]
            ["sortDefinition"] = json!({"sort":[valid]});
        assert!(pbir_importer::compiler::compile_imported(&ambiguous).is_err());
    }

    let mut first = binding("t", "total", "value", None);
    first["sort_order"] = json!("desc");
    let mut invalid_bindings = Vec::new();
    for direction in [
        json!(""),
        json!("Ascending"),
        json!(true),
        json!(1),
        json!({}),
    ] {
        let mut b = binding("r", "region", "x_axis", None);
        b["sort_order"] = direction;
        invalid_bindings.push(json!([first, b]));
    }
    for (name, role) in [
        ("missing", "x_axis"),
        ("threshold", "value"),
        ("region", "unsupported"),
        ("total", "tooltip"),
    ] {
        let mut b = binding("invalid", name, role, None);
        b["sort_order"] = json!("asc");
        invalid_bindings.push(json!([first, b]));
    }
    let mut region = binding("r", "region", "x_axis", None);
    region["sort_order"] = json!("asc");
    let mut qualified = binding("q", "sales.region", "tooltip", None);
    qualified["sort_order"] = json!("desc");
    invalid_bindings.push(json!([first, region, qualified]));
    let mut aggregate = binding("sum", "sales.amount", "value", Some("sum"));
    aggregate["sort_order"] = json!("asc");
    invalid_bindings.push(json!([
        aggregate,
        binding("avg", "sales.amount", "tooltip", Some("avg"))
    ]));
    for bindings in invalid_bindings {
        let plan = compile(
            &model(),
            Some(&presentation(bindings.clone())),
            None,
            "power_bi",
        )
        .unwrap();
        assert!(
            plan["body"]["visuals"][0]["query"].is_null(),
            "{bindings}: {plan}"
        );
        assert!(!plan["body"]["metadata"]["diagnostics"][0]["reason"].is_null());
    }
}

#[test]
fn explicit_sort_neutral_aggregate_keeps_the_resolved_alias() {
    let mut sorted = binding("sum", "sales.amount", "value", Some("sum"));
    sorted["sort_order"] = json!("desc");
    let p = presentation(json!([binding("raw", "sales.amount", "row", None), sorted]));
    let plan = compile(&model(), Some(&p), None, "power_bi").unwrap();
    let query = &plan["body"]["visuals"][0]["query"];
    assert_eq!(query["select"][1]["alias"], "sales.amount__sum");
    assert_eq!(
        query["sort_by"][0]["expression"],
        query["select"][1]["expression"]
    );
    let columns = json!(["amount"]);
    let dataset = json!([
        [{"type":"decimal","value":"2"}],
        [{"type":"decimal","value":"10"}],
        [{"type":"decimal","value":"2"}]
    ]);
    let rows = runtime::execute(&model(), query, &columns, &dataset).unwrap();
    let actual: Vec<Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!([row["sales.amount"], row["sales.amount__sum"]]))
        .collect();
    assert_eq!(Value::Array(actual), json!([["10", "10"], ["2", "4"]]));
}

#[test]
fn pbir_review_identity_collisions_fail_closed() {
    let state = json!({
        "Category": {"projections": [pbir_projection("Column", "Sales", "Region")]},
        "Y": {"projections": [pbir_projection("Measure", "Sales", "Total")]},
    });
    for attributes in [json!({"kind":"parameter"}), json!({})] {
        let mut ast = pbir_imported_ast("columnChart", state.clone());
        ast["root"]["children"][0]["children"]
            .as_array_mut()
            .unwrap()
            .push(json!({"origin_tag":"expression", "name":"Region", "attributes":attributes}));
        assert!(pbir_importer::compiler::compile_imported(&ast).is_err());
    }
    let mut ast = pbir_imported_ast(
        "card",
        json!({
            "Values": {"projections": [pbir_projection("Measure", "Sales", "Total")]},
        }),
    );
    ast["root"]["children"][0]["children"]
        .as_array_mut()
        .unwrap()
        .insert(
            0,
            json!({"origin_tag":"table", "name":"AOther", "children":[
                {"origin_tag":"column", "name":"Total", "attributes":{"summarize_by":"sum"}}
            ]}),
        );
    assert!(pbir_importer::compiler::compile_imported(&ast).is_err());
}

#[test]
fn pbir_column_only_visuals_group_selected_columns() {
    for visual_type in ["tableEx", "clusteredBarChart"] {
        let plan = pbir_importer::compiler::compile_imported(&pbir_imported_ast(
            visual_type,
            json!({
                "Values": {"projections": [pbir_projection("Column", "Sales", "Region")]},
            }),
        ))
        .unwrap();
        let query = &plan["body"]["visuals"][0]["query"];
        assert_eq!(query["group_by"], json!([query["select"][0]["expression"]]));
        assert!(query["limit"].is_null());
    }
}

#[test]
fn pbir_review_filter_contract_covers_source_nodes_and_payloads() {
    let state = json!({"Values": {"projections": [pbir_projection("Measure", "Sales", "Total")]}});
    for level in 0..3 {
        for filters in [json!([{"condition":"restricted"}]), json!({}), Value::Null] {
            for config in [false, true] {
                let mut ast = pbir_imported_ast("card", state.clone());
                let mut node = &mut ast["root"]["children"][1];
                for _ in 0..level {
                    node = &mut node["children"][0];
                }
                if config {
                    node["raw_payload"]["filterConfig"] = json!({"filters":filters});
                } else {
                    node["raw_payload"]["filters"] = filters.clone();
                }
                assert!(
                    pbir_importer::compiler::compile_imported(&ast).is_err(),
                    "level={level}"
                );
            }
        }
        let mut ast = pbir_imported_ast("card", state.clone());
        let mut node = &mut ast["root"]["children"][1];
        for _ in 0..level {
            node = &mut node["children"][0];
        }
        node["raw_payload"]["filters"] = json!([]);
        node["raw_payload"]["filterConfig"] = json!({"filters":[]});
        assert!(pbir_importer::compiler::compile_imported(&ast).is_ok());
        node = &mut ast["root"]["children"][1];
        for _ in 0..level {
            node = &mut node["children"][0];
        }
        if node["children"].is_null() {
            node["children"] = json!([]);
        }
        node["children"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"filter"}));
        assert!(pbir_importer::compiler::compile_imported(&ast).is_err());
    }
}

#[test]
fn empty_or_missing_pbir_querystate_has_no_query() {
    let plan =
        pbir_importer::compiler::compile_imported(&pbir_imported_ast("card", json!({}))).unwrap();
    assert!(plan["body"]["visuals"][0]["query"].is_null());
    let mut absent = pbir_imported_ast("card", json!({}));
    absent["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["visual"]
        .as_object_mut()
        .unwrap()
        .remove("query");
    let plan = pbir_importer::compiler::compile_imported(&absent).unwrap();
    assert!(plan["body"]["visuals"][0]["query"].is_null());
}

#[test]
fn pbir_querystate_unsupported_shapes_fail_closed() {
    let region = pbir_projection("Column", "Sales", "Region");
    let column = |name: &str| json!({"field": {"Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": name}}});
    for (state, reason) in [
        (
            json!([{"projections": []}]),
            "PBIR queryState must be an object",
        ),
        (json!("Sales.Region"), "PBIR queryState must be an object"),
        (
            json!({"Category": {}}),
            "Unsupported PBIR projection bucket",
        ),
        (
            json!({"Category": []}),
            "Unsupported PBIR projection bucket",
        ),
        (
            json!({"Category": {"projections": {}}}),
            "Unsupported PBIR projection bucket",
        ),
        (
            json!({"Category": {"projections": ["x"]}}),
            "Unsupported PBIR projection field",
        ),
        (
            json!({"Category": {"projections": [{}]}}),
            "Unsupported PBIR projection field",
        ),
        (
            json!({"Category": {"projections": [{"field": {}}]}}),
            "Unsupported PBIR projection field",
        ),
        (
            json!({"Category": {"projections": [{"field": {
                "Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Region"},
                "Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Total"},
            }}]}}),
            "Unsupported PBIR projection field",
        ),
        (
            json!({"Y": {"projections": [{"field": {
                "Aggregation": {"Expression": {"Column": {"Property": "Amount"}}, "Function": 0}
            }, "queryRef": "Sum(Sales.Amount)", "nativeQueryRef": "Amount"}]}}),
            "Unsupported PBIR projection expression; requires Column or Measure",
        ),
        (
            json!({"Category": {"projections": [{"field": {"Column": {"Property": "Region"}}}]}}),
            "Unsupported PBIR projection identity",
        ),
        (
            json!({"Category": {"projections": [{"field": {"Column": {
                "Expression": {"SourceRef": {}}, "Property": "Region"}}}]}}),
            "Unsupported PBIR projection identity",
        ),
        (
            json!({"Category": {"projections": [{"field": {"Column": {
                "Expression": {"SourceRef": {"Entity": ""}}, "Property": "Region"}}}]}}),
            "Unsupported PBIR projection identity",
        ),
        (
            json!({"Category": {"projections": [{"field": {"Column": {
                "Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": ""}}}]}}),
            "Unsupported PBIR projection identity",
        ),
        (
            json!({"Gradient": {"projections": [region.clone()]}}),
            "unsupported PBIR projection role",
        ),
        (
            json!({"Category": {"projections": [column("Amount")]}}),
            "ambiguous or implicit measure column",
        ),
        (
            json!({"Values": {"projections": [pbir_projection("Measure", "Sales", "Missing")]}}),
            "missing or ambiguous measure",
        ),
        (
            json!({"Values": {"projections": [pbir_projection("Measure", "Other", "Total")]}}),
            "missing or ambiguous measure",
        ),
        (
            json!({"Y": {"projections": [
                pbir_projection("Measure", "Sales", "Total"),
                pbir_projection("Measure", "Sales", "UnitsTotal"),
            ]}}),
            "repeated PBIR projection channel",
        ),
    ] {
        let error = pbir_importer::compiler::compile_imported(&pbir_imported_ast(
            "clusteredBarChart",
            state.clone(),
        ))
        .unwrap_err();
        assert!(error.to_string().contains(reason), "{error} for {state}");
    }
    let mut ambiguous = pbir_imported_ast(
        "clusteredBarChart",
        json!({"Category": {"projections": [region.clone()]}, "Y": {"projections": [pbir_projection("Measure", "Sales", "Total")]}}),
    );
    ambiguous["root"]["children"][0]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!(
            {"origin_tag": "table", "name": "Targets",
             "children": [{"origin_tag": "column", "name": "Region", "attributes": {}}]}
        ));
    let plan = pbir_importer::compiler::compile_imported(&ambiguous).unwrap();
    assert_eq!(
        plan["body"]["visuals"][0]["data_roles"]["y_axis"],
        "field:Sales.Region"
    );
    assert_eq!(
        plan["body"]["visuals"][0]["query"]["select"][0]["expression"]["entity"],
        "Sales"
    );
    let mut shadowed = pbir_imported_ast(
        "clusteredBarChart",
        json!({"Category": {"projections": [region]}}),
    );
    shadowed["root"]["children"][0]["children"][0]["children"].as_array_mut().unwrap().push(json!(
        {"origin_tag": "measure", "name": "Region", "attributes": {"expression": "SUM(Sales[Amount])"}}
    ));
    let error = pbir_importer::compiler::compile_imported(&shadowed).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("ambiguous or implicit measure column"),
        "{error}"
    );
    let mut legacy = pbir_imported_ast("card", json!({}));
    legacy["root"]["children"][1]["children"][0]["children"][0]["raw_payload"]["config"] =
        json!({"singleVisual": {}});
    let error = pbir_importer::compiler::compile_imported(&legacy).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("outside the experimental bridge"),
        "{error}"
    );
}

fn write_pbir_fixture(root: &Path) {
    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let visual_json = |visual_type: &str, state: Value| {
        json!({
            "name": "v",
            "position": {"x": 20, "y": 20, "width": 600, "height": 400, "z": 0},
            "visual": {"visualType": visual_type, "query": {"queryState": state}},
            "filters": []
        })
        .to_string()
    };
    let col = |name: &str| {
        json!({"field": {"Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": name}},
               "queryRef": format!("presentation.alias.{name}"), "nativeQueryRef": name, "active": true})
    };
    let measure = |name: &str| {
        json!({"field": {"Measure": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": name}},
               "queryRef": format!("caption.{name}"), "nativeQueryRef": name})
    };
    write(
        &root.join("GlmBindings.pbip"),
        r#"{"artifactType": "PBIP", "version": "1.0"}"#,
    );
    write(
        &root.join("GlmBindings.Report/definition/report.json"),
        r#"{"themeCollection": {"baseTheme": {"name": "CY24SU10"}}}"#,
    );
    write(
        &root.join("GlmBindings.Report/definition/pages/pages.json"),
        r#"{"pageOrder": ["p1"]}"#,
    );
    write(
        &root.join("GlmBindings.Report/definition/pages/p1/page.json"),
        r#"{"displayName": "Overview", "width": 1280, "height": 720}"#,
    );
    write(
        &root.join("GlmBindings.SemanticModel/definition/tables/Sales.tmdl"),
        concat!(
            "table Sales\n",
            "\tlineageTag: 11111111-0000-0000-0000-000000000001\n",
            "\n",
            "\tcolumn Amount\n",
            "\t\tdataType: double\n",
            "\t\tsummarizeBy: sum\n",
            "\t\tsourceColumn: Amount\n",
            "\tcolumn Region\n",
            "\t\tdataType: string\n",
            "\t\tsourceColumn: Region\n",
            "\tcolumn Units\n",
            "\t\tdataType: int64\n",
            "\t\tsourceColumn: Units\n",
            "\tcolumn OrderDate\n",
            "\t\tdataType: dateTime\n",
            "\t\tsourceColumn: OrderDate\n",
            "\n",
            "\tmeasure TotalAmount = SUM(Sales[Amount])\n",
            "\t\tformatString: #,##0.00\n",
            "\tmeasure TotalUnits = SUM(Sales[Units])\n",
            "\t\tformatString: #,##0\n",
        ),
    );
    let visuals = root.join("GlmBindings.Report/definition/pages/p1/visuals");
    write(
        &visuals.join("v10/visual.json"),
        &visual_json(
            "clusteredBarChart",
            json!({"Category": {"projections": [col("Region")]},
                   "Y": {"projections": [measure("TotalAmount")]}}),
        ),
    );
    write(
        &visuals.join("v20/visual.json"),
        &visual_json(
            "card",
            json!({"Values": {"projections": [measure("TotalAmount")]}}),
        ),
    );
    write(
        &visuals.join("v30/visual.json"),
        &visual_json(
            "tableEx",
            json!({"Rows": {"projections": [col("Region")]},
                   "Values": {"projections": [measure("TotalAmount")]}}),
        ),
    );
    write(
        &visuals.join("v40/visual.json"),
        &visual_json(
            "lineChart",
            json!({"Category": {"projections": [col("OrderDate")]},
                   "Y": {"projections": [measure("TotalUnits")]}}),
        ),
    );
    write(
        &visuals.join("v50/visual.json"),
        &visual_json(
            "columnChart",
            json!({"Y": {"projections": [measure("TotalAmount")]},
                   "Category": {"projections": [col("Region")]}}),
        ),
    );
    write(
        &visuals.join("v60/visual.json"),
        &visual_json(
            "clusteredBarChart",
            json!({"Category": {"projections": [col("Region"), col("Region")]},
                   "Y": {"projections": [measure("TotalAmount")]}}),
        ),
    );
}

#[test]
fn report_pages_follow_the_saved_page_order() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("GlmBindings");
    write_pbir_fixture(&root);
    let pages = root.join("GlmBindings.Report/definition/pages");
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let visual = std::fs::read_to_string(pages.join("p1/visuals/v20/visual.json")).unwrap();
    for id in ["a0", "z9"] {
        let page = json!({"displayName": id, "width": 1280, "height": 720});
        write(pages.join(id).join("page.json"), &page.to_string());
        write(pages.join(id).join("visuals/v20/visual.json"), &visual);
    }
    write(pages.join("pages.json"), r#"{"pageOrder": ["z9", "p1"]}"#);
    let plan = compiled_plan(&root, scratch.path());
    let mut order: Vec<_> = plan["body"]["visuals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|visual| visual["page"].as_str().unwrap())
        .collect();
    order.dedup();
    assert_eq!(order, ["z9", "p1", "a0"]);
}

#[test]
fn explicit_sort_compiled_plan_matches_golden_on_synthetic_source() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("GlmBindings");
    write_pbir_fixture(&root);
    for (visual, sort) in [
        (
            "v10",
            json!([
                pbir_sort("Measure", "Sales", "TotalAmount", "Descending"),
                pbir_sort("Column", "Sales", "Region", "Ascending"),
            ]),
        ),
        (
            "v40",
            json!([pbir_sort("Column", "Sales", "OrderDate", "Descending")]),
        ),
    ] {
        let path = root.join(format!(
            "GlmBindings.Report/definition/pages/p1/visuals/{visual}/visual.json"
        ));
        let mut payload: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        payload["visual"]["query"]["sortDefinition"] = json!({"sort":sort});
        std::fs::write(&path, serde_json::to_vec_pretty(&payload).unwrap()).unwrap();
    }
    let actual = compiled_plan(&root, scratch.path());
    assert_eq!(actual, golden::load("explicit_sort"));
}

#[test]
fn column_only_compiled_plan_matches_golden_on_synthetic_source() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("GlmBindings");
    write_pbir_fixture(&root);
    let column = json!({
        "field": {"Column": {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": "Region"}},
        "queryRef": "presentation.alias.Region", "nativeQueryRef": "Region", "active": true
    });
    for (visual, state) in [
        ("v20", json!({"Values": {"projections": [column, column]}})),
        ("v30", json!({"Rows": {"projections": [column]}})),
    ] {
        let path = root.join(format!(
            "GlmBindings.Report/definition/pages/p1/visuals/{visual}/visual.json"
        ));
        std::fs::write(
            &path,
            json!({
                "name": "v",
                "position": {"x": 20, "y": 20, "width": 600, "height": 400, "z": 0},
                "visual": {"visualType": "tableEx", "query": {"queryState": state}},
                "filters": []
            })
            .to_string(),
        )
        .unwrap();
    }
    let actual = compiled_plan(&root, scratch.path());
    assert_eq!(actual, golden::load("column_only"));
}

#[test]
fn pbir_querystate_fixture_imports_queries_and_runtime_match_golden() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("GlmBindings");
    write_pbir_fixture(&root);
    let mut actual = compiled_plan(&root, scratch.path());
    assert_eq!(actual["body"]["visuals"].as_array().unwrap().len(), 6);
    let fixture = golden::load("bindings");
    let mut expected = fixture["expected"].clone();
    actual.sort_all_objects();
    expected.sort_all_objects();
    assert_eq!(
        serde_json::to_string_pretty(&actual).unwrap(),
        serde_json::to_string_pretty(&expected).unwrap()
    );
    let columns = json!(["Region", "Amount", "Units", "OrderDate"]);
    let dataset = json!([
        [{"type":"string","value":"West"}, {"type":"decimal","value":"1.50"}, {"type":"int","value":"2"}, {"type":"datetime","value":"2026-01-01T09:00:00"}],
        [{"type":"string","value":"West"}, {"type":"decimal","value":"2.50"}, {"type":"int","value":"3"}, {"type":"datetime","value":"2026-01-02T09:00:00"}],
        [{"type":"string","value":"East"}, {"type":"decimal","value":"4.00"}, {"type":"int","value":"5"}, {"type":"datetime","value":"2026-01-01T09:00:00"}]
    ]);
    let actual_visuals = actual["body"]["visuals"].as_array().unwrap();
    let expected_visuals = expected["body"]["visuals"].as_array().unwrap();
    let mut executed = 0usize;
    for (expected_visual, actual_visual) in expected_visuals.iter().zip(actual_visuals) {
        let actual_rows = runtime::execute(
            &fixture["model"],
            &actual_visual["query"],
            &columns,
            &dataset,
        )
        .unwrap();
        let rows = actual_rows.as_array().unwrap();
        match expected_visual["name"].as_str().unwrap() {
            "p1::v20" => assert_eq!(actual_rows, json!([{"TotalAmount": "8.00"}])),
            "p1::v40" => {
                assert_eq!(rows.len(), 2);
                let day1 = rows
                    .iter()
                    .find(|row| row["OrderDate"]["value"] == "2026-01-01T09:00:00")
                    .unwrap();
                let day2 = rows
                    .iter()
                    .find(|row| row["OrderDate"]["value"] == "2026-01-02T09:00:00")
                    .unwrap();
                assert_eq!(day1["TotalUnits"], 7);
                assert_eq!(day2["TotalUnits"], 3);
            }
            _ => {
                assert_eq!(rows.len(), 2);
                let west = rows.iter().find(|row| row["Region"] == "West").unwrap();
                let east = rows.iter().find(|row| row["Region"] == "East").unwrap();
                assert_eq!(west["TotalAmount"], "4.00");
                assert_eq!(east["TotalAmount"], "4.00");
            }
        }
        executed += 1;
    }
    assert_eq!(executed, expected_visuals.len());
}
