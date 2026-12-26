use std::sync::Arc;
use std::time::Duration;

use arrow_array::RecordBatch;
use dataviz_service_core::external_source::ExternalSource;
use dataviz_service_core::{ServiceError, ServiceResult};
use futures_util::TryStreamExt;
use tokio::time::Instant;
use tokio_postgres::config::SslMode;
use tokio_postgres::types::{Kind, ToSql, Type};
use tokio_postgres::{Client, Column, Config, IsolationLevel, NoTls, Transaction};

use super::sql::{NativeType, Statement};
use super::{
    Endpoint, LoadLimits, LoadedTable, Login, Meter, SkippedColumn, changed, field, forbidden,
    login_failed, projections, rejected_query, too_slow, unreachable_source,
};
use crate::postgres::VerifiedTlsPostgresFactory;
use crate::postgres::extract::pg_column_to_arrow;
use crate::types::{CancelGuard, TypedTable, arrow_schema, budget_error, source_read_error};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn failure(error: &tokio_postgres::Error) -> ServiceError {
    let Some(code) = error.as_db_error().map(|error| error.code().code()) else {
        return source_read_error("The connection with the database was lost.");
    };
    match code {
        "57014" => too_slow(),
        "28P01" | "28000" => login_failed(),
        "42501" => forbidden(),
        "42P01" | "42703" | "3F000" | "3D000" => changed(),
        _ => rejected_query(),
    }
}

async fn connect(
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
) -> ServiceResult<Client> {
    let mut config = Config::new();
    config
        .host(&source.server.host)
        .hostaddr(endpoint.address)
        .port(source.server.port)
        .dbname(&source.server.database)
        .user(login.username)
        .password(login.password)
        .application_name("dataviz")
        .connect_timeout(CONNECT_TIMEOUT)
        .ssl_mode(if endpoint.encrypted {
            SslMode::Require
        } else {
            SslMode::Disable
        });
    let rejected = |error: tokio_postgres::Error| match error.as_db_error() {
        Some(_) => failure(&error),
        None => unreachable_source(),
    };
    let patience = CONNECT_TIMEOUT * 2;
    if endpoint.encrypted {
        let tls = VerifiedTlsPostgresFactory::new()?.connector();
        let (client, connection) = tokio::time::timeout(patience, config.connect(tls))
            .await
            .map_err(|_| unreachable_source())?
            .map_err(rejected)?;
        tokio::spawn(connection);
        Ok(client)
    } else {
        let (client, connection) = tokio::time::timeout(patience, config.connect(NoTls))
            .await
            .map_err(|_| unreachable_source())?
            .map_err(rejected)?;
        tokio::spawn(connection);
        Ok(client)
    }
}

fn native_type(kind: &Type, modifier: i32) -> NativeType {
    match kind.kind() {
        Kind::Domain(base) => return native_type(base, modifier),
        Kind::Enum(_) => return NativeType::Named,
        _ => {}
    }
    match *kind {
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => NativeType::Text,
        Type::UUID | Type::JSON | Type::JSONB => NativeType::Named,
        Type::INT2 | Type::INT4 | Type::INT8 => NativeType::Integer,
        Type::NUMERIC => NativeType::Numeric {
            scale: (modifier >= 4)
                .then_some((modifier - 4) & 0x7ff)
                .filter(|scale| *scale < 1_024)
                .and_then(|scale| u16::try_from(scale).ok()),
        },
        Type::FLOAT4 | Type::FLOAT8 => NativeType::Float,
        Type::BOOL => NativeType::Boolean,
        Type::DATE => NativeType::Date,
        Type::TIMESTAMP => NativeType::Timestamp,
        Type::TIMESTAMPTZ => NativeType::ZonedTimestamp,
        _ => NativeType::Unsupported,
    }
}

fn native_types(columns: &[Column]) -> Vec<NativeType> {
    columns
        .iter()
        .map(|column| native_type(column.type_(), column.type_modifier()))
        .collect()
}

async fn begin<'a>(client: &'a mut Client, limits: &LoadLimits) -> ServiceResult<Transaction<'a>> {
    let transaction = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(|error| failure(&error))?;
    transaction
        .batch_execute(&format!(
            "SET LOCAL statement_timeout = {}",
            limits.max_time.as_millis()
        ))
        .await
        .map_err(|error| failure(&error))?;
    Ok(transaction)
}

pub(super) async fn check(
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
    limits: &LoadLimits,
) -> ServiceResult<Vec<SkippedColumn>> {
    let mut client = connect(source, endpoint, login).await?;
    let transaction = begin(&mut client, limits).await?;
    let statement = Statement::new(source);
    let probe = transaction
        .prepare(&statement.probe()?)
        .await
        .map_err(|error| failure(&error))?;
    let (columns, skipped) = projections(source, &statement, &native_types(probe.columns()))?;
    transaction
        .query(&statement.select(&columns, 1)?, &[])
        .await
        .map_err(|error| failure(&error))?;
    Ok(skipped)
}

pub(super) async fn load(
    entity: &str,
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
    limits: &LoadLimits,
    cancel: &dyn CancelGuard,
) -> ServiceResult<LoadedTable> {
    let deadline = Instant::now() + limits.max_time;
    let mut client = connect(source, endpoint, login).await?;
    let transaction = begin(&mut client, limits).await?;
    let statement = Statement::new(source);
    let probe = transaction
        .prepare(&statement.probe()?)
        .await
        .map_err(|error| failure(&error))?;
    let (columns, skipped) = projections(source, &statement, &native_types(probe.columns()))?;
    let schema: Vec<_> = columns.iter().map(field).collect();
    let arrow = Arc::new(arrow_schema(&schema)?);
    let select = statement.select(&columns, limits.max_rows.saturating_add(1))?;
    let no_parameters: [&(dyn ToSql + Sync); 0] = [];
    let stream = tokio::time::timeout_at(
        deadline,
        transaction.query_raw(select.as_str(), no_parameters),
    )
    .await
    .map_err(|_| too_slow())?
    .map_err(|error| failure(&error))?;
    let mut stream = std::pin::pin!(stream);
    let mut batches = Vec::new();
    let mut page = Vec::new();
    let mut meter = Meter::new(limits);
    loop {
        let row = tokio::time::timeout_at(deadline, stream.try_next())
            .await
            .map_err(|_| too_slow())?
            .map_err(|error| failure(&error))?;
        let finished = row.is_none();
        if let Some(row) = row {
            let full = meter.page_is_full(columns.len(), row.raw_size_bytes())?;
            page.push(row);
            if !full {
                continue;
            }
        }
        if cancel.is_cancelled().await {
            return Err(budget_error("The load was cancelled."));
        }
        if !page.is_empty() {
            let arrays = schema
                .iter()
                .enumerate()
                .map(|(index, field)| pg_column_to_arrow(&page, index, field))
                .collect::<ServiceResult<Vec<_>>>()?;
            batches.push(
                RecordBatch::try_new(Arc::clone(&arrow), arrays).map_err(ServiceError::internal)?,
            );
            page.clear();
        }
        if finished {
            break;
        }
    }
    Ok(LoadedTable {
        table: TypedTable::from_batches(entity, schema, batches)?,
        skipped,
    })
}
