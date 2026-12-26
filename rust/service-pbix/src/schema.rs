use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use dataviz_pycompat::{casefold, is_alnum, is_space, py_isalpha};
use rusqlite::Connection;
use serde_json::Value;

use crate::error::{
    INVALID_MEASURE_REASONS, PbixModelError, PbixResult, invalid_measure_expression,
};
use crate::metadata::{
    is_nonempty_text_str, row_opt_f64, row_opt_i64, row_opt_string, table_has_column,
};
use crate::vertipaq::ColumnSchemaEntry;

const DAX_KEYWORDS: &[&str] = &[
    "and", "asc", "at", "by", "column", "create", "define", "desc", "evaluate", "false", "in",
    "measure", "not", "or", "order", "return", "start", "table", "true", "var",
];
const SAFE_INT_MAX_EXCLUSIVE: f64 = 9_007_199_254_740_992.0;
const U32_SPAN: f64 = 4_294_967_296.0;
const MAX_SCALE_DIGITS: u32 = 15;
const BINARY_DATA_TYPE: i64 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaledOffset {
    pub base_id: i64,
    pub scale: i64,
}

pub(crate) fn is_binary(data_type: i64) -> bool {
    data_type == BINARY_DATA_TYPE
}

fn decimal_scale(magnitude: f64) -> Option<i64> {
    (1..=MAX_SCALE_DIGITS)
        .map(|digits| 10_i64.pow(digits))
        .find(|&scale| magnitude == 1.0 / scale as f64)
}

pub fn scan_dax_measure_references(
    expression: &str,
    measure_names_cf: &HashSet<String>,
    table_columns_cf: &HashSet<(String, String)>,
    own_table_cf: Option<&str>,
) -> Option<HashSet<String>> {
    scan_dax_references(
        expression,
        measure_names_cf,
        table_columns_cf,
        own_table_cf,
        &HashSet::new(),
    )
    .map(|(measures, _)| measures)
}

pub fn dax_references_table(expression: &str, tables_cf: &HashSet<String>) -> bool {
    scan_dax_references(
        expression,
        &HashSet::new(),
        &HashSet::new(),
        None,
        tables_cf,
    )
    .is_some_and(|(_, found)| found)
}

fn scan_dax_references(
    expression: &str,
    measure_names_cf: &HashSet<String>,
    table_columns_cf: &HashSet<(String, String)>,
    own_table_cf: Option<&str>,
    tables_cf: &HashSet<String>,
) -> Option<(HashSet<String>, bool)> {
    let mut refs = HashSet::new();
    let mut names_table = false;
    let chars: Vec<(usize, char)> = expression.char_indices().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut qualifier: Option<(String, bool)> = None;
    let mut saw_separator = false;

    while i < len {
        let (byte_idx, ch) = chars[i];
        if is_space(ch) {
            saw_separator = true;
            i += 1;
            continue;
        }
        let rest = &expression[byte_idx..];
        if rest.starts_with("--") || rest.starts_with("//") {
            i += 2;
            while i < len && chars[i].1 != '\n' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            saw_separator = true;
            continue;
        }
        if let Some(after_open) = rest.strip_prefix("/*") {
            let end_rel = after_open.find("*/")?;
            let target_byte = byte_idx + 2 + end_rel + 2;
            while i < len && chars[i].0 < target_byte {
                i += 1;
            }
            saw_separator = true;
            continue;
        }
        if ch == '"' {
            qualifier = None;
            saw_separator = false;
            i += 1;
            let mut closed = false;
            while i < len {
                if chars[i].1 == '"' {
                    if i + 1 < len && chars[i + 1].1 == '"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return None;
            }
            continue;
        }
        if ch == '\'' {
            i += 1;
            let mut name = String::new();
            let mut closed = false;
            while i < len {
                if chars[i].1 == '\'' {
                    if i + 1 < len && chars[i + 1].1 == '\'' {
                        name.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                name.push(chars[i].1);
                i += 1;
            }
            if !closed {
                return None;
            }
            let name_cf = casefold(&name);
            names_table |= tables_cf.contains(&name_cf);
            qualifier = Some((name_cf, true));
            saw_separator = false;
            continue;
        }
        if ch == '[' {
            i += 1;
            let mut name = String::new();
            let mut closed = false;
            while i < len {
                if chars[i].1 == ']' {
                    if i + 1 < len && chars[i + 1].1 == ']' {
                        name.push(']');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                name.push(chars[i].1);
                i += 1;
            }
            if !closed {
                return None;
            }
            let name_cf = casefold(&name);
            if measure_names_cf.contains(&name_cf) {
                let qual_cf = qualifier.as_ref().and_then(|(q_name, is_quoted)| {
                    if *is_quoted || !saw_separator || !DAX_KEYWORDS.contains(&q_name.as_str()) {
                        Some(q_name.as_str())
                    } else {
                        None
                    }
                });
                if let Some(q) = qual_cf {
                    if !table_columns_cf.contains(&(q.to_owned(), name_cf.clone())) {
                        refs.insert(name_cf);
                    }
                } else if let Some(own) = own_table_cf {
                    if !table_columns_cf.contains(&(own.to_owned(), name_cf.clone())) {
                        refs.insert(name_cf);
                    }
                } else {
                    refs.insert(name_cf);
                }
            }
            qualifier = None;
            saw_separator = false;
            continue;
        }
        if py_isalpha(ch) || ch == '_' {
            let mut ident = String::new();
            ident.push(ch);
            i += 1;
            while i < len {
                let nc = chars[i].1;
                if is_alnum(nc) || matches!(nc, '_' | '.' | '$') {
                    ident.push(nc);
                    i += 1;
                } else {
                    break;
                }
            }
            let ident_cf = casefold(&ident);
            let next = chars[i..].iter().find(|(_, c)| !is_space(*c));
            names_table |= tables_cf.contains(&ident_cf) && next.is_none_or(|(_, c)| *c != '(');
            qualifier = Some((ident_cf, false));
            saw_separator = false;
            continue;
        }
        qualifier = None;
        saw_separator = false;
        i += 1;
    }

    Some((refs, names_table))
}

pub fn query_column_schema(conn: &Connection) -> PbixResult<Vec<ColumnSchemaEntry>> {
    let type_col = if table_has_column(conn, "Column", "Type")? {
        "c.Type"
    } else {
        "c.BindingType"
    };
    let data_type_col = if table_has_column(conn, "Column", "InferredDataType")? {
        "CASE WHEN c.ExplicitDataType = 1 THEN c.InferredDataType ELSE c.ExplicitDataType END"
    } else {
        "c.ExplicitDataType"
    };
    let dictionary_type_col = if table_has_column(conn, "DictionaryStorage", "Type")? {
        "ds.Type"
    } else {
        "NULL"
    };
    let sql = format!(
        "SELECT t.Name, COALESCE(c.ExplicitName, c.InferredName), sfd.FileName, sfh.FileName, \
         sfi.FileName, {data_type_col}, ds.BaseId, ds.Magnitude, {dictionary_type_col} \
         FROM [Column] c \
         JOIN [Table] t ON c.TableId = t.ID \
         JOIN ColumnStorage cs ON c.ColumnStorageID = cs.ID \
         JOIN AttributeHierarchy ah ON ah.ColumnID = c.ID \
         JOIN AttributeHierarchyStorage ahs ON ah.AttributeHierarchyStorageID = ahs.ID \
         LEFT JOIN StorageFile sfh ON sfh.ID = ahs.StorageFileID \
         LEFT JOIN DictionaryStorage ds ON ds.ID = cs.DictionaryStorageID \
         LEFT JOIN StorageFile sfd ON sfd.ID = ds.StorageFileID \
         JOIN ColumnPartitionStorage cps ON cps.ColumnStorageID = cs.ID \
         JOIN StorageFile sfi ON sfi.ID = cps.StorageFileID \
         JOIN PartitionStorage ps ON ps.ID = cps.PartitionStorageID \
         WHERE {type_col} IN (1,2,4) \
         AND t.ID NOT IN (SELECT TableID FROM CalculationGroup) \
         ORDER BY t.Name, cs.StoragePosition, ps.StoragePosition"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut rows = stmt
        .query([])
        .map_err(|_| PbixModelError::invalid("SQLError"))?;
    let mut entries: Vec<ColumnSchemaEntry> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();

    while let Some(row) = rows
        .next()
        .map_err(|_| PbixModelError::invalid("SQLError"))?
    {
        let table_name = row_opt_string(row, 0)?.unwrap_or_default();
        let column_name = row_opt_string(row, 1)?.unwrap_or_default();
        let dictionary = row_opt_string(row, 2)?;
        let hidx = row_opt_string(row, 3)?;
        let idf = row_opt_string(row, 4)?;
        let data_type = row_opt_i64(row, 5)?.unwrap_or(-1);
        if is_binary(data_type) {
            continue;
        }
        let base_id = row_opt_f64(row, 6)?;
        let magnitude = row_opt_f64(row, 7)?;
        let dictionary_type = row_opt_i64(row, 8)?;
        let key = (table_name.clone(), column_name.clone());
        if let Some(&pos) = index.get(&key) {
            if let Some(idf_name) = idf {
                entries[pos].idfs.push(idf_name);
            }
        } else {
            let pos = entries.len();
            index.insert(key, pos);
            entries.push(ColumnSchemaEntry {
                table_name,
                column_name,
                dictionary,
                dictionary_type,
                hidx,
                idfs: idf.into_iter().collect(),
                data_type,
                base_id,
                magnitude,
            });
        }
    }
    Ok(entries)
}

pub fn prepare_scaled_offsets(
    schema: &[ColumnSchemaEntry],
) -> PbixResult<BTreeMap<String, BTreeMap<String, ScaledOffset>>> {
    let mut offsets: BTreeMap<String, BTreeMap<String, ScaledOffset>> = BTreeMap::new();
    for col in schema {
        if !col.is_value_encoded() {
            continue;
        }
        if !matches!(col.data_type, 6 | 10) {
            continue;
        }
        let base_raw = col.base_id.unwrap_or(0.0);
        if !base_raw.is_finite() {
            return Err(PbixModelError::unsupported("value_encoded_base_id"));
        }
        let base_id = base_raw as i64;
        if !(base_raw > -SAFE_INT_MAX_EXCLUSIVE && base_raw < SAFE_INT_MAX_EXCLUSIVE - U32_SPAN) {
            return Err(PbixModelError::unsupported("value_encoded_base_id"));
        }
        let mag = col.magnitude.unwrap_or(1.0);
        if mag == 1.0 {
            continue;
        }
        let scale = decimal_scale(mag)
            .ok_or_else(|| PbixModelError::unsupported("value_encoded_magnitude"))?;
        if (base_id as f64) != base_raw {
            return Err(PbixModelError::unsupported("value_encoded_base_id"));
        }
        offsets
            .entry(col.table_name.clone())
            .or_default()
            .insert(col.column_name.clone(), ScaledOffset { base_id, scale });
    }
    Ok(offsets)
}

pub fn decode_scaled_value(id: u64, offset: ScaledOffset) -> PbixResult<i64> {
    if id > u64::from(u32::MAX) {
        return Err(PbixModelError::invalid("value_encoded_id"));
    }
    let shifted = (id as i64)
        .checked_add(offset.base_id)
        .ok_or_else(|| PbixModelError::invalid("value_encoded_id"))?;
    shifted
        .checked_mul(offset.scale)
        .ok_or_else(|| PbixModelError::invalid("value_encoded_id"))
}

pub fn verify_measures(model: &Value) -> PbixResult<Vec<(String, String, String)>> {
    let tables = model
        .get("tables")
        .and_then(Value::as_array)
        .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
    let mut table_columns_cf = HashSet::new();
    for table in tables {
        let tname = table
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
        let t_cf = casefold(tname);
        let cols = table
            .get("columns")
            .and_then(Value::as_array)
            .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
        for col in cols {
            let cname = col
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
            table_columns_cf.insert((t_cf.clone(), casefold(cname)));
        }
    }

    let mut seen_measures = HashSet::new();
    let mut valid_expressions: Vec<String> = Vec::new();
    let mut invalid_set = HashSet::new();
    let mut blocking = HashSet::new();
    let mut invalid_summary = Vec::new();

    for table in tables {
        let tname = table["name"].as_str().unwrap_or_default();
        let t_cf = casefold(tname);
        let measures = match table.get("measures") {
            None => continue,
            Some(Value::Array(list)) => list,
            Some(_) => return Err(PbixModelError::invalid("invalid_measure_metadata")),
        };
        for measure in measures {
            let obj = measure
                .as_object()
                .ok_or_else(|| PbixModelError::invalid("invalid_measure_metadata"))?;
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "name" | "expression" | "formatString" | "isHidden" | "invalidReason"
                ) {
                    return Err(PbixModelError::invalid("invalid_measure_metadata"));
                }
            }
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| is_nonempty_text_str(s))
                .ok_or_else(|| PbixModelError::invalid("invalid_measure_metadata"))?;
            let expression = obj
                .get("expression")
                .and_then(Value::as_str)
                .filter(|s| is_nonempty_text_str(s))
                .ok_or_else(|| PbixModelError::invalid("invalid_measure_metadata"))?;
            if let Some(fmt_val) = obj.get("formatString") {
                let fmt = fmt_val
                    .as_str()
                    .ok_or_else(|| PbixModelError::invalid("invalid_measure_metadata"))?;
                if fmt.contains('\0') {
                    return Err(PbixModelError::invalid("invalid_measure_metadata"));
                }
            }
            if let Some(hidden_val) = obj.get("isHidden")
                && !hidden_val.is_boolean()
            {
                return Err(PbixModelError::invalid("invalid_measure_metadata"));
            }
            let name_cf = casefold(name);
            if seen_measures.contains(&name_cf)
                || table_columns_cf.contains(&(t_cf.clone(), name_cf.clone()))
            {
                return Err(PbixModelError::invalid("invalid_measure_metadata"));
            }
            seen_measures.insert(name_cf.clone());

            if let Some(reason_val) = obj.get("invalidReason") {
                let reason = reason_val
                    .as_str()
                    .filter(|r| INVALID_MEASURE_REASONS.contains(r))
                    .ok_or_else(|| PbixModelError::invalid("invalid_measure_metadata"))?;
                if expression != invalid_measure_expression(reason)? {
                    return Err(PbixModelError::invalid("invalid_measure_metadata"));
                }
                if reason != "measure_calculation_group" {
                    blocking.insert(name_cf.clone());
                }
                invalid_set.insert(name_cf);
                invalid_summary.push((tname.to_owned(), name.to_owned(), reason.to_owned()));
            } else {
                valid_expressions.push(expression.to_owned());
            }
        }
    }

    if !invalid_set.is_empty() {
        for expr in &valid_expressions {
            let refs = scan_dax_measure_references(expr, &seen_measures, &table_columns_cf, None);
            if refs.is_none_or(|r| !r.is_disjoint(&invalid_set)) {
                return Err(PbixModelError::invalid("invalid_measure_metadata"));
            }
        }
        for table in tables {
            let t_cf = casefold(table["name"].as_str().unwrap_or_default());
            if let Some(cols) = table.get("columns").and_then(Value::as_array) {
                for col in cols {
                    if col.get("type").and_then(Value::as_str) != Some("calculated") {
                        continue;
                    }
                    let expr = col
                        .get("expression")
                        .and_then(Value::as_str)
                        .ok_or_else(|| PbixModelError::invalid("invalid_table_schema"))?;
                    let refs = scan_dax_measure_references(
                        expr,
                        &seen_measures,
                        &table_columns_cf,
                        Some(&t_cf),
                    );
                    if refs.is_none_or(|r| !r.is_disjoint(&blocking)) {
                        return Err(PbixModelError::unsupported("column_state_error"));
                    }
                }
            }
        }
        let mut unique_reasons: BTreeSet<&str> = BTreeSet::new();
        for (_, _, r) in &invalid_summary {
            unique_reasons.insert(r.as_str());
        }
        let reasons_joined = unique_reasons.into_iter().collect::<Vec<_>>().join(",");
        tracing::info!(
            count = invalid_summary.len(),
            reasons = %reasons_joined,
            "pbix_model_invalid_measures"
        );
    }

    Ok(invalid_summary)
}
