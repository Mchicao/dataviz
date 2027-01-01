use crate::{
    Dataset, DatasetSnapshotStorage, PreparedSnapshot,
    errors::*,
    mapped::Map,
    model::*,
    relationships::{self, Plan},
    rls::Access,
    snapshots::Files,
    sql::{self, Bindings},
};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use duckdb::{Config, Connection, core::LogicalTypeId, params_from_iter};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::sync::Semaphore;

const MIB: u64 = 1 << 20;
#[derive(Clone, Debug)]
pub struct DuckDBLimits {
    pub memory_limit: String,
    pub threads: usize,
    pub deadline: Duration,
    pub max_result_rows: usize,
    pub max_concurrent_queries: usize,
    pub max_tenant_queries: usize,
    pub session_cache_bytes: u64,
    pub max_spill_bytes: u64,
}
fn resources() -> (usize, u64) {
    let cpu = std::thread::available_parallelism().map_or(1, usize::from);
    let ram = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|v| {
            v.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        })
        .map_or(4096 * MIB, |v| v.saturating_mul(1024));
    let bound = std::fs::read_to_string("/sys/fs/cgroup/memory.max")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(ram);
    (cpu, ram.min(bound))
}
fn memory(slots: usize, ram: u64, most: u64) -> String {
    format!(
        "{}MiB",
        (ram / 3 / (slots.max(1) as u64) / MIB).clamp(1, most)
    )
}
impl Default for DuckDBLimits {
    fn default() -> Self {
        let (cpu, ram) = resources();
        let slots = (cpu / 2).min((ram / (768 * MIB)) as usize).clamp(2, 16);
        Self {
            memory_limit: memory(slots, ram, 1024),
            threads: (cpu / 2).clamp(1, 6),
            deadline: Duration::from_secs(30),
            max_result_rows: 10000,
            max_concurrent_queries: slots,
            max_tenant_queries: slots / 2,
            session_cache_bytes: (ram / 16).min(1024 * MIB),
            max_spill_bytes: 1 << 30,
        }
    }
}
impl DuckDBLimits {
    pub fn one_at_a_time(&self) -> Self {
        Self {
            memory_limit: memory(1, resources().1, 4096),
            deadline: self.deadline.max(Duration::from_secs(60)),
            max_concurrent_queries: 1,
            max_tenant_queries: 1,
            session_cache_bytes: self.session_cache_bytes.max(1 << 30),
            max_spill_bytes: self.max_spill_bytes.max(8 << 30),
            ..self.clone()
        }
    }
    pub fn from_environment() -> ServiceResult<Self> {
        fn option<T: std::str::FromStr>(key: &str, default: T) -> ServiceResult<T> {
            match std::env::var(format!("DATAVIZ_DUCKDB_{key}")) {
                Ok(v) => v
                    .parse()
                    .map_err(|_| ServiceError::bad_request("Invalid DuckDB configuration")),
                Err(std::env::VarError::NotPresent) => Ok(default),
                Err(_) => Err(ServiceError::bad_request("Invalid DuckDB configuration")),
            }
        }
        let d = Self::default();
        let slots = option("MAX_CONCURRENT_QUERIES", d.max_concurrent_queries)?;
        let limits = Self {
            memory_limit: option("MEMORY_LIMIT", memory(slots, resources().1, 1024))?,
            threads: option("THREADS", d.threads)?,
            deadline: Duration::try_from_secs_f64(option("DEADLINE_SECONDS", 30.0)?).map_err(
                |_| {
                    ServiceError::bad_request("DuckDB deadline_seconds must be finite and positive")
                },
            )?,
            max_result_rows: option("MAX_RESULT_ROWS", d.max_result_rows)?,
            max_concurrent_queries: slots,
            max_tenant_queries: option("MAX_TENANT_QUERIES", (slots / 2).max(1))?,
            session_cache_bytes: option("SESSION_CACHE_BYTES", d.session_cache_bytes)?,
            max_spill_bytes: option("MAX_SPILL_BYTES", d.max_spill_bytes)?,
        };
        limits.validate()?;
        Ok(limits)
    }
    pub fn validate(&self) -> ServiceResult<()> {
        let s = self.memory_limit.to_ascii_lowercase();
        let i = s.bytes().take_while(u8::is_ascii_digit).count();
        if i == 0
            || s.starts_with('0')
            || !matches!(
                s[i..].trim_start(),
                "b" | "kb" | "kib" | "mb" | "mib" | "gb" | "gib" | "tb" | "tib"
            )
        {
            return Err(ServiceError::bad_request(
                "DuckDB memory_limit must be a positive byte size",
            ));
        }
        if self.deadline.is_zero() || Instant::now().checked_add(self.deadline).is_none() {
            return Err(ServiceError::bad_request(
                "DuckDB deadline_seconds must be finite and positive",
            ));
        }
        if [
            self.threads,
            self.max_result_rows,
            self.max_concurrent_queries,
            self.max_tenant_queries,
        ]
        .contains(&0)
            || self.max_concurrent_queries > Semaphore::MAX_PERMITS
            || self.threads > i32::MAX as usize
            || self.max_result_rows >= i64::MAX as usize
        {
            return Err(ServiceError::bad_request(
                "DuckDB threads, row and concurrency limits must be positive integers",
            ));
        }
        if self.max_tenant_queries > (self.max_concurrent_queries - 1).max(1) {
            return Err(ServiceError::bad_request(
                "DuckDB tenant concurrency must leave capacity for other tenants",
            ));
        }
        Ok(())
    }
}
struct Session {
    conn: Connection,
    _dir: TempDir,
    paths: Vec<PathBuf>,
    manifests: Vec<String>,
    tenant: String,
    cost: u64,
    maps: VecDeque<String>,
}
const MAX_MAPS: usize = 64;
#[derive(Default)]
struct Pool {
    idle: VecDeque<Session>,
    tenants: HashMap<String, Weak<Semaphore>>,
    generation: HashMap<String, u64>,
    closed: bool,
}
pub struct DuckDBQueryExecutor {
    limits: DuckDBLimits,
    work_dir: PathBuf,
    slots: Arc<Semaphore>,
    pool: Mutex<Pool>,
}
pub(crate) struct Work {
    pub tenant: String,
    pub model: Arc<SemanticModel>,
    pub principal: Option<Principal>,
    pub roles: BTreeSet<String>,
    pub plan: Plan,
    pub snapshots: Vec<PreparedSnapshot>,
    pub end: Instant,
}
const SLOW_STATEMENT: std::time::Duration = std::time::Duration::from_secs(5);

fn path_literal(p: &Path) -> ServiceResult<String> {
    let path = p
        .to_str()
        .filter(|s| !s.contains(['*', '?', '[', '\0']))
        .ok_or_else(invalid)?;
    Ok(format!("'{}'", path.replace('\'', "''")))
}
fn db(_: duckdb::Error) -> ServiceError {
    ServiceError::internal("DuckDB session configuration failed")
}
fn sql_error(e: duckdb::Error) -> ServiceError {
    let s = e.to_string();
    if s.contains("Out of Memory") || s.contains("memory limit") {
        return input("DuckDB memory limit exceeded");
    }
    if s.contains("Interrupt") {
        return deadline();
    }
    if s.contains(crate::context::TOO_MANY_COMBINATIONS) {
        return input(crate::context::TOO_MANY_COMBINATIONS);
    }
    if s.contains(crate::context::INVALID_PERIOD) {
        return ServiceError::new(
            crate::context::INVALID_PERIOD,
            422,
            "QUERY_INVALID_SHIFT_PERIOD",
        );
    }
    if s.contains("IO Error") {
        return material("Snapshot I/O failure.");
    }
    unsupported()
}
impl Session {
    fn preflight(
        executor: &DuckDBQueryExecutor,
        w: &Work,
        compiled: &Compiled,
    ) -> ServiceResult<Self> {
        let l = &executor.limits;
        let dir = crate::snapshots::private_directory(&executor.work_dir)?;
        let spill = dir.path().join("spill");
        let spill = spill.to_str().ok_or_else(invalid)?;
        let config = Config::default()
            .enable_autoload_extension(false)
            .map_err(db)?
            .max_memory(&l.memory_limit)
            .map_err(db)?
            .threads(l.threads as i64)
            .map_err(db)?
            .with("temp_directory", spill)
            .map_err(db)?
            .with("max_temp_directory_size", format!("{}B", l.max_spill_bytes))
            .map_err(db)?;
        let conn = Connection::open_in_memory_with_flags(config).map_err(db)?;
        conn.execute_batch("LOAD parquet; SET parquet_metadata_cache=true;")
            .map_err(db)?;
        if !cfg!(feature = "bundled-duckdb") {
            conn.execute_batch("SET TimeZone='UTC';").map_err(db)?;
        }
        for (i, source) in w.snapshots.iter().enumerate() {
            check(w.end)?;
            let mut cols = vec!["0::BIGINT AS __snapshot_row".to_owned()];
            for f in &source.manifest.schema {
                use crate::{PhysicalType as T, TimestampUnit};
                let ty = match f.physical_type {
                    T::Boolean => "BOOLEAN".to_owned(),
                    T::Int64 => "BIGINT".into(),
                    T::Float64 => "DOUBLE".into(),
                    T::String => "VARCHAR".into(),
                    T::Date => "DATE".into(),
                    T::Decimal => format!(
                        "DECIMAL({},{})",
                        f.precision.ok_or_else(invalid)?,
                        f.scale.ok_or_else(invalid)?
                    ),
                    T::Timestamp => format!(
                        "TIMESTAMP{}{}",
                        if f.timezone.is_some() { "TZ" } else { "" },
                        if f.time_unit == Some(TimestampUnit::Ns) {
                            "_NS"
                        } else {
                            ""
                        }
                    ),
                };
                cols.push(format!("NULL::{ty} AS {}", sql::ident(&f.name)?))
            }
            conn.execute_batch(&format!(
                "CREATE TEMP VIEW snapshot_rows_{i} AS SELECT {} WHERE FALSE",
                cols.join(",")
            ))
            .map_err(sql_error)?;
        }
        let mut session = Self {
            conn,
            _dir: dir,
            paths: Vec::new(),
            manifests: w
                .snapshots
                .iter()
                .map(|s| s.manifest_sha256.clone())
                .collect(),
            tenant: w.tenant.clone(),
            cost: 0,
            maps: VecDeque::new(),
        };
        session.fill(&compiled.maps)?;
        session
            .conn
            .prepare(&format!("EXPLAIN (FORMAT json) {}", compiled.statement))
            .map_err(sql_error)?
            .execute(params_from_iter(compiled.params.0.iter()))
            .map_err(sql_error)?;
        session.empty(0)?;
        Ok(session)
    }
    fn empty(&mut self, keep: usize) -> ServiceResult<()> {
        while self.maps.len() > keep {
            if let Some(name) = self.maps.pop_front() {
                self.conn
                    .execute_batch(&format!("DROP TABLE {name}"))
                    .map_err(sql_error)?;
            }
        }
        Ok(())
    }
    fn fill(&mut self, maps: &[Map]) -> ServiceResult<()> {
        for map in maps {
            if let Some(i) = self.maps.iter().position(|name| *name == map.name) {
                self.maps.remove(i);
            } else {
                self.conn
                    .prepare(&format!(
                        "CREATE TEMP TABLE {} AS {}",
                        map.name, map.statement
                    ))
                    .map_err(sql_error)?
                    .execute(params_from_iter(map.params.0.iter()))
                    .map_err(sql_error)?;
            }
            self.maps.push_back(map.name.clone());
        }
        self.empty(MAX_MAPS.max(maps.len()))
    }
    fn attach(
        mut self,
        w: &Work,
        files: &[Arc<Files>],
        paths: Vec<PathBuf>,
    ) -> ServiceResult<Self> {
        let conn = &self.conn;
        let allowed = paths
            .iter()
            .map(|p| path_literal(p))
            .collect::<ServiceResult<Vec<_>>>()?
            .join(",");
        conn.execute_batch(&format!("SET allowed_paths=[{allowed}]; SET enable_external_access=false; SET lock_configuration=true;")).map_err(db)?;
        for (i, (staged, source)) in files.iter().zip(&w.snapshots).enumerate() {
            let mut offset = 0;
            let mut parts = Vec::new();
            for (path, file) in staged.paths.iter().zip(&source.manifest.files) {
                check(w.end)?;
                let path = path_literal(path)?;
                parts.push(format!("SELECT * EXCLUDE(file_row_number),file_row_number + {offset} AS __snapshot_row FROM read_parquet({path},file_row_number=true,hive_partitioning=false)"));
                offset += file.rows;
            }
            conn.execute_batch(&format!(
                "CREATE OR REPLACE TEMP VIEW snapshot_rows_{i} AS {}",
                parts.join(" UNION ALL ")
            ))
            .map_err(sql_error)?;
        }
        self.paths = paths;
        Ok(self)
    }
    fn cost(&self, threads: usize) -> Option<u64> {
        let(used,spill):(i64,i64)=self.conn.query_row("SELECT CAST(sum(memory_usage_bytes) AS BIGINT), CAST(sum(temporary_storage_bytes) AS BIGINT) FROM duckdb_memory()",[],|row|Ok((row.get(0)?,row.get(1)?))).ok()?;
        if spill != 0 || used < 0 {
            return None;
        }
        (used as u64).checked_add((16 + 2 * threads as u64) * MIB)
    }
    fn run(&mut self, w: &Work, compiled: &Compiled, cap: usize) -> ServiceResult<Dataset> {
        for (test, message) in &compiled.checks {
            check(w.end)?;
            let mut stmt = self.conn.prepare(test).map_err(sql_error)?;
            let mut rows = stmt.query([]).map_err(sql_error)?;
            if rows.next().map_err(sql_error)?.is_some() {
                return Err(material(message));
            }
        }
        check(w.end)?;
        let q = &w.plan.query;
        let window = q.limit.unwrap_or(cap).min(cap);
        let stmt = format!(
            "{} LIMIT {} OFFSET {}",
            compiled.statement,
            window + 1,
            q.offset.unwrap_or_default().min(1usize << 62)
        );
        self.fill(&compiled.maps)?;
        let mut statement = self.conn.prepare(&stmt).map_err(sql_error)?;
        statement
            .execute(params_from_iter(compiled.params.0.iter()))
            .map_err(sql_error)?;
        let count = statement.column_count();
        if count != compiled.columns.len() {
            return Err(unsupported());
        }
        let huge = (0..count)
            .map(|i| statement.column_logical_type(i).id() == LogicalTypeId::Hugeint)
            .collect::<Vec<_>>();
        let mut rows = Vec::new();
        let mut total = 0;
        while let Some(batch) = statement.step().map_err(sql_error)? {
            let batch = arrow_array::RecordBatch::from(&batch);
            check(w.end)?;
            total += batch.num_rows();
            if total > cap && q.limit.is_none_or(|n| n > cap) {
                return Err(ServiceError::new(
                    format!("Query exceeds max_result_rows ({cap})."),
                    413,
                    "QUERY_RESULT_TOO_LARGE",
                ));
            }
            crate::arrow::append(&batch, &mut rows, &huge, window)?;
        }
        if total > window {
            rows.push(Vec::new())
        }
        let first = w.snapshots.first().ok_or_else(invalid)?;
        let name = if w.snapshots.len() > 1 || w.plan.context {
            &q.from_datasource
        } else {
            &first.dataset_name
        };
        Dataset {
            name: format!("{name}__result"),
            columns: compiled.columns.clone(),
            rows,
            window: None,
        }
        .window(q.limit, q.offset, cap)
    }
}
struct Compiled {
    statement: String,
    columns: Vec<String>,
    params: Bindings,
    maps: Vec<Map>,
    checks: Vec<(String, &'static str)>,
    without_lookups: Option<Plan>,
}
fn compile(w: &mut Work, max_bytes: u64, lookups: bool) -> ServiceResult<Compiled> {
    let access = Access {
        tenant: &w.tenant,
        principal: w.principal.as_ref(),
        roles: &w.roles,
    };
    access.check()?;
    if w.snapshots.len() != w.plan.owners.len() {
        return Err(invalid());
    }
    let mut bytes = 0u64;
    for (s, owner) in w.snapshots.iter().zip(&w.plan.owners) {
        if s.manifest.datasource != *owner {
            return Err(material("Snapshot binding identity mismatch."));
        }
        if !w.model.rls_intents.is_empty()
            && w.snapshots.len() == 1
            && !w.plan.context
            && s.dataset_name != *owner
        {
            return Err(denied("RLS requires the canonical dataset identity."));
        }
        let n = s
            .manifest
            .verify(&w.tenant, &s.manifest_sha256, max_bytes)?;
        bytes = bytes
            .checked_add(n)
            .filter(|v| *v <= max_bytes)
            .ok_or_else(|| {
                input("Relationship inputs exceed the combined snapshot byte budget.")
            })?;
    }
    let manifests = w
        .snapshots
        .iter()
        .map(|s| s.manifest.clone())
        .collect::<Vec<_>>();
    let mut params = Bindings::default();
    if !w.plan.parts.is_empty() {
        let (statement, columns, checks) =
            relationships::merge::compile(&mut w.plan, &w.model, &manifests, &access, &mut params)?;
        return Ok(Compiled {
            statement: params.keep_used(&statement),
            columns,
            params,
            maps: Vec::new(),
            checks,
            without_lookups: None,
        });
    }
    let original = w.plan.clone();
    let mut source =
        relationships::source(&mut w.plan, &w.model, &manifests, &access, &mut params)?;
    let statement = sql::compile(&w.plan, &w.model, &mut source, &mut params, lookups)?;
    Ok(Compiled {
        statement: params.keep_used(&statement.sql),
        columns: statement.names,
        params,
        maps: source.maps,
        checks: source.checks,
        without_lookups: statement.uses_lookups.then_some(original),
    })
}

impl DuckDBQueryExecutor {
    pub fn new(limits: DuckDBLimits, work_dir: PathBuf) -> ServiceResult<Self> {
        limits.validate()?;
        if work_dir.as_os_str().to_string_lossy().trim().is_empty() {
            return Err(ServiceError::bad_request(
                "DuckDB work directory is required",
            ));
        }
        Ok(Self {
            slots: Arc::new(Semaphore::new(limits.max_concurrent_queries)),
            limits,
            work_dir,
            pool: Mutex::default(),
        })
    }
    pub fn limits(&self) -> &DuckDBLimits {
        &self.limits
    }
    fn lock(&self) -> MutexGuard<'_, Pool> {
        self.pool.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub async fn close(self: &Arc<Self>) -> ServiceResult<()> {
        self.slots.close();
        let this = self.clone();
        blocking(move || {
            let idle = {
                let mut p = this.lock();
                p.closed = true;
                std::mem::take(&mut p.idle)
            };
            drop(idle);
            Ok(())
        })
        .await
    }
    pub async fn evict_tenant(self: &Arc<Self>, tenant: &str) -> ServiceResult<()> {
        let t = tenant.to_owned();
        let this = self.clone();
        blocking(move || {
            let mut p = this.lock();
            let g = p.generation.entry(t.clone()).or_default();
            *g = g.wrapping_add(1);
            p.idle.retain(|v| v.tenant != t);
            Ok(())
        })
        .await
    }
    pub(crate) async fn execute(
        self: &Arc<Self>,
        storage: &DatasetSnapshotStorage,
        mut work: Work,
    ) -> ServiceResult<Dataset> {
        let end = work.end;
        check(end)?;
        let cap = storage.max_snapshot_bytes();
        let (work, compiled) = blocking(move || {
            let compiled = compile(&mut work, cap, true)?;
            Ok((work, compiled))
        })
        .await?;
        let (tenant, generation) = {
            let mut p = self.lock();
            p.tenants.retain(|_, v| v.strong_count() > 0);
            let entry = p.tenants.entry(work.tenant.clone()).or_default();
            let gate = entry
                .upgrade()
                .unwrap_or_else(|| Arc::new(Semaphore::new(self.limits.max_tenant_queries)));
            *entry = Arc::downgrade(&gate);
            (
                gate,
                p.generation.get(&work.tenant).copied().unwrap_or_default(),
            )
        };
        let permits = tokio::time::timeout_at(end.into(), async {
            let local = tenant.acquire_owned().await.map_err(|_| deadline())?;
            let global = self
                .slots
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| deadline())?;
            Ok::<_, ServiceError>((local, global))
        })
        .await
        .map_err(|_| deadline())??;
        let epoch = storage.generation(&work.tenant).await?;
        let owner = work.tenant.clone();
        let cached = {
            let mut pool = self.lock();
            pool.idle
                .iter()
                .position(|s| {
                    s.tenant == work.tenant
                        && s.manifests
                            .iter()
                            .eq(work.snapshots.iter().map(|v| &v.manifest_sha256))
                })
                .and_then(|i| pool.idle.remove(i))
        };
        let (mut work, mut compiled, candidate) = if let Some(session) = cached {
            (work, compiled, session)
        } else {
            let engine = self.clone();
            blocking(move || {
                let candidate = Session::preflight(&engine, &work, &compiled)?;
                Ok((work, compiled, candidate))
            })
            .await?
        };
        let prepared = end.saturating_duration_since(std::time::Instant::now());
        let mut files = Vec::new();
        for snapshot in &work.snapshots {
            files.push(
                storage
                    .query_files(
                        &work.tenant,
                        &snapshot.manifest,
                        &snapshot.manifest_sha256,
                        end,
                    )
                    .await?,
            )
        }
        let this = self.clone();
        let result = blocking_while_awaited(end, move |watch| {
            let _permits = permits;
            check(end)?;
            let opened = end.saturating_duration_since(std::time::Instant::now());
            let paths = files
                .iter()
                .flat_map(|f| f.paths.iter().cloned())
                .collect::<Vec<_>>();
            let mut session = if candidate.paths == paths {
                candidate
            } else if candidate.paths.is_empty() {
                candidate.attach(&work, &files, paths)?
            } else {
                drop(candidate);
                Session::preflight(&this, &work, &compiled)?.attach(&work, &files, paths)?
            };
            let timer = watch.interrupt(session.conn.interrupt_handle());
            let max_rows = this.limits.max_result_rows;
            let mut result = session.run(&work, &compiled, max_rows);
            if result
                .as_ref()
                .is_err_and(|e| e.code == "UNSUPPORTED_QUERY")
                && let Some(plan) = compiled.without_lookups.take()
            {
                work.plan = plan;
                result = compile(&mut work, cap, false)
                    .and_then(|plain| session.run(&work, &plain, max_rows));
            }
            drop(timer);
            let left = end.saturating_duration_since(std::time::Instant::now());
            if opened.saturating_sub(left) > SLOW_STATEMENT {
                tracing::warn!(
                    datasource = work.plan.query.from_datasource,
                    tables = work.snapshots.len(),
                    rows = work
                        .snapshots
                        .iter()
                        .map(|snapshot| snapshot.manifest.total_rows)
                        .sum::<usize>(),
                    load_seconds = prepared.saturating_sub(opened).as_secs(),
                    run_seconds = opened.saturating_sub(left).as_secs(),
                    "duckdb_statement_slow"
                );
                tracing::trace!(statement = compiled.statement, "duckdb_statement");
            }
            check(end)?;
            let result = result?;
            let budget = this.limits.session_cache_bytes;
            if files.iter().all(|f| f.reusable())
                && let Some(cost) = session.cost(this.limits.threads).filter(|c| *c <= budget)
            {
                session.cost = cost;
                let mut pool = this.lock();
                if !pool.closed
                    && pool
                        .generation
                        .get(&work.tenant)
                        .copied()
                        .unwrap_or_default()
                        == generation
                {
                    while pool.idle.iter().map(|s| s.cost).sum::<u64>() > budget - cost {
                        pool.idle.pop_front();
                    }
                    pool.idle.push_back(session);
                }
            }
            drop(files);
            Ok(result)
        })
        .await?;
        if storage.generation(&owner).await? != epoch {
            self.evict_tenant(&owner).await?;
            return Err(changed("Snapshot cache generation changed."));
        }
        check(end)?;
        Ok(result)
    }
}

const INTERRUPT_AGAIN: Duration = Duration::from_millis(20);

struct Interrupting(tokio::task::JoinHandle<()>);
impl Drop for Interrupting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct QueryWatch {
    end: std::time::Instant,
    caller: tokio::sync::oneshot::Receiver<()>,
}
impl QueryWatch {
    fn interrupt(self, handle: Arc<duckdb::InterruptHandle>) -> Interrupting {
        Interrupting(tokio::spawn(async move {
            let _ = tokio::time::timeout_at(self.end.into(), self.caller).await;
            loop {
                handle.interrupt();
                tokio::time::sleep(INTERRUPT_AGAIN).await;
            }
        }))
    }
}

async fn blocking_while_awaited<T: Send + 'static>(
    end: std::time::Instant,
    work: impl FnOnce(QueryWatch) -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    let (_awaited, caller) = tokio::sync::oneshot::channel();
    blocking(move || work(QueryWatch { end, caller })).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_query_stops_when_its_caller_leaves_or_its_time_ends() {
        for (waits, allowed) in [(100, 60_000), (60_000, 100)] {
            let (report, stopped) = tokio::sync::oneshot::channel();
            let end = std::time::Instant::now() + Duration::from_millis(allowed);
            let query = blocking_while_awaited(end, move |watch| {
                let connection = Connection::open_in_memory().unwrap();
                let timer = watch.interrupt(connection.interrupt_handle());
                std::thread::sleep(Duration::from_millis(200));
                let slow =
                    "SELECT sum(sqrt(a.range + b.range)) FROM range(1000000) a, range(1000000) b";
                let outcome = connection.execute_batch(slow);
                drop(timer);
                report.send(outcome.is_err()).unwrap();
                Ok(())
            });
            let _ = tokio::time::timeout(Duration::from_millis(waits), query).await;
            let outcome = tokio::time::timeout(Duration::from_secs(10), stopped).await;
            assert!(outcome.unwrap().unwrap());
        }
    }
}
