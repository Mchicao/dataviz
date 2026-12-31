mod code;
mod mquery;
pub mod powerbi;
pub mod tableau;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use dataviz_service_core::external_source::{
    ColumnRef, ColumnType, EntitySource, ExternalSource, MAX_CUSTOM_SQL_BYTES, MAX_SOURCE_COLUMNS,
    Relation, RowFilter, SourceCode, SourceColumn, SourceConnector, SourceOutcome, SourceServer,
};
use serde_json::{Value, json};

use crate::ir_compiler::{items, text};

type Extraction<T> = Result<T, String>;

const SECRET_WORDS: [&str; 6] = [
    "password",
    "passwd",
    "pwd",
    "secret",
    "api_key",
    "access_key",
];

fn unsupported<T>(reason: impl Into<String>) -> Extraction<T> {
    Err(reason.into())
}

struct Located {
    from: ColumnRef,
    types: Vec<ColumnType>,
}

struct Dataset {
    server: SourceServer,
    relation: Relation,
    filters: Vec<RowFilter>,
}

fn entity_source(entity: &str, source: Extraction<ExternalSource>) -> EntitySource {
    EntitySource {
        entity: entity.to_owned(),
        outcome: match source {
            Ok(source) => SourceOutcome::Ready { source },
            Err(reason) => SourceOutcome::Unsupported { reason },
        },
        code: SourceCode::default(),
    }
}

fn server(
    connector: SourceConnector,
    address: &str,
    port: &str,
    database: &str,
    username: &str,
) -> Extraction<SourceServer> {
    let address = address.trim();
    let address = address.strip_prefix("tcp:").unwrap_or(address);
    let separators: &[char] = match connector {
        SourceConnector::SqlServer => &[',', ':'],
        _ => &[':'],
    };
    let (host, port) = match address.rsplit_once(separators) {
        Some((host, port)) => (host.trim(), port.trim()),
        None => (address, port.trim()),
    };
    let host = match host.split_once('\\') {
        Some((host, _)) if connector == SourceConnector::SqlServer && !port.is_empty() => host,
        Some(_) if connector == SourceConnector::SqlServer => {
            return unsupported("the server is a named instance without a port");
        }
        _ => host,
    };
    let port = match port {
        "" => connector.default_port(),
        port => match port.parse() {
            Ok(port) if port > 0 => port,
            _ => return unsupported("the server port is not valid"),
        },
    };
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !valid {
        return unsupported("the server address is not a host name");
    }
    let database = database.trim();
    if database.is_empty() || database.len() > 128 || database.chars().any(char::is_control) {
        return unsupported("the database name is missing");
    }
    Ok(SourceServer {
        connector,
        host: host.to_ascii_lowercase(),
        port,
        database: database.to_owned(),
        username: username
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect(),
    })
}

fn custom_sql(source: &str) -> Extraction<String> {
    let sql = source.trim().trim_end_matches(';').trim_end();
    let first: String = sql
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    if !matches!(first.as_str(), "select" | "with") || sql.contains([';', '\0']) {
        return unsupported("the custom SQL is not a single SELECT");
    }
    if sql.len() > MAX_CUSTOM_SQL_BYTES {
        return unsupported("the custom SQL is too long");
    }
    let lower = sql.to_ascii_lowercase();
    if SECRET_WORDS.iter().any(|word| lower.contains(word)) {
        return unsupported("the custom SQL may contain a credential");
    }
    Ok(sql.to_owned())
}

fn column_type(data_type: &str) -> Option<ColumnType> {
    Some(match data_type {
        "string" => ColumnType::Text,
        "integer" => ColumnType::Integer,
        "decimal" => ColumnType::Decimal,
        "boolean" => ColumnType::Boolean,
        "date" => ColumnType::Date,
        "datetime" => ColumnType::DateTime,
        _ => return None,
    })
}

fn bind_columns(
    entity: &Value,
    dataset: Dataset,
    locate: impl Fn(&str) -> Option<Located>,
) -> Extraction<ExternalSource> {
    let mut seen = BTreeSet::new();
    let mut columns = Vec::new();
    let mut missing = Vec::new();
    for field in items(entity, "fields") {
        if !field["expression"].is_null() {
            continue;
        }
        let name = match text(field, "source_column") {
            "" => text(field, "name"),
            name => name,
        };
        if name.is_empty() || !seen.insert(name.to_owned()) {
            continue;
        }
        match locate(name) {
            Some(Located { from, mut types }) => {
                if let Some(expected) = column_type(text(field, "data_type"))
                    && types.last() != Some(&expected)
                {
                    types.push(expected);
                }
                columns.push(SourceColumn {
                    name: name.to_owned(),
                    from,
                    types,
                });
            }
            None => missing.push(name.to_owned()),
        }
    }
    if columns.is_empty() {
        return unsupported("none of its columns could be matched to the source");
    }
    if columns.len() > MAX_SOURCE_COLUMNS {
        return unsupported("it has too many columns");
    }
    Ok(ExternalSource {
        server: dataset.server,
        relation: dataset.relation,
        columns,
        filters: dataset.filters,
        missing,
    })
}

pub fn summary(sources: &[EntitySource]) -> Value {
    sources
        .iter()
        .map(|source| match &source.outcome {
            SourceOutcome::Ready { source: found } => json!({
                "entity": source.entity,
                "status": "ready",
                "connector": found.server.connector.as_str(),
                "missing_columns": found.missing,
            }),
            SourceOutcome::Unsupported { reason } => json!({
                "entity": source.entity,
                "status": "unsupported",
                "reason": reason,
            }),
        })
        .collect()
}
