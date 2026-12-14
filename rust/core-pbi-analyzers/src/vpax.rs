use crate::{Failure, INVALID, Result, array, contracts::python_repr, truthy};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::fmt::Write;

fn default(value: &Value, name: &str, fallback: Value) -> Value {
    value.get(name).cloned().unwrap_or(fallback)
}

fn name(value: &Value) -> Value {
    match value {
        Value::String(_) => value.clone(),
        Value::Object(_) => default(value, "Name", json!("Unknown")),
        _ => json!("Unknown"),
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.to_string().contains(['.', 'e', 'E']) => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn objects<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    if !value.is_object() {
        return Err(Failure::Domain(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_name(value)),
        ));
    }
    match value.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(item @ (Value::Object(_) | Value::String(_))) if !truthy(item) => Ok(&[]),
        Some(Value::Object(_) | Value::String(_)) => Err(Failure::Domain(
            "AttributeError",
            "'str' object has no attribute 'get'".to_owned(),
        )),
        Some(item) => Err(Failure::Domain(
            "TypeError",
            format!("'{}' object is not iterable", type_name(item)),
        )),
    }
}

pub fn parse(payload: &Value) -> Result<Value> {
    let data = &payload["data"];
    let mut tables = Vec::new();
    for table in objects(data, "Tables")? {
        let mut columns = Vec::new();
        for column in objects(table, "Columns")? {
            if !column.is_object() {
                return Err(Failure::Domain(
                    "AttributeError",
                    format!("'{}' object has no attribute 'get'", type_name(column)),
                ));
            }
            columns.push(json!({
                "name": name(&column["ColumnName"]),
                "data_type": default(column, "DataType", json!("String")),
                "cardinality": default(column, "ColumnCardinality", json!(0)),
                "total_size": default(column, "TotalSize", json!(0)),
                "data_size": default(column, "DataSize", json!(0)),
                "dictionary_size": default(column, "DictionarySize", json!(0)),
                "is_hidden": default(column, "IsHidden", json!(false)),
            }));
        }
        tables.push(json!({"name": name(&table["TableName"]), "row_count": default(table, "RowsCount", json!(0)), "columns": columns}));
    }
    Ok(json!({
        "model_name": name(&data["ModelName"]), "tables": tables,
        "compatibility_level": default(data, "CompatibilityLevel", json!(0)), "culture": default(data, "Culture", json!("")),
    }))
}

fn integer(value: &Value) -> Result<i128> {
    if let Some(flag) = value.as_bool() {
        return Ok(i128::from(flag));
    }
    value
        .as_number()
        .ok_or(INVALID)?
        .to_string()
        .parse()
        .map_err(|_| INVALID)
}

fn display(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| python_repr(value), str::to_owned)
}

fn grouped(value: i128) -> String {
    let text = value.unsigned_abs().to_string();
    let mut grouped = String::new();
    if value < 0 {
        grouped.push('-');
    }
    for (i, c) in text.chars().enumerate() {
        if i > 0 && (text.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    grouped
}

fn total(items: impl IntoIterator<Item = i128>) -> Result<i128> {
    items
        .into_iter()
        .try_fold(0i128, |sum, item| sum.checked_add(item).ok_or(INVALID))
}

pub fn report(payload: &Value) -> Result<Value> {
    let model = &payload["model"];
    let mut tables = Vec::new();
    for table in array(&model["tables"])? {
        let mut columns = array(&table["columns"])?
            .iter()
            .map(|col| Ok((integer(&col["total_size"])?, col)))
            .collect::<Result<Vec<_>>>()?;
        let size = total(columns.iter().map(|(size, _)| *size))?;
        columns.sort_by_key(|(size, _)| Reverse(*size));
        tables.push((size, table, columns));
    }
    let mb = |bytes: i128| bytes as f64 / 1_048_576.0;
    let model_size = total(tables.iter().map(|(size, _, _)| *size))?;
    let mut text = format!(
        "# Análisis VPAX: {}\n\n**Memoria total:** {:.1} MB\n**Tablas:** {}\n\n## Tablas (ordenadas por tamaño)\n",
        display(&model["model_name"]),
        mb(model_size),
        tables.len()
    );
    tables.sort_by_key(|(size, _, _)| Reverse(*size));
    for (size, table, columns) in tables {
        writeln!(
            text,
            "\n### {}\n- Filas: {}\n- Tamaño: {:.2} MB\n- Columnas: {}",
            display(&table["name"]),
            grouped(integer(&table["row_count"])?),
            mb(size),
            columns.len()
        )
        .expect("string write");
        if !columns.is_empty() {
            text.push_str("\n**Columnas más pesadas:**\n");
            for (size, column) in columns.into_iter().take(5) {
                writeln!(
                    text,
                    "- `{}`: {:.2} MB (cardinalidad: {})",
                    display(&column["name"]),
                    mb(size),
                    grouped(integer(&column["cardinality"])?)
                )
                .expect("string write");
            }
        }
    }
    Ok(json!(text))
}

fn ratio(numerator: i128, denominator: i128) -> f64 {
    if numerator == 0 {
        return if denominator < 0 { -0.0 } else { 0.0 };
    }
    let (mut a, mut b) = (numerator.unsigned_abs(), denominator.unsigned_abs());
    let mut exponent = (a.ilog2() as i32) - (b.ilog2() as i32);
    if exponent >= 0 {
        b <<= exponent;
    } else {
        a <<= -exponent;
    }
    let mut remainder = if a >= b {
        a - b
    } else {
        exponent -= 1;
        a - (b - a)
    };
    let mut mantissa = 1u64 << 52;
    for bit in (0..52).rev() {
        if remainder >= b - remainder {
            remainder -= b - remainder;
            mantissa |= 1 << bit;
        } else {
            remainder <<= 1;
        }
    }
    let midpoint = remainder.cmp(&(b - remainder));
    mantissa += u64::from(midpoint.is_gt() || (midpoint.is_eq() && mantissa % 2 == 1));
    let result = (mantissa as f64) * 2f64.powi(exponent - 52);
    if (numerator < 0) != (denominator < 0) {
        -result
    } else {
        result
    }
}

pub fn high_cardinality(payload: &Value) -> Result<Value> {
    let threshold = payload["threshold"]
        .as_f64()
        .or_else(|| {
            payload["threshold"]
                .as_bool()
                .map(|flag| if flag { 1.0 } else { 0.0 })
        })
        .ok_or(INVALID)?;
    let mut results = Vec::new();
    for table in array(&payload["model"]["tables"])? {
        let rows = integer(&table["row_count"])?;
        if rows == 0 {
            continue;
        }
        for column in array(&table["columns"])? {
            let ratio = ratio(integer(&column["cardinality"])?, rows);
            if ratio >= threshold {
                results.push((
                    integer(&column["total_size"])?,
                    json!([table["name"], column["name"], ratio, column["total_size"]]),
                ));
            }
        }
    }
    results.sort_by_key(|(size, _)| Reverse(*size));
    Ok(Value::Array(
        results.into_iter().map(|(_, value)| value).collect(),
    ))
}
