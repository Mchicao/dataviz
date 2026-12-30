use crate::{
    Dataset, QuerySpec, SemanticModel, canonical_json, errors::*,
    rls::require_physical_rls_identity,
};
use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

const SLOW_QUERY: Duration = Duration::from_secs(5);
const MAX_CACHED_RESULTS: usize = 8;
const MAX_CACHED_ROWS: usize = 10_000;

#[derive(Deserialize)]
pub struct VisualSpec {
    pub name: String,
    pub kind: String,
    pub slicer_style: Option<String>,
    pub selection_mode: Option<String>,
    #[serde(default)]
    pub data_roles: Map<String, Value>,
    pub shape: Option<Value>,
    pub map_style: Option<String>,
    pub query: Option<QuerySpec>,
    pub forecast: Option<Value>,
}
#[derive(Deserialize)]
pub struct RenderPlan {
    pub visuals: Vec<VisualSpec>,
}
#[async_trait]
pub trait ForecastRunner: Send + Sync {
    async fn execute_forecast(
        &self,
        dataset: &Dataset,
        forecast: &Value,
    ) -> ServiceResult<(Dataset, Value)>;
}
#[async_trait]
pub trait VisualQueryRunner: Send + Sync {
    fn authorized_principal(&self) -> Option<&Principal> {
        None
    }
    async fn execute_query(&self, query: QuerySpec) -> ServiceResult<Dataset>;
    fn max_result_rows(&self) -> usize;
    fn forecasts(&self) -> Option<&dyn ForecastRunner>;
}
pub struct ServiceVisualRunner {
    pub service: Arc<crate::QueryService>,
    pub principal: Principal,
    pub version_id: String,
    pub materialization_token: String,
    pub forecasts: Option<Arc<dyn ForecastRunner>>,
}
#[async_trait]
impl VisualQueryRunner for ServiceVisualRunner {
    fn authorized_principal(&self) -> Option<&Principal> {
        Some(&self.principal)
    }
    async fn execute_query(&self, query: QuerySpec) -> ServiceResult<Dataset> {
        self.service
            .execute_query(
                &self.principal.tenant_id,
                &self.version_id,
                query,
                Some(&self.principal),
                Some(&self.materialization_token),
            )
            .await
    }
    fn max_result_rows(&self) -> usize {
        self.service.duck.limits().max_result_rows
    }
    fn forecasts(&self) -> Option<&dyn ForecastRunner> {
        self.forecasts.as_deref()
    }
}

pub struct MemoryVisualRunner {
    pub model: Arc<SemanticModel>,
    pub datasets: Arc<BTreeMap<String, Arc<Dataset>>>,
    pub parameters: BTreeMap<String, Value>,
    pub limits: crate::DuckDBLimits,
    pub forecasts: Option<Arc<dyn ForecastRunner>>,
}
#[async_trait]
impl VisualQueryRunner for MemoryVisualRunner {
    async fn execute_query(&self, mut query: QuerySpec) -> ServiceResult<Dataset> {
        if !self.model.rls_intents.is_empty() {
            return Err(denied(
                "RLS materialization requires an authorized query runner.",
            ));
        }
        self.limits.validate()?;
        let end = std::time::Instant::now()
            .checked_add(self.limits.deadline)
            .ok_or_else(deadline)?;
        let cap = self.limits.max_result_rows;
        let model = self.model.clone();
        let datasets = self.datasets.clone();
        for (name, value) in &self.parameters {
            query
                .parameters
                .entry(name.clone())
                .or_insert_with(|| value.clone());
        }
        blocking(move || {
            let roles = BTreeSet::new();
            let access = crate::rls::Access {
                tenant: "",
                principal: None,
                roles: &roles,
            };
            let dataset = datasets
                .get(&query.from_datasource)
                .ok_or_else(|| material("Datasource is not materialized"))?;
            let hidden = query.project_sort_keys(&model);
            crate::relationships::ignore_one_way_filters(&model, &mut query);
            let plan = crate::relationships::plan(&model, query.clone())?;
            if plan.along.is_some() {
                return Err(unsupported());
            }
            let result = if plan.owners.len() > 1 {
                crate::relationships::lookup::execute(plan, &model, &datasets, &access, cap, end)
            } else {
                crate::executor::execute(&query, &model, dataset, &access, cap, end)
            };
            result.map(|data| data.without_last_columns(hidden))
        })
        .await
    }
    fn max_result_rows(&self) -> usize {
        self.limits.max_result_rows
    }
    fn forecasts(&self) -> Option<&dyn ForecastRunner> {
        self.forecasts.as_deref()
    }
}
pub fn validate_runtime_rls_identity(
    plan: &RenderPlan,
    model: &SemanticModel,
    p: Option<&Principal>,
) -> ServiceResult<()> {
    if model.rls_intents.is_empty() {
        return Ok(());
    }
    let principal = p.ok_or_else(insecure)?;
    let mut owners = BTreeSet::new();
    for q in plan.visuals.iter().filter_map(|v| v.query.as_ref()) {
        if model.entity(&q.from_datasource).is_none() {
            return Err(denied("RLS datasource has no canonical entity."));
        }
        owners.extend(crate::relationships::plan(model, q.clone())?.owners)
    }
    for owner in owners {
        require_physical_rls_identity(model, &owner)?;
        for policy in model.rls_intents.iter().filter(|p| p.entity == owner) {
            let mut missing = false;
            policy.expression.walk(&mut |e| {
                if e.kind == "principal" {
                    missing |= match e.name.as_str() {
                        "" | "id" => principal.id.trim().is_empty(),
                        "tenant_id" => principal.tenant_id.trim().is_empty(),
                        "email" => principal
                            .email
                            .as_deref()
                            .is_none_or(|v| v.trim().is_empty()),
                        name => !crate::rls::is_data_role(name),
                    }
                }
            });
            if missing {
                return Err(denied("A required RLS identity attribute is missing."));
            }
        }
    }
    Ok(())
}
fn slicer_query(v: &VisualSpec, model: &SemanticModel, q: &mut QuerySpec) {
    let [item] = q.select.as_slice() else { return };
    let field = &item.expression;
    if v.kind != "slicer" || field.kind != "field_ref" {
        return;
    }
    let reference = format!("field:{}", item.name());
    if v.data_roles
        .values()
        .any(|r| r.as_str() != Some(reference.as_str()))
    {
        return;
    }
    let owner = if field.entity.is_empty() {
        &q.from_datasource
    } else {
        &field.entity
    };
    let implicit = v.slicer_style.is_none()
        && v.selection_mode.is_none()
        && model
            .field(owner, &field.name)
            .is_some_and(|f| matches!(f.data_type.as_str(), "date" | "datetime" | "timestamp"));
    if !implicit
        && v.slicer_style.as_deref() != Some("range")
        && v.selection_mode.as_deref() != Some("range")
    {
        return;
    }
    q.select = ["min", "max"]
        .map(|name| crate::SelectItem {
            alias: name.into(),
            expression: crate::Expression {
                kind: "agg".into(),
                name: name.into(),
                children: vec![field.clone()],
                ..Default::default()
            },
        })
        .into();
    q.group_by.clear();
    q.sort_by.clear();
    q.offset = None;
    q.limit = Some(1);
}

fn visual(
    v: &VisualSpec,
    data: Option<&Dataset>,
    params: &BTreeMap<String, Value>,
) -> ServiceResult<Value> {
    let bound = |reference: &Value| {
        reference
            .as_str()
            .is_some_and(|key| !key.starts_with("parameter:"))
    };
    if v.query.is_none() && v.data_roles.values().any(bound) {
        return Ok(json!({"status":"data_unavailable","reason":"query_unavailable"}));
    }
    let mut values = Map::new();
    for reference in v.data_roles.values() {
        let key = reference.as_str().ok_or_else(unsupported)?;
        let (kind, name) = key
            .split_once(':')
            .filter(|(_, n)| !n.is_empty())
            .ok_or_else(|| material("Invalid neutral reference"))?;
        let value = if kind == "parameter" {
            params
                .get(name)
                .cloned()
                .ok_or_else(|| material("Parameter is unavailable"))?
        } else {
            let dataset = data.ok_or_else(|| material("Visual has no executable result"))?;
            if v.kind == "slicer"
                && v.query.as_ref().is_some_and(|q| q.select.len() == 1)
                && dataset.columns == ["min", "max"]
            {
                let cells = dataset
                    .rows
                    .iter()
                    .flatten()
                    .map(|cell| cell.value())
                    .collect::<ServiceResult<Vec<_>>>()?;
                values.insert("slicer_mode".into(), json!("range"));
                values.insert(key.into(), Value::Array(cells));
                continue;
            }
            let i = dataset
                .columns
                .iter()
                .position(|s| s == name)
                .ok_or_else(|| material("Visual has no executable result"))?;
            let mut cells = dataset
                .rows
                .iter()
                .map(|row| row.get(i).ok_or_else(invalid)?.value());
            if matches!(v.kind.as_str(), "card" | "kpi" | "text_box") && dataset.rows.len() == 1 {
                cells.next().ok_or_else(invalid)??
            } else {
                Value::Array(cells.collect::<ServiceResult<_>>()?)
            }
        };
        values.insert(key.into(), value);
    }
    Ok(Value::Object(values))
}
struct Pass {
    runner: Arc<dyn VisualQueryRunner>,
    params: BTreeMap<String, Value>,
    remaining: HashMap<Vec<u8>, usize>,
    cache: HashMap<Vec<u8>, Arc<Dataset>>,
    rows: usize,
    forecasts: Map<String, Value>,
}
impl Pass {
    async fn data(
        &mut self,
        query: QuerySpec,
        key: Option<Vec<u8>>,
    ) -> ServiceResult<Arc<Dataset>> {
        let Some(key) = key else {
            return Ok(Arc::new(self.runner.execute_query(query).await?));
        };
        let count = self.remaining.get_mut(&key).ok_or_else(invalid)?;
        *count -= 1;
        let again = *count > 0;
        let data = match self.cache.remove(&key) {
            Some(cached) => {
                self.rows -= cached.rows.len();
                cached
            }
            None => Arc::new(self.runner.execute_query(query).await?),
        };
        if again
            && self.cache.len() < MAX_CACHED_RESULTS
            && self.rows + data.rows.len() <= MAX_CACHED_ROWS
        {
            self.rows += data.rows.len();
            self.cache.insert(key, data.clone());
        }
        Ok(data)
    }
    async fn run(
        &mut self,
        v: &VisualSpec,
        query: Option<QuerySpec>,
        key: Option<Vec<u8>>,
    ) -> ServiceResult<(Value, bool)> {
        let mut result = match query {
            Some(query) => Some(self.data(query, key).await?),
            None => None,
        };
        let has_more = result
            .as_ref()
            .and_then(|data| data.window.as_ref())
            .is_some_and(|window| window.has_more);
        if let Some(forecast) = &v.forecast {
            let data = result
                .as_deref()
                .ok_or_else(|| material("Visual has a forecast without an executable query"))?;
            let (data, info) = self
                .runner
                .forecasts()
                .ok_or_else(|| material("Forecast execution is unavailable."))?
                .execute_forecast(data, forecast)
                .await?;
            result = Some(Arc::new(data));
            self.forecasts.insert(v.name.clone(), info);
        }
        let state = visual(v, result.as_deref(), &self.params)?;
        Ok((state, has_more))
    }
}
fn fail(
    visuals: &mut Map<String, Value>,
    failed: &mut Vec<String>,
    v: &VisualSpec,
    error: &ServiceError,
) {
    tracing::warn!(visual = v.name, %error, "visual_query_failed");
    visuals.insert(
        v.name.clone(),
        json!({"status":"data_unavailable","reason":"query_execution_unavailable"}),
    );
    failed.push(v.name.clone());
}
#[derive(Default)]
pub struct MaterializationOptions {
    pub parameters: BTreeMap<String, Value>,
    pub visual_names: Option<BTreeSet<String>>,
    pub reuse_query_results: bool,
    pub isolate_failures: bool,
    pub anchor: Option<NaiveDate>,
}
pub async fn materialize_runtime_results(
    plan: &RenderPlan,
    model: &SemanticModel,
    principal: Option<&Principal>,
    runner: Arc<dyn VisualQueryRunner>,
    options: MaterializationOptions,
) -> ServiceResult<Value> {
    materialize_runtime_prefix(plan, model, principal, runner, options, |_| false)
        .await
        .map(|(value, _)| value)
}
pub async fn materialize_runtime_prefix(
    plan: &RenderPlan,
    model: &SemanticModel,
    principal: Option<&Principal>,
    runner: Arc<dyn VisualQueryRunner>,
    options: MaterializationOptions,
    recoverable: fn(&ServiceError) -> bool,
) -> ServiceResult<(Value, usize)> {
    validate_runtime_rls_identity(plan, model, principal)?;
    if !model.rls_intents.is_empty() {
        let expected = principal.ok_or_else(insecure)?;
        let active = runner.authorized_principal().ok_or_else(insecure)?;
        if expected.tenant_id != active.tenant_id
            || expected.id != active.id
            || expected.email != active.email
            || expected.issuer != active.issuer
        {
            return Err(insecure());
        }
    }
    let mut params = model
        .parameters
        .iter()
        .map(|p| (p.name.clone(), p.default_value.clone()))
        .collect::<BTreeMap<_, _>>();
    params.extend(options.parameters);
    let today = options.anchor.unwrap_or_else(|| Utc::now().date_naive());
    let mut resume = plan.visuals.len();
    let mut first_relative = resume;
    let mut tasks = Vec::new();
    let cap = runner.max_result_rows();
    let mut capped = BTreeSet::new();
    let mut row_limited = Vec::new();
    let mut remaining = HashMap::new();
    let mut visuals = Map::new();
    let mut failed = Vec::new();
    for (index, v) in plan.visuals.iter().enumerate() {
        if options
            .visual_names
            .as_ref()
            .is_some_and(|names| !names.contains(&v.name))
        {
            continue;
        }
        let mut query = v.query.clone();
        let mut key = None;
        if let Some(q) = &mut query {
            slicer_query(v, model, q);
            let filtered: Vec<_> = q
                .select
                .iter()
                .filter(|item| {
                    !(item.expression.kind == "parameter_ref"
                        && item.alias == item.expression.name
                        && params
                            .get(&item.expression.name)
                            .is_some_and(Value::is_array)
                        && !q.sort_by.iter().any(|s| {
                            s.expression.kind == "parameter_ref"
                                && s.expression.name == item.expression.name
                        }))
                })
                .cloned()
                .collect();
            if !filtered.is_empty() && filtered.len() != q.select.len() {
                q.select = filtered;
            }
            if first_relative == resume && q.has_relative_dates() {
                first_relative = index;
            }
            if let Err(error) = q.expand_relative_dates(model, today) {
                if !options.isolate_failures || !error.concerns_one_query() {
                    return Err(error);
                }
                fail(&mut visuals, &mut failed, v, &error);
                continue;
            }
            if q.limit.is_none_or(|limit| limit > cap) {
                q.limit = Some(cap);
                capped.insert(v.name.as_str());
            }
            if options.reuse_query_results {
                let k = canonical_json(q)?;
                *remaining.entry(k.clone()).or_insert(0usize) += 1;
                key = Some(k)
            }
        }
        tasks.push((index, query, key))
    }
    let mut pass = Pass {
        runner,
        params,
        remaining,
        cache: HashMap::new(),
        rows: 0,
        forecasts: Map::new(),
    };
    for (index, query, key) in tasks {
        let v = &plan.visuals[index];
        let started = Instant::now();
        let outcome = pass.run(v, query, key).await;
        if started.elapsed() > SLOW_QUERY {
            tracing::warn!(
                visual = v.name,
                seconds = started.elapsed().as_secs(),
                "visual_query_slow"
            );
        }
        match outcome {
            Ok((state, has_more)) => {
                if has_more && (v.kind == "slicer" || capped.contains(v.name.as_str())) {
                    row_limited.push(v.name.clone());
                }
                visuals.insert(v.name.clone(), state);
            }
            Err(error) if options.isolate_failures && error.concerns_one_query() => {
                fail(&mut visuals, &mut failed, v, &error);
            }
            Err(error) if recoverable(&error) => {
                pass.forecasts.remove(&v.name);
                resume = index;
                break;
            }
            Err(error) => return Err(error),
        }
    }
    let mut result =
        json!({"schema_version":"2.0.0","visuals":visuals,"forecast_models":pass.forecasts});
    if first_relative < resume {
        result["as_of"] = json!(today.to_string())
    }
    if !row_limited.is_empty() {
        result["row_limited"] = json!(row_limited);
    }
    if !failed.is_empty() {
        result["failed"] = json!(failed);
    }
    Ok((result, resume))
}
