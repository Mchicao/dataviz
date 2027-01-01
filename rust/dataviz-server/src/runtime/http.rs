use super::*;
use chrono::Utc;
use dataviz_service_core::{Job, Project, UploadLink};
use std::{borrow::Cow, sync::atomic::Ordering};
use versions::VersionModel;

#[async_trait]
impl api::AuthorizationRepository for Runtime {
    async fn authorization_grants(
        &self,
        t: &str,
        p: &str,
        o: &str,
        project: Option<&str>,
        version: Option<&str>,
    ) -> ServiceResult<api::Grants> {
        self.store
            .authorization_grants(t, p, o, project, version)
            .await
    }
    fn has_issuer_scoped_grants(&self) -> bool {
        self.issuer_scoped.load(Ordering::Acquire)
    }
    fn mark_issuer_scoped(&self) {
        self.issuer_scoped.store(true, Ordering::Release)
    }
    async fn upsert_role_assignment(
        &self,
        a: &api::Assignment,
        role: api::Role,
    ) -> ServiceResult<()> {
        let role = match role {
            api::Role::Owner => "owner",
            api::Role::Editor => "editor",
            api::Role::Viewer => "viewer",
        };
        self.store
            .upsert_role_assignment(
                &a.tenant_id,
                &a.principal_id,
                a.scope.as_str(),
                &a.resource_id,
                role,
            )
            .await
    }
    async fn delete_role_assignment(&self, a: &api::Assignment) -> ServiceResult<()> {
        self.store
            .delete_role_assignment(
                &a.tenant_id,
                &a.principal_id,
                a.scope.as_str(),
                &a.resource_id,
            )
            .await
    }
    async fn upsert_permission_assignment(
        &self,
        a: &api::Assignment,
        permission: &str,
    ) -> ServiceResult<()> {
        self.store
            .upsert_permission_assignment(
                &a.tenant_id,
                &a.principal_id,
                a.scope.as_str(),
                &a.resource_id,
                permission,
            )
            .await
    }
    async fn delete_permission_assignment(
        &self,
        a: &api::Assignment,
        permission: &str,
    ) -> ServiceResult<()> {
        self.store
            .delete_permission_assignment(
                &a.tenant_id,
                &a.principal_id,
                a.scope.as_str(),
                &a.resource_id,
                permission,
            )
            .await
    }
}

fn query(raw: Value) -> ServiceResult<q::QuerySpec> {
    serde_json::from_value(raw)
        .map_err(|_| ServiceError::new("Invalid query", 400, "INVALID_QUERY"))
}

#[async_trait]
impl api::QueryPlanner for Runtime {
    async fn plan(&self, raw: Value) -> ServiceResult<Value> {
        blocking(move || value(q::plan_query(query(raw)?, &q::QueryPolicy::default())?.query)).await
    }
}

fn dataset(data: q::Dataset) -> ServiceResult<Value> {
    let mut rows = Vec::with_capacity(data.rows.len());
    for row in data.rows {
        if row.len() != data.columns.len() {
            return Err(st::runtime_materialization("Invalid dataset row."));
        }
        let mut values = serde_json::Map::with_capacity(row.len());
        for (column, cell) in data.columns.iter().zip(row) {
            let v = match cell {
                q::Cell::Scalar(q::Scalar::Decimal(d)) => {
                    d.to_f64().map_or(Value::Null, |n| json!(n))
                }
                q::Cell::Scalar(q::Scalar::String(s)) | q::Cell::Timestamp(s) => Value::String(s),
                other => other.value()?,
            };
            values.insert(column.clone(), v);
        }
        rows.push(Value::Object(values));
    }
    let mut result = json!({"name":data.name,"columns":data.columns});
    result["rows"] = Value::Array(rows);
    if let Some(w) = data.window {
        result["has_more"] = json!(w.has_more);
        result["total_rows"] = json!(w.total);
    }
    Ok(result)
}

fn deadline() -> ServiceError {
    ServiceError::new("Query deadline exceeded.", 504, "QUERY_DEADLINE_EXCEEDED")
}
fn changed() -> ServiceError {
    st::runtime_changed("Dashboard materialization is no longer current.")
}

struct Delivery {
    runtime: Runtime,
    principal: Principal,
    version: String,
    model: Arc<VersionModel>,
    roles: BTreeSet<String>,
    revision: String,
    token: String,
}
impl Delivery {
    async fn validate(&self) -> ServiceResult<()> {
        let t = &self.principal.tenant_id;
        let observed = self
            .runtime
            .ensure_access(t, &self.version, &self.principal)
            .await?;
        self.runtime
            .store
            .validate_query_delivery(
                t,
                &self.version,
                Some(&self.principal),
                self.model.authored.as_ref(),
                &self.roles,
                st::DeliveredRevision {
                    expected: &self.revision,
                    observed: &observed,
                },
            )
            .await
    }
}
impl Runtime {
    async fn ensure_access(&self, t: &str, v: &str, p: &Principal) -> ServiceResult<String> {
        st::assert_rls_identity(t, Some(p))?;
        if p.is_expired(Utc::now()) {
            return Err(ServiceError::access_denied());
        }
        let state = self.store.version_state(t, &p.id, v).await?;
        state
            .revision
            .filter(|_| state.readable)
            .ok_or_else(ServiceError::access_denied)
    }
    async fn current_delivery(
        &self,
        p: &Principal,
        v: &str,
        revision: String,
    ) -> ServiceResult<Delivery> {
        let t = &p.tenant_id;
        if let Some(model) = self.versions.get(t, v, &revision) {
            return self.deliver(p, v, revision, model).await;
        }
        let version = self.store.query_version_row(t, v).await?;
        self.delivery(p, v, Cow::Owned(version)).await
    }
    async fn delivery(
        &self,
        p: &Principal,
        v: &str,
        version: Cow<'_, st::QueryVersion>,
    ) -> ServiceResult<Delivery> {
        let revision = version.runtime_revision.clone();
        let model = match self.versions.get(&p.tenant_id, v, &revision) {
            Some(model) => model,
            None => {
                let source = version.semantic_model.as_ref();
                let weight = 2 * source.map_or(0, st::document_weight);
                let version = version.into_owned();
                let model = st::load_semantic_model_for_analytics(version, Some(p)).await?;
                let model = Arc::new(VersionModel::new(model));
                let (revision, kept) = (revision.clone(), model.clone());
                self.versions.put(&p.tenant_id, v, revision, weight, kept);
                model
            }
        };
        self.deliver(p, v, revision, model).await
    }
    async fn deliver(
        &self,
        p: &Principal,
        v: &str,
        revision: String,
        model: Arc<VersionModel>,
    ) -> ServiceResult<Delivery> {
        let token = q::runtime_materialization_token(&p.tenant_id, v, &revision)?;
        let roles = self
            .store
            .query_rls_roles(&p.tenant_id, v, model.authored.as_ref(), Some(p))
            .await?;
        Ok(Delivery {
            runtime: self.clone(),
            principal: p.clone(),
            version: v.into(),
            model,
            roles,
            revision,
            token,
        })
    }
    pub async fn execute_secured_query(
        &self,
        tenant_id: &str,
        version_id: &str,
        raw: &Value,
        principal: &Principal,
    ) -> ServiceResult<Value> {
        let planned = api::QueryPlanner::plan(self, raw.clone()).await?;
        api::RuntimeStore::execute_query(self, tenant_id, version_id, planned, principal, None)
            .await
    }
}

#[async_trait]
impl api::RuntimeStore for Runtime {
    async fn check_scoped_write(&self, receipt: &api::WriteReceipt) -> ServiceResult<bool> {
        self.store.check_write(receipt).await?;
        Ok(true)
    }
    async fn reserve_write(&self, receipt: &api::WriteReceipt) -> ServiceResult<i64> {
        self.store.reserve_write(receipt).await
    }
    async fn finish_write(
        &self,
        receipt: &api::WriteReceipt,
        attempt: i64,
        completed: bool,
    ) -> ServiceResult<()> {
        self.store.finish_write(receipt, attempt, completed).await
    }
    async fn ready(&self) -> ServiceResult<bool> {
        self.store.ready().await
    }
    async fn tenant_active(&self, tenant_id: &str) -> ServiceResult<bool> {
        let row = self
            .store
            .database()
            .tenant_row(
                tenant_id,
                "SELECT id FROM tenants WHERE id=$1 AND status='active'",
                &[&tenant_id],
            )
            .await?;
        Ok(row.is_some())
    }
    async fn consume_api_request(&self, t: &str, p: &str, n: usize) -> ServiceResult<()> {
        self.store
            .consume_api_request(t, p, i64::try_from(n).map_err(ServiceError::internal)?)
            .await
    }
    async fn can_read_version(&self, t: &str, p: &str, v: &str) -> ServiceResult<bool> {
        self.store.can_read_version(t, p, v).await
    }
    async fn can_read_drafts(&self, t: &str, p: &str, project: &str) -> ServiceResult<bool> {
        self.store.can_read_drafts(t, p, project).await
    }
    async fn can_run_version_jobs(
        &self,
        t: &str,
        p: &str,
        project: &str,
        v: &str,
    ) -> ServiceResult<bool> {
        self.store.can_run_version_jobs(t, p, project, v).await
    }
    async fn get_project(&self, t: &str, project: &str) -> ServiceResult<Project> {
        self.store.get_project(t, project).await
    }
    async fn published_version_id(&self, t: &str, project: &str) -> ServiceResult<Option<String>> {
        self.store.published_version_id(t, project).await
    }
    async fn create_upload_link(
        &self,
        p: &Principal,
        project: &str,
        name: &str,
        token_sha256: &str,
    ) -> ServiceResult<UploadLink> {
        self.store
            .create_upload_link(p, project, name, token_sha256)
            .await
    }
    async fn upload_link(
        &self,
        p: &Principal,
        project: &str,
        id: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        self.store.upload_link(p, project, id).await
    }
    async fn usable_upload_link(
        &self,
        t: &str,
        token_sha256: &str,
    ) -> ServiceResult<Option<UploadLink>> {
        self.store.usable_upload_link(t, token_sha256).await
    }
    async fn claim_upload_link(&self, c: api::LinkClaim<'_>, seconds: i32) -> ServiceResult<bool> {
        self.store
            .claim_upload_link(c.tenant_id, c.link_id, c.claim_id, seconds)
            .await
    }
    async fn hold_upload_link(&self, c: api::LinkClaim<'_>, seconds: i32) -> ServiceResult<bool> {
        self.store
            .hold_upload_link(c.tenant_id, c.link_id, c.claim_id, seconds)
            .await
    }
    async fn release_upload_link(&self, c: api::LinkClaim<'_>) -> ServiceResult<bool> {
        self.store
            .release_upload_link(c.tenant_id, c.link_id, c.claim_id)
            .await
    }
    async fn complete_upload_link(
        &self,
        c: api::LinkClaim<'_>,
        source_key: &str,
        size_bytes: i64,
    ) -> ServiceResult<bool> {
        self.store
            .complete_upload_link(c.tenant_id, c.link_id, c.claim_id, source_key, size_bytes)
            .await
    }
    async fn upload_key_referenced(&self, t: &str, key: &str) -> ServiceResult<bool> {
        self.store.upload_key_referenced(t, key).await
    }
    async fn get_version_image(
        &self,
        t: &str,
        v: &str,
        p: &Principal,
        digest: &str,
    ) -> ServiceResult<(&'static str, Vec<u8>)> {
        let revision = self.ensure_access(t, v, p).await?;
        let delivery = self.current_delivery(p, v, revision).await?;
        let bytes = self.store.version_image(t, v, digest).await?;
        let result = blocking(move || {
            let mime = migration_api::images::content_type(&bytes)
                .ok_or_else(|| ServiceError::internal("Invalid stored image"))?;
            Ok((mime, bytes))
        })
        .await?;
        delivery.validate().await?;
        Ok(result)
    }
    async fn power_bi_project(
        &self,
        p: &Principal,
        project: &str,
        v: &str,
        include_data: bool,
    ) -> ServiceResult<api::PowerBiProject> {
        let t = &p.tenant_id;
        let revision = self.ensure_access(t, v, p).await?;
        if self.store.get_version(t, v).await?.project_id != project {
            return Err(ServiceError::not_found("Version", v));
        }
        let name = self.store.get_project(t, project).await?.name;
        let delivery = self.current_delivery(p, v, revision).await?;
        let built = self.build_power_bi(t, v, &name, include_data).await?;
        delivery.validate().await?;
        Ok(built)
    }
    async fn get_runtime_payload(
        &self,
        t: &str,
        v: &str,
        p: &Principal,
        page: Option<&str>,
        first: bool,
        token: Option<&str>,
    ) -> ServiceResult<Value> {
        let revision = self.ensure_access(t, v, p).await?;
        let select = first || page.is_some();
        let (content, page_row) = if select {
            self.store
                .runtime_page_row(t, v, page, Some(&revision))
                .await?
        } else {
            let (content, page_row) = self.store.runtime_row(t, v).await?;
            (Arc::new(content), Arc::new(page_row))
        };
        let version = Cow::Borrowed(&content.version);
        let delivery = self.delivery(p, v, version).await?;
        if token.is_some_and(|s| !select || s != delivery.token) {
            return Err(changed());
        }
        if content.render_plan.is_none() && page_row.runtime_results.is_none() {
            delivery.validate().await?;
            return Ok(json!({"plan":null,"results":null}));
        }
        let today = Utc::now().date_naive();
        let stale = page_row
            .runtime_results
            .as_ref()
            .and_then(|m| m.get("as_of"))
            .is_some_and(|d| !d.is_null() && *d != json!(today));
        let recompute = page_row.runtime_results.is_none() || stale;
        let model = delivery.model.queried()?;
        let refresh = model
            .as_ref()
            .is_some_and(|m| !m.rls_intents.is_empty() || recompute);
        let raw = content.render_plan.as_ref().unwrap_or(&Value::Null);
        let key = st::ResultsKey {
            tenant_id: t,
            version_id: v,
            revision: &delivery.revision,
            as_of: today,
        };
        let mut refreshed = None;
        let mut is_shareable = false;
        let mut page = page.map(str::to_owned);
        let mut names = None;
        if refresh || select && !raw.is_null() {
            let plan = <q::RenderPlan as serde::Deserialize>::deserialize(raw).map_err(|_| {
                st::runtime_materialization("Runtime requires a valid render plan.")
            })?;
            if select {
                if let Some(model) = &model {
                    q::validate_runtime_rls_identity(&plan, model, Some(p))?
                }
                if first && !plan.visuals.is_empty() {
                    page.clone_from(&page_row.selected_page);
                }
                if let Some(id) = page.as_deref() {
                    names = Some(
                        plan.visuals
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| page_of(&raw["visuals"][*i]) == id)
                            .map(|(_, v)| v.name.clone())
                            .collect::<BTreeSet<_>>(),
                    );
                }
            }
            if let Some(id) = page.as_deref()
                && names.as_ref().is_none_or(BTreeSet::is_empty)
            {
                return Err(ServiceError::not_found("Runtime page", id));
            }
            let shared = model
                .as_ref()
                .is_some_and(|model| recompute && model.rls_intents.is_empty());
            if shared {
                refreshed = self.recomputed.get(key, page.as_deref());
            }
            if let Some(model) = model.as_ref().filter(|_| refresh && refreshed.is_none()) {
                let lease = self.store.lifecycle_lease(t).await?;
                let runner = q::ServiceVisualRunner {
                    service: self.queries.clone(),
                    principal: p.clone(),
                    version_id: v.into(),
                    materialization_token: delivery.token.clone(),
                    forecasts: Some(Arc::new(Forecast)),
                };
                let results = materialize_page(
                    plan,
                    model,
                    Some(p),
                    Arc::new(runner),
                    names.as_ref(),
                    today,
                )
                .await?;
                self.store.finish_lease(lease, false).await?;
                refreshed = Some(Arc::new(results));
                is_shareable = shared;
            }
        } else if let Some(id) = page.as_deref() {
            return Err(ServiceError::not_found("Runtime page", id));
        }
        delivery.validate().await?;
        if let Some(results) = refreshed.as_ref().filter(|_| is_shareable) {
            self.recomputed
                .keep(key, page.as_deref(), raw, results.clone());
        }
        let documents = content.into_documents(page_row, refreshed.map(Arc::unwrap_or_clone));
        let mut payload = json!({"plan":null,"results":null,"credential_scan":null});
        payload["plan"] = documents.plan;
        payload["results"] = documents.results;
        payload["credential_scan"] = documents.credential_scan;
        if names.is_some() {
            payload["page_id"] = json!(page);
            payload["materialization_token"] = json!(delivery.token)
        }
        if recompute {
            if payload["results"].is_null() {
                return Err(st::runtime_materialization(
                    "Runtime results are pending; canonical model is unavailable.",
                ));
            }
            payload["runtime_state"] = json!(if refresh { "recomputed" } else { "stale" });
        }
        Ok(payload)
    }
    async fn execute_query(
        &self,
        t: &str,
        v: &str,
        raw: Value,
        p: &Principal,
        token: Option<&str>,
    ) -> ServiceResult<Value> {
        let data = self
            .queries
            .execute_query(t, v, query(raw)?, Some(p), token)
            .await?;
        blocking(move || dataset(data)).await
    }
    async fn execute_query_batch(
        &self,
        t: &str,
        v: &str,
        queries: Vec<Value>,
        p: &Principal,
        token: Option<&str>,
    ) -> ServiceResult<api::QueryOutcomes> {
        if !(1..=q::QUERY_BATCH_LIMIT).contains(&queries.len()) {
            return Err(ServiceError::bad_request("Invalid query batch size."));
        }
        let end = tokio::time::Instant::now()
            .checked_add(self.executor.limits().deadline)
            .ok_or_else(deadline)?;
        let delivery = tokio::time::timeout_at(end, async {
            let revision = self.ensure_access(t, v, p).await?;
            self.current_delivery(p, v, revision).await
        })
        .await
        .map_err(|_| deadline())??;
        if token.is_some_and(|s| s != delivery.token) {
            return Err(changed());
        }
        let anchor = Utc::now().date_naive();
        let model = delivery.model.queried()?.unwrap_or_default();
        Ok(Box::pin(futures_util::stream::unfold(
            (delivery, model, queries.into_iter()),
            move |(delivery, model, mut input)| async move {
                let raw = input.next()?;
                let result = tokio::time::timeout_at(end, async {
                    let mut spec = query(raw)?;
                    spec.expand_relative_dates(&model, anchor)?;
                    let result = delivery
                        .runtime
                        .queries
                        .execute_query(
                            &delivery.principal.tenant_id,
                            &delivery.version,
                            spec,
                            Some(&delivery.principal),
                            Some(&delivery.token),
                        )
                        .await;
                    let output = match result {
                        Ok(data) => blocking(move || dataset(data)).await,
                        Err(e) => Err(e),
                    };
                    delivery.validate().await?;
                    output
                })
                .await
                .unwrap_or_else(|_| Err(deadline()));
                Some((result, (delivery, model, input)))
            },
        )))
    }
    async fn get_query_semantic_model(
        &self,
        t: &str,
        v: &str,
        p: &Principal,
    ) -> ServiceResult<Value> {
        Ok(self
            .store
            .get_query_semantic_model(t, v, p)
            .await?
            .map_or(Value::Null, |m| m.to_value()))
    }
    async fn enqueue_job(&self, i: api::JobInput<'_>) -> ServiceResult<(Job, bool)> {
        let Value::Object(input_payload) = i.input_payload else {
            return Err(ServiceError::bad_request("Invalid job input"));
        };
        self.store
            .enqueue_job(&st::JobRequest {
                tenant_id: i.tenant_id.into(),
                job_id: i.job_id,
                project_id: i.project_id.into(),
                version_id: i.version_id.into(),
                job_type: i.job_type.into(),
                input_payload,
                idempotency_key: i.idempotency_key,
                max_attempts: st::DEFAULT_MAX_ATTEMPTS,
            })
            .await
    }
    async fn get_job(&self, t: &str, id: &str) -> ServiceResult<Job> {
        self.store.get_job(t, id).await
    }
    async fn jobs_ahead(&self, t: &str, id: &str) -> ServiceResult<Option<i64>> {
        self.store.jobs_ahead(t, id).await
    }
    async fn cancel_job(&self, t: &str, id: &str) -> ServiceResult<bool> {
        self.store.cancel_job(t, id).await
    }
    async fn data_role_members(
        &self,
        p: &Principal,
        project: &str,
    ) -> ServiceResult<BTreeMap<String, Vec<String>>> {
        self.store
            .data_role_members(&p.tenant_id, &p.id, project)
            .await
    }
    async fn change_data_role_members(
        &self,
        p: &Principal,
        project: &str,
        role: &str,
        add: &BTreeSet<String>,
        remove: &BTreeSet<String>,
        expected_members: Option<&BTreeSet<String>>,
    ) -> ServiceResult<()> {
        self.store
            .change_data_role_members_if_current(
                &p.tenant_id,
                &p.id,
                project,
                role,
                (add, remove),
                expected_members,
            )
            .await
    }
    async fn get_authoring_state(&self, t: &str, id: &str) -> ServiceResult<Value> {
        value(self.store.get_authoring_state(t, id).await?)
    }
    async fn get_authoring_state_summary(
        &self,
        t: &str,
        id: &str,
        published_only: bool,
    ) -> ServiceResult<Value> {
        value(
            self.store
                .get_authoring_state_summary(t, id, published_only)
                .await?,
        )
    }
    async fn apply_authoring_operations_to_draft(
        &self,
        w: api::AuthoringWrite<'_>,
        ops: api::Operations,
    ) -> ServiceResult<Value> {
        value(
            self.store
                .apply_authoring_operations_to_draft(
                    &w.principal.tenant_id,
                    w.project_id,
                    &st::AuthoringRequest {
                        principal_id: w.principal.id.clone(),
                        idempotency_key: w.idempotency_key,
                        base_version: w.base_version,
                        base_checksum: w.base_checksum,
                        semantic_ops: ops.semantic_ops,
                        presentation_ops: ops.presentation_ops,
                        interaction_ops: ops.interaction_ops,
                        message: w.message,
                        can_manage_rls: w.can_manage_rls,
                        applied_proposal_id: None,
                    },
                )
                .await?,
        )
    }
    async fn rollback_authoring_to_draft(
        &self,
        w: api::AuthoringWrite<'_>,
        target_version: i64,
    ) -> ServiceResult<Value> {
        value(
            self.store
                .rollback_authoring_to_draft(
                    &w.principal.tenant_id,
                    w.project_id,
                    &st::RollbackRequest {
                        principal_id: w.principal.id.clone(),
                        idempotency_key: w.idempotency_key,
                        base_version: w.base_version,
                        base_checksum: w.base_checksum,
                        target_version,
                        message: w.message,
                        can_manage_rls: w.can_manage_rls,
                    },
                )
                .await?,
        )
    }
}

fn unavailable_reason(error: &ServiceError) -> Option<&'static str> {
    match error.code.as_str() {
        "RUNTIME_NOT_MATERIALIZED" => Some("external_datasource_requires_connector"),
        "UNSUPPORTED_QUERY" | "OPAQUE_DAX_EXECUTION_UNAVAILABLE" => Some("query_unavailable"),
        "DATA_ROLE_REQUIRED" => Some("data_role_required"),
        "QUERY_EXPANDED_FILTER_CONTEXT" => Some("expanded_filter_context"),
        "QUERY_INVALID_SHIFT_PERIOD" => Some("invalid_shift_period"),
        "BAD_REQUEST"
        | "QUERY_EXECUTION_ERROR"
        | "QUERY_INPUT_TOO_LARGE"
        | "QUERY_RESULT_TOO_LARGE" => Some("query_execution_unavailable"),
        _ => None,
    }
}

async fn materialize_page(
    mut plan: q::RenderPlan,
    model: &q::SemanticModel,
    principal: Option<&Principal>,
    runner: Arc<dyn q::VisualQueryRunner>,
    names: Option<&BTreeSet<String>>,
    today: chrono::NaiveDate,
) -> ServiceResult<Value> {
    q::validate_runtime_rls_identity(&plan, model, principal)?;
    if let Some(names) = names {
        plan.visuals.retain(|v| names.contains(&v.name));
    }
    let options = || q::MaterializationOptions {
        reuse_query_results: true,
        anchor: Some(today),
        ..Default::default()
    };
    let retry = |error: &ServiceError| unavailable_reason(error).is_some();
    let batch =
        q::materialize_runtime_prefix(&plan, model, principal, runner.clone(), options(), retry)
            .await;
    let (mut results, resume) = match batch {
        Ok((results, resume)) if resume == plan.visuals.len() => return Ok(results),
        Ok(prefix) => prefix,
        Err(error) if retry(&error) => (
            json!({"schema_version":"2.0.0","visuals":{},"forecast_models":{}}),
            0,
        ),
        Err(error) => return Err(error),
    };
    let mut limited = Vec::new();
    if let Some(Value::Array(items)) = results.get_mut("row_limited") {
        limited = std::mem::take(items);
    }
    for visual in plan.visuals.into_iter().skip(resume) {
        let name = visual.name.clone();
        let single = q::RenderPlan {
            visuals: vec![visual],
        };
        match q::materialize_runtime_results(&single, model, principal, runner.clone(), options())
            .await
        {
            Ok(mut value) => {
                results["visuals"][&name] = value["visuals"][&name].take();
                if !value["forecast_models"][&name].is_null() {
                    results["forecast_models"][&name] = value["forecast_models"][&name].take();
                }
                if !value["as_of"].is_null() {
                    results["as_of"] = value["as_of"].take();
                }
                if let Value::Array(items) = value["row_limited"].take() {
                    limited.extend(items);
                }
            }
            Err(error) => {
                let Some(reason) = unavailable_reason(&error) else {
                    return Err(error);
                };
                results["visuals"][&name] = json!({"status":"data_unavailable","reason":reason});
            }
        }
    }
    if !limited.is_empty() {
        results["row_limited"] = Value::Array(limited);
    }
    Ok(results)
}

fn page_of(v: &Value) -> &str {
    v["page"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Overview")
}

#[async_trait]
impl api::AuthoringReadStore for Runtime {
    async fn get_authoring_history_context(
        &self,
        t: &str,
        p: &str,
        id: Option<&str>,
        number: Option<i64>,
        published_only: bool,
    ) -> ServiceResult<Value> {
        let anchor = match (id, number) {
            (Some(id), Some(version_number)) => Some(st::HistoryAnchor {
                id: id.into(),
                version_number,
            }),
            (None, None) => None,
            _ => return Err(ServiceError::bad_request("Invalid history anchor")),
        };
        value(
            self.store
                .get_authoring_history_context(t, p, anchor.as_ref(), published_only)
                .await?,
        )
    }
    async fn list_authoring_version_metadata(
        &self,
        t: &str,
        p: &str,
        n: i64,
        before: Option<i64>,
        limit: usize,
        published_only: bool,
    ) -> ServiceResult<Vec<Value>> {
        self.store
            .list_authoring_version_metadata(
                t,
                p,
                n,
                before,
                i64::try_from(limit).map_err(ServiceError::internal)?,
                published_only,
            )
            .await?
            .into_iter()
            .map(value)
            .collect()
    }
    async fn get_authoring_version_detail(
        &self,
        t: &str,
        p: &str,
        v: &str,
    ) -> ServiceResult<Value> {
        value(self.store.get_authoring_version_detail(t, p, v).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    type Calls = std::sync::Mutex<BTreeMap<String, usize>>;
    struct Tables(&'static str, bool, Calls);

    #[async_trait]
    impl q::VisualQueryRunner for Tables {
        async fn execute_query(&self, query: q::QuerySpec) -> ServiceResult<q::Dataset> {
            let Tables(code, transient, calls) = self;
            let mut calls = calls.lock().unwrap();
            let count = calls.entry(query.from_datasource.clone()).or_default();
            *count += 1;
            let recovered = *transient && *count > 1;
            if query.from_datasource == "Other" && !code.is_empty() && !recovered {
                return Err(ServiceError::new("not ready", 409, *code));
            }
            q::decode_dataset(&json!({"rows":[{"amount":17}]}), &query.from_datasource)
        }
        fn max_result_rows(&self) -> usize {
            100
        }
        fn forecasts(&self) -> Option<&dyn q::ForecastRunner> {
            None
        }
    }

    #[tokio::test]
    async fn partial_load_keeps_independent_cards_and_propagates_denials() {
        let run = |code: &'static str, position: usize, transient: bool| async move {
            let runner = Arc::new(Tables(code, transient, Default::default()));
            let mut names = vec!["Sales", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
            names.insert(position - 1, "Other");
            let card = |name: &str| {
                json!({"name":name,"kind":"card","data_roles":{"value":"field:amount"},
                "query":{"from_datasource":name,"select":[{"expression":{"kind":"field_ref","name":"amount"}}]}})
            };
            let mut cards: Vec<_> = names.iter().copied().map(card).collect();
            if transient {
                cards[1]["query"] = cards[0]["query"].clone();
            }
            let plan = serde_json::from_value(json!({"visuals":cards})).unwrap();
            let result = materialize_page(
                plan,
                &q::SemanticModel::default(),
                None,
                runner.clone(),
                None,
                Utc::now().date_naive(),
            )
            .await;
            let calls = runner.2.lock().unwrap();
            for name in names {
                let expected = match name {
                    "Other" if !code.is_empty() && result.is_ok() => 2,
                    "a" if transient => 0,
                    _ => 1,
                };
                assert_eq!(calls.get(name).unwrap_or(&0), &expected, "{name}");
            }
            result
        };
        let partial = run("RUNTIME_NOT_MATERIALIZED", 1, false).await.unwrap();
        assert_eq!(partial["visuals"]["Sales"]["field:amount"], 17);
        assert_eq!(partial["visuals"]["Other"]["status"], "data_unavailable");
        let refused = run("DATA_ROLE_REQUIRED", 11, false).await.unwrap();
        assert_eq!(refused["visuals"]["Sales"]["field:amount"], 17);
        assert_eq!(
            refused["visuals"]["Other"],
            json!({"status":"data_unavailable","reason":"data_role_required"})
        );
        let last = run("UNSUPPORTED_QUERY", 12, false).await.unwrap();
        assert_eq!(last["visuals"]["Other"]["reason"], "query_unavailable");
        for (code, reason) in [
            ("QUERY_EXPANDED_FILTER_CONTEXT", "expanded_filter_context"),
            ("QUERY_INVALID_SHIFT_PERIOD", "invalid_shift_period"),
        ] {
            let result = run(code, 12, false).await.unwrap();
            assert_eq!(result["visuals"]["Other"]["reason"], reason);
        }
        let recovered = run("UNSUPPORTED_QUERY", 11, true).await.unwrap();
        assert_eq!(recovered["visuals"]["Other"], recovered["visuals"]["a"]);
        assert_eq!(recovered["visuals"]["Other"]["field:amount"], 17);
        let full = run("", 1, false).await.unwrap();
        assert_eq!(full["visuals"]["Other"], json!({"field:amount":17}));
        for code in [
            "BAD_REQUEST",
            "QUERY_EXECUTION_ERROR",
            "QUERY_INPUT_TOO_LARGE",
            "QUERY_RESULT_TOO_LARGE",
        ] {
            let kept = run(code, 5, false).await.unwrap();
            assert_eq!(kept["visuals"]["j"]["field:amount"], 17, "{code}");
            assert_eq!(
                kept["visuals"]["Other"]["reason"],
                "query_execution_unavailable"
            );
        }
        for code in [
            "SEMANTIC_RLS_UNAVAILABLE",
            "QUERY_DEADLINE_EXCEEDED",
            "RUNTIME_MATERIALIZATION_ERROR",
        ] {
            let denied = run(code, 12, false).await;
            assert_eq!(denied.unwrap_err().code, code);
        }
    }

    #[test]
    fn http_values_preserve_window_and_hide_persistence_tags() -> ServiceResult<()> {
        let mut result = q::decode_dataset(
            &json!({"columns":["d","n","v"],"rows":[{"d":"2024-01-01","n":"12.75","v":null}],
          "scalar_encoding_version":1,"scalar_types":{"0":{"d":"date","n":"decimal"}}}),
            "orders",
        )?;
        result.window = Some(q::Window {
            has_more: true,
            total: None,
        });
        assert_eq!(
            dataset(result)?,
            json!({"name":"orders","columns":["d","n","v"],"rows":[{"d":"2024-01-01","n":12.75,"v":null}],"has_more":true,"total_rows":null})
        );
        Ok(())
    }
}
