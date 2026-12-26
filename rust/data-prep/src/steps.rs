use crate::error::{
    PrepError, arithmetic_overflow, code, column_limit, conversion_failed, duplicate_column,
    invalid_column_name, invalid_step, memory_limit, null_violation, row_limit, type_mismatch,
    unknown_table,
};
use crate::limits::{
    MAX_COLUMNS, MAX_DECIMAL_PRECISION, MAX_ROWS, MAX_WORKING_BYTES, MIN_DIVIDE_SCALE,
};
use crate::request::{ArithmeticOperator, FilterOperator, JoinHow, PhysicalType, Step};
use crate::table::{
    CELL_OVERHEAD, Cell, Column, ROW_OVERHEAD, Row, Table, cell_bytes, parse_csv, row_bytes,
};
use crate::value::{
    ColumnType, Decimal, TypedValue, canonicalize, compare_typed, parse_decimal_parts, parse_int64,
    typed_value, valid_name,
};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::mem;

pub struct Sources<'a> {
    entries: &'a [(String, String)],
    parsed: Vec<Option<Table>>,
    bytes: usize,
}

impl<'a> Sources<'a> {
    pub fn new(entries: &'a [(String, String)]) -> Self {
        Self {
            entries,
            parsed: std::iter::repeat_with(|| None)
                .take(entries.len())
                .collect(),
            bytes: 0,
        }
    }

    pub fn available(&self) -> usize {
        MAX_WORKING_BYTES.saturating_sub(self.bytes)
    }

    fn load(&mut self, alias: &str, current_bytes: usize) -> Result<(&Table, usize), PrepError> {
        let position = self
            .entries
            .iter()
            .position(|(name, _)| name == alias)
            .ok_or_else(unknown_table)?;
        if self.parsed[position].is_none() {
            let budget = MAX_WORKING_BYTES.saturating_sub(current_bytes.saturating_add(self.bytes));
            let table = parse_csv(&self.entries[position].1, budget)?;
            self.bytes = self.bytes.saturating_add(table.estimated_bytes());
            self.parsed[position] = Some(table);
        }
        let available = MAX_WORKING_BYTES.saturating_sub(self.bytes);
        let table = self.parsed[position].as_ref().ok_or_else(unknown_table)?;
        Ok((table, available))
    }
}

pub fn run_steps(
    mut table: Table,
    steps: &[Step],
    sources: &mut Sources<'_>,
) -> Result<Table, PrepError> {
    for (index, step) in steps.iter().enumerate() {
        table = apply(table, step, sources).map_err(|error| error.at_step(index))?;
        table
            .check_shape(sources.available())
            .map_err(|error| error.at_step(index))?;
    }
    Ok(table)
}

fn apply(table: Table, step: &Step, sources: &mut Sources<'_>) -> Result<Table, PrepError> {
    let limit = sources.available();
    match step {
        Step::Rename { column, to } => rename(table, column, to),
        Step::Remove { columns } => remove(table, columns),
        Step::Select { columns } => select(table, columns),
        Step::Deduplicate { columns } => deduplicate(table, columns),
        Step::Filter {
            column,
            operator,
            value,
        } => filter(table, column, *operator, value.as_deref()),
        Step::Replace { column, from, to } => replace(table, column, from, to, limit),
        Step::Split {
            column,
            delimiter,
            into,
        } => split(table, column, delimiter, into, limit),
        Step::Combine {
            columns,
            delimiter,
            to,
        } => combine(table, columns, delimiter, to, limit),
        Step::ChangeType {
            column,
            physical_type,
            nullable,
            precision,
            scale,
        } => {
            let (precision, scale) = match (physical_type, precision, scale) {
                (PhysicalType::Decimal, None, None) => decimal_shape(&table, column)?,
                _ => (*precision, *scale),
            };
            let ty = column_type(*physical_type, nullable.unwrap_or(true), precision, scale)?;
            change_type(table, column, ty)
        }
        Step::Trim { column } => trim(table, column),
        Step::Skip { count } => Ok(skip(table, *count)),
        Step::Append { table: alias } => append(table, alias, sources),
        Step::Join {
            table: alias,
            left_on,
            right_on,
            how,
        } => join(table, alias, left_on, right_on, *how, sources),
        Step::Unpivot {
            columns,
            attribute,
            value,
        } => unpivot(table, columns, attribute, value, limit),
        Step::Pivot {
            column,
            values_from,
        } => pivot(table, column, values_from, limit),
        Step::Calculate {
            left,
            right,
            operator,
            to,
        } => calculate(table, left, right, *operator, to),
        Step::Sort { column, descending } => sort(table, column, descending.unwrap_or(false)),
    }
}

fn ensure_budget(estimate: usize, limit: usize) -> Result<(), PrepError> {
    if estimate > limit {
        Err(memory_limit())
    } else {
        Ok(())
    }
}

fn require_new_name(table: &Table, name: &str) -> Result<(), PrepError> {
    if !valid_name(name) {
        return Err(invalid_column_name());
    }
    if table.contains(name) {
        return Err(duplicate_column());
    }
    Ok(())
}

fn require_string(table: &Table, index: usize) -> Result<(), PrepError> {
    if table.columns[index].ty.physical == PhysicalType::String {
        Ok(())
    } else {
        Err(type_mismatch())
    }
}

fn resolve_columns(table: &Table, names: &[String]) -> Result<Vec<usize>, PrepError> {
    let mut indices: Vec<usize> = Vec::with_capacity(names.len().min(table.columns.len()));
    for name in names {
        let index = table.index_of(name)?;
        if indices.contains(&index) {
            return Err(invalid_step("A column is listed more than once."));
        }
        indices.push(index);
    }
    Ok(indices)
}

fn require_columns(table: &Table, names: &[String]) -> Result<Vec<usize>, PrepError> {
    if names.is_empty() {
        return Err(invalid_step("At least one column is required."));
    }
    resolve_columns(table, names)
}

fn project(mut table: Table, indices: &[usize]) -> Table {
    let columns = indices
        .iter()
        .map(|&index| table.columns[index].clone())
        .collect();
    let rows = mem::take(&mut table.rows)
        .into_iter()
        .map(|mut row| indices.iter().map(|&index| row[index].take()).collect())
        .collect();
    Table { columns, rows }
}

fn rename(mut table: Table, column: &str, to: &str) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    if column != to {
        require_new_name(&table, to)?;
        table.columns[index].name = to.to_owned();
    }
    Ok(table)
}

fn remove(table: Table, columns: &[String]) -> Result<Table, PrepError> {
    let removed = require_columns(&table, columns)?;
    let keep: Vec<usize> = (0..table.columns.len())
        .filter(|index| !removed.contains(index))
        .collect();
    if keep.is_empty() {
        return Err(invalid_step("A table must keep at least one column."));
    }
    Ok(project(table, &keep))
}

fn select(table: Table, columns: &[String]) -> Result<Table, PrepError> {
    let keep = require_columns(&table, columns)?;
    Ok(project(table, &keep))
}

fn deduplicate(mut table: Table, columns: &[String]) -> Result<Table, PrepError> {
    let indices: Vec<usize> = if columns.is_empty() {
        (0..table.columns.len()).collect()
    } else {
        resolve_columns(&table, columns)?
    };
    let keep: Vec<bool> = {
        let mut seen: HashSet<Vec<Option<&str>>> = HashSet::with_capacity(table.rows.len());
        table
            .rows
            .iter()
            .map(|row| seen.insert(indices.iter().map(|&index| row[index].as_deref()).collect()))
            .collect()
    };
    let mut flags = keep.into_iter();
    table.rows.retain(|_| flags.next().unwrap_or(false));
    Ok(table)
}

fn operator_accepts(operator: FilterOperator, ordering: Ordering) -> bool {
    match operator {
        FilterOperator::Eq => ordering == Ordering::Equal,
        FilterOperator::Ne => ordering != Ordering::Equal,
        FilterOperator::Gt => ordering == Ordering::Greater,
        FilterOperator::Gte => ordering != Ordering::Less,
        FilterOperator::Lt => ordering == Ordering::Less,
        FilterOperator::Lte => ordering != Ordering::Greater,
        FilterOperator::Contains | FilterOperator::IsNull | FilterOperator::NotNull => false,
    }
}

fn filter(
    mut table: Table,
    column: &str,
    operator: FilterOperator,
    value: Option<&str>,
) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    let physical = table.columns[index].ty.physical;
    let missing_value = || invalid_step("The filter operator requires a value.");
    match operator {
        FilterOperator::IsNull | FilterOperator::NotNull => {
            if value.is_some() {
                return Err(invalid_step("Null checks do not take a value."));
            }
            let keep_null = operator == FilterOperator::IsNull;
            table.rows.retain(|row| row[index].is_none() == keep_null);
        }
        FilterOperator::Contains => {
            let needle = value.ok_or_else(missing_value)?;
            require_string(&table, index)?;
            table.rows.retain(|row| {
                row[index]
                    .as_deref()
                    .is_some_and(|text| text.contains(needle))
            });
        }
        _ => {
            let raw = value.ok_or_else(missing_value)?;
            let target = typed_value(raw, physical).ok_or_else(|| {
                PrepError::new(
                    code::INVALID_FILTER_VALUE,
                    "The filter value does not match the column type.",
                )
            })?;
            table.rows.retain(|row| {
                row[index]
                    .as_deref()
                    .and_then(|text| typed_value(text, physical))
                    .is_some_and(|cell| operator_accepts(operator, compare_typed(&cell, &target)))
            });
        }
    }
    Ok(table)
}

fn replace(
    mut table: Table,
    column: &str,
    from: &str,
    to: &str,
    limit: usize,
) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    require_string(&table, index)?;
    if from.is_empty() {
        return Err(invalid_step("The text to replace must not be empty."));
    }
    let mut estimate = table.estimated_bytes();
    for row in &table.rows {
        if let Some(text) = row[index].as_deref() {
            let count = text.matches(from).count();
            estimate = estimate
                .saturating_add(count.saturating_mul(to.len()))
                .saturating_sub(count.saturating_mul(from.len()));
        }
    }
    ensure_budget(estimate, limit)?;
    for row in &mut table.rows {
        if let Some(text) = row[index].take() {
            let replaced = if text.contains(from) {
                text.replace(from, to)
            } else {
                text
            };
            row[index] = (!replaced.is_empty()).then_some(replaced);
        }
    }
    Ok(table)
}

fn split(
    mut table: Table,
    column: &str,
    delimiter: &str,
    into: &[String],
    limit: usize,
) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    require_string(&table, index)?;
    if delimiter.is_empty() {
        return Err(invalid_step("The delimiter must not be empty."));
    }
    if into.is_empty() {
        return Err(invalid_step("At least one output column is required."));
    }
    if table.columns.len() - 1 + into.len() > MAX_COLUMNS {
        return Err(column_limit());
    }
    for (position, name) in into.iter().enumerate() {
        if !valid_name(name) {
            return Err(invalid_column_name());
        }
        let collides = into[..position].contains(name)
            || table
                .columns
                .iter()
                .enumerate()
                .any(|(other, existing)| other != index && existing.name == *name);
        if collides {
            return Err(duplicate_column());
        }
    }
    let parts = into.len();
    let extra = (parts - 1)
        .saturating_mul(CELL_OVERHEAD)
        .saturating_mul(table.rows.len());
    ensure_budget(table.estimated_bytes().saturating_add(extra), limit)?;
    for row in &mut table.rows {
        let pieces: Row = match row[index].take() {
            Some(text) => {
                let mut pieces: Row = text
                    .splitn(parts, delimiter)
                    .map(|piece| (!piece.is_empty()).then(|| piece.to_owned()))
                    .collect();
                pieces.resize(parts, None);
                pieces
            }
            None => vec![None; parts],
        };
        row.splice(index..=index, pieces);
    }
    table
        .columns
        .splice(index..=index, into.iter().map(Column::string));
    Ok(table)
}

fn join_cells(row: &[Cell], sources: &[usize], delimiter: &str) -> Cell {
    let mut combined = String::new();
    let mut first = true;
    for value in sources.iter().filter_map(|&index| row[index].as_deref()) {
        if !first {
            combined.push_str(delimiter);
        }
        combined.push_str(value);
        first = false;
    }
    (!combined.is_empty()).then_some(combined)
}

fn combine(
    mut table: Table,
    columns: &[String],
    delimiter: &str,
    to: &str,
    limit: usize,
) -> Result<Table, PrepError> {
    let sources = require_columns(&table, columns)?;
    if !valid_name(to) {
        return Err(invalid_column_name());
    }
    let collides = table
        .columns
        .iter()
        .enumerate()
        .any(|(index, column)| !sources.contains(&index) && column.name == to);
    if collides {
        return Err(duplicate_column());
    }
    let added = table.rows.iter().fold(0_usize, |total, row| {
        let text: usize = sources
            .iter()
            .map(|&index| {
                row[index]
                    .as_ref()
                    .map_or(0, |value| value.len() + delimiter.len())
            })
            .sum();
        total.saturating_add(CELL_OVERHEAD + text)
    });
    ensure_budget(table.estimated_bytes().saturating_add(added), limit)?;
    let keep: Vec<usize> = (0..table.columns.len())
        .filter(|index| !sources.contains(index))
        .collect();
    let first = sources.iter().copied().min().unwrap_or(0);
    let position = keep.iter().filter(|&&index| index < first).count();
    let rows = mem::take(&mut table.rows)
        .into_iter()
        .map(|mut row| {
            let combined = join_cells(&row, &sources, delimiter);
            let mut next: Row = keep.iter().map(|&index| row[index].take()).collect();
            next.insert(position, combined);
            next
        })
        .collect();
    let mut next_columns: Vec<Column> = keep
        .iter()
        .map(|&index| table.columns[index].clone())
        .collect();
    next_columns.insert(position, Column::string(to));
    Ok(Table {
        columns: next_columns,
        rows,
    })
}

fn decimal_shape(table: &Table, column: &str) -> Result<(Option<u8>, Option<u8>), PrepError> {
    let index = table.index_of(column)?;
    let mut integer_digits = 0;
    let mut scale = 0;
    for text in table.rows.iter().filter_map(|row| row[index].as_deref()) {
        let parts = parse_decimal_parts(text).ok_or_else(conversion_failed)?;
        integer_digits = integer_digits.max(parts.integer.len());
        scale = scale.max(parts.fraction.len());
    }
    let precision = (integer_digits + scale).max(1);
    match (u8::try_from(precision), u8::try_from(scale)) {
        (Ok(precision), Ok(scale)) if precision <= MAX_DECIMAL_PRECISION => {
            Ok((Some(precision), Some(scale)))
        }
        _ => Err(conversion_failed()),
    }
}

fn column_type(
    physical: PhysicalType,
    nullable: bool,
    precision: Option<u8>,
    scale: Option<u8>,
) -> Result<ColumnType, PrepError> {
    match physical {
        PhysicalType::Decimal => {
            let (Some(precision), Some(scale)) = (precision, scale) else {
                return Err(invalid_step(
                    "Decimal types take precision and scale together.",
                ));
            };
            if !(1..=MAX_DECIMAL_PRECISION).contains(&precision) || scale > precision {
                return Err(invalid_step("Decimal precision or scale is out of range."));
            }
            Ok(ColumnType {
                physical,
                nullable,
                precision: Some(precision),
                scale: Some(scale),
            })
        }
        _ if precision.is_some() || scale.is_some() => {
            Err(invalid_step("Only decimal types take precision and scale."))
        }
        _ => Ok(ColumnType {
            physical,
            nullable,
            precision: None,
            scale: None,
        }),
    }
}

fn change_type(mut table: Table, column: &str, ty: ColumnType) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    let mut converted: Row = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        converted.push(match row[index].as_deref() {
            Some(text) => Some(canonicalize(text, &ty).ok_or_else(conversion_failed)?),
            None if ty.nullable => None,
            None => return Err(null_violation()),
        });
    }
    for (row, value) in table.rows.iter_mut().zip(converted) {
        row[index] = value;
    }
    table.columns[index].ty = ty;
    Ok(table)
}

fn trim(mut table: Table, column: &str) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    require_string(&table, index)?;
    for row in &mut table.rows {
        if let Some(text) = row[index].take() {
            let trimmed_len = text.trim().len();
            row[index] = if trimmed_len == 0 {
                None
            } else if trimmed_len == text.len() {
                Some(text)
            } else {
                Some(text.trim().to_owned())
            };
        }
    }
    Ok(table)
}

fn skip(mut table: Table, count: u64) -> Table {
    let count = usize::try_from(count)
        .unwrap_or(usize::MAX)
        .min(table.rows.len());
    table.rows.drain(..count);
    table
}

fn append(mut table: Table, alias: &str, sources: &mut Sources<'_>) -> Result<Table, PrepError> {
    let current = table.estimated_bytes();
    let (other, limit) = sources.load(alias, current)?;
    let mut targets = Vec::with_capacity(other.columns.len());
    let mut added = 0_usize;
    for column in &other.columns {
        match table
            .columns
            .iter()
            .position(|existing| existing.name == column.name)
        {
            Some(index) => targets.push(index),
            None => {
                targets.push(table.columns.len());
                table.columns.push(Column::string(column.name.as_str()));
                added += 1;
            }
        }
    }
    if table.columns.len() > MAX_COLUMNS {
        return Err(column_limit());
    }
    if table.rows.len().saturating_add(other.rows.len()) > MAX_ROWS {
        return Err(row_limit());
    }
    let width = table.columns.len();
    let estimate = current
        .saturating_add(
            table
                .rows
                .len()
                .saturating_mul(added)
                .saturating_mul(CELL_OVERHEAD),
        )
        .saturating_add(
            other
                .rows
                .len()
                .saturating_mul(ROW_OVERHEAD + width * CELL_OVERHEAD),
        )
        .saturating_add(other.text_bytes());
    ensure_budget(estimate, limit)?;
    let mut provided = vec![false; width];
    for &target in &targets {
        provided[target] = true;
    }
    let missing_required = table
        .columns
        .iter()
        .zip(&provided)
        .any(|(column, &given)| !given && !column.ty.nullable);
    if missing_required && !other.rows.is_empty() {
        return Err(null_violation());
    }
    for row in &mut table.rows {
        row.resize(width, None);
    }
    table.rows.reserve(other.rows.len());
    for source_row in &other.rows {
        let mut row: Row = vec![None; width];
        for (value, &target) in source_row.iter().zip(&targets) {
            let ty = &table.columns[target].ty;
            row[target] = match value {
                Some(text) => Some(canonicalize(text, ty).ok_or_else(conversion_failed)?),
                None if ty.nullable => None,
                None => return Err(null_violation()),
            };
        }
        table.rows.push(row);
    }
    Ok(table)
}

fn matching_rows<'a>(lookup: &'a HashMap<String, Vec<usize>>, key: Option<&str>) -> &'a [usize] {
    key.and_then(|key| lookup.get(key))
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn join(
    mut table: Table,
    alias: &str,
    left_on: &str,
    right_on: &str,
    how: JoinHow,
    sources: &mut Sources<'_>,
) -> Result<Table, PrepError> {
    let left_index = table.index_of(left_on)?;
    let (right, limit) = sources.load(alias, table.estimated_bytes())?;
    let right_index = right.index_of(right_on)?;
    let key_type = table.columns[left_index].ty;
    let mut lookup: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, row) in right.rows.iter().enumerate() {
        let key = row[right_index]
            .as_deref()
            .and_then(|text| canonicalize(text, &key_type));
        if let Some(key) = key {
            lookup.entry(key).or_default().push(position);
        }
    }
    let right_columns: Vec<usize> = (0..right.columns.len())
        .filter(|&index| index != right_index)
        .collect();
    let mut columns = table.columns.clone();
    for &index in &right_columns {
        let original = &right.columns[index].name;
        let name = if columns.iter().any(|column| column.name == *original) {
            format!("{alias}.{original}")
        } else {
            original.clone()
        };
        if !valid_name(&name) {
            return Err(invalid_column_name());
        }
        if columns.iter().any(|column| column.name == name) {
            return Err(duplicate_column());
        }
        columns.push(Column::string(name));
    }
    if columns.len() > MAX_COLUMNS {
        return Err(column_limit());
    }
    let right_bytes: Vec<usize> = right
        .rows
        .iter()
        .map(|row| {
            right_columns
                .iter()
                .map(|&index| cell_bytes(&row[index]))
                .sum()
        })
        .collect();
    let mut total_rows = 0_usize;
    let mut estimate = table.schema_bytes();
    for row in &table.rows {
        let found = matching_rows(&lookup, row[left_index].as_deref());
        let left_bytes = row_bytes(row);
        if found.is_empty() {
            if how == JoinHow::Left {
                total_rows += 1;
                estimate =
                    estimate.saturating_add(left_bytes + right_columns.len() * CELL_OVERHEAD);
            }
        } else {
            total_rows = total_rows.saturating_add(found.len());
            for &position in found {
                estimate = estimate.saturating_add(left_bytes + right_bytes[position]);
            }
        }
        if total_rows > MAX_ROWS {
            return Err(PrepError::new(
                code::ROW_LIMIT,
                "The join would exceed 100000 rows.",
            ));
        }
        ensure_budget(estimate, limit)?;
    }
    let width = columns.len();
    let mut rows: Vec<Row> = Vec::with_capacity(total_rows);
    for left_row in mem::take(&mut table.rows) {
        let found = matching_rows(&lookup, left_row[left_index].as_deref());
        if found.is_empty() {
            if how == JoinHow::Left {
                let mut row = left_row;
                row.resize(width, None);
                rows.push(row);
            }
            continue;
        }
        let last = found.len() - 1;
        let mut base = Some(left_row);
        for (position, &matched) in found.iter().enumerate() {
            let mut row = if position == last {
                base.take().unwrap_or_default()
            } else {
                base.clone().unwrap_or_default()
            };
            row.reserve(right_columns.len());
            row.extend(
                right_columns
                    .iter()
                    .map(|&index| right.rows[matched][index].clone()),
            );
            rows.push(row);
        }
    }
    Ok(Table { columns, rows })
}

fn unpivot(
    mut table: Table,
    columns: &[String],
    attribute: &str,
    value: &str,
    limit: usize,
) -> Result<Table, PrepError> {
    let pivoted = require_columns(&table, columns)?;
    let keep: Vec<usize> = (0..table.columns.len())
        .filter(|index| !pivoted.contains(index))
        .collect();
    for name in [attribute, value] {
        if !valid_name(name) {
            return Err(invalid_column_name());
        }
        if keep.iter().any(|&index| table.columns[index].name == name) {
            return Err(duplicate_column());
        }
    }
    if attribute == value {
        return Err(duplicate_column());
    }
    if keep.len() + 2 > MAX_COLUMNS {
        return Err(column_limit());
    }
    let first = table.columns[pivoted[0]].ty;
    let value_type = if pivoted
        .iter()
        .all(|&index| table.columns[index].ty.same_domain(&first))
    {
        ColumnType {
            nullable: true,
            ..first
        }
    } else {
        ColumnType::STRING
    };
    let mut total_rows = 0_usize;
    let mut estimate = table.schema_bytes();
    for row in &table.rows {
        let base = ROW_OVERHEAD
            + 2 * CELL_OVERHEAD
            + keep
                .iter()
                .map(|&index| cell_bytes(&row[index]))
                .sum::<usize>();
        for &index in &pivoted {
            if let Some(text) = row[index].as_deref() {
                total_rows += 1;
                estimate =
                    estimate.saturating_add(base + table.columns[index].name.len() + text.len());
            }
        }
        if total_rows > MAX_ROWS {
            return Err(row_limit());
        }
        ensure_budget(estimate, limit)?;
    }
    let names: Vec<String> = pivoted
        .iter()
        .map(|&index| table.columns[index].name.clone())
        .collect();
    let mut rows: Vec<Row> = Vec::with_capacity(total_rows);
    for mut row in mem::take(&mut table.rows) {
        let base: Row = keep.iter().map(|&index| row[index].take()).collect();
        for (&index, name) in pivoted.iter().zip(&names) {
            if let Some(text) = row[index].take() {
                let mut next: Row = Vec::with_capacity(base.len() + 2);
                next.extend(base.iter().cloned());
                next.push(Some(name.clone()));
                next.push(Some(text));
                rows.push(next);
            }
        }
    }
    let mut next_columns: Vec<Column> = keep
        .iter()
        .map(|&index| table.columns[index].clone())
        .collect();
    next_columns.push(Column::string(attribute));
    next_columns.push(Column {
        name: value.to_owned(),
        ty: value_type,
    });
    Ok(Table {
        columns: next_columns,
        rows,
    })
}

fn pivot(
    mut table: Table,
    column: &str,
    values_from: &str,
    limit: usize,
) -> Result<Table, PrepError> {
    let attribute_index = table.index_of(column)?;
    let value_index = table.index_of(values_from)?;
    if attribute_index == value_index {
        return Err(invalid_step("The pivot and value columns must differ."));
    }
    let keys: Vec<usize> = (0..table.columns.len())
        .filter(|&index| index != attribute_index && index != value_index)
        .collect();
    let mut names: Vec<String> = Vec::new();
    let mut assignments: Vec<(usize, usize)> = Vec::with_capacity(table.rows.len());
    let mut group_count = 0_usize;
    {
        let mut slots: HashMap<&str, usize> = HashMap::new();
        let mut groups: HashMap<Vec<Option<&str>>, usize> = HashMap::new();
        for row in &table.rows {
            let attribute = row[attribute_index]
                .as_deref()
                .ok_or_else(|| invalid_step("Pivot attribute values must not be null."))?;
            let slot = match slots.get(attribute) {
                Some(&slot) => slot,
                None => {
                    if !valid_name(attribute) {
                        return Err(invalid_column_name());
                    }
                    if keys
                        .iter()
                        .any(|&index| table.columns[index].name == attribute)
                    {
                        return Err(duplicate_column());
                    }
                    if keys.len() + names.len() + 1 > MAX_COLUMNS {
                        return Err(column_limit());
                    }
                    let slot = names.len();
                    slots.insert(attribute, slot);
                    names.push(attribute.to_owned());
                    slot
                }
            };
            let key: Vec<Option<&str>> = keys.iter().map(|&index| row[index].as_deref()).collect();
            let group = *groups.entry(key).or_insert(group_count);
            if group == group_count {
                group_count += 1;
            }
            assignments.push((group, slot));
        }
    }
    let width = keys.len() + names.len();
    let estimate = table
        .text_bytes()
        .saturating_add(table.schema_bytes())
        .saturating_add(
            group_count.saturating_mul(ROW_OVERHEAD + width.saturating_mul(CELL_OVERHEAD)),
        );
    ensure_budget(estimate, limit)?;
    let mut filled = vec![false; group_count.saturating_mul(names.len())];
    let mut rows: Vec<Row> = Vec::with_capacity(group_count);
    for (mut row, (group, slot)) in mem::take(&mut table.rows).into_iter().zip(assignments) {
        if group == rows.len() {
            let mut next: Row = keys.iter().map(|&index| row[index].take()).collect();
            next.resize(width, None);
            rows.push(next);
        }
        let flag = &mut filled[group * names.len() + slot];
        if *flag {
            return Err(PrepError::new(
                code::PIVOT_CONFLICT,
                "Pivot found more than one value for the same output cell.",
            ));
        }
        *flag = true;
        rows[group][keys.len() + slot] = row[value_index].take();
    }
    let value_type = ColumnType {
        nullable: true,
        ..table.columns[value_index].ty
    };
    let mut next_columns: Vec<Column> = keys
        .iter()
        .map(|&index| table.columns[index].clone())
        .collect();
    next_columns.extend(names.into_iter().map(|name| Column {
        name,
        ty: value_type,
    }));
    Ok(Table {
        columns: next_columns,
        rows,
    })
}

fn integer_operation(
    left: &str,
    right: &str,
    operator: ArithmeticOperator,
) -> Result<Cell, PrepError> {
    let (Some(left), Some(right)) = (parse_int64(left), parse_int64(right)) else {
        return Err(conversion_failed());
    };
    let result = match operator {
        ArithmeticOperator::Add => left.checked_add(right),
        ArithmeticOperator::Subtract => left.checked_sub(right),
        ArithmeticOperator::Multiply => left.checked_mul(right),
        ArithmeticOperator::Divide => None,
    };
    result
        .map(|value| Some(value.to_string()))
        .ok_or_else(arithmetic_overflow)
}

fn decimal_operation(
    left: &str,
    right: &str,
    operator: ArithmeticOperator,
    scale: u32,
) -> Result<Cell, PrepError> {
    let (Some(left), Some(right)) = (Decimal::parse(left), Decimal::parse(right)) else {
        return Err(conversion_failed());
    };
    let result = match operator {
        ArithmeticOperator::Add => left.checked_add(right),
        ArithmeticOperator::Subtract => left.checked_add(right.negate()),
        ArithmeticOperator::Multiply => left.checked_mul(right),
        ArithmeticOperator::Divide => match left.checked_div(right, scale) {
            Some(Some(quotient)) => Some(quotient),
            Some(None) => return Ok(None),
            None => None,
        },
    };
    result
        .and_then(|value| value.with_scale(scale))
        .and_then(|value| value.format(MAX_DECIMAL_PRECISION))
        .map(Some)
        .ok_or_else(arithmetic_overflow)
}

fn calculate(
    mut table: Table,
    left: &str,
    right: &str,
    operator: ArithmeticOperator,
    to: &str,
) -> Result<Table, PrepError> {
    let left_index = table.index_of(left)?;
    let right_index = table.index_of(right)?;
    require_new_name(&table, to)?;
    if table.columns.len() >= MAX_COLUMNS {
        return Err(column_limit());
    }
    let left_type = table.columns[left_index].ty;
    let right_type = table.columns[right_index].ty;
    if !left_type.is_numeric() || !right_type.is_numeric() {
        return Err(type_mismatch());
    }
    let integer = left_type.physical == PhysicalType::Int64
        && right_type.physical == PhysicalType::Int64
        && operator != ArithmeticOperator::Divide;
    let left_scale = u32::from(left_type.scale.unwrap_or(0));
    let right_scale = u32::from(right_type.scale.unwrap_or(0));
    let max_scale = u32::from(MAX_DECIMAL_PRECISION);
    let scale = match operator {
        ArithmeticOperator::Add | ArithmeticOperator::Subtract => left_scale.max(right_scale),
        ArithmeticOperator::Multiply => (left_scale + right_scale).min(max_scale),
        ArithmeticOperator::Divide => left_scale
            .max(right_scale)
            .max(MIN_DIVIDE_SCALE)
            .min(max_scale),
    };
    let ty = if integer {
        ColumnType {
            physical: PhysicalType::Int64,
            nullable: true,
            precision: None,
            scale: None,
        }
    } else {
        ColumnType {
            physical: PhysicalType::Decimal,
            nullable: true,
            precision: Some(MAX_DECIMAL_PRECISION),
            scale: u8::try_from(scale).ok(),
        }
    };
    let mut values: Row = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let value = match (row[left_index].as_deref(), row[right_index].as_deref()) {
            (Some(left), Some(right)) if integer => integer_operation(left, right, operator)?,
            (Some(left), Some(right)) => decimal_operation(left, right, operator, scale)?,
            _ => None,
        };
        values.push(value);
    }
    for (row, value) in table.rows.iter_mut().zip(values) {
        row.push(value);
    }
    table.columns.push(Column {
        name: to.to_owned(),
        ty,
    });
    Ok(table)
}

fn compare_sort_keys(
    left: Option<&TypedValue<'_>>,
    right: Option<&TypedValue<'_>>,
    descending: bool,
) -> Ordering {
    match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => {
            let ordering = compare_typed(left, right);
            if descending {
                ordering.reverse()
            } else {
                ordering
            }
        }
    }
}

fn sort(mut table: Table, column: &str, descending: bool) -> Result<Table, PrepError> {
    let index = table.index_of(column)?;
    let physical = table.columns[index].ty.physical;
    let order: Vec<usize> = {
        let keys: Vec<Option<TypedValue<'_>>> = table
            .rows
            .iter()
            .map(|row| {
                row[index]
                    .as_deref()
                    .and_then(|text| typed_value(text, physical))
            })
            .collect();
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by(|&left, &right| {
            compare_sort_keys(keys[left].as_ref(), keys[right].as_ref(), descending)
        });
        order
    };
    let mut rows: Vec<Option<Row>> = mem::take(&mut table.rows).into_iter().map(Some).collect();
    table.rows = order
        .into_iter()
        .filter_map(|position| rows[position].take())
        .collect();
    Ok(table)
}
