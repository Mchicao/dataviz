use pbir_importer::{IMPORT_PROTOCOL, fixture_path, import_project};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const CANARY: &str = "hunter2-canary-7f3a";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn copy_of(source: &Path) -> Self {
        let base = workspace().join(".cache/test_runs/rust-pbip-integration/parity");
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fn copy(source: &Path, target: &Path) {
            fs::create_dir_all(target).unwrap();
            for entry in fs::read_dir(source).unwrap() {
                let source = entry.unwrap().path();
                let target = target.join(source.file_name().unwrap());
                if source.is_dir() {
                    copy(&source, &target);
                } else {
                    fs::copy(source, target).unwrap();
                }
            }
        }
        copy(source, &path);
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
fn synthetic_sales_structure() {
    let ir = import_project(&fixture_path(), &workspace()).unwrap();
    assert_eq!(
        ir,
        pbir_importer::import_source_ast(&fixture_path(), &workspace()).unwrap()
    );
    let model = &ir["root"]["children"][0]["children"];
    assert_eq!(model.as_array().unwrap().len(), 4);
    assert_eq!(model[0]["attributes"]["from_table"], "Targets");
    assert_eq!(model[1]["name"], "MinThreshold");
    assert_eq!(model[2]["name"], "Sales");
    assert_eq!(model[3]["name"], "Targets");
    let page = &ir["root"]["children"][1]["children"][2];
    assert_eq!(page["children"].as_array().unwrap().len(), 2);
    assert_eq!(page["children"][0]["raw_payload"]["position"]["x"], 20);
    assert_eq!(
        ir["metadata"]["data_sources"][0]["status"],
        "pending_credentials"
    );
    assert_eq!(ir["metadata"]["data_sources"][1]["status"], "declared");
    assert!(
        import_project(&fixture_path().join("SyntheticSales.pbip"), &workspace()).unwrap() == ir
    );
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

    let scratch = Scratch::copy_of(&fixture_path());
    let sales = scratch
        .0
        .join("SyntheticSales.SemanticModel/definition/tables/Sales.tmdl");
    let tmdl = fs::read_to_string(&sales).unwrap();
    fs::write(
        &sales,
        tmdl.replace(
            "\"SyntheticDB\"",
            &format!("\"SyntheticDB;Password={CANARY}\""),
        ),
    )
    .unwrap();
    let (code, stdout) = run_import(&[&scratch.0, &root]);
    assert_eq!(code, Some(0));
    let rejected: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(rejected["status"], "unsupported");
    assert_eq!(rejected["code"], "sensitive_input");
    assert!(!stdout.contains(CANARY));
    assert!(!stdout.contains("Sales.tmdl"));
}

const PYTHON_CALLERS: &str = r#"
import json, logging, os, shutil, sys, tempfile
from datetime import UTC, datetime
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile
from apps.dataviz_service.contracts import Job, JobStatus
from apps.dataviz_service.migration_job import PowerBIMigrationHandler, SourceSecurityPolicyUnsupported
from apps.dataviz_service.storage.backend import InMemoryObjectBackend
from core.importers.powerbi import import_powerbi_with_security
from core.importers.powerbi.importer import import_powerbi_with_outcome

records = []
class Capture(logging.Handler):
    def emit(self, record):
        records.append(record.powerbi_import)
logger = logging.getLogger("core.importers.powerbi.importer")
logger.addHandler(Capture())
logger.setLevel(logging.INFO)
canary = sys.argv[1]
root = Path.cwd()
fixtures = {
    "synthetic_entry": root / "tests/fixtures/pbi_import/synthetic_sales/SyntheticSales.pbip",
    "synthetic_dir": root / "tests/fixtures/pbi_import/synthetic_sales",
    "showcase_dir": root / "Demos/migration_showcase/powerbi",
}
result = {"shadow": {}, "security": {}, "handler": {}}
os.environ["DATAVIZ_POWERBI_IMPORT_ENGINE"] = "shadow"
for name, path in fixtures.items():
    result["shadow"][name] = import_powerbi_with_outcome(path, workspace_root=root)[1].as_log()
os.environ["DATAVIZ_POWERBI_IMPORT_ENGINE"] = "rust"
for name, path in fixtures.items():
    import_powerbi_with_security(path, workspace_root=root)
    result["security"][name] = records[-1]

def job():
    return Job(id="job-a", tenant_id="tenant-a", project_id="project-a", version_id="version-a",
        job_type="TABLEAU_COMPILE", status=JobStatus.RUNNING, idempotency_key="request-a",
        created_at=datetime.now(UTC))

def run_handler(project):
    backend = InMemoryObjectBackend()
    archive = scratch / f"{project.name}.zip"
    with ZipFile(archive, "w", ZIP_DEFLATED) as handle:
        for path in sorted(project.rglob("*")):
            if path.is_file():
                handle.write(path, path.relative_to(project).as_posix())
    key = f"tenant-a/uploads/project-a/{archive.name}"
    backend.put_if_absent(key, archive.read_bytes())
    try:
        PowerBIMigrationHandler(backend)(job(), {"source_key": key, "source_name": archive.name}, lambda _: None)
        outcome = "completed"
    except SourceSecurityPolicyUnsupported as exc:
        outcome = exc.error_code
    return {"engine": records[-1], "outcome": outcome}

base = root / ".cache/test_runs/rust-pbip-integration"
base.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(dir=base) as temporary:
    scratch = Path(temporary)
    realistic = scratch / "RealisticProject"
    shutil.copytree(fixtures["showcase_dir"], realistic)
    for path in sorted(realistic.rglob("*.json")):
        if path.name in {"report.json", "page.json", "visual.json"}:
            data = json.loads(path.read_text(encoding="utf-8-sig"))
            data["filterConfig"] = {"filters": [{"name": f"{path.stem}-filter", "filter": {"Version": 2}}]}
            query = data.get("visual", {}).get("query")
            if isinstance(query, dict):
                query["sortDefinition"] = {"sort": [{"direction": "Descending"}], "isDefaultSort": False}
            path.write_text(json.dumps(data), encoding="utf-8")
    definition = next(realistic.glob("*.SemanticModel/definition"))
    table = definition / "tables/Orders.tmdl"
    table.write_text(table.read_text(encoding="utf-8") + (
        "\n\tmeasure 'It''s = Done' = 1\n\t\tisHidden\n\t\tdescription: quoted\n"
        "\n\tcolumn 'Calc Col' = 1 + 1\n\t\tdataType: int64\n\t\tisKey: TRUE\n"
        "\n\thierarchy 'Geo H'\n\t\tlevel L1\n\t\t\tcolumn: Region\n\t\tlevel L2\n"
        "\n\tannotation Note = 1\n\n\tchangedProperty = Name\n\n\tshowAsVariationsOnly\n"), encoding="utf-8")
    (definition / "relationships.tmdl").write_text(
        "relationship 7b1c\n\tfromColumn: 'Orders'.Region\n\ttoColumn: Orders.'OrderId'\n"
        "\tcrossFilteringBehavior: bothDirections\n\tfromCardinality: one\n\tisActive: False\n", encoding="utf-8")
    (definition / "database.tmdl").write_text("database\n\tcompatibilityLevel: 1567\n", encoding="utf-8")
    (definition / "cultures").mkdir()
    (definition / "cultures/en-US.tmdl").write_text("cultureInfo en-US\n\tlinguisticMetadata = {}\n", encoding="utf-8")
    model = definition / "model.tmdl"
    model.write_text(model.read_text(encoding="utf-8") + "\tdataAccessOptions\n\t\tlegacyRedirects\n\nannotation Order = 1\n", encoding="utf-8")
    os.environ["DATAVIZ_POWERBI_IMPORT_ENGINE"] = "shadow"
    document, outcome = import_powerbi_with_outcome(realistic, workspace_root=scratch)
    result["shadow"]["realistic"] = outcome.as_log()
    pending, result["tags"] = [document.root], {}
    while pending:
        node = pending.pop()
        result["tags"][node.origin_tag] = result["tags"].get(node.origin_tag, 0) + 1
        pending.extend(node.children)
    os.environ["DATAVIZ_POWERBI_IMPORT_ENGINE"] = "rust"
    result["handler"]["showcase"] = run_handler(fixtures["showcase_dir"])
    roles = scratch / "RolesProject"
    shutil.copytree(fixtures["synthetic_dir"], roles)
    (roles / "SyntheticSales.SemanticModel/definition/roles").mkdir()
    (roles / "SyntheticSales.SemanticModel/definition/roles/Readers.tmdl").write_text(
        "role Readers\n\tmodelPermission: read\n\ttablePermission Sales = [Region] = \"West\"\n", encoding="utf-8")
    result["handler"]["roles"] = run_handler(roles)
    secret = scratch / "SecretProject"
    shutil.copytree(fixtures["synthetic_dir"], secret)
    sales = secret / "SyntheticSales.SemanticModel/definition/tables/Sales.tmdl"
    sales.write_text(sales.read_text(encoding="utf-8").replace('"SyntheticDB"', f'"SyntheticDB;Password={canary}"'), encoding="utf-8")
    document, report = import_powerbi_with_security(secret, workspace_root=scratch)
    result["security"]["secret"] = records[-1]
    result["secret_redacted"] = canary not in document.to_json() and report.redactions > 0
print(json.dumps(result))
"#;

#[test]
fn real_python_callers_dispatch_to_the_configured_rust_binary() {
    let output = Command::new("uv")
        .args([
            "run",
            "--frozen",
            "--no-sync",
            "python",
            "-c",
            PYTHON_CALLERS,
            CANARY,
        ])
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
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains(CANARY) && !stderr.contains(CANARY));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    for (name, outcome) in result["shadow"].as_object().unwrap() {
        assert_eq!(outcome["status"], "match", "{name}: {outcome}");
        assert_eq!(outcome["engine"], "python", "{name}: {outcome}");
    }
    for name in ["synthetic_entry", "synthetic_dir", "showcase_dir"] {
        let outcome = &result["security"][name];
        assert_eq!(outcome["engine"], "rust", "{name}: {outcome}");
        assert_eq!(outcome["status"], "selected", "{name}: {outcome}");
    }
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
            result["tags"][tag].as_u64().unwrap_or(0) >= minimum,
            "{tag}: {}",
            result["tags"]
        );
    }
    let secret = &result["security"]["secret"];
    assert_eq!(secret["engine"], "python");
    assert_eq!(secret["reason"], "sensitive_input");
    assert_eq!(result["secret_redacted"], true);
    let showcase = &result["handler"]["showcase"];
    assert_eq!(showcase["outcome"], "completed");
    assert_eq!(showcase["engine"]["engine"], "rust");
    let roles = &result["handler"]["roles"];
    assert_eq!(roles["outcome"], "SOURCE_SECURITY_POLICY_UNSUPPORTED");
    assert_eq!(roles["engine"]["engine"], "python");
    assert_eq!(roles["engine"]["status"], "unsupported");
}
