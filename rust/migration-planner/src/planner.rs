use std::path::Path;

use serde_json::{Map, Value, json};

pub const REDACTED: &str = "[REDACTED]";
pub const EXPECTED_RESULT_DEFAULT: &str =
    "Inventario y plan acotados a los artefactos autorizados; no implica migración universal.";

const SENSITIVE_KEYS: [&str; 10] = [
    "server",
    "database",
    "schema",
    "table",
    "custom_sql",
    "raw_sql",
    "sql",
    "file_path",
    "path",
    "artifact_path",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationEffort {
    pub complexity_level: String,
    pub estimated_hours: i64,
    pub rationale: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EffortCalcInput {
    pub lod_count: i64,
    pub table_calc_count: i64,
}

#[derive(Clone, Debug)]
pub struct AuditInput {
    pub workbook_name: String,
    pub datasources_count: usize,
    pub worksheets_count: i64,
    pub dashboards_count: i64,
    pub total_columns: i64,
}

#[derive(Clone, Debug)]
pub struct SqlIssueInput {
    pub issue_type: String,
    pub severity: String,
    pub description: String,
    pub suggestion: String,
}

#[derive(Clone, Debug)]
pub struct ConnectionDatasourceInput {
    pub name: String,
    pub caption: String,
    pub connection_type: String,
    pub table: Option<String>,
    pub schema: Option<String>,
    pub server: Option<String>,
    pub database: Option<String>,
    pub custom_sql: Option<String>,
    pub issues: Vec<SqlIssueInput>,
}

#[derive(Clone, Debug)]
pub struct CalculatedFieldInput {
    pub name: String,
    pub calc_type: String,
    pub complexity_score: i64,
    pub referenced_columns: Vec<String>,
    pub used_by_worksheets: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CalcPlanInput {
    pub total_calculations: i64,
    pub lod_count: i64,
    pub table_calc_count: i64,
    pub calculated_fields: Vec<CalculatedFieldInput>,
}

#[derive(Clone, Debug)]
pub struct PlanGenerateInput {
    pub generated_at: String,
    pub audit: AuditInput,
    pub conn: Option<Vec<ConnectionDatasourceInput>>,
    pub calc: Option<CalcPlanInput>,
    pub opt_high_priority: Option<i64>,
    pub filters: Vec<Value>,
    pub interactions: Vec<Value>,
    pub dependencies: Vec<Value>,
    pub evidence: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct MigrationPlan {
    pub workbook_name: String,
    pub generated_at: String,
    pub summary: String,
    pub effort: MigrationEffort,
    pub risks: Vec<String>,
    pub strategy_steps: Vec<String>,
    pub coverage: Map<String, Value>,
    pub sources: Vec<Value>,
    pub visuals: Vec<Value>,
    pub calculations: Vec<Value>,
    pub filters: Vec<Value>,
    pub interactions: Vec<Value>,
    pub dependencies: Vec<Value>,
    pub manual_work: Vec<String>,
    pub recommendations: Vec<Value>,
    pub expected_result: String,
    pub evidence: Vec<Value>,
    pub universal_migration_claim: bool,
}

#[derive(Clone, Debug)]
pub struct MarkdownPlanInput {
    pub workbook_name: String,
    pub generated_at: String,
    pub summary: String,
    pub expected_result: String,
    pub effort: MigrationEffort,
    pub risks: Vec<String>,
    pub manual_work: Vec<String>,
    pub strategy_steps: Vec<String>,
}

fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEYS.contains(&key)
}

pub fn json_safe(
    value: &Value,
    local_only: bool,
    key: Option<&str>,
) -> Result<Value, &'static str> {
    if !local_only
        && let Some(k) = key
        && is_sensitive_key(k)
        && !value.is_null()
    {
        return Ok(Value::String(REDACTED.to_owned()));
    }
    match value {
        Value::Null | Value::Bool(_) => Ok(value.clone()),
        Value::Number(num) => {
            if let Some(f) = num.as_f64()
                && !f.is_finite()
            {
                return Err("non_finite_float");
            }
            Ok(value.clone())
        }
        Value::String(s) => {
            if !local_only && Path::new(s).is_absolute() {
                return Ok(Value::String(REDACTED.to_owned()));
            }
            Ok(Value::String(s.clone()))
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(json_safe(item, local_only, None)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (item_key, item_value) in map {
                out.insert(
                    item_key.clone(),
                    json_safe(item_value, local_only, Some(item_key.as_str()))?,
                );
            }
            Ok(Value::Object(out))
        }
    }
}

pub fn calculate_effort(
    datasources_count: usize,
    total_columns: i64,
    conn_types: Option<&[String]>,
    calc: Option<&EffortCalcInput>,
    opt_high_priority: Option<i64>,
) -> Result<MigrationEffort, &'static str> {
    let mut base_hours: i64 = 4;
    let mut rationale = vec!["Tiempo base de configuración y validación (4h)".to_owned()];
    let mut complexity = "Low";

    let cols_score = (datasources_count as f64) + (total_columns as f64 / 50.0);
    if cols_score > 10.0 {
        base_hours = base_hours.checked_add(4).ok_or("int_overflow")?;
        rationale.push("Alta cantidad de columnas/datasources (+4h)".to_owned());
        complexity = "Medium";
    }

    if let Some(types) = conn_types {
        let custom_sql_count = types.iter().filter(|t| t.as_str() == "custom_sql").count() as i64;
        if custom_sql_count > 0 {
            let added = 4i64.checked_mul(custom_sql_count).ok_or("int_overflow")?;
            base_hours = base_hours.checked_add(added).ok_or("int_overflow")?;
            rationale.push(format!(
                "{custom_sql_count} Custom SQL detectados - requiere reescritura (+{added}h)"
            ));
            complexity = "Medium";
        }
    }

    if let Some(calc_input) = calc {
        if calc_input.lod_count > 0 {
            let hours = calc_input.lod_count.checked_mul(2).ok_or("int_overflow")?;
            base_hours = base_hours.checked_add(hours).ok_or("int_overflow")?;
            rationale.push(format!(
                "{} cálculos LOD complejos (+{hours}h)",
                calc_input.lod_count
            ));
            if calc_input.lod_count > 5 {
                complexity = "High";
            }
        }
        if calc_input.table_calc_count > 0 {
            let hours = calc_input
                .table_calc_count
                .checked_mul(3)
                .ok_or("int_overflow")?;
            base_hours = base_hours.checked_add(hours).ok_or("int_overflow")?;
            rationale.push(format!(
                "{} Table Calculations (RANK, RUNNING) (+{hours}h)",
                calc_input.table_calc_count
            ));
            complexity = "High";
        }
    }

    if let Some(high_priority_count) = opt_high_priority
        && high_priority_count > 0
    {
        let added = 2i64
            .checked_mul(high_priority_count)
            .ok_or("int_overflow")?;
        base_hours = base_hours.checked_add(added).ok_or("int_overflow")?;
        rationale.push(format!(
            "{high_priority_count} optimizaciones de alta prioridad requeridas (+{added}h)"
        ));
    }

    if base_hours > 40 {
        complexity = "Critical";
    } else if base_hours > 20 && complexity != "High" {
        complexity = "Medium";
    }

    Ok(MigrationEffort {
        complexity_level: complexity.to_owned(),
        estimated_hours: base_hours,
        rationale,
    })
}

pub fn generate_migration_plan(input: PlanGenerateInput) -> Result<MigrationPlan, &'static str> {
    let conn_types: Option<Vec<String>> = input
        .conn
        .as_ref()
        .map(|items| items.iter().map(|ds| ds.connection_type.clone()).collect());
    let effort_calc = input.calc.as_ref().map(|c| EffortCalcInput {
        lod_count: c.lod_count,
        table_calc_count: c.table_calc_count,
    });
    let effort = calculate_effort(
        input.audit.datasources_count,
        input.audit.total_columns,
        conn_types.as_deref(),
        effort_calc.as_ref(),
        input.opt_high_priority,
    )?;

    let mut risks = Vec::new();
    let mut manual_work = Vec::new();

    if let Some(datasources) = &input.conn
        && datasources
            .iter()
            .any(|ds| ds.connection_type == "custom_sql")
    {
        risks.push(
            "Uso de Custom SQL puede degradar performance en Power BI (impedir Query Folding)."
                .to_owned(),
        );
        manual_work.push(
            "Revisar y validar cada Custom SQL antes de reemplazarlo por una vista o consulta nativa."
                .to_owned(),
        );
    }

    if let Some(calc) = &input.calc {
        if calc.table_calc_count > 5 {
            risks.push(
                "Alto uso de Table Calculations: difícil replicación exacta en DAX.".to_owned(),
            );
        }
        if calc.lod_count != 0 || calc.table_calc_count != 0 {
            manual_work.push(
                "Validar manualmente el contexto de cada cálculo LOD o Table Calculation en DAX."
                    .to_owned(),
            );
        }
    }

    if input.audit.total_columns > 100 {
        risks.push("Modelo muy ancho (muchas columnas): posible impacto en memoria.".to_owned());
    }

    let mut strategy = vec![
        "**Preparación**: Crear vistas en base de datos para eliminar Custom SQL.".to_owned(),
        "**Modelado**: Importar tablas limpias a Power BI y establecer relaciones.".to_owned(),
    ];

    if let Some(calc) = &input.calc
        && (calc.lod_count > 0 || calc.table_calc_count > 0)
    {
        strategy.push(
            "**Cálculos**: Migrar cálculos LOD a medidas DAX usando `CALCULATE`. Reemplazar Table Calcs por medidas con `RANKX` o ventanas temporales.".to_owned(),
        );
    } else {
        strategy.push(
            "**Cálculos**: Migrar cálculos simples a columnas calculadas o medidas básicas."
                .to_owned(),
        );
    }

    strategy.push(
        "**Visualización**: Recrear los dashboards usando los visuales nativos de Power BI."
            .to_owned(),
    );
    strategy.push("**Validación**: Comparar cifras totales entre Tableau y Power BI.".to_owned());

    let source_items: Vec<Value> = match &input.conn {
        Some(datasources) => datasources
            .iter()
            .map(|ds| {
                let issues: Vec<Value> = ds
                    .issues
                    .iter()
                    .map(|issue| {
                        json!({
                            "issue_type": issue.issue_type,
                            "severity": issue.severity,
                            "description": issue.description,
                            "suggestion": issue.suggestion,
                        })
                    })
                    .collect();
                json!({
                    "name": ds.name,
                    "caption": ds.caption,
                    "type": ds.connection_type,
                    "table": ds.table,
                    "schema": ds.schema,
                    "server": ds.server,
                    "database": ds.database,
                    "custom_sql": ds.custom_sql,
                    "issues": issues,
                })
            })
            .collect(),
        None => Vec::new(),
    };

    let calculation_items: Vec<Value> = match &input.calc {
        Some(calc) => calc
            .calculated_fields
            .iter()
            .map(|item| {
                let mut referenced = item.referenced_columns.clone();
                referenced.sort();
                let mut worksheets = item.used_by_worksheets.clone();
                worksheets.sort();
                json!({
                    "name": item.name,
                    "type": item.calc_type,
                    "complexity": item.complexity_score,
                    "referenced_columns": referenced,
                    "used_by_worksheets": worksheets,
                })
            })
            .collect(),
        None => Vec::new(),
    };

    let visual_items = vec![
        json!({"kind": "worksheet", "count": input.audit.worksheets_count}),
        json!({"kind": "dashboard", "count": input.audit.dashboards_count}),
    ];

    let mut coverage = Map::new();
    coverage.insert("status".to_owned(), Value::String("incomplete".to_owned()));
    coverage.insert("complete".to_owned(), Value::Bool(false));
    coverage.insert(
        "reason".to_owned(),
        Value::String(
            "Structural planning coverage does not prove runtime or visual equivalence.".to_owned(),
        ),
    );
    coverage.insert("sources".to_owned(), json!(source_items.len()));
    coverage.insert("visuals".to_owned(), json!(input.audit.worksheets_count));
    coverage.insert("calculations".to_owned(), json!(calculation_items.len()));
    coverage.insert("filters".to_owned(), json!(input.filters.len()));
    coverage.insert("interactions".to_owned(), json!(input.interactions.len()));
    coverage.insert("dependencies".to_owned(), json!(input.dependencies.len()));

    if manual_work.is_empty() {
        manual_work.push(
            "Revisar visuales, filtros, interacciones y cifras con evidencia del artefacto autorizado."
                .to_owned(),
        );
    }

    let mut recommendations = Vec::with_capacity(risks.len() + manual_work.len());
    for risk in &risks {
        recommendations.push(json!({
            "kind": "risk",
            "message": risk,
            "evidence": input.evidence.clone(),
        }));
    }
    for item in &manual_work {
        recommendations.push(json!({
            "kind": "manual_work",
            "message": item,
            "evidence": input.evidence.clone(),
        }));
    }

    let total_calcs = input.calc.as_ref().map_or(0, |c| c.total_calculations);
    let summary = format!(
        "Workbook con {} fuentes de datos y {} columnas total. Se han detectado {} campos calculados. La migración se clasifica como de complejidad **{}**.",
        input.audit.datasources_count,
        input.audit.total_columns,
        total_calcs,
        effort.complexity_level
    );

    Ok(MigrationPlan {
        workbook_name: input.audit.workbook_name,
        generated_at: input.generated_at,
        summary,
        effort,
        risks,
        strategy_steps: strategy,
        coverage,
        sources: source_items,
        visuals: visual_items,
        calculations: calculation_items,
        filters: input.filters,
        interactions: input.interactions,
        dependencies: input.dependencies,
        manual_work,
        recommendations,
        expected_result: EXPECTED_RESULT_DEFAULT.to_owned(),
        evidence: input.evidence,
        universal_migration_claim: false,
    })
}

pub fn migration_plan_to_dict(
    plan_obj: &Map<String, Value>,
    local_only: bool,
) -> Result<Value, &'static str> {
    let effort_obj = plan_obj
        .get("effort")
        .and_then(Value::as_object)
        .ok_or("bad_effort_payload")?;
    let mut effort_map = Map::new();
    effort_map.insert(
        "complexity_level".to_owned(),
        effort_obj
            .get("complexity_level")
            .ok_or("bad_effort_payload")?
            .clone(),
    );
    effort_map.insert(
        "estimated_hours".to_owned(),
        effort_obj
            .get("estimated_hours")
            .ok_or("bad_effort_payload")?
            .clone(),
    );
    effort_map.insert(
        "rationale".to_owned(),
        effort_obj
            .get("rationale")
            .ok_or("bad_effort_payload")?
            .clone(),
    );

    let coverage_obj = plan_obj
        .get("coverage")
        .and_then(Value::as_object)
        .ok_or("bad_coverage_payload")?;
    let mut coverage_map = coverage_obj.clone();
    if !coverage_map.contains_key("status") {
        coverage_map.insert("status".to_owned(), Value::String("incomplete".to_owned()));
    }
    if !coverage_map.contains_key("complete") {
        coverage_map.insert("complete".to_owned(), Value::Bool(false));
    }

    let expected_result = plan_obj
        .get("expected_result")
        .ok_or("bad_plan_payload")?
        .clone();

    let mut payload = Map::new();
    payload.insert(
        "workbook_name".to_owned(),
        plan_obj
            .get("workbook_name")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "generated_at".to_owned(),
        plan_obj
            .get("generated_at")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "summary".to_owned(),
        plan_obj.get("summary").ok_or("bad_plan_payload")?.clone(),
    );
    payload.insert("effort".to_owned(), Value::Object(effort_map));
    payload.insert("scope".to_owned(), expected_result.clone());
    payload.insert(
        "universal_migration_claim".to_owned(),
        plan_obj
            .get("universal_migration_claim")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert("coverage".to_owned(), Value::Object(coverage_map));
    payload.insert(
        "sources".to_owned(),
        plan_obj.get("sources").ok_or("bad_plan_payload")?.clone(),
    );
    payload.insert(
        "visuals".to_owned(),
        plan_obj.get("visuals").ok_or("bad_plan_payload")?.clone(),
    );
    payload.insert(
        "calculations".to_owned(),
        plan_obj
            .get("calculations")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "filters".to_owned(),
        plan_obj.get("filters").ok_or("bad_plan_payload")?.clone(),
    );
    payload.insert(
        "interactions".to_owned(),
        plan_obj
            .get("interactions")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "dependencies".to_owned(),
        plan_obj
            .get("dependencies")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "risks".to_owned(),
        plan_obj.get("risks").ok_or("bad_plan_payload")?.clone(),
    );
    payload.insert(
        "manual_work".to_owned(),
        plan_obj
            .get("manual_work")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "recommendations".to_owned(),
        plan_obj
            .get("recommendations")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert("expected_result".to_owned(), expected_result);
    payload.insert(
        "strategy_steps".to_owned(),
        plan_obj
            .get("strategy_steps")
            .ok_or("bad_plan_payload")?
            .clone(),
    );
    payload.insert(
        "evidence".to_owned(),
        plan_obj.get("evidence").ok_or("bad_plan_payload")?.clone(),
    );

    json_safe(&Value::Object(payload), local_only, None)
}

pub fn migration_plan_to_markdown(plan: &MarkdownPlanInput) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# 🚀 Plan de Migración: {}", plan.workbook_name));
    lines.push(format!(
        "*Generado el: {} por BI Bridge Studio*",
        plan.generated_at
    ));
    lines.push(String::new());

    lines.push("## 📊 Resumen Ejecutivo".to_owned());
    lines.push(plan.summary.clone());
    lines.push(format!("**Alcance**: {}", plan.expected_result));
    lines.push(String::new());

    lines.push("## ⏱️ Estimación de Esfuerzo".to_owned());
    lines.push(format!(
        "**Nivel de Complejidad**: {}",
        plan.effort.complexity_level
    ));
    lines.push(format!(
        "**Esfuerzo Estimado**: {} horas",
        plan.effort.estimated_hours
    ));
    lines.push("\n**Justificación**:".to_owned());
    for r in &plan.effort.rationale {
        lines.push(format!("- {r}"));
    }
    lines.push(String::new());

    if !plan.risks.is_empty() {
        lines.push("## ⚠️ Riesgos Identificados".to_owned());
        for risk in &plan.risks {
            lines.push(format!("- 🔴 {risk}"));
        }
        lines.push(String::new());
    }

    if !plan.manual_work.is_empty() {
        lines.push("## 🛠️ Trabajo Manual Requerido".to_owned());
        for item in &plan.manual_work {
            lines.push(format!("- {item}"));
        }
        lines.push(String::new());
    }

    lines.push("## 👣 Estrategia de Migración".to_owned());
    for (idx, step) in plan.strategy_steps.iter().enumerate() {
        lines.push(format!("{}. {step}", idx + 1));
    }

    lines.join("\n")
}
