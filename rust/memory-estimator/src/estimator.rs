pub const COLUMN_OVERHEAD_BYTES: i64 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    Int64,
    String,
    DateTime,
    Double,
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEstimate {
    pub data_bytes: i64,
    pub dictionary_bytes: i64,
    pub hierarchy_bytes: i64,
    pub total_bytes: i64,
}

impl MemoryEstimate {
    pub fn total_mb(&self) -> f64 {
        (self.total_bytes as f64) / (1024.0 * 1024.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnMemoryEstimate {
    pub column_name: String,
    pub data_type: String,
    pub cardinality: i64,
    pub row_count: i64,
    pub estimated_mb: f64,
    pub details: MemoryEstimate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableMemoryEstimate {
    pub table_name: String,
    pub row_count: i64,
    pub columns: Vec<ColumnMemoryEstimate>,
    pub total_mb: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnInput {
    pub name: String,
    pub datatype: String,
    pub cardinality: Option<i64>,
}

pub fn normalize_type(raw_type: &str) -> DataType {
    let t = raw_type.to_lowercase();
    if t.contains("int") || t.contains("i4") || t.contains("i8") {
        return DataType::Int64;
    }
    if t.contains("string") || t.contains("str") || t.contains("char") {
        return DataType::String;
    }
    if t.contains("date") || t.contains("time") {
        return DataType::DateTime;
    }
    if t.contains("bool") {
        return DataType::Boolean;
    }
    if t.contains("double")
        || t.contains("float")
        || t.contains("r8")
        || t.contains("decimal")
        || t.contains("real")
    {
        return DataType::Double;
    }
    DataType::String
}

pub fn estimate_hash_encoding_bits(cardinality: i64) -> i64 {
    if cardinality <= 0 {
        return 0;
    }
    let raw_bits = ((cardinality as f64) + 1.0).log2().ceil();
    if raw_bits <= 8.0 {
        return 8;
    }
    if raw_bits <= 16.0 {
        return 16;
    }
    if raw_bits <= 32.0 {
        return 32;
    }
    64
}

pub fn estimate_column_size(
    data_type: &str,
    row_count: i64,
    cardinality: i64,
    avg_length: i64,
) -> Result<MemoryEstimate, &'static str> {
    let dtype = normalize_type(data_type);
    let bits_per_row = estimate_hash_encoding_bits(cardinality);
    let bytes_per_row = i128::from(bits_per_row / 8);
    let data_bytes_128 = i128::from(row_count) * bytes_per_row;
    let card_128 = i128::from(cardinality);
    let dict_bytes_128 = match dtype {
        DataType::Int64 | DataType::Double | DataType::DateTime => card_128 * 8,
        DataType::Boolean => card_128,
        DataType::String => {
            let len_used = if avg_length > 0 {
                i128::from(avg_length)
            } else {
                20
            };
            let per_entry = 8 + (len_used * 2);
            card_128 * per_entry
        }
    };
    let hierarchy_bytes_128 = 0_i128;
    let total_128 =
        data_bytes_128 + dict_bytes_128 + hierarchy_bytes_128 + i128::from(COLUMN_OVERHEAD_BYTES);
    Ok(MemoryEstimate {
        data_bytes: i64::try_from(data_bytes_128).map_err(|_| "int_range")?,
        dictionary_bytes: i64::try_from(dict_bytes_128).map_err(|_| "int_range")?,
        hierarchy_bytes: i64::try_from(hierarchy_bytes_128).map_err(|_| "int_range")?,
        total_bytes: i64::try_from(total_128).map_err(|_| "int_range")?,
    })
}

pub fn format_bytes(size: f64) -> Result<String, &'static str> {
    if !size.is_finite() {
        return Err("non_finite_float");
    }
    let power = 1024.0_f64;
    let mut n = size;
    let labels = ["", "KB", "MB", "GB", "TB"];
    let mut count = 0usize;
    while n > power && count < 4 {
        n /= power;
        count += 1;
    }
    Ok(format!("{n:.2} {}", labels[count]))
}

pub fn estimate_table_memory(
    table_name: &str,
    row_count: i64,
    columns: &[ColumnInput],
) -> Result<TableMemoryEstimate, &'static str> {
    let mut col_estimates = Vec::with_capacity(columns.len());
    let mut total_bytes_128 = 0_i128;
    for col in columns {
        let c_card = match col.cardinality {
            Some(c) => c,
            None => {
                let row_f = row_count as f64;
                let scaled = 100.0_f64.max(row_f * 0.1);
                let bounded = row_f.min(scaled);
                if !bounded.is_finite()
                    || bounded < (i64::MIN as f64)
                    || bounded >= (i64::MAX as f64)
                {
                    return Err("int_range");
                }
                bounded as i64
            }
        };
        let est = estimate_column_size(&col.datatype, row_count, c_card, 0)?;
        let estimated_mb = est.total_mb();
        total_bytes_128 += i128::from(est.total_bytes);
        col_estimates.push(ColumnMemoryEstimate {
            column_name: col.name.clone(),
            data_type: col.datatype.clone(),
            cardinality: c_card,
            row_count,
            estimated_mb,
            details: est,
        });
    }
    Ok(TableMemoryEstimate {
        table_name: table_name.to_owned(),
        row_count,
        columns: col_estimates,
        total_mb: (total_bytes_128 as f64) / (1024.0 * 1024.0),
    })
}
