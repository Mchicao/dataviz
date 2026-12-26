use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arrow_array::{ArrayRef, RecordBatch};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::abf::AbfDataModel;
use crate::archive::open_bounded_archive;
use crate::error::{
    DecodeBudget, HydrationLimits, PROTOCOL, PbixModelError, PbixResult, ROW_GROUP_BYTES,
    ROW_GROUP_ROWS, WORKER_CHUNK_ROWS,
};
use crate::metadata::{MetadataLimits, TempSqliteDb, extract_metadata};
use crate::schema::{prepare_scaled_offsets, query_column_schema, verify_measures};
use crate::security::sanitize_model;
use crate::types::{
    DatasetColumn, MaterializedDataset, PbixModelHydration, PbixModelMetadata, PbixModelOutput,
    SourceStatus, pbix_to_physical_type,
};
use crate::values::{build_arrow_schema, materialize_column_slice};
use crate::vertipaq::{ColumnDecoder, ColumnSchemaEntry};

const PARALLEL_ROWS: usize = 50_000;
const MAX_COLUMN_THREADS: usize = 8;
const MAX_DATA_MODEL_BYTES: u64 = 256 * 1024 * 1024;

pub fn decoder_versions() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert(
        "dataviz-service-pbix".to_owned(),
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    map.insert("ripbi-xpress9".to_owned(), "0.18.2".to_owned());
    map.insert("rusqlite".to_owned(), "0.43.0".to_owned());
    map.insert("zip".to_owned(), "9.8.2".to_owned());
    map
}

pub fn decoder_sha256() -> String {
    let mut hasher = Sha256::new();
    hasher.update(PROTOCOL.as_bytes());
    hasher.update(b":");
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hex::encode(hasher.finalize())
}

fn hash_file_sha256(path: &Path) -> PbixResult<(String, usize)> {
    let mut file = File::open(path).map_err(|_| PbixModelError::failed("IOError"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0usize;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| PbixModelError::failed("IOError"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total
            .checked_add(n)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn read_datamodel_member(path: &Path, budget: &DecodeBudget) -> PbixResult<Vec<u8>> {
    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let mut archive = open_bounded_archive(&mut file, "PBIX", 20_000, MAX_DATA_MODEL_BYTES)?;
    let mut dm_index: Option<usize> = None;
    let mut dm_count = 0usize;
    for i in 0..archive.len() {
        let entry = archive
            .by_index_raw(i)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        let name = entry
            .name()
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        if name == "DataModel" {
            if entry.encrypted()
                || entry.size() == 0
                || !matches!(
                    entry.compression(),
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                )
            {
                return Err(PbixModelError::invalid("missing_data_model"));
            }
            dm_count += 1;
            dm_index = Some(i);
        }
    }
    if dm_count != 1 {
        return Err(PbixModelError::invalid("missing_data_model"));
    }
    let idx = dm_index.ok_or_else(|| PbixModelError::invalid("missing_data_model"))?;
    let mut member = archive
        .by_index(idx)
        .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
    let expected_size =
        usize::try_from(member.size()).map_err(|_| PbixModelError::budget("MemoryError"))?;
    let _res = budget.reserve_memory(expected_size)?;
    let mut out = Vec::with_capacity(expected_size);
    let mut buf = [0u8; 64 * 1024];
    loop {
        budget.check_deadline()?;
        let n = member
            .read(&mut buf)
            .map_err(|_| PbixModelError::invalid("BadZipFile"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > budget.memory_cap() {
            return Err(PbixModelError::budget("MemoryError"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn for_each_column<T: Send>(
    columns: usize,
    rows: usize,
    work: impl Fn(usize) -> PbixResult<T> + Sync,
) -> PbixResult<Vec<T>> {
    let threads = if rows < PARALLEL_ROWS {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_COLUMN_THREADS)
            .min(columns)
    };
    if threads <= 1 {
        return (0..columns).map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let mut done = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut results = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= columns {
                            return Ok(results);
                        }
                        results.push((index, work(index)?));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .map_err(|_| PbixModelError::failed("protocol"))?
            })
            .collect::<PbixResult<Vec<_>>>()
    })?
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    done.sort_unstable_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, result)| result).collect())
}

pub fn decode_pbix_model_sync(
    path: &Path,
    limits: &HydrationLimits,
    staging_dir: Option<&Path>,
) -> PbixResult<PbixModelOutput> {
    let budget = DecodeBudget::new(limits)?;
    if !path.is_file()
        || !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pbix"))
    {
        return Err(PbixModelError::invalid("invalid_path"));
    }

    let dm_bytes = read_datamodel_member(path, &budget)?;
    let abf = AbfDataModel::from_reader(std::io::Cursor::new(dm_bytes), &budget)?;
    decode_data_model(&abf, limits, staging_dir, &budget)
}

pub fn decode_model_cache_sync(
    path: &Path,
    limits: &HydrationLimits,
    staging_dir: Option<&Path>,
) -> PbixResult<PbixModelOutput> {
    let budget = DecodeBudget::new(limits)?;
    let file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let info = file
        .metadata()
        .ok()
        .filter(std::fs::Metadata::is_file)
        .ok_or_else(|| PbixModelError::invalid("invalid_path"))?;
    if info.len() > MAX_DATA_MODEL_BYTES {
        return Err(PbixModelError::budget("output_limit"));
    }
    let abf = AbfDataModel::from_reader(BufReader::new(file), &budget)?;
    decode_data_model(&abf, limits, staging_dir, &budget)
}

fn decode_data_model(
    abf: &AbfDataModel,
    limits: &HydrationLimits,
    staging_dir: Option<&Path>,
    budget: &DecodeBudget,
) -> PbixResult<PbixModelOutput> {
    let sqlite_bytes = abf.get_slice("metadata.sqlitedb", budget)?;
    let db = TempSqliteDb::open_from_bytes(&sqlite_bytes)?;
    drop(sqlite_bytes);

    let extracted = extract_metadata(
        db.conn(),
        &MetadataLimits {
            max_tables: limits.max_decoder_calls,
            max_rows: limits.max_rows,
            max_cells: limits.max_cells,
        },
    )?;
    let (model, scan) = sanitize_model(&extracted.model)?;
    let schema_rows = query_column_schema(db.conn())?;
    let scaled_offsets = prepare_scaled_offsets(&schema_rows)?;
    drop(db);

    let schema_by_table: HashMap<String, Vec<ColumnSchemaEntry>> = {
        let mut map: HashMap<String, Vec<ColumnSchemaEntry>> = HashMap::new();
        for entry in schema_rows {
            map.entry(entry.table_name.clone()).or_default().push(entry);
        }
        map
    };

    let tables_arr = model
        .get("tables")
        .and_then(Value::as_array)
        .ok_or_else(|| PbixModelError::invalid("empty_tables"))?;
    if tables_arr.is_empty() {
        return Err(PbixModelError::invalid("empty_tables"));
    }
    if tables_arr.len() > limits.max_decoder_calls {
        return Err(PbixModelError::budget("max_tables"));
    }
    if tables_arr.len() != extracted.counts.len() {
        return Err(PbixModelError::failed("protocol"));
    }

    let model_data_tables: HashSet<&str> = tables_arr
        .iter()
        .filter(|t| {
            t.get("columns")
                .and_then(Value::as_array)
                .is_some_and(|c| !c.is_empty())
        })
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    let schema_tables: HashSet<&str> = schema_by_table.keys().map(String::as_str).collect();
    if model_data_tables != schema_tables {
        return Err(PbixModelError::invalid("schema_table_mismatch"));
    }

    let owned_lease = if staging_dir.is_none() {
        let dir = tempfile::Builder::new()
            .prefix("dataviz-pbix-")
            .tempdir()
            .map_err(|_| PbixModelError::failed("TempFileError"))?;
        Some(Arc::new(dir))
    } else {
        None
    };
    let target_dir: PathBuf = match (staging_dir, owned_lease.as_ref()) {
        (Some(dir), _) => {
            std::fs::create_dir_all(dir).map_err(|_| PbixModelError::failed("IOError"))?;
            dir.to_path_buf()
        }
        (None, Some(lease)) => lease.path().to_path_buf(),
        (None, None) => return Err(PbixModelError::failed("TempFileError")),
    };

    let mut datasets: BTreeMap<String, MaterializedDataset> = BTreeMap::new();
    let mut sources: BTreeMap<String, SourceStatus> = BTreeMap::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut total_rows = 0usize;
    let mut total_cells = 0usize;
    let mut total_parquet_bytes = 0usize;

    for (table_index, (table_val, &expected_count)) in
        tables_arr.iter().zip(extracted.counts.iter()).enumerate()
    {
        budget.check_deadline()?;
        let tname = table_val
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
        if !seen_names.insert(tname.to_owned()) {
            return Err(PbixModelError::invalid("invalid_table_schema"));
        }
        let cols_arr = table_val
            .get("columns")
            .and_then(Value::as_array)
            .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
        let measures_empty = table_val
            .get("measures")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        let partitions_len = table_val
            .get("partitions")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);

        if cols_arr.is_empty() {
            if expected_count != 0 || measures_empty {
                return Err(PbixModelError::invalid("invalid_table_schema"));
            }
            continue;
        }

        total_rows = total_rows
            .checked_add(expected_count)
            .filter(|&r| r <= limits.max_rows)
            .ok_or_else(|| PbixModelError::budget("max_rows"))?;
        let table_cells = expected_count
            .checked_mul(cols_arr.len())
            .ok_or_else(|| PbixModelError::budget("max_cells"))?;
        total_cells = total_cells
            .checked_add(table_cells)
            .filter(|&c| c <= limits.max_cells)
            .ok_or_else(|| PbixModelError::budget("max_cells"))?;

        let mut col_specs: Vec<(String, String)> = Vec::with_capacity(cols_arr.len());
        let mut physical_types: Vec<String> = Vec::with_capacity(cols_arr.len());
        for col in cols_arr {
            let cname = col
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
            let dtype = col
                .get("dataType")
                .and_then(Value::as_str)
                .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
            let phys = pbix_to_physical_type(dtype)
                .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
            col_specs.push((cname.to_owned(), dtype.to_owned()));
            physical_types.push(phys.to_owned());
        }

        let schema_entries = schema_by_table
            .get(tname)
            .ok_or_else(|| PbixModelError::invalid("schema_table_mismatch"))?;
        let entry_by_name: HashMap<&str, &ColumnSchemaEntry> = schema_entries
            .iter()
            .map(|e| (e.column_name.as_str(), e))
            .collect();
        if entry_by_name.len() != col_specs.len() {
            return Err(PbixModelError::invalid("frame_column_mismatch"));
        }
        let table_offsets = scaled_offsets.get(tname);
        if let Some(offsets) = table_offsets {
            for col_name in offsets.keys() {
                if !col_specs
                    .iter()
                    .any(|(n, k)| n == col_name && matches!(k.as_str(), "int64" | "decimal"))
                {
                    return Err(PbixModelError::invalid("frame_column_mismatch"));
                }
            }
        }

        let decoders = for_each_column(col_specs.len(), expected_count, |index| {
            let (cname, _) = &col_specs[index];
            let schema_entry = entry_by_name
                .get(cname.as_str())
                .ok_or_else(|| PbixModelError::invalid("frame_column_mismatch"))?;
            let scaled = table_offsets.and_then(|m| m.get(cname).copied());
            ColumnDecoder::build(abf, schema_entry, scaled, budget)
        })?;

        let canonical_lengths = decoders[0].segment_lengths();
        for dec in &decoders[1..] {
            if dec.segment_lengths() != canonical_lengths {
                return Err(PbixModelError::invalid("row_count_mismatch"));
            }
        }

        let arrow_schema = build_arrow_schema(&col_specs)?;
        let parquet_path = target_dir.join(format!("table-{table_index}.parquet"));
        let mut nonnull_whole: Vec<bool> = col_specs.iter().map(|(_, k)| k == "dateTime").collect();

        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(Default::default()))
            .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
            .set_max_row_group_bytes(Some(ROW_GROUP_BYTES))
            .build();
        let file = File::create(&parquet_path).map_err(|_| PbixModelError::failed("IOError"))?;
        let mut writer =
            ArrowWriter::try_new(BufWriter::new(file), Arc::clone(&arrow_schema), Some(props))
                .map_err(|_| PbixModelError::failed("ParquetError"))?;

        let mut seen_rows = 0usize;
        for (seg_idx, &seg_len) in canonical_lengths.iter().enumerate() {
            budget.check_deadline()?;
            if seg_len == 0 {
                continue;
            }
            if seen_rows
                .checked_add(seg_len)
                .is_none_or(|n| n > expected_count)
            {
                return Err(PbixModelError::invalid("row_count_mismatch"));
            }
            let mut columns = for_each_column(decoders.len(), seg_len, |index| {
                let ids = decoders[index].decode_segment_ids(seg_idx, budget)?;
                let mut whole = nonnull_whole[index];
                let mut arrays = VecDeque::with_capacity(seg_len.div_ceil(WORKER_CHUNK_ROWS));
                for chunk in ids.chunks(WORKER_CHUNK_ROWS) {
                    budget.check_deadline()?;
                    arrays.push_back(materialize_column_slice(
                        &decoders[index],
                        &col_specs[index].1,
                        chunk,
                        &mut whole,
                    )?);
                }
                Ok((arrays, whole))
            })?;
            for (flag, (_, whole)) in nonnull_whole.iter_mut().zip(&columns) {
                *flag = *whole;
            }
            for _ in 0..seg_len.div_ceil(WORKER_CHUNK_ROWS) {
                budget.check_deadline()?;
                let arrays = columns
                    .iter_mut()
                    .map(|(arrays, _)| arrays.pop_front())
                    .collect::<Option<Vec<ArrayRef>>>()
                    .ok_or_else(|| PbixModelError::invalid("row_count_mismatch"))?;
                let batch = RecordBatch::try_new(Arc::clone(&arrow_schema), arrays)
                    .map_err(|_| PbixModelError::failed("ArrowError"))?;
                writer
                    .write(&batch)
                    .map_err(|_| PbixModelError::failed("ParquetError"))?;
                seen_rows += batch.num_rows();
                let current_file_len = std::fs::metadata(&parquet_path)
                    .map(|m| m.len() as usize)
                    .unwrap_or(0);
                if total_parquet_bytes.saturating_add(current_file_len) > limits.max_output_bytes {
                    return Err(PbixModelError::budget("output_limit"));
                }
            }
        }
        writer
            .close()
            .map_err(|_| PbixModelError::failed("ParquetError"))?;

        if seen_rows != expected_count {
            return Err(PbixModelError::invalid("row_count_mismatch"));
        }
        let (file_sha256, file_bytes) = hash_file_sha256(&parquet_path)?;
        total_parquet_bytes = total_parquet_bytes
            .checked_add(file_bytes)
            .filter(|&b| b <= limits.max_output_bytes)
            .ok_or_else(|| PbixModelError::budget("output_limit"))?;

        let mut whole_day_columns = BTreeSet::new();
        for (col_idx, (cname, kind)) in col_specs.iter().enumerate() {
            if kind == "dateTime" && expected_count > 0 && nonnull_whole[col_idx] {
                whole_day_columns.insert(cname.clone());
            }
        }

        let schema_cols = DatasetColumn::from_schema(&arrow_schema);
        datasets.insert(
            tname.to_owned(),
            MaterializedDataset {
                name: tname.to_owned(),
                parquet_path,
                schema: schema_cols,
                row_count: expected_count,
                aliases: BTreeMap::new(),
                file_sha256,
                file_bytes,
                column_types: physical_types,
                whole_day_columns,
            },
        );
        sources.insert(
            tname.to_owned(),
            SourceStatus {
                status: "materialized".to_owned(),
                rows: expected_count,
                partitions: partitions_len,
            },
        );
    }

    if datasets.is_empty() {
        return Err(PbixModelError::invalid("empty_tables"));
    }
    let _ = verify_measures(&model)?;
    budget.check_deadline()?;

    let typed_model: PbixModelMetadata = serde_json::from_value(model.clone())
        .map_err(|_| PbixModelError::invalid("invalid_table_schema"))?;

    Ok(PbixModelOutput {
        model,
        typed_model,
        row_counts: extracted.counts,
        hydration: PbixModelHydration {
            datasets,
            sources,
            decoder_sha256: decoder_sha256(),
            decoder_versions: decoder_versions(),
            model_scan: scan,
            staging_lease: owned_lease,
        },
    })
}

pub async fn decode_model_cache(
    path: PathBuf,
    limits: HydrationLimits,
    staging_dir: Option<PathBuf>,
) -> PbixResult<PbixModelOutput> {
    tokio::task::spawn_blocking(move || {
        decode_model_cache_sync(&path, &limits, staging_dir.as_deref())
    })
    .await
    .map_err(|_| PbixModelError::failed("RuntimeError"))?
}

pub fn check_archive_readable(path: &Path) -> PbixResult<bool> {
    let mut file = File::open(path).map_err(|_| PbixModelError::invalid("invalid_path"))?;
    let total = file
        .seek(SeekFrom::End(0))
        .map_err(|_| PbixModelError::invalid("invalid_path"))?;
    Ok(total > 0)
}
