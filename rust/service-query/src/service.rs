use crate::{
    Dataset, DatasetSnapshotStorage, DuckDBQueryExecutor, PreparedSnapshot, canonical_json,
    decode_dataset, digest,
    duckdb_executor::Work,
    errors::*,
    executor,
    manifest::manifest_from_dict,
    model::*,
    relationships,
    rls::{self, Access},
};
use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, Version};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
    time::Instant,
};

pub const QUERY_BATCH_LIMIT: usize = 32;

#[derive(Clone)]
pub struct BoundSnapshot {
    pub manifest: Value,
    pub manifest_sha256: String,
    pub dataset_name: String,
}
#[derive(Clone)]
pub struct SnapshotBinding {
    pub runtime_revision: String,
    pub checksum: Option<String>,
    pub dataset_binding_sha256: Option<String>,
    pub binding_identity: Value,
    pub snapshot: Option<BoundSnapshot>,
}
#[derive(Clone)]
pub struct VersionState {
    pub revision: Option<String>,
    pub readable: bool,
}
pub struct LoadedVersion {
    pub row: Value,
    model: OnceLock<ServiceResult<Arc<SemanticModel>>>,
}
impl LoadedVersion {
    pub fn new(row: Value) -> Self {
        Self {
            row,
            model: OnceLock::new(),
        }
    }
    async fn semantic(
        self: &Arc<Self>,
        p: Option<&Principal>,
    ) -> ServiceResult<Arc<SemanticModel>> {
        let model = match self.model.get() {
            Some(known) => known.clone()?,
            None => {
                let held = self.clone();
                blocking(move || {
                    held.model
                        .get_or_init(|| parse_model(&held.row).map(Arc::new))
                        .clone()
                })
                .await?
            }
        };
        check_model_access(&model, p)?;
        Ok(model)
    }
}
#[async_trait]
pub trait QueryReads: Send + Sync {
    async fn lifecycle_lease(&self, tenant_id: &str) -> ServiceResult<Box<dyn Send + Sync>>;
    async fn version_state(
        &self,
        tenant_id: &str,
        principal_id: &str,
        version_id: &str,
    ) -> ServiceResult<VersionState>;
    async fn query_version_row(
        &self,
        tenant_id: &str,
        version_id: &str,
        known_revision: Option<&str>,
    ) -> ServiceResult<Arc<LoadedVersion>>;
    async fn snapshot_query_metadata(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasource: &str,
        known_revision: Option<&str>,
    ) -> ServiceResult<Option<SnapshotBinding>>;
    async fn snapshot_query_metadata_batch(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasources: &[String],
        known_revision: Option<&str>,
    ) -> ServiceResult<Vec<ServiceResult<Option<SnapshotBinding>>>>;
    async fn query_dataset(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasource: &str,
        max_query_rows: usize,
    ) -> ServiceResult<Value>;
    async fn get_version(&self, tenant_id: &str, version_id: &str) -> ServiceResult<Version>;
    async fn authorization_grants(
        &self,
        tenant_id: &str,
        principal_id: &str,
        organization_id: &str,
        project_id: &str,
        version_id: &str,
    ) -> ServiceResult<BTreeSet<String>>;
    async fn runtime_revision(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<Option<String>>;
}
pub fn runtime_materialization_token(
    tenant: &str,
    version: &str,
    revision: &str,
) -> ServiceResult<String> {
    let mut encoded = String::from("[");
    for (i, s) in [tenant, version, revision].iter().enumerate() {
        if i > 0 {
            encoded.push_str(", ")
        }
        for c in serde_json::to_string(s)
            .map_err(|_| invalid())?
            .encode_utf16()
        {
            if c >= 127 {
                encoded.push_str(&format!("\\u{c:04x}"))
            } else if let Some(ch) = char::from_u32(u32::from(c)) {
                encoded.push(ch)
            }
        }
    }
    encoded.push(']');
    Ok(digest(encoded.as_bytes()))
}
fn parse_model(row: &Value) -> ServiceResult<SemanticModel> {
    let bad = || material("Persisted semantic model is invalid.");
    let raw = row.get("semantic_model").ok_or_else(bad)?;
    if raw.is_null() {
        return Ok(SemanticModel::default());
    }
    if !row["presentation_ir"].is_null() && !row["interaction_ir"].is_null() {
        let payload = json!({"semantic":raw,"presentation":row["presentation_ir"],"interaction":row["interaction_ir"]});
        if row["checksum"].as_str() != Some(digest(&canonical_json(&payload)?).as_str()) {
            return Err(material(
                "Persisted canonical version checksum does not match its three-IR content.",
            ));
        }
    }
    let model: SemanticModel = serde_json::from_value(raw.clone()).map_err(|_| bad())?;
    let mut entities = BTreeSet::new();
    let mut metrics = BTreeSet::new();
    let mut parameters = BTreeSet::new();
    if model.entities.iter().any(|entity| {
        let mut names = BTreeSet::new();
        entity.name.is_empty()
            || !entities.insert(&entity.name)
            || entity
                .fields
                .iter()
                .any(|f| f.name.is_empty() || !names.insert(&f.name))
    }) || model.metrics.iter().any(|m| !metrics.insert(&m.name))
        || model.parameters.iter().any(|p| !parameters.insert(&p.name))
    {
        return Err(bad());
    }
    Ok(model)
}
fn check_model_access(model: &SemanticModel, p: Option<&Principal>) -> ServiceResult<()> {
    if !model.rls_intents.is_empty() && p.is_none() {
        return Err(denied(
            "Semantic row-level security requires an authenticated principal.",
        ));
    }
    if model
        .rls_intents
        .iter()
        .any(|policy| model.entity(&policy.entity).is_none())
    {
        return Err(insecure());
    }
    Ok(())
}
fn revision_changed() -> ServiceError {
    changed("Dashboard materialization changed during the request.")
}
fn content_changed() -> ServiceError {
    changed("Dashboard version content or dataset binding changed during the request.")
}
fn verify_binding(expected: &Value, found: &SnapshotBinding) -> ServiceResult<()> {
    if expected["runtime_revision"] != found.runtime_revision {
        return Err(revision_changed());
    }
    if expected["checksum"].as_str() != found.checksum.as_deref()
        || expected["dataset_binding_sha256"].as_str() != found.dataset_binding_sha256.as_deref()
    {
        return Err(content_changed());
    }
    Ok(())
}
fn verify_version(expected: &Value, row: &Value) -> ServiceResult<()> {
    if row["runtime_revision"] != expected["runtime_revision"] {
        return Err(revision_changed());
    }
    if [
        "checksum",
        "dataset_binding_sha256",
        "semantic_model",
        "presentation_ir",
        "interaction_ir",
    ]
    .iter()
    .any(|k| row[*k] != expected[*k])
    {
        return Err(content_changed());
    }
    Ok(())
}
fn unknown_reference(q: &QuerySpec, model: &SemanticModel) -> Option<String> {
    let source = &q.from_datasource;
    let mut sources = std::iter::once(source).chain(&q.facts);
    if let Some(source) = sources.find(|name| model.entity(name).is_none()) {
        return Some(format!(
            "Data source '{source}' is not defined in the model."
        ));
    }
    let mut found = None;
    q.select
        .iter()
        .map(|item| &item.expression)
        .chain(q.filters.iter().chain(&q.selections).map(|p| &p.expression))
        .chain(&q.group_by)
        .chain(q.sort_by.iter().map(|key| &key.expression))
        .for_each(|expression| {
            expression.walk(&mut |e| {
                if found.is_some() {
                    return;
                }
                let name = &e.name;
                found = match e.kind.as_str() {
                    "field_ref" => {
                        let owner = if e.entity.is_empty() {
                            source
                        } else {
                            &e.entity
                        };
                        model
                            .entity(owner)
                            .is_none_or(|entity| entity.fields.iter().all(|f| f.name != *name))
                            .then(|| format!("Field '{name}' is not defined in '{owner}'."))
                    }
                    "measure_ref" => model
                        .metrics
                        .iter()
                        .all(|m| m.name != *name)
                        .then(|| format!("Measure '{name}' is not defined in the model.")),
                    "parameter_ref" => model
                        .parameters
                        .iter()
                        .all(|p| p.name != *name)
                        .then(|| format!("Parameter '{name}' is not defined in the model.")),
                    _ => None,
                };
            });
        });
    found
}
fn missing() -> ServiceError {
    ServiceError::new(
        "query datasource is not materialized",
        409,
        "RUNTIME_NOT_MATERIALIZED",
    )
}
fn metadata(tenant: &str, owner: &str, found: SnapshotBinding) -> ServiceResult<PreparedSnapshot> {
    let identity = &found.binding_identity;
    if !identity.is_array()
        || found.dataset_binding_sha256.as_deref()
            != Some(digest(&canonical_json(identity)?).as_str())
    {
        return Err(material("Version dataset binding digest mismatch."));
    }
    let snapshot = found.snapshot.ok_or_else(missing)?;
    let dataset_name = snapshot.dataset_name;
    let m = manifest_from_dict(snapshot.manifest)?;
    let hash = m.sha256()?;
    if m.datasource != owner
        || m.tenant_id != tenant
        || snapshot.manifest_sha256 != hash
        || !identity
            .as_array()
            .is_some_and(|a| a.contains(&json!([owner, hash, dataset_name])))
    {
        return Err(invalid());
    }
    Ok(PreparedSnapshot {
        manifest: m,
        manifest_key: format!("tenants/{tenant}/datasets/manifests/{hash}.json"),
        manifest_sha256: hash,
        dataset_name,
    })
}
pub struct QueryService {
    reads: Arc<dyn QueryReads>,
    storage: Option<DatasetSnapshotStorage>,
    pub(crate) duck: Arc<DuckDBQueryExecutor>,
    max_query_rows: usize,
}
struct Request<'a> {
    service: &'a QueryService,
    hidden: rls::HiddenEntities,
    needs_role: bool,
    tenant: &'a str,
    version: &'a str,
    principal: Option<&'a Principal>,
    version_row: &'a Value,
    model: Arc<SemanticModel>,
    roles: BTreeSet<String>,
    snapshots: BTreeMap<String, PreparedSnapshot>,
    legacy: Option<(String, Arc<Dataset>)>,
    anchor: NaiveDate,
    end: Instant,
}
impl QueryService {
    pub fn new(
        reads: Arc<dyn QueryReads>,
        storage: Option<DatasetSnapshotStorage>,
        duck: Arc<DuckDBQueryExecutor>,
        max_query_rows: usize,
    ) -> ServiceResult<Self> {
        if max_query_rows == 0 {
            return Err(ServiceError::bad_request("max_query_rows must be positive"));
        }
        Ok(Self {
            reads,
            storage,
            duck,
            max_query_rows,
        })
    }
    pub async fn get_query_semantic_model(
        &self,
        tenant: &str,
        version: &str,
        p: &Principal,
    ) -> ServiceResult<Option<Arc<SemanticModel>>> {
        let refused = || ServiceError::new("Version access denied.", 403, "ACCESS_DENIED");
        if p.tenant_id != tenant || p.is_expired(Utc::now()) {
            return Err(refused());
        }
        let state = self.reads.version_state(tenant, &p.id, version).await?;
        if !state.readable {
            return Err(refused());
        }
        let loaded = self
            .reads
            .query_version_row(tenant, version, state.revision.as_deref())
            .await?;
        let m = loaded.semantic(Some(p)).await?;
        Ok((!loaded.row["semantic_model"].is_null()).then_some(m))
    }
    async fn query_rls_roles(
        &self,
        t: &str,
        v: &str,
        m: &SemanticModel,
        p: Option<&Principal>,
    ) -> ServiceResult<BTreeSet<String>> {
        if !rls::uses_roles(m) {
            return Ok(BTreeSet::new());
        }
        let p = p.ok_or_else(insecure)?;
        let version = self.reads.get_version(t, v).await?;
        if version.id != v {
            return Err(insecure());
        }
        self.reads
            .authorization_grants(t, &p.id, t, &version.project_id, v)
            .await
    }
    pub async fn execute_query(
        &self,
        tenant: &str,
        version: &str,
        q: QuerySpec,
        p: Option<&Principal>,
        token: Option<&str>,
    ) -> ServiceResult<Dataset> {
        self.execute_query_batch(tenant, version, vec![q], p, token)
            .await?
            .pop()
            .ok_or_else(invalid)?
    }
    pub async fn execute_query_batch(
        &self,
        tenant: &str,
        version: &str,
        queries: Vec<QuerySpec>,
        p: Option<&Principal>,
        token: Option<&str>,
    ) -> ServiceResult<Vec<ServiceResult<Dataset>>> {
        if p.is_some_and(|p| p.tenant_id != tenant) {
            return Err(denied("RLS identity does not belong to the tenant."));
        }
        if !(1..=QUERY_BATCH_LIMIT).contains(&queries.len()) {
            return Err(ServiceError::bad_request("Invalid query batch size."));
        }
        let end = Instant::now()
            .checked_add(self.duck.limits().deadline)
            .ok_or_else(deadline)?;
        tokio::time::timeout_at(end.into(), async {
            let _lease = self.reads.lifecycle_lease(tenant).await?;
            let known = match p {
                Some(p) if p.is_expired(Utc::now()) => return Err(ServiceError::access_denied()),
                Some(p) => {
                    let state = self.reads.version_state(tenant, &p.id, version).await?;
                    if !state.readable {
                        return Err(ServiceError::access_denied());
                    }
                    state.revision
                }
                None => None,
            };
            let loaded = self
                .reads
                .query_version_row(tenant, version, known.as_deref())
                .await?;
            let revision = loaded.row["runtime_revision"]
                .as_str()
                .ok_or_else(invalid)?
                .to_owned();
            if let Some(token) = token
                && token != runtime_materialization_token(tenant, version, &revision)?
            {
                return Err(changed("Dashboard materialization is no longer current."));
            }
            let source = loaded.semantic(p).await?;
            let roles = self.query_rls_roles(tenant, version, &source, p).await?;
            let model = if source.rls_intents.is_empty() {
                source.clone()
            } else {
                Arc::new(rls::for_viewer(&source, &roles))
            };
            let hidden = rls::HiddenEntities::find(&source, &model, &roles);
            let mut request = Request {
                service: self,
                hidden,
                needs_role: false,
                tenant,
                version,
                principal: p,
                version_row: &loaded.row,
                model,
                roles,
                snapshots: BTreeMap::new(),
                legacy: None,
                anchor: Utc::now().date_naive(),
                end,
            };
            let mut results = Vec::new();
            for q in queries {
                check(end)?;
                let result = request.execute(q).await;
                if let Err(e) = &result
                    && matches!(
                        e.code.as_str(),
                        "RUNTIME_MATERIALIZATION_CHANGED"
                            | "INTERNAL_ERROR"
                            | "DATABASE_BUSY"
                            | "ACCESS_DENIED"
                            | "RESOURCE_NOT_FOUND"
                    )
                {
                    return Err(e.clone());
                }
                results.push(result)
            }
            check(end)?;
            if request.roles != self.query_rls_roles(tenant, version, &source, p).await? {
                return Err(denied("RLS roles changed during the request."));
            }
            let state = match p {
                Some(p) => self.reads.version_state(tenant, &p.id, version).await?,
                None => VersionState {
                    revision: self.reads.runtime_revision(tenant, version).await?,
                    readable: true,
                },
            };
            if state.revision.as_deref() != Some(revision.as_str()) {
                return Err(revision_changed());
            }
            if !state.readable || p.is_some_and(|p| p.is_expired(Utc::now())) {
                return Err(ServiceError::access_denied());
            }
            check(end)?;
            Ok(results)
        })
        .await
        .map_err(|_| deadline())?
    }
}
impl Request<'_> {
    async fn snapshot(&mut self, owner: &str) -> ServiceResult<PreparedSnapshot> {
        if let Some(s) = self.snapshots.get(owner) {
            return Ok(s.clone());
        }
        let found = self
            .service
            .reads
            .snapshot_query_metadata(
                self.tenant,
                self.version,
                owner,
                self.version_row["runtime_revision"].as_str(),
            )
            .await?;
        self.keep_snapshot(owner, found)
    }
    fn keep_snapshot(
        &mut self,
        owner: &str,
        found: Option<SnapshotBinding>,
    ) -> ServiceResult<PreparedSnapshot> {
        let found = found.ok_or_else(revision_changed)?;
        verify_binding(self.version_row, &found)?;
        let data = metadata(self.tenant, owner, found)?;
        self.snapshots.insert(owner.into(), data.clone());
        Ok(data)
    }
    async fn snapshots(&mut self, owners: &[String]) -> ServiceResult<Vec<PreparedSnapshot>> {
        let missing: Vec<String> = owners
            .iter()
            .filter(|owner| !self.snapshots.contains_key(*owner))
            .cloned()
            .collect();
        if missing.len() > 1 {
            check(self.end)?;
            let found = self
                .service
                .reads
                .snapshot_query_metadata_batch(
                    self.tenant,
                    self.version,
                    &missing,
                    self.version_row["runtime_revision"].as_str(),
                )
                .await?;
            if found.len() != missing.len() {
                return Err(invalid());
            }
            for (owner, found) in missing.iter().zip(found) {
                check(self.end)?;
                self.keep_snapshot(owner, found?)?;
            }
        }
        let mut snapshots = Vec::with_capacity(owners.len());
        for owner in owners {
            check(self.end)?;
            snapshots.push(self.snapshot(owner).await?);
        }
        Ok(snapshots)
    }
    async fn execute(&mut self, mut q: QuerySpec) -> ServiceResult<Dataset> {
        let asked = q.clone();
        let hidden = q.project_sort_keys(&self.model);
        self.needs_role = false;
        let result = self
            .run(q)
            .await
            .map(|data| data.without_last_columns(hidden));
        let data = result.map_err(|e| match e.code.as_str() {
            "BAD_REQUEST"
            | "UNSUPPORTED_QUERY"
            | "RUNTIME_MATERIALIZATION_ERROR"
            | "RUNTIME_MATERIALIZATION_CHANGED"
            | "RUNTIME_NOT_MATERIALIZED"
            | "SEMANTIC_RLS_UNAVAILABLE" => {
                unknown_reference(&asked, &self.model).map_or(e, ServiceError::bad_request)
            }
            _ => e,
        })?;
        if self.needs_role {
            return Err(role_required());
        }
        Ok(data)
    }
    async fn run(&mut self, mut q: QuerySpec) -> ServiceResult<Dataset> {
        let service = self.service;
        q.validate()?;
        q.expand_relative_dates(&self.model, self.anchor)?;
        relationships::ignore_one_way_filters(&self.model, &mut q);
        let model = self.model.clone();
        let candidate = q.clone();
        let (plan, model) = blocking(move || {
            let plan = relationships::plan(&model, candidate.clone())?;
            let split = plan.context || !plan.parts.is_empty();
            match relationships::with_derived(&model).filter(|_| split) {
                Some(derived) => Ok((relationships::plan(&derived, candidate)?, Arc::new(derived))),
                None => Ok((plan, model)),
            }
        })
        .await?;
        self.needs_role = self.hidden.need_a_role(&plan.owners);
        let moments = plan.compares_moments();
        let owner = q.from_datasource.clone();
        let max = service.max_query_rows;
        let cap = service.duck.limits().max_result_rows;
        let oversized = || {
            input(&format!(
                "Dataset '{owner}' exceeds the max_query_rows cap ({max})."
            ))
        };
        let data = if !self.version_row["dataset_binding_sha256"].is_null() {
            let storage = service
                .storage
                .as_ref()
                .ok_or_else(|| material("Relationships require immutable snapshot bindings."))?;
            let snapshots = self.snapshots(&plan.owners).await?;
            let first = snapshots.first().ok_or_else(invalid)?.clone();
            let is_plain = !plan.context && plan.along.is_none();
            let single = snapshots.len() == 1 && is_plain;
            let shadow =
                single && relationships::references_shadow(&q, &self.model, &first.manifest);
            let lookup = (snapshots.len() > 1 && is_plain && plan.blends.is_empty())
                .then(|| (plan.clone(), snapshots.clone()));
            let work = Work {
                tenant: self.tenant.into(),
                model,
                principal: self.principal.cloned(),
                roles: self.roles.clone(),
                plan,
                snapshots,
                end: self.end,
            };
            let result = if shadow {
                Err(unsupported())
            } else {
                service.duck.execute(storage, work).await
            };
            match result {
                Err(e) if e.code == "UNSUPPORTED_QUERY" && moments => return Err(e),
                Err(e) if e.code == "UNSUPPORTED_QUERY" => {
                    if let Some((plan, sources)) = lookup {
                        return self.execute_lookups(storage, plan, sources).await;
                    }
                    if !self.model.rls_intents.is_empty() {
                        return Err(insecure());
                    }
                    if !single {
                        return Err(e);
                    }
                    if first.manifest.total_rows > max {
                        return Err(oversized());
                    }
                    executor::affordable(&first.manifest)?;
                    storage
                        .load(
                            self.tenant,
                            &first.manifest,
                            &first.dataset_name,
                            &first.manifest_sha256,
                            true,
                        )
                        .await?
                }
                other => return other,
            }
        } else {
            if plan.owners.len() > 1 || plan.context || plan.along.is_some() {
                return Err(material(
                    "Relationships require immutable snapshot bindings.",
                ));
            }
            if let Some((_, data)) = self.legacy.as_ref().filter(|(name, _)| name == &owner) {
                data.clone()
            } else {
                let row = service
                    .reads
                    .query_dataset(self.tenant, self.version, &owner, max)
                    .await?;
                verify_version(self.version_row, &row)?;
                match row["status"].as_str() {
                    Some("missing") => return Err(missing()),
                    Some("oversized") => return Err(oversized()),
                    Some("ready") => (),
                    _ => {
                        return Err(material(
                            "Dataset has an invalid persisted materialization.",
                        ));
                    }
                }
                let mut row = row;
                let raw = row["dataset"].take();
                let name = owner.clone();
                let data = blocking(move || {
                    if !raw["name"].is_string()
                        || !raw["columns"].is_array()
                        || !raw["rows"].is_array()
                    {
                        return Err(material(
                            "Dataset has an invalid persisted materialization.",
                        ));
                    }
                    if raw["rows"].as_array().is_some_and(|rows| rows.len() > max) {
                        return Err(input("Persisted dataset exceeds the query input budget."));
                    }
                    decode_dataset(&raw, &name)
                        .map(Arc::new)
                        .map_err(|_| material("Dataset has an invalid persisted materialization."))
                })
                .await?;
                self.legacy = Some((owner.clone(), data.clone()));
                data
            }
        };
        let principal = self.principal.cloned();
        let roles = self.roles.clone();
        let tenant = self.tenant.to_owned();
        let model = self.model.clone();
        let end = self.end;
        blocking(move || {
            executor::execute(
                &q,
                &model,
                &data,
                &Access {
                    tenant: &tenant,
                    principal: principal.as_ref(),
                    roles: &roles,
                },
                cap,
                end,
            )
        })
        .await
    }
    async fn execute_lookups(
        &self,
        storage: &DatasetSnapshotStorage,
        plan: relationships::Plan,
        sources: Vec<PreparedSnapshot>,
    ) -> ServiceResult<Dataset> {
        let max = self.service.max_query_rows;
        let mut rows = 0usize;
        for source in &sources {
            let m = &source.manifest;
            if m.total_rows > max {
                return Err(input(&format!(
                    "Relationship input '{}' exceeds max_query_rows ({max}).",
                    m.datasource
                )));
            }
            rows = rows
                .checked_add(m.total_rows)
                .filter(|n| *n <= max)
                .ok_or_else(|| {
                    input("Relationship inputs exceed the combined max_query_rows budget.")
                })?;
        }
        let principal = self.principal.cloned();
        let roles = self.roles.clone();
        let model = self.model.clone();
        let tenant = self.tenant.to_owned();
        let end = self.end;
        let cap = self.service.duck.limits().max_result_rows;
        let mut datasets = BTreeMap::new();
        for source in sources {
            check(end)?;
            let m = source.manifest;
            let data = storage
                .load(&tenant, &m, &m.datasource, &source.manifest_sha256, true)
                .await?;
            datasets.insert(m.datasource, data);
        }
        blocking(move || {
            let access = Access {
                tenant: &tenant,
                principal: principal.as_ref(),
                roles: &roles,
            };
            relationships::lookup::execute(plan, &model, &datasets, &access, cap, end)
        })
        .await
    }
}
