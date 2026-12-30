use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Float64Builder, Int64Builder, NullBuilder, StringBuilder,
    TimestampMicrosecondBuilder,
};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use dataviz_pycompat::casefold;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Map, Value};

use crate::model::PackagedDataError;

#[derive(Debug, Clone)]
pub enum ColumnData {
    Null(usize),
    Bool(Vec<Option<bool>>),
    Int64(Vec<Option<i64>>),
    Float64(Vec<Option<f64>>),
    Utf8(Vec<Option<String>>),
    Date32(Vec<Option<i32>>),
    TimestampMicros(Vec<Option<i64>>),
}

impl ColumnData {
    pub fn len(&self) -> usize {
        match self {
            Self::Null(n) => *n,
            Self::Bool(v) => v.len(),
            Self::Int64(v) => v.len(),
            Self::Float64(v) => v.len(),
            Self::Utf8(v) => v.len(),
            Self::Date32(v) => v.len(),
            Self::TimestampMicros(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn data_type(&self) -> DataType {
        match self {
            Self::Null(_) => DataType::Null,
            Self::Bool(_) => DataType::Boolean,
            Self::Int64(_) => DataType::Int64,
            Self::Float64(_) => DataType::Float64,
            Self::Utf8(_) => DataType::Utf8,
            Self::Date32(_) => DataType::Date32,
            Self::TimestampMicros(_) => DataType::Timestamp(TimeUnit::Microsecond, None),
        }
    }

    pub fn is_null(&self, index: usize) -> bool {
        match self {
            Self::Null(_) => true,
            Self::Bool(v) => v[index].is_none(),
            Self::Int64(v) => v[index].is_none(),
            Self::Float64(v) => match v[index] {
                None => true,
                Some(f) => f.is_nan(),
            },
            Self::Utf8(v) => v[index].is_none(),
            Self::Date32(v) => v[index].is_none(),
            Self::TimestampMicros(v) => v[index].is_none(),
        }
    }

    pub fn key_at(&self, index: usize) -> Option<JoinKey> {
        match self {
            Self::Null(_) => None,
            Self::Bool(v) => v[index].map(JoinKey::Bool),
            Self::Int64(v) => v[index].map(JoinKey::Int64),
            Self::Float64(v) => v[index].and_then(JoinKey::from_f64),
            Self::Utf8(v) => v[index].as_ref().map(|s| JoinKey::Utf8(s.clone())),
            Self::Date32(v) => v[index].map(JoinKey::Date32),
            Self::TimestampMicros(v) => v[index].map(JoinKey::TimestampMicros),
        }
    }

    pub fn gather(&self, indices: &[Option<usize>]) -> Self {
        match self {
            Self::Null(_) => Self::Null(indices.len()),
            Self::Bool(v) => Self::Bool(indices.iter().map(|i| i.and_then(|idx| v[idx])).collect()),
            Self::Int64(v) => {
                Self::Int64(indices.iter().map(|i| i.and_then(|idx| v[idx])).collect())
            }
            Self::Float64(v) => {
                Self::Float64(indices.iter().map(|i| i.and_then(|idx| v[idx])).collect())
            }
            Self::Utf8(v) => Self::Utf8(
                indices
                    .iter()
                    .map(|i| i.and_then(|idx| v[idx].clone()))
                    .collect(),
            ),
            Self::Date32(v) => {
                Self::Date32(indices.iter().map(|i| i.and_then(|idx| v[idx])).collect())
            }
            Self::TimestampMicros(v) => {
                Self::TimestampMicros(indices.iter().map(|i| i.and_then(|idx| v[idx])).collect())
            }
        }
    }

    pub fn to_arrow_array(&self) -> arrow_array::ArrayRef {
        match self {
            Self::Null(n) => {
                let mut builder = NullBuilder::new();
                for _ in 0..*n {
                    builder.append_null();
                }
                Arc::new(builder.finish())
            }
            Self::Bool(values) => {
                let mut builder = BooleanBuilder::with_capacity(values.len());
                for value in values {
                    match value {
                        Some(v) => builder.append_value(*v),
                        None => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
            Self::Int64(values) => {
                let mut builder = Int64Builder::with_capacity(values.len());
                for value in values {
                    match value {
                        Some(v) => builder.append_value(*v),
                        None => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
            Self::Float64(values) => {
                let mut builder = Float64Builder::with_capacity(values.len());
                for value in values {
                    match value {
                        Some(v) if !v.is_nan() => builder.append_value(*v),
                        _ => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
            Self::Utf8(values) => {
                let mut builder = StringBuilder::new();
                for value in values {
                    match value {
                        Some(v) => builder.append_value(v),
                        None => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
            Self::Date32(values) => {
                let mut builder = Date32Builder::with_capacity(values.len());
                for value in values {
                    match value {
                        Some(v) => builder.append_value(*v),
                        None => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
            Self::TimestampMicros(values) => {
                let mut builder = TimestampMicrosecondBuilder::with_capacity(values.len());
                for value in values {
                    match value {
                        Some(v) => builder.append_value(*v),
                        None => builder.append_null(),
                    }
                }
                Arc::new(builder.finish())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JoinKey {
    Bool(bool),
    Int64(i64),
    Float64(u64),
    Utf8(String),
    Date32(i32),
    TimestampMicros(i64),
}

impl JoinKey {
    fn from_f64(value: f64) -> Option<Self> {
        if value.is_nan() {
            return None;
        }
        let limit = -(i64::MIN as f64);
        if value.fract() == 0.0 && value >= -limit && value < limit {
            return Some(Self::Int64(value as i64));
        }
        Some(Self::Float64(value.to_bits()))
    }
}

#[derive(Debug, Clone)]
pub struct TypedTable {
    pub columns: Vec<String>,
    pub data: Vec<ColumnData>,
    pub row_count: usize,
}

impl TypedTable {
    pub fn new(columns: Vec<String>, data: Vec<ColumnData>, row_count: usize) -> Self {
        Self {
            columns,
            data,
            row_count,
        }
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| column == name)
    }

    pub fn schema(&self) -> SchemaRef {
        let fields = self
            .columns
            .iter()
            .zip(self.data.iter())
            .map(|(name, col)| Field::new(name.clone(), col.data_type(), true))
            .collect::<Vec<_>>();
        Arc::new(Schema::new(fields))
    }

    pub fn to_record_batch(&self) -> ServiceResult<RecordBatch> {
        let schema = self.schema();
        let arrays = self
            .data
            .iter()
            .map(ColumnData::to_arrow_array)
            .collect::<Vec<_>>();
        RecordBatch::try_new(schema, arrays).map_err(ServiceError::internal)
    }
}

pub fn normalized_relation_name(value: &str) -> String {
    casefold(value.trim_end_matches('$'))
}

pub fn resolve_federation_column(
    references: &BTreeMap<(String, String), String>,
    table: &str,
    field: &str,
) -> Option<String> {
    let wanted_table = normalized_relation_name(table);
    let wanted_field = casefold(field);
    let matches = references
        .iter()
        .filter(|((source_table, source_field), _)| {
            normalized_relation_name(source_table) == wanted_table
                && casefold(source_field) == wanted_field
        })
        .map(|(_, column)| column.clone())
        .collect::<Vec<_>>();
    if matches.len() == 1 {
        matches.into_iter().next()
    } else {
        None
    }
}

pub fn column_origin_label(
    references: &BTreeMap<(String, String), String>,
    column: &str,
) -> String {
    let mut labels = BTreeSet::new();
    for ((table, _field), mapped) in references {
        if mapped == column {
            labels.insert(table.trim_end_matches('$').to_owned());
        }
    }
    if labels.len() == 1 {
        labels
            .into_iter()
            .next()
            .unwrap_or_else(|| "right".to_owned())
    } else {
        "right".to_owned()
    }
}

pub fn unique_join_column_name(base: &str, label: &str, occupied: &BTreeSet<String>) -> String {
    let mut candidate = format!("{base} ({label})");
    let mut suffix = 2usize;
    while occupied.contains(&candidate) {
        candidate = format!("{base} ({label}) {suffix}");
        suffix += 1;
    }
    candidate
}

pub fn estimate_join_rows(left_key: &ColumnData, right_key: &ColumnData, how: &str) -> usize {
    let mut left_counts: HashMap<JoinKey, usize> = HashMap::new();
    let mut left_null_count = 0usize;
    for index in 0..left_key.len() {
        match left_key.key_at(index) {
            Some(key) => *left_counts.entry(key).or_insert(0) += 1,
            None => left_null_count += 1,
        }
    }
    let mut right_counts: HashMap<JoinKey, usize> = HashMap::new();
    let mut right_null_count = 0usize;
    for index in 0..right_key.len() {
        match right_key.key_at(index) {
            Some(key) => *right_counts.entry(key).or_insert(0) += 1,
            None => right_null_count += 1,
        }
    }
    let mut total = 0usize;
    for (key, count) in &left_counts {
        if let Some(rc) = right_counts.get(key) {
            total = total.saturating_add(count.saturating_mul(*rc));
        }
    }
    if how == "left" || how == "outer" {
        let unmatched_left: usize = left_counts
            .iter()
            .filter(|(key, _)| !right_counts.contains_key(*key))
            .map(|(_, count)| *count)
            .sum();
        total = total
            .saturating_add(unmatched_left)
            .saturating_add(left_null_count);
    }
    if how == "right" || how == "outer" {
        let unmatched_right: usize = right_counts
            .iter()
            .filter(|(key, _)| !left_counts.contains_key(*key))
            .map(|(_, count)| *count)
            .sum();
        total = total
            .saturating_add(unmatched_right)
            .saturating_add(right_null_count);
    }
    total
}

pub fn relation_leaves(spec: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(map) = spec else {
        return Vec::new();
    };
    match map.get("kind").and_then(Value::as_str) {
        Some("table") => {
            let name = map
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            vec![name]
        }
        Some("join") => {
            let mut leaves = relation_leaves(map.get("left").and_then(Value::as_object));
            leaves.extend(relation_leaves(map.get("right").and_then(Value::as_object)));
            leaves
        }
        _ => Vec::new(),
    }
}

pub fn federate_tables(
    frames: &BTreeMap<String, TypedTable>,
    federation: Option<&Map<String, Value>>,
    max_rows: Option<usize>,
) -> Result<TypedTable, PackagedDataError> {
    let (table, _refs) = federate_table_state(frames, federation, max_rows)?;
    Ok(table)
}

const CROSS_JOIN: &str = "cross";

type FederatedTable = (TypedTable, BTreeMap<(String, String), String>);

fn leaf_table(
    name: &str,
    frame: &TypedTable,
    max_rows: Option<usize>,
) -> Result<FederatedTable, PackagedDataError> {
    if max_rows.is_some_and(|limit| frame.row_count > limit) {
        return Err(PackagedDataError::size_limit(
            "Datasource exceeds the row limit",
        ));
    }
    let references = frame
        .columns
        .iter()
        .map(|column| ((name.to_owned(), column.clone()), column.clone()))
        .collect();
    Ok((frame.clone(), references))
}

fn federate_table_state(
    frames: &BTreeMap<String, TypedTable>,
    federation: Option<&Map<String, Value>>,
    max_rows: Option<usize>,
) -> Result<FederatedTable, PackagedDataError> {
    if frames.is_empty() {
        return Err(PackagedDataError::new(
            "The workbook contains no data tables",
        ));
    }
    let Some(spec) = federation else {
        let (name, frame) = frames
            .iter()
            .next()
            .ok_or_else(|| PackagedDataError::new("The workbook contains no data tables"))?;
        return leaf_table(name, frame, max_rows);
    };

    let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == "table" {
        let requested = spec
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end_matches('$');
        let requested_cf = casefold(requested);
        for (name, frame) in frames {
            if casefold(name.trim_end_matches('$')) == requested_cf {
                return leaf_table(requested, frame, max_rows);
            }
        }
        if frames.len() != 1 {
            return Err(PackagedDataError::new(
                "Federation table alias is absent from a multi-sheet workbook",
            ));
        }
        let frame = frames
            .values()
            .next()
            .ok_or_else(|| PackagedDataError::new("The workbook contains no data tables"))?;
        return leaf_table(requested, frame, max_rows);
    }
    if kind != "join" {
        return Err(PackagedDataError::new("Unsupported federation node"));
    }

    let left_spec = spec.get("left").and_then(Value::as_object);
    let right_spec = spec.get("right").and_then(Value::as_object);
    let (left, left_refs) = federate_table_state(frames, left_spec, max_rows)?;
    let (right, right_refs) = federate_table_state(frames, right_spec, max_rows)?;

    let left_table = spec.get("left_table").and_then(Value::as_str).unwrap_or("");
    let left_field = spec.get("left_field").and_then(Value::as_str).unwrap_or("");
    let right_table = spec
        .get("right_table")
        .and_then(Value::as_str)
        .unwrap_or("");
    let right_field = spec
        .get("right_field")
        .and_then(Value::as_str)
        .unwrap_or("");

    let join = spec.get("join").and_then(Value::as_str).unwrap_or("inner");
    let keys = resolve_federation_column(&left_refs, left_table, left_field).zip(
        resolve_federation_column(&right_refs, right_table, right_field),
    );
    if keys.is_none() && join != CROSS_JOIN {
        return Err(PackagedDataError::new(
            "Federation join key is absent or ambiguous in packaged data",
        ));
    }

    let mut occupied: BTreeSet<String> = left.columns.iter().cloned().collect();
    let mut rename_right: BTreeMap<String, String> = BTreeMap::new();
    let mut renamed_right_columns = Vec::with_capacity(right.columns.len());
    for column in &right.columns {
        let mut target = column.clone();
        if occupied.contains(&target) {
            target = unique_join_column_name(
                column,
                &column_origin_label(&right_refs, column),
                &occupied,
            );
        }
        rename_right.insert(column.clone(), target.clone());
        occupied.insert(target.clone());
        renamed_right_columns.push(target);
    }
    let updated_right_refs: BTreeMap<(String, String), String> = right_refs
        .into_iter()
        .map(|(k, col)| {
            let renamed = rename_right.get(&col).cloned().unwrap_or(col);
            (k, renamed)
        })
        .collect();
    let how = match join {
        "inner" | CROSS_JOIN => "inner",
        "left" => "left",
        "right" => "right",
        "full" => "outer",
        other => {
            return Err(PackagedDataError::new(format!(
                "Unsupported federation join: '{other}'"
            )));
        }
    };

    let too_large = || PackagedDataError::size_limit("Federation join exceeds the row limit");
    let (left_indices, right_indices) = if join == CROSS_JOIN {
        let width = right.row_count;
        let rows = left.row_count.saturating_mul(width);
        if max_rows.is_some_and(|limit| rows > limit) {
            return Err(too_large());
        }
        (0..rows)
            .map(|row| (Some(row / width), Some(row % width)))
            .unzip()
    } else {
        let absent = || {
            PackagedDataError::new("Federation join key is absent or ambiguous in packaged data")
        };
        let (left_key, right_key) = keys.ok_or_else(absent)?;
        let left_key = &left.data[left.column_index(&left_key).ok_or_else(absent)?];
        let right_key = &right.data[right.column_index(&right_key).ok_or_else(absent)?];
        if max_rows.is_some_and(|limit| estimate_join_rows(left_key, right_key, how) > limit) {
            return Err(too_large());
        }
        compute_join_indices(left_key, right_key, left.row_count, right.row_count, how)
    };

    if max_rows.is_some_and(|limit| left_indices.len() > limit) {
        return Err(too_large());
    }

    let out_rows = left_indices.len();
    let mut out_columns = left.columns.clone();
    out_columns.extend(renamed_right_columns);
    let mut out_data = Vec::with_capacity(left.data.len() + right.data.len());
    for col in &left.data {
        out_data.push(col.gather(&left_indices));
    }
    for col in &right.data {
        out_data.push(col.gather(&right_indices));
    }

    let mut references = left_refs;
    for (key, column) in updated_right_refs {
        if let Some(existing) = references.get(&key)
            && existing != &column
        {
            return Err(PackagedDataError::new(
                "Federation relation reference is ambiguous",
            ));
        }
        references.insert(key, column);
    }

    Ok((TypedTable::new(out_columns, out_data, out_rows), references))
}

fn compute_join_indices(
    left_key: &ColumnData,
    right_key: &ColumnData,
    left_len: usize,
    right_len: usize,
    how: &str,
) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    let mut right_map: HashMap<JoinKey, Vec<usize>> = HashMap::new();
    let mut right_nulls = Vec::new();
    for r_idx in 0..right_len {
        match right_key.key_at(r_idx) {
            Some(key) => right_map.entry(key).or_default().push(r_idx),
            None => right_nulls.push(r_idx),
        }
    }

    let mut left_indices = Vec::new();
    let mut right_indices = Vec::new();
    let mut matched_right = vec![false; right_len];
    let mut left_nulls = Vec::new();

    for l_idx in 0..left_len {
        let Some(key) = left_key.key_at(l_idx) else {
            left_nulls.push(l_idx);
            continue;
        };
        if let Some(matches) = right_map.get(&key) {
            for &r_idx in matches {
                left_indices.push(Some(l_idx));
                right_indices.push(Some(r_idx));
                matched_right[r_idx] = true;
            }
        } else if how == "left" || how == "outer" {
            left_indices.push(Some(l_idx));
            right_indices.push(None);
        }
    }

    if how == "right" || how == "outer" {
        for (r_idx, matched) in matched_right.iter().enumerate() {
            if !right_key.is_null(r_idx) && !matched {
                left_indices.push(None);
                right_indices.push(Some(r_idx));
            }
        }
    }

    if how == "left" || how == "outer" {
        for l_idx in left_nulls {
            left_indices.push(Some(l_idx));
            right_indices.push(None);
        }
    }

    if how == "right" || how == "outer" {
        for r_idx in right_nulls {
            left_indices.push(None);
            right_indices.push(Some(r_idx));
        }
    }

    (left_indices, right_indices)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: f64 = 9_223_372_036_854_775_808.0;

    fn pairs(left: &ColumnData, right: &ColumnData) -> Vec<(Option<usize>, Option<usize>)> {
        let (left_rows, right_rows) =
            compute_join_indices(left, right, left.len(), right.len(), "inner");
        assert_eq!(estimate_join_rows(left, right, "inner"), left_rows.len());
        left_rows.into_iter().zip(right_rows).collect()
    }

    #[test]
    fn neighbouring_integers_do_not_share_a_float_key() {
        let integers = ColumnData::Int64(vec![
            Some(9_007_199_254_740_992),
            Some(9_007_199_254_740_993),
        ]);
        let floats = ColumnData::Float64(vec![Some(9_007_199_254_740_992.0)]);
        assert_eq!(pairs(&integers, &floats), [(Some(0), Some(0))]);
        assert_eq!(pairs(&floats, &integers), [(Some(0), Some(0))]);
    }

    #[test]
    fn mixed_keys_are_exact_at_the_integer_limits() {
        let integers = ColumnData::Int64(vec![Some(i64::MAX), Some(i64::MIN), Some(0), Some(2)]);
        let floats = ColumnData::Float64(vec![
            Some(LIMIT),
            Some(-LIMIT),
            Some(-0.0),
            Some(2.0),
            Some(2.5),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ]);
        assert_eq!(
            pairs(&integers, &floats),
            [(Some(1), Some(1)), (Some(2), Some(2)), (Some(3), Some(3))]
        );
        assert_eq!(
            pairs(&floats, &integers),
            [(Some(1), Some(1)), (Some(2), Some(2)), (Some(3), Some(3))]
        );
        assert_eq!(pairs(&floats, &floats).len(), 6);
    }
}
