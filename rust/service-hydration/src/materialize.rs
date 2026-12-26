use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_schema::{Field, Schema, SchemaRef};
use csv::ReaderBuilder;
use dataviz_pycompat::{casefold, parse_float, py_lower, strip, strip_brackets};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value};

use crate::excel::{list_excel_sheet_names, load_excel_sheets};
use crate::file_relations::{FileRows, is_file_relation, load_file_relation};
use crate::hyper::{HyperConfig, HyperLoad, HyperSession, load_hyper_rows};
use crate::hyper_query::{BatchStream, HyperRows};
use crate::model::{
    DatasetColumn, MaterializeOptions, MaterializedDataset, PackagedDataError, PackagedErrorKind,
    dataset_parquet_filename, write_parquet_stream,
};
use crate::row_filters::keep_rows;
use crate::source_ast::{NodeKind, SourceAst, SourceNode, TableauPackage};
use crate::table::{ColumnData, TypedTable, federate_tables, relation_leaves};

const MAX_FILE_ROWS: usize = 1_000_000;
const PACKAGED_SUFFIXES: [&str; 7] = [".csv", ".hyper", ".tab", ".tsv", ".txt", ".xls", ".xlsx"];
const HYPER_MAGIC: &[u8] = b"Hyper";
const UNCLEAR_EXTRACT: &str =
    "The data source has several packaged extracts and the workbook does not name one of them";

pub async fn materialize_tableau_datasets_async(
    source_ast: SourceAst,
    package: TableauPackage,
    options: MaterializeOptions,
) -> ServiceResult<BTreeMap<String, MaterializedDataset>> {
    tokio::task::spawn_blocking(move || {
        materialize_tableau_datasets(&source_ast, &package, &options)
    })
    .await
    .map_err(ServiceError::internal)?
}

pub fn materialize_tableau_datasets(
    source_ast: &SourceAst,
    package: &TableauPackage,
    options: &MaterializeOptions,
) -> ServiceResult<BTreeMap<String, MaterializedDataset>> {
    if options.max_rows == 0 {
        return Err(ServiceError::bad_request("max_rows must be positive"));
    }
    if options.max_cells == Some(0) {
        return Err(ServiceError::bad_request("max_cells must be positive"));
    }

    let datasources: Vec<&SourceNode> = source_ast
        .root
        .children
        .iter()
        .filter(|ds| ds.kind == NodeKind::Datasource && ds.name != "Parameters")
        .collect();

    let mut selected: Vec<(&SourceNode, PathBuf)> = Vec::new();
    for datasource in datasources {
        match select_member(&package.data_root, datasource) {
            Ok(Some(member)) => selected.push((datasource, member)),
            Ok(None) => {}
            Err(err) if err.message == UNCLEAR_EXTRACT => {
                tracing::warn!(reason = %err.message, "a packaged datasource was left out");
            }
            Err(err) => return Err(err.into()),
        }
    }

    if options.skip_oversized && options.max_cells.is_some() {
        selected
            .sort_by_key(|(_, member)| std::fs::metadata(member).map_or(0u64, |meta| meta.len()));
    }

    let has_hyper = selected
        .iter()
        .any(|(_, member)| is_extension(member, ".hyper"));
    let session = if has_hyper {
        let hyperd_path = options.hyperd_path.as_ref().ok_or_else(|| {
            PackagedDataError::new("Hyper extract requires configured hyperd_path")
        })?;
        Some(HyperSession::start(&HyperConfig::new(hyperd_path))?)
    } else {
        None
    };

    let mut datasets = BTreeMap::new();
    let mut used_cells = 0usize;
    let mut dataset_index = 0usize;

    let result = (|| -> ServiceResult<()> {
        for (datasource, member) in selected {
            let federation = datasource
                .attributes
                .get("federation")
                .and_then(Value::as_object);
            let remaining_cells = options
                .max_cells
                .map(|limit| limit.saturating_sub(used_cells));
            let ext = file_extension(&member);
            let mut column_bindings: BTreeMap<String, String> = BTreeMap::new();

            let in_memory = |(schema, batches, rows): (SchemaRef, Vec<RecordBatch>, usize)| {
                let stream: BatchStream = Box::new(batches.into_iter().map(Ok));
                HyperRows {
                    schema,
                    batches: stream,
                    rows,
                    omitted: Vec::new(),
                }
            };
            let mut is_engine = false;
            let file_rows = options.max_rows.min(MAX_FILE_ROWS);
            let files = federation.filter(|_| is_file_relation(federation));
            let loaded: Result<HyperRows, PackagedDataError> = if let Some(files) = files {
                MemberRoot::new(&package.data_root)
                    .and_then(|root| load_file_relation(datasource, files, &root, file_rows))
                    .and_then(|FileRows { table, omitted }| {
                        let rows = in_memory(record_batches(&table)?);
                        Ok(HyperRows { omitted, ..rows })
                    })
            } else if ext == ".hyper" {
                is_engine = true;
                column_bindings = find_extract_bindings(datasource, &package.data_root, &member);
                let graph = datasource
                    .children
                    .iter()
                    .find(|node| is_object_graph(&node.origin_tag))
                    .and_then(|node| node.raw_payload.as_ref());
                let active = session
                    .as_ref()
                    .ok_or_else(|| PackagedDataError::new("Hyper session is not initialized"))?;
                load_hyper_rows(
                    active,
                    &HyperLoad {
                        name: &datasource.name,
                        path: &member,
                        federation,
                        max_rows: options.max_rows,
                        column_bindings: &column_bindings,
                        graph,
                        max_cells: remaining_cells,
                        spill_above: options.spill_above,
                        spill_dir: &options.output_dir,
                    },
                )
            } else if ext == ".xls" || ext == ".xlsx" {
                load_excel_dataset(&datasource.name, &member, federation, file_rows).map(in_memory)
            } else if ext == ".csv" {
                load_csv_dataset(&datasource.name, &member, file_rows, datasource).map(in_memory)
            } else {
                continue;
            };

            let HyperRows {
                schema: source_schema,
                batches,
                rows: row_count,
                omitted: omitted_columns,
            } = match loaded {
                Ok(value) => value,
                Err(err) => {
                    let is_oversized = err.kind == PackagedErrorKind::SizeLimit;
                    if options.skip_oversized && is_oversized {
                        continue;
                    }
                    let is_fatal =
                        is_oversized || (is_engine && err.message.starts_with("Failed to "));
                    if !is_fatal {
                        tracing::warn!(reason = %err.message, "a packaged datasource was left out");
                        continue;
                    }
                    return Err(err.into());
                }
            };

            if source_schema.fields().is_empty() && !omitted_columns.is_empty() {
                continue;
            }

            let aliases = if column_bindings.is_empty() {
                let col_names: Vec<String> = source_schema
                    .fields()
                    .iter()
                    .map(|f| f.name().clone())
                    .collect();
                logical_aliases(&col_names, datasource)
            } else {
                BTreeMap::new()
            };
            let (schema, _) =
                append_alias_columns(Arc::clone(&source_schema), Vec::new(), &aliases)?;
            let filters = options.row_filters.get(&datasource.name);
            let batches = batches.map(|batch| -> ServiceResult<RecordBatch> {
                let (_, mut rows) =
                    append_alias_columns(Arc::clone(&source_schema), vec![batch?], &aliases)?;
                if let Some(filters) = filters {
                    rows = keep_rows(&schema, rows, filters)?;
                }
                rows.pop()
                    .ok_or_else(|| PackagedDataError::new("Datasource batch is missing").into())
            });
            let filename = dataset_parquet_filename(&datasource.name, dataset_index);
            let parquet_path = options.output_dir.join(filename);
            let oversized = filters.is_none()
                && remaining_cells
                    .is_some_and(|cells| row_count.saturating_mul(schema.fields().len()) > cells);
            let row_count = if oversized {
                row_count
            } else {
                write_parquet_stream(&parquet_path, Arc::clone(&schema), batches)?
            };

            let dataset_cells = row_count.saturating_mul(schema.fields().len());
            if let Some(limit) = options.max_cells
                && used_cells.saturating_add(dataset_cells) > limit
            {
                let _ = std::fs::remove_file(&parquet_path);
                if options.skip_oversized {
                    continue;
                }
                return Err(PackagedDataError::size_limit(format!(
                    "Datasource '{}' exceeds the cell limit",
                    datasource.name
                ))
                .into());
            }
            used_cells = used_cells.saturating_add(dataset_cells);

            dataset_index += 1;

            let dataset = MaterializedDataset {
                name: datasource.name.clone(),
                parquet_path,
                schema: DatasetColumn::from_schema(&schema),
                row_count,
                aliases,
                omitted_columns,
            };
            datasets.insert(datasource.name.clone(), dataset);
        }
        Ok(())
    })();

    if let Some(active) = session {
        let _ = active.shutdown();
    }
    result?;
    Ok(datasets)
}

pub fn tableau_serving_mode(
    source_ast: &SourceAst,
    materialized_datasources: Option<&BTreeSet<String>>,
) -> &'static str {
    let mut packaged = BTreeSet::new();
    let mut live = BTreeSet::new();
    for ds in &source_ast.root.children {
        if ds.kind != NodeKind::Datasource || ds.name == "Parameters" {
            continue;
        }
        let is_packaged = ds
            .attributes
            .get("packaged_files")
            .is_some_and(is_truthy_json);
        if is_packaged {
            packaged.insert(ds.name.as_str());
        } else {
            live.insert(ds.name.as_str());
        }
    }
    let available: BTreeSet<&str> = match materialized_datasources {
        None => packaged.clone(),
        Some(present) => packaged
            .iter()
            .copied()
            .filter(|name| present.contains(*name))
            .collect(),
    };
    let has_unavailable = packaged.iter().any(|name| !available.contains(name));
    if has_unavailable {
        return if available.is_empty() {
            "unavailable"
        } else {
            "partial"
        };
    }
    if !packaged.is_empty() && !live.is_empty() {
        return "mixed";
    }
    if packaged.is_empty() {
        "live"
    } else {
        "extract"
    }
}

pub fn select_member(
    root: &Path,
    datasource: &SourceNode,
) -> Result<Option<PathBuf>, PackagedDataError> {
    let listed = |key: &str| datasource.attributes.get(key).and_then(Value::as_array);
    let Some(candidates) = listed("packaged_files") else {
        return Ok(None);
    };
    let root = MemberRoot::new(root)?;
    let existing = existing_members(&root, candidates)?;
    let is_hyper = |path: &&PathBuf| is_extension(path, ".hyper");
    let extracts: BTreeSet<&PathBuf> = existing.iter().filter(is_hyper).collect();
    if extracts.len() > 1 {
        let named = match listed("extract_files") {
            Some(files) => existing_members(&root, files)?,
            None => Vec::new(),
        };
        let named: BTreeSet<&PathBuf> = named
            .iter()
            .filter(|path| extracts.contains(path))
            .collect();
        return match (named.first(), named.len()) {
            (Some(extract), 1) => Ok(Some(extract.to_path_buf())),
            _ => Err(PackagedDataError::new(UNCLEAR_EXTRACT)),
        };
    }
    let chosen = extracts.into_iter().next().or(existing.first());
    Ok(chosen.cloned())
}

fn existing_members(root: &MemberRoot, files: &[Value]) -> Result<Vec<PathBuf>, PackagedDataError> {
    let mut existing = Vec::new();
    for entry in files {
        let raw = entry.as_str().ok_or_else(|| {
            PackagedDataError::new(format!("Unsafe packaged datasource path: {entry}"))
        })?;
        existing.extend(root.resolve(raw)?.filter(|path| is_readable_member(path)));
    }
    Ok(existing)
}

fn is_readable_member(path: &Path) -> bool {
    if !is_extension(path, ".hyper") {
        return true;
    }
    let mut header = [0u8; HYPER_MAGIC.len()];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header == HYPER_MAGIC)
}

fn is_object_graph(tag: &str) -> bool {
    tag == "object-graph"
        || tag
            .strip_suffix("...object-graph")
            .is_some_and(|condition| condition.ends_with(".true"))
}

pub(crate) struct MemberRoot {
    root: PathBuf,
    canonical: PathBuf,
}

impl MemberRoot {
    pub(crate) fn new(root: &Path) -> Result<Self, PackagedDataError> {
        let canonical = root
            .canonicalize()
            .map_err(|err| PackagedDataError::new(format!("Invalid extraction root: {err}")))?;
        Ok(Self {
            root: root.to_owned(),
            canonical,
        })
    }

    pub(crate) fn resolve(&self, raw: &str) -> Result<Option<PathBuf>, PackagedDataError> {
        let is_unsafe = || PackagedDataError::new("Unsafe packaged datasource path");
        let normalized = raw.replace('\\', "/");
        let bytes = normalized.as_bytes();
        let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let parts: Vec<&str> = normalized.split('/').collect();
        if normalized.starts_with('/') || has_drive || parts.contains(&"..") {
            return Err(is_unsafe());
        }
        let suffix = file_extension(Path::new(&normalized));
        if !PACKAGED_SUFFIXES.contains(&suffix.as_str()) {
            return Err(is_unsafe());
        }
        let mut candidate = self.root.clone();
        candidate.extend(
            parts
                .into_iter()
                .filter(|part| !part.is_empty() && *part != "."),
        );
        if !candidate.exists() {
            return Ok(None);
        }
        let resolved = candidate.canonicalize().map_err(|err| {
            PackagedDataError::new(format!("Unsafe packaged datasource path: {err}"))
        })?;
        if resolved == self.canonical || !resolved.starts_with(&self.canonical) {
            return Err(PackagedDataError::new(
                "Packaged datasource escapes the extraction root",
            ));
        }
        Ok(Some(resolved))
    }
}

pub fn logical_aliases(columns: &[String], datasource: &SourceNode) -> BTreeMap<String, String> {
    let physical: BTreeSet<&str> = columns.iter().map(String::as_str).collect();
    let mut aliases = BTreeMap::new();
    for child in &datasource.children {
        if child.kind != NodeKind::Field {
            continue;
        }
        let desired = strip_brackets(&child.name);
        if physical.contains(desired) || aliases.contains_key(desired) {
            continue;
        }
        if let Some(candidate) = match_numbered_logical_alias(desired)
            && physical.contains(candidate.as_str())
        {
            aliases.insert(desired.to_owned(), candidate);
        }
    }
    aliases
}

fn match_numbered_logical_alias(desired: &str) -> Option<String> {
    let open = desired.rfind(" (")?;
    let suffix = desired.strip_suffix(')')?;
    let inside = suffix.get(open + 2..)?;
    if inside.contains(')') {
        return None;
    }
    let prefix = inside.trim_end_matches(|ch: char| ch.is_ascii_digit());
    let digits = &inside[prefix.len()..];
    if digits.is_empty() {
        return None;
    }
    let base = &desired[..open];
    if base.is_empty() {
        return None;
    }
    Some(format!("{base}{digits}"))
}

pub fn referenced_excel_sheets(
    available_sheets: &[String],
    federation: Option<&Map<String, Value>>,
) -> Result<Vec<String>, PackagedDataError> {
    if available_sheets.is_empty() {
        return Err(PackagedDataError::new(
            "The workbook contains no data tables",
        ));
    }
    let Some(fed) = federation else {
        return Ok(vec![available_sheets[0].clone()]);
    };
    let kind = fed.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind != "table" && kind != "join" {
        return Err(PackagedDataError::new("Unsupported federation node"));
    }
    let leaves = relation_leaves(Some(fed));
    if leaves.is_empty() {
        return Ok(vec![available_sheets[0].clone()]);
    }
    let by_norm: BTreeMap<String, &String> = available_sheets
        .iter()
        .map(|sheet| (casefold(sheet.trim_end_matches('$')), sheet))
        .collect();
    let mut selected = Vec::new();
    for leaf in leaves {
        let key = casefold(leaf.trim_end_matches('$'));
        if let Some(sheet) = by_norm.get(&key) {
            if !selected.iter().any(|s| s == *sheet) {
                selected.push((*sheet).clone());
            }
        } else if available_sheets.len() == 1 {
            if !selected.iter().any(|s| s == &available_sheets[0]) {
                selected.push(available_sheets[0].clone());
            }
        } else {
            return Err(PackagedDataError::new(
                "Federation table alias is absent from a multi-sheet workbook",
            ));
        }
    }
    Ok(selected)
}

fn load_excel_dataset(
    name: &str,
    path: &Path,
    federation: Option<&Map<String, Value>>,
    max_rows: usize,
) -> Result<(SchemaRef, Vec<RecordBatch>, usize), PackagedDataError> {
    let available = list_excel_sheet_names(path)?;
    let selected = referenced_excel_sheets(&available, federation)?;
    let sheets = load_excel_sheets(name, path, &selected, max_rows)?;
    let table = federate_tables(&sheets, federation, Some(max_rows))?;
    if table.row_count > max_rows {
        return Err(PackagedDataError::size_limit(format!(
            "Datasource '{name}' exceeds the row limit"
        )));
    }
    record_batches(&table)
}

fn record_batches(
    table: &TypedTable,
) -> Result<(SchemaRef, Vec<RecordBatch>, usize), PackagedDataError> {
    let schema = table.schema();
    let batch = table
        .to_record_batch()
        .map_err(|err| PackagedDataError::new(err.message))?;
    let row_count = batch.num_rows();
    Ok((schema, vec![batch], row_count))
}

pub fn load_csv_table(
    name: &str,
    path: &Path,
    max_rows: usize,
    datasource: Option<&SourceNode>,
) -> Result<TypedTable, PackagedDataError> {
    let datatypes = column_datatypes(datasource);
    let mut file = std::fs::File::open(path)
        .map_err(|err| PackagedDataError::new(format!("Failed to open CSV: {err}")))?;
    let mut bom_prefix = [0u8; 3];
    let read_len = file
        .read(&mut bom_prefix)
        .map_err(|err| PackagedDataError::new(format!("Failed to read CSV: {err}")))?;
    let mut bytes = Vec::new();
    if read_len == 3 && bom_prefix == [0xEF, 0xBB, 0xBF] {
        file.read_to_end(&mut bytes)
            .map_err(|err| PackagedDataError::new(format!("Failed to read CSV: {err}")))?;
    } else {
        bytes.extend_from_slice(&bom_prefix[..read_len]);
        file.read_to_end(&mut bytes)
            .map_err(|err| PackagedDataError::new(format!("Failed to read CSV: {err}")))?;
    }
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(BufReader::new(std::io::Cursor::new(bytes)));

    let headers: Vec<String> = reader
        .headers()
        .map_err(|err| PackagedDataError::new(format!("Failed to read CSV headers: {err}")))?
        .iter()
        .map(ToOwned::to_owned)
        .collect();

    let mut raw_columns: Vec<Vec<Option<String>>> = vec![Vec::new(); headers.len()];
    let mut row_count = 0usize;
    for result in reader.records() {
        let record = result
            .map_err(|err| PackagedDataError::new(format!("Failed to read CSV row: {err}")))?;
        if row_count >= max_rows {
            return Err(PackagedDataError::size_limit(format!(
                "Datasource '{name}' exceeds the row limit"
            )));
        }
        for (col_idx, col) in raw_columns.iter_mut().enumerate() {
            col.push(record.get(col_idx).map(ToOwned::to_owned));
        }
        row_count += 1;
    }

    let mut typed_cols = Vec::with_capacity(headers.len());
    for (col_idx, col_name) in headers.iter().enumerate() {
        let raw = &raw_columns[col_idx];
        let col_data = match datatypes.get(col_name) {
            Some(dt) => coerce_csv_column(raw, dt),
            None => ColumnData::Utf8(raw.clone()),
        };
        typed_cols.push(col_data);
    }

    Ok(TypedTable::new(headers, typed_cols, row_count))
}

fn load_csv_dataset(
    name: &str,
    path: &Path,
    max_rows: usize,
    datasource: &SourceNode,
) -> Result<(SchemaRef, Vec<RecordBatch>, usize), PackagedDataError> {
    let table = load_csv_table(name, path, max_rows, Some(datasource))?;
    record_batches(&table)
}

pub(crate) fn column_datatypes(datasource: Option<&SourceNode>) -> BTreeMap<String, String> {
    let mut types = BTreeMap::new();
    let Some(ds) = datasource else {
        return types;
    };
    for child in &ds.children {
        if child.kind != NodeKind::Field {
            continue;
        }
        let raw = child
            .attributes
            .get("datatype")
            .and_then(Value::as_str)
            .map(py_lower)
            .unwrap_or_default();
        if !raw.is_empty() {
            types
                .entry(strip_brackets(&child.name).to_owned())
                .or_insert(raw);
        }
    }
    types
}

fn coerce_csv_column(values: &[Option<String>], datatype: &str) -> ColumnData {
    match datatype {
        "real" | "float" | "decimal" => {
            let mut parsed = Vec::with_capacity(values.len());
            for item in values {
                let text = item.as_deref().map(strip).unwrap_or("");
                if text.is_empty() {
                    parsed.push(None);
                    continue;
                }
                let Some(value) = parse_float(text) else {
                    return fallback_csv_utf8(values);
                };
                parsed.push(Some(value));
            }
            ColumnData::Float64(parsed)
        }
        "integer" | "int" | "long" => {
            let mut parsed = Vec::with_capacity(values.len());
            for item in values {
                let text = item.as_deref().map(strip).unwrap_or("");
                if text.is_empty() {
                    parsed.push(None);
                    continue;
                }
                let Some(value) = parse_integral_i64(text) else {
                    return fallback_csv_utf8(values);
                };
                parsed.push(Some(value));
            }
            ColumnData::Int64(parsed)
        }
        "boolean" => {
            let mut parsed = Vec::with_capacity(values.len());
            for item in values {
                let text = item.as_deref().map(strip).unwrap_or("");
                if text.is_empty() {
                    parsed.push(None);
                    continue;
                }
                let lower = py_lower(text);
                parsed.push(Some(matches!(lower.as_str(), "true" | "1" | "yes")));
            }
            ColumnData::Bool(parsed)
        }
        _ => fallback_csv_utf8(values),
    }
}

fn fallback_csv_utf8(values: &[Option<String>]) -> ColumnData {
    ColumnData::Utf8(
        values
            .iter()
            .map(|item| {
                let text = item.as_deref().map(strip).unwrap_or("");
                if text.is_empty() { None } else { item.clone() }
            })
            .collect(),
    )
}

pub(crate) fn parse_integral_i64(text: &str) -> Option<i64> {
    if let Ok(value) = text.parse::<i64>() {
        return Some(value);
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(s) = trimmed.strip_prefix('-') {
        (true, s)
    } else if let Some(s) = trimmed.strip_prefix('+') {
        (false, s)
    } else {
        (false, trimmed)
    };
    let (mantissa, exp) = match rest.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (rest, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut digits = format!("{int_part}{frac_part}");
    let scale = frac_part.len() as i32 - exp;
    if scale > 0 {
        let cut = scale as usize;
        if cut >= digits.len() {
            if digits.bytes().any(|b| b != b'0') {
                return None;
            }
            return Some(0);
        }
        let tail = &digits[digits.len() - cut..];
        if tail.bytes().any(|b| b != b'0') {
            return None;
        }
        digits.truncate(digits.len() - cut);
    } else if scale < 0 {
        let zeros = scale.unsigned_abs() as usize;
        if zeros > 32 {
            return None;
        }
        digits.push_str(&"0".repeat(zeros));
    }
    let stripped = digits.trim_start_matches('0');
    let canonical = if stripped.is_empty() { "0" } else { stripped };
    let signed = if neg && canonical != "0" {
        format!("-{canonical}")
    } else {
        canonical.to_owned()
    };
    signed.parse::<i64>().ok()
}

fn find_extract_bindings(
    datasource: &SourceNode,
    data_root: &Path,
    member: &Path,
) -> BTreeMap<String, String> {
    let Some(all_bindings) = datasource
        .attributes
        .get("extract_column_bindings")
        .and_then(Value::as_object)
    else {
        return BTreeMap::new();
    };
    for (filename, value) in all_bindings {
        let mut candidate = data_root.to_path_buf();
        for part in filename.replace('\\', "/").split('/') {
            if !part.is_empty() && part != "." {
                candidate.push(part);
            }
        }
        if let Ok(resolved) = candidate.canonicalize()
            && resolved == member
        {
            let mut map = BTreeMap::new();
            if let Some(obj) = value.as_object() {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        map.insert(k.clone(), s.to_owned());
                    }
                }
            }
            return map;
        }
    }
    BTreeMap::new()
}

fn append_alias_columns(
    schema: SchemaRef,
    batches: Vec<RecordBatch>,
    aliases: &BTreeMap<String, String>,
) -> ServiceResult<(SchemaRef, Vec<RecordBatch>)> {
    let mut fields: Vec<Field> = schema.fields().iter().map(|f| f.as_ref().clone()).collect();
    let mut source_indices = Vec::new();
    for (logical, source) in aliases {
        if let Ok(idx) = schema.index_of(source) {
            let source_field = schema.field(idx);
            fields.push(Field::new(
                logical.clone(),
                source_field.data_type().clone(),
                source_field.is_nullable(),
            ));
            source_indices.push(idx);
        }
    }
    let out_schema = Arc::new(Schema::new(fields));
    let mut out_batches = Vec::with_capacity(batches.len());
    for batch in batches {
        let mut cols = batch.columns().to_vec();
        for &idx in &source_indices {
            cols.push(Arc::clone(batch.column(idx)));
        }
        let next =
            RecordBatch::try_new(Arc::clone(&out_schema), cols).map_err(ServiceError::internal)?;
        out_batches.push(next);
    }
    Ok((out_schema, out_batches))
}

fn is_truthy_json(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn file_extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn is_extension(path: &Path, ext: &str) -> bool {
    file_extension(path) == ext
}
