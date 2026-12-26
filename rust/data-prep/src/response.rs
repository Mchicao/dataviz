use crate::error::{PrepError, code, internal};
use crate::limits::MAX_RESPONSE_BYTES;
use crate::request::PhysicalType;
use crate::table::{Cell, Column, Table};
use crate::value::{SuggestedType, infer_type};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

#[derive(Serialize)]
struct SchemaField<'a> {
    name: &'a str,
    physical_type: PhysicalType,
    nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    precision: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scale: Option<u8>,
    suggested_type: SuggestedType,
}

struct RowView<'a> {
    columns: &'a [Column],
    row: &'a [Cell],
}

impl Serialize for RowView<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.columns.len()))?;
        for (column, cell) in self.columns.iter().zip(self.row) {
            map.serialize_entry(&column.name, cell)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct Output<'a> {
    schema: Vec<SchemaField<'a>>,
    row_count: usize,
    rows: Vec<RowView<'a>>,
    next_offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    csv_text: Option<String>,
}

fn suggest(table: &Table, index: usize) -> SuggestedType {
    let ty = &table.columns[index].ty;
    if ty.physical != PhysicalType::String {
        return SuggestedType::of(ty);
    }
    infer_type(table.rows.iter().filter_map(|row| row[index].as_deref()))
}

pub fn render(
    table: &Table,
    offset: usize,
    limit: usize,
    csv_text: Option<String>,
) -> Result<Vec<u8>, PrepError> {
    let row_count = table.rows.len();
    let start = offset.min(row_count);
    let end = start.saturating_add(limit).min(row_count);
    let schema = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| SchemaField {
            name: &column.name,
            physical_type: column.ty.physical,
            nullable: column.ty.nullable,
            precision: column.ty.precision,
            scale: column.ty.scale,
            suggested_type: suggest(table, index),
        })
        .collect();
    let rows = table.rows[start..end]
        .iter()
        .map(|row| RowView {
            columns: &table.columns,
            row,
        })
        .collect();
    let output = Output {
        schema,
        row_count,
        rows,
        next_offset: (end < row_count).then_some(end),
        csv_text,
    };
    let bytes = serde_json::to_vec(&output).map_err(|_| internal())?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(PrepError::new(
            code::OUTPUT_TOO_LARGE,
            "The response would exceed the output budget.",
        ));
    }
    Ok(bytes)
}
