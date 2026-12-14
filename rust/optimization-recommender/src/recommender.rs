use regex::Regex;
use std::sync::LazyLock;

static IF_DETECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bIF\b|\bIIF(?:[\s\x1c-\x1f])*\(").unwrap());
static IF_BRANCH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bIF\b|\bELSEIF\b|\bIIF(?:[\s\x1c-\x1f])*\(").unwrap());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecommendationType {
    CreateView,
    HideColumns,
    FixCustomSql,
    AddFilter,
    MaterializeCalc,
    ChangeDatatype,
}

impl RecommendationType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CreateView => "create_view",
            Self::HideColumns => "hide_columns",
            Self::FixCustomSql => "fix_custom_sql",
            Self::AddFilter => "add_filter",
            Self::MaterializeCalc => "materialize_calc",
            Self::ChangeDatatype => "change_datatype",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "create_view" => Some(Self::CreateView),
            "hide_columns" => Some(Self::HideColumns),
            "fix_custom_sql" => Some(Self::FixCustomSql),
            "add_filter" => Some(Self::AddFilter),
            "materialize_calc" => Some(Self::MaterializeCalc),
            "change_datatype" => Some(Self::ChangeDatatype),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    High,
    Medium,
    Low,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }

    pub fn order(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Low => 2,
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::High => "🔴",
            Self::Medium => "🟡",
            Self::Low => "🟢",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Easy,
    Medium,
    Hard,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Easy => "easy",
            Self::Medium => "medium",
            Self::Hard => "hard",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "easy" => Some(Self::Easy),
            "medium" => Some(Self::Medium),
            "hard" => Some(Self::Hard),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Easy => "⚡ Fácil",
            Self::Medium => "🔧 Moderado",
            Self::Hard => "🔨 Complejo",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recommendation {
    pub rec_type: RecommendationType,
    pub priority: Priority,
    pub effort: Effort,
    pub title: String,
    pub description: String,
    pub datasource: Option<String>,
    pub estimated_savings: Option<String>,
    pub sql_suggestion: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptimizationReport {
    pub workbook_name: String,
    pub recommendations: Vec<Recommendation>,
}

impl OptimizationReport {
    pub fn high_priority_count(&self) -> usize {
        self.recommendations
            .iter()
            .filter(|r| r.priority == Priority::High)
            .count()
    }

    pub fn total_recommendations(&self) -> usize {
        self.recommendations.len()
    }
}

#[derive(Clone, Debug)]
pub struct AuditColumnInput {
    pub name: String,
    pub is_used: bool,
    pub is_hidden: bool,
    pub is_calculated: bool,
    pub estimated_bytes: i64,
}

#[derive(Clone, Debug)]
pub struct DatasourceAuditInput {
    pub caption: String,
    pub table: Option<String>,
    pub schema: Option<String>,
    pub total_columns: i64,
    pub used_columns: i64,
    pub hidden_columns: i64,
    pub usage_percent: Option<f64>,
    pub estimated_savings_bytes_per_row: Option<i64>,
    pub columns: Vec<AuditColumnInput>,
}

impl DatasourceAuditInput {
    fn computed_usage_percent(&self) -> f64 {
        if let Some(val) = self.usage_percent {
            return val;
        }
        if self.total_columns == 0 {
            100.0
        } else {
            (self.used_columns as f64 / self.total_columns as f64) * 100.0
        }
    }

    fn computed_savings_bytes_per_row(&self) -> i64 {
        if let Some(val) = self.estimated_savings_bytes_per_row {
            return val;
        }
        self.columns
            .iter()
            .filter(|c| !c.is_used && !c.is_hidden)
            .map(|c| c.estimated_bytes)
            .sum()
    }
}

#[derive(Clone, Debug)]
pub struct WorkbookAuditInput {
    pub workbook_name: String,
    pub datasources: Vec<DatasourceAuditInput>,
}

#[derive(Clone, Debug)]
pub struct CustomSqlIssueInput {
    pub issue_type: String,
}

#[derive(Clone, Debug)]
pub struct ConnectionDatasourceInput {
    pub datasource_caption: String,
    pub connection_type: String,
    pub issues: Vec<CustomSqlIssueInput>,
}

#[derive(Clone, Debug)]
pub struct WorkbookConnectionAnalysisInput {
    pub datasources: Vec<ConnectionDatasourceInput>,
}

#[derive(Clone, Debug)]
pub struct CalculatedFieldInput {
    pub caption: String,
    pub formula: String,
    pub calc_type: String,
    pub complexity_score: i64,
}

#[derive(Clone, Debug)]
pub struct WorkbookCalculationsInput {
    pub calculated_fields: Vec<CalculatedFieldInput>,
}

#[derive(Clone, Debug)]
pub struct BlendedSheetInput {
    pub worksheet_name: String,
    pub primary_datasource: String,
    pub secondary_datasources: Vec<String>,
}

struct MaterializationSuggestion {
    calc_name: String,
    complexity: usize,
    description: String,
}

fn analyze_datasource(ds: &DatasourceAuditInput, report: &mut OptimizationReport) {
    let usage_percent = ds.computed_usage_percent();
    let unused_not_hidden = ds.total_columns - ds.used_columns - ds.hidden_columns;

    if unused_not_hidden > 5 && usage_percent < 70.0 {
        let savings_kb = ds.computed_savings_bytes_per_row() as f64 / 1024.0;
        report.recommendations.push(Recommendation {
            rec_type: RecommendationType::HideColumns,
            priority: if usage_percent < 50.0 {
                Priority::High
            } else {
                Priority::Medium
            },
            effort: Effort::Easy,
            title: format!("Ocultar {unused_not_hidden} columnas en '{}'", ds.caption),
            description: format!(
                "El datasource usa solo {usage_percent:.0}% de sus columnas. Ocultar las {unused_not_hidden} columnas no usadas reducirá el extracto."
            ),
            datasource: Some(ds.caption.clone()),
            estimated_savings: Some(format!("{savings_kb:.1} KB por fila")),
            sql_suggestion: None,
        });
    }

    if usage_percent < 70.0
        && let Some(table) = &ds.table
        && !table.is_empty()
        && let Some(schema) = &ds.schema
        && !schema.is_empty()
    {
        let columns: Vec<&str> = ds
            .columns
            .iter()
            .filter(|c| c.is_used && !c.is_calculated)
            .map(|c| c.name.as_str())
            .collect();

        if !columns.is_empty() {
            let limit = columns.len().min(20);
            let mut columns_sql = columns[..limit].join(",\n    ");
            if columns.len() > 20 {
                columns_sql.push_str(&format!(",\n    -- ... {} más", columns.len() - 20));
            }
            let view_name = format!("vw_{table}_optimized");
            let saved_pct = 100.0 - usage_percent;
            let sql = format!(
                "CREATE OR REPLACE VIEW {schema}.{view_name} AS\nSELECT\n    {columns_sql}\nFROM {schema}.{table};\n-- Ahorro: {saved_pct:.0}% menos columnas"
            );

            report.recommendations.push(Recommendation {
                rec_type: RecommendationType::CreateView,
                priority: Priority::Medium,
                effort: Effort::Medium,
                title: format!("Crear vista optimizada para '{}'", ds.caption),
                description: format!(
                    "Crear una vista SQL que solo incluya las {} columnas usadas. Luego reapuntar el datasource a la vista.",
                    ds.used_columns
                ),
                datasource: Some(ds.caption.clone()),
                estimated_savings: Some(format!("{saved_pct:.0}% menos datos transferidos")),
                sql_suggestion: Some(sql),
            });
        }
    }
}

fn analyze_connections(
    conn_analysis: &WorkbookConnectionAnalysisInput,
    report: &mut OptimizationReport,
) {
    for conn in &conn_analysis.datasources {
        if conn.connection_type == "custom_sql" && !conn.issues.is_empty() {
            for issue in &conn.issues {
                if issue.issue_type == "select_star" {
                    report.recommendations.push(Recommendation {
                        rec_type: RecommendationType::FixCustomSql,
                        priority: Priority::High,
                        effort: Effort::Easy,
                        title: format!("Eliminar SELECT * en '{}'", conn.datasource_caption),
                        description: "SELECT * descarga todas las columnas. Reemplazar con lista explícita de columnas necesarias.".to_owned(),
                        datasource: Some(conn.datasource_caption.clone()),
                        estimated_savings: Some("Potencialmente 50%+ menos datos".to_owned()),
                        sql_suggestion: None,
                    });
                } else if issue.issue_type == "no_where" {
                    report.recommendations.push(Recommendation {
                        rec_type: RecommendationType::AddFilter,
                        priority: Priority::Medium,
                        effort: Effort::Medium,
                        title: format!("Agregar filtro WHERE en '{}'", conn.datasource_caption),
                        description: "La query no tiene filtros y descarga toda la tabla. Agregar WHERE con filtro de fecha o partición.".to_owned(),
                        datasource: Some(conn.datasource_caption.clone()),
                        estimated_savings: None,
                        sql_suggestion: None,
                    });
                }
            }
        }
    }
}

fn analyze_materialization_opportunities(
    calculations: &[CalculatedFieldInput],
    threshold: usize,
) -> Vec<MaterializationSuggestion> {
    let mut suggestions = Vec::new();

    for calc in calculations {
        let formula = dataviz_pycompat::py_upper(&calc.formula);

        if formula.contains("CASE") {
            let when_count = formula.matches("WHEN").count();
            if when_count >= threshold {
                suggestions.push(MaterializationSuggestion {
                    calc_name: calc.caption.clone(),
                    complexity: when_count,
                    description: format!(
                        "El cálculo contiene {when_count} condiciones WHEN. Se recomienda crear una tabla de equivalencias en la BD."
                    ),
                });
                continue;
            }
        }

        if IF_DETECT_RE.is_match(&formula) {
            let branch_count = IF_BRANCH_RE.find_iter(&formula).count();
            if branch_count >= threshold {
                suggestions.push(MaterializationSuggestion {
                    calc_name: calc.caption.clone(),
                    complexity: branch_count,
                    description: format!(
                        "El cálculo contiene {branch_count} bloques lógicos. Considera mover esta lógica a una tabla dimensional."
                    ),
                });
            }
        }
    }

    suggestions.sort_by_key(|a| std::cmp::Reverse(a.complexity));
    suggestions
}

fn analyze_calculations(
    calc_analysis: &WorkbookCalculationsInput,
    report: &mut OptimizationReport,
) {
    let complex_lods: Vec<&CalculatedFieldInput> = calc_analysis
        .calculated_fields
        .iter()
        .filter(|c| c.calc_type == "lod" && c.complexity_score >= 7)
        .take(3)
        .collect();

    for calc in complex_lods {
        report.recommendations.push(Recommendation {
            rec_type: RecommendationType::MaterializeCalc,
            priority: Priority::Low,
            effort: Effort::Hard,
            title: format!("Materializar cálculo LOD '{}'", calc.caption),
            description: format!(
                "Este cálculo LOD tiene complejidad {}/10. Considerar pre-calcular en la base de datos para mejor performance.",
                calc.complexity_score
            ),
            datasource: None,
            estimated_savings: Some("Mejora en tiempo de refresco".to_owned()),
            sql_suggestion: None,
        });
    }

    let mat_opportunities =
        analyze_materialization_opportunities(&calc_analysis.calculated_fields, 4);
    for opp in mat_opportunities {
        report.recommendations.push(Recommendation {
            rec_type: RecommendationType::MaterializeCalc,
            priority: if opp.complexity < 10 {
                Priority::Medium
            } else {
                Priority::High
            },
            effort: Effort::Hard,
            title: format!("Materializar lógica: {}", opp.calc_name),
            description: opp.description,
            datasource: None,
            estimated_savings: Some(format!(
                "Simplificación de {} ramas condicionales",
                opp.complexity
            )),
            sql_suggestion: None,
        });
    }
}

fn analyze_blending(blended_sheets: &[BlendedSheetInput], report: &mut OptimizationReport) {
    for sheet in blended_sheets {
        report.recommendations.push(Recommendation {
            rec_type: RecommendationType::CreateView,
            priority: Priority::Medium,
            effort: Effort::Medium,
            title: format!("Evitar Blending en hoja '{}'", sheet.worksheet_name),
            description: format!(
                "La hoja mezcla datos de {} fuentes ({} + secundarios). El Data Blending en Tableau es menos eficiente que las Relationships/Joins. Crea un modelo de datos unificado en la fuente.",
                sheet.secondary_datasources.len() + 1,
                sheet.primary_datasource
            ),
            datasource: None,
            estimated_savings: Some("Mejora de performance y flexibilidad".to_owned()),
            sql_suggestion: None,
        });
    }
}

pub fn generate_recommendations(
    audit: &WorkbookAuditInput,
    conn_analysis: Option<&WorkbookConnectionAnalysisInput>,
    calc_analysis: Option<&WorkbookCalculationsInput>,
    blended_sheets: Option<&[BlendedSheetInput]>,
) -> OptimizationReport {
    let mut report = OptimizationReport {
        workbook_name: audit.workbook_name.clone(),
        recommendations: Vec::new(),
    };

    for ds in &audit.datasources {
        analyze_datasource(ds, &mut report);
    }

    if let Some(conn) = conn_analysis {
        analyze_connections(conn, &mut report);
    }

    if let Some(calc) = calc_analysis {
        analyze_calculations(calc, &mut report);
    }

    if let Some(sheets) = blended_sheets
        && !sheets.is_empty()
    {
        analyze_blending(sheets, &mut report);
    }

    report.recommendations.sort_by_key(|r| r.priority.order());
    report
}

pub fn generate_report_markdown(report: &OptimizationReport) -> String {
    let mut lines = Vec::new();
    lines.push("# Recomendaciones de Optimización".to_owned());
    lines.push(format!("**Workbook**: {}", report.workbook_name));
    lines.push(format!(
        "**Total recomendaciones**: {}",
        report.total_recommendations()
    ));
    lines.push(format!(
        "**Alta prioridad**: {}",
        report.high_priority_count()
    ));
    lines.push(String::new());

    for r in &report.recommendations {
        lines.push(format!("## {} {}", r.priority.emoji(), r.title));
        lines.push(format!(
            "**Prioridad**: {} | **Esfuerzo**: {}",
            r.priority.as_str(),
            r.effort.label()
        ));
        if let Some(ds) = &r.datasource
            && !ds.is_empty()
        {
            lines.push(format!("**Datasource**: {ds}"));
        }
        lines.push(String::new());
        lines.push(r.description.clone());
        if let Some(savings) = &r.estimated_savings
            && !savings.is_empty()
        {
            lines.push(format!("\n**Ahorro estimado**: {savings}"));
        }
        if let Some(sql) = &r.sql_suggestion
            && !sql.is_empty()
        {
            lines.push("\n```sql".to_owned());
            lines.push(sql.clone());
            lines.push("```".to_owned());
        }
        lines.push(String::new());
    }

    lines.join("\n")
}
