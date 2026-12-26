use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::compile::{CompiledMotion, compile_motion, snapshot_hash, spec_hash};
use crate::errors::{MISSING_JOB, denied, from_io, invalid, unavailable};
use crate::paths::{
    file_hash, is_file, is_symlink, is_within, list_files, relative_key, remove_tree, resolve,
    same_path, write_text,
};
use crate::pyjson::{Layout, Node};
use crate::snapshot::AnalysisSnapshot;
use crate::spec::MotionSpec;
use crate::worker::{JobEntry, MotionWorker, PreparedMotion, State, status_of};
use dataviz_service_core::{ServiceError, ServiceResult};

const RESERVED: [&str; 9] = [
    "engine",
    "engine.exe",
    "target",
    "out.mp4",
    "inspection.json",
    "render.json",
    "state.json",
    "state.tmp",
    "build.log",
];
const CONTROLLED_FOLDERS: [&str; 2] = ["src", "media"];
const OUTPUTS: [&str; 4] = ["target", "out.mp4", "inspection.json", "render.json"];

struct PreparingSlot {
    state: Arc<tokio::sync::Mutex<State>>,
    preparing: Arc<AtomicUsize>,
    job_id: String,
    unfinished: Option<PathBuf>,
}

impl Drop for PreparingSlot {
    fn drop(&mut self) {
        self.preparing.fetch_sub(1, Ordering::SeqCst);
        if let Some(directory) = self.unfinished.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let state = Arc::clone(&self.state);
            let job_id = std::mem::take(&mut self.job_id);
            drop(runtime.spawn(async move {
                discard_job(&state, &directory, &job_id).await;
            }));
        }
    }
}

async fn discard_job(state: &tokio::sync::Mutex<State>, directory: &Path, job_id: &str) {
    let mut state = state.lock().await;
    let _ = remove_tree(directory).await;
    state.jobs.remove(job_id);
    state.results.remove(job_id);
    state.order.retain(|id| id != job_id);
}

fn is_job_id(job_id: &str) -> bool {
    job_id.len() == 32
        && job_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn lower_extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

async fn load_state(
    directory: &Path,
) -> Option<(
    AnalysisSnapshot,
    BTreeMap<String, String>,
    Map<String, Value>,
)> {
    let text = tokio::fs::read_to_string(directory.join("state.json"))
        .await
        .ok()?;
    let Value::Object(state) = serde_json::from_str(&text).ok()? else {
        return None;
    };
    let snapshot = AnalysisSnapshot::from_value(state.get("snapshot")?).ok()?;
    let hashes = state
        .get("hashes")?
        .as_object()?
        .iter()
        .map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect::<Option<BTreeMap<_, _>>>()?;
    let Value::Object(result) = state.get("result")? else {
        return None;
    };
    status_of(result)?;
    Some((snapshot, hashes, result.clone()))
}

impl MotionWorker {
    pub(crate) async fn persist(&self, job_id: &str) -> ServiceResult<()> {
        let _serialized = self.persistence.lock().await;
        let (directory, text) = {
            let state = self.state.lock().await;
            let job = state.jobs.get(job_id).ok_or_else(|| invalid(MISSING_JOB))?;
            let result = state
                .results
                .get(job_id)
                .ok_or_else(|| invalid(MISSING_JOB))?;
            let document = Node::Object(vec![
                ("snapshot".to_owned(), job.snapshot.node()),
                (
                    "hashes".to_owned(),
                    Node::Object(
                        job.hashes
                            .iter()
                            .map(|(key, value)| (key.clone(), Node::text(value.clone())))
                            .collect(),
                    ),
                ),
                (
                    "result".to_owned(),
                    Node::from_map(result)
                        .ok_or_else(|| ServiceError::internal("job state is not closed JSON"))?,
                ),
            ]);
            (
                job.prepared.directory.clone(),
                document.render(Layout::PYTHON),
            )
        };
        write_text(&directory.join("state.tmp"), &text).await?;
        tokio::fs::rename(directory.join("state.tmp"), directory.join("state.json"))
            .await
            .map_err(from_io)
    }

    pub(crate) async fn recover(&self) {
        let Ok(mut entries) = tokio::fs::read_dir(&self.root).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let job_id = entry.file_name().to_string_lossy().into_owned();
            if !is_job_id(&job_id) {
                continue;
            }
            let directory = entry.path();
            if is_symlink(&directory).await
                || !is_within(&resolve(&directory.join("state.json")).await, &self.root)
            {
                continue;
            }
            let Some((snapshot, hashes, mut result)) = load_state(&directory).await else {
                continue;
            };
            let interrupted = matches!(
                status_of(&result),
                Some("building" | "inspecting" | "rendering")
            );
            if interrupted {
                result.insert("status".into(), Value::String("interrupted".into()));
                result.insert("render_verified".into(), Value::Bool(false));
            }
            let prepared = PreparedMotion {
                job_id: job_id.clone(),
                directory: directory.clone(),
                snapshot_id: snapshot.snapshot_id.clone(),
                snapshot_hash: snapshot_hash(&snapshot),
            };
            {
                let mut state = self.state.lock().await;
                if !state.jobs.contains_key(&job_id) {
                    state.order.push(job_id.clone());
                }
                state.jobs.insert(
                    job_id.clone(),
                    JobEntry {
                        prepared,
                        snapshot: Arc::new(snapshot),
                        hashes,
                    },
                );
                state.results.insert(job_id.clone(), result);
            }
            if interrupted {
                let _ = self.persist(&job_id).await;
            }
        }
    }

    pub(crate) async fn prune(&self, state: &mut State, reserve: bool) {
        let now = self.now();
        let executing = self.executing.lock().await.clone();
        let mut order = state.order.clone();
        order.sort_by_key(|job_id| state.jobs.get(job_id).map(|job| job.snapshot.expires_at));
        for job_id in order {
            let Some(job) = state.jobs.get(&job_id) else {
                continue;
            };
            if state.claimed.contains(&job_id) || executing.contains(&job_id) {
                continue;
            }
            let Some(result) = state.results.get(&job_id) else {
                continue;
            };
            let status = status_of(result).unwrap_or("");
            let terminal = matches!(status, "completed" | "cancelled" | "failed" | "interrupted");
            if status != "prepared" && !terminal {
                continue;
            }
            let occupied = state.jobs.len() + state.preparing.load(Ordering::SeqCst);
            let full = occupied + usize::from(reserve) > self.max_jobs;
            let expired = job.snapshot.expires_at.as_chrono() <= now;
            if !expired && !(terminal && full) {
                continue;
            }
            let directory = job.prepared.directory.clone();
            if is_symlink(&directory).await
                || !same_path(&resolve(&directory).await, &self.root.join(&job_id))
            {
                continue;
            }
            if remove_tree(&directory).await.is_err() {
                continue;
            }
            state.jobs.remove(&job_id);
            state.results.remove(&job_id);
            state.order.retain(|id| id != &job_id);
        }
    }

    pub async fn prepare(
        &self,
        spec: &MotionSpec,
        snapshot: &AnalysisSnapshot,
        principal_id: Option<&str>,
    ) -> ServiceResult<PreparedMotion> {
        let job_id = Uuid::new_v4().simple().to_string();
        let directory = self.root.join(&job_id);
        let mut slot = {
            let mut state = self.state.lock().await;
            self.prune(&mut state, true).await;
            if state.jobs.len() + state.preparing.load(Ordering::SeqCst) >= self.max_jobs {
                return Err(unavailable("límite de trabajos Motion alcanzado"));
            }
            state.preparing.fetch_add(1, Ordering::SeqCst);
            PreparingSlot {
                state: Arc::clone(&self.state),
                preparing: Arc::clone(&state.preparing),
                job_id: job_id.clone(),
                unfinished: None,
            }
        };
        let outcome = async {
            self.check_snapshot(snapshot).await?;
            tokio::fs::create_dir_all(&self.root)
                .await
                .map_err(from_io)?;
            tokio::fs::create_dir(&directory).await.map_err(from_io)?;
            slot.unfinished = Some(directory.clone());
            self.prepare_bundle(&directory, spec, snapshot.clone(), principal_id)
                .await
        }
        .await;
        if outcome.is_err() && slot.unfinished.is_some() {
            discard_job(&self.state, &directory, &job_id).await;
        }
        slot.unfinished = None;
        outcome
    }

    async fn prepare_bundle(
        &self,
        directory: &Path,
        spec: &MotionSpec,
        snapshot: AnalysisSnapshot,
        principal_id: Option<&str>,
    ) -> ServiceResult<PreparedMotion> {
        let font_suffix = lower_extension(&self.font_file);
        if !matches!(font_suffix.as_str(), "ttf" | "otf") || !is_file(&self.font_file).await {
            return Err(unavailable(
                "el worker necesita una fuente local TTF/OTF configurada",
            ));
        }
        let compiled: CompiledMotion = compile_motion(spec, &snapshot, &self.font_family)?;
        let job_id = directory
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid(MISSING_JOB))?
            .to_owned();
        tokio::fs::create_dir(directory.join("src"))
            .await
            .map_err(from_io)?;
        tokio::fs::create_dir(directory.join("media"))
            .await
            .map_err(from_io)?;
        write_text(&directory.join("Cargo.toml"), &compiled.cargo_toml).await?;
        write_text(
            &directory.join("src").join("main.rs"),
            &compiled.rust_source,
        )
        .await?;
        write_text(&directory.join("captions.vtt"), &compiled.captions_vtt).await?;
        write_text(&directory.join("motion.json"), &spec.to_json_pretty()).await?;
        write_text(&directory.join("manifest.json"), &compiled.manifest_json).await?;
        let font = directory.join("media").join(format!("font.{font_suffix}"));
        tokio::fs::copy(&self.font_file, font)
            .await
            .map_err(from_io)?;
        if let Some(cargo_lock) = &self.cargo_lock {
            if !is_file(cargo_lock).await {
                return Err(unavailable("Cargo.lock configurado no existe"));
            }
            tokio::fs::copy(cargo_lock, directory.join("Cargo.lock"))
                .await
                .map_err(from_io)?;
        }
        let mut hashes = BTreeMap::new();
        for path in list_files(directory).await {
            let key = relative_key(&path, directory)
                .ok_or_else(|| ServiceError::internal("bundle path escapes the job directory"))?;
            hashes.insert(key, file_hash(&path).await?);
        }
        let prepared = PreparedMotion {
            job_id: job_id.clone(),
            directory: directory.to_path_buf(),
            snapshot_id: snapshot.snapshot_id.clone(),
            snapshot_hash: snapshot_hash(&snapshot),
        };
        let mut result = Map::new();
        result.insert("job_id".into(), Value::String(job_id.clone()));
        result.insert(
            "principal_id".into(),
            principal_id.map_or(Value::Null, |id| Value::String(id.to_owned())),
        );
        result.insert("spec_hash".into(), Value::String(spec_hash(spec)));
        result.insert("status".into(), Value::String("prepared".into()));
        result.insert("attempts".into(), Value::from(0));
        {
            let mut state = self.state.lock().await;
            state.jobs.insert(
                job_id.clone(),
                JobEntry {
                    prepared: prepared.clone(),
                    snapshot: Arc::new(snapshot),
                    hashes,
                },
            );
            state.order.push(job_id.clone());
            state.results.insert(job_id.clone(), result);
        }
        self.persist(&job_id).await?;
        Ok(prepared)
    }

    pub(crate) async fn job(
        &self,
        job_id: &str,
    ) -> ServiceResult<(PreparedMotion, Arc<AnalysisSnapshot>)> {
        let (prepared, snapshot, hashes) = {
            let state = self.state.lock().await;
            state
                .jobs
                .get(job_id)
                .map(|job| {
                    (
                        job.prepared.clone(),
                        job.snapshot.clone(),
                        job.hashes.clone(),
                    )
                })
                .ok_or_else(|| invalid(MISSING_JOB))?
        };
        self.validated_job(job_id, &prepared, &snapshot, &hashes)
            .await?;
        Ok((prepared, snapshot))
    }

    async fn validated_job(
        &self,
        job_id: &str,
        prepared: &PreparedMotion,
        snapshot: &AnalysisSnapshot,
        hashes: &BTreeMap<String, String>,
    ) -> ServiceResult<()> {
        let directory = &prepared.directory;
        let resolved = resolve(directory).await;
        if !same_path(&resolved, &self.root.join(job_id)) {
            return Err(denied("job fuera del sandbox"));
        }
        self.check_snapshot(snapshot).await?;
        for (relative, expected) in hashes {
            let path = directory.join(relative);
            if !is_within(&resolve(&path).await, &resolved) {
                return Err(denied("archivo fuera del sandbox"));
            }
            if !is_file(&path).await || file_hash(&path).await? != *expected {
                return Err(denied("bundle modificado después de prepararlo"));
            }
        }
        let mut allowed: HashSet<&str> = hashes.keys().map(String::as_str).collect();
        allowed.extend(RESERVED);
        let mut entries = tokio::fs::read_dir(directory).await.map_err(from_io)?;
        while let Some(entry) = entries.next_entry().await.map_err(from_io)? {
            let name = entry.file_name();
            let name = name.to_str();
            if !name
                .is_some_and(|name| allowed.contains(name) || CONTROLLED_FOLDERS.contains(&name))
            {
                return Err(denied("archivo ajeno al bundle controlado"));
            }
        }
        for folder in CONTROLLED_FOLDERS {
            let observed: BTreeSet<String> = list_files(&directory.join(folder))
                .await
                .iter()
                .filter_map(|path| relative_key(path, directory))
                .collect();
            let prefix = format!("{folder}/");
            let expected: BTreeSet<String> = hashes
                .keys()
                .filter(|relative| relative.starts_with(&prefix))
                .cloned()
                .collect();
            if observed != expected {
                return Err(denied("archivo ajeno a la plantilla controlada"));
            }
        }
        for output in OUTPUTS {
            if !is_within(&resolve(&directory.join(output)).await, &resolved) {
                return Err(denied("salida fuera del sandbox"));
            }
        }
        Ok(())
    }

    pub async fn get_snapshot(&self, job_id: &str) -> ServiceResult<AnalysisSnapshot> {
        let (_, snapshot) = self.job(job_id).await?;
        Ok((*snapshot).clone())
    }

    pub async fn get_output(&self, job_id: &str) -> ServiceResult<PathBuf> {
        let (prepared, _) = self.job(job_id).await?;
        let result = self
            .state
            .lock()
            .await
            .results
            .get(job_id)
            .cloned()
            .ok_or_else(|| invalid(MISSING_JOB))?;
        let output = prepared.directory.join("out.mp4");
        if status_of(&result) != Some("completed")
            || !crate::worker::truthy(result.get("render_verified"))
        {
            return Err(unavailable("el job no contiene un vídeo aprobado"));
        }
        let expected = result.get("output_sha256").and_then(Value::as_str);
        let mut modified = !is_file(&output).await;
        if !modified {
            let digest = file_hash(&output).await?;
            modified = Some(digest.as_str()) != expected;
        }
        if modified {
            return Err(denied("vídeo ausente o modificado"));
        }
        Ok(output)
    }

    pub async fn get_captions(&self, job_id: &str) -> ServiceResult<PathBuf> {
        let (prepared, _) = self.job(job_id).await?;
        Ok(prepared.directory.join("captions.vtt"))
    }

    pub async fn get_spec(&self, job_id: &str) -> ServiceResult<MotionSpec> {
        let (prepared, _) = self.job(job_id).await?;
        let bytes = tokio::fs::read(prepared.directory.join("motion.json"))
            .await
            .map_err(from_io)?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| invalid("motion.json is not valid JSON"))?;
        let spec = MotionSpec::from_value(&value)?;
        let expected = self
            .state
            .lock()
            .await
            .results
            .get(job_id)
            .and_then(|result| result.get("spec_hash"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if Some(spec_hash(&spec)) != expected {
            return Err(denied("La secuencia no corresponde al trabajo"));
        }
        Ok(spec)
    }

    pub async fn retry(&self, job_id: &str) -> ServiceResult<PreparedMotion> {
        let (_, snapshot) = self.job(job_id).await?;
        let status = self.status(job_id).await;
        if !matches!(
            status.as_deref(),
            Some("failed" | "cancelled" | "interrupted")
        ) {
            return Err(invalid(
                "retry requiere job fallido, cancelado o interrumpido",
            ));
        }
        let spec = self.get_spec(job_id).await?;
        self.regenerate(job_id, &spec, &snapshot).await
    }

    pub async fn regenerate(
        &self,
        job_id: &str,
        spec: &MotionSpec,
        snapshot: &AnalysisSnapshot,
    ) -> ServiceResult<PreparedMotion> {
        let (_, previous) = self.job(job_id).await?;
        if (snapshot.tenant_id.as_str(), snapshot.project_id.as_str())
            != (previous.tenant_id.as_str(), previous.project_id.as_str())
        {
            return Err(denied("no se puede regenerar entre proyectos"));
        }
        let principal_id = self
            .state
            .lock()
            .await
            .results
            .get(job_id)
            .and_then(|result| result.get("principal_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.prepare(spec, snapshot, principal_id.as_deref()).await
    }

    pub async fn metadata(&self, job_id: &str) -> ServiceResult<Value> {
        let (prepared, _) = self.job(job_id).await?;
        let result = self
            .state
            .lock()
            .await
            .results
            .get(job_id)
            .cloned()
            .unwrap_or_default();
        let text = match tokio::fs::read_to_string(prepared.directory.join("manifest.json")).await {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Err(invalid("manifest.json is not valid UTF-8"));
            }
            Err(error) => return Err(from_io(error)),
        };
        let Value::Object(mut merged) =
            serde_json::from_str(&text).map_err(|_| invalid("manifest.json is not valid JSON"))?
        else {
            return Err(invalid("manifest.json is not an object"));
        };
        for (key, value) in result {
            merged.insert(key, value);
        }
        Ok(Value::Object(merged))
    }
}
