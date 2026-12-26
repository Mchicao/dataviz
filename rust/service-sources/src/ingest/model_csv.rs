use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use arrow_array::{
    ArrayRef, BooleanArray, Date32Array, Decimal128Array, Int64Array, RecordBatch,
    TimestampMicrosecondArray,
};
use chrono::{NaiveDateTime, NaiveTime};
use dataviz_pycompat::casefold;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_tabular_ingest::CellValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::csv::{
    TabularLimits, parse_decimal_to_i128, parse_iso_date_days, preview_csv, read_batches,
};
use crate::types::{
    PhysicalField, PhysicalType, TimestampUnit, TypedTable, arrow_schema, is_pgsrc_id,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTable {
    pub entity: String,
    pub columns: Vec<ModelColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelColumn {
    pub name: String,
    pub aliases: Vec<String>,
    pub data_type: String,
    pub nullable: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub fn model_tables(model: &Value) -> Vec<ModelTable> {
    let mut tables = Vec::new();
    for entity in model["entities"].as_array().into_iter().flatten() {
        let name = text(entity, "name");
        if name.is_empty() || is_pgsrc_id(name) {
            continue;
        }
        let mut columns: Vec<ModelColumn> = Vec::new();
        let mut indices = HashMap::new();
        for field in entity["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["expression"].is_null())
        {
            let logical = text(field, "name");
            let physical = field["source_column"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(logical);
            let index = indices.entry(physical).or_insert_with(|| {
                let index = columns.len();
                columns.push(ModelColumn {
                    name: physical.to_owned(),
                    aliases: Vec::new(),
                    data_type: text(field, "data_type").to_owned(),
                    nullable: field["nullable"] != false,
                });
                index
            });
            let column = &mut columns[*index];
            column.nullable &= field["nullable"] != false;
            for alias in [logical, text(field, "caption"), text(field, "description")] {
                if !alias.trim().is_empty()
                    && alias.chars().count() <= 128
                    && !alias.chars().any(char::is_control)
                    && alias != physical
                    && !column.aliases.iter().any(|a| a == alias)
                {
                    column.aliases.push(alias.to_owned());
                }
            }
        }
        if !columns.is_empty() {
            tables.push(ModelTable {
                entity: name.to_owned(),
                columns,
            });
        }
    }
    tables
}

fn invalid(message: impl Into<String>) -> ServiceError {
    ServiceError::new(message, 422, "INVALID_MODEL_CSV")
}

fn positions(table: &ModelTable, headers: &[PhysicalField]) -> ServiceResult<Vec<usize>> {
    let folded = headers
        .iter()
        .map(|h| casefold(h.name.trim()))
        .collect::<Vec<_>>();
    let mut used = BTreeSet::new();
    let mut missing = Vec::new();
    let mut result = Vec::new();
    for column in &table.columns {
        let aliases = std::iter::once(&column.name)
            .chain(&column.aliases)
            .map(|name| casefold(name.trim()))
            .collect::<BTreeSet<_>>();
        let mut matches = folded
            .iter()
            .enumerate()
            .filter(|(_, name)| aliases.contains(*name));
        if let Some((index, _)) = matches.next() {
            if matches.next().is_some() || !used.insert(index) {
                return Err(invalid(format!(
                    "Ambiguous CSV header for {}. Use one distinct header per model column.",
                    column.name
                )));
            }
            result.push(index);
        } else {
            missing.push(column.name.as_str());
        }
    }
    if !missing.is_empty() {
        return Err(invalid(format!(
            "Missing CSV columns: {}.",
            missing.join(", ")
        )));
    }
    Ok(result)
}

fn field(column: &ModelColumn) -> ServiceResult<PhysicalField> {
    let name = &column.name;
    let nullable = column.nullable;
    let kind = match column.data_type.as_str() {
        "integer" => PhysicalType::Int64,
        "decimal" => return Ok(PhysicalField::decimal(name, nullable, 38, 12)),
        "boolean" => PhysicalType::Boolean,
        "date" => PhysicalType::Date,
        "datetime" => {
            return Ok(PhysicalField::timestamp(
                name,
                nullable,
                TimestampUnit::Us,
                None,
            ));
        }
        "string" | "time" | "unknown" | "variant" => PhysicalType::String,
        _ => {
            return Err(invalid(format!(
                "Unsupported CSV type for {}: {}.",
                name, column.data_type
            )));
        }
    };
    Ok(PhysicalField::new(name, kind, nullable))
}

fn timestamp(value: &str) -> Option<i64> {
    let date = value
        .parse::<NaiveDateTime>()
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").ok())
        .or_else(|| {
            value
                .parse::<chrono::NaiveDate>()
                .ok()?
                .and_hms_opt(0, 0, 0)
        })?;
    let utc = date.and_utc();
    (utc.timestamp_subsec_nanos().is_multiple_of(1000)
        && utc.timestamp_subsec_nanos() < 1_000_000_000)
        .then(|| utc.timestamp_micros())
}

fn array(
    rows: &[Vec<CellValue>],
    start: usize,
    index: usize,
    column: &ModelColumn,
) -> ServiceResult<ArrayRef> {
    let failure = |i: usize| {
        invalid(format!(
            "CSV row {}, column {}: expected {}.",
            start + i + 1,
            column.name,
            column.data_type
        ))
    };
    macro_rules! values {
        ($parse:expr) => {{
            rows.iter()
                .enumerate()
                .map(|(i, row)| match &row[index] {
                    CellValue::Null if column.nullable => Ok(None),
                    CellValue::String(s) => {
                        ($parse)(s.as_str()).map(Some).ok_or_else(|| failure(i))
                    }
                    _ => Err(failure(i)),
                })
                .collect::<ServiceResult<Vec<_>>>()?
        }};
    }
    let array: ArrayRef = match column.data_type.as_str() {
        "integer" => Arc::new(Int64Array::from(values!(|s: &str| s
            .trim()
            .parse::<i64>()
            .ok()))),
        "decimal" => Arc::new(
            Decimal128Array::from(values!(|s: &str| parse_decimal_to_i128(s, 38, 12).ok()))
                .with_precision_and_scale(38, 12)
                .map_err(ServiceError::internal)?,
        ),
        "boolean" => Arc::new(BooleanArray::from(values!(|s: &str| match s
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }))),
        "date" => Arc::new(Date32Array::from(values!(|s: &str| parse_iso_date_days(
            s.trim()
        )
        .ok()))),
        "datetime" => Arc::new(TimestampMicrosecondArray::from(values!(|s: &str| {
            timestamp(s.trim())
        }))),
        _ => {
            let mut builder = arrow_array::builder::StringBuilder::new();
            for (i, row) in rows.iter().enumerate() {
                match &row[index] {
                    CellValue::Null if column.nullable => builder.append_null(),
                    CellValue::String(s)
                        if column.data_type != "time" || s.parse::<NaiveTime>().is_ok() =>
                    {
                        builder.append_value(s)
                    }
                    _ => return Err(failure(i)),
                }
            }
            Arc::new(builder.finish())
        }
    };
    Ok(array)
}

pub fn read_model_csv(body: &[u8], table: ModelTable) -> ServiceResult<TypedTable> {
    let preview = preview_csv(body)?;
    let indices = positions(&table, &preview.schema)?;
    if preview.row_count == 0 {
        return Err(invalid("Include a header and at least one data row."));
    }
    let schema = table
        .columns
        .iter()
        .map(field)
        .collect::<ServiceResult<Vec<_>>>()?;
    let arrow = Arc::new(arrow_schema(&schema)?);
    let input = preview
        .schema
        .iter()
        .map(PhysicalField::to_ingest)
        .collect::<ServiceResult<Vec<_>>>()?;
    let limits = TabularLimits::default();
    let mut start = 0;
    let (count, batches) = read_batches(
        body,
        &input,
        &limits.to_ingest(limits.max_rows),
        limits.batch_rows,
        |rows| {
            let arrays = table
                .columns
                .iter()
                .zip(&indices)
                .map(|(column, index)| array(rows, start, *index, column))
                .collect::<ServiceResult<Vec<_>>>()?;
            start += rows.len();
            RecordBatch::try_new(arrow.clone(), arrays).map_err(ServiceError::internal)
        },
    )?;
    let loaded = TypedTable::from_batches(table.entity, schema, batches)?;
    if count != preview.row_count || count != loaded.row_count {
        return Err(invalid("CSV source and target row counts differ."));
    }
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> ModelTable {
        model_tables(&serde_json::json!({"entities":[{"name":"Sales","fields":[
            {"name":"Id","source_column":"sale_id","data_type":"integer","nullable":false},
            {"name":"amount","description":"Net total","data_type":"decimal"},
            {"name":"Paid","data_type":"boolean"},
            {"name":"When","data_type":"datetime"},
            {"name":"Day","data_type":"date"},
            {"name":"Computed","expression":{"kind":"literal"}}
        ]}]}))
        .remove(0)
    }

    #[test]
    fn maps_captions_and_model_names_to_typed_physical_columns() {
        let data = read_model_csv(
            b"paid,NET TOTAL,id,when,day,extra\nTRUE,12.35,9,1970-01-01T00:00:01,1970-01-02,x\n",
            model(),
        )
        .unwrap();
        assert_eq!(data.name, "Sales");
        assert_eq!(
            data.column_names(),
            ["sale_id", "amount", "Paid", "When", "Day"]
        );
        let batch = &data.batches[0];
        assert_eq!(
            batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            9
        );
        assert_eq!(
            batch
                .column(1)
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .unwrap()
                .value(0),
            12_350_000_000_000
        );
        assert!(
            batch
                .column(2)
                .as_any()
                .downcast_ref::<BooleanArray>()
                .unwrap()
                .value(0)
        );
        assert_eq!(
            batch
                .column(3)
                .as_any()
                .downcast_ref::<TimestampMicrosecondArray>()
                .unwrap()
                .value(0),
            1_000_000
        );
        assert_eq!(
            batch
                .column(4)
                .as_any()
                .downcast_ref::<Date32Array>()
                .unwrap()
                .value(0),
            1
        );
    }

    #[test]
    fn reports_missing_ambiguous_and_invalid_fields_without_echoing_data() {
        let error = read_model_csv(b"sale_id\n2\n", model()).unwrap_err();
        assert_eq!(
            error.message,
            "Missing CSV columns: amount, Paid, When, Day."
        );
        assert!(
            read_model_csv(b"Id,sale_id\n2,3\n", model())
                .unwrap_err()
                .message
                .contains("Ambiguous")
        );
        let error = read_model_csv(b"sale_id,amount,Paid,When,Day\nprivate,2,true,,\n", model())
            .unwrap_err();
        assert_eq!(
            error.message,
            "CSV row 1, column sale_id: expected integer."
        );
    }
}
