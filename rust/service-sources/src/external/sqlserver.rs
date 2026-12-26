use std::sync::Arc;
use std::time::Duration;

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, Int64Builder, StringBuilder,
    TimestampMicrosecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::Schema;
use chrono::{NaiveDate, NaiveDateTime};
use dataviz_service_core::external_source::ExternalSource;
use dataviz_service_core::{ServiceError, ServiceResult};
use futures_util::TryStreamExt;
use tiberius::error::Error;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Row};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::sql::{NativeType, Statement};
use super::{
    Endpoint, LoadLimits, LoadedTable, Login, Meter, SkippedColumn, changed, field, forbidden,
    login_failed, projections, rejected_query, too_slow, unreachable_source,
};
use crate::types::{
    CancelGuard, PhysicalField, PhysicalType, TypedTable, arrow_schema, budget_error,
    source_read_error,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DESCRIBE: &str = "EXEC sys.sp_describe_first_result_set @tsql = @P1";

type Session = Client<Compat<TcpStream>>;

fn failure(error: &Error) -> ServiceError {
    let Error::Server(token) = error else {
        return source_read_error("The connection with the database was lost.");
    };
    match token.code() {
        18452 | 18456 | 18486 | 18487 | 18488 => login_failed(),
        229 | 230 | 916 => forbidden(),
        207 | 208 | 911 | 4060 => changed(),
        1222 => too_slow(),
        _ => rejected_query(),
    }
}

async fn connect(
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
) -> ServiceResult<Session> {
    let mut config = Config::new();
    config.host(&source.server.host);
    config.port(source.server.port);
    config.database(&source.server.database);
    config.application_name("dataviz");
    config.authentication(AuthMethod::sql_server(login.username, login.password));
    config.encryption(EncryptionLevel::Required);
    if !endpoint.encrypted {
        config.trust_cert();
    }
    let address = (endpoint.address, source.server.port);
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let stream = TcpStream::connect(address)
            .await
            .map_err(|_| unreachable_source())?;
        stream.set_nodelay(true).map_err(|_| unreachable_source())?;
        Client::connect(config, stream.compat_write())
            .await
            .map_err(|error| match error {
                Error::Server(_) => failure(&error),
                _ => unreachable_source(),
            })
    })
    .await
    .map_err(|_| unreachable_source())?
}

fn native_type(name: &str, scale: u8) -> NativeType {
    let name = name.split('(').next().unwrap_or_default().trim();
    match name {
        "tinyint" | "smallint" | "int" | "bigint" => NativeType::Integer,
        "bit" => NativeType::Boolean,
        "decimal" | "numeric" => NativeType::Numeric {
            scale: Some(u16::from(scale)),
        },
        "money" | "smallmoney" => NativeType::Numeric { scale: Some(4) },
        "float" | "real" => NativeType::Float,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" => NativeType::Text,
        "uniqueidentifier" | "xml" => NativeType::Named,
        "date" => NativeType::Date,
        "datetime" | "smalldatetime" | "datetime2" => NativeType::Timestamp,
        "datetimeoffset" => NativeType::ZonedTimestamp,
        _ => NativeType::Unsupported,
    }
}

async fn describe(client: &mut Session, probe: &str) -> ServiceResult<Vec<NativeType>> {
    let rows = client
        .query(DESCRIBE, &[&probe])
        .await
        .map_err(|error| failure(&error))?
        .into_first_result()
        .await
        .map_err(|error| failure(&error))?;
    rows.iter()
        .filter(|row| !matches!(row.try_get::<bool, _>("is_hidden"), Ok(Some(true))))
        .map(|row| {
            let name = row
                .try_get::<&str, _>("system_type_name")
                .map_err(|error| failure(&error))?
                .unwrap_or_default();
            let scale = row
                .try_get::<u8, _>("scale")
                .map_err(|error| failure(&error))?
                .unwrap_or_default();
            Ok(native_type(name, scale))
        })
        .collect()
}

async fn within<T>(
    deadline: Instant,
    work: impl Future<Output = ServiceResult<T>>,
) -> ServiceResult<T> {
    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| too_slow())?
}

pub(super) async fn check(
    source: &ExternalSource,
    endpoint: &Endpoint,
    login: &Login<'_>,
    limits: &LoadLimits,
) -> ServiceResult<Vec<SkippedColumn>> {
    let deadline = Instant::now() + limits.max_time;
    let mut client = connect(source, endpoint, login).await?;
    let statement = Statement::new(source);
    let found = within(deadline, describe(&mut client, &statement.probe()?)).await?;
    let (columns, skipped) = projections(source, &statement, &found)?;
    let select = statement.select(&columns, 1)?;
    within(deadline, async {
        client
            .simple_query(select)
            .await
            .map_err(|error| failure(&error))?
            .into_first_result()
            .await
            .map_err(|error| failure(&error))
    })
    .await?;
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
    let statement = Statement::new(source);
    let found = within(deadline, describe(&mut client, &statement.probe()?)).await?;
    let (columns, skipped) = projections(source, &statement, &found)?;
    let schema: Vec<_> = columns.iter().map(field).collect();
    let arrow = Arc::new(arrow_schema(&schema)?);
    let select = statement.select(&columns, limits.max_rows.saturating_add(1))?;
    let mut stream = within(deadline, async {
        Ok(client
            .simple_query(select)
            .await
            .map_err(|error| failure(&error))?
            .into_row_stream())
    })
    .await?;
    let mut batches = Vec::new();
    let mut page = Vec::new();
    let mut meter = Meter::new(limits);
    loop {
        let row = within(deadline, async {
            stream.try_next().await.map_err(|error| failure(&error))
        })
        .await?;
        let finished = row.is_none();
        if let Some(row) = row {
            let full = meter.page_is_full(columns.len(), text_bytes(&row))?;
            page.push(row);
            if !full {
                continue;
            }
        }
        if cancel.is_cancelled().await {
            return Err(budget_error("The load was cancelled."));
        }
        if !page.is_empty() {
            batches.push(batch(&page, &schema, &arrow)?);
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

fn text_bytes(row: &Row) -> usize {
    row.cells()
        .map(|(_, value)| match value {
            ColumnData::String(Some(text)) => text.len(),
            _ => 0,
        })
        .sum()
}

fn batch(
    rows: &[Row],
    schema: &[PhysicalField],
    arrow: &Arc<Schema>,
) -> ServiceResult<RecordBatch> {
    let arrays = schema
        .iter()
        .enumerate()
        .map(|(index, field)| column(rows, index, field.physical_type))
        .collect::<ServiceResult<Vec<_>>>()?;
    RecordBatch::try_new(Arc::clone(arrow), arrays).map_err(ServiceError::internal)
}

fn values<'a, T: tiberius::FromSql<'a>>(
    rows: &'a [Row],
    index: usize,
) -> impl Iterator<Item = ServiceResult<Option<T>>> {
    rows.iter().map(move |row| {
        row.try_get::<T, _>(index)
            .map_err(|_| source_read_error("The database returned an unexpected value."))
    })
}

fn column(rows: &[Row], index: usize, physical: PhysicalType) -> ServiceResult<ArrayRef> {
    Ok(match physical {
        PhysicalType::String => {
            let mut builder = StringBuilder::with_capacity(rows.len(), rows.len() * 8);
            for value in values::<&str>(rows, index) {
                builder.append_option(value?);
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Int64 => {
            let mut builder = Int64Builder::with_capacity(rows.len());
            for value in values::<i64>(rows, index) {
                builder.append_option(value?);
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Float64 => {
            let mut builder = Float64Builder::with_capacity(rows.len());
            for value in values::<f64>(rows, index) {
                builder.append_option(value?);
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Boolean => {
            let mut builder = BooleanBuilder::with_capacity(rows.len());
            for value in values::<bool>(rows, index) {
                builder.append_option(value?);
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Date => {
            let mut builder = Date32Builder::with_capacity(rows.len());
            for value in values::<NaiveDate>(rows, index) {
                builder.append_option(
                    value?.map(|date| (date - NaiveDate::default()).num_days() as i32),
                );
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Timestamp => {
            let mut builder = TimestampMicrosecondBuilder::with_capacity(rows.len());
            for value in values::<NaiveDateTime>(rows, index) {
                builder.append_option(value?.map(|moment| moment.and_utc().timestamp_micros()));
            }
            Arc::new(builder.finish())
        }
        PhysicalType::Decimal => {
            return Err(source_read_error(
                "The database returned an unexpected value.",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiberius::{ColumnData, ColumnType};

    #[test]
    fn described_types_become_known_types() {
        for (name, scale, expected) in [
            ("int", 0, NativeType::Integer),
            ("decimal(18,4)", 4, NativeType::Numeric { scale: Some(4) }),
            ("money", 4, NativeType::Numeric { scale: Some(4) }),
            ("nvarchar(max)", 0, NativeType::Text),
            ("uniqueidentifier", 0, NativeType::Named),
            ("datetime2(7)", 7, NativeType::Timestamp),
            ("datetimeoffset(7)", 7, NativeType::ZonedTimestamp),
            ("time(7)", 7, NativeType::Unsupported),
            ("varbinary(max)", 0, NativeType::Unsupported),
            ("", 0, NativeType::Unsupported),
        ] {
            assert_eq!(native_type(name, scale), expected, "{name}");
        }
    }

    #[test]
    fn rows_become_typed_columns_and_keep_nulls() {
        let row = |id: Option<i64>, name: Option<&'static str>| {
            Row::builder()
                .column("c0", ColumnType::Int8, ColumnData::I64(id))
                .column(
                    "c1",
                    ColumnType::NVarchar,
                    ColumnData::String(name.map(Into::into)),
                )
                .build()
        };
        let rows = [row(Some(7), Some("ñ")), row(None, None)];
        let schema = [
            PhysicalField::new("Id", PhysicalType::Int64, true),
            PhysicalField::new("Name", PhysicalType::String, true),
        ];
        let arrow = Arc::new(arrow_schema(&schema).unwrap());
        let batch = batch(&rows, &schema, &arrow).unwrap();
        assert_eq!(batch.num_rows(), 2);
        assert!(
            batch
                .columns()
                .iter()
                .all(|column| column.null_count() == 1)
        );
        assert!(column(&rows, 1, PhysicalType::Int64).is_err());
    }
}
