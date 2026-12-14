use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use std::sync::LazyLock;

pub const MAX_XML_NODES: usize = 500_000;
pub const MAX_XML_DEPTH: usize = 256;

static SELECT_STAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bSELECT(?:[\s\x1c-\x1f])+\*(?:[\s\x1c-\x1f])+FROM\b").unwrap());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionType {
    NativeTable,
    CustomSql,
    Join,
    ExtractOnly,
    Unknown,
}

impl ConnectionType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeTable => "native",
            Self::CustomSql => "custom_sql",
            Self::Join => "join",
            Self::ExtractOnly => "extract",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "native" => Some(Self::NativeTable),
            "custom_sql" => Some(Self::CustomSql),
            "join" => Some(Self::Join),
            "extract" => Some(Self::ExtractOnly),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomSqlIssue {
    pub issue_type: String,
    pub severity: String,
    pub description: String,
    pub suggestion: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionAnalysis {
    pub datasource_name: String,
    pub datasource_caption: String,
    pub connection_type: ConnectionType,
    pub table_name: Option<String>,
    pub schema_name: Option<String>,
    pub server: Option<String>,
    pub database: Option<String>,
    pub custom_sql: Option<String>,
    pub issues: Vec<CustomSqlIssue>,
}

impl ConnectionAnalysis {
    pub fn optimization_badge(&self) -> &'static str {
        match self.connection_type {
            ConnectionType::NativeTable => "✅ Tableau Optimiza",
            ConnectionType::CustomSql => {
                if self.issues.iter().any(|i| i.issue_type == "select_star") {
                    "🔴 SELECT * detectado"
                } else {
                    "⚠️ Custom SQL"
                }
            }
            ConnectionType::Join => "🟡 JOIN (revisar)",
            ConnectionType::ExtractOnly | ConnectionType::Unknown => "⚪ N/A",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbookConnectionAnalysis {
    pub file_path: String,
    pub datasources: Vec<ConnectionAnalysis>,
}

impl WorkbookConnectionAnalysis {
    pub fn native_count(&self) -> usize {
        self.datasources
            .iter()
            .filter(|d| d.connection_type == ConnectionType::NativeTable)
            .count()
    }

    pub fn custom_sql_count(&self) -> usize {
        self.datasources
            .iter()
            .filter(|d| d.connection_type == ConnectionType::CustomSql)
            .count()
    }

    pub fn issues_count(&self) -> usize {
        self.datasources.iter().map(|d| d.issues.len()).sum()
    }
}

pub fn analyze_custom_sql(sql: &str) -> Vec<CustomSqlIssue> {
    let mut issues = Vec::new();
    let upper = dataviz_pycompat::py_upper(sql);
    let sql_upper = dataviz_pycompat::strip(&upper);

    if SELECT_STAR_RE.is_match(sql_upper) {
        issues.push(CustomSqlIssue {
            issue_type: "select_star".to_owned(),
            severity: "high".to_owned(),
            description: "SELECT * descarga TODAS las columnas de la tabla".to_owned(),
            suggestion:
                "Reemplazar con SELECT columna1, columna2, ... solo las columnas necesarias"
                    .to_owned(),
        });
    }

    if !sql_upper.contains("WHERE") && !sql_upper.contains("LIMIT") {
        issues.push(CustomSqlIssue {
            issue_type: "no_where".to_owned(),
            severity: "medium".to_owned(),
            description: "Sin cláusula WHERE - descarga toda la tabla".to_owned(),
            suggestion: "Agregar WHERE con filtros de fecha u otros para limitar datos".to_owned(),
        });
    }

    if sql_upper.matches("SELECT").count() > 1 {
        issues.push(CustomSqlIssue {
            issue_type: "subquery".to_owned(),
            severity: "low".to_owned(),
            description: "SQL contiene subqueries que pueden afectar performance".to_owned(),
            suggestion: "Considerar crear una vista en la BD para simplificar".to_owned(),
        });
    }

    issues
}

fn xml_tag_matches(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn element_text_before_child(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text()
            && let Some(text) = child.text()
        {
            out.push_str(text);
        }
    }
    out
}

pub fn analyze_twb_xml(
    file_path: &str,
    xml: &str,
) -> Result<WorkbookConnectionAnalysis, &'static str> {
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES as u32,
            entity_resolver: None,
        },
    )
    .map_err(|err| match err {
        roxmltree::Error::NodesLimitReached => "xml_node_budget",
        _ => "invalid_xml",
    })?;

    let mut pending = vec![(doc.root(), 1usize)];
    while let Some((node, depth)) = pending.pop() {
        if depth > MAX_XML_DEPTH {
            return Err("xml_depth_budget");
        }
        for child in node.children() {
            pending.push((child, depth + 1));
        }
    }

    let root = doc.root_element();
    let mut datasources = Vec::new();

    for ds_container in root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "datasources"))
    {
        for ds in ds_container
            .children()
            .filter(|n| xml_tag_matches(*n, "datasource"))
        {
            let ds_name = ds.attribute("name").unwrap_or("");
            let ds_caption = ds.attribute("caption").unwrap_or(ds_name);

            if ds_name.contains("Parameters") {
                continue;
            }

            let conn = ds
                .descendants()
                .skip(1)
                .find(|n| xml_tag_matches(*n, "connection"));
            let conn_server = conn.and_then(|c| c.attribute("server")).map(str::to_owned);
            let conn_database = conn.and_then(|c| c.attribute("dbname")).map(str::to_owned);

            let relation = ds
                .descendants()
                .skip(1)
                .filter(|n| xml_tag_matches(*n, "connection"))
                .find_map(|c| c.children().find(|r| xml_tag_matches(*r, "relation")));

            let Some(relation) = relation else {
                let has_extract = ds
                    .descendants()
                    .skip(1)
                    .any(|n| xml_tag_matches(n, "extract"));
                if has_extract {
                    datasources.push(ConnectionAnalysis {
                        datasource_name: ds_name.to_owned(),
                        datasource_caption: ds_caption.to_owned(),
                        connection_type: ConnectionType::ExtractOnly,
                        table_name: None,
                        schema_name: None,
                        server: None,
                        database: None,
                        custom_sql: None,
                        issues: Vec::new(),
                    });
                }
                continue;
            };

            let rel_type = relation.attribute("type").unwrap_or("");
            match rel_type {
                "table" => {
                    let table_raw = relation
                        .attribute("table")
                        .unwrap_or("")
                        .trim_matches(['[', ']']);
                    let parts: Vec<&str> = if table_raw.contains("].[") {
                        table_raw.split("].[").collect()
                    } else {
                        table_raw.split('.').collect()
                    };
                    let schema_name = if parts.len() > 1 {
                        Some(parts[0].trim_matches(['[', ']']).to_owned())
                    } else {
                        None
                    };
                    let table_name = parts
                        .last()
                        .copied()
                        .unwrap_or("")
                        .trim_matches(['[', ']'])
                        .to_owned();

                    datasources.push(ConnectionAnalysis {
                        datasource_name: ds_name.to_owned(),
                        datasource_caption: ds_caption.to_owned(),
                        connection_type: ConnectionType::NativeTable,
                        table_name: Some(table_name),
                        schema_name,
                        server: conn_server,
                        database: conn_database,
                        custom_sql: None,
                        issues: Vec::new(),
                    });
                }
                "text" => {
                    let custom_sql = element_text_before_child(relation);
                    let issues = analyze_custom_sql(&custom_sql);
                    datasources.push(ConnectionAnalysis {
                        datasource_name: ds_name.to_owned(),
                        datasource_caption: ds_caption.to_owned(),
                        connection_type: ConnectionType::CustomSql,
                        table_name: None,
                        schema_name: None,
                        server: conn_server,
                        database: conn_database,
                        custom_sql: Some(custom_sql),
                        issues,
                    });
                }
                "join" => {
                    datasources.push(ConnectionAnalysis {
                        datasource_name: ds_name.to_owned(),
                        datasource_caption: ds_caption.to_owned(),
                        connection_type: ConnectionType::Join,
                        table_name: None,
                        schema_name: None,
                        server: None,
                        database: None,
                        custom_sql: None,
                        issues: Vec::new(),
                    });
                }
                _ => {
                    datasources.push(ConnectionAnalysis {
                        datasource_name: ds_name.to_owned(),
                        datasource_caption: ds_caption.to_owned(),
                        connection_type: ConnectionType::Unknown,
                        table_name: None,
                        schema_name: None,
                        server: None,
                        database: None,
                        custom_sql: None,
                        issues: Vec::new(),
                    });
                }
            }
        }
    }

    Ok(WorkbookConnectionAnalysis {
        file_path: file_path.to_owned(),
        datasources,
    })
}

pub fn generate_connection_report(analysis: &WorkbookConnectionAnalysis) -> String {
    let mut lines = Vec::new();
    let eq_line = "=".repeat(60);
    let dash_line = "-".repeat(40);
    lines.push(eq_line.clone());
    lines.push("ANÁLISIS DE CONEXIONES - BI Bridge Studio".to_owned());
    lines.push(eq_line.clone());
    lines.push(format!("Archivo: {}", analysis.file_path));
    lines.push(format!("Datasources: {}", analysis.datasources.len()));
    lines.push(format!(
        "  - Nativos (Tableau optimiza): {}",
        analysis.native_count()
    ));
    lines.push(format!("  - Custom SQL: {}", analysis.custom_sql_count()));
    lines.push(format!(
        "  - Problemas detectados: {}",
        analysis.issues_count()
    ));
    lines.push(String::new());

    for ds in &analysis.datasources {
        lines.push(dash_line.clone());
        lines.push(format!("📦 {}", ds.datasource_caption));
        lines.push(format!(
            "   Tipo: {} {}",
            ds.connection_type.as_str(),
            ds.optimization_badge()
        ));

        if let Some(table_name) = &ds.table_name
            && !table_name.is_empty()
        {
            let table_full = match &ds.schema_name {
                Some(schema_name) if !schema_name.is_empty() => {
                    format!("{schema_name}.{table_name}")
                }
                _ => table_name.clone(),
            };
            lines.push(format!("   Tabla: {table_full}"));
        }

        if let Some(custom_sql) = &ds.custom_sql
            && !custom_sql.is_empty()
        {
            let char_count = custom_sql.chars().count();
            let mut sql_preview = custom_sql.chars().take(100).collect::<String>();
            sql_preview = sql_preview.replace('\n', " ");
            if char_count > 100 {
                sql_preview.push_str("...");
            }
            lines.push(format!("   SQL: {sql_preview}"));
        }

        for issue in &ds.issues {
            let emoji = if issue.severity == "high" {
                "🔴"
            } else if issue.severity == "medium" {
                "🟡"
            } else {
                "🟢"
            };
            lines.push(format!("   {emoji} {}", issue.description));
            lines.push(format!("      → {}", issue.suggestion));
        }
    }

    lines.push(String::new());
    lines.push(eq_line);
    lines.join("\n")
}
