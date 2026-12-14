use roxmltree::{Document, Node, ParsingOptions};
use serde_json::Number;

pub const MAX_XML_NODES: usize = 4_000_000;
const NONE_FORMAT_ERROR: &str = "unsupported format string passed to NoneType.__format__";

#[derive(Clone, Debug, PartialEq)]
pub struct TableRef {
    pub datasource: String,
    pub datasource_caption: String,
    pub schema: String,
    pub table: String,
    pub server: String,
    pub database: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Info,
    Warning,
    Error,
    Critical,
}

impl Level {
    pub fn value(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
            Level::Critical => "CRITICAL",
        }
    }

    pub fn parse(value: &str) -> Option<Level> {
        match value {
            "INFO" => Some(Level::Info),
            "WARNING" => Some(Level::Warning),
            "ERROR" => Some(Level::Error),
            "CRITICAL" => Some(Level::Critical),
            _ => None,
        }
    }

    fn emoji(self) -> &'static str {
        match self {
            Level::Info => "\u{2139}\u{fe0f}",
            Level::Warning => "\u{26a0}\u{fe0f}",
            Level::Error => "\u{274c}",
            Level::Critical => "\u{1f6ab}",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub level: Level,
    pub table: String,
    pub message: String,
    pub details: Option<String>,
}

impl Alert {
    fn new(level: Level, table: &str, message: String, details: Option<String>) -> Alert {
        Alert {
            level,
            table: table.to_string(),
            message,
            details,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableStatus {
    pub source_schema: String,
    pub target_schema: String,
    pub table: String,
    pub exists_in_target: bool,
    pub has_data_in_target: bool,
    pub structure_matches: bool,
    pub source_columns: Vec<String>,
    pub target_columns: Vec<String>,
    pub missing_columns: Vec<String>,
    pub extra_columns: Vec<String>,
    pub source_row_count: Option<i128>,
    pub target_row_count: Option<i128>,
    pub row_count_diff_percent: Option<Number>,
    pub alerts: Vec<Alert>,
}

impl TableStatus {
    fn new(source_schema: &str, target_schema: &str, table: &str) -> TableStatus {
        TableStatus {
            source_schema: source_schema.to_string(),
            target_schema: target_schema.to_string(),
            table: table.to_string(),
            exists_in_target: false,
            has_data_in_target: false,
            structure_matches: false,
            source_columns: Vec::new(),
            target_columns: Vec::new(),
            missing_columns: Vec::new(),
            extra_columns: Vec::new(),
            source_row_count: None,
            target_row_count: None,
            row_count_diff_percent: None,
            alerts: Vec::new(),
        }
    }

    fn can_migrate(&self) -> bool {
        self.exists_in_target && !self.alerts.iter().any(|a| a.level == Level::Critical)
    }

    fn diff_value(&self) -> Option<f64> {
        self.row_count_diff_percent
            .as_ref()
            .and_then(Number::as_f64)
    }

    fn status_emoji(&self) -> &'static str {
        if !self.exists_in_target {
            "\u{274c}"
        } else if !self.has_data_in_target {
            "\u{26a0}\u{fe0f}"
        } else if !self.structure_matches
            || self
                .diff_value()
                .is_some_and(|d| d != 0.0 && d.abs() > 50.0)
        {
            "\u{1f7e1}"
        } else {
            "\u{2705}"
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub source_schema: String,
    pub target_schema: String,
    pub twb_path: String,
    pub timestamp: String,
    pub tables: Vec<TableStatus>,
    pub total_tables: i64,
    pub tables_ready: i64,
    pub tables_with_warnings: i64,
    pub tables_blocked: i64,
    pub alerts: Vec<Alert>,
    pub migration_possible: bool,
    pub migration_file: Option<String>,
}

impl Report {
    fn calculate_summary(&mut self) {
        let count = |pred: &dyn Fn(&TableStatus) -> bool| {
            self.tables.iter().filter(|t| pred(t)).count() as i64
        };
        let total = self.tables.len() as i64;
        let ready = count(&|t| t.can_migrate() && t.alerts.is_empty());
        let warnings = count(&|t| t.can_migrate() && !t.alerts.is_empty());
        let blocked = count(&|t| !t.can_migrate());
        self.total_tables = total;
        self.tables_ready = ready;
        self.tables_with_warnings = warnings;
        self.tables_blocked = blocked;
        self.migration_possible = blocked == 0;
    }
}

pub struct Comparison {
    pub source_columns: Vec<String>,
    pub target_columns: Vec<String>,
    pub missing_in_target: Vec<String>,
    pub extra_in_target: Vec<String>,
    pub columns_match: bool,
    pub source_row_count: Option<i128>,
    pub target_row_count: Option<i128>,
    pub row_count_diff_percent: Option<Number>,
}

pub enum Probe {
    Missing,
    Compared(bool, Comparison),
    CompareFailed(bool, String),
}

pub struct Fact {
    pub table: String,
    pub probe: Probe,
}

pub struct ValidationInput {
    pub twb_path: String,
    pub source_schema: String,
    pub target_schema: String,
    pub timestamp: String,
    pub tables: Vec<TableRef>,
    pub facts: Vec<Fact>,
    pub connection_error: Option<String>,
}

fn is_tag(node: &Node, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn attr<'a>(node: &Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.namespace().is_none() && a.name() == name)
        .map(|a| a.value())
}

pub fn extract_tables(xml: &str) -> Result<Vec<TableRef>, &'static str> {
    let text = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_XML_NODES as u32,
        entity_resolver: None,
    };
    let doc = Document::parse_with_options(text, options).map_err(|err| match err {
        roxmltree::Error::DtdDetected => "xml_dtd_rejected",
        roxmltree::Error::NodesLimitReached => "xml_node_budget",
        _ => "invalid_xml",
    })?;
    let root = doc.root_element();
    let mut tables = Vec::new();
    for holder in root
        .descendants()
        .skip(1)
        .filter(|n| is_tag(n, "datasources"))
    {
        for ds in holder.children().filter(|n| is_tag(n, "datasource")) {
            let ds_name = attr(&ds, "name").unwrap_or("");
            let ds_caption = attr(&ds, "caption").unwrap_or(ds_name);
            if ds_name.contains("Parameters") {
                continue;
            }
            let mut schema = "";
            let mut server = "";
            let mut dbname = "";
            for named in ds
                .descendants()
                .skip(1)
                .filter(|n| is_tag(n, "named-connection"))
            {
                if let Some(conn) = named.children().find(|n| is_tag(n, "connection")) {
                    schema = attr(&conn, "schema").unwrap_or("");
                    server = attr(&conn, "server").unwrap_or("");
                    dbname = attr(&conn, "dbname").unwrap_or("");
                }
            }
            for relation in ds
                .descendants()
                .skip(1)
                .filter(|n| is_tag(n, "relation") && attr(n, "type") == Some("table"))
            {
                let table_full = attr(&relation, "table").unwrap_or("");
                let table_name = attr(&relation, "name").unwrap_or("");
                let table = if table_full.is_empty() {
                    table_name
                } else {
                    let parts: Vec<&str> = table_full
                        .trim_matches(|c| c == '[' || c == ']')
                        .split("].[")
                        .collect();
                    if parts.len() == 2 {
                        schema = parts[0];
                        parts[1]
                    } else {
                        parts[0]
                    }
                };
                tables.push(TableRef {
                    datasource: ds_name.to_string(),
                    datasource_caption: ds_caption.to_string(),
                    schema: schema.to_string(),
                    table: table.to_string(),
                    server: server.to_string(),
                    database: dbname.to_string(),
                });
            }
        }
    }
    Ok(tables)
}

pub fn rewrite_schema(content: &str, source_schema: &str, target_schema: &str) -> String {
    let mut text = content.replace("\r\n", "\n").replace('\r', "\n");
    let patterns = [
        (
            format!("schema='{source_schema}'"),
            format!("schema='{target_schema}'"),
        ),
        (
            format!("schema=\"{source_schema}\""),
            format!("schema=\"{target_schema}\""),
        ),
        (format!("[{source_schema}]."), format!("[{target_schema}].")),
        (format!("'{source_schema}."), format!("'{target_schema}.")),
        (format!("({source_schema})"), format!("({target_schema})")),
    ];
    for (old, new) in &patterns {
        text = text.replace(old.as_str(), new.as_str());
    }
    text
}

fn group_thousands(value: i128) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('-');
    }
    let lead = digits.len() % 3;
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (index + 3 - lead).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_count(value: Option<i128>) -> Result<String, String> {
    value
        .map(group_thousands)
        .ok_or_else(|| NONE_FORMAT_ERROR.to_string())
}

fn format_signed_percent(value: f64) -> String {
    format!("{value:+.1}")
}

fn join_first_five(items: &[String]) -> String {
    items
        .iter()
        .take(5)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn apply_comparison(status: &mut TableStatus, comparison: Comparison) -> Result<(), String> {
    let table = status.table.clone();
    status.source_columns = comparison.source_columns;
    status.target_columns = comparison.target_columns;
    status.missing_columns = comparison.missing_in_target;
    status.extra_columns = comparison.extra_in_target;
    status.structure_matches = comparison.columns_match;
    status.source_row_count = comparison.source_row_count;
    status.target_row_count = comparison.target_row_count;
    status.row_count_diff_percent = comparison.row_count_diff_percent;
    if !status.missing_columns.is_empty() {
        let alert = Alert::new(
            Level::Warning,
            &table,
            format!(
                "Faltan {} columnas en destino",
                status.missing_columns.len()
            ),
            Some(format!(
                "Columnas faltantes: {}",
                join_first_five(&status.missing_columns)
            )),
        );
        status.alerts.push(alert);
    }
    if !status.extra_columns.is_empty() {
        let alert = Alert::new(
            Level::Info,
            &table,
            format!(
                "Destino tiene {} columnas extra",
                status.extra_columns.len()
            ),
            Some(format!(
                "Columnas extra: {}",
                join_first_five(&status.extra_columns)
            )),
        );
        status.alerts.push(alert);
    }
    if let Some(diff) = status.diff_value().filter(|d| *d != 0.0) {
        if diff.abs() > 80.0 {
            let message = format!("Gran diferencia en filas: {}%", format_signed_percent(diff));
            let source = format_count(status.source_row_count)?;
            let target = format_count(status.target_row_count)?;
            status.alerts.push(Alert::new(
                Level::Warning,
                &table,
                message,
                Some(format!("Origen: {source} | Destino: {target}")),
            ));
        } else if diff.abs() > 50.0 {
            status.alerts.push(Alert::new(
                Level::Info,
                &table,
                format!(
                    "Diferencia moderada en filas: {}%",
                    format_signed_percent(diff)
                ),
                None,
            ));
        }
    }
    Ok(())
}

fn compare_error_alert(table: &str, error: &str) -> Alert {
    Alert::new(
        Level::Error,
        table,
        format!("Error al comparar estructura: {error}"),
        None,
    )
}

pub fn build_validation_report(input: ValidationInput) -> Result<Report, &'static str> {
    let mut report = Report {
        source_schema: input.source_schema.clone(),
        target_schema: input.target_schema.clone(),
        twb_path: input.twb_path,
        timestamp: input.timestamp,
        tables: Vec::new(),
        total_tables: 0,
        tables_ready: 0,
        tables_with_warnings: 0,
        tables_blocked: 0,
        alerts: Vec::new(),
        migration_possible: false,
        migration_file: None,
    };
    let source_tables: Vec<&TableRef> = input
        .tables
        .iter()
        .filter(|t| t.schema == input.source_schema)
        .collect();
    if source_tables.is_empty() {
        if !input.facts.is_empty() || input.connection_error.is_some() {
            return Err("facts_without_source_tables");
        }
        report.alerts.push(Alert::new(
            Level::Warning,
            "*",
            format!(
                "No se encontraron tablas con esquema '{}'",
                input.source_schema
            ),
            None,
        ));
        return Ok(report);
    }
    if input.facts.len() > source_tables.len()
        || input
            .facts
            .iter()
            .zip(&source_tables)
            .any(|(fact, table)| fact.table != table.table)
    {
        return Err("facts_do_not_match_tables");
    }
    if input.connection_error.is_none() && input.facts.len() != source_tables.len() {
        return Err("facts_incomplete");
    }
    for fact in input.facts {
        let mut status = TableStatus::new(&input.source_schema, &input.target_schema, &fact.table);
        match fact.probe {
            Probe::Missing => {
                status.alerts.push(Alert::new(
                    Level::Error,
                    &fact.table,
                    format!("Tabla NO existe en esquema '{}'", input.target_schema),
                    None,
                ));
            }
            Probe::Compared(has_data, comparison) => {
                begin_existing(&mut status, has_data);
                if let Err(error) = apply_comparison(&mut status, comparison) {
                    let alert = compare_error_alert(&fact.table, &error);
                    status.alerts.push(alert);
                }
            }
            Probe::CompareFailed(has_data, error) => {
                begin_existing(&mut status, has_data);
                status.alerts.push(compare_error_alert(&fact.table, &error));
            }
        }
        report.tables.push(status);
    }
    if let Some(error) = input.connection_error {
        report.alerts.push(Alert::new(
            Level::Critical,
            "*",
            format!("Error de conexi\u{f3}n: {error}"),
            None,
        ));
    }
    report.calculate_summary();
    Ok(report)
}

fn begin_existing(status: &mut TableStatus, has_data: bool) {
    status.exists_in_target = true;
    status.has_data_in_target = has_data;
    if !has_data {
        let table = status.table.clone();
        status.alerts.push(Alert::new(
            Level::Warning,
            &table,
            "Tabla existe pero est\u{e1} VAC\u{cd}A en destino".to_string(),
            None,
        ));
    }
}

pub fn render_report_text(report: &Report) -> Result<String, String> {
    let heavy = "=".repeat(70);
    let light = "-".repeat(50);
    let mut lines: Vec<String> = vec![
        heavy.clone(),
        "REPORTE DE VALIDACI\u{d3}N DE MIGRACI\u{d3}N".to_string(),
        heavy.clone(),
        format!("Archivo: {}", report.twb_path),
        format!("Fecha: {}", report.timestamp),
        format!(
            "Migraci\u{f3}n: {} \u{2192} {}",
            report.source_schema, report.target_schema
        ),
        String::new(),
        light.clone(),
        "RESUMEN".to_string(),
        light.clone(),
        format!("Total tablas: {}", report.total_tables),
        format!("\u{2705} Listas para migrar: {}", report.tables_ready),
        format!(
            "\u{26a0}\u{fe0f} Con advertencias: {}",
            report.tables_with_warnings
        ),
        format!("\u{274c} Bloqueadas: {}", report.tables_blocked),
        String::new(),
    ];
    if report.migration_possible {
        lines.push("\u{2705} MIGRACI\u{d3}N POSIBLE".to_string());
    } else {
        lines.push("\u{274c} MIGRACI\u{d3}N BLOQUEADA - Resolver errores primero".to_string());
    }
    lines.push(String::new());
    lines.push(light.clone());
    lines.push("DETALLE POR TABLA".to_string());
    lines.push(light.clone());
    for status in &report.tables {
        lines.push(format!("\n{} {}", status.status_emoji(), status.table));
        if status.exists_in_target {
            let data = if status.has_data_in_target {
                "\u{2705}"
            } else {
                "\u{26a0}\u{fe0f} vac\u{ed}a"
            };
            lines.push(format!("   Existe: \u{2705} | Datos: {data}"));
            lines.push(format!(
                "   Columnas origen: {}",
                status.source_columns.len()
            ));
            lines.push(format!(
                "   Columnas destino: {}",
                status.target_columns.len()
            ));
            if let Some(source) = status.source_row_count {
                lines.push(format!("   Filas origen: {}", group_thousands(source)));
                lines.push(format!(
                    "   Filas destino: {}",
                    format_count(status.target_row_count)?
                ));
                if let Some(diff) = status.diff_value() {
                    lines.push(format!("   Diferencia: {}%", format_signed_percent(diff)));
                }
            }
        }
        for alert in &status.alerts {
            lines.push(format!("   {} {}", alert.level.emoji(), alert.message));
            if let Some(details) = alert.details.as_deref().filter(|d| !d.is_empty()) {
                lines.push(format!("      {details}"));
            }
        }
    }
    if !report.alerts.is_empty() {
        lines.push(String::new());
        lines.push(light.clone());
        lines.push("ALERTAS GLOBALES".to_string());
        lines.push(light);
        for alert in &report.alerts {
            lines.push(format!(
                "{} [{}] {}",
                alert.level.emoji(),
                alert.level.value(),
                alert.message
            ));
        }
    }
    lines.push(String::new());
    lines.push(heavy);
    Ok(lines.join("\n"))
}
