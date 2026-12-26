use crate::error::code;
use crate::error::{
    PrepError, column_limit, duplicate_column, internal, invalid_column_name, invalid_csv,
    memory_limit, row_limit, unknown_column,
};
use crate::limits::{MAX_COLUMNS, MAX_ROWS};
use crate::value::{ColumnType, valid_name};
use std::collections::HashSet;
use std::mem::size_of;

pub type Cell = Option<String>;
pub type Row = Vec<Cell>;

pub const CELL_OVERHEAD: usize = size_of::<Cell>();
pub const ROW_OVERHEAD: usize = size_of::<Row>();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub ty: ColumnType,
}

impl Column {
    pub fn string(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ty: ColumnType::STRING,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

pub fn cell_bytes(cell: &Cell) -> usize {
    CELL_OVERHEAD + cell.as_ref().map_or(0, String::len)
}

pub fn row_bytes(row: &[Cell]) -> usize {
    ROW_OVERHEAD + row.iter().map(cell_bytes).sum::<usize>()
}

impl Table {
    pub fn index_of(&self, name: &str) -> Result<usize, PrepError> {
        self.columns
            .iter()
            .position(|column| column.name == name)
            .ok_or_else(unknown_column)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.columns.iter().any(|column| column.name == name)
    }

    pub fn schema_bytes(&self) -> usize {
        self.columns
            .iter()
            .map(|column| size_of::<Column>() + column.name.len())
            .sum()
    }

    pub fn text_bytes(&self) -> usize {
        self.rows
            .iter()
            .flat_map(|row| row.iter())
            .map(|cell| cell.as_ref().map_or(0, String::len))
            .sum()
    }

    pub fn estimated_bytes(&self) -> usize {
        self.schema_bytes() + self.rows.iter().map(|row| row_bytes(row)).sum::<usize>()
    }

    pub fn check_shape(&self, byte_budget: usize) -> Result<(), PrepError> {
        if self.columns.is_empty() {
            return Err(PrepError::new(
                code::INVALID_STEP,
                "A table must keep at least one column.",
            ));
        }
        if self.columns.len() > MAX_COLUMNS {
            return Err(column_limit());
        }
        if self.rows.len() > MAX_ROWS {
            return Err(row_limit());
        }
        if self.estimated_bytes() > byte_budget {
            return Err(memory_limit());
        }
        Ok(())
    }
}

pub fn parse_csv(text: &str, byte_budget: usize) -> Result<Table, PrepError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(false)
        .from_reader(text.as_bytes());
    let mut records = reader.records();
    let header = match records.next() {
        Some(Ok(record)) => record,
        Some(Err(_)) => return Err(invalid_csv()),
        None => {
            return Err(PrepError::new(
                code::INVALID_CSV,
                "The CSV text has no header row.",
            ));
        }
    };
    if header.len() > MAX_COLUMNS {
        return Err(column_limit());
    }
    let mut names = HashSet::with_capacity(header.len());
    let mut columns = Vec::with_capacity(header.len());
    for name in header.iter() {
        if !valid_name(name) {
            return Err(invalid_column_name());
        }
        if !names.insert(name) {
            return Err(duplicate_column());
        }
        columns.push(Column::string(name));
    }
    let mut table = Table {
        columns,
        rows: Vec::new(),
    };
    let mut bytes = table.schema_bytes();
    for record in records {
        let record = record.map_err(|_| invalid_csv())?;
        if table.rows.len() >= MAX_ROWS {
            return Err(row_limit());
        }
        let row: Row = record
            .iter()
            .map(|field| (!field.is_empty()).then(|| field.to_owned()))
            .collect();
        bytes = bytes.saturating_add(row_bytes(&row));
        if bytes > byte_budget {
            return Err(memory_limit());
        }
        table.rows.push(row);
    }
    Ok(table)
}

pub fn write_csv(table: &Table, max_bytes: usize) -> Result<String, PrepError> {
    let too_large = || {
        PrepError::new(
            code::OUTPUT_TOO_LARGE,
            "The transformed CSV would exceed 8 MiB.",
        )
    };
    let mut writer = csv::WriterBuilder::new().from_writer(Vec::new());
    writer
        .write_record(table.columns.iter().map(|column| column.name.as_str()))
        .map_err(|_| internal())?;
    for row in &table.rows {
        writer
            .write_record(row.iter().map(|cell| cell.as_deref().unwrap_or("")))
            .map_err(|_| internal())?;
        if writer.get_ref().len() > max_bytes {
            return Err(too_large());
        }
    }
    let bytes = writer.into_inner().map_err(|_| internal())?;
    if bytes.len() > max_bytes {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|_| internal())
}
