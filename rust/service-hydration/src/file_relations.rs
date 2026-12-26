use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use calamine::{Data, Reader, open_workbook_auto};
use dataviz_pycompat::casefold;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::excel_tables::{cell_to_display_string, normalized_table_name, sheet_columns};
use crate::materialize::{MemberRoot, column_datatypes};
use crate::model::{PackagedDataError, UNMATCHED_ROWS, left_out_rows};
use crate::source_ast::SourceNode;
use crate::table::{ColumnData, TypedTable, federate_tables};
use crate::text_table::{TextFormat, coerce_text, read_text_rows};

const MAX_HEADER_ROWS: usize = 100;
const MAX_FILES: usize = 1_000;
const ROOT: &str = "\0root";
const TABLE_NAME: &str = "Table Name";

#[derive(Deserialize)]
struct Files {
    tables: Vec<FileTable>,
    root: Map<String, Value>,
    #[serde(default)]
    lookups: Vec<Lookup>,
}

#[derive(Deserialize)]
struct Lookup {
    table: String,
    left: String,
    right: String,
}

#[derive(Deserialize)]
struct FileTable {
    name: String,
    parts: Vec<FilePart>,
    #[serde(default)]
    united: Vec<(String, String)>,
    #[serde(default)]
    pivot: Option<Pivot>,
}

#[derive(Deserialize)]
struct FilePart {
    name: String,
    file: String,
    #[serde(default)]
    sheet: Option<String>,
    #[serde(default)]
    text: Option<TextFormat>,
    columns: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Pivot {
    names: String,
    names_type: String,
    values: String,
    labels: Vec<String>,
    fields: Vec<String>,
}

pub(crate) struct FileRows {
    pub table: TypedTable,
    pub omitted: Vec<String>,
}

fn refused(message: impl Into<String>) -> PackagedDataError {
    PackagedDataError::new(message)
}

fn row_limit(name: &str) -> PackagedDataError {
    PackagedDataError::size_limit(format!("Datasource '{name}' exceeds the row limit"))
}

pub(crate) fn is_file_relation(federation: Option<&Map<String, Value>>) -> bool {
    federation.is_some_and(|spec| spec.get("kind").and_then(Value::as_str) == Some("files"))
}

pub(crate) fn load_file_relation(
    datasource: &SourceNode,
    federation: &Map<String, Value>,
    root: &MemberRoot,
    max_rows: usize,
) -> Result<FileRows, PackagedDataError> {
    let files = Files::deserialize(federation)
        .map_err(|_| refused("The description of the packaged files is not valid"))?;
    if files
        .tables
        .iter()
        .map(|table| table.parts.len())
        .sum::<usize>()
        > MAX_FILES
    {
        return Err(refused("The datasource reads too many files"));
    }
    let context = Context {
        name: &datasource.name,
        types: column_datatypes(Some(datasource)),
        root,
        max_rows,
    };
    let mut frames = BTreeMap::new();
    for table in &files.tables {
        let frame = context.table(table)?;
        if frames.insert(table.name.clone(), frame).is_some() {
            return Err(refused("The datasource repeats a table name"));
        }
    }
    let mut current = federate_tables(&frames, Some(&files.root), Some(max_rows))?;
    let mut omitted = Vec::new();
    for lookup in &files.lookups {
        let frame = frames
            .remove(&lookup.table)
            .ok_or_else(|| refused("A related table is missing"))?;
        let unique_key = frame
            .column_index(&lookup.right)
            .filter(|index| has_unique_keys(&frame.data[*index]));
        let (Some(key), Some(_)) = (unique_key, current.column_index(&lookup.left)) else {
            omitted.extend(frame.columns);
            continue;
        };
        let key = current.columns.len() + key;
        let related_rows = frame.row_count;
        let spec = json!({
            "kind": "join",
            "join": "left",
            "left": {"kind": "table", "name": ROOT},
            "right": {"kind": "table", "name": lookup.table},
            "left_table": ROOT,
            "left_field": lookup.left,
            "right_table": lookup.table,
            "right_field": lookup.right,
        });
        let sides = BTreeMap::from([(ROOT.to_owned(), current), (lookup.table.clone(), frame)]);
        current = federate_tables(&sides, spec.as_object(), Some(max_rows))?;
        if distinct_keys(&current.data[key]) < related_rows {
            omitted.push(left_out_rows(&lookup.table, UNMATCHED_ROWS));
        }
    }
    Ok(FileRows {
        table: current,
        omitted,
    })
}

fn has_unique_keys(keys: &ColumnData) -> bool {
    let mut seen = std::collections::HashSet::new();
    (0..keys.len())
        .filter_map(|row| keys.key_at(row))
        .all(|key| seen.insert(key))
}

fn distinct_keys(keys: &ColumnData) -> usize {
    (0..keys.len())
        .filter_map(|row| keys.key_at(row))
        .collect::<std::collections::HashSet<_>>()
        .len()
}

struct Context<'a> {
    name: &'a str,
    types: BTreeMap<String, String>,
    root: &'a MemberRoot,
    max_rows: usize,
}

impl Context<'_> {
    fn table(&self, table: &FileTable) -> Result<TypedTable, PackagedDataError> {
        let mut rows = 0usize;
        let mut parts = Vec::with_capacity(table.parts.len());
        for part in &table.parts {
            let frame = self.part(part, table.pivot.is_some())?;
            rows = rows.saturating_add(frame.row_count);
            if rows > self.max_rows {
                return Err(row_limit(self.name));
            }
            parts.push((part.name.as_str(), frame));
        }
        let frame = if table.united.is_empty() {
            match parts.pop() {
                Some((_, frame)) if parts.is_empty() => frame,
                _ => return Err(refused("The datasource has a table without a file")),
            }
        } else {
            unite(&table.united, &parts)?
        };
        match &table.pivot {
            Some(pivot) => self.pivot(frame, pivot),
            None => Ok(frame),
        }
    }

    fn part(&self, part: &FilePart, is_pivoted: bool) -> Result<TypedTable, PackagedDataError> {
        let path = self
            .root
            .resolve(&part.file)?
            .ok_or_else(|| refused("A packaged file is missing"))?;
        match (&part.text, &part.sheet) {
            (Some(format), _) => self.text(part, format, &path, is_pivoted),
            (None, Some(sheet)) => self.sheet(part, sheet, &path),
            (None, None) => Err(refused("A packaged file has no format")),
        }
    }

    fn text(
        &self,
        part: &FilePart,
        format: &TextFormat,
        path: &Path,
        is_pivoted: bool,
    ) -> Result<TypedTable, PackagedDataError> {
        let rows = read_text_rows(path, format, self.max_rows.saturating_add(1))?;
        let (headers, rows) = match rows.split_first() {
            Some((headers, rest)) if format.header => (headers.as_slice(), rest),
            _ => (&[][..], rows.as_slice()),
        };
        if rows.len() > self.max_rows {
            return Err(row_limit(self.name));
        }
        let declared = if part.columns.is_empty() {
            headers
                .iter()
                .map(|header| (header.trim().to_owned(), String::new()))
                .collect()
        } else {
            part.columns.clone()
        };
        let positions = text_positions(headers, &declared, format.header)
            .ok_or_else(|| refused("A packaged file does not have the expected columns"))?;
        let mut columns = Vec::new();
        let mut data = Vec::new();
        for ((name, datatype), at) in declared.iter().zip(positions) {
            let values: Vec<Option<&str>> = rows
                .iter()
                .map(|row| row.get(at).map(String::as_str))
                .collect();
            let datatype = match self.types.get(name) {
                Some(datatype) if !is_pivoted => datatype,
                _ => datatype,
            };
            data.push(coerce_text(&values, datatype, &format.locale));
            columns.push(name.clone());
        }
        Ok(TypedTable::new(columns, data, rows.len()))
    }

    fn sheet(
        &self,
        part: &FilePart,
        sheet: &str,
        path: &Path,
    ) -> Result<TypedTable, PackagedDataError> {
        let mut workbook = open_workbook_auto(path)
            .map_err(|err| refused(format!("Failed to open Excel workbook: {err}")))?;
        let wanted = normalized_table_name(sheet);
        let found = workbook
            .sheet_names()
            .into_iter()
            .find(|name| normalized_table_name(name) == wanted)
            .ok_or_else(|| refused("A packaged workbook does not have the expected sheet"))?;
        let range = workbook
            .worksheet_range(&found)
            .map_err(|err| refused(format!("Failed to read sheet '{found}': {err}")))?;
        let rows: Vec<&[Data]> = range.rows().collect();
        let (first, positions) = header_row(&rows, &part.columns)
            .ok_or_else(|| refused("A packaged workbook does not have the expected columns"))?;
        let rows = &rows[first + 1..];
        if rows.len() > self.max_rows {
            return Err(row_limit(self.name));
        }
        let data = sheet_columns(rows, &positions)?;
        let columns = part.columns.iter().map(|(name, _)| name.clone()).collect();
        Ok(TypedTable::new(columns, data, rows.len()))
    }

    fn pivot(&self, table: TypedTable, pivot: &Pivot) -> Result<TypedTable, PackagedDataError> {
        let width = pivot.fields.len();
        if width == 0 || width != pivot.labels.len() {
            return Err(refused("A pivot does not name its columns"));
        }
        let sources = pivot
            .fields
            .iter()
            .map(|field| table.column_index(field).map(|at| &table.data[at]))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refused("A pivot uses a column that is missing"))?;
        let rows = table.row_count.saturating_mul(width);
        if rows > self.max_rows {
            return Err(row_limit(self.name));
        }
        let repeated: Vec<Option<usize>> = (0..rows).map(|row| Some(row / width)).collect();
        let is_kept = |name: &&String| !pivot.fields.contains(name);
        let mut columns: Vec<String> = table.columns.iter().filter(is_kept).cloned().collect();
        let mut data: Vec<ColumnData> = columns
            .iter()
            .filter_map(|name| table.column_index(name))
            .map(|at| table.data[at].gather(&repeated))
            .collect();
        let labels: Vec<Option<&str>> = (0..rows)
            .map(|row| Some(pivot.labels[row % width].as_str()))
            .collect();
        columns.push(pivot.names.clone());
        data.push(coerce_text(&labels, &pivot.names_type, ""));
        columns.push(pivot.values.clone());
        data.push(stacked(
            &sources,
            &(0..rows)
                .map(|row| (row % width, row / width))
                .collect::<Vec<_>>(),
        )?);
        Ok(TypedTable::new(columns, data, rows))
    }
}

fn is_named(found: &str, declared: &str) -> bool {
    let comparable = |name: &str| casefold(&name.trim().replace('.', "#"));
    comparable(found) == comparable(declared)
}

fn named_positions(
    shown: &[String],
    columns: &[(String, String)],
) -> impl Iterator<Item = Option<usize>> {
    let mut used = BTreeSet::new();
    columns.iter().map(move |(name, _)| {
        let at = (0..shown.len()).find(|at| !used.contains(at) && is_named(&shown[*at], name))?;
        used.insert(at);
        Some(at)
    })
}

fn text_positions(
    headers: &[String],
    columns: &[(String, String)],
    has_header: bool,
) -> Option<Vec<usize>> {
    let named: Vec<Option<usize>> = named_positions(headers, columns).collect();
    let used: BTreeSet<usize> = named.iter().flatten().copied().collect();
    let is_positional = !has_header || headers.len() == columns.len();
    named
        .into_iter()
        .enumerate()
        .map(|(position, at)| {
            at.or_else(|| (is_positional && !used.contains(&position)).then_some(position))
        })
        .collect()
}

fn header_row(rows: &[&[Data]], columns: &[(String, String)]) -> Option<(usize, Vec<usize>)> {
    if columns.is_empty() {
        return None;
    }
    rows.iter()
        .take(MAX_HEADER_ROWS)
        .enumerate()
        .find_map(|(index, row)| {
            let shown: Vec<String> = row.iter().map(cell_to_display_string).collect();
            named_positions(&shown, columns)
                .collect::<Option<Vec<_>>>()
                .map(|positions| (index, positions))
        })
}

fn unite(
    columns: &[(String, String)],
    parts: &[(&str, TypedTable)],
) -> Result<TypedTable, PackagedDataError> {
    let picks: Vec<(usize, usize)> = parts
        .iter()
        .enumerate()
        .flat_map(|(part, (_, table))| (0..table.row_count).map(move |row| (part, row)))
        .collect();
    let mut data = Vec::with_capacity(columns.len());
    for (name, _) in columns {
        let sources: Vec<Option<&ColumnData>> = parts
            .iter()
            .map(|(_, table)| table.column_index(name).map(|at| &table.data[at]))
            .collect();
        if name == TABLE_NAME && sources.iter().all(Option::is_none) {
            data.push(ColumnData::Utf8(
                picks
                    .iter()
                    .map(|(part, _)| Some(parts[*part].0.to_owned()))
                    .collect(),
            ));
            continue;
        }
        let empty: Vec<ColumnData> = parts
            .iter()
            .map(|(_, table)| ColumnData::Null(table.row_count))
            .collect();
        let sources: Vec<&ColumnData> = sources
            .into_iter()
            .zip(&empty)
            .map(|(source, empty)| source.unwrap_or(empty))
            .collect();
        data.push(stacked(&sources, &picks)?);
    }
    let names = columns.iter().map(|(name, _)| name.clone()).collect();
    Ok(TypedTable::new(names, data, picks.len()))
}

fn stacked(
    sources: &[&ColumnData],
    picks: &[(usize, usize)],
) -> Result<ColumnData, PackagedDataError> {
    macro_rules! gathered {
        ($kind:ident, $($from:ident => $convert:expr),+) => {
            ColumnData::$kind(
                picks
                    .iter()
                    .map(|&(source, row)| match sources[source] {
                        $(ColumnData::$from(values) => values[row].as_ref().map($convert),)+
                        _ => None,
                    })
                    .collect(),
            )
        };
    }
    let kinds: BTreeSet<u8> = sources
        .iter()
        .filter_map(|source| match source {
            ColumnData::Null(_) => None,
            ColumnData::Bool(_) => Some(0),
            ColumnData::Int64(_) => Some(1),
            ColumnData::Float64(_) => Some(2),
            ColumnData::Utf8(_) => Some(3),
            ColumnData::Date32(_) => Some(4),
            ColumnData::TimestampMicros(_) => Some(5),
        })
        .collect();
    Ok(match kinds.into_iter().collect::<Vec<_>>().as_slice() {
        [] => ColumnData::Null(picks.len()),
        [0] => gathered!(Bool, Bool => |value| *value),
        [1] => gathered!(Int64, Int64 => |value| *value),
        [2] | [1, 2] => {
            gathered!(Float64, Float64 => |value| *value, Int64 => |value| *value as f64)
        }
        [3] => gathered!(Utf8, Utf8 => String::clone),
        [4] => gathered!(Date32, Date32 => |value| *value),
        [5] => gathered!(TimestampMicros, TimestampMicros => |value| *value),
        _ => return Err(refused("The united columns have different types")),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn part(name: &str) -> Value {
        json!({
            "name": name,
            "file": name,
            "columns": [["Id", "integer"], ["Qty", "integer"]],
            "text": {"separator": "\t", "charset": "", "locale": "en_US", "header": true},
        })
    }

    fn load(federation: &Value, max_rows: usize) -> Result<FileRows, PackagedDataError> {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("one.txt"), "Id\tQty\n1\t1,000\n2\t5\n").unwrap();
        std::fs::write(root.path().join("two.txt"), "Id\tQty\n1\t7\n1\t8\n").unwrap();
        std::fs::write(
            root.path().join("wide.txt"),
            "Id\tA\tB\n1\t10\t20\n2\t30\t40\n",
        )
        .unwrap();
        std::fs::write(root.path().join("moved.txt"), "B\tA\n1\t2\n").unwrap();
        let datasource: SourceNode =
            serde_json::from_value(json!({"node_id": "d", "kind": "datasource", "name": "D"}))
                .unwrap();
        load_file_relation(
            &datasource,
            federation.as_object().unwrap(),
            &MemberRoot::new(root.path()).unwrap(),
            max_rows,
        )
    }

    fn table(name: &str) -> Value {
        json!({"kind": "table", "name": name})
    }

    fn whole(table: &TypedTable, column: usize) -> Vec<Option<i64>> {
        match &table.data[column] {
            ColumnData::Int64(values) => values.clone(),
            other => panic!("whole numbers, not {other:?}"),
        }
    }

    fn with_columns(name: &str, columns: Value) -> Value {
        let mut part = part(name);
        part["columns"] = columns;
        json!({
            "kind": "files",
            "tables": [{"name": "t", "parts": [part]}],
            "root": table("t"),
        })
    }

    #[test]
    fn each_declared_column_reads_its_own_position() {
        let found = |headers: &[&str], names: &[&str], has_header: bool| {
            let headers: Vec<String> = headers.iter().map(|&name| name.to_owned()).collect();
            let columns: Vec<(String, String)> = names
                .iter()
                .map(|&name| (name.to_owned(), String::new()))
                .collect();
            text_positions(&headers, &columns, has_header)
        };
        assert_eq!(found(&["B", "A"], &["A", "B"], true), Some(vec![1, 0]));
        assert_eq!(found(&["X", "B"], &["A", "B"], true), Some(vec![0, 1]));
        assert_eq!(found(&["A", "A"], &["A", "A1"], true), Some(vec![0, 1]));
        assert_eq!(found(&["A", "A"], &["A", "A"], true), Some(vec![0, 1]));
        assert_eq!(found(&["A", "B"], &["B"], true), Some(vec![1]));
        assert_eq!(found(&[], &["A", "B"], false), Some(vec![0, 1]));
        assert_eq!(found(&["B", "C"], &["A", "B"], true), None);
        assert_eq!(found(&["A", "A", "A1"], &["A", "A1", "A11"], true), None);
        assert_eq!(found(&["A", "B"], &["C"], true), None);

        let moved = with_columns("moved.txt", json!([["A", "integer"], ["B", "integer"]]));
        let rows = load(&moved, 10).unwrap().table;
        assert_eq!(rows.columns, ["A", "B"]);
        assert_eq!([whole(&rows, 0), whole(&rows, 1)], [[Some(2)], [Some(1)]]);
        let shared = with_columns("moved.txt", json!([["X", "integer"], ["B", "integer"]]));
        let Err(refusal) = load(&shared, 10) else {
            panic!("a column is never read twice");
        };
        assert_eq!(
            refusal.message,
            "A packaged file does not have the expected columns"
        );
    }

    #[test]
    fn packaged_files_are_united_pivoted_crossed_and_looked_up() {
        let united = json!({
            "kind": "files",
            "tables": [{
                "name": "u",
                "parts": [part("one.txt"), part("two.txt")],
                "united": [["Id", "integer"], ["Qty", "integer"], ["Table Name", "string"]],
            }],
            "root": table("u"),
        });
        let rows = load(&united, 10).unwrap().table;
        assert_eq!(rows.columns, ["Id", "Qty", "Table Name"]);
        assert!(matches!(
            &rows.data[1],
            ColumnData::Int64(values) if *values == [Some(1000), Some(5), Some(7), Some(8)]
        ));
        assert!(matches!(
            &rows.data[2],
            ColumnData::Utf8(values) if values[3].as_deref() == Some("two.txt")
        ));
        let Err(limited) = load(&united, 3) else {
            panic!("the row limit applies");
        };
        assert!(limited.message.contains("row limit"));

        let mut wide = part("wide.txt");
        wide["columns"] = json!([["Id", "integer"], ["A", "integer"], ["B", "integer"]]);
        let pivoted = json!({
            "kind": "files",
            "tables": [{
                "name": "p",
                "parts": [wide],
                "pivot": {
                    "names": "Kind",
                    "names_type": "string",
                    "values": "Value",
                    "labels": ["first", "second"],
                    "fields": ["A", "B"],
                },
            }],
            "root": table("p"),
        });
        let rows = load(&pivoted, 10).unwrap().table;
        assert_eq!(rows.columns, ["Id", "Kind", "Value"]);
        assert_eq!(whole(&rows, 0), [Some(1), Some(1), Some(2), Some(2)]);
        assert!(matches!(
            &rows.data[1],
            ColumnData::Utf8(values)
                if values.iter().flatten().eq(["first", "second", "first", "second"])
        ));
        assert_eq!(whole(&rows, 2), [Some(10), Some(20), Some(30), Some(40)]);

        let tables = json!([
            {"name": "a", "parts": [part("one.txt")]},
            {"name": "b", "parts": [part("two.txt")]},
        ]);
        let crossed = json!({
            "kind": "files",
            "tables": tables,
            "root": {"kind": "join", "join": "cross", "left": table("a"), "right": table("b")},
        });
        let rows = load(&crossed, 10).unwrap().table;
        assert_eq!(rows.columns, ["Id", "Qty", "Id (b)", "Qty (b)"]);
        assert_eq!(whole(&rows, 1), [Some(1000), Some(1000), Some(5), Some(5)]);
        assert_eq!(whole(&rows, 3), [Some(7), Some(8), Some(7), Some(8)]);
        assert!(load(&crossed, 3).is_err());

        let related = |root: &str, lookup: &str| {
            json!({
                "kind": "files",
                "tables": tables,
                "root": table(root),
                "lookups": [{"table": lookup, "left": "Id", "right": "Id"}],
            })
        };
        let repeated = load(&related("a", "b"), 10).unwrap();
        assert_eq!(repeated.table.columns, ["Id", "Qty"]);
        assert_eq!(whole(&repeated.table, 1), [Some(1000), Some(5)]);
        assert_eq!(repeated.omitted, ["Id", "Qty"]);
        let unique = load(&related("b", "a"), 10).unwrap();
        assert_eq!(unique.table.columns, ["Id", "Qty", "Id (a)", "Qty (a)"]);
        assert_eq!(whole(&unique.table, 1), [Some(7), Some(8)]);
        assert_eq!(whole(&unique.table, 2), [Some(1), Some(1)]);
        assert_eq!(whole(&unique.table, 3), [Some(1000), Some(1000)]);
        assert_eq!(unique.omitted, ["[a].[unmatched rows]"]);
    }
}
