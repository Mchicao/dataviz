use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arrow_array::RecordBatch;
use arrow_array::array::{
    Array, BinaryArray, BooleanArray, Date32Array, Float32Array, Float64Array, Int8Array,
    Int16Array, Int32Array, Int64Array, LargeBinaryArray, LargeStringArray, StringArray,
    TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray,
};
use arrow_schema::{DataType, SchemaRef, TimeUnit};
use chrono::NaiveDate;
use csv::{Terminator, WriterBuilder};
use dataviz_pycompat::{casefold, float_repr};
use dataviz_service_core::{ServiceError, ServiceResult};
use hyperdb_api::{Catalog, Connection, TableName, escape_name};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::excel_tables::{HyperExport, normalized_table_name};
use crate::hyper_query::{list_hyper_tables, rename_batches, textual};
use crate::model::{PackagedDataError, write_parquet_batches};

pub use crate::hyper_query::{
    HyperLoad, HyperRows, hyper_relation_sql, load_hyper_rows, parse_hyper_bindings,
    parse_hyper_lookup_keys,
};

const LARGE_HYPER_THRESHOLD_BYTES: u64 = 128 * 1024 * 1024;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct HyperConfig {
    pub hyperd_path: PathBuf,
}

impl HyperConfig {
    pub fn new(hyperd_path: impl Into<PathBuf>) -> Self {
        Self {
            hyperd_path: hyperd_path.into(),
        }
    }
}

#[cfg(unix)]
mod server {
    use std::path::Path;
    use std::time::Duration;

    use dataviz_process_sandbox::HyperServer;
    use hyperdb_api::{Connection, CreateMode};

    #[derive(Debug)]
    pub struct Server(HyperServer);

    impl Server {
        pub fn start(hyperd: &Path, parameters: &[(&str, &str)]) -> Result<Self, String> {
            HyperServer::start(hyperd, parameters.iter().copied()).map(Self)
        }

        pub fn connect(&self, database: &Path) -> hyperdb_api::Result<Connection> {
            Connection::builder(self.0.endpoint())
                .user("tableau_internal_user")
                .database(database)
                .create_mode(CreateMode::DoNotCreate)
                .build()
        }

        pub fn shutdown(self, patience: Duration) -> Result<(), String> {
            self.0.shutdown(patience)
        }
    }
}

#[cfg(not(unix))]
mod server {
    use std::path::Path;
    use std::time::Duration;

    use hyperdb_api::{Connection, CreateMode, HyperProcess, Parameters};

    #[derive(Debug)]
    pub struct Server(HyperProcess);

    impl Server {
        pub fn start(hyperd: &Path, parameters: &[(&str, &str)]) -> Result<Self, String> {
            let mut settings = Parameters::new();
            for (name, value) in parameters {
                settings.set(*name, *value);
            }
            HyperProcess::new(Some(hyperd), Some(&settings))
                .map(Self)
                .map_err(|error| error.to_string())
        }

        pub fn connect(&self, database: &Path) -> hyperdb_api::Result<Connection> {
            Connection::new(&self.0, database, CreateMode::DoNotCreate)
        }

        pub fn shutdown(self, patience: Duration) -> Result<(), String> {
            self.0
                .shutdown_timeout(patience)
                .map_err(|error| error.to_string())
        }
    }
}

#[derive(Debug)]
pub struct HyperSession {
    server: Option<server::Server>,
    _config_dir: TempDir,
}

impl HyperSession {
    pub fn start(config: &HyperConfig) -> Result<Self, PackagedDataError> {
        let config_dir = TempDir::new().map_err(|err| {
            PackagedDataError::new(format!("Failed to create hyper config directory: {err}"))
        })?;
        let config_path = config_dir.path().join("hyperd.json");
        let config_json = serde_json::to_vec(&json!({
            "log_config": "",
            "enable_cdp_usage_data": 0
        }))
        .map_err(|err| PackagedDataError::new(format!("Failed to encode hyper config: {err}")))?;
        std::fs::write(&config_path, config_json).map_err(|err| {
            PackagedDataError::new(format!("Failed to write hyper config: {err}"))
        })?;

        let config_path = config_path.to_string_lossy();
        let parameters = [
            ("no_default_parameters", ""),
            ("init_user", "tableau_internal_user"),
            ("language", "en_US"),
            ("date_style", "MDY"),
            ("date_style_lenient", "false"),
            ("no_password", ""),
            ("skip_license", ""),
            ("default_database_version", "3"),
            ("enable_cdp_usage_data", "0"),
            ("soft_concurrent_query_thread_limit", "1"),
            ("config", &*config_path),
        ];
        let server = server::Server::start(&config.hyperd_path, &parameters).map_err(|err| {
            PackagedDataError::new(format!("Failed to start Hyper process: {err}"))
        })?;

        Ok(Self {
            server: Some(server),
            _config_dir: config_dir,
        })
    }

    pub(crate) fn connect(&self, database: &Path) -> Result<Connection, PackagedDataError> {
        self.server
            .as_ref()
            .ok_or_else(|| PackagedDataError::new("Hyper process has already been shut down"))?
            .connect(database)
            .map_err(|err| PackagedDataError::new(format!("Failed to open Hyper extract: {err}")))
    }

    pub fn shutdown(mut self) -> Result<(), PackagedDataError> {
        if let Some(server) = self.server.take() {
            server.shutdown(SHUTDOWN_TIMEOUT).map_err(|err| {
                PackagedDataError::new(format!("Failed to stop Hyper process: {err}"))
            })?;
        }
        Ok(())
    }
}

impl Drop for HyperSession {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _ = server.shutdown(SHUTDOWN_TIMEOUT);
        }
    }
}

pub fn hyper_type_to_m(hyper_type: &str) -> &'static str {
    let normalized = casefold(hyper_type);
    if normalized == "interval" {
        "type text"
    } else if normalized.contains("timestamp") {
        "type datetime"
    } else if normalized.starts_with("date") {
        "type date"
    } else if normalized.contains("bool") {
        "type logical"
    } else if [
        "small_int",
        "smallint",
        "big_int",
        "bigint",
        "integer",
        "int",
    ]
    .iter()
    .any(|token| normalized.contains(token))
    {
        "Int64.Type"
    } else if ["double", "numeric", "decimal", "real"]
        .iter()
        .any(|token| normalized.contains(token))
    {
        "type number"
    } else {
        "type text"
    }
}

pub fn generate_csv_m_expression(
    csv_path: &Path,
    column_types: Option<&BTreeMap<String, String>>,
    derived_year_columns: Option<&BTreeMap<String, String>>,
    derived_month_columns: Option<&BTreeMap<String, String>>,
) -> String {
    let resolved = csv_path
        .canonicalize()
        .unwrap_or_else(|_| csv_path.to_path_buf());
    let escaped = resolved.to_string_lossy().replace('"', "\"\"");
    let type_pairs = column_types
        .map(|types| {
            types
                .iter()
                .map(|(name, m_type)| format!("{{\"{}\", {m_type}}}", name.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let typed_step = if type_pairs.is_empty() {
        String::new()
    } else {
        format!(
            ",\n    TypedColumns = Table.TransformColumnTypes(PromotedHeaders, {{{type_pairs}}}, \"en-US\")"
        )
    };
    let mut result_step = if type_pairs.is_empty() {
        "PromotedHeaders".to_owned()
    } else {
        "TypedColumns".to_owned()
    };
    let mut derived_steps = String::new();
    if let Some(years) = derived_year_columns {
        for (index, (new_column, source_column)) in years.iter().enumerate() {
            let step_name = format!("DerivedYear{}", index + 1);
            let escaped_new = new_column.replace('"', "\"\"");
            let escaped_source = source_column.replace('"', "\"\"");
            derived_steps.push_str(&format!(
                ",\n    {step_name} = Table.AddColumn({result_step}, \"{escaped_new}\", each Date.Year([#\"{escaped_source}\"]), Int64.Type)"
            ));
            result_step = step_name;
        }
    }
    if let Some(months) = derived_month_columns {
        for (index, (new_column, source_column)) in months.iter().enumerate() {
            let step_name = format!("DerivedMonth{}", index + 1);
            let escaped_new = new_column.replace('"', "\"\"");
            let escaped_source = source_column.replace('"', "\"\"");
            derived_steps.push_str(&format!(
                ",\n    {step_name} = Table.AddColumn({result_step}, \"{escaped_new}\", each Date.StartOfMonth(Date.From([#\"{escaped_source}\"])), type date)"
            ));
            result_step = step_name;
        }
    }
    format!(
        "let\n    Source = Csv.Document(File.Contents(\"{escaped}\"), [Delimiter=\",\", Encoding=65001, QuoteStyle=QuoteStyle.Csv]),\n    PromotedHeaders = Table.PromoteHeaders(Source, [PromoteAllScalars=true]){typed_step}{derived_steps}\nin\n    {result_step}"
    )
}

pub fn export_hyper_table(
    config: &HyperConfig,
    hyper_path: &Path,
    output_csv: &Path,
    preferred_table: Option<&str>,
) -> ServiceResult<HyperExport> {
    let resolved_hyper = hyper_path
        .canonicalize()
        .map_err(|err| ServiceError::bad_request(format!("Hyper file not found: {err}")))?;
    let size = std::fs::metadata(&resolved_hyper)
        .map_err(ServiceError::internal)?
        .len();
    if let Some(parent) = output_csv.parent() {
        std::fs::create_dir_all(parent).map_err(ServiceError::internal)?;
    }
    if size < LARGE_HYPER_THRESHOLD_BYTES {
        return export_hyper_table_direct(config, &resolved_hyper, output_csv, preferred_table);
    }
    export_hyper_table_staged(config, &resolved_hyper, output_csv, preferred_table)
}

pub fn export_hyper_table_to_parquet(
    config: &HyperConfig,
    hyper_path: &Path,
    output_parquet: &Path,
    preferred_table: Option<&str>,
) -> ServiceResult<HyperExport> {
    let resolved_hyper = hyper_path
        .canonicalize()
        .map_err(|err| ServiceError::bad_request(format!("Hyper file not found: {err}")))?;
    let session = HyperSession::start(config)?;
    let (schema, batches, column_types) =
        read_selected_hyper_table(&session, &resolved_hyper, preferred_table)?;
    session.shutdown()?;
    write_parquet_batches(output_parquet, schema, &batches)?;
    Ok(HyperExport {
        path: output_parquet.to_path_buf(),
        column_types,
    })
}

fn export_hyper_table_direct(
    config: &HyperConfig,
    resolved_hyper: &Path,
    output_csv: &Path,
    preferred_table: Option<&str>,
) -> ServiceResult<HyperExport> {
    let session = HyperSession::start(config)?;
    let (schema, batches, column_types) =
        read_selected_hyper_table(&session, resolved_hyper, preferred_table)?;
    session.shutdown()?;
    write_batches_to_csv(output_csv, &schema, &batches)?;
    Ok(HyperExport {
        path: output_csv.to_path_buf(),
        column_types,
    })
}

fn export_hyper_table_staged(
    config: &HyperConfig,
    resolved_hyper: &Path,
    output_csv: &Path,
    preferred_table: Option<&str>,
) -> ServiceResult<HyperExport> {
    let output_dir = output_csv.parent().unwrap_or_else(|| Path::new("."));
    let output_name = output_csv
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ServiceError::bad_request("Invalid output CSV path"))?;
    let manifest_path = output_csv.with_extension("hyper-export.json");
    let manifest_name = manifest_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ServiceError::bad_request("Invalid manifest path"))?;
    let generation_root = output_dir.join(".hyper-export-generations");
    std::fs::create_dir_all(&generation_root).map_err(ServiceError::internal)?;
    let staging = tempfile::Builder::new()
        .prefix("generation-")
        .tempdir_in(&generation_root)
        .map_err(ServiceError::internal)?;
    let generation_id = uuid::Uuid::new_v4().simple().to_string();
    let generation = generation_root.join(&generation_id);
    let staged_output = staging.path().join(output_name);
    let staged_manifest = staging.path().join(manifest_name);

    let export =
        export_hyper_table_direct(config, resolved_hyper, &staged_output, preferred_table)?;
    let csv_sha256 = sha256_file(&staged_output)?;
    let manifest = json!({
        "column_types": export.column_types,
        "generation_id": generation_id,
        "csv_sha256": csv_sha256
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(ServiceError::internal)?;
    std::fs::write(&staged_manifest, manifest_bytes).map_err(ServiceError::internal)?;
    let staging_path = staging.keep();
    std::fs::rename(&staging_path, &generation).map_err(ServiceError::internal)?;

    let public_tmp = output_dir.join(format!(
        ".{output_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let pointer_tmp = output_dir.join(format!(
        ".{manifest_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::copy(generation.join(output_name), &public_tmp).map_err(ServiceError::internal)?;
    let rel_csv = generation
        .join(output_name)
        .strip_prefix(output_dir)
        .unwrap_or(&generation)
        .to_string_lossy()
        .into_owned();
    let pointer = json!({
        "generation_id": generation_id,
        "csv_path": rel_csv,
        "csv_sha256": csv_sha256
    });
    let pointer_bytes = serde_json::to_vec_pretty(&pointer).map_err(ServiceError::internal)?;
    std::fs::write(&pointer_tmp, pointer_bytes).map_err(ServiceError::internal)?;

    let previous = generation.join(format!(".previous.{}.bak", uuid::Uuid::new_v4().simple()));
    if output_csv.exists() {
        let _ = std::fs::hard_link(output_csv, &previous)
            .or_else(|_| std::fs::copy(output_csv, &previous).map(|_| ()));
    }
    if let Err(err) = std::fs::rename(&public_tmp, output_csv) {
        let _ = std::fs::remove_file(&public_tmp);
        let _ = std::fs::remove_file(&pointer_tmp);
        return Err(ServiceError::internal(err));
    }
    if let Err(err) = std::fs::rename(&pointer_tmp, &manifest_path) {
        if previous.exists() {
            let _ = std::fs::rename(&previous, output_csv);
        } else {
            let _ = std::fs::remove_file(output_csv);
        }
        let _ = std::fs::remove_file(&pointer_tmp);
        return Err(ServiceError::internal(err));
    }
    let _ = std::fs::remove_file(&previous);

    Ok(HyperExport {
        path: output_csv.to_path_buf(),
        column_types: export.column_types,
    })
}

fn read_selected_hyper_table(
    session: &HyperSession,
    hyper_path: &Path,
    preferred_table: Option<&str>,
) -> ServiceResult<(SchemaRef, Vec<RecordBatch>, BTreeMap<String, String>)> {
    let connection = session
        .connect(hyper_path)
        .map_err(|err| ServiceError::bad_request(err.to_string()))?;
    let tables = list_hyper_tables(&connection)?;
    if tables.is_empty() {
        return Err(ServiceError::bad_request(format!(
            "El extracto Hyper no contiene tablas: {}",
            hyper_path.display()
        )));
    }
    let preferred = normalized_table_name(preferred_table.unwrap_or(""));
    let selected = tables
        .iter()
        .min_by_key(|table| {
            let physical = normalized_table_name(table.unescaped());
            if !preferred.is_empty() && physical == preferred {
                (0u8, physical)
            } else if !preferred.is_empty() && physical.starts_with(&format!("{preferred}_")) {
                (1u8, physical)
            } else {
                (2u8, physical)
            }
        })
        .ok_or_else(|| ServiceError::bad_request("The Hyper extract contains no tables"))?;
    let selected_rank = {
        let physical = normalized_table_name(selected.unescaped());
        if !preferred.is_empty() && physical == preferred {
            0u8
        } else if !preferred.is_empty() && physical.starts_with(&format!("{preferred}_")) {
            1u8
        } else {
            2u8
        }
    };
    if tables.len() > 1 && selected_rank == 2 {
        let available = tables
            .iter()
            .map(TableName::unescaped)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ServiceError::bad_request(format!(
            "No se pudo asociar la tabla '{}' con Hyper. Disponibles: {available}",
            preferred_table.unwrap_or("")
        )));
    }
    let catalog = Catalog::new(&connection);
    let definition = catalog
        .get_table_definition(selected.clone())
        .map_err(|err| {
            ServiceError::bad_request(format!("Failed to inspect Hyper table: {err}"))
        })?;
    let column_types: BTreeMap<String, String> = definition
        .columns
        .iter()
        .map(|col| {
            (
                col.name.clone(),
                hyper_type_to_m(&col.type_name()).to_owned(),
            )
        })
        .collect();
    let headers: Vec<String> = definition
        .columns
        .iter()
        .map(|col| col.name.clone())
        .collect();
    let (sources, stored): (Vec<String>, Vec<_>) = definition
        .columns
        .iter()
        .map(|column| {
            let source = escape_name(&column.name).map_err(|err| {
                ServiceError::bad_request(format!("Failed to inspect Hyper table: {err}"))
            })?;
            Ok(textual(source, column))
        })
        .collect::<ServiceResult<Vec<_>>>()?
        .into_iter()
        .unzip();
    let sql = format!("SELECT {} FROM {selected}", sources.join(", "));
    let raw_batches = connection
        .execute_query_to_batches(&sql)
        .map_err(|err| ServiceError::bad_request(format!("Failed to query Hyper table: {err}")))?;
    let (schema, batches) = rename_batches(raw_batches, &headers, &stored)?;
    Ok((schema, batches, column_types))
}

fn write_batches_to_csv(
    output_csv: &Path,
    schema: &SchemaRef,
    batches: &[RecordBatch],
) -> ServiceResult<()> {
    let file = File::create(output_csv).map_err(ServiceError::internal)?;
    let mut writer = WriterBuilder::new()
        .terminator(Terminator::Any(b'\n'))
        .from_writer(BufWriter::new(file));
    let headers: Vec<String> = schema.fields().iter().map(|f| f.name().clone()).collect();
    writer
        .write_record(&headers)
        .map_err(ServiceError::internal)?;
    let mut record = Vec::with_capacity(headers.len());
    for batch in batches {
        for row_idx in 0..batch.num_rows() {
            record.clear();
            for col_idx in 0..batch.num_columns() {
                record.push(arrow_cell_to_csv(batch.column(col_idx), row_idx));
            }
            writer
                .write_record(&record)
                .map_err(ServiceError::internal)?;
        }
    }
    writer.flush().map_err(ServiceError::internal)?;
    Ok(())
}

fn arrow_cell_to_csv(array: &Arc<dyn Array>, row_idx: usize) -> String {
    if array.is_null(row_idx) {
        return String::new();
    }
    match array.data_type() {
        DataType::Boolean => array
            .as_any()
            .downcast_ref::<BooleanArray>()
            .map_or_else(String::new, |a| {
                if a.value(row_idx) { "True" } else { "False" }.to_owned()
            }),
        DataType::Int8 => array
            .as_any()
            .downcast_ref::<Int8Array>()
            .map_or_else(String::new, |a| a.value(row_idx).to_string()),
        DataType::Int16 => array
            .as_any()
            .downcast_ref::<Int16Array>()
            .map_or_else(String::new, |a| a.value(row_idx).to_string()),
        DataType::Int32 => array
            .as_any()
            .downcast_ref::<Int32Array>()
            .map_or_else(String::new, |a| a.value(row_idx).to_string()),
        DataType::Int64 => array
            .as_any()
            .downcast_ref::<Int64Array>()
            .map_or_else(String::new, |a| a.value(row_idx).to_string()),
        DataType::Float32 => array
            .as_any()
            .downcast_ref::<Float32Array>()
            .map_or_else(String::new, |a| float_repr(f64::from(a.value(row_idx)))),
        DataType::Float64 => array
            .as_any()
            .downcast_ref::<Float64Array>()
            .map_or_else(String::new, |a| float_repr(a.value(row_idx))),
        DataType::Utf8 => array
            .as_any()
            .downcast_ref::<StringArray>()
            .map_or_else(String::new, |a| a.value(row_idx).to_owned()),
        DataType::LargeUtf8 => array
            .as_any()
            .downcast_ref::<LargeStringArray>()
            .map_or_else(String::new, |a| a.value(row_idx).to_owned()),
        DataType::Binary => array
            .as_any()
            .downcast_ref::<BinaryArray>()
            .map_or_else(String::new, |a| hex::encode(a.value(row_idx))),
        DataType::LargeBinary => array
            .as_any()
            .downcast_ref::<LargeBinaryArray>()
            .map_or_else(String::new, |a| hex::encode(a.value(row_idx))),
        DataType::Date32 => array
            .as_any()
            .downcast_ref::<Date32Array>()
            .and_then(|a| {
                NaiveDate::from_ymd_opt(1970, 1, 1).and_then(|epoch| {
                    epoch.checked_add_signed(chrono::Duration::days(i64::from(a.value(row_idx))))
                })
            })
            .map_or_else(String::new, |d| d.format("%Y-%m-%d").to_string()),
        DataType::Timestamp(TimeUnit::Second, _) => array
            .as_any()
            .downcast_ref::<TimestampSecondArray>()
            .and_then(|a| chrono::DateTime::from_timestamp(a.value(row_idx), 0))
            .map_or_else(String::new, |dt| {
                dt.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string()
            }),
        DataType::Timestamp(TimeUnit::Millisecond, _) => array
            .as_any()
            .downcast_ref::<TimestampMillisecondArray>()
            .and_then(|a| chrono::DateTime::from_timestamp_millis(a.value(row_idx)))
            .map_or_else(String::new, |dt| {
                dt.naive_utc().format("%Y-%m-%d %H:%M:%S%.f").to_string()
            }),
        DataType::Timestamp(TimeUnit::Microsecond, _) => array
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .and_then(|a| chrono::DateTime::from_timestamp_micros(a.value(row_idx)))
            .map_or_else(String::new, |dt| {
                dt.naive_utc().format("%Y-%m-%d %H:%M:%S%.f").to_string()
            }),
        DataType::Timestamp(TimeUnit::Nanosecond, _) => array
            .as_any()
            .downcast_ref::<TimestampNanosecondArray>()
            .map_or_else(String::new, |a| {
                chrono::DateTime::from_timestamp_nanos(a.value(row_idx))
                    .naive_utc()
                    .format("%Y-%m-%d %H:%M:%S%.f")
                    .to_string()
            }),
        _ => String::new(),
    }
}

fn sha256_file(path: &Path) -> ServiceResult<String> {
    let mut file = File::open(path).map_err(ServiceError::internal)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(ServiceError::internal)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}
