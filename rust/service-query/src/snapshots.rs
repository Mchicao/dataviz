use crate::{Dataset, errors::*, manifest::*};
use dataviz_dataset_snapshot::{self as ds, PhysicalField};
use dataviz_service_core::{ServiceError, ServiceResult, SharedObjects};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Instant,
};
use tempfile::TempDir;
use tokio::sync::Mutex;
mod disk;

const MAX_SNAPSHOT_ROWS: usize = 50_000_000;

#[derive(Clone)]
pub struct SnapshotOptions {
    pub staging_directory: PathBuf,
    pub max_snapshot_bytes: u64,
    pub max_cache_bytes: u64,
    pub max_cache_entries: usize,
    pub max_disk_cache_bytes: u64,
    pub max_disk_cache_entries: usize,
    pub limits: ds::Limits,
}
impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            staging_directory: ".cache/dataset_snapshots".into(),
            max_snapshot_bytes: 1 << 30,
            max_cache_bytes: 64 << 20,
            max_cache_entries: 32,
            max_disk_cache_bytes: 4 << 30,
            max_disk_cache_entries: 1024,
            limits: ds::Limits {
                max_rows: MAX_SNAPSHOT_ROWS,
                ..Default::default()
            },
        }
    }
}
pub struct Files {
    _dir: Option<TempDir>,
    _lease: Option<std::fs::File>,
    pub paths: Vec<PathBuf>,
}
impl Files {
    pub(crate) fn reusable(&self) -> bool {
        self._lease.is_some()
    }
}
type Key = (String, String);
#[derive(Default)]
struct Cache {
    memory: VecDeque<(Key, Arc<Dataset>, u64, String)>,
    loads: HashMap<Key, Weak<Mutex<()>>>,
}
#[derive(Clone)]
pub struct DatasetSnapshotStorage {
    pub(crate) backend: SharedObjects,
    options: Arc<SnapshotOptions>,
    cache: Arc<Mutex<Cache>>,
}

fn snap_error(e: ds::SnapshotError) -> ServiceError {
    match e.kind {
        ds::ErrorKind::Budget => input(&e.message),
        _ => material("Invalid snapshot materialization."),
    }
}
pub(crate) async fn hash(path: &Path) -> ServiceResult<(String, u64)> {
    let path = path.to_owned();
    blocking(move || {
        let meta = std::fs::symlink_metadata(&path).map_err(io)?;
        if !meta.is_file() || meta.is_symlink() {
            return Err(invalid());
        }
        let mut file = std::fs::File::open(path).map_err(io)?;
        let mut buf = vec![0; 1024 * 1024];
        let mut hasher = Sha256::new();
        let mut total = 0;
        loop {
            let n = file.read(&mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64
        }
        Ok((hex::encode(hasher.finalize()), total))
    })
    .await
}
pub(crate) fn private_directory(root: &Path) -> ServiceResult<TempDir> {
    disk::create_directory(root)?;
    if std::fs::symlink_metadata(root).map_err(io)?.is_symlink() {
        return Err(invalid());
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("snapshot_");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(root).map_err(io)
}
pub(crate) async fn directory(root: PathBuf) -> ServiceResult<TempDir> {
    blocking(move || private_directory(&root)).await
}
fn check_contents(
    output: &Path,
    manifest: &DatasetManifest,
    paths: &[PathBuf],
    limits: &ds::Limits,
    deadline: &ds::Deadline,
) -> ServiceResult<()> {
    let files = paths
        .iter()
        .zip(&manifest.files)
        .map(|(path, f)| ds::LoadFileInput {
            path: path.clone(),
            bytes: f.bytes,
            rows: f.rows,
            sha256: f.sha256.clone(),
        })
        .collect::<Vec<_>>();
    ds::load_snapshot_internal(
        output,
        &manifest.schema,
        &manifest.logical_content_sha256,
        manifest.total_rows,
        &files,
        limits,
        deadline,
    )
    .map_err(snap_error)?;
    Ok(())
}

impl DatasetSnapshotStorage {
    pub fn new(backend: SharedObjects, mut options: SnapshotOptions) -> ServiceResult<Self> {
        if options.max_snapshot_bytes == 0
            || options.limits.batch_rows == 0
            || options.limits.deadline_ms == 0
            || options
                .staging_directory
                .as_os_str()
                .to_string_lossy()
                .trim()
                .is_empty()
        {
            return Err(ServiceError::bad_request(
                "Snapshot budgets must be positive",
            ));
        }
        options.limits.max_snapshot_bytes = options.max_snapshot_bytes;
        Ok(Self {
            backend,
            options: Arc::new(options),
            cache: Arc::default(),
        })
    }
    pub fn max_snapshot_bytes(&self) -> u64 {
        self.options.max_snapshot_bytes
    }
    pub async fn temp(&self) -> ServiceResult<TempDir> {
        directory(self.options.staging_directory.clone()).await
    }
    pub(crate) async fn verify(
        &self,
        key: &str,
        expected: &str,
        size: u64,
        path: &Path,
    ) -> ServiceResult<()> {
        let bytes = self.backend.download_to(key, path, size).await?;
        if bytes != size || hash(path).await? != (expected.to_owned(), size) {
            return Err(material("Dataset object integrity mismatch"));
        }
        Ok(())
    }
    pub async fn evict_tenant(&self, tenant: &str) -> ServiceResult<()> {
        let options = self.options.clone();
        let t = tenant.to_owned();
        blocking(move || disk::Index::open(&options, &t)?.revoke()).await?;
        let mut c = self.cache.lock().await;
        c.memory.retain(|(k, _, _, _)| k.0 != tenant);
        c.loads.retain(|k, _| k.0 != tenant);
        Ok(())
    }
    pub(crate) async fn generation(&self, tenant: &str) -> ServiceResult<String> {
        let options = self.options.clone();
        let t = tenant.to_owned();
        blocking(move || Ok(disk::Index::open(&options, &t)?.generation())).await
    }
    pub(crate) async fn query_files(
        &self,
        tenant: &str,
        m: &DatasetManifest,
        digest: &str,
        end: Instant,
    ) -> ServiceResult<Arc<Files>> {
        tokio::time::timeout_at(end.into(), self.stage(tenant, m, digest, true))
            .await
            .map_err(|_| deadline())?
    }
    pub async fn stage(
        &self,
        tenant: &str,
        m: &DatasetManifest,
        digest: &str,
        cache: bool,
    ) -> ServiceResult<Arc<Files>> {
        let bytes = m.verify(tenant, digest, self.max_snapshot_bytes())?;
        let key = (tenant.to_owned(), digest.to_owned());
        let lock = {
            let mut c = self.cache.lock().await;
            c.loads.retain(|_, l| l.strong_count() > 0);
            let entry = c.loads.entry(key).or_default();
            let lock = entry.upgrade().unwrap_or_default();
            *entry = Arc::downgrade(&lock);
            lock
        };
        let _guard = lock.lock().await;
        let o = &self.options;
        let reusable = cache && bytes <= o.max_disk_cache_bytes && o.max_disk_cache_entries > 0;
        let generation = if reusable {
            let (t, h, count, options) = (
                tenant.to_owned(),
                digest.to_owned(),
                m.files.len(),
                o.clone(),
            );
            let (generation, found) = blocking(move || {
                let index = disk::Index::open(&options, &t)?;
                Ok((index.generation(), index.get(&h, bytes, count)?))
            })
            .await?;
            if let Some(files) = found {
                return self.verified_files(files, m).await;
            }
            Some(generation)
        } else {
            None
        };
        let dir = self.temp().await?;
        let mut paths = Vec::new();
        for (i, f) in m.files.iter().enumerate() {
            let path = dir.path().join(format!("part-{i}.parquet"));
            self.verify(&f.reference, &f.sha256, f.bytes, &path).await?;
            paths.push(path);
        }
        let files = if let Some(generation) = generation {
            let (t, h, options) = (tenant.to_owned(), digest.to_owned(), o.clone());
            blocking(move || {
                let index = disk::Index::open(&options, &t)?;
                if index.generation() != generation {
                    return Err(changed("Snapshot cache generation changed."));
                }
                index.put(&options, &h, bytes, dir, paths)
            })
            .await?
        } else {
            Files {
                _dir: Some(dir),
                _lease: None,
                paths,
            }
        };
        self.verified_files(files, m).await
    }
    async fn verified_files(&self, files: Files, m: &DatasetManifest) -> ServiceResult<Arc<Files>> {
        if files.reusable() {
            for (path, reference) in files.paths.iter().zip(&m.files) {
                if hash(path).await? != (reference.sha256.clone(), reference.bytes) {
                    drop(files);
                    self.evict_tenant(&m.tenant_id).await?;
                    return Err(material("Dataset object integrity mismatch"));
                }
            }
        }
        let files = Arc::new(files);
        let staged = files.clone();
        let manifest = m.clone();
        blocking(move || crate::arrow::verify_schema(&staged.paths, &manifest)).await?;
        Ok(files)
    }
    async fn publish(
        &self,
        m: DatasetManifest,
        name: &str,
        dir: &Path,
    ) -> ServiceResult<PreparedSnapshot> {
        let manifest_sha256 = m.sha256()?;
        let manifest_key = format!("{}/manifests/{manifest_sha256}.json", prefix(&m.tenant_id)?);
        let body = canonical_json(&m)?;
        self.backend.put_if_absent(&manifest_key, &body).await?;
        self.verify(
            &manifest_key,
            &manifest_sha256,
            body.len() as u64,
            &dir.join("verify-manifest"),
        )
        .await?;
        Ok(PreparedSnapshot {
            manifest: m,
            manifest_sha256,
            manifest_key,
            dataset_name: name.into(),
        })
    }
    async fn resolve(
        &self,
        tenant: &str,
        source: &str,
        name: &str,
        logical: &str,
        dir: &Path,
    ) -> ServiceResult<PreparedSnapshot> {
        let p = prefix(tenant)?;
        let path = dir.join("logical.json");
        self.backend
            .download_to(&format!("{p}/logical/{logical}.json"), &path, 1 << 20)
            .await?;
        let mut m: DatasetManifest =
            serde_json::from_slice(&tokio::fs::read(path).await.map_err(io)?)
                .map_err(|_| invalid())?;
        if m.tenant_id != tenant || m.logical_content_sha256 != logical {
            return Err(material("Snapshot logical index identity mismatch"));
        }
        let digest = m.sha256()?;
        let key = format!("{p}/manifests/{digest}.json");
        self.verify(
            &key,
            &digest,
            canonical_json(&m)?.len() as u64,
            &dir.join("verify-manifest"),
        )
        .await?;
        self.verify_contents(tenant, &m, &digest).await?;
        if m.datasource != source {
            m.datasource = source.into();
            return self.publish(m, name, dir).await;
        }
        Ok(PreparedSnapshot {
            manifest: m,
            manifest_sha256: digest,
            manifest_key: key,
            dataset_name: name.into(),
        })
    }
    pub async fn prepare(
        &self,
        tenant: &str,
        source: &str,
        dataset: Dataset,
        schema: Option<Vec<PhysicalField>>,
    ) -> ServiceResult<PreparedSnapshot> {
        prefix(tenant)?;
        if source.is_empty() || dataset.name.is_empty() {
            return Err(invalid());
        }
        self.assert_publication_unfenced(tenant).await?;
        let dir = self.temp().await?;
        let name = dataset.name.clone();
        let limits = self.options.limits;
        let (dir, result) = blocking(move || {
            let deadline = ds::Deadline::start(limits.deadline_ms);
            if let Some(fields) = &schema {
                validate_schema(fields)?
            }
            if dataset.rows.len() > limits.max_rows || dataset.columns.len() > limits.max_columns {
                return Err(input("Dataset exceeds snapshot budget."));
            }
            let mut rows = Vec::new();
            for row in dataset.rows {
                deadline.check().map_err(snap_error)?;
                if row.len() != dataset.columns.len() {
                    return Err(invalid());
                }
                rows.push(
                    row.iter()
                        .map(|v| {
                            if let crate::Cell::Scalar(crate::Scalar::String(s))
                            | crate::Cell::Timestamp(s) = v
                                && s.len() > limits.max_cell_bytes
                            {
                                return Err(input("Cell exceeds snapshot budget."));
                            }
                            v.input()
                        })
                        .collect::<ServiceResult<Vec<_>>>()?,
                );
            }
            let r = ds::prepare_snapshot_internal(
                dir.path(),
                &dataset.columns,
                schema.as_deref(),
                &rows,
                &limits,
                &deadline,
            )
            .map_err(snap_error)?;
            Ok((dir, r))
        })
        .await?;
        self.publish_staged(tenant, source, name, dir, result).await
    }
    pub async fn prepare_parquet(
        &self,
        tenant: &str,
        source: &str,
        input: crate::ParquetDataset,
    ) -> ServiceResult<PreparedSnapshot> {
        prefix(tenant)?;
        if source.is_empty() || input.name.is_empty() {
            return Err(invalid());
        }
        self.assert_publication_unfenced(tenant).await?;
        let dir = self.temp().await?;
        let limits = self.options.limits;
        let (dir, name, result) = blocking(move || {
            let result = crate::ingest::stage(&input, dir.path(), &limits)?;
            Ok((dir, input.name, result))
        })
        .await?;
        self.publish_staged(tenant, source, name, dir, result).await
    }
    async fn publish_staged(
        &self,
        tenant: &str,
        source: &str,
        name: String,
        dir: TempDir,
        result: ds::PrepareResult,
    ) -> ServiceResult<PreparedSnapshot> {
        let p = prefix(tenant)?;
        self.assert_publication_unfenced(tenant).await?;
        let logical = result.logical_content_sha256;
        let index = format!("{p}/logical/{logical}.json");
        if self.backend.exists(&index).await? {
            return self
                .resolve(tenant, source, &name, &logical, dir.path())
                .await;
        }
        let sha = result.file_sha256;
        if !hash_valid(&sha) {
            return Err(invalid());
        }
        let reference = format!("{p}/blobs/sha256/{}/{sha}.parquet", &sha[..2]);
        let size = result.file_bytes;
        if size > self.options.max_snapshot_bytes {
            return Err(input("Dataset exceeds snapshot byte budget."));
        }
        self.backend
            .put_file_if_absent(&reference, &dir.path().join(result.file_name), size)
            .await?;
        let verify = dir.path().join("verify");
        self.verify(&reference, &sha, size, &verify).await?;
        let m = DatasetManifest {
            tenant_id: tenant.into(),
            datasource: source.into(),
            schema: result.schema,
            logical_content_sha256: logical.clone(),
            files: vec![DatasetFileReference {
                reference,
                sha256: sha,
                bytes: size,
                rows: result.row_count,
            }],
            total_rows: result.row_count,
            provenance_references: vec![],
            format_version: 1,
            encoding_version: 1,
            canonicalization_version: 1,
            format: "parquet".into(),
            codec: "zstd".into(),
        };
        let prepared = self.publish(m, &name, dir.path()).await?;
        let body = canonical_json(&prepared.manifest)?;
        if !self.backend.put_if_absent(&index, &body).await? {
            return self
                .resolve(tenant, source, &name, &logical, dir.path())
                .await;
        }
        self.verify(
            &index,
            &prepared.manifest_sha256,
            body.len() as u64,
            &verify,
        )
        .await?;
        Ok(prepared)
    }
    pub(crate) async fn verify_contents(
        &self,
        tenant: &str,
        manifest: &DatasetManifest,
        digest: &str,
    ) -> ServiceResult<()> {
        manifest.verify(tenant, digest, self.max_snapshot_bytes())?;
        let staged = self.stage(tenant, manifest, digest, false).await?;
        let output = self.temp().await?;
        let m = manifest.clone();
        let limits = self.options.limits;
        blocking(move || {
            let deadline = ds::Deadline::start(limits.deadline_ms);
            check_contents(output.path(), &m, &staged.paths, &limits, &deadline)
        })
        .await
    }
    pub async fn load(
        &self,
        tenant: &str,
        manifest: &DatasetManifest,
        name: &str,
        digest: &str,
        cache_files: bool,
    ) -> ServiceResult<Arc<Dataset>> {
        manifest.verify(tenant, digest, self.max_snapshot_bytes())?;
        let key = (tenant.to_owned(), digest.to_owned());
        let generation = if cache_files {
            self.generation(tenant).await?
        } else {
            String::new()
        };
        if cache_files {
            let mut c = self.cache.lock().await;
            if let Some(entry) = c
                .memory
                .iter()
                .position(|v| v.0 == key && v.1.name == name && v.3 == generation)
                .and_then(|i| c.memory.remove(i))
            {
                let data = entry.1.clone();
                c.memory.push_back(entry);
                return Ok(data);
            }
        }
        let staged = self.stage(tenant, manifest, digest, cache_files).await?;
        let output = self.temp().await?;
        let m = manifest.clone();
        let name = name.to_owned();
        let limits = self.options.limits;
        let (data, size) = blocking(move || {
            let deadline = ds::Deadline::start(limits.deadline_ms);
            check_contents(output.path(), &m, &staged.paths, &limits, &deadline)?;
            let (data, size) =
                crate::arrow::read_dataset(name, &m, &staged.paths, limits, &deadline)?;
            Ok((Arc::new(data), size))
        })
        .await?;
        let o = &self.options;
        if cache_files && o.max_cache_entries > 0 && size <= o.max_cache_bytes {
            let mut c = self.cache.lock().await;
            c.memory.retain(|v| v.0 != key);
            while c.memory.len() >= o.max_cache_entries
                || c.memory.iter().map(|v| v.2).sum::<u64>() > o.max_cache_bytes - size
            {
                c.memory.pop_front();
            }
            c.memory.push_back((key, data.clone(), size, generation));
        }
        Ok(data)
    }
}
