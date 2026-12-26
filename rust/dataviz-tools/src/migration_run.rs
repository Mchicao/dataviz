use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::cli::{Failure, Outcome};
use crate::fs_util::{
    check_no_linked_ancestors, lexical_within_root, read_bounded_bytes, sha256_lower_hex,
};
use crate::migrate::server_binary;

const MAX_SOURCE: usize = 128 * 1024 * 1024;
const MAX_EXPANDED: usize = 256 * 1024 * 1024;
const MAX_FILES: usize = 4096;

pub fn read_json(path: &Path) -> Outcome<Value> {
    let bytes = read_bounded_bytes(path, MAX_SOURCE, "Validation JSON")?;
    parse_json(&bytes)
}

pub fn parse_json(bytes: &[u8]) -> Outcome<Value> {
    dataviz_json::parse(
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
        &dataviz_json::Limits {
            max_depth: 128,
            max_nodes: 5_000_000,
            max_string: 16 * 1024 * 1024,
            max_number_len: 128,
        },
    )
    .map_err(Failure::new)
}

pub fn write_json(path: &Path, value: &Value) -> Outcome<()> {
    check_no_linked_ancestors(path, "Report")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut tmp, value).map_err(|e| Failure::new(e.to_string()))?;
    writeln!(tmp)?;
    tmp.persist(path).map_err(|e| Failure::from(e.error))?;
    Ok(())
}

pub fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn inventory(root: &Path) -> Outcome<Vec<PathBuf>> {
    check_no_linked_ancestors(root, "Corpus")?;
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    let mut count = 0;
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path)? {
            count += 1;
            if count > 100_000 {
                return Err(Failure::new("Inventory budget exceeded"));
            }
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if crate::fs_util::is_symlink_or_junction(&path) || !(kind.is_dir() || kind.is_file()) {
                return Err(Failure::new("Unsafe source entry"));
            }
            if kind.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn members(source: &Path) -> Outcome<Vec<PathBuf>> {
    let root = source
        .parent()
        .ok_or_else(|| Failure::new("No project folder"))?;
    let mut files = vec![source.to_owned()];
    match extension(source).as_str() {
        "pbip" => {
            let manifest = read_json(source)?;
            let stem = source
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| Failure::new("Invalid project name"))?;
            let report_name = manifest
                .pointer("/artifacts/0/report/path")
                .and_then(Value::as_str)
                .map_or_else(|| format!("{stem}.Report"), |v| v.replace('\\', "/"));
            let report = lexical_within_root(root, &report_name)
                .filter(|p| p != root)
                .ok_or_else(|| Failure::new("Invalid PBIP report path"))?;
            files.extend(inventory(&report)?);
            let definition = report.join("definition.pbir");
            let pbir = if definition.exists() {
                read_json(&definition)?
            } else {
                Value::Null
            };
            let model_name = if let Some(path) = pbir
                .pointer("/datasetReference/byPath/path")
                .and_then(Value::as_str)
            {
                let path = path.replace('\\', "/");
                if Path::new(&path).is_absolute() || path.contains(':') {
                    return Err(Failure::new("Invalid model path"));
                }
                format!("{report_name}/{path}")
            } else {
                format!("{stem}.SemanticModel")
            };
            let model = lexical_within_root(root, &model_name)
                .filter(|p| p != root)
                .ok_or_else(|| Failure::new("Invalid PBIP model path"))?;
            if model.exists() {
                files.extend(inventory(&model)?);
            }
        }
        "twb" => {
            let raw = read_bounded_bytes(source, MAX_SOURCE, "Workbook")?;
            let xml =
                std::str::from_utf8(&raw).map_err(|_| Failure::new("Invalid TWB encoding"))?;
            let doc = roxmltree::Document::parse(xml).map_err(|_| Failure::new("Invalid TWB"))?;
            for connection in doc.descendants().filter(|n| n.has_tag_name("connection")) {
                for name in ["filename", "dbname"]
                    .into_iter()
                    .filter_map(|a| connection.attribute(a))
                {
                    let name = name.replace('\\', "/");
                    if name.contains(':') || name.starts_with('/') {
                        continue;
                    }
                    if let Some(path) = lexical_within_root(root, &name)
                        && matches!(extension(&path).as_str(), "csv" | "hyper" | "xlsx" | "xls")
                    {
                        check_no_linked_ancestors(&path, "Workbook data")?;
                        if path.is_file() {
                            files.push(path);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    files.sort();
    files.dedup();
    if files.len() > MAX_FILES {
        return Err(Failure::new("Too many project files"));
    }
    Ok(files)
}

fn check_archive(path: &Path, budget: u64) -> Outcome<()> {
    let mut archive =
        ZipArchive::new(File::open(path)?).map_err(|_| Failure::new("Invalid archive"))?;
    if archive.len() > MAX_FILES {
        return Err(Failure::new("Too many archive members"));
    }
    let mut remaining = budget;
    for i in 0..archive.len() {
        let member = archive
            .by_index_raw(i)
            .map_err(|_| Failure::new("Invalid archive member"))?;
        remaining = remaining
            .checked_sub(member.size())
            .ok_or_else(|| Failure::new("Expanded archive exceeds byte limit"))?;
    }
    Ok(())
}

fn prepare(source: &Path, work: &Path) -> Outcome<(PathBuf, String)> {
    check_no_linked_ancestors(source, "Source")?;
    let files = members(source)?;
    let target = work.join(
        source
            .file_name()
            .ok_or_else(|| Failure::new("Invalid source"))?,
    );
    if files.len() == 1 && extension(source) != "pbip" {
        let bytes = read_bounded_bytes(source, MAX_SOURCE, "Source")?;
        fs::write(&target, &bytes)?;
        if matches!(extension(source).as_str(), "twbx" | "pbix") {
            check_archive(&target, MAX_EXPANDED as u64)?;
        }
        return Ok((target, sha256_lower_hex(&bytes)));
    }
    let target = target.with_extension(if extension(source) == "pbip" {
        "zip"
    } else {
        "twbx"
    });
    let mut zip = ZipWriter::new(File::create(&target)?);
    let mut budget = MAX_EXPANDED;
    let mut hash = Sha256::new();
    for file in files {
        check_no_linked_ancestors(&file, "Project member")?;
        let name = file
            .strip_prefix(source.parent().unwrap())
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| Failure::new("Invalid member path"))?
            .replace('\\', "/");
        let raw = read_bounded_bytes(&file, budget, "Project member")?;
        budget -= raw.len();
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(Sha256::digest(&raw));
        zip.start_file(name, SimpleFileOptions::default())
            .map_err(|_| Failure::new("Cannot package source"))?;
        zip.write_all(&raw)?;
    }
    zip.finish()
        .map_err(|_| Failure::new("Cannot finish source archive"))?;
    Ok((target, format!("{:x}", hash.finalize())))
}

pub struct Migration {
    pub hash: String,
    pub model: Value,
    pub presentation: Value,
    pub interaction: Value,
    pub plan: Value,
    pub results: Value,
    pub validation: Value,
    pub metadata: Value,
}

pub fn migrate(source: &Path, filters: Option<&Value>) -> Outcome<Migration> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let work = builder.prefix("dataviz-validation-").tempdir()?;
    let root = work.path();
    let (input, hash) = prepare(source, root)?;
    let mut cmd = Command::new(server_binary());
    cmd.arg("migrate-workbook")
        .arg("--source")
        .arg(input)
        .arg("--output")
        .arg(root)
        .args(["--name", "run", "--json"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(File::create(root.join("summary.json"))?)
        .env_clear()
        .env("DATAVIZ_LOCAL_VALIDATION_DIR", root);
    for key in [
        "SYSTEMROOT",
        "WINDIR",
        "PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in ["HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR"] {
        cmd.env(key, root);
    }
    if let Some(request) = filters {
        cmd.env("DATAVIZ_LOCAL_FILTER_CASES", request.to_string());
    }
    let start = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|_| Failure::new("Cannot start dataviz-server migrate-workbook"))?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::new("Migration timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(Failure::new("Native migration failed"));
    }
    let summary = read_json(&root.join("summary.json"))?;
    let validation = read_json(&root.join("validation.json"))?;
    if summary["ok"] != true || !validation["datasets"].is_object() {
        return Err(Failure::new("Invalid migration output"));
    }
    let neutral = |name: &str| read_json(&root.join("run/neutral").join(format!("{name}.json")));
    let metadata = if extension(source) == "pbix" {
        neutral("source_ast")?["metadata"].take()
    } else {
        json!({})
    };
    Ok(Migration {
        hash,
        model: neutral("semantic_model")?,
        presentation: neutral("presentation_ir")?,
        interaction: neutral("interaction_ir")?,
        plan: neutral("render_plan")?,
        results: neutral("runtime_results")?,
        validation,
        metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_limit_counts_all_members() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("compressed.twbx");
        let mut archive = ZipWriter::new(File::create(&input).unwrap());
        for name in ["source.twb", "orders.csv"] {
            archive
                .start_file(
                    name,
                    SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
            archive.write_all(&[0; 4096]).unwrap();
        }
        drop(archive.finish().unwrap());
        assert!(input.metadata().unwrap().len() < 4096);
        assert!(check_archive(&input, 8191).is_err());
        check_archive(&input, 8192).unwrap();
    }

    #[test]
    #[ignore = "requires sibling dataviz-server binary"]
    fn unsupported_dax_survives_import_without_an_invented_numeric_result() {
        let root = tempfile::tempdir().unwrap();
        crate::build_showcase::generate_sources(root.path()).unwrap();
        let project = root.path().join("powerbi");
        let table = project.join("RetailOperations.SemanticModel/definition/tables/Orders.tmdl");
        let dax = "CALCULATE(SUM(Orders[Revenue]))";
        let mut writer = fs::OpenOptions::new().append(true).open(table).unwrap();
        writeln!(writer, "\n\tmeasure Unsupported = {dax}").unwrap();
        drop(writer);
        let data = migrate(&project.join("RetailOperations.pbip"), None).unwrap();
        let metric = data.model["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Unsupported")
            .unwrap();
        assert_eq!(metric["expression"]["kind"], "opaque");
        assert_eq!(metric["expression"]["value"], dax);
        let visual = json!({"name":"card","query":{"from_datasource":"Orders","select":[{"alias":"Unsupported","expression":{"kind":"measure_ref","name":"Unsupported"}}]}});
        let check = crate::validate_runtime_numeric::validate_visual(
            &visual,
            &json!({"measure:Unsupported":3090}),
            &data.validation["datasets"],
            &json!({"Unsupported":metric}),
        );
        assert_eq!(check["status"], "not_evaluable");
    }

    #[test]
    #[ignore = "requires sibling dataviz-server binary"]
    fn region_substitution_preserves_independent_category_filters() {
        let root = tempfile::tempdir().unwrap();
        let twb = root.path().join("filtered.twb");
        let xml = include_str!("../../../Demos/migration_showcase/RetailOperations.twb").replace(
            "</filter>",
            r#"</filter><filter column="[Category]"><groupfilter function="member" member="Hardware" /></filter>"#,
        );
        fs::write(&twb, xml).unwrap();
        fs::write(
            root.path().join("orders.csv"),
            include_bytes!("../../../Demos/migration_showcase/orders.csv"),
        )
        .unwrap();
        let request = json!({"field":"Region","values":[null,"North"],"repetitions":1});
        let migration = migrate(&twb, Some(&request)).unwrap();
        for (index, revenue, profit) in [(0, 1320, 482), (1, 400, 160)] {
            let runtime = &migration.validation["cases"][index]["runtime"];
            let visuals = runtime["plan"]["visuals"].as_array().unwrap();
            assert_eq!(visuals.len(), 4);
            for visual in visuals {
                assert!(
                    visual["query"]["filters"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|f| f["expression"]["name"] == "Category")
                );
            }
            let results = &runtime["results"]["visuals"];
            assert_eq!(
                results["Overview::TotalRevenue total"]["measure:TotalRevenue"].as_f64(),
                Some(f64::from(revenue))
            );
            assert_eq!(
                results["Operations::GrossProfit total"]["measure:GrossProfit"].as_f64(),
                Some(f64::from(profit))
            );
        }
    }
}
