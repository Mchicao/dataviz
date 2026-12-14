use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const MAX_XML_NODES: usize = 500_000;
pub const MAX_XML_DEPTH: usize = 256;

static BRACKET_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\[\]]+)\]").unwrap());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnInfo {
    pub name: String,
    pub local_name: String,
    pub data_type: String,
    pub width: Option<i64>,
    pub aggregation: Option<String>,
    pub is_used: bool,
    pub is_hidden: bool,
    pub is_calculated: bool,
    pub used_in_worksheets: Vec<String>,
}

impl ColumnInfo {
    pub fn optimization_priority(&self) -> i64 {
        if self.is_calculated {
            return 0;
        }
        let mut priority = 0;
        if !self.is_used {
            priority += 100;
        }
        if self.data_type == "string" {
            priority += 50;
            if let Some(w) = self.width
                && w > 50
            {
                priority += w;
            }
        } else if self.data_type == "date" || self.data_type == "datetime" {
            priority += 20;
        }
        priority
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatasourceAudit {
    pub name: String,
    pub caption: String,
    pub table: Option<String>,
    pub schema: Option<String>,
    pub server: Option<String>,
    pub database: Option<String>,
    pub total_columns: i64,
    pub used_columns: i64,
    pub unused_columns: i64,
    pub hidden_columns: i64,
    pub connection_class: Option<String>,
    pub custom_sql: Option<String>,
    pub columns: Vec<ColumnInfo>,
}

impl DatasourceAudit {
    pub fn usage_percent(&self) -> f64 {
        if self.total_columns == 0 {
            return 100.0;
        }
        (self.used_columns as f64 / self.total_columns as f64) * 100.0
    }

    pub fn optimization_suggestions(&self) -> Vec<String> {
        let mut suggestions = Vec::new();
        let unused: Vec<&ColumnInfo> = self
            .columns
            .iter()
            .filter(|c| !c.is_used && !c.is_hidden)
            .collect();

        if self.hidden_columns > 0 {
            suggestions.push(format!(
                "✅ Ya hay {} columnas ocultas en Tableau",
                self.hidden_columns
            ));
        }

        if !unused.is_empty() {
            suggestions.push(format!(
                "Ocultar {} columnas adicionales no usadas",
                unused.len()
            ));

            let high_cardinality: Vec<&str> = unused
                .iter()
                .filter(|c| c.data_type == "string" && c.width.is_some_and(|w| w != 0 && w > 30))
                .take(5)
                .map(|c| c.name.as_str())
                .collect();
            if !high_cardinality.is_empty() {
                suggestions.push(format!(
                    "Priorizar strings largos: {}",
                    high_cardinality.join(", ")
                ));
            }

            let id_count = unused
                .iter()
                .filter(|c| {
                    let lower = c.name.to_lowercase();
                    ["_id", "id_", "guid", "uuid", "key"]
                        .iter()
                        .any(|pat| lower.contains(pat))
                })
                .count();
            if id_count > 0 {
                suggestions.push(format!(
                    "Columnas tipo ID no usadas: {id_count} (alto impacto)"
                ));
            }
        } else if self.hidden_columns > 0 {
            suggestions.push("✅ Workbook ya está completamente optimizado".to_owned());
        }

        if self.total_columns > 50 {
            suggestions.push(format!(
                "⚠️ Tabla Ancha ({} cols): Considera normalizar a Star Schema (Fact/Dim) en Power BI.",
                self.total_columns
            ));
        }

        suggestions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbookAudit {
    pub file_path: String,
    pub workbook_name: String,
    pub datasources: Vec<DatasourceAudit>,
    pub worksheets_count: i64,
    pub dashboards_count: i64,
    pub total_columns: i64,
    pub total_used: i64,
    pub total_unused: i64,
}

impl WorkbookAudit {
    pub fn optimization_potential(&self) -> &'static str {
        if self.total_columns == 0 {
            return "N/A";
        }
        let unused_pct = (self.total_unused as f64 / self.total_columns as f64) * 100.0;
        if unused_pct > 50.0 {
            "🔴 ALTO - Más del 50% de columnas no usadas"
        } else if unused_pct > 25.0 {
            "🟡 MEDIO - 25-50% de columnas no usadas"
        } else if unused_pct > 10.0 {
            "🟢 BAJO - 10-25% de columnas no usadas"
        } else {
            "✅ ÓPTIMO - Menos del 10% no usadas"
        }
    }
}

fn xml_tag_matches(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().namespace().is_none() && node.tag_name().name() == name
}

fn find_child_text(node: Node<'_, '_>, tag: &str) -> Option<String> {
    let child = node.children().find(|n| xml_tag_matches(*n, tag))?;
    let mut out = String::new();
    for c in child.children() {
        if c.is_element() {
            break;
        }
        if c.is_text()
            && let Some(text) = c.text()
        {
            out.push_str(text);
        }
    }
    Some(out)
}

fn append_escaped_text(out: &mut String, s: &str, escape_quotes: bool) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if escape_quotes => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn serialize_xml_subtree(node: Node<'_, '_>, out: &mut String) {
    if !node.is_element() {
        return;
    }
    let tag = node.tag_name().name();
    out.push('<');
    out.push_str(tag);
    for attr in node.attributes() {
        out.push(' ');
        out.push_str(attr.name());
        out.push_str("=\"");
        append_escaped_text(out, attr.value(), true);
        out.push('"');
    }
    let has_children = node
        .children()
        .any(|c| c.is_element() || (c.is_text() && c.text().is_some()));
    if !has_children {
        out.push_str(" />");
        return;
    }
    out.push('>');
    for child in node.children() {
        if child.is_element() {
            serialize_xml_subtree(child, out);
        } else if child.is_text()
            && let Some(text) = child.text()
        {
            append_escaped_text(out, text, false);
        }
    }
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

fn extract_defined_columns(ds: Node<'_, '_>) -> Result<Vec<(String, ColumnInfo)>, &'static str> {
    let mut columns: Vec<(String, ColumnInfo)> = Vec::new();
    let mut col_index: HashMap<String, usize> = HashMap::new();
    let mut hidden_columns: HashSet<String> = HashSet::new();

    for col in ds
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "column") && n.attribute("hidden") == Some("true"))
    {
        let col_name = col.attribute("name").unwrap_or("").trim_matches(['[', ']']);
        if !col_name.is_empty() {
            hidden_columns.insert(col_name.to_owned());
        }
    }

    for metadata in ds.descendants().skip(1).filter(|n| {
        xml_tag_matches(*n, "metadata-record") && n.attribute("class") == Some("column")
    }) {
        let remote_name = find_child_text(metadata, "remote-name").unwrap_or_default();
        let local_name = find_child_text(metadata, "local-name")
            .unwrap_or_default()
            .trim_matches(['[', ']'])
            .to_owned();
        let local_type =
            find_child_text(metadata, "local-type").unwrap_or_else(|| "string".to_owned());
        let width = match find_child_text(metadata, "width") {
            Some(ref text) if !text.is_empty() => {
                let parsed = text.trim().parse::<i64>().map_err(|_| "bad_width")?;
                Some(parsed)
            }
            _ => None,
        };
        let aggregation = find_child_text(metadata, "aggregation");

        if !remote_name.is_empty() {
            let is_hidden = hidden_columns.contains(&local_name);
            let info = ColumnInfo {
                name: remote_name,
                local_name: local_name.clone(),
                data_type: local_type,
                width,
                aggregation,
                is_used: false,
                is_hidden,
                is_calculated: false,
                used_in_worksheets: Vec::new(),
            };
            if let Some(&idx) = col_index.get(&local_name) {
                columns[idx].1 = info;
            } else {
                col_index.insert(local_name.clone(), columns.len());
                columns.push((local_name, info));
            }
        }
    }

    for col in ds
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "column"))
    {
        let col_name = col.attribute("name").unwrap_or("").trim_matches(['[', ']']);
        let is_calc = col.children().any(|n| xml_tag_matches(n, "calculation"));

        if !col_name.is_empty() {
            if let Some(&idx) = col_index.get(col_name) {
                if is_calc {
                    columns[idx].1.is_calculated = true;
                }
            } else {
                let datatype = col.attribute("datatype").unwrap_or("string").to_owned();
                let is_hidden = col.attribute("hidden") == Some("true");
                let key = col_name.to_owned();
                let info = ColumnInfo {
                    name: key.clone(),
                    local_name: key.clone(),
                    data_type: datatype,
                    width: None,
                    aggregation: None,
                    is_used: false,
                    is_hidden,
                    is_calculated: is_calc,
                    used_in_worksheets: Vec::new(),
                };
                col_index.insert(key.clone(), columns.len());
                columns.push((key, info));
            }
        }
    }

    Ok(columns)
}

fn extract_used_columns_from_worksheet(ws: Node<'_, '_>) -> HashSet<String> {
    let mut used = HashSet::new();

    for dep in ws
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "datasource-dependencies"))
    {
        for col in dep
            .descendants()
            .skip(1)
            .filter(|n| xml_tag_matches(*n, "column"))
        {
            let col_name = col.attribute("name").unwrap_or("").trim_matches(['[', ']']);
            if !col_name.is_empty() {
                used.insert(col_name.to_owned());
            }
        }
    }

    for encoding in ws
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "encoding"))
    {
        let col_ref = encoding
            .attribute("column")
            .unwrap_or("")
            .trim_matches(['[', ']']);
        if !col_ref.is_empty() {
            used.insert(col_ref.to_owned());
        }
    }

    for filter_elem in ws
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "filter"))
    {
        let col_ref = filter_elem
            .attribute("column")
            .unwrap_or("")
            .trim_matches(['[', ']']);
        if !col_ref.is_empty() {
            used.insert(col_ref.to_owned());
        }
    }

    let mut xml_str = String::new();
    serialize_xml_subtree(ws, &mut xml_str);
    for cap in BRACKET_RE.captures_iter(&xml_str) {
        if let Some(m) = cap.get(1).map(|g| g.as_str())
            && !m.contains('.')
            && !m.starts_with("Parameters")
        {
            used.insert(m.to_owned());
        }
    }

    used
}

fn workbook_name_from_path(file_path: &str) -> String {
    let base = file_path.rsplit(['/', '\\']).next().unwrap_or(file_path);
    base.replace(".twb", "")
}

pub fn audit_twb_xml(file_path: &str, xml: &str) -> Result<WorkbookAudit, &'static str> {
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
    let workbook_name = workbook_name_from_path(file_path);

    let worksheets: Vec<Node<'_, '_>> = root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "worksheet"))
        .collect();
    let worksheets_count = worksheets.len() as i64;
    let dashboards_count = root
        .descendants()
        .skip(1)
        .filter(|n| xml_tag_matches(*n, "dashboard"))
        .count() as i64;

    let mut all_used_columns: HashMap<String, HashSet<String>> = HashMap::new();
    let mut worksheet_usage: HashMap<String, Vec<String>> = HashMap::new();

    for ws in worksheets {
        let ws_name = ws.attribute("name").unwrap_or("Unknown");
        let deps: Vec<Node<'_, '_>> = ws
            .descendants()
            .skip(1)
            .filter(|n| xml_tag_matches(*n, "datasource-dependencies"))
            .collect();
        if deps.is_empty() {
            continue;
        }
        let used_in_ws = extract_used_columns_from_worksheet(ws);
        for dep in deps {
            let ds_name = dep.attribute("datasource").unwrap_or("").to_owned();
            let entry = all_used_columns.entry(ds_name).or_default();
            for col in &used_in_ws {
                entry.insert(col.clone());
                worksheet_usage
                    .entry(col.clone())
                    .or_default()
                    .push(ws_name.to_owned());
            }
        }
    }

    let mut datasources = Vec::new();
    let mut total_columns = 0i64;
    let mut total_used = 0i64;
    let mut total_unused = 0i64;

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
            let relation = ds
                .descendants()
                .skip(1)
                .filter(|n| xml_tag_matches(*n, "connection"))
                .find_map(|c| c.children().find(|r| xml_tag_matches(*r, "relation")));

            let schema = conn.and_then(|c| c.attribute("schema")).map(str::to_owned);
            let server = conn.and_then(|c| c.attribute("server")).map(str::to_owned);
            let database = conn.and_then(|c| c.attribute("dbname")).map(str::to_owned);
            let table = relation.and_then(|r| r.attribute("table")).map(|raw| {
                if raw.is_empty() {
                    String::new()
                } else {
                    raw.trim_matches(['[', ']'])
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_owned()
                }
            });

            let named_conn = ds
                .descendants()
                .skip(1)
                .filter(|n| xml_tag_matches(*n, "named-connections"))
                .find_map(|nc| {
                    nc.children()
                        .filter(|n| xml_tag_matches(*n, "named-connection"))
                        .find_map(|c| c.children().find(|r| xml_tag_matches(*r, "connection")))
                });
            let mut connection_class = named_conn
                .and_then(|c| c.attribute("class"))
                .map(str::to_owned);
            if connection_class.as_deref().is_none_or(str::is_empty)
                && let Some(c) = conn
                && let Some(direct_class) = c.attribute("class")
                && !direct_class.is_empty()
                && direct_class != "federated"
            {
                connection_class = Some(direct_class.to_owned());
            }

            let defined_columns = extract_defined_columns(ds)?;
            let used_in_ds = all_used_columns.get(ds_name);

            let mut columns_list = Vec::with_capacity(defined_columns.len());
            for (col_name, mut col_info) in defined_columns {
                if let Some(used_set) = used_in_ds
                    && (used_set.contains(&col_name) || used_set.contains(&col_info.name))
                {
                    col_info.is_used = true;
                    if let Some(ws_list) = worksheet_usage.get(&col_name) {
                        col_info.used_in_worksheets = ws_list.clone();
                    }
                }
                columns_list.push(col_info);
            }

            let ds_total = columns_list.len() as i64;
            let ds_used = columns_list.iter().filter(|c| c.is_used).count() as i64;
            let ds_hidden = columns_list.iter().filter(|c| c.is_hidden).count() as i64;
            let ds_unused = ds_total - ds_used;

            columns_list.sort_by_key(|a| std::cmp::Reverse(a.optimization_priority()));

            total_columns += ds_total;
            total_used += ds_used;
            total_unused += ds_unused;

            datasources.push(DatasourceAudit {
                name: ds_name.to_owned(),
                caption: ds_caption.to_owned(),
                table,
                schema,
                server,
                database,
                total_columns: ds_total,
                used_columns: ds_used,
                unused_columns: ds_unused,
                hidden_columns: ds_hidden,
                connection_class,
                custom_sql: None,
                columns: columns_list,
            });
        }
    }

    Ok(WorkbookAudit {
        file_path: file_path.to_owned(),
        workbook_name,
        datasources,
        worksheets_count,
        dashboards_count,
        total_columns,
        total_used,
        total_unused,
    })
}

pub fn generate_audit_report(audit: &WorkbookAudit) -> String {
    let mut lines = Vec::new();
    let eq_line = "=".repeat(70);
    let dash_line = "-".repeat(50);
    lines.push(eq_line.clone());
    lines.push(format!("AUDITORÍA DE COLUMNAS: {}", audit.workbook_name));
    lines.push(eq_line.clone());
    lines.push(format!("Archivo: {}", audit.file_path));
    lines.push(format!(
        "Worksheets: {} | Dashboards: {}",
        audit.worksheets_count, audit.dashboards_count
    ));
    lines.push(format!("Columnas totales: {}", audit.total_columns));
    lines.push(format!("Columnas usadas: {}", audit.total_used));
    lines.push(format!("Columnas NO usadas: {}", audit.total_unused));
    lines.push(format!(
        "Potencial de optimización: {}",
        audit.optimization_potential()
    ));
    lines.push(String::new());

    for ds in &audit.datasources {
        lines.push(dash_line.clone());
        lines.push(format!("📊 DATASOURCE: {}", ds.caption));
        let table_str = ds.table.as_deref().unwrap_or("None");
        match ds.schema.as_deref() {
            Some(schema) if !schema.is_empty() => {
                lines.push(format!("   Tabla: {schema}.{table_str}"));
            }
            _ => {
                lines.push(format!("   Tabla: {table_str}"));
            }
        }
        let server_str = ds.server.as_deref().unwrap_or("None");
        lines.push(format!("   Servidor: {server_str}"));
        lines.push(format!(
            "   Columnas: {}/{} usadas ({:.1}%)",
            ds.used_columns,
            ds.total_columns,
            ds.usage_percent()
        ));

        let suggestions = ds.optimization_suggestions();
        if !suggestions.is_empty() {
            lines.push("   💡 Sugerencias:".to_owned());
            for sug in suggestions {
                lines.push(format!("      - {sug}"));
            }
        }

        let unused: Vec<&ColumnInfo> = ds.columns.iter().filter(|c| !c.is_used).collect();
        if !unused.is_empty() {
            lines.push("   ⚠️ Top columnas a ocultar:".to_owned());
            for col in unused.iter().take(10) {
                let mut type_info = format!("({}", col.data_type);
                if let Some(w) = col.width
                    && w != 0
                {
                    type_info.push_str(&format!(", width={w}"));
                }
                type_info.push(')');
                lines.push(format!("      - {} {type_info}", col.name));
            }
            if unused.len() > 10 {
                lines.push(format!("      ... y {} más", unused.len() - 10));
            }
        }
    }

    lines.push(String::new());
    lines.push(eq_line);
    lines.join("\n")
}
