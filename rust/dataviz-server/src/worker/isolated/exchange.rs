use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use dataviz_service_core::{ServiceError, ServiceResult, external_source::EntitySource};
use dataviz_service_migration::{
    VersionJobCompletion, VersionMaterialization, dataset::Datasets, errors::import_process_failed,
};
use dataviz_service_store as st;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use tempfile::TempDir;

const REQUEST: &str = "request.json";
pub(super) const OUTPUT: &str = "output";
pub(super) const STAGED: &str = "staged";
const IMAGES: &str = "images";
const MANIFEST: &str = "manifest.json";
const FAILURE: &str = "failure.json";
const PROTOCOL: u32 = 1;

const MAX_REQUEST_BYTES: u64 = 16 << 20;
const MAX_FAILURE_BYTES: u64 = 64 << 10;
const MAX_MESSAGE_CHARACTERS: usize = 4000;
const MAX_DOCUMENT_BYTES: u64 = 256 << 20;
const MAX_STAGED_BYTES: u64 = 512 << 20;
const MAX_STAGED_FILES: usize = 20_000;
const MAX_IMAGE_BYTES: u64 = 8 << 20;
const MAX_IMAGES_BYTES: u64 = 64 << 20;
const MAX_IMAGES: usize = 512;
const MAX_DATASETS: usize = 20_000;
const MAX_DATASETS_BYTES: u64 = 64 << 30;
const MAX_PATH_BYTES: usize = 1024;

#[derive(Serialize, Deserialize)]
pub(super) struct Request {
    pub source: String,
    pub job_type: String,
    pub input: Map<String, Value>,
    pub is_resumed: bool,
    pub cpu_seconds: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    protocol: u32,
    result: Value,
    sources: Vec<Value>,
    datasets: Datasets,
    images: Vec<String>,
    staged: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    message: String,
    status: u16,
    code: String,
}

type Staged = Vec<(String, String)>;

fn write_json(path: &Path, value: &impl Serialize) -> ServiceResult<()> {
    let file = File::create_new(path).map_err(ServiceError::internal)?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer(&mut writer, value).map_err(ServiceError::internal)?;
    writer.flush().map_err(ServiceError::internal)
}

impl Request {
    pub fn write(&self, input: &Path) -> ServiceResult<()> {
        write_json(&input.join(REQUEST), self)
    }

    pub fn read(input: &Path) -> Result<Self, &'static str> {
        let mut budget = MAX_REQUEST_BYTES;
        let raw = read_file(input, REQUEST, &mut budget)?;
        serde_json::from_slice(&raw).map_err(|_| "the import request is not valid")
    }
}

fn documents(data: &VersionMaterialization) -> [(&'static str, &Value); 6] {
    [
        ("render_plan.json", &data.render_plan),
        ("runtime_results.json", &data.runtime_results),
        ("semantic_model.json", &data.semantic_model),
        ("presentation_ir.json", &data.presentation_ir),
        ("interaction_ir.json", &data.interaction_ir),
        ("credential_scan.json", &data.credential_scan),
    ]
}

pub(super) fn write_completion(
    work: &Path,
    completion: VersionJobCompletion,
    staged: Vec<String>,
) -> ServiceResult<()> {
    let output = work.join(OUTPUT);
    let images = output.join(IMAGES);
    fs::create_dir(&images).map_err(ServiceError::internal)?;
    for (digest, bytes) in &completion.images {
        fs::write(images.join(digest), bytes).map_err(ServiceError::internal)?;
    }
    for (name, document) in documents(&completion.materialization) {
        write_json(&output.join(name), document)?;
    }
    let root = work.canonicalize().map_err(ServiceError::internal)?;
    let mut datasets = completion.materialization.datasets;
    for dataset in datasets.values_mut() {
        let path = dataset
            .parquet_path
            .canonicalize()
            .map_err(ServiceError::internal)?;
        dataset.parquet_path = path
            .strip_prefix(&root)
            .map_err(ServiceError::internal)?
            .to_owned();
    }
    let sources = completion
        .materialization
        .sources
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<_, _>>()
        .map_err(ServiceError::internal)?;
    let manifest = Manifest {
        protocol: PROTOCOL,
        result: completion.result,
        sources,
        datasets,
        images: completion.images.into_keys().collect(),
        staged,
    };
    write_json(&output.join(MANIFEST), &manifest)
}

pub(super) fn write_failure(work: &Path, error: &ServiceError) -> ServiceResult<()> {
    write_json(
        &work.join(OUTPUT).join(FAILURE),
        &Failure {
            message: error.message.chars().take(MAX_MESSAGE_CHARACTERS).collect(),
            status: error.status,
            code: error.code.clone(),
        },
    )
}

fn regular_file(root: &Path, relative: &Path) -> Result<(PathBuf, u64), &'static str> {
    let mut path = root.to_owned();
    let mut parts = relative.components().peekable();
    if parts.peek().is_none() || relative.as_os_str().len() > MAX_PATH_BYTES {
        return Err("a file path has an invalid length");
    }
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err("a file path leaves its folder");
        };
        path.push(name);
        let found = fs::symlink_metadata(&path).map_err(|_| "a file is missing")?;
        if parts.peek().is_some() {
            if !found.is_dir() {
                return Err("a folder is not a plain folder");
            }
        } else if found.is_file() {
            return Ok((path, found.len()));
        }
    }
    Err("a file is not a plain file")
}

fn read_file(root: &Path, relative: &str, budget: &mut u64) -> Result<Vec<u8>, &'static str> {
    let (path, size) = regular_file(root, Path::new(relative))?;
    *budget = budget.checked_sub(size).ok_or("a file is too large")?;
    let mut data = Vec::with_capacity(usize::try_from(size).map_err(|_| "a file is too large")?);
    File::open(path)
        .and_then(|file| file.take(size).read_to_end(&mut data))
        .map_err(|_| "a file cannot be read")?;
    Ok(data)
}

fn parse<T: DeserializeOwned>(raw: &[u8]) -> Result<T, &'static str> {
    serde_json::from_slice(raw).map_err(|_| "a document is not valid")
}

fn rejected(reason: &'static str) -> ServiceError {
    tracing::warn!(reason, "import_result_rejected");
    import_process_failed()
}

pub(super) fn read_failure(work: &Path) -> ServiceError {
    let read = || {
        let name = format!("{OUTPUT}/{FAILURE}");
        let mut budget = MAX_FAILURE_BYTES;
        parse::<Failure>(&read_file(work, &name, &mut budget)?)
    };
    let failure = match read() {
        Ok(failure) => failure,
        Err(reason) => return rejected(reason),
    };
    let is_code = (1..=64).contains(&failure.code.len())
        && failure
            .code
            .bytes()
            .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'));
    if !is_code
        || !(400..600).contains(&failure.status)
        || failure.message.chars().count() > MAX_MESSAGE_CHARACTERS
    {
        return rejected("the failure is not valid");
    }
    ServiceError::new(failure.message, failure.status, failure.code)
}

fn is_staged_path(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && (path.starts_with("neutral/") || path.starts_with("pbip/"))
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(super) fn read_completion(
    work: &Path,
    dataset_files: Arc<TempDir>,
) -> ServiceResult<(VersionJobCompletion, Staged)> {
    let read = parse_completion(work, dataset_files).map_err(rejected)?;
    let _ = fs::remove_dir_all(work.join(OUTPUT));
    Ok(read)
}

fn parse_completion(
    work: &Path,
    dataset_files: Arc<TempDir>,
) -> Result<(VersionJobCompletion, Staged), &'static str> {
    let mut budget = MAX_DOCUMENT_BYTES;
    let mut document = |name: &str| read_file(work, &format!("{OUTPUT}/{name}"), &mut budget);
    let manifest: Manifest = parse(&document(MANIFEST)?)?;
    if manifest.protocol != PROTOCOL || !manifest.result.is_object() {
        return Err("the manifest is not valid");
    }
    if manifest.staged.len() > MAX_STAGED_FILES
        || manifest.images.len() > MAX_IMAGES
        || manifest.datasets.len() > MAX_DATASETS
    {
        return Err("the result has too many files");
    }
    let mut object = |name: &str| {
        let found: Value = parse(&document(name)?)?;
        found
            .is_object()
            .then_some(found)
            .ok_or("a document is not an object")
    };
    let render_plan = object("render_plan.json")?;
    let runtime_results = object("runtime_results.json")?;
    let semantic_model = object("semantic_model.json")?;
    let presentation_ir = object("presentation_ir.json")?;
    let interaction_ir = object("interaction_ir.json")?;
    let credential_scan = object("credential_scan.json")?;
    let sources = manifest
        .sources
        .into_iter()
        .map(serde_json::from_value::<EntitySource>)
        .collect::<Result<_, _>>()
        .map_err(|_| "a source is not valid")?;

    let mut datasets = manifest.datasets;
    let mut size = 0u64;
    for dataset in datasets.values_mut() {
        let (path, bytes) = regular_file(work, &dataset.parquet_path)?;
        size = size.saturating_add(bytes);
        dataset.parquet_path = path;
    }
    if size > MAX_DATASETS_BYTES {
        return Err("the tables are too large");
    }

    let mut budget = MAX_IMAGES_BYTES;
    let mut images = BTreeMap::new();
    for digest in manifest.images {
        if !st::is_sha256(&digest) {
            return Err("an image name is not valid");
        }
        let bytes = read_file(work, &format!("{OUTPUT}/{IMAGES}/{digest}"), &mut budget)?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES || st::sha256_hex(&bytes) != digest {
            return Err("an image is not valid");
        }
        images.insert(digest, bytes);
    }

    let mut budget = MAX_STAGED_BYTES;
    let mut staged = Vec::with_capacity(manifest.staged.len());
    for (index, path) in manifest.staged.into_iter().enumerate() {
        if !is_staged_path(&path) {
            return Err("an artifact path is not valid");
        }
        let raw = read_file(work, &format!("{OUTPUT}/{STAGED}/{index}"), &mut budget)?;
        let content = String::from_utf8(raw).map_err(|_| "an artifact is not text")?;
        staged.push((path, content));
    }
    let completion = VersionJobCompletion {
        images,
        result: manifest.result,
        materialization: VersionMaterialization {
            render_plan,
            runtime_results,
            datasets,
            semantic_model,
            presentation_ir,
            interaction_ir,
            credential_scan,
            sources,
            dataset_files,
        },
    };
    Ok((completion, staged))
}

#[cfg(test)]
mod tests {
    use dataviz_service_migration::dataset::MaterializedDataset;
    use serde_json::json;

    use super::*;

    fn completed() -> (TempDir, Value) {
        let folder = TempDir::new().unwrap();
        let output = folder.path().join(OUTPUT);
        fs::create_dir_all(output.join(STAGED)).unwrap();
        fs::write(output.join(STAGED).join("0"), "{}").unwrap();
        fs::write(folder.path().join("rows.parquet"), "PAR1").unwrap();
        let object = json!({"kept": 1.50});
        let digest = st::sha256_hex(b"image");
        let completion = VersionJobCompletion {
            images: BTreeMap::from([(digest, b"image".to_vec())]),
            result: json!({"artifact_keys": []}),
            materialization: VersionMaterialization {
                render_plan: object.clone(),
                runtime_results: object.clone(),
                datasets: Datasets::from([(
                    "Sales".to_owned(),
                    MaterializedDataset {
                        name: "Sales".to_owned(),
                        parquet_path: folder.path().join("rows.parquet"),
                        schema: Vec::new(),
                        row_count: 2,
                        aliases: BTreeMap::new(),
                        omitted_columns: Vec::new(),
                    },
                )]),
                semantic_model: object.clone(),
                presentation_ir: object.clone(),
                interaction_ir: object.clone(),
                credential_scan: object.clone(),
                sources: Vec::new(),
                dataset_files: Arc::new(TempDir::new().unwrap()),
            },
        };
        write_completion(
            folder.path(),
            completion,
            vec!["neutral/source_ast.json".to_owned()],
        )
        .unwrap();
        (folder, object)
    }

    fn read(folder: &TempDir) -> Result<(VersionJobCompletion, Staged), &'static str> {
        parse_completion(folder.path(), Arc::new(TempDir::new().unwrap()))
    }

    fn change(folder: &TempDir, change: impl FnOnce(&mut Value)) {
        let path = folder.path().join(OUTPUT).join(MANIFEST);
        let mut manifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut manifest);
        fs::write(path, manifest.to_string()).unwrap();
    }

    #[test]
    fn a_completion_survives_the_exchange() {
        let (folder, object) = completed();
        let (completion, staged) = read(&folder).unwrap();
        assert_eq!(completion.materialization.render_plan, object);
        let dataset = &completion.materialization.datasets["Sales"];
        assert_eq!(dataset.parquet_path, folder.path().join("rows.parquet"));
        assert_eq!(dataset.row_count, 2);
        assert_eq!(completion.images.len(), 1);
        assert_eq!(
            staged,
            [("neutral/source_ast.json".to_owned(), "{}".to_owned())]
        );
    }

    #[test]
    fn paths_that_leave_the_job_folder_are_refused() {
        for path in [
            "../rows.parquet",
            "/etc/passwd",
            "",
            "missing.parquet",
            "output",
        ] {
            let (folder, _) = completed();
            change(&folder, |manifest| {
                manifest["datasets"]["Sales"]["parquet_path"] = json!(path);
            });
            assert!(read(&folder).is_err(), "{path}");
        }
        for path in [
            "../neutral/a",
            "neutral/../a",
            "neutral//a",
            "neutral\\a",
            "other/a",
            "/neutral/a",
            "neutral/a\n",
        ] {
            let (folder, _) = completed();
            change(&folder, |manifest| manifest["staged"] = json!([path]));
            assert!(read(&folder).is_err(), "{path}");
        }
    }

    #[test]
    fn malformed_results_are_refused() {
        let changes: [fn(&mut Value); 6] = [
            |manifest| manifest["protocol"] = json!(2),
            |manifest| manifest["result"] = json!([]),
            |manifest| manifest["extra"] = json!(true),
            |manifest| manifest["images"] = json!(["../manifest.json"]),
            |manifest| manifest["images"] = json!(["0".repeat(64)]),
            |manifest| manifest["staged"] = json!(vec!["neutral/a"; MAX_STAGED_FILES + 1]),
        ];
        for apply in changes {
            let (folder, _) = completed();
            change(&folder, apply);
            assert!(read(&folder).is_err());
        }
        let (folder, _) = completed();
        let digest = st::sha256_hex(b"image");
        fs::write(folder.path().join(OUTPUT).join(IMAGES).join(digest), "x").unwrap();
        assert!(read(&folder).is_err());
        let (folder, _) = completed();
        fs::write(folder.path().join(OUTPUT).join("render_plan.json"), "{").unwrap();
        assert!(read(&folder).is_err());
    }

    #[test]
    fn a_file_never_exceeds_its_budget() {
        let (folder, _) = completed();
        let mut budget = 3;
        assert_eq!(
            read_file(folder.path(), "rows.parquet", &mut budget),
            Err("a file is too large")
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_anywhere_in_a_path() {
        use std::os::unix::fs::symlink;

        let (folder, _) = completed();
        let document = folder.path().join(OUTPUT).join("render_plan.json");
        fs::rename(&document, folder.path().join("moved")).unwrap();
        symlink(folder.path().join("moved"), &document).unwrap();
        assert!(read(&folder).is_err());

        let (folder, _) = completed();
        let output = folder.path().join(OUTPUT);
        fs::rename(&output, folder.path().join("moved")).unwrap();
        symlink(folder.path().join("moved"), &output).unwrap();
        assert!(read(&folder).is_err());
    }

    #[test]
    fn failures_keep_their_code_unless_they_are_malformed() {
        let folder = TempDir::new().unwrap();
        fs::create_dir(folder.path().join(OUTPUT)).unwrap();
        let error = ServiceError::new("Wrong file.", 422, "INVALID_MIGRATION_INPUT");
        write_failure(folder.path(), &error).unwrap();
        let found = read_failure(folder.path());
        assert_eq!(
            (found.message, found.status, found.code),
            (error.message, error.status, error.code)
        );
        for raw in [
            r#"{"message":"m","status":200,"code":"A"}"#,
            r#"{"message":"m","status":422,"code":"a b"}"#,
            "{",
        ] {
            fs::write(folder.path().join(OUTPUT).join(FAILURE), raw).unwrap();
            assert_eq!(read_failure(folder.path()).code, "IMPORT_PROCESS_FAILED");
        }
    }
}
