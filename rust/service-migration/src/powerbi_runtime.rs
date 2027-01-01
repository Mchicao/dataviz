use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use chrono::{NaiveDate, Utc};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value, json};

use crate::blocking::run_blocking;
use crate::errors::{migration_input_error, render_plan_worker_failed};
use crate::ir_compiler::{items, text};
use crate::ports::{
    LocalQueryExecutor, PowerBiCompilation, PowerBiHydration, QueryRunner, RuntimeFailure,
    RuntimeResultsMaterializer, RuntimeResultsRequest,
};
use crate::pyjson::python_repr;
use crate::query_runner::ParquetQueryRunner;
use crate::render_plan::{RenderPlanFailure, derive_render_plan};
use crate::staging::temporary_directory;

const RUNTIME_VERSION: &str = "2.0.0";
const PBIX_MODEL_PROTOCOL: &str = "dataviz.pbix-model.v4";
const EMBEDDED_M_PROTOCOL: &str = "dataviz.embedded-m.v1";
const OPAQUE_DAX: &str = "opaque_dax_execution_unavailable";
const QUERY_UNAVAILABLE: &str = "executable_query_unavailable";
const SLOW_QUERY: std::time::Duration = std::time::Duration::from_secs(5);
pub(crate) const QUERY_FAILED: &str = "query_execution_unavailable";
pub(crate) const EXTERNAL_SOURCE: &str = "external_datasource_requires_connector";

pub(crate) fn data_unavailable(reason: &str) -> Value {
    json!({"status": "data_unavailable", "reason": reason})
}

pub(crate) fn warning(code: &str, message: impl Into<String>) -> Value {
    json!({"code": code, "severity": "warning", "message": message.into()})
}

pub(crate) fn note_row_limits(runtime_results: &mut Value, visuals: Vec<Value>) {
    if visuals.is_empty() {
        return;
    }
    let notice = warning(
        "VISUAL_ROWS_LIMITED",
        format!(
            "{} visuals return more rows than one query may load, so they show the first ones.",
            visuals.len()
        ),
    );
    runtime_results["row_limited"] = visuals.into();
    match runtime_results["diagnostics"].as_array_mut() {
        Some(diagnostics) => diagnostics.push(notice),
        None => runtime_results["diagnostics"] = json!([notice]),
    }
}

fn opaque_dax_diagnostic() -> Value {
    warning(
        "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
        "Some visuals show no data because they use DAX formulas that could not be converted.",
    )
}

fn runtime_document(
    visuals: Map<String, Value>,
    forecasts: Value,
    diagnostics: Vec<Value>,
) -> Value {
    json!({
        "schema_version": RUNTIME_VERSION,
        "visuals": visuals,
        "forecast_models": forecasts,
        "diagnostics": diagnostics,
    })
}

fn opaque_metrics(model: &Value) -> HashSet<&str> {
    items(model, "metrics")
        .iter()
        .filter(|metric| text(&metric["expression"], "kind") == "opaque")
        .map(|metric| text(metric, "name"))
        .collect()
}

fn role_measures(visual: &Value) -> HashSet<&str> {
    visual["data_roles"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_str)
        .filter_map(|reference| reference.strip_prefix("measure:"))
        .collect()
}

fn query_measures(visual: &Value) -> HashSet<&str> {
    let mut pending: Vec<&Value> = items(&visual["query"], "select")
        .iter()
        .map(|item| &item["expression"])
        .collect();
    let mut measures = HashSet::new();
    while let Some(expression) = pending.pop() {
        if text(expression, "kind") == "measure_ref" {
            measures.insert(text(expression, "name"));
        }
        pending.extend(items(expression, "children"));
    }
    measures
}

pub fn layout_only_runtime(plan: &Value) -> ServiceResult<(Value, Value)> {
    let declared = items(plan, "visuals");
    let visuals: Map<String, Value> = declared
        .iter()
        .map(|visual| {
            (
                text(visual, "name").to_owned(),
                if visual["kind"] == "image" {
                    json!({})
                } else {
                    data_unavailable("data_model_absent")
                },
            )
        })
        .collect();
    if visuals.is_empty() || visuals.len() != declared.len() {
        return Err(migration_input_error(
            "VISUALS",
            "The PBIX report has missing or ambiguous visual identities.",
        ));
    }
    let total = visuals.len();
    let unavailable = declared
        .iter()
        .filter(|visual| visual["kind"] != "image")
        .count();
    let serving = json!({
        "mode": "layout_only",
        "extractor": "rust_pbix_layout",
        "data_model_member_present": false,
        "materialized_datasources": [],
        "unavailable_visuals_by_reason": if unavailable == 0 { json!({}) } else { json!({"data_model_absent":unavailable}) },
        "cache": "idempotency_result",
        "visuals": {"total": total, "data_unavailable": unavailable},
    });
    let diagnostics = vec![warning(
        "PBIX_LAYOUT_ONLY",
        "Only report layout was imported. Data, calculations and model security were not imported.",
    )];
    Ok((runtime_document(visuals, json!({}), diagnostics), serving))
}

pub fn unmaterialized_runtime(plan: &Value, model: &Value, decoder_missing: bool) -> Value {
    let opaque = opaque_metrics(model);
    let reason = if decoder_missing {
        "decoder_not_configured"
    } else {
        EXTERNAL_SOURCE
    };
    let mut requires_dax = false;
    let mut visuals = Map::new();
    for visual in items(plan, "visuals") {
        if visual["kind"] == "image" {
            visuals.insert(text(visual, "name").to_owned(), json!({}));
            continue;
        }
        let mut state = data_unavailable(reason);
        if !role_measures(visual).is_disjoint(&opaque)
            || !query_measures(visual).is_disjoint(&opaque)
        {
            state["required_capabilities"] = json!(["dax_execution"]);
            requires_dax = true;
        }
        visuals.insert(text(visual, "name").to_owned(), state);
    }
    let mut diagnostics = vec![if decoder_missing {
        warning(
            "DECODER_NOT_CONFIGURED",
            "Power BI partitions were not evaluated because the embedded M decoder is not configured.",
        )
    } else {
        warning(
            "EXTERNAL_DATA_REQUIRED",
            "Power BI model metadata imported; runtime data requires a configured connector.",
        )
    }];
    if requires_dax {
        diagnostics.push(opaque_dax_diagnostic());
    }
    runtime_document(visuals, json!({}), diagnostics)
}

fn visual_names(plan: &Value) -> Vec<&str> {
    let mut names: Vec<_> = items(plan, "visuals")
        .iter()
        .map(|visual| text(visual, "name"))
        .collect();
    names.sort_unstable();
    names
}

fn unbound_visuals(presentation: &Value) -> HashSet<&str> {
    items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| {
            let properties = &visual["properties"];
            items(visual, "bindings").is_empty()
                && properties.get("query_unavailable_reason").is_some()
                && text(properties, "pbir_visual_type") != "qnaVisual"
        })
        .map(|visual| text(visual, "visual_id"))
        .collect()
}

fn has_relative_dates(query: &Value) -> bool {
    ["filters", "selections"]
        .into_iter()
        .flat_map(|key| items(query, key))
        .any(|predicate| text(predicate, "op") == "relative_date")
}

pub async fn hydrated_runtime(
    compilation: &PowerBiCompilation,
    hydration: &PowerBiHydration,
    runtime: &dyn RuntimeResultsMaterializer,
    executor: Arc<dyn LocalQueryExecutor>,
) -> ServiceResult<(Value, Value)> {
    hydrated_runtime_at(
        compilation,
        hydration,
        runtime,
        executor,
        Utc::now().date_naive(),
    )
    .await
}

pub async fn hydrated_runtime_at(
    compilation: &PowerBiCompilation,
    hydration: &PowerBiHydration,
    runtime: &dyn RuntimeResultsMaterializer,
    executor: Arc<dyn LocalQueryExecutor>,
    anchor: NaiveDate,
) -> ServiceResult<(Value, Value)> {
    let owned = compilation.clone();
    let derived = run_blocking(move || {
        match derive_render_plan(
            &owned.semantic_model,
            &owned.presentation_ir,
            &owned.interaction_ir,
        ) {
            Ok(body) => Ok(Some(body)),
            Err(RenderPlanFailure::Invalid) => Ok(None),
            Err(RenderPlanFailure::Worker) => Err(render_plan_worker_failed()),
        }
    })
    .await?
    .filter(|derived| visual_names(derived) == visual_names(&compilation.render_plan));
    let Some(derived) = derived else {
        let mut results =
            unmaterialized_runtime(&compilation.render_plan, &compilation.semantic_model, false);
        if let Some(diagnostics) = results["diagnostics"].as_array_mut() {
            diagnostics.push(warning(
                "RENDER_PLAN_DERIVATION_MISMATCH",
                "The executable render plan does not match the imported visuals.",
            ));
        }
        return Ok((compilation.render_plan.clone(), results));
    };

    let work_dir = temporary_directory("dataviz-pbix-duck-")?;
    let runner = {
        let model = compilation.semantic_model.clone();
        let datasets = hydration.datasets.clone();
        let path = work_dir.path().to_owned();
        run_blocking(move || ParquetQueryRunner::new(executor, model, datasets, path)).await?
    };
    let opaque = opaque_metrics(&compilation.semantic_model);
    let unbound = unbound_visuals(&compilation.presentation_ir);
    let mut visuals = Map::new();
    let mut forecasts = Map::new();
    let mut reasons = BTreeSet::new();
    let mut relative = false;
    let mut row_limited = Vec::new();
    for visual in items(&derived, "visuals") {
        let name = text(visual, "name");
        let query = visual.get("query").filter(|query| !query.is_null());
        let missing = query.and_then(|query| {
            std::iter::once(text(query, "from_datasource"))
                .chain(items(query, "facts").iter().filter_map(Value::as_str))
                .find(|source| !hydration.datasets.contains_key(*source))
        });
        let unavailable = if unbound.contains(name) {
            QUERY_UNAVAILABLE.to_owned()
        } else if !role_measures(visual).is_disjoint(&opaque)
            || !query_measures(visual).is_disjoint(&opaque)
        {
            OPAQUE_DAX.to_owned()
        } else if let Some(source) = missing {
            hydration
                .source(source)
                .and_then(|status| status.reason.clone())
                .filter(|reason| !reason.is_empty())
                .unwrap_or_else(|| EXTERNAL_SOURCE.to_owned())
        } else {
            relative |= query.is_some_and(has_relative_dates);
            let plan = json!({
                "schema_version": derived["schema_version"],
                "visuals": [visual],
                "interactions": [],
                "description": "",
            });
            let started = std::time::Instant::now();
            let outcome = runtime
                .materialize_runtime_results(RuntimeResultsRequest {
                    render_plan: &plan,
                    semantic_model: &compilation.semantic_model,
                    datasets: &hydration.datasets,
                    query_runner: Some(&runner as &dyn QueryRunner),
                    anchor: Some(anchor),
                    isolate_failures: false,
                })
                .await;
            if started.elapsed() > SLOW_QUERY {
                tracing::warn!(
                    visual = name,
                    seconds = started.elapsed().as_secs(),
                    "visual_query_slow"
                );
            }
            match outcome {
                Ok(results) => {
                    let state = results["visuals"].get(name).cloned().ok_or_else(|| {
                        ServiceError::internal("runtime results are missing a visual")
                    })?;
                    if state["status"] == "data_unavailable"
                        && state["reason"] == "query_unavailable"
                    {
                        reasons.insert(QUERY_UNAVAILABLE.to_owned());
                    }
                    visuals.insert(name.to_owned(), state);
                    row_limited.extend(items(&results, "row_limited").iter().cloned());
                    if let Some(models) = results["forecast_models"].as_object() {
                        forecasts.extend(models.clone());
                    }
                    continue;
                }
                Err(RuntimeFailure::OpaqueDax) => OPAQUE_DAX.to_owned(),
                Err(RuntimeFailure::Runtime(error)) if query.is_some() => {
                    tracing::warn!(visual = name, %error, "visual_query_failed");
                    QUERY_FAILED.to_owned()
                }
                Err(RuntimeFailure::Runtime(_)) => QUERY_UNAVAILABLE.to_owned(),
                Err(RuntimeFailure::Service(error))
                    if error.code == "QUERY_EXPANDED_FILTER_CONTEXT" =>
                {
                    "expanded_filter_context".to_owned()
                }
                Err(RuntimeFailure::Service(error))
                    if error.code == "QUERY_INVALID_SHIFT_PERIOD" =>
                {
                    "invalid_shift_period".to_owned()
                }
                Err(failure) if failure.concerns_one_query() => {
                    tracing::warn!(?failure, "visual_query_failed");
                    QUERY_FAILED.to_owned()
                }
                Err(failure) => return Err(failure.into_service_error()),
            }
        };
        let mut state = data_unavailable(&unavailable);
        if unavailable == OPAQUE_DAX {
            state["required_capabilities"] = json!(["dax_execution"]);
        }
        visuals.insert(name.to_owned(), state);
        reasons.insert(unavailable);
    }

    let mut diagnostics: Vec<_> = hydration
        .sources
        .iter()
        .filter(|(_, status)| !status.is_materialized())
        .map(|(name, status)| {
            warning(
                "POWER_BI_SOURCE_UNAVAILABLE",
                format!(
                    "Table {} was not materialized: {}.",
                    python_repr(name),
                    status.reason.as_deref().unwrap_or("None")
                ),
            )
        })
        .collect();
    if reasons.contains(OPAQUE_DAX) {
        diagnostics.push(opaque_dax_diagnostic());
    }
    if reasons.contains("expanded_filter_context") {
        diagnostics.push(warning("QUERY_EXPANDED_FILTER_CONTEXT",
            "Some measures change filters while grouping by related rows. Review the relationship or group by a unique lookup key to avoid double counting."));
    }
    if reasons.contains("invalid_shift_period") {
        diagnostics.push(warning("QUERY_INVALID_SHIFT_PERIOD",
            "A date shift could not be evaluated. Select a continuous date range or a complete calendar period."));
    }
    if reasons.contains(QUERY_UNAVAILABLE) {
        diagnostics.push(warning(
            "QUERY_UNAVAILABLE",
            "Some visuals have no executable query. Review their field bindings, filters and table relationships.",
        ));
    }
    if reasons.contains(QUERY_FAILED) {
        diagnostics.push(warning(
            "QUERY_EXECUTION_UNAVAILABLE",
            "Some visuals show no data because their calculation failed.",
        ));
    }
    let mut results = runtime_document(visuals, forecasts.into(), diagnostics);
    note_row_limits(&mut results, row_limited);
    if relative {
        results["as_of"] = anchor.format("%Y-%m-%d").to_string().into();
    }
    Ok((derived, results))
}

pub fn powerbi_serving(
    hydration: &PowerBiHydration,
    runtime_results: &Value,
    vertipaq: bool,
) -> Value {
    let states = runtime_results["visuals"].as_object();
    let mut reasons = std::collections::BTreeMap::new();
    for state in states.into_iter().flat_map(Map::values) {
        if state["status"] == "data_unavailable" {
            let reason = state["reason"].as_str().unwrap_or("unknown");
            *reasons.entry(reason).or_insert(0usize) += 1;
        }
    }
    let unavailable_visuals: usize = reasons.values().sum();
    let mut unavailable: Vec<_> = hydration
        .sources
        .iter()
        .filter(|(_, status)| !status.is_materialized())
        .map(|(name, _)| name.as_str())
        .collect();
    unavailable.sort_unstable();
    let mode = if hydration.datasets.is_empty() {
        "external_data_required"
    } else if !unavailable.is_empty() || unavailable_visuals > 0 {
        "partial"
    } else {
        "extract"
    };
    let mut decoder = json!({
        "protocol": if vertipaq { PBIX_MODEL_PROTOCOL } else { EMBEDDED_M_PROTOCOL },
        "sha256": hydration.decoder_sha256,
    });
    if vertipaq {
        decoder["versions"] = hydration.decoder_versions.clone().unwrap_or(Value::Null);
    }
    let sources: Map<String, Value> = hydration
        .sources
        .iter()
        .map(|(name, status)| {
            (
                name.clone(),
                json!({
                    "status": status.status,
                    "reason": status.reason,
                    "rows": status.rows,
                    "partitions": status.partitions,
                }),
            )
        })
        .collect();
    json!({
        "mode": mode,
        "unavailable_visuals_by_reason": reasons,
        "materialized_datasources": hydration.datasets.keys().collect::<Vec<_>>(),
        "unavailable_datasources": unavailable,
        "sources": sources,
        "visuals": {
            "total": states.map_or(0, Map::len),
            "data_unavailable": unavailable_visuals,
        },
        "decoder": decoder,
        "cache": "idempotency_result",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::SourceStatus;

    fn plan() -> Value {
        json!({"visuals": [
            {"name": "card", "data_roles": {"value": "measure:Opaque"}, "query": null},
            {"name": "table", "data_roles": {"value": "entity:Sales.Amount"}, "query": null}
        ]})
    }

    #[test]
    fn opaque_dax_is_reported_and_never_evaluated() {
        let model = json!({"metrics": [{"name": "Opaque", "expression": {"kind": "opaque"}}]});
        let runtime = unmaterialized_runtime(&plan(), &model, false);
        assert_eq!(
            runtime["visuals"]["card"],
            json!({
                "status": "data_unavailable",
                "reason": "external_datasource_requires_connector",
                "required_capabilities": ["dax_execution"],
            })
        );
        assert!(
            runtime["visuals"]["table"]
                .get("required_capabilities")
                .is_none()
        );
        let codes: Vec<_> = items(&runtime, "diagnostics")
            .iter()
            .map(|diagnostic| text(diagnostic, "code"))
            .collect();
        assert_eq!(
            codes,
            ["EXTERNAL_DATA_REQUIRED", "OPAQUE_DAX_EXECUTION_UNAVAILABLE"]
        );
    }

    #[test]
    fn measures_inside_queries_also_require_dax() {
        let visual = json!({"query": {"select": [{"expression": {
            "kind": "binary",
            "children": [{"kind": "measure_ref", "name": "Opaque"}]
        }}]}});
        assert_eq!(query_measures(&visual), HashSet::from(["Opaque"]));
    }

    #[test]
    fn layout_images_do_not_require_an_embedded_data_model() {
        let plan =
            json!({"visuals":[{"name":"Logo","kind":"image"},{"name":"Sales","kind":"card"}]});
        let (runtime, serving) = layout_only_runtime(&plan).unwrap();
        assert_eq!(runtime["visuals"]["Logo"], json!({}));
        assert_eq!(serving["visuals"]["data_unavailable"], 1);
        assert_eq!(
            serving["unavailable_visuals_by_reason"],
            json!({"data_model_absent":1})
        );
    }

    #[test]
    fn layout_imports_require_unique_visuals() {
        let (runtime, serving) = layout_only_runtime(&plan()).unwrap();
        assert_eq!(runtime["visuals"]["card"]["reason"], "data_model_absent");
        assert_eq!(serving["mode"], "layout_only");
        for visuals in [json!([]), json!([{"name": "a"}, {"name": "a"}])] {
            assert_eq!(
                layout_only_runtime(&json!({"visuals": visuals}))
                    .unwrap_err()
                    .code,
                "MIGRATION_INPUT_VISUALS"
            );
        }
    }

    #[test]
    fn serving_lists_the_sources_that_have_no_data() {
        let hydration = PowerBiHydration {
            sources: vec![(
                "Sales".into(),
                SourceStatus {
                    status: "data_unavailable".into(),
                    reason: Some("decoder_not_configured".into()),
                    rows: None,
                    partitions: 1,
                },
            )],
            ..PowerBiHydration::default()
        };
        let runtime = unmaterialized_runtime(&plan(), &json!({}), true);
        let serving = powerbi_serving(&hydration, &runtime, false);
        assert_eq!(serving["mode"], "external_data_required");
        assert_eq!(serving["unavailable_datasources"], json!(["Sales"]));
        assert_eq!(
            serving["decoder"],
            json!({"protocol": "dataviz.embedded-m.v1", "sha256": null})
        );
    }
}
