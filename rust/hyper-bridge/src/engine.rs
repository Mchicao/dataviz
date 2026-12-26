use std::fmt::Display;
use std::fs::File;
use std::path::Path;
use std::time::Duration;

use arrow_array::RecordBatch;
use arrow_schema::SchemaRef;
#[cfg(unix)]
use dataviz_process_sandbox::HyperServer as Server;
#[cfg(not(unix))]
use hyperdb_api::HyperProcess as Server;
use hyperdb_api::{Catalog, Connection, CreateMode, TableName};
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};

use crate::codec::{Encoder, stored_batch, stored_schema};
use crate::registry::Registry;

static PROCESSES: Registry<Server> = Registry::new();
static CONNECTIONS: Registry<Connection> = Registry::new();
static CURSORS: Registry<Cursor> = Registry::new();

type Reply = Result<Vec<u8>, String>;

enum Cursor {
    Batches(std::vec::IntoIter<RecordBatch>),
    Spill {
        reader: Box<ParquetRecordBatchReader>,
        schema: SchemaRef,
    },
}

fn failed(err: impl Display) -> String {
    err.to_string()
}

fn closed(kind: &str) -> String {
    format!("invalid operation: the Hyper {kind} is not open")
}

fn on_connection<R>(
    connection: u64,
    action: impl FnOnce(&Connection) -> Result<R, String>,
) -> Result<R, String> {
    CONNECTIONS
        .with(connection, |open| action(open))
        .unwrap_or_else(|| Err(closed("connection")))
}

#[cfg(unix)]
fn launch(hyperd: &Path, parameters: &[(String, String)]) -> Result<Server, String> {
    let settings = parameters
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    crate::signals::with_stops_unblocked(|| Server::start(hyperd, settings))?
}

#[cfg(unix)]
fn open(server: &Server, database: &Path) -> Result<Connection, String> {
    Connection::builder(server.endpoint())
        .user("tableau_internal_user")
        .database(database)
        .create_mode(CreateMode::DoNotCreate)
        .build()
        .map_err(failed)
}

#[cfg(unix)]
fn end(server: Server, timeout: Duration) -> Result<(), String> {
    server.shutdown(timeout)
}

#[cfg(not(unix))]
fn launch(hyperd: &Path, parameters: &[(String, String)]) -> Result<Server, String> {
    let mut settings = hyperdb_api::Parameters::new();
    for (name, value) in parameters {
        settings.set(name.as_str(), value.as_str());
    }
    Server::new(Some(hyperd), Some(&settings)).map_err(failed)
}

#[cfg(not(unix))]
fn open(server: &Server, database: &Path) -> Result<Connection, String> {
    Connection::new(server, database, CreateMode::DoNotCreate).map_err(failed)
}

#[cfg(not(unix))]
fn end(server: Server, timeout: Duration) -> Result<(), String> {
    server.shutdown_timeout(timeout).map_err(failed)
}

pub fn start(hyperd_path: &str, parameters: &[(String, String)]) -> Reply {
    let process = launch(Path::new(hyperd_path), parameters)?;
    let mut out = Encoder::default();
    out.word(PROCESSES.insert(process));
    Ok(out.finish())
}

pub fn stop(process: u64, timeout: Duration) -> Reply {
    let running = PROCESSES.remove(process).ok_or_else(|| closed("process"))?;
    end(running, timeout)?;
    Ok(Vec::new())
}

pub fn connect(process: u64, path: &str) -> Reply {
    let connection = PROCESSES
        .with(process, |running| open(running, Path::new(path)))
        .unwrap_or_else(|| Err(closed("process")))?;
    let mut out = Encoder::default();
    out.word(CONNECTIONS.insert(connection));
    Ok(out.finish())
}

pub fn disconnect(connection: u64) {
    drop(CONNECTIONS.remove(connection));
}

pub fn schema_names(connection: u64) -> Reply {
    on_connection(connection, |open| {
        let names = Catalog::new(open)
            .get_schema_names(None::<&str>)
            .map_err(failed)?;
        let mut out = Encoder::default();
        out.texts(&names)?;
        Ok(out.finish())
    })
}

pub fn table_names(connection: u64, schema: &str) -> Reply {
    on_connection(connection, |open| {
        let names = Catalog::new(open).get_table_names(schema).map_err(failed)?;
        let mut out = Encoder::default();
        out.texts(&names)?;
        Ok(out.finish())
    })
}

pub fn columns(connection: u64, schema: &str, table: &str) -> Reply {
    on_connection(connection, |open| {
        let name = TableName::try_new(table)
            .and_then(|name| name.with_schema(schema))
            .map_err(failed)?;
        let definition = Catalog::new(open)
            .get_table_definition(name)
            .map_err(failed)?;
        let mut out = Encoder::default();
        out.size(definition.columns().len())?;
        for column in definition.columns() {
            out.text(&column.name)?;
            out.text(&column.type_name())?;
            out.flag(column.nullable);
        }
        Ok(out.finish())
    })
}

pub fn count(connection: u64, sql: &str) -> Reply {
    on_connection(connection, |open| {
        let found = open.execute_scalar_query::<i64>(sql).map_err(failed)?;
        let mut out = Encoder::default();
        out.flag(found.is_some());
        out.signed(found.unwrap_or(0));
        Ok(out.finish())
    })
}

pub fn execute(connection: u64, sql: &str) -> Reply {
    on_connection(connection, |open| {
        open.execute_command(sql).map_err(failed)?;
        Ok(Vec::new())
    })
}

pub fn query(connection: u64, sql: &str) -> Reply {
    let raw = on_connection(connection, |open| {
        open.execute_query_to_batches(sql).map_err(failed)
    })?;
    let mut shape = Encoder::default();
    let mut batches = Vec::with_capacity(raw.len());
    if let Some(first) = raw.first() {
        let schema = stored_schema(&first.schema());
        shape.schema(&schema)?;
        for batch in raw {
            batches.push(stored_batch(&schema, &batch)?);
        }
    } else {
        shape.size(0)?;
    }
    let mut out = Encoder::default();
    out.size(batches.len())?;
    let mut reply = out.finish();
    reply.extend(shape.finish());
    let cursor = CURSORS.insert(Cursor::Batches(batches.into_iter()));
    Ok(with_handle(cursor, reply))
}

pub fn open_spill(path: &str, batch_rows: usize) -> Reply {
    let file = File::open(path).map_err(failed)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(failed)?;
    let rows = u64::try_from(builder.metadata().file_metadata().num_rows()).map_err(failed)?;
    let schema = stored_schema(builder.schema());
    let mut out = Encoder::default();
    out.word(rows);
    out.schema(&schema)?;
    let reader = Box::new(
        builder
            .with_batch_size(batch_rows)
            .build()
            .map_err(failed)?,
    );
    let cursor = CURSORS.insert(Cursor::Spill { reader, schema });
    Ok(with_handle(cursor, out.finish()))
}

fn with_handle(handle: u64, rest: Vec<u8>) -> Vec<u8> {
    let mut out = Encoder::default();
    out.word(handle);
    let mut reply = out.finish();
    reply.extend(rest);
    reply
}

pub fn next_batch(cursor: u64) -> Reply {
    CURSORS
        .with(cursor, |open| {
            let found = match open {
                Cursor::Batches(batches) => batches.next(),
                Cursor::Spill { reader, schema } => reader
                    .next()
                    .transpose()
                    .map_err(failed)?
                    .map(|batch| stored_batch(schema, &batch))
                    .transpose()?,
            };
            let mut out = Encoder::default();
            out.flag(found.is_some());
            if let Some(batch) = found {
                out.batch(&batch)?;
            }
            Ok(out.finish())
        })
        .unwrap_or_else(|| Err(closed("result")))
}

pub fn close_cursor(cursor: u64) {
    drop(CURSORS.remove(cursor));
}
