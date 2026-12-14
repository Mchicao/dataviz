use pbir_importer::compiler::{compile, compile_imported};
use pbir_importer::import_source_ast;
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Result, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let parent = workspace().join(".cache/test_runs/pbir-qualified-identity/rust");
        fs::create_dir_all(&parent).unwrap();
        let path = loop {
            let path = parent.join(format!(
                "{}-{}",
                std::process::id(),
                SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{}: {error}", path.display()),
            }
        };
        Self(path.canonicalize().unwrap())
    }
}

#[cfg(windows)]
fn transient_cleanup_failure(error: &std::io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    error.kind() == ErrorKind::PermissionDenied
        || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

#[cfg(windows)]
fn remove_scratch(path: &Path) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match fs::remove_dir_all(path) {
            Err(error)
                if transient_cleanup_failure(&error) && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

#[cfg(not(windows))]
fn remove_scratch(path: &Path) -> Result<()> {
    fs::remove_dir_all(path)
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let removed = remove_scratch(&self.0);
        if !std::thread::panicking() {
            removed.unwrap();
        }
    }
}

fn python(script: &str, input: &Value) -> Value {
    let mut child = Command::new("uv")
        .args([
            "run",
            "--frozen",
            "--no-sync",
            "--offline",
            "python",
            "-c",
            script,
        ])
        .current_dir(workspace())
        .env("PYTHONIOENCODING", "utf-8")
        .env("DATAVIZ_POWERBI_IMPORT_ENGINE", "python")
        .env("DATAVIZ_POWERBI_DAX_ENGINE", "python")
        .env(
            "DATAVIZ_POWERBI_RUST_IMPORTER_PATH",
            Path::new(env!("CARGO_BIN_EXE_import"))
                .canonicalize()
                .unwrap(),
        )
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
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn qualified_imports_compile_through_both_durable_implementations_without_losing_owner() {
    let scratch = Scratch::new();
    let cases = python(
        r#"
import json, os, sys
from pathlib import Path
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.contracts.dataset import Dataset
from core.compilers.render_plan import RenderPlan
from core.importers.powerbi.importer import import_powerbi_with_outcome
from core.importers.powerbi.rust_engine import canonical_json
from tests.importers.test_powerbi_qualified_bindings import _project, _plans, _hashes
base = Path(json.load(sys.stdin))
cases = []
for index, (owner, region) in enumerate((("East", "Region"), ("East.Side", "Geo.Region"))):
    source, _ = _project(base / str(index), owner, region)
    before = _hashes(source)
    os.environ['DATAVIZ_POWERBI_IMPORT_ENGINE'] = 'python'
    document, _ = import_powerbi_with_outcome(source, workspace_root=base)
    expected = canonical_json(document)
    os.environ['DATAVIZ_POWERBI_IMPORT_ENGINE'] = 'rust'
    actual, outcome = import_powerbi_with_outcome(source, workspace_root=base)
    assert outcome.engine == 'rust' and outcome.status == 'selected'
    assert canonical_json(actual).encode() == expected.encode()
    result, model, presentation, durable = _plans(actual)
    dataset = Dataset.from_records(owner, [{region:'North', 'Amount':1}, {region:'North', 'Amount':2}, {region:'South', 'Amount':5}])
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query.from_datasource == owner
        rows = QueryExecutor(model).execute(query, dataset).rows
        assert [(row[f'{owner}.{region}'], row['Total']) for row in rows] == [('South', 5), ('North', 3)]
    assert _hashes(source) == before
    cases.append(dict(source=str(source), canonical=expected, model=model.to_dict(), presentation=presentation.to_dict(), interaction=result.interaction_ir.to_dict(), expected=durable.to_dict()))
print(json.dumps(cases))
"#,
        &json!(scratch.0),
    );
    for case in cases.as_array().unwrap() {
        let mut ast =
            import_source_ast(Path::new(case["source"].as_str().unwrap()), &scratch.0).unwrap();
        ast.sort_all_objects();
        assert_eq!(
            serde_json::to_string(&ast).unwrap(),
            case["canonical"].as_str().unwrap()
        );
        assert_eq!(compile_imported(&ast).unwrap(), case["expected"]);
        assert_eq!(
            compile(
                &case["model"],
                Some(&case["presentation"]),
                Some(&case["interaction"]),
                "power_bi"
            )
            .unwrap(),
            case["expected"]
        );
    }
}

#[test]
fn native_importer_refuses_collision_and_malformed_identity_corpus() {
    let scratch = Scratch::new();
    let paths = python(
        r#"
import copy, json, sys
from pathlib import Path
from tests.importers.test_powerbi_qualified_bindings import _project, COLLISIONS
base = Path(json.load(sys.stdin))
print(json.dumps([str(_project(base / name, **copy.deepcopy(case))[0]) for name, case in COLLISIONS.items()]))
"#,
        &json!(scratch.0),
    );
    for path in paths.as_array().unwrap() {
        let error = import_source_ast(Path::new(path.as_str().unwrap()), &scratch.0)
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("Unsupported PBIR projection"), "{error}");
    }
}

#[test]
fn native_and_durable_compilers_keep_mixed_sources_blocked() {
    let scratch = Scratch::new();
    let case = python(
        r#"
import json, sys
from pathlib import Path
from core.importers.powerbi.importer import import_powerbi_with_outcome
from tests.importers.test_powerbi_qualified_bindings import _project, _plans
base = Path(json.load(sys.stdin))
source, _ = _project(base / 'mixed', measure_owner='West')
document, _ = import_powerbi_with_outcome(source, workspace_root=base)
result, model, presentation, durable = _plans(document)
assert result.render_plan.body['visuals'][0]['query'] is None
assert durable.body['visuals'][0]['query'] is None
print(json.dumps(dict(source=str(source), model=model.to_dict(), presentation=presentation.to_dict(), interaction=result.interaction_ir.to_dict(), expected=durable.to_dict())))
"#,
        &json!(scratch.0),
    );
    let ast = import_source_ast(Path::new(case["source"].as_str().unwrap()), &scratch.0).unwrap();
    for plan in [
        compile_imported(&ast).unwrap(),
        compile(
            &case["model"],
            Some(&case["presentation"]),
            Some(&case["interaction"]),
            "power_bi",
        )
        .unwrap(),
    ] {
        assert!(plan["body"]["visuals"][0]["query"].is_null());
        assert_eq!(plan, case["expected"]);
    }
}

#[test]
fn standalone_compiler_bridge_refuses_malformed_physical_sources() {
    let scratch = Scratch::new();
    let source = python(
        r#"
import json, sys
from pathlib import Path
from tests.importers.test_powerbi_qualified_bindings import _project
print(json.dumps(str(_project(Path(json.load(sys.stdin)) / 'source')[0])))
"#,
        &json!(scratch.0),
    );
    let ast = import_source_ast(Path::new(source.as_str().unwrap()), &scratch.0).unwrap();
    for source_ref in [
        json!({}),
        json!({"Source": "e"}),
        json!({"Entity": "East", "Schema": "extra"}),
        json!({"Entity": "east"}),
        json!({"Entity": "'East'"}),
        json!({"Entity": "Missing"}),
    ] {
        let mut invalid = ast.clone();
        let visual =
            &mut invalid["root"]["children"][1]["children"][0]["children"][0]["raw_payload"];
        visual.as_object_mut().unwrap().remove("config");
        visual["visual"]["query"]["queryState"]["Category"]["projections"][0]["field"]["Column"]
            ["Expression"]["SourceRef"] = source_ref;
        let error = compile_imported(&invalid).unwrap_err().to_string();
        assert!(error.starts_with("Unsupported PBIR projection"), "{error}");
    }
}
