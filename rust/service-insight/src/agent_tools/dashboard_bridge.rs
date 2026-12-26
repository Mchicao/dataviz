use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::analysis::contracts::{
    AnalysisSnapshot, QueryExpression, QueryPolicy, QuerySpec, analysis_checksum,
};
use crate::analysis::service::QueryPlanner;

const ALLOWED_FILTER_OPS: &[&str] = &["eq", "ne", "in", "not_in", "gt", "lt", "between"];
const ALLOWED_AGGS: &[&str] = &["sum", "avg", "count", "min", "max"];

fn filter_operator_name(op: &str) -> Option<&'static str> {
    match op {
        "eq" => Some("eq"),
        "ne" => Some("ne"),
        "in" => Some("in"),
        "not_in" => Some("not_in"),
        "gt" => Some("gt"),
        "lt" => Some("lt"),
        "between" => Some("between"),
        _ => None,
    }
}

pub fn query_fingerprint(query: &QuerySpec) -> ServiceResult<String> {
    let select: Vec<Value> = query
        .select
        .iter()
        .map(|item| item.expression.canonical_without_nonliteral_value())
        .collect();
    let group_by: Vec<Value> = query
        .group_by
        .iter()
        .map(QueryExpression::canonical_without_nonliteral_value)
        .collect();
    let filters: Vec<Value> = query
        .filters
        .iter()
        .map(|item| {
            let mut filter = json!({
                "op": item.op,
                "expression": item.expression.canonical_without_nonliteral_value(),
                "values": item.values,
            });
            if item.context {
                filter["context"] = json!(true);
            }
            filter
        })
        .collect();
    analysis_checksum(&json!({
        "from_datasource": query.from_datasource,
        "select": select,
        "group_by": group_by,
        "filters": filters,
        "limit": query.limit,
    }))
}

#[derive(Debug, Clone)]
pub struct OperationsPreviewRequest<'a> {
    pub project_id: &'a str,
    pub semantic_ops: Option<&'a [Value]>,
    pub presentation_ops: Option<&'a [Value]>,
    pub interaction_ops: Option<&'a [Value]>,
    pub expected_base_version_id: Option<&'a str>,
    pub expected_base_version: Option<i64>,
    pub expected_base_checksum: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct AuthoringProposalRequest<'a> {
    pub project_id: &'a str,
    pub message: &'a str,
    pub semantic_ops: Option<&'a [Value]>,
    pub presentation_ops: Option<&'a [Value]>,
    pub interaction_ops: Option<&'a [Value]>,
    pub expected_base_version_id: Option<&'a str>,
    pub expected_base_version: Option<i64>,
    pub expected_base_checksum: Option<&'a str>,
    pub analysis_snapshot: Option<&'a AnalysisSnapshot>,
}

#[async_trait]
pub trait AuthoringAdapterPort: Send + Sync {
    async fn inspect_project(&self, project_id: &str) -> ServiceResult<Map<String, Value>>;

    async fn authoring_head_context(&self, project_id: &str) -> ServiceResult<Map<String, Value>>;

    async fn preview_operations(
        &self,
        request: &OperationsPreviewRequest<'_>,
    ) -> ServiceResult<Map<String, Value>>;

    async fn request_authoring_proposal(
        &self,
        request: &AuthoringProposalRequest<'_>,
    ) -> ServiceResult<Map<String, Value>>;
}

pub trait AuthoringAdapterFactory: Send + Sync {
    fn create(&self, principal: &Principal) -> Arc<dyn AuthoringAdapterPort>;
}

pub trait RoundTripVerifier: Send + Sync {
    fn compile_visual_query(
        &self,
        semantic: &Value,
        inherited_interaction: &Value,
        project_id: &str,
        page: &Value,
        visual_id: &str,
        filters: &[Value],
    ) -> ServiceResult<Option<QuerySpec>>;
}

#[derive(Clone)]
pub struct PreparedDashboard {
    pub adapter: Arc<dyn AuthoringAdapterPort>,
    pub project_id: String,
    pub version_id: String,
    pub version_number: i64,
    pub checksum: String,
    pub query: QuerySpec,
    pub page: Value,
    pub filters: Vec<Value>,
}

fn binding_value(
    expression: &QueryExpression,
    binding_id: &str,
    alias: &str,
    role: &str,
) -> ServiceResult<Value> {
    let mut aggregation: Option<&str> = None;
    let mut target = expression;
    if expression.kind == "agg"
        && ALLOWED_AGGS.contains(&expression.name.as_str())
        && expression.children.len() == 1
    {
        aggregation = Some(expression.name.as_str());
        target = &expression.children[0];
        if target.kind != "field_ref" {
            return Err(ServiceError::bad_request(
                "La agregación del dashboard requiere un campo explícito.",
            ));
        }
    }
    if target.kind != "field_ref" && target.kind != "measure_ref" {
        return Err(ServiceError::bad_request(
            "El dashboard requiere campos, métricas gobernadas o agregaciones simples.",
        ));
    }
    if target.kind == "field_ref" && target.entity.is_empty() {
        return Err(ServiceError::bad_request(
            "El dashboard requiere una entidad explícita para cada campo.",
        ));
    }
    let field_name = if target.kind == "field_ref" {
        format!("{}.{}", target.entity, target.name)
    } else {
        target.name.clone()
    };
    Ok(json!({
        "binding_id": binding_id,
        "field_name": field_name,
        "role": role,
        "aggregation": aggregation,
        "display_name": alias,
    }))
}

fn reject_foreign_entity(query: &QuerySpec, expression: &QueryExpression) -> ServiceResult<()> {
    let mut foreign = false;
    expression.walk(&mut |node| {
        if node.kind == "field_ref" && node.entity != query.from_datasource {
            foreign = true;
        }
    });
    if foreign {
        return Err(ServiceError::bad_request(
            "La propuesta no puede mezclar campos de otra entidad con el datasource de la consulta.",
        ));
    }
    Ok(())
}

#[async_trait]
pub trait DashboardProposer: Send + Sync {
    async fn propose_dashboard(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot: &AnalysisSnapshot,
        query: &QuerySpec,
        title: &str,
    ) -> ServiceResult<Value>;
}

pub struct DashboardProposalBridge {
    adapter_factory: Arc<dyn AuthoringAdapterFactory>,
    round_trip_verifier: Option<Arc<dyn RoundTripVerifier>>,
    planner: QueryPlanner,
}

impl DashboardProposalBridge {
    pub fn new(
        adapter_factory: Arc<dyn AuthoringAdapterFactory>,
        round_trip_verifier: Option<Arc<dyn RoundTripVerifier>>,
    ) -> Self {
        Self {
            adapter_factory,
            round_trip_verifier,
            planner: QueryPlanner::new(QueryPolicy::default()),
        }
    }

    pub fn validate_query(query: &QuerySpec) -> ServiceResult<()> {
        if !query.parameters.is_empty() || !query.selections.is_empty() || !query.sort_by.is_empty()
        {
            return Err(ServiceError::bad_request(
                "La propuesta no puede omitir parámetros, selecciones u orden explícitos.",
            ));
        }
        if query.offset.is_some_and(|offset| offset != 0) {
            return Err(ServiceError::bad_request(
                "La propuesta no admite un desplazamiento de filas distinto de cero.",
            ));
        }
        if query.select.is_empty() || query.select.len() > 8 || query.group_by.len() > 1 {
            return Err(ServiceError::bad_request(
                "La propuesta admite hasta ocho columnas y una dimensión de agrupación.",
            ));
        }
        let mut selected = Vec::with_capacity(query.select.len());
        for item in &query.select {
            reject_foreign_entity(query, &item.expression)?;
            let alias = if item.alias.is_empty() {
                item.expression.name.as_str()
            } else {
                item.alias.as_str()
            };
            binding_value(&item.expression, "validation", alias, "value")?;
            if selected.contains(&item.expression) {
                return Err(ServiceError::bad_request(
                    "La propuesta no puede repetir una misma expresión seleccionada: el compilador colapsaría las columnas.",
                ));
            }
            selected.push(item.expression.clone());
        }
        if !query
            .select
            .iter()
            .any(|item| item.expression.kind == "agg" || item.expression.kind == "measure_ref")
        {
            return Err(ServiceError::bad_request(
                "El dashboard requiere una agregación o métrica gobernada para conservar la agrupación.",
            ));
        }
        if query.group_by.is_empty()
            && !query
                .select
                .iter()
                .all(|item| item.expression.kind == "agg" || item.expression.kind == "measure_ref")
        {
            return Err(ServiceError::bad_request(
                "El dashboard requiere agregaciones; no convierte filas limitadas en una métrica total.",
            ));
        }
        if let Some(group) = query.group_by.first()
            && (group.kind != "field_ref" || !selected.contains(group))
        {
            return Err(ServiceError::bad_request(
                "La dimensión de agrupación debe ser el campo simple seleccionado, nunca una agregación.",
            ));
        }
        for predicate in &query.filters {
            if !ALLOWED_FILTER_OPS.contains(&predicate.op.as_str())
                || predicate.expression.kind != "field_ref"
            {
                return Err(ServiceError::bad_request(
                    "El filtro analítico no tiene una traducción exacta al IR de interacción.",
                ));
            }
            reject_foreign_entity(query, &predicate.expression)?;
            binding_value(&predicate.expression, "validation", "", "filter_target")?;
        }
        Ok(())
    }

    pub async fn prepare(
        &self,
        principal: &Principal,
        project_id: &str,
        query: &QuerySpec,
        title: &str,
        version_id: Option<&str>,
    ) -> ServiceResult<PreparedDashboard> {
        Self::validate_query(query)?;
        let adapter = self.adapter_factory.create(principal);
        let inspected = adapter.inspect_project(project_id).await?;
        let head = inspected
            .get("head")
            .and_then(Value::as_object)
            .ok_or_else(|| ServiceError::bad_request("authoring head is missing"))?;
        let head_id = head
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("authoring head id is missing"))?;
        let head_version = head
            .get("version_number")
            .and_then(Value::as_i64)
            .ok_or_else(|| ServiceError::bad_request("authoring head version_number is missing"))?;
        let head_checksum = head
            .get("checksum")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("authoring head checksum is missing"))?;
        if let Some(expected_version) = version_id
            && head_id != expected_version
        {
            return Err(ServiceError::idempotency_conflict(
                "El análisis requiere la versión vigente para proponer cambios.",
            ));
        }
        let head_context = adapter.authoring_head_context(project_id).await?;
        let semantic = head_context.get("semantic").ok_or_else(|| {
            ServiceError::bad_request(
                "La propuesta requiere el modelo y la interacción del head canónico completo.",
            )
        })?;
        let interaction = head_context.get("interaction").ok_or_else(|| {
            ServiceError::bad_request(
                "La propuesta requiere el modelo y la interacción del head canónico completo.",
            )
        })?;
        if !semantic.is_object() || !interaction.is_object() {
            return Err(ServiceError::bad_request(
                "La propuesta requiere el modelo y la interacción del head canónico completo.",
            ));
        }
        let rechecked = adapter.inspect_project(project_id).await?;
        if rechecked.get("head") != inspected.get("head") {
            return Err(ServiceError::idempotency_conflict(
                "La versión cambió durante el preflight.",
            ));
        }
        let page_id = format!("analysis-{}", Uuid::new_v4().simple());
        let mut bindings = Vec::with_capacity(query.select.len());
        for (index, item) in query.select.iter().enumerate() {
            let role = if query
                .group_by
                .first()
                .is_some_and(|dim| dim == &item.expression)
            {
                "x_axis"
            } else {
                "value"
            };
            let alias = if item.alias.is_empty() {
                item.expression.name.as_str()
            } else {
                item.alias.as_str()
            };
            bindings.push(binding_value(
                &item.expression,
                &format!("{page_id}-{index}"),
                alias,
                role,
            )?);
        }
        let intent = if query.group_by.is_empty() && bindings.len() == 1 {
            "kpi_card"
        } else {
            "table"
        };
        let visual_id = format!("{page_id}-visual");
        let visual = json!({
            "visual_id": visual_id,
            "title": title,
            "intent": intent,
            "bindings": bindings,
            "geometry": {
                "x": 32,
                "y": 32,
                "width": 800,
                "height": 400,
            },
            "properties": {
                "query_limit": query.limit,
            },
        });
        let mut filters = Vec::with_capacity(query.filters.len());
        for (index, predicate) in query.filters.iter().enumerate() {
            let binding = binding_value(
                &predicate.expression,
                &index.to_string(),
                "",
                "filter_target",
            )?;
            let operator = filter_operator_name(&predicate.op).ok_or_else(|| {
                ServiceError::bad_request(
                    "El filtro analítico no tiene una traducción exacta al IR de interacción.",
                )
            })?;
            filters.push(json!({
                "filter_id": format!("{page_id}-filter-{index}"),
                "name": format!("Filtro {}", index + 1),
                "target_field": binding.get("field_name").cloned().unwrap_or(Value::Null),
                "operator": operator,
                "values": predicate.values,
            }));
        }
        let page = json!({
            "page_id": page_id,
            "name": title,
            "display_name": title,
            "visuals": [visual],
        });
        if let Some(verifier) = &self.round_trip_verifier {
            let compiled = verifier
                .compile_visual_query(semantic, interaction, project_id, &page, &visual_id, &filters)?
                .ok_or_else(|| {
                    ServiceError::bad_request(
                        "El visual propuesto no compila a una consulta ejecutable equivalente al análisis observado.",
                    )
                })?;
            let expected_fp = query_fingerprint(&self.planner.plan(query)?.query)?;
            let compiled_fp = query_fingerprint(&self.planner.plan(&compiled)?.query)?;
            if expected_fp != compiled_fp {
                return Err(ServiceError::bad_request(
                    "La consulta que ejecutaría el visual difiere de la consulta del análisis observado; propuesta rechazada.",
                ));
            }
        }
        Ok(PreparedDashboard {
            adapter,
            project_id: project_id.to_owned(),
            version_id: head_id.to_owned(),
            version_number: head_version,
            checksum: head_checksum.to_owned(),
            query: query.clone(),
            page,
            filters,
        })
    }

    pub async fn submit(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot: &AnalysisSnapshot,
        query: &QuerySpec,
        title: &str,
        prepared: Option<PreparedDashboard>,
    ) -> ServiceResult<Value> {
        if snapshot.tenant_id != principal.tenant_id || snapshot.project_id != project_id {
            return Err(ServiceError::bad_request(
                "El snapshot no pertenece a este proyecto.",
            ));
        }
        Self::validate_query(query)?;
        let mut resolved_query = query.clone();
        if analysis_checksum(&resolved_query.to_value())? != snapshot.query_hash {
            resolved_query = self.planner.plan(&resolved_query)?.query;
        }
        if analysis_checksum(&resolved_query.to_value())? != snapshot.query_hash {
            return Err(ServiceError::bad_request(
                "La consulta no corresponde a la evidencia del snapshot.",
            ));
        }
        let prepared = match prepared {
            Some(p) => p,
            None => {
                self.prepare(
                    principal,
                    project_id,
                    &resolved_query,
                    title,
                    Some(&snapshot.version_ref),
                )
                .await?
            }
        };
        if prepared.project_id != project_id
            || prepared.version_id != snapshot.version_ref
            || prepared.query.to_value() != resolved_query.to_value()
        {
            return Err(ServiceError::idempotency_conflict(
                "El candidato no corresponde al análisis observado.",
            ));
        }
        if snapshot.rows.is_empty() {
            return Err(ServiceError::bad_request(
                "La propuesta requiere resultados observados.",
            ));
        }
        if resolved_query.group_by.is_empty() && snapshot.rows.len() != 1 {
            return Err(ServiceError::bad_request(
                "El dashboard requiere agregaciones; no convierte filas limitadas en una métrica total.",
            ));
        }
        let mut page = prepared.page.clone();
        let evidence_refs: Vec<&str> = snapshot
            .evidence
            .iter()
            .map(|e| e.evidence_id.as_str())
            .collect();
        if let Some(visuals) = page.get_mut("visuals").and_then(Value::as_array_mut)
            && let Some(props) = visuals
                .first_mut()
                .and_then(|v| v.get_mut("properties"))
                .and_then(Value::as_object_mut)
        {
            props.insert(
                "analysis_snapshot_id".to_owned(),
                json!(snapshot.snapshot_id),
            );
            props.insert("analysis_query_hash".to_owned(), json!(snapshot.query_hash));
            props.insert("source_version_ref".to_owned(), json!(snapshot.version_ref));
            props.insert(
                "analysis_freshness".to_owned(),
                json!(snapshot.freshness.as_str()),
            );
            props.insert("evidence_refs".to_owned(), json!(evidence_refs));
        }
        let page_id = page
            .get("page_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let presentation_ops = vec![json!({
            "kind": "add",
            "target": "page",
            "name": page_id,
            "payload": page,
        })];
        let interaction_ops = vec![json!({
            "kind": "add",
            "target": "page",
            "name": page_id,
            "payload": {
                "page_id": page_id,
                "filters": prepared.filters,
            },
        })];
        let preview = prepared
            .adapter
            .preview_operations(&OperationsPreviewRequest {
                project_id,
                semantic_ops: None,
                presentation_ops: Some(&presentation_ops),
                interaction_ops: Some(&interaction_ops),
                expected_base_version_id: Some(&prepared.version_id),
                expected_base_version: Some(prepared.version_number),
                expected_base_checksum: Some(&prepared.checksum),
            })
            .await?;
        let preview_checksum = preview
            .get("base_checksum")
            .and_then(Value::as_str)
            .unwrap_or("");
        let preview_version = preview
            .get("base_version")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        if preview_checksum != prepared.checksum || preview_version != prepared.version_number {
            return Err(ServiceError::idempotency_conflict(
                "La versión cambió después del preflight.",
            ));
        }
        let message: String = format!("Dashboard desde análisis: {title}")
            .chars()
            .take(500)
            .collect();
        let proposal = prepared
            .adapter
            .request_authoring_proposal(&AuthoringProposalRequest {
                project_id,
                message: &message,
                semantic_ops: None,
                presentation_ops: Some(&presentation_ops),
                interaction_ops: Some(&interaction_ops),
                expected_base_version_id: Some(&prepared.version_id),
                expected_base_version: Some(prepared.version_number),
                expected_base_checksum: Some(&prepared.checksum),
                analysis_snapshot: Some(snapshot),
            })
            .await?;
        if proposal.get("base_checksum").and_then(Value::as_str) != Some(preview_checksum) {
            return Err(ServiceError::idempotency_conflict(
                "La versión cambió entre preview y propuesta.",
            ));
        }
        Ok(json!({
            "preview": Value::Object(preview),
            "proposal": Value::Object(proposal),
        }))
    }
}

#[async_trait]
impl DashboardProposer for DashboardProposalBridge {
    async fn propose_dashboard(
        &self,
        principal: &Principal,
        project_id: &str,
        snapshot: &AnalysisSnapshot,
        query: &QuerySpec,
        title: &str,
    ) -> ServiceResult<Value> {
        self.submit(principal, project_id, snapshot, query, title, None)
            .await
    }
}
