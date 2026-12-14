use regex::{NoExpand, Regex};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::LazyLock;

static SELECT_STAR_FROM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i:SELECT)\s+\*\s+(?i:FROM)").unwrap());
static SELECT_STAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i:SELECT)\s+\*\s+").unwrap());

const COMMON_SQL_KEYWORDS: &[&str] = &[
    "all", "and", "as", "by", "case", "column", "count", "create", "date", "delete", "from",
    "group", "having", "insert", "join", "limit", "order", "select", "table", "then", "union",
    "update", "user", "when", "where", "with",
];

const STRIP_CHARS: &[char] = &['[', ']', '`', '"'];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialectSpec {
    pub name: String,
    pub code: String,
    pub open_quote: String,
    pub close_quote: String,
}

fn is_identifier_and_lower(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first.is_alphabetic()) {
        return false;
    }
    let mut has_lower = first.is_lowercase();
    if first.is_alphabetic() && !first.is_lowercase() {
        return false;
    }
    for ch in chars {
        if !(ch == '_' || ch.is_alphanumeric()) {
            return false;
        }
        if ch.is_lowercase() {
            has_lower = true;
        } else if ch.is_alphabetic() {
            return false;
        }
    }
    has_lower
}

fn remove_outer_quotes(identifier: &str) -> &str {
    let bytes = identifier.as_bytes();
    if bytes.len() >= 2
        && matches!(
            (bytes[0], bytes[bytes.len() - 1]),
            (b'[', b']') | (b'`', b'`') | (b'"', b'"')
        )
    {
        return &identifier[1..identifier.len() - 1];
    }
    identifier
}

impl DialectSpec {
    pub fn quote_identifier(&self, identifier: &str) -> Result<String, &'static str> {
        let value = identifier.trim();
        if value.is_empty() || identifier.contains('\0') {
            return Err("invalid_identifier");
        }
        if (self.code == "redshift" || self.code == "postgres")
            && is_identifier_and_lower(value)
            && !COMMON_SQL_KEYWORDS.contains(&value)
        {
            return Ok(value.to_owned());
        }
        let doubled = format!("{}{}", self.close_quote, self.close_quote);
        let escaped = value.replace(&self.close_quote, &doubled);
        Ok(format!(
            "{}{}{}",
            self.open_quote, escaped, self.close_quote
        ))
    }

    pub fn quote_qualified_name(&self, parts: &[&str]) -> Result<String, &'static str> {
        let mut quoted = Vec::new();
        for part in parts {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                quoted.push(self.quote_identifier(remove_outer_quotes(trimmed))?);
            }
        }
        if quoted.is_empty() {
            return Err("invalid_identifier");
        }
        Ok(quoted.join("."))
    }
}

#[derive(Clone, Debug)]
pub struct AuditColumnInput {
    pub name: String,
    pub is_used: bool,
    pub is_calculated: bool,
}

#[derive(Clone, Debug)]
pub struct DatasourceAuditInput {
    pub name: String,
    pub caption: String,
    pub table: Option<String>,
    pub schema: Option<String>,
    pub connection_class: Option<String>,
    pub used_columns: i64,
    pub total_columns: i64,
    pub usage_percent: f64,
    pub columns: Vec<AuditColumnInput>,
    pub dialect: Option<DialectSpec>,
    pub filter_sql: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptimizedQueryOutput {
    pub source_index: usize,
    pub datasource_name: String,
    pub schema: String,
    pub table: String,
    pub original_columns: i64,
    pub used_columns: i64,
    pub columns: Vec<String>,
    pub sql: String,
    pub savings_percent: f64,
    pub datasource_id: String,
    pub db_type: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CreateViewInput {
    pub table: String,
    pub schema: String,
    pub columns: Vec<String>,
    pub original_columns: i64,
    pub used_columns: i64,
    pub savings_percent: f64,
    pub dialect: DialectSpec,
    pub view_suffix: String,
}

pub fn generate_optimized_queries(
    datasources: &[DatasourceAuditInput],
) -> Result<Vec<OptimizedQueryOutput>, &'static str> {
    let mut queries = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    for (idx, ds) in datasources.iter().enumerate() {
        if !seen.insert(ds.name.as_str()) {
            continue;
        }
        if ds.used_columns == 0 {
            continue;
        }
        let Some(raw_table) = ds.table.as_deref().filter(|t| !t.is_empty()) else {
            continue;
        };

        let used_cols: Vec<&str> = ds
            .columns
            .iter()
            .filter(|c| c.is_used && !c.is_calculated)
            .map(|c| c.name.as_str())
            .collect();
        if used_cols.is_empty() {
            continue;
        }

        let table_name = raw_table.trim_matches(STRIP_CHARS);
        let schema_name = ds.schema.as_deref().unwrap_or("").trim_matches(STRIP_CHARS);
        if table_name.is_empty() {
            continue;
        }

        let mut clean_cols = Vec::with_capacity(used_cols.len());
        for col in used_cols {
            let mut clean = col.trim_matches(STRIP_CHARS);
            if let Some((_, rest)) = clean.split_once(':') {
                clean = rest.split(':').next().unwrap_or(rest);
            }
            clean_cols.push(clean.to_owned());
        }

        let Some(dialect) = ds.dialect.as_ref() else {
            return Err("missing_dialect");
        };
        let schema_table = dialect.quote_qualified_name(&[schema_name, table_name])?;
        let mut quoted_cols = Vec::with_capacity(clean_cols.len());
        for col in &clean_cols {
            quoted_cols.push(dialect.quote_identifier(col)?);
        }
        let columns_sql = quoted_cols.join(",\n    ");
        let db_info = match ds.connection_class.as_deref() {
            Some(cc) if !cc.is_empty() => format!("-- Base de datos: {}", dialect.name),
            _ => "-- Base de datos: No detectada (usando sintaxis Redshift)".to_owned(),
        };

        let where_clause = match ds.filter_sql.as_deref() {
            Some(filter_sql) => format!("WHERE {filter_sql}"),
            None => "-- WHERE [agregar filtros según análisis de filtros]".to_owned(),
        };

        let ahorro = 100.0 - ds.usage_percent;
        let sql = format!(
            "-- Consulta optimizada para: {}\n{}\n-- Columnas originales: {}, Usadas: {}\n-- Ahorro: {:.1}% menos columnas\n\nSELECT\n    {}\nFROM {}\n{}\n;",
            ds.caption,
            db_info,
            ds.total_columns,
            ds.used_columns,
            ahorro,
            columns_sql,
            schema_table,
            where_clause,
        );
        let savings = if ds.total_columns > 0 { ahorro } else { 0.0 };

        queries.push(OptimizedQueryOutput {
            source_index: idx,
            datasource_name: ds.caption.clone(),
            schema: schema_name.to_owned(),
            table: table_name.to_owned(),
            original_columns: ds.total_columns,
            used_columns: ds.used_columns,
            columns: clean_cols,
            sql,
            savings_percent: savings,
            datasource_id: ds.name.clone(),
            db_type: ds.connection_class.clone(),
        });
    }

    queries.sort_by(|a, b| {
        b.savings_percent
            .partial_cmp(&a.savings_percent)
            .unwrap_or(Ordering::Equal)
    });

    Ok(queries)
}

pub fn generate_create_view_sql(input: &CreateViewInput) -> Result<String, &'static str> {
    let table_name = input.table.trim_matches(STRIP_CHARS);
    let schema_name = input.schema.trim_matches(STRIP_CHARS);
    let view_name = format!("{table_name}{}", input.view_suffix);
    let schema_table = input
        .dialect
        .quote_qualified_name(&[schema_name, table_name])?;
    let schema_view = input
        .dialect
        .quote_qualified_name(&[schema_name, &view_name])?;
    let mut quoted_cols = Vec::with_capacity(input.columns.len());
    for col in &input.columns {
        quoted_cols.push(input.dialect.quote_identifier(col)?);
    }
    let columns_sql = quoted_cols.join(",\n    ");
    let create_view = if input.dialect.code == "sqlserver" {
        "CREATE OR ALTER VIEW"
    } else {
        "CREATE OR REPLACE VIEW"
    };

    Ok(format!(
        "-- Vista optimizada para Tableau\n-- Reduce {} columnas a {} ({:.1}% menos)\n\n{} {} AS\nSELECT\n    {}\nFROM {};\n\n-- Para usar en Tableau:\n-- 1. Editar conexión del datasource\n-- 2. Cambiar tabla de {} a {}\n-- 3. Regenerar extracto\n",
        input.original_columns,
        input.used_columns,
        input.savings_percent,
        create_view,
        schema_view,
        columns_sql,
        schema_table,
        input.table,
        view_name,
    ))
}

pub fn rewrite_select_star(sql_query: &str, used_columns: &[String]) -> String {
    if SELECT_STAR_FROM_RE.is_match(sql_query) {
        let columns_sql = used_columns.join(", ");
        let replacement = format!("SELECT {columns_sql} ");
        return SELECT_STAR_RE
            .replace(sql_query, NoExpand(replacement.as_str()))
            .into_owned();
    }
    sql_query.to_owned()
}
