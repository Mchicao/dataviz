use pbir_importer::compiler::{compile, resolve_entity_field};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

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
    assert_eq!(
        plan,
        python_json(
            r#"
import json, sys
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.semantic_ir import SemanticModel
from core.contracts.presentation_ir import PresentationIR
case = json.load(sys.stdin)
print(json.dumps(DataVIZRenderPlanCompiler(origin='power_bi').compile(
    SemanticModel.from_dict(case['model']), PresentationIR.from_dict(case['presentation']),
).to_dict()))
"#,
            &json!({"model":m,"presentation":p}),
        )
    );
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
    for (intent, expected) in [("kpi_card", Some("$#,##0.00")), ("bar", None)] {
        p["pages"][0]["visuals"][0]["intent"] = json!(intent);
        let plan = compile(&m, Some(&p), None, "power_bi").unwrap();
        assert_eq!(
            plan["body"]["visuals"][0]["format_string"].as_str(),
            expected
        );
        assert_eq!(
            plan,
            python_json(
                r#"
import json, sys
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.semantic_ir import SemanticModel
from core.contracts.presentation_ir import PresentationIR
case = json.load(sys.stdin)
print(json.dumps(DataVIZRenderPlanCompiler(origin='power_bi').compile(
    SemanticModel.from_dict(case['model']), PresentationIR.from_dict(case['presentation']),
).to_dict()))
"#,
                &json!({"model":m,"presentation":p}),
            )
        );
    }
}

#[test]
fn semantic_only_cards_preserve_metric_formats() {
    for format in ["$#,##0.00", "0.0%", ""] {
        let mut semantic = model();
        semantic["metrics"][0]["format_string"] = json!(format);
        let result = compile(&semantic, None, None, "power_bi").unwrap();
        assert_eq!(
            result["body"]["visuals"][0]["format_string"].as_str(),
            (!format.is_empty()).then_some(format)
        );
        assert_eq!(
            result,
            python_json(
                r#"
import json, sys
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.semantic_ir import SemanticModel
print(json.dumps(DataVIZRenderPlanCompiler(origin='power_bi').compile(SemanticModel.from_dict(json.load(sys.stdin))).to_dict()))
"#,
                &semantic
            )
        );
    }
}

#[test]
fn number_formats_imported_source_matches_durable_json_roundtrip() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../.cache/test_runs/pbir-number-formats-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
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
    let root = root.canonicalize().unwrap();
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
        let ast = pbir_importer::import_source_ast(&root, root.parent().unwrap()).unwrap();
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
        let snapshot = python_json(
            r#"
import json, sys
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.render_plan import DataVIZRenderPlanCompiler
from core.contracts.semantic_ir import SemanticModel
from core.contracts.presentation_ir import PresentationIR
from core.contracts.interaction_ir import InteractionIR
root = Path(json.load(sys.stdin))
c = compile_powerbi_render_plan(import_powerbi(root, workspace_root=root.parent))
m = SemanticModel.from_dict(json.loads(json.dumps(c.semantic_model.to_dict())))
p = PresentationIR.from_dict(json.loads(json.dumps(c.presentation_ir.to_dict())))
i = InteractionIR.from_dict(json.loads(json.dumps(c.interaction_ir.to_dict())))
card = next(v for page in p.pages for v in page.visuals if v.visual_id == 'p1::v20')
assert [(b.field_name, b.format_string) for b in card.bindings] == [
    ('TotalAmount', next(m.format_string or None for m in m.metrics if m.name == 'TotalAmount')),
    ('TotalUnits', '#,##0'),
]
expected = DataVIZRenderPlanCompiler(origin='power_bi').compile(m, p, i).to_dict()
direct = next(v for v in c.render_plan.body['visuals'] if v['name'] == 'p1::v20')
assert direct.get('format_string') == expected['body']['visuals'][1].get('format_string')
print(json.dumps({'model':m.to_dict(),'presentation':p.to_dict(),'interaction':i.to_dict(),'expected':expected}))
"#,
            &json!(root.to_string_lossy()),
        );
        assert_eq!(plan, snapshot["expected"], "source format {fmt}");
        let durable: Value =
            serde_json::from_str(&serde_json::to_string(&snapshot).unwrap()).unwrap();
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
    std::fs::remove_dir_all(&root).unwrap();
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
        (0..9)
            .map(
                |n| json!({"name":format!("diamond{n}"),"data_type":"decimal","expression":
                    if n == 8 { json!({"kind":"field_ref","name":"amount"}) }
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
    m["unused"] = json!(vec![Value::Null; 100_001]);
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
    let result = Command::new(env!("CARGO_BIN_EXE_parity"))
        .arg("--compiled-plan")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let current = python_json(
        r#"
import json
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler
ast=import_powerbi(Path('tests/fixtures/pbi_import/synthetic_sales/SyntheticSales.pbip'),workspace_root=Path('tests/fixtures/pbi_import'))
c=PowerBIRenderPlanCompiler().compile(ast)
plan=DataVIZRenderPlanCompiler(origin='power_bi').compile(c.semantic_model,c.presentation_ir,c.interaction_ir)
print(json.dumps(json.dumps(plan.to_dict(),indent=2,sort_keys=True,ensure_ascii=False)+'\n'))
"#,
        &Value::Null,
    );
    assert_eq!(result.stdout, current.as_str().unwrap().as_bytes());
    use sha2::{Digest, Sha256};
    eprintln!(
        "current Python/Rust compiled synthetic_sales bytes={} sha256={:x}",
        result.stdout.len(),
        Sha256::digest(&result.stdout)
    );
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
fn differential_queries_and_fallback_against_locked_python() {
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
    let python = r#"
import json, sys
from core.contracts.semantic_ir import SemanticModel
from core.contracts.presentation_ir import PresentationIR
from core.contracts.interaction_ir import InteractionIR
from core.compilers.render_plan import DataVIZRenderPlanCompiler
out=[]
for c in json.load(sys.stdin):
    m=SemanticModel.from_dict(c['model'])
    p=PresentationIR.from_dict(c['presentation']) if 'presentation' in c else None
    i=InteractionIR.from_dict(c['interaction']) if 'interaction' in c else None
    out.append(DataVIZRenderPlanCompiler(origin='power_bi').compile(m,p,i).to_dict())
print(json.dumps(out,indent=2,sort_keys=True,ensure_ascii=False))
"#;
    let mut child = Command::new("uv")
        .args(["run", "--frozen", "--no-sync", "python", "-c", python])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("UV_OFFLINE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&cases).unwrap())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let expected: Value = serde_json::from_slice(&result.stdout).unwrap();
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

fn python_json(script: &str, input: &Value) -> Value {
    let mut child = Command::new("uv")
        .args(["run", "--frozen", "--no-sync", "python", "-c", script])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("UV_OFFLINE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(input).unwrap())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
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
fn python_scope_whitespace_does_not_drop_predicates() {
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
fn current_python_semantic_filter_corpus_and_emitted_runtime_queries() {
    let fixtures = python_json(
        r#"
import contextlib, io, json, sys
import pytest
from core.compilers.render_plan import DataVIZRenderPlanCompiler
cases=[]
original=DataVIZRenderPlanCompiler.compile
def capture(self, model, presentation=None, interaction=None):
    result=original(self, model, presentation, interaction)
    cases.append({'model':model.to_dict(), 'presentation':presentation.to_dict(),
                  'interaction':interaction.to_dict() if interaction else None,
                  'expected':result.to_dict()})
    return result
DataVIZRenderPlanCompiler.compile=capture
with contextlib.redirect_stdout(io.StringIO()) as log:
    status=pytest.main(['-q','tests/compilers/test_render_plan_semantic_filters.py'])
assert status == 0, log.getvalue()
assert len(cases) >= 46, len(cases)
print(json.dumps(cases,ensure_ascii=False))
"#,
        &Value::Null,
    );
    let mut runtime_cases = Vec::new();
    for (index, c) in fixtures.as_array().unwrap().iter().enumerate() {
        let actual = compile(
            &c["model"],
            Some(&c["presentation"]),
            c.get("interaction").filter(|i| !i.is_null()),
            "unknown",
        )
        .unwrap();
        assert_eq!(actual, c["expected"], "canonical filter fixture {index}");
        runtime_cases.push(
            json!({"model":c["model"],"expected":c["expected"]["body"],"actual":actual["body"]}),
        );
    }
    let result = python_json(
        r#"
import importlib.util, json, sys
from core.compilers.render_plan import RenderPlan
from core.contracts.semantic_ir import SemanticModel
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.materializer import materialize_runtime_results, RuntimeMaterializationError
spec=importlib.util.spec_from_file_location('filter_fixtures','tests/compilers/test_render_plan_semantic_filters.py')
fixtures=importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)
executed=blocked=0
for case in json.load(sys.stdin):
    model=SemanticModel.from_dict(case['model'])
    expected=RenderPlan.from_dict(case['expected'])
    actual=RenderPlan.from_json(json.dumps(case['actual']))
    executor=QueryExecutor(model)
    for e,a in zip(expected.visuals, actual.visuals, strict=True):
        if e.query is None:
            assert a.query is None
            blocked+=1
            continue
        assert executor.execute(a.query,fixtures._dataset()).rows == executor.execute(e.query,fixtures._dataset()).rows
        for ep,ap in zip(e.query.filters,a.query.filters,strict=True):
            assert [type(v) for v in ap.values] == [type(v) for v in ep.values]
        executed+=1
    if any(v.query is None for v in actual.visuals):
        try:
            materialize_runtime_results(actual,model,{'orders':fixtures._dataset()})
        except RuntimeMaterializationError:
            pass
        else:
            raise AssertionError('blocked Rust plan unexpectedly materialized')
assert executed > 0 and blocked > 0
print(json.dumps({'executed':executed,'blocked':blocked}))
"#,
        &json!(runtime_cases),
    );
    eprintln!(
        "canonical fixtures={}, runtime={result}",
        fixtures.as_array().unwrap().len()
    );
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
    for (nodes, admitted) in [(99_998, true), (99_999, false)] {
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
    let mut runtime = Vec::new();
    for (keys, expected) in [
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
    ] {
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
        runtime.push(json!({"model":m,"presentation":p,"source":source["body"],"neutral":neutral,"expected":expected}));
    }
    let result = python_json(
        r#"
import json, sys
from datetime import datetime
from decimal import Decimal
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel
from core.contracts.dataset import Dataset
from apps.dataviz_service.runtime.executor import QueryExecutor
records = [
    ('West', 2, 2, '2'), ('East', 1, 10, '10'),
    ('North', 2, 2, '10'), ('South', 1, 2, '10'),
    ('Central', 1, 2, '2'), ('Tie', 1, 2, '10'),
    ('East', 1, 10, '1'), ('Precision', 1, 2, '10.0000000000000000001'),
]
dataset = Dataset.from_records('Sales', [
    {'Region': region, 'OrderDate': datetime(2026, 1, day), 'Units': units, 'Amount': Decimal(amount)}
    for region, day, units, amount in records
])
executed = 0
for case in json.load(sys.stdin):
    model = SemanticModel.from_dict(case['model'])
    canonical = DataVIZRenderPlanCompiler(origin='power_bi').compile(model, PresentationIR.from_dict(case['presentation'])).to_dict()
    assert json.loads(json.dumps(canonical)) == case['neutral']
    executor = QueryExecutor(model)
    for body in (case['source'], case['neutral']['body']):
        query = RenderPlan.from_dict(body).visuals[0].query
        rows = executor.execute(query, dataset).rows
        assert [row['Region'] for row in rows] == case['expected'], rows
        by_region = {row['Region']: row for row in rows}
        assert by_region['East']['Total'] == Decimal('11')
        assert by_region['Precision']['Total'] == Decimal('10.0000000000000000001')
        assert all(isinstance(row['OrderDate'], datetime) for row in rows)
        executed += 1
print(json.dumps({'executed':executed,'independent_orders':3}))
"#,
        &json!(runtime),
    );
    assert_eq!(result["executed"], 6);
    eprintln!("explicit sort runtime: {result}");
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
    assert_eq!(
        python_json(
            r#"
import json, sys
from decimal import Decimal
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import SemanticModel
from core.contracts.query_ast import QuerySpec
from apps.dataviz_service.runtime.executor import QueryExecutor
case = json.load(sys.stdin)
dataset = Dataset.from_records('sales', [{'amount':Decimal(x)} for x in ['2','10','2']])
rows = QueryExecutor(SemanticModel.from_dict(case['model'])).execute(QuerySpec.from_dict(case['query']), dataset).rows
assert [(r['sales.amount'],r['sales.amount__sum']) for r in rows] == [(Decimal('10'),Decimal('10')),(Decimal('2'),Decimal('4'))]
print(json.dumps(len(rows)))
"#,
            &json!({"model":model(),"query":query})
        ),
        2
    );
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
fn pbir_column_only_visuals_group_like_python() {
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
fn pbir_querystate_lowers_physical_identity_in_projection_order() {
    let plan = pbir_importer::compiler::compile_imported(&pbir_imported_ast(
        "clusteredBarChart",
        json!({
            "Category": {"projections": [pbir_projection("Column", "Sales", "Region")]},
            "Y": {"projections": [pbir_projection("Measure", "Sales", "Total")]},
        }),
    ))
    .unwrap();
    let visual = &plan["body"]["visuals"][0];
    assert_eq!(visual["kind"], "bar");
    assert_eq!(
        visual["data_roles"],
        json!({"y_axis": "field:Region", "x_axis": "measure:Total"})
    );
    let query = &visual["query"];
    assert_eq!(query["from_datasource"], "Sales");
    assert_eq!(query["select"][0]["alias"], "Region");
    assert_eq!(query["select"][0]["expression"]["kind"], "field_ref");
    assert_eq!(query["select"][1]["alias"], "Total");
    assert_eq!(query["select"][1]["expression"]["kind"], "measure_ref");
    assert_eq!(query["group_by"][0]["name"], "Region");

    let plan = pbir_importer::compiler::compile_imported(&pbir_imported_ast(
        "columnChart",
        json!({
            "Y": {"projections": [pbir_projection("Measure", "Sales", "Total")]},
            "Category": {"projections": [pbir_projection("Column", "Sales", "Region")]},
        }),
    ))
    .unwrap();
    let visual = &plan["body"]["visuals"][0];
    assert_eq!(
        visual["data_roles"],
        json!({"y_axis": "measure:Total", "x_axis": "field:Region"})
    );
    let aliases: Vec<_> = visual["query"]["select"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["alias"].as_str().unwrap())
        .collect();
    assert_eq!(aliases, ["Total", "Region"]);
    assert_eq!(visual["query"]["group_by"].as_array().unwrap().len(), 1);

    let plan = pbir_importer::compiler::compile_imported(&pbir_imported_ast(
        "clusteredBarChart",
        json!({
            "Category": {"projections": [
                pbir_projection("Column", "Sales", "Region"),
                pbir_projection("Column", "Sales", "Region"),
            ]},
            "Y": {"projections": [pbir_projection("Measure", "Sales", "Total")]},
        }),
    ))
    .unwrap();
    let visual = &plan["body"]["visuals"][0];
    assert_eq!(
        visual["data_roles"],
        json!({"y_axis": "field:Region", "x_axis":"measure:Total"})
    );
    assert_eq!(visual["query"]["select"].as_array().unwrap().len(), 2);
    assert_eq!(visual["query"]["group_by"].as_array().unwrap().len(), 1);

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
fn explicit_sort_cli_compiled_plan_matches_python_on_synthetic_source() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/test_runs/rust-wave-sort/cli/GlmBindings");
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
    let root = root.canonicalize().unwrap();
    let workspace = root.parent().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_parity"))
        .arg("--compiled-plan")
        .arg(&root)
        .arg(workspace)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::write(workspace.join("compiled-plan.json"), &result.stdout).unwrap();
    let actual: Value = serde_json::from_slice(&result.stdout).unwrap();
    let expected = python_json(
        r#"
import json, sys
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler
case = json.load(sys.stdin)
ast = import_powerbi(Path(case['root']), workspace_root=Path(case['workspace']))
c = PowerBIRenderPlanCompiler().compile(ast)
print(json.dumps(DataVIZRenderPlanCompiler(origin='power_bi').compile(c.semantic_model,c.presentation_ir,c.interaction_ir).to_dict()))
"#,
        &json!({"root":root.to_string_lossy(),"workspace":workspace.to_string_lossy()}),
    );
    assert_eq!(actual, expected);
    let visuals = actual["body"]["visuals"].as_array().unwrap();
    assert_eq!(visuals.len(), 6);
    assert_eq!(visuals[0]["query"]["select"][0]["alias"], "TotalAmount");
    assert_eq!(visuals[0]["query"]["sort_by"][0]["direction"], "desc");
    assert_eq!(visuals[0]["query"]["sort_by"][1]["direction"], "asc");
    assert_eq!(
        visuals[3]["query"]["sort_by"][0]["expression"]["name"],
        "OrderDate"
    );
}

#[test]
fn column_only_cli_compiled_plan_matches_python_on_synthetic_source() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/test_runs/rust-wave-sort/cli-column-only/GlmBindings");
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
    let root = root.canonicalize().unwrap();
    let workspace = root.parent().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_parity"))
        .arg("--compiled-plan")
        .arg(&root)
        .arg(workspace)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let actual: Value = serde_json::from_slice(&result.stdout).unwrap();
    let expected = python_json(
        r#"
import json, sys
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler
case = json.load(sys.stdin)
ast = import_powerbi(Path(case['root']), workspace_root=Path(case['workspace']))
c = PowerBIRenderPlanCompiler().compile(ast)
print(json.dumps(DataVIZRenderPlanCompiler(origin='power_bi').compile(c.semantic_model,c.presentation_ir,c.interaction_ir).to_dict()))
"#,
        &json!({"root":root.to_string_lossy(),"workspace":workspace.to_string_lossy()}),
    );
    assert_eq!(actual, expected);
    let visuals = actual["body"]["visuals"].as_array().unwrap();
    assert_eq!(visuals.len(), 6);
    for index in [1, 2] {
        let query = &visuals[index]["query"];
        assert_eq!(query["select"].as_array().unwrap().len(), 1);
        assert_eq!(query["group_by"], json!([query["select"][0]["expression"]]));
        assert!(query["limit"].is_null());
    }
}

#[test]
fn pbir_querystate_fixture_differential_imports_queries_and_runtime_match_python() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.cache/test_runs/glm-pbir-bindings/GlmBindings");
    let _ = std::fs::remove_dir_all(&root);
    write_pbir_fixture(&root);
    let root = root.canonicalize().unwrap();
    let workspace = root.parent().unwrap();
    let ast = pbir_importer::import_project(&root, workspace).unwrap();
    let mut actual = pbir_importer::compiler::compile_imported(&ast).unwrap();
    assert_eq!(actual["body"]["visuals"].as_array().unwrap().len(), 6);
    let paths = json!({"root": root.to_string_lossy(), "workspace": workspace.to_string_lossy()});
    let mut expected = python_json(
        r#"
import json, sys
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import DataVIZRenderPlanCompiler
payload = json.load(sys.stdin)
ast = import_powerbi(Path(payload['root']), workspace_root=Path(payload['workspace']))
c = PowerBIRenderPlanCompiler().compile(ast)
plan = DataVIZRenderPlanCompiler(origin='power_bi').compile(c.semantic_model, c.presentation_ir, c.interaction_ir)
print(json.dumps(plan.to_dict(), ensure_ascii=False))
"#,
        &paths,
    );
    actual.sort_all_objects();
    expected.sort_all_objects();
    assert_eq!(
        serde_json::to_string_pretty(&actual).unwrap(),
        serde_json::to_string_pretty(&expected).unwrap()
    );
    let runtime = python_json(
        r#"
import json, sys
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from core.importers.powerbi import import_powerbi
from core.compilers.powerbi.compiler import PowerBIRenderPlanCompiler
from core.compilers.render_plan import RenderPlan
from core.contracts.dataset import Dataset
from apps.dataviz_service.runtime.executor import QueryExecutor
payload = json.load(sys.stdin)
ast = import_powerbi(Path(payload['root']), workspace_root=Path(payload['workspace']))
model = PowerBIRenderPlanCompiler().compile(ast).semantic_model
expected = RenderPlan.from_dict(payload['python'])
actual = RenderPlan.from_json(json.dumps(payload['rust']))
executor = QueryExecutor(model)
dataset = Dataset.from_records('Sales', [
    {'Region': 'West', 'Amount': Decimal('1.50'), 'Units': 2, 'OrderDate': datetime(2026, 1, 1, 9, 0)},
    {'Region': 'West', 'Amount': Decimal('2.50'), 'Units': 3, 'OrderDate': datetime(2026, 1, 2, 9, 0)},
    {'Region': 'East', 'Amount': Decimal('4.00'), 'Units': 5, 'OrderDate': datetime(2026, 1, 1, 9, 0)},
])
executed = 0
for e, a in zip(expected.visuals, actual.visuals, strict=True):
    assert (e.query is None) == (a.query is None), (e.name, a.name)
    if e.query is None:
        continue
    rows = executor.execute(e.query, dataset).rows
    assert rows == executor.execute(a.query, dataset).rows, e.name
    executed += 1
assert executed == len(expected.visuals) > 0, executed
print(json.dumps({'executed': executed, 'visuals': len(expected.visuals)}))
"#,
        &json!({"root": root.to_string_lossy(), "workspace": workspace.to_string_lossy(),
                "python": expected["body"], "rust": actual["body"]}),
    );
    eprintln!("pbir differential runtime: {runtime}");
}
