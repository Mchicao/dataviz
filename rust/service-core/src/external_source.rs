use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const MAX_SOURCE_COLUMNS: usize = 1_000;
pub const MAX_CUSTOM_SQL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceConnector {
    Postgres,
    Redshift,
    SqlServer,
    MySql,
}

impl SourceConnector {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Redshift => "redshift",
            Self::SqlServer => "sqlserver",
            Self::MySql => "mysql",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::Postgres => 5432,
            Self::Redshift => 5439,
            Self::SqlServer => 1433,
            Self::MySql => 3306,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceServer {
    pub connector: SourceConnector,
    pub host: String,
    pub port: u16,
    pub database: String,
    #[serde(default)]
    pub username: String,
}

impl SourceServer {
    pub fn key(&self) -> String {
        format!(
            "{}://{}:{}/{}",
            self.connector.as_str(),
            self.host,
            self.port,
            self.database
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ColumnRef {
    pub relation: String,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Relation {
    Table {
        schema: String,
        name: String,
        alias: String,
    },
    Query {
        sql: String,
        alias: String,
    },
    Join {
        join: JoinKind,
        left: Box<Relation>,
        right: Box<Relation>,
        on: Vec<(ColumnRef, ColumnRef)>,
    },
}

impl Relation {
    pub fn aliases(&self) -> Vec<&str> {
        match self {
            Self::Table { alias, .. } | Self::Query { alias, .. } => vec![alias],
            Self::Join { left, right, .. } => {
                let mut aliases = left.aliases();
                aliases.extend(right.aliases());
                aliases
            }
        }
    }

    pub fn custom_sql(&self) -> Vec<&str> {
        match self {
            Self::Table { .. } => Vec::new(),
            Self::Query { sql, .. } => vec![sql],
            Self::Join { left, right, .. } => {
                let mut queries = left.custom_sql();
                queries.extend(right.custom_sql());
                queries
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnType {
    Text,
    Integer,
    Decimal,
    Currency,
    Boolean,
    Date,
    DateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceColumn {
    pub name: String,
    #[serde(flatten)]
    pub from: ColumnRef,
    #[serde(default)]
    pub types: Vec<ColumnType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum SourceLiteral {
    Null,
    Text(String),
    Number(String),
    Boolean(bool),
    Date(String),
    DateTime(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum RowFilter {
    All {
        items: Vec<RowFilter>,
    },
    Any {
        items: Vec<RowFilter>,
    },
    Compare {
        column: ColumnRef,
        comparison: Comparison,
        literal: SourceLiteral,
    },
}

impl RowFilter {
    pub fn columns(&self) -> Vec<&ColumnRef> {
        match self {
            Self::All { items } | Self::Any { items } => {
                items.iter().flat_map(Self::columns).collect()
            }
            Self::Compare { column, .. } => vec![column],
        }
    }
}

pub type RowFilters = BTreeMap<String, Vec<RowFilter>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSource {
    pub server: SourceServer,
    pub relation: Relation,
    pub columns: Vec<SourceColumn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<RowFilter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySource {
    pub entity: String,
    #[serde(flatten)]
    pub outcome: SourceOutcome,
    #[serde(default, skip_serializing_if = "SourceCode::is_empty")]
    pub code: SourceCode,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCode {
    #[serde(default)]
    pub origins: Vec<SourceOrigin>,
    #[serde(default)]
    pub queries: Vec<SourceQuery>,
    #[serde(default)]
    pub incomplete: bool,
}

impl SourceCode {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceOrigin {
    pub function: String,
    pub location: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceQuery {
    pub name: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SourceOutcome {
    Ready { source: ExternalSource },
    Unsupported { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_survives_its_stored_form() {
        let column = |relation: &str, column: &str| ColumnRef {
            relation: relation.into(),
            column: column.into(),
        };
        let source = EntitySource {
            entity: "Sales".into(),
            outcome: SourceOutcome::Ready {
                source: ExternalSource {
                    server: SourceServer {
                        connector: SourceConnector::SqlServer,
                        host: "db.example.com".into(),
                        port: 1433,
                        database: "shop".into(),
                        username: String::new(),
                    },
                    relation: Relation::Join {
                        join: JoinKind::Left,
                        left: Box::new(Relation::Table {
                            schema: "dbo".into(),
                            name: "orders".into(),
                            alias: "o".into(),
                        }),
                        right: Box::new(Relation::Query {
                            sql: "SELECT 1 AS id".into(),
                            alias: "c".into(),
                        }),
                        on: vec![(column("o", "id"), column("c", "id"))],
                    },
                    columns: vec![SourceColumn {
                        name: "Order".into(),
                        from: column("o", "id"),
                        types: vec![ColumnType::Integer],
                    }],
                    filters: vec![RowFilter::Any {
                        items: vec![RowFilter::Compare {
                            column: column("o", "id"),
                            comparison: Comparison::Ne,
                            literal: SourceLiteral::Null,
                        }],
                    }],
                    missing: Vec::new(),
                },
            },
            code: SourceCode {
                origins: vec![SourceOrigin {
                    function: "Sql.Database".into(),
                    location: vec!["db.example.com".into(), "shop".into()],
                }],
                queries: vec![SourceQuery {
                    name: "Sales".into(),
                    text: "let a = 1 in a".into(),
                }],
                incomplete: false,
            },
        };
        let stored = serde_json::to_value(&source).unwrap();
        assert_eq!(stored["status"], "ready");
        assert_eq!(stored["source"]["server"]["connector"], "sqlserver");
        assert_eq!(
            serde_json::from_value::<EntitySource>(stored).unwrap(),
            source
        );
        let older = serde_json::json!({"entity": "Sales", "status": "unsupported", "reason": "x"});
        let older = serde_json::from_value::<EntitySource>(older).unwrap();
        assert!(older.code.is_empty());
    }
}
