use dataviz_pycompat::{py_islower, strip as py_strip};

use crate::unicode::{py_isidentifier, py_repr_str};

const COMMON_SQL_KEYWORDS: &[&str] = &[
    "all", "and", "as", "by", "case", "column", "count", "create", "date", "delete", "from",
    "group", "having", "insert", "join", "limit", "order", "select", "table", "then", "union",
    "update", "user", "when", "where", "with",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlDialect {
    pub name: String,
    pub code: String,
    pub open_quote: String,
    pub close_quote: String,
    pub supports_ilike: bool,
    pub date_format: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OracleError {
    UnsupportedDialect(String),
    EmptyIdentifier,
    NulIdentifier,
    EmptyQualifiedName,
    EmptySelectColumns,
}

impl OracleError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedDialect(_) => "unsupported_dialect",
            Self::EmptyIdentifier => "empty_identifier",
            Self::NulIdentifier => "nul_identifier",
            Self::EmptyQualifiedName => "empty_qualified_name",
            Self::EmptySelectColumns => "empty_select_columns",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::UnsupportedDialect(raw) => {
                format!("unsupported SQL backend: {}", py_repr_str(raw))
            }
            Self::EmptyIdentifier => "SQL identifiers must be non-empty strings".to_owned(),
            Self::NulIdentifier => "SQL identifiers cannot contain NUL bytes".to_owned(),
            Self::EmptyQualifiedName => "a qualified SQL name needs at least one part".to_owned(),
            Self::EmptySelectColumns => "SELECT requires at least one column".to_owned(),
        }
    }
}

pub fn remove_outer_quotes(identifier: &str) -> &str {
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

impl SqlDialect {
    pub fn quote_identifier(&self, identifier: &str) -> Result<String, OracleError> {
        let value = py_strip(identifier);
        if value.is_empty() {
            return Err(OracleError::EmptyIdentifier);
        }
        if identifier.contains('\0') {
            return Err(OracleError::NulIdentifier);
        }
        if (self.code == "redshift" || self.code == "postgres")
            && py_islower(value)
            && py_isidentifier(value)
            && COMMON_SQL_KEYWORDS.binary_search(&value).is_err()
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

    pub fn quote_qualified_name(&self, parts: &[String]) -> Result<String, OracleError> {
        let mut values = Vec::new();
        for part in parts {
            if !part.is_empty() {
                let stripped = py_strip(part);
                if !stripped.is_empty() {
                    values.push(stripped);
                }
            }
        }
        if values.is_empty() {
            return Err(OracleError::EmptyQualifiedName);
        }
        let mut quoted = Vec::with_capacity(values.len());
        for part in values {
            quoted.push(self.quote_identifier(remove_outer_quotes(part))?);
        }
        Ok(quoted.join("."))
    }

    pub fn format_column_list(&self, columns: &[String], indent: &str) -> String {
        let sep = format!(",\n{indent}");
        columns.join(&sep)
    }
}

pub fn dialect_by_code(code: &str) -> Option<SqlDialect> {
    let (name, open_quote, close_quote, supports_ilike, date_format) = match code {
        "redshift" => ("Amazon Redshift", "\"", "\"", true, "YYYY-MM-DD"),
        "postgres" => ("PostgreSQL", "\"", "\"", true, "YYYY-MM-DD"),
        "sqlserver" => ("SQL Server", "[", "]", false, "YYYY-MM-DD"),
        "mysql" => ("MySQL", "`", "`", false, "%Y-%m-%d"),
        "oracle" => ("Oracle", "\"", "\"", false, "YYYY-MM-DD"),
        "bigquery" => ("Google BigQuery", "`", "`", false, "%Y-%m-%d"),
        "snowflake" => ("Snowflake", "\"", "\"", true, "YYYY-MM-DD"),
        "hyper" => ("Tableau Hyper", "\"", "\"", false, "YYYY-MM-DD"),
        _ => return None,
    };
    Some(SqlDialect {
        name: name.to_owned(),
        code: code.to_owned(),
        open_quote: open_quote.to_owned(),
        close_quote: close_quote.to_owned(),
        supports_ilike,
        date_format: date_format.to_owned(),
    })
}

pub fn default_dialect() -> SqlDialect {
    dialect_by_code("redshift").expect("redshift dialect exists")
}

pub fn get_dialect(
    connection_class: Option<&str>,
    strict: bool,
) -> Result<SqlDialect, OracleError> {
    let Some(raw) = connection_class.filter(|s| !s.is_empty()) else {
        return Ok(default_dialect());
    };
    let lowered = raw.to_lowercase();
    let stripped = py_strip(&lowered);
    let mapped = match stripped {
        "amazon redshift" | "amazon-redshift" => "redshift",
        "postgres" | "postgresql" => "postgres",
        "sql server" | "mssql" => "sqlserver",
        "google bigquery" => "bigquery",
        "snowflake" => "snowflake",
        other => other,
    };
    if let Some(dialect) = dialect_by_code(mapped) {
        return Ok(dialect);
    }
    if strict {
        return Err(OracleError::UnsupportedDialect(raw.to_owned()));
    }
    Ok(default_dialect())
}

pub fn format_sql_select(
    columns: &[String],
    schema: &str,
    table: &str,
    where_clause: Option<&str>,
    dialect: Option<&SqlDialect>,
    comment_header: Option<&str>,
) -> Result<String, OracleError> {
    let fallback = default_dialect();
    let active = dialect.unwrap_or(&fallback);
    if columns.is_empty() {
        return Err(OracleError::EmptySelectColumns);
    }
    let mut quoted_cols = Vec::with_capacity(columns.len());
    for col in columns {
        quoted_cols.push(active.quote_identifier(col)?);
    }
    let cols_sql = active.format_column_list(&quoted_cols, "    ");
    let qualified_parts = [schema.to_owned(), table.to_owned()];
    let from_clause = active.quote_qualified_name(&qualified_parts)?;
    let mut lines = Vec::with_capacity(6);
    if let Some(header) = comment_header.filter(|s| !s.is_empty()) {
        lines.push(format!("-- {header}"));
    }
    lines.push("SELECT".to_owned());
    lines.push(format!("    {cols_sql}"));
    lines.push(format!("FROM {from_clause}"));
    if let Some(where_sql) = where_clause.filter(|s| !s.is_empty()) {
        lines.push(format!("WHERE {where_sql}"));
    }
    lines.push(";".to_owned());
    Ok(lines.join("\n"))
}
