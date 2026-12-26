mod postgres;
mod sql;
mod sqlserver;

use std::net::IpAddr;
use std::time::Duration;

use dataviz_service_core::external_source::{ExternalSource, SourceConnector};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::Serialize;

use crate::types::{
    CancelGuard, PhysicalField, PhysicalType, TimestampUnit, TypedTable, budget_error,
    source_read_error,
};
use sql::{NativeType, Projection, Statement, convert};

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub address: IpAddr,
    pub encrypted: bool,
}

pub struct Login<'a> {
    pub username: &'a str,
    pub password: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub struct LoadLimits {
    pub max_rows: usize,
    pub max_bytes: usize,
    pub max_time: Duration,
}

impl Default for LoadLimits {
    fn default() -> Self {
        Self {
            max_rows: 1_000_000,
            max_bytes: 512 * 1024 * 1024,
            max_time: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedColumn {
    pub name: String,
    pub reason: String,
}

#[derive(Debug)]
pub struct LoadedTable {
    pub table: TypedTable,
    pub skipped: Vec<SkippedColumn>,
}

pub fn connector_available(connector: SourceConnector) -> bool {
    matches!(
        connector,
        SourceConnector::Postgres | SourceConnector::Redshift | SourceConnector::SqlServer
    )
}

fn require(connector: SourceConnector) -> ServiceResult<()> {
    if connector_available(connector) {
        return Ok(());
    }
    Err(ServiceError::new(
        "This database cannot be read yet.",
        422,
        "EXTERNAL_CONNECTOR_UNAVAILABLE",
    ))
}

pub async fn check_external_source(
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
    limits: &LoadLimits,
) -> ServiceResult<Vec<SkippedColumn>> {
    require(source.server.connector)?;
    if source.server.connector == SourceConnector::SqlServer {
        return sqlserver::check(source, endpoint, login, limits).await;
    }
    postgres::check(source, endpoint, login, limits).await
}

pub async fn load_external_source(
    entity: &str,
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
    limits: &LoadLimits,
    cancel: &dyn CancelGuard,
) -> ServiceResult<LoadedTable> {
    require(source.server.connector)?;
    if source.server.connector == SourceConnector::SqlServer {
        return sqlserver::load(entity, source, endpoint, login, limits, cancel).await;
    }
    postgres::load(entity, source, endpoint, login, limits, cancel).await
}

const PAGE_ROWS: usize = 5_000;
const PAGE_BYTES: usize = 8 * 1024 * 1024;
const VALUE_BYTES: usize = 8;

struct Meter<'a> {
    limits: &'a LoadLimits,
    rows: usize,
    bytes: usize,
    page_rows: usize,
    page_bytes: usize,
}

impl<'a> Meter<'a> {
    fn new(limits: &'a LoadLimits) -> Self {
        Self {
            limits,
            rows: 0,
            bytes: 0,
            page_rows: 0,
            page_bytes: 0,
        }
    }

    fn page_is_full(&mut self, columns: usize, text_bytes: usize) -> ServiceResult<bool> {
        let bytes = columns
            .saturating_mul(VALUE_BYTES)
            .saturating_add(text_bytes);
        self.rows += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.rows > self.limits.max_rows || self.bytes > self.limits.max_bytes {
            return Err(too_large());
        }
        self.page_rows += 1;
        self.page_bytes = self.page_bytes.saturating_add(bytes);
        let full = self.page_rows >= PAGE_ROWS || self.page_bytes >= PAGE_BYTES;
        if full {
            self.page_rows = 0;
            self.page_bytes = 0;
        }
        Ok(full)
    }
}

fn unreachable_source() -> ServiceError {
    ServiceError::new(
        "The database did not accept the connection. Check its address, its TLS certificate and its firewall.",
        502,
        "EXTERNAL_SOURCE_UNREACHABLE",
    )
}

fn login_failed() -> ServiceError {
    ServiceError::new(
        "The database rejected the user name or password.",
        422,
        "EXTERNAL_SOURCE_LOGIN_FAILED",
    )
}

fn forbidden() -> ServiceError {
    ServiceError::new(
        "This user cannot read one of the tables.",
        422,
        "EXTERNAL_SOURCE_FORBIDDEN",
    )
}

fn changed() -> ServiceError {
    ServiceError::new(
        "The database no longer has one of the tables or columns of this report.",
        422,
        "EXTERNAL_SOURCE_CHANGED",
    )
}

fn rejected_query() -> ServiceError {
    ServiceError::new(
        "The database could not run the query of this data source.",
        422,
        "EXTERNAL_SOURCE_INVALID",
    )
}

fn too_slow() -> ServiceError {
    budget_error("The database took too long to answer.")
}

fn too_large() -> ServiceError {
    budget_error("The table is larger than a data source can be. Filter it at the source.")
}

fn projections(
    source: &ExternalSource,
    statement: &Statement<'_>,
    found: &[NativeType],
) -> ServiceResult<(Vec<Projection>, Vec<SkippedColumn>)> {
    if found.len() != source.columns.len() {
        return Err(source_read_error("The database returned other columns."));
    }
    let mut columns = Vec::new();
    let mut skipped = Vec::new();
    for (column, native) in source.columns.iter().zip(found) {
        let from = statement.column(&column.from)?;
        match convert(statement.dialect(), &from, *native, &column.types) {
            Ok((sql, physical)) => columns.push(Projection {
                name: column.name.clone(),
                sql,
                physical,
            }),
            Err(reason) => skipped.push(SkippedColumn {
                name: column.name.clone(),
                reason,
            }),
        }
    }
    if columns.is_empty() {
        return Err(ServiceError::new(
            "None of the columns can be loaded.",
            422,
            "EXTERNAL_SOURCE_INCOMPATIBLE",
        ));
    }
    Ok((columns, skipped))
}

fn field(column: &Projection) -> PhysicalField {
    let mut field = PhysicalField::new(&column.name, column.physical, true);
    if column.physical == PhysicalType::Timestamp {
        field.time_unit = Some(TimestampUnit::Us);
    }
    field
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_stop_at_the_first_row_over_a_limit() {
        let limits = LoadLimits {
            max_rows: 6_000,
            max_bytes: 40 * 1024 * 1024,
            max_time: Duration::from_secs(1),
        };
        let mut wide = Meter::new(&limits);
        assert!(wide.page_is_full(1, PAGE_BYTES).unwrap());
        assert!(!wide.page_is_full(1, 10).unwrap());
        assert!(wide.page_is_full(1, limits.max_bytes).is_err());
        let mut long = Meter::new(&limits);
        let pages = (0..limits.max_rows)
            .filter(|_| long.page_is_full(2, 0).unwrap())
            .count();
        assert_eq!(pages, 1);
        assert!(long.page_is_full(2, 0).is_err());
    }
}
