use pbir_importer::compiler::{compile, compile_imported};
use pbir_importer::import_source_ast;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

type Case<'a> = (&'a str, Value, Vec<(&'a str, &'a str)>);

const REPRESENTABLE: &str = r#"SWITCH(TRUE(), ISBLANK(Sales[Category]), "Missing", "Present")"#;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = workspace()
            .join(".cache/test_runs/rust-pbip-integration/group-ref")
            .join(format!(
                "{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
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

fn group(entity: &str, target: &str, grouped: &[&str]) -> Value {
    let columns: Vec<Value> = grouped
        .iter()
        .map(
            |name| json!({"Column":{"Expression":{"SourceRef":{"Entity":entity}},"Property":name}}),
        )
        .collect();
    json!({"GroupRef":{"Expression":{"SourceRef":{"Entity":entity}},"Property":target,"GroupedColumns":columns}})
}

fn total() -> Value {
    json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Total"}})
}

fn visual_payload(field: &Value) -> Value {
    json!({"name":"grouped","visual":{"visualType":"clusteredColumnChart","query":{
        "queryState":{
            "Category":{"projections":[{"field":field,"queryRef":"Sales.Segment","nativeQueryRef":"Segment"}]},
            "Y":{"projections":[{"field":total(),"queryRef":"Sales.Total","nativeQueryRef":"Total"}]}
        },
        "sortDefinition":{"sort":[{"field":field,"direction":"Ascending"}]}
    }}})
}

fn project(root: &Path, field: &Value, extra: &[(&str, &str)]) -> Value {
    let tables = root.join("Retail.SemanticModel/definition/tables");
    fs::create_dir_all(&tables).unwrap();
    fs::write(root.join("Retail.pbip"), r#"{"version":"1.0"}"#).unwrap();
    fs::write(
        tables.join("Sales.tmdl"),
        format!(
            "table Sales\n\tcolumn Category\n\t\tdataType: string\n\tcolumn Amount\n\t\tdataType: decimal\n\tcolumn Segment = {REPRESENTABLE}\n\t\tdataType: string\n\t\tsummarizeBy: none\n\tmeasure Total = SUM(Sales[Amount])\n"
        ),
    )
    .unwrap();
    for (name, text) in extra {
        let path = if *name == "model" {
            root.join("Retail.SemanticModel/definition/model.tmdl")
        } else {
            tables.join(format!("{name}.tmdl"))
        };
        fs::write(path, text).unwrap();
    }
    let visual = root.join("Retail.Report/definition/pages/overview/visuals/grouped");
    fs::create_dir_all(&visual).unwrap();
    let payload = visual_payload(field);
    fs::write(visual.join("visual.json"), payload.to_string()).unwrap();
    payload
}

fn find_visual(node: &Value) -> Option<&Value> {
    if node["kind"] == "visual" {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(find_visual)
}

fn python_json(script: &str, args: &[&Path], input: &Value) -> Value {
    let mut child = Command::new("uv")
        .args(["run", "--frozen", "--no-sync", "python", "-c", script])
        .args(args)
        .current_dir(workspace())
        .env("UV_OFFLINE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONPATH", workspace())
        .env(
            "DATAVIZ_POWERBI_RUST_IMPORTER_PATH",
            Path::new(env!("CARGO_BIN_EXE_import"))
                .canonicalize()
                .unwrap(),
        )
        .env_remove("DATAVIZ_POWERBI_IMPORT_ENGINE")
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
fn group_ref_import_preserves_payload_and_synthesizes_grouping_identity() {
    let scratch = Scratch::new();
    let root = scratch.0.join("retail");
    let payload = project(&root, &group("Sales", "Segment", &["Category"]), &[]);
    let ast = import_source_ast(&root, &workspace()).unwrap();
    let visual = find_visual(&ast["root"]).unwrap();
    assert_eq!(visual["raw_payload"]["visual"], payload["visual"]);
    assert_eq!(
        visual["raw_payload"]["config"],
        json!({"singleVisual":{"visualType":"clusteredColumnChart","projections":{
            "Category":[{"queryRef":"'Sales'[Segment]"}],
            "Y":[{"queryRef":"'Sales'[Total]"}]
        }}})
    );
    let blocked = compile_imported(&ast).unwrap_err().to_string();
    assert!(blocked.contains("unsupported semantic node"), "{blocked}");
}

#[test]
fn group_ref_import_resolves_owner_scoped_identity_beside_namesake_columns() {
    let scratch = Scratch::new();
    let root = scratch.0.join("namesakes");
    let namesakes = "table Other\n\tcolumn Category\n\t\tdataType: string\n\tcolumn Segment\n\t\tdataType: string\n\t\tsummarizeBy: none\n";
    let payload = project(
        &root,
        &group("Sales", "Segment", &["Category"]),
        &[("Other", namesakes)],
    );
    let ast = import_source_ast(&root, &workspace()).unwrap();
    let visual = find_visual(&ast["root"]).unwrap();
    assert_eq!(visual["raw_payload"]["visual"], payload["visual"]);
    assert_eq!(
        visual["raw_payload"]["config"]["singleVisual"]["projections"]["Category"],
        json!([{"queryRef":"'Sales'[Segment]"}])
    );
}

#[test]
fn group_ref_malformed_and_undeclared_identities_fail_closed() {
    let scratch = Scratch::new();
    let valid = group("Sales", "Segment", &["Category"]);
    let mutate = |path: &[&str], value: Option<Value>| {
        let mut field = valid.clone();
        let mut target = &mut field["GroupRef"];
        for key in &path[..path.len() - 1] {
            target = match key.parse::<usize>() {
                Ok(index) => &mut target[index],
                Err(_) => &mut target[*key],
            };
        }
        let last = path[path.len() - 1];
        match (value, last.parse::<usize>()) {
            (Some(value), Ok(index)) => target[index] = value,
            (Some(value), Err(_)) => target[last] = value,
            (None, _) => {
                target.as_object_mut().unwrap().remove(last);
            }
        }
        field
    };
    let other_category = "table Other\n\tcolumn Category\n\t\tdataType: string\n";
    let other_summarized =
        "table Other\n\tcolumn Category\n\t\tdataType: decimal\n\t\tsummarizeBy: sum\n";
    let cases: Vec<Case<'_>> = vec![
        ("missing_grouped", mutate(&["GroupedColumns"], None), vec![]),
        (
            "extra_key",
            mutate(&["Hierarchy"], Some(json!("Segment"))),
            vec![],
        ),
        (
            "empty_grouped",
            mutate(&["GroupedColumns"], Some(json!([]))),
            vec![],
        ),
        (
            "object_grouped",
            mutate(&["GroupedColumns"], Some(json!({}))),
            vec![],
        ),
        (
            "transform_source",
            mutate(
                &["Expression"],
                Some(json!({"TransformTableRef":{"Source":"t"}})),
            ),
            vec![],
        ),
        (
            "alias_source",
            mutate(&["Expression"], Some(json!({"SourceRef":{"Source":"s"}}))),
            vec![],
        ),
        (
            "extended_source",
            mutate(
                &["Expression", "SourceRef", "Schema"],
                Some(json!("extension")),
            ),
            vec![],
        ),
        (
            "empty_target",
            mutate(&["Property"], Some(json!(""))),
            vec![],
        ),
        (
            "numeric_target",
            mutate(&["Property"], Some(json!(5))),
            vec![],
        ),
        (
            "measure_dependency",
            mutate(&["GroupedColumns", "0"], Some(total())),
            vec![],
        ),
        (
            "extra_dependency_key",
            mutate(&["GroupedColumns", "0", "Aggregation"], Some(json!({}))),
            vec![],
        ),
        (
            "foreign_dependency",
            mutate(
                &[
                    "GroupedColumns",
                    "0",
                    "Column",
                    "Expression",
                    "SourceRef",
                    "Entity",
                ],
                Some(json!("Other")),
            ),
            vec![],
        ),
        (
            "self_dependency",
            group("Sales", "Segment", &["Segment"]),
            vec![],
        ),
        (
            "duplicate_dependency",
            group("Sales", "Segment", &["Category", "Category"]),
            vec![],
        ),
        (
            "missing_target",
            group("Sales", "Missing", &["Category"]),
            vec![],
        ),
        (
            "physical_target",
            group("Sales", "Category", &["Amount"]),
            vec![],
        ),
        (
            "foreign_owner",
            group("Other", "Segment", &["Category"]),
            vec![("Other", other_category)],
        ),
        (
            "measure_shadow",
            valid.clone(),
            vec![(
                "Other",
                "table Other\n\tmeasure Segment = SUM(Sales[Amount])\n",
            )],
        ),
        (
            "parameter_shadow",
            valid.clone(),
            vec![("model", "model Retail\n\texpression Segment = \"x\"\n")],
        ),
        (
            "missing_dependency",
            group("Sales", "Segment", &["Missing"]),
            vec![],
        ),
        (
            "summarized_namesake_dependency",
            valid.clone(),
            vec![("Other", other_summarized)],
        ),
    ];
    for (name, field, extra) in cases {
        let root = scratch.0.join(name);
        project(&root, &field, &extra);
        let error = import_source_ast(&root, &workspace())
            .err()
            .unwrap_or_else(|| panic!("{name} was accepted"))
            .to_string();
        assert!(
            error.starts_with("Unsupported PBIR projection"),
            "{name}: {error}"
        );
    }
}

#[test]
fn group_ref_real_python_caller_matches_rust_and_refuses_malformed_identity() {
    let scratch = Scratch::new();
    let valid = scratch.0.join("valid");
    project(&valid, &group("Sales", "Segment", &["Category"]), &[]);
    let malformed = scratch.0.join("malformed");
    project(&malformed, &group("Sales", "Category", &["Amount"]), &[]);
    let result = python_json(
        r#"
import json, os, sys
from core.importers.powerbi.importer import import_powerbi_with_outcome
valid, malformed, workspace = sys.argv[1:4]
outcomes = {}
for mode in ("shadow", "rust"):
    os.environ["DATAVIZ_POWERBI_IMPORT_ENGINE"] = mode
    outcomes[mode] = import_powerbi_with_outcome(valid, workspace_root=workspace)[1].as_log()
    try:
        import_powerbi_with_outcome(malformed, workspace_root=workspace)
        outcomes[mode + "_malformed"] = "accepted"
    except ValueError:
        outcomes[mode + "_malformed"] = "rejected"
print(json.dumps(outcomes))
"#,
        &[&valid, &malformed, &workspace()],
        &json!(null),
    );
    assert_eq!(result["shadow"]["engine"], "python", "{result}");
    assert_eq!(result["shadow"]["status"], "match", "{result}");
    assert_eq!(result["rust"]["engine"], "rust", "{result}");
    assert_eq!(result["rust"]["status"], "selected", "{result}");
    assert_eq!(result["shadow_malformed"], "rejected");
    assert_eq!(result["rust_malformed"], "rejected");
}

#[test]
fn group_ref_compiler_bridge_reports_grouping_as_unavailable() {
    let ast = json!({
        "origin_kind":"power_bi","schema_version":"2.0.0",
        "root":{"name":"demo","children":[
            {"origin_tag":"semantic_model","children":[{"origin_tag":"table","name":"Sales","children":[
                {"origin_tag":"column","name":"Category","attributes":{}},
                {"origin_tag":"column","name":"Segment","attributes":{}},
                {"origin_tag":"measure","name":"Total","attributes":{"expression":"SUM(Sales[Amount])"}}
            ]}]},
            {"origin_tag":"report","children":[{"kind":"page","attributes":{"page_id":"p1"},
                "children":[{"kind":"visual","name":"columnChart",
                    "attributes":{"visual_id":"v1","visual_type":"columnChart"},
                    "raw_payload":visual_payload(&group("Sales", "Segment", &["Category"]))}]}]}
        ]}
    });
    let error = compile_imported(&ast).unwrap_err().to_string();
    assert!(
        error.contains("GroupRef grouping columns are unavailable"),
        "{error}"
    );
}

#[test]
fn group_ref_canonical_three_ir_route_executes_independent_grouped_totals() {
    let segment = json!({"kind":"conditional","children":[
        {"kind":"binary","op":"eq","children":[
            {"kind":"field_ref","entity":"Sales","name":"Category"},{"kind":"literal"}]},
        {"kind":"literal","value":"Missing","data_type":"string"},
        {"kind":"literal","value":"Present","data_type":"string"}]});
    let model = json!({"schema_version":"2.0.0","name":"retail","entities":[{"name":"Sales","fields":[
        {"name":"Category","data_type":"string"},
        {"name":"Amount","data_type":"decimal"},
        {"name":"Segment","data_type":"string","expression":segment}]}],
        "metrics":[{"name":"Total","data_type":"decimal","expression":{"kind":"agg","name":"sum",
            "children":[{"kind":"field_ref","entity":"Sales","name":"Amount"}]}}]});
    let mut cases = Vec::new();
    for (direction, expected) in [
        ("asc", json!([["Missing", "10"], ["Present", "21"]])),
        ("desc", json!([["Present", "21"], ["Missing", "10"]])),
    ] {
        let presentation = json!({"schema_version":"1.0.0","doc_id":"retail","pages":[{"page_id":"p","name":"Page",
            "visuals":[{"visual_id":"v","intent":"column","title":"Grouped",
                "geometry":{"x":0.0,"y":0.0,"width":100.0,"height":50.0,"z_index":0,"layout_mode":"tiled"},
                "bindings":[
                    {"binding_id":"g","field_name":"Segment","role":"x_axis","sort_order":direction},
                    {"binding_id":"t","field_name":"Total","role":"y_axis"}]}]}]});
        let plan = compile(&model, Some(&presentation), None, "power_bi").unwrap();
        let query = &plan["body"]["visuals"][0]["query"];
        assert_eq!(query["sort_by"][0]["direction"], direction);
        assert_eq!(query["sort_by"][0]["expression"]["name"], "Segment");
        cases.push(
            json!({"model":model,"presentation":presentation,"plan":plan,"expected":expected}),
        );
    }
    let result = python_json(
        r#"
import json, sys
from decimal import Decimal
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
from core.contracts.dataset import Dataset
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel
dataset = Dataset.from_records('Sales', [
    {'Category': category, 'Amount': Decimal(amount)}
    for category, amount in [('A', '1'), (None, '2'), ('B', '4'), (None, '8'), ('C', '16')]
])
executed = 0
for case in json.load(sys.stdin):
    model = SemanticModel.from_dict(case['model'])
    python_plan = DataVIZRenderPlanCompiler(origin='power_bi').compile(
        model, PresentationIR.from_dict(case['presentation'])).to_dict()
    assert json.loads(json.dumps(python_plan)) == case['plan']
    query = RenderPlan.from_dict(case['plan']['body']).visuals[0].query
    rows = QueryExecutor(model).execute(query, dataset).rows
    assert [[row['Segment'], str(row['Total'])] for row in rows] == case['expected'], rows
    executed += 1
print(json.dumps({'executed': executed}))
"#,
        &[],
        &json!(cases),
    );
    assert_eq!(result["executed"], 2);
}
