use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_cast::{CastOptions, cast_with_options};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use dataviz_pycompat::casefold;
use hyperdb_api::{Catalog, ColumnDefinition, Connection, TableName, escape_name};
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};
use serde_json::{Map, Value};

use crate::hyper::HyperSession;
use crate::model::{PackagedDataError, REPEATED_ROWS, UNMATCHED_ROWS, left_out_rows};
use crate::table::{
    normalized_relation_name, relation_leaves, resolve_federation_column, unique_join_column_name,
};

const SPILL_BATCH_ROWS: usize = 65_536;
const SPILL_GROUP_ROWS: usize = 50_000;
const SPILL_PARTS: usize = 4;
const ROW_NUMBER: &str = "ctid";
const SHARED_COLLATION: &str = " COLLATE \"en_US_CI\"";

fn list_hyper_tables(connection: &Connection) -> Result<Vec<TableName>, PackagedDataError> {
    let catalog = Catalog::new(connection);
    let schemas = catalog.get_schema_names(None::<&str>).map_err(|err| {
        PackagedDataError::hyper_engine(format!("Failed to list Hyper schemas: {err}"))
    })?;
    let mut tables = Vec::new();
    for schema_name in schemas {
        let table_names = catalog
            .get_table_names(schema_name.as_str())
            .map_err(|err| {
                PackagedDataError::hyper_engine(format!("Failed to list Hyper tables: {err}"))
            })?;
        for table_name in table_names {
            let qualified = TableName::try_new(&table_name)
                .and_then(|t| t.with_schema(&schema_name))
                .map_err(|err| {
                    PackagedDataError::new(format!("Invalid Hyper table name: {err}"))
                })?;
            tables.push(qualified);
        }
    }
    Ok(tables)
}

pub fn parse_hyper_bindings(
    column_bindings: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, (String, String)>, PackagedDataError> {
    let mut bindings = BTreeMap::new();
    for (logical, physical) in column_bindings {
        let Some((table, column)) = parse_qualified_bracket_ref(physical) else {
            return Err(PackagedDataError::new(format!(
                "Extract column mapping is absent or ambiguous: '{logical}'"
            )));
        };
        bindings.insert(logical.clone(), (table, column));
    }
    Ok(bindings)
}

fn parse_qualified_bracket_ref(input: &str) -> Option<(String, String)> {
    let (table, rest) = parse_bracket_segment(input)?;
    let after_dot = rest.strip_prefix('.')?;
    let (column, tail) = parse_bracket_segment(after_dot)?;
    if !tail.is_empty() {
        return None;
    }
    Some((table, column))
}

fn parse_bracket_segment(input: &str) -> Option<(String, &str)> {
    let mut chars = input.strip_prefix('[')?.char_indices().peekable();
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        if ch == ']' {
            if let Some(&(_, ']')) = chars.peek() {
                chars.next();
                out.push(']');
            } else {
                let start = 1 + idx + 1;
                return Some((out, &input[start..]));
            }
        } else {
            out.push(ch);
        }
    }
    None
}

struct Relationship {
    tables: [String; 2],
    keys: Option<[String; 2]>,
    unique: [bool; 2],
}

fn relationships(
    graph: &Value,
    bindings: &BTreeMap<String, (String, String)>,
) -> Vec<Relationship> {
    let nested = |value: &Value| -> Vec<Value> {
        value
            .get("children")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    nested(graph)
        .iter()
        .filter(|section| section["tag"] == "relationships")
        .flat_map(nested)
        .filter(|edge| edge["tag"] == "relationship")
        .filter_map(|edge| {
            let parts = nested(&edge);
            let attribute = |tag: &str, name: &str| {
                parts
                    .iter()
                    .find(|part| part["tag"] == tag)
                    .and_then(|part| part["attrib"][name].as_str())
                    .map(ToOwned::to_owned)
            };
            let endpoint = |tag: &str| attribute(tag, "object-id");
            let unique = ["first-end-point", "second-end-point"]
                .map(|tag| attribute(tag, "unique-key").as_deref() == Some("true"));
            let tables = [endpoint("first-end-point")?, endpoint("second-end-point")?];
            let keys = parts
                .iter()
                .find(|part| part["tag"] == "expression")
                .filter(|_| parts.len() == 3)
                .and_then(|expression| relationship_keys(expression, &tables, bindings));
            Some(Relationship {
                tables,
                keys,
                unique,
            })
        })
        .collect()
}

fn relationship_keys(
    expression: &Value,
    tables: &[String; 2],
    bindings: &BTreeMap<String, (String, String)>,
) -> Option<[String; 2]> {
    let operands = expression["children"].as_array()?;
    if expression["attrib"]["op"] != "=" || operands.len() != 2 {
        return None;
    }
    let key = |position: usize| {
        let operand = &operands[position];
        let has_children = operand["children"]
            .as_array()
            .is_some_and(|children| !children.is_empty());
        let name = operand["attrib"]["op"]
            .as_str()?
            .strip_prefix('[')?
            .strip_suffix(']')?;
        let is_column = operand["tag"] == "expression" && !has_children;
        (is_column && bindings.get(name)?.0 == tables[position]).then(|| name.to_owned())
    };
    Some([key(0)?, key(1)?])
}

fn relationship_root(relationships: &[Relationship], current: &str) -> String {
    let ends = relationships
        .iter()
        .take(1)
        .flat_map(|edge| edge.tables.iter().map(String::as_str));
    let many = match relationships {
        [edge] if edge.unique[0] != edge.unique[1] => {
            Some(edge.tables[usize::from(edge.unique[0])].as_str())
        }
        _ => None,
    };
    many.into_iter()
        .chain([current])
        .chain(ends)
        .find(|table| {
            relationships
                .iter()
                .all(|edge| edge.tables.iter().any(|name| name == table))
        })
        .unwrap_or(current)
        .to_owned()
}

fn lookup_keys(relationships: &[Relationship], root: &str) -> BTreeMap<String, (String, String)> {
    let mut found: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
    for Relationship { tables, keys, .. } in relationships {
        let [first, second] = tables;
        let (table, at) = match (first == root, second == root) {
            (true, false) => (second, 0),
            (false, true) => (first, 1),
            _ => continue,
        };
        let keys = keys
            .as_ref()
            .map(|keys| (keys[at].clone(), keys[1 - at].clone()));
        found
            .entry(table.clone())
            .and_modify(|known| *known = None)
            .or_insert(keys);
    }
    found
        .into_iter()
        .filter_map(|(table, keys)| Some((table, keys?)))
        .collect()
}

pub struct HyperLoad<'a> {
    pub name: &'a str,
    pub path: &'a Path,
    pub federation: Option<&'a Map<String, Value>>,
    pub max_rows: usize,
    pub column_bindings: &'a BTreeMap<String, String>,
    pub graph: Option<&'a Value>,
    pub max_cells: Option<usize>,
    pub spill_above: usize,
    pub spill_dir: &'a Path,
}

pub type BatchStream = Box<dyn Iterator<Item = Result<RecordBatch, PackagedDataError>>>;

pub struct HyperRows {
    pub schema: SchemaRef,
    pub batches: BatchStream,
    pub rows: usize,
    pub omitted: Vec<String>,
}

fn textual(source: String, column: &ColumnDefinition) -> (String, ColumnDefinition) {
    match column.type_name().to_ascii_lowercase().as_str() {
        "time" | "interval" => (
            format!("CAST({source} AS TEXT)"),
            ColumnDefinition::new(&column.name, "TEXT", column.nullable),
        ),
        _ => (source, column.clone()),
    }
}

fn is_importable(column: &ColumnDefinition) -> bool {
    !matches!(
        column.type_name().to_ascii_lowercase().as_str(),
        "bytea" | "bytes" | "geography"
    )
}

fn row_ranges(rows: usize, row_number: &str) -> Vec<String> {
    let step = rows.div_ceil(SPILL_PARTS).div_ceil(SPILL_BATCH_ROWS) * SPILL_BATCH_ROWS;
    let starts: Vec<usize> = (0..rows).step_by(step.max(1)).collect();
    (0..starts.len())
        .map(|part| {
            let from = (part > 0).then(|| format!("{row_number} >= {}", starts[part]));
            let to = starts
                .get(part + 1)
                .map(|end| format!("{row_number} < {end}"));
            let limits: Vec<String> = from.into_iter().chain(to).collect();
            if limits.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", limits.join(" AND "))
            }
        })
        .collect()
}

struct SpilledRows {
    readers: VecDeque<ParquetRecordBatchReader>,
    headers: Vec<String>,
    definitions: Vec<ColumnDefinition>,
    _file: tempfile::TempDir,
}

impl Iterator for SpilledRows {
    type Item = Result<RecordBatch, PackagedDataError>;

    fn next(&mut self) -> Option<Self::Item> {
        let batch = loop {
            if let Some(batch) = self.readers.front_mut()?.next() {
                break batch;
            }
            self.readers.pop_front();
        };
        Some(
            batch
                .map_err(|err| {
                    PackagedDataError::hyper_engine(format!("Failed to read Hyper extract: {err}"))
                })
                .and_then(|batch| {
                    rename_batches(vec![batch], &self.headers, &self.definitions)?
                        .1
                        .pop()
                        .ok_or_else(|| PackagedDataError::new("Hyper extract batch is missing"))
                }),
        )
    }
}

fn spill_rows(
    connections: Vec<Connection>,
    queries: &[String],
    directory: &Path,
    headers: Vec<String>,
    definitions: Vec<ColumnDefinition>,
) -> Result<(SchemaRef, SpilledRows, usize), PackagedDataError> {
    let failed = |err: &dyn std::fmt::Display| {
        PackagedDataError::hyper_engine(format!("Failed to export Hyper extract: {err}"))
    };
    std::fs::create_dir_all(directory).map_err(|err| failed(&err))?;
    let folder = tempfile::Builder::new()
        .prefix(".hyper-")
        .tempdir_in(directory)
        .map_err(|err| failed(&err))?;
    let folder_path = std::path::absolute(folder.path()).map_err(|err| failed(&err))?;
    let paths: Vec<_> = (0..queries.len())
        .map(|part| folder_path.join(format!("rows-{part}.parquet")))
        .collect();
    std::thread::scope(|scope| {
        let exports: Vec<_> = connections
            .into_iter()
            .zip(queries.iter().zip(&paths))
            .map(|(connection, (query, path))| {
                scope.spawn(move || {
                    let target = path.to_string_lossy().replace('\'', "''");
                    connection
                        .execute_command(&format!(
                            "COPY ({query}) TO '{target}' WITH (FORMAT => 'parquet', ROWS_PER_ROW_GROUP => {SPILL_GROUP_ROWS})"
                        ))
                        .map(|_| ())
                        .map_err(|err| failed(&err))
                })
            })
            .collect();
        let finished: Vec<_> = exports
            .into_iter()
            .map(|export| {
                export
                    .join()
                    .unwrap_or_else(|_| Err(failed(&"the export stopped")))
            })
            .collect();
        finished.into_iter().collect::<Result<(), _>>()
    })?;
    let mut rows = 0;
    let mut stored = None;
    let mut readers = VecDeque::with_capacity(paths.len());
    for path in &paths {
        let file = std::fs::File::open(path).map_err(|err| failed(&err))?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|err| failed(&err))?;
        rows += usize::try_from(builder.metadata().file_metadata().num_rows())
            .map_err(|err| failed(&err))?;
        stored.get_or_insert_with(|| Arc::clone(builder.schema()));
        readers.push_back(
            builder
                .with_batch_size(SPILL_BATCH_ROWS)
                .build()
                .map_err(|err| failed(&err))?,
        );
    }
    let empty = RecordBatch::new_empty(stored.ok_or_else(|| failed(&"there are no rows"))?);
    let (schema, _) = rename_batches(vec![empty], &headers, &definitions)?;
    let spilled = SpilledRows {
        readers,
        headers,
        definitions,
        _file: folder,
    };
    Ok((schema, spilled, rows))
}

fn is_text(column: &ColumnDefinition) -> bool {
    let name = column.type_name().to_ascii_uppercase();
    ["TEXT", "VARCHAR", "CHAR"]
        .iter()
        .any(|kind| name.starts_with(kind))
}

fn count_rows(connection: &Connection, relation: &str) -> Result<usize, PackagedDataError> {
    let rows = connection
        .execute_scalar_query::<i64>(&format!("SELECT COUNT(*) FROM {relation}"))
        .map_err(|err| {
            PackagedDataError::hyper_engine(format!("Failed to count Hyper rows: {err}"))
        })?
        .unwrap_or(0);
    usize::try_from(rows).map_err(|_| PackagedDataError::new("Invalid negative row count"))
}

struct LookupJoin {
    lookup: String,
    table: String,
    related: String,
    condition: String,
}

impl LookupJoin {
    fn sql(&self) -> String {
        format!(" LEFT JOIN {} ON {}", self.related, self.condition)
    }

    fn left_out(&self, connection: &Connection, base: &str) -> Vec<String> {
        let count = |relation: &str| count_rows(connection, relation).ok();
        let distinct = count(&self.related);
        let unmatched = count(&format!(
            "{} WHERE NOT EXISTS (SELECT 1 FROM {base} WHERE {})",
            self.related, self.condition
        ));
        let is_repeated = distinct.is_none() || count(&self.table) != distinct;
        [
            (is_repeated, REPEATED_ROWS),
            (unmatched != Some(0), UNMATCHED_ROWS),
        ]
        .into_iter()
        .filter(|(is_left_out, _)| *is_left_out)
        .map(|(_, rows)| left_out_rows(&self.lookup, rows))
        .collect()
    }
}

pub fn load_hyper_rows(
    session: &HyperSession,
    load: &HyperLoad<'_>,
) -> Result<HyperRows, PackagedDataError> {
    let HyperLoad {
        name,
        path,
        federation,
        max_rows,
        column_bindings,
        graph,
        max_cells,
        spill_above,
        spill_dir,
    } = *load;
    let bindings = parse_hyper_bindings(column_bindings)?;
    let connection = session.connect(path)?;
    let tables = list_hyper_tables(&connection)?;
    if tables.is_empty() {
        return Err(PackagedDataError::new(
            "The Hyper extract contains no tables",
        ));
    }
    let mut physical_tables: BTreeMap<String, TableName> = BTreeMap::new();
    for table in &tables {
        let key = casefold(table.unescaped());
        if physical_tables.insert(key, table.clone()).is_some() {
            return Err(PackagedDataError::new("Ambiguous Hyper table names"));
        }
    }
    let bound_tables: BTreeSet<&str> = bindings.values().map(|(table, _)| table.as_str()).collect();
    let edges = match graph {
        Some(graph) if bound_tables.len() > 1 => relationships(graph, &bindings),
        _ => Vec::new(),
    };
    let mut leaves = relation_leaves(federation);
    let mut table_by_name: BTreeMap<String, TableName> = BTreeMap::new();
    for leaf in &leaves {
        let key = casefold(leaf);
        let prefix = format!("{key}_");
        let matches: Vec<&TableName> = physical_tables
            .iter()
            .filter(|(physical, _)| *physical == &key || physical.starts_with(&prefix))
            .map(|(_, table)| table)
            .collect();
        if matches.len() == 1 {
            table_by_name.insert(key, matches[0].clone());
        }
    }
    let is_mismatched = leaves.is_empty()
        || leaves
            .iter()
            .any(|leaf| !table_by_name.contains_key(&casefold(leaf)));
    let current = match leaves.as_slice() {
        [leaf] if !is_mismatched => table_by_name[&casefold(leaf)].unescaped().to_owned(),
        _ => String::new(),
    };
    let center = physical_tables.get(&casefold(&relationship_root(&edges, &current)));
    let replacement = if is_mismatched {
        let only = (tables.len() == 1).then(|| &tables[0]);
        Some(only.or(center).ok_or_else(|| {
            PackagedDataError::new("Federation tables do not match the Hyper extract")
        })?)
    } else {
        center.filter(|table| leaves.len() == 1 && table.unescaped() != current)
    };
    let sole_table: Map<String, Value>;
    let active_federation = if let Some(table) = replacement {
        let sole_name = table.unescaped().to_owned();
        leaves = vec![sole_name.clone()];
        table_by_name.clear();
        table_by_name.insert(casefold(&sole_name), table.clone());
        let mut map = Map::new();
        map.insert("kind".to_owned(), Value::String("table".to_owned()));
        map.insert("name".to_owned(), Value::String(sole_name));
        sole_table = map;
        Some(&sole_table)
    } else {
        federation
    };

    let root = table_by_name
        .get(&casefold(&leaves[0]))
        .cloned()
        .ok_or_else(|| {
            PackagedDataError::new("Federation tables do not match the Hyper extract")
        })?;

    let mut lookups: BTreeMap<String, (String, String)> = BTreeMap::new();
    if leaves.len() == 1 {
        for (lookup, keys) in lookup_keys(&edges, root.unescaped()) {
            let key = casefold(&lookup);
            let Some(table) = physical_tables.get(&key) else {
                continue;
            };
            if table_by_name.contains_key(&key) {
                continue;
            }
            table_by_name.insert(key, table.clone());
            leaves.push(lookup.clone());
            lookups.insert(lookup, keys);
        }
    }

    let aliases: BTreeMap<String, String> = leaves
        .iter()
        .enumerate()
        .map(|(index, leaf)| (leaf.clone(), format!("t{index}")))
        .collect();
    let catalog = Catalog::new(&connection);
    let mut projections: Vec<(String, String)> = Vec::new();
    let mut projection_pos: BTreeMap<String, usize> = BTreeMap::new();
    let mut references: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut col_defs: BTreeMap<String, ColumnDefinition> = BTreeMap::new();

    for leaf in &leaves {
        let key = casefold(leaf);
        let table = table_by_name.get(&key).ok_or_else(|| {
            PackagedDataError::new("Federation tables do not match the Hyper extract")
        })?;
        let definition = catalog.get_table_definition(table.clone()).map_err(|err| {
            PackagedDataError::hyper_engine(format!("Failed to inspect Hyper table: {err}"))
        })?;
        let escaped_alias = escape_name(&aliases[leaf])
            .map_err(|err| PackagedDataError::new(format!("Invalid SQL alias: {err}")))?;
        for column in definition.columns {
            let source_name = column.name.clone();
            let escaped_col = escape_name(&source_name)
                .map_err(|err| PackagedDataError::new(format!("Invalid SQL column: {err}")))?;
            let source = format!("{escaped_alias}.{escaped_col}");
            col_defs.insert(source.clone(), column);
            references.insert((leaf.clone(), source_name.clone()), source.clone());
            if normalized_relation_name(leaf) != normalized_relation_name(table.unescaped()) {
                references.insert(
                    (table.unescaped().to_owned(), source_name.clone()),
                    source.clone(),
                );
            }
            if !lookups.contains_key(leaf) {
                let mut output_name = source_name.clone();
                if projection_pos.contains_key(&output_name) {
                    let occupied: BTreeSet<String> = projection_pos.keys().cloned().collect();
                    output_name = unique_join_column_name(&source_name, leaf, &occupied);
                }
                let pos = projections.len();
                projections.push((output_name.clone(), source));
                projection_pos.insert(output_name, pos);
            }
        }
    }

    let base = hyper_relation_sql(active_federation, &table_by_name, &aliases)?;
    let joins_with = |collation: &str| -> Result<Vec<LookupJoin>, PackagedDataError> {
        let mut joins = Vec::new();
        for (lookup, (left_key, right_key)) in &lookups {
            let table = &table_by_name[&casefold(lookup)];
            let key_of = |logical: &str| {
                let (table, field) = bindings.get(logical)?;
                resolve_federation_column(&references, table, field)
            };
            let (Some(left), Some(right)) = (key_of(left_key), key_of(right_key)) else {
                continue;
            };
            let escaped_alias = escape_name(&aliases[lookup])
                .map_err(|err| PackagedDataError::new(format!("Invalid SQL alias: {err}")))?;
            let is_text = [&left, &right]
                .iter()
                .all(|source| col_defs.get(*source).is_some_and(is_text));
            let collation = if is_text { collation } else { "" };
            joins.push(LookupJoin {
                lookup: lookup.clone(),
                table: table.to_string(),
                related: format!("(SELECT DISTINCT * FROM {table}) AS {escaped_alias}"),
                condition: format!("{left}{collation} = {right}{collation}"),
            });
        }
        Ok(joins)
    };
    let related = |joins: &[LookupJoin]| {
        joins
            .iter()
            .fold(base.clone(), |relation, join| relation + &join.sql())
    };
    let mut joins = joins_with("")?;
    let row_count = match joins.is_empty() {
        true => count_rows(&connection, &base)?,
        false => {
            let root_count = count_rows(&connection, &root.to_string())?;
            let mut counted = count_rows(&connection, &related(&joins));
            if counted.is_err() {
                joins = joins_with(SHARED_COLLATION)?;
                counted = count_rows(&connection, &related(&joins));
            }
            if !counted.is_ok_and(|rows| rows == root_count) {
                joins.retain(|join| {
                    count_rows(&connection, &related(std::slice::from_ref(join)))
                        .is_ok_and(|rows| rows == root_count)
                });
            }
            root_count
        }
    };
    let relation = related(&joins);
    let joined: BTreeSet<String> = leaves
        .iter()
        .filter(|leaf| {
            !lookups.contains_key(*leaf) || joins.iter().any(|join| join.lookup == **leaf)
        })
        .map(|leaf| casefold(table_by_name[&casefold(leaf)].unescaped()))
        .collect();
    let mut omitted = Vec::new();
    for (logical, (table_name, field)) in &bindings {
        let physical = casefold(table_name);
        let is_left_out = physical_tables.contains_key(&physical) && !joined.contains(&physical);
        let source =
            resolve_federation_column(&references, table_name, field).filter(|_| !is_left_out);
        let Some(source) = source else {
            omitted.push(logical.clone());
            continue;
        };
        if let Some(&pos) = projection_pos.get(logical) {
            projections[pos].1 = source;
        } else {
            let pos = projections.len();
            projections.push((logical.clone(), source));
            projection_pos.insert(logical.clone(), pos);
        }
    }
    if let Some(logical) = omitted.first()
        && omitted.len() == bindings.len()
    {
        return Err(PackagedDataError::new(format!(
            "Extract column mapping is absent or ambiguous: '{logical}'"
        )));
    }
    if row_count > max_rows {
        return Err(PackagedDataError::size_limit(format!(
            "Datasource '{name}' exceeds the row limit"
        )));
    }
    for join in &joins {
        omitted.extend(join.left_out(&connection, &base));
    }
    let mut sources = Vec::with_capacity(projections.len());
    let mut headers = Vec::with_capacity(projections.len());
    let mut definitions = Vec::with_capacity(projections.len());
    for (header, source) in projections {
        let definition = col_defs
            .get(&source)
            .cloned()
            .unwrap_or_else(|| ColumnDefinition::new(&header, "TEXT", true));
        if !is_importable(&definition) {
            omitted.push(header);
            continue;
        }
        let (source, definition) = textual(source, &definition);
        sources.push(source);
        headers.push(header);
        definitions.push(definition);
    }
    if let Some(cell_limit) = max_cells
        && row_count.saturating_mul(headers.len()) > cell_limit
    {
        return Err(PackagedDataError::size_limit(format!(
            "Datasource '{name}' exceeds the cell limit"
        )));
    }
    if headers.is_empty() {
        return Ok(HyperRows {
            schema: Arc::new(Schema::empty()),
            batches: Box::new(std::iter::empty()),
            rows: 0,
            omitted,
        });
    }

    let select = |range: &str| {
        format!(
            "SELECT {} FROM {relation}{range} LIMIT {}",
            sources.join(", "),
            max_rows + 1
        )
    };
    let (schema, batches, rows): (SchemaRef, BatchStream, usize) =
        if row_count.saturating_mul(headers.len()) > spill_above {
            let is_single = active_federation
                .and_then(|map| map.get("kind"))
                .and_then(Value::as_str)
                == Some("table");
            let has_row_numbers = !references
                .keys()
                .any(|(_, column)| casefold(column) == ROW_NUMBER);
            let ranges = if is_single && has_row_numbers {
                row_ranges(row_count, &format!("\"t0\".{ROW_NUMBER}"))
            } else {
                vec![String::new()]
            };
            let queries: Vec<String> = ranges.iter().map(|range| select(range)).collect();
            let mut connections = vec![connection];
            for _ in 1..queries.len() {
                connections.push(session.connect(path)?);
            }
            let (schema, rows, count) =
                spill_rows(connections, &queries, spill_dir, headers, definitions)?;
            (schema, Box::new(rows), count)
        } else {
            let raw_batches = connection
                .execute_query_to_batches(&select(""))
                .map_err(|err| {
                    PackagedDataError::hyper_engine(format!("Failed to query Hyper extract: {err}"))
                })?;
            let (schema, batches) = rename_batches(raw_batches, &headers, &definitions)?;
            let count = batches.iter().map(RecordBatch::num_rows).sum();
            (schema, Box::new(batches.into_iter().map(Ok)), count)
        };
    if rows > max_rows {
        return Err(PackagedDataError::size_limit(format!(
            "Datasource '{name}' exceeds the row limit"
        )));
    }
    Ok(HyperRows {
        schema,
        batches,
        rows,
        omitted,
    })
}

pub fn hyper_relation_sql(
    spec: Option<&Map<String, Value>>,
    tables: &BTreeMap<String, TableName>,
    aliases: &BTreeMap<String, String>,
) -> Result<String, PackagedDataError> {
    let Some(map) = spec else {
        return Err(PackagedDataError::new("Missing federation"));
    };
    let kind = map.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == "table" {
        let name = map.get("name").and_then(Value::as_str).unwrap_or("");
        let table = tables.get(&casefold(name)).ok_or_else(|| {
            PackagedDataError::new("Federation tables do not match the Hyper extract")
        })?;
        let alias = aliases.get(name).ok_or_else(|| {
            PackagedDataError::new("Federation tables do not match the Hyper extract")
        })?;
        let escaped_alias = escape_name(alias)
            .map_err(|err| PackagedDataError::new(format!("Invalid SQL alias: {err}")))?;
        return Ok(format!("{table} AS {escaped_alias}"));
    }
    if kind != "join" {
        return Err(PackagedDataError::new("Unsupported federation node"));
    }
    let join = map.get("join").and_then(Value::as_str).unwrap_or("inner");
    let keyword = match join {
        "inner" => "INNER",
        "left" => "LEFT",
        "right" => "RIGHT",
        "full" => "FULL",
        other => {
            return Err(PackagedDataError::new(format!(
                "Unsupported federation join: '{other}'"
            )));
        }
    };
    let left = hyper_relation_sql(map.get("left").and_then(Value::as_object), tables, aliases)?;
    let right = hyper_relation_sql(map.get("right").and_then(Value::as_object), tables, aliases)?;
    let left_table = map.get("left_table").and_then(Value::as_str).unwrap_or("");
    let right_table = map.get("right_table").and_then(Value::as_str).unwrap_or("");
    let left_field = map.get("left_field").and_then(Value::as_str).unwrap_or("");
    let right_field = map.get("right_field").and_then(Value::as_str).unwrap_or("");
    let left_alias = escape_name(aliases.get(left_table).ok_or_else(|| {
        PackagedDataError::new("Federation tables do not match the Hyper extract")
    })?)
    .map_err(|err| PackagedDataError::new(format!("Invalid SQL alias: {err}")))?;
    let right_alias = escape_name(aliases.get(right_table).ok_or_else(|| {
        PackagedDataError::new("Federation tables do not match the Hyper extract")
    })?)
    .map_err(|err| PackagedDataError::new(format!("Invalid SQL alias: {err}")))?;
    let escaped_left = escape_name(left_field)
        .map_err(|err| PackagedDataError::new(format!("Invalid SQL column: {err}")))?;
    let escaped_right = escape_name(right_field)
        .map_err(|err| PackagedDataError::new(format!("Invalid SQL column: {err}")))?;
    Ok(format!(
        "({left} {keyword} JOIN {right} ON {left_alias}.{escaped_left} = {right_alias}.{escaped_right})"
    ))
}

fn rename_batches(
    batches: Vec<RecordBatch>,
    headers: &[String],
    definitions: &[ColumnDefinition],
) -> Result<(SchemaRef, Vec<RecordBatch>), PackagedDataError> {
    if let Some(first) = batches.first() {
        let orig_schema = first.schema();
        if orig_schema.fields().len() != headers.len() {
            return Err(PackagedDataError::new(
                "Hyper query column count did not match projection",
            ));
        }
        let fields: Vec<Field> = orig_schema
            .fields()
            .iter()
            .zip(headers.iter())
            .map(|(field, name)| {
                Field::new(
                    name.clone(),
                    stored_type(field.data_type()),
                    field.is_nullable(),
                )
            })
            .collect();
        let renamed_schema = Arc::new(Schema::new(fields));
        let strict = CastOptions {
            safe: false,
            ..CastOptions::default()
        };
        let mut out = Vec::with_capacity(batches.len());
        for batch in batches {
            let columns = batch
                .columns()
                .iter()
                .zip(renamed_schema.fields())
                .map(|(column, field)| {
                    if column.data_type() == field.data_type() {
                        return Ok(Arc::clone(column));
                    }
                    cast_with_options(column, field.data_type(), &strict).map_err(|err| {
                        PackagedDataError::new(format!("Unsupported Hyper column value: {err}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let renamed = RecordBatch::try_new(Arc::clone(&renamed_schema), columns)
                .map_err(|err| PackagedDataError::new(format!("Arrow schema mismatch: {err}")))?;
            out.push(renamed);
        }
        return Ok((renamed_schema, out));
    }

    let fields: Vec<Field> = headers
        .iter()
        .zip(definitions.iter())
        .map(|(name, def)| {
            Field::new(
                name.clone(),
                stored_type(&sql_type_name_to_arrow(&def.type_name())),
                def.nullable,
            )
        })
        .collect();
    Ok((Arc::new(Schema::new(fields)), Vec::new()))
}

fn stored_type(source: &DataType) -> DataType {
    match source {
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32 => DataType::Int64,
        DataType::Float16 | DataType::Float32 => DataType::Float64,
        DataType::Date64 => DataType::Date32,
        DataType::LargeUtf8 | DataType::Utf8View => DataType::Utf8,
        DataType::Timestamp(_, zone) => {
            DataType::Timestamp(TimeUnit::Microsecond, zone.as_ref().map(|_| "UTC".into()))
        }
        other => other.clone(),
    }
}

fn decimal_type(type_name: &str) -> Option<DataType> {
    let digits = type_name.strip_prefix("numeric(")?.strip_suffix(')')?;
    let (precision, scale) = digits.split_once(',')?;
    let precision: u8 = precision.trim().parse().ok()?;
    let scale: u8 = scale.trim().parse().ok()?;
    if !(1..=38).contains(&precision) || scale > precision {
        return None;
    }
    Some(DataType::Decimal128(precision, i8::try_from(scale).ok()?))
}

fn sql_type_name_to_arrow(type_name: &str) -> DataType {
    let lower = type_name.to_ascii_lowercase();
    if lower.contains("bool") {
        DataType::Boolean
    } else if lower.contains("smallint") {
        DataType::Int16
    } else if lower.contains("bigint") {
        DataType::Int64
    } else if lower.contains("integer") || lower == "int" {
        DataType::Int32
    } else if lower.contains("real") {
        DataType::Float32
    } else if lower.contains("double") {
        DataType::Float64
    } else if lower == "date" {
        DataType::Date32
    } else if lower.contains("timestamp")
        && (lower.contains("with time zone") || lower.contains("tz"))
    {
        DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
    } else if lower.contains("timestamp") {
        DataType::Timestamp(TimeUnit::Microsecond, None)
    } else if lower.contains("bytea") {
        DataType::Binary
    } else if let Some(decimal) = decimal_type(&lower) {
        decimal
    } else {
        DataType::Utf8
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn relationships_become_lookup_keys() {
        let graph = json!({
            "tag": "object-graph",
            "children": [{
                "tag": "relationships",
                "children": [{
                    "tag": "relationship",
                    "children": [
                        {
                            "tag": "expression",
                            "attrib": {"op": "="},
                            "children": [
                                {"tag": "expression", "attrib": {"op": "[Invoice]"}},
                                {"tag": "expression", "attrib": {"op": "[Ref]"}}
                            ]
                        },
                        {"tag": "first-end-point", "attrib": {"object-id": "Lines_A"}},
                        {"tag": "second-end-point", "attrib": {"object-id": "Flags_B"}}
                    ]
                }]
            }]
        });
        let rel_bindings = BTreeMap::from([
            (
                "Invoice".to_owned(),
                ("Lines_A".to_owned(), "id".to_owned()),
            ),
            ("Ref".to_owned(), ("Flags_B".to_owned(), "id".to_owned())),
        ]);
        let lookups = lookup_keys(&relationships(&graph, &rel_bindings), "Lines_A");
        assert_eq!(
            lookups,
            BTreeMap::from([(
                "Flags_B".to_owned(),
                ("Invoice".to_owned(), "Ref".to_owned())
            )])
        );

        let unbound = BTreeMap::from([(
            "Invoice".to_owned(),
            ("Lines_A".to_owned(), "id".to_owned()),
        )]);
        assert!(lookup_keys(&relationships(&graph, &unbound), "Lines_A").is_empty());
        assert!(lookup_keys(&relationships(&graph, &rel_bindings), "Third").is_empty());
    }

    #[test]
    fn the_table_that_every_relationship_touches_is_the_root() {
        let edge = |first: &str, second: &str| Relationship {
            tables: [first.to_owned(), second.to_owned()],
            keys: None,
            unique: [false, false],
        };
        let star = [edge("Map", "Orders"), edge("Orders", "People")];
        assert_eq!(relationship_root(&star, "Map"), "Orders");
        let pair = [edge("Dim", "Fact")];
        assert_eq!(relationship_root(&pair, "Fact"), "Fact");
        assert_eq!(relationship_root(&pair, "Dim"), "Dim");
        assert_eq!(relationship_root(&pair, "Other"), "Dim");
        for (unique, root) in [([true, false], "Fact"), ([true, true], "Dim")] {
            let marked = [Relationship {
                unique,
                ..edge("Dim", "Fact")
            }];
            assert_eq!(relationship_root(&marked, "Dim"), root);
        }
        let chain = [edge("A", "B"), edge("B", "C"), edge("C", "D")];
        assert_eq!(relationship_root(&chain, "A"), "A");
        assert_eq!(relationship_root(&[], "A"), "A");
    }

    #[test]
    fn row_ranges_cover_every_row_once_and_in_order() {
        assert_eq!(row_ranges(10, "r"), [""]);
        assert_eq!(
            row_ranges(65_537, "r"),
            [" WHERE r < 65536", " WHERE r >= 65536"]
        );
        assert_eq!(
            row_ranges(2_007_669, "r"),
            [
                " WHERE r < 524288",
                " WHERE r >= 524288 AND r < 1048576",
                " WHERE r >= 1048576 AND r < 1572864",
                " WHERE r >= 1572864",
            ]
        );
    }

    #[test]
    fn an_empty_extract_keeps_its_decimal_columns() {
        let headers = ["Price", "Total", "Name"].map(ToOwned::to_owned);
        let definitions = [
            ColumnDefinition::new("Price", "NUMERIC(18, 2)", true),
            ColumnDefinition::new("Total", "NUMERIC(38, 0)", false),
            ColumnDefinition::new("Name", "TEXT", true),
        ];
        let (schema, batches) = rename_batches(Vec::new(), &headers, &definitions).unwrap();
        assert!(batches.is_empty());
        let types: Vec<_> = schema
            .fields()
            .iter()
            .map(|field| (field.data_type().clone(), field.is_nullable()))
            .collect();
        assert_eq!(
            types,
            [
                (DataType::Decimal128(18, 2), true),
                (DataType::Decimal128(38, 0), false),
                (DataType::Utf8, true),
            ]
        );
        for name in [
            "NUMERIC",
            "NUMERIC(0, 0)",
            "NUMERIC(39, 2)",
            "NUMERIC(2, 3)",
        ] {
            assert_eq!(sql_type_name_to_arrow(name), DataType::Utf8);
        }
    }

    #[test]
    fn an_aware_moment_is_stored_in_utc() {
        for source in [
            DataType::Timestamp(TimeUnit::Nanosecond, Some("Z".into())),
            sql_type_name_to_arrow("TIMESTAMP WITH TIME ZONE"),
        ] {
            assert_eq!(
                stored_type(&source),
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
            );
        }
    }
}
