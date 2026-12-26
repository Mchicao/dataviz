use std::collections::HashSet;
use std::fs;
use std::path::Path;

use csv::ReaderBuilder;
use dataviz_semantic_authoring::value::py_str;
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{
    decode_utf8_strip_bom, json_pretty, read_bounded_bytes, semantic_data_directory,
    sha256_upper_hex, write_text_file,
};

const MAX_MANIFEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_CSV_BYTES: usize = 256 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 512 * 1024 * 1024;
const LABEL: &str = "Migration oracle";

const ARGS: &[Arg] = &[
    Arg::value(&["--manifest"], "Migration oracle manifest JSON path.").required(),
    Arg::value(&["--migration-root"], "Migration root directory.").required(),
    Arg::value(
        &["--source"],
        "Optional source workbook path to verify SHA-256.",
    ),
    Arg::value(&["--report"], "Optional JSON report output path."),
];

fn is_pandas_na(cell: &str) -> bool {
    matches!(
        cell,
        "" | "#N/A"
            | "#N/A N/A"
            | "#NA"
            | "-1.#IND"
            | "-1.#QNAN"
            | "-NaN"
            | "-nan"
            | "1.#IND"
            | "1.#QNAN"
            | "<NA>"
            | "N/A"
            | "NA"
            | "NULL"
            | "NaN"
            | "None"
            | "n/a"
            | "nan"
            | "null"
    )
}

fn is_close(actual: f64, expected: f64, rel_tol: f64, abs_tol: f64) -> bool {
    if actual == expected {
        return true;
    }
    if !actual.is_finite() || !expected.is_finite() {
        return false;
    }
    let diff = (actual - expected).abs();
    let limit = (rel_tol * actual.abs())
        .max(rel_tol * expected.abs())
        .max(abs_tol);
    diff <= limit
}

fn py_str_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|item| py_str(item)).collect();
    format!("[{}]", inner.join(", "))
}

fn json_int(value: Option<&Value>, label: &str) -> Outcome<i64> {
    value
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .ok_or_else(|| Failure::raised("ValueError", format!("{label} debe ser entero")))
}

fn json_float(value: Option<&Value>, label: &str) -> Outcome<f64> {
    value
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .ok_or_else(|| Failure::raised("ValueError", format!("{label} debe ser numerico")))
}

fn count_distinct(rows: &[csv::StringRecord], col_idx: usize) -> usize {
    let non_null: Vec<&str> = rows
        .iter()
        .filter_map(|row| row.get(col_idx))
        .filter(|cell| !is_pandas_na(cell))
        .collect();
    if non_null.is_empty() {
        return 0;
    }
    let mut numeric_bits = HashSet::with_capacity(non_null.len());
    let mut all_numeric = true;
    for cell in &non_null {
        match cell.trim().parse::<f64>() {
            Ok(num) if num.is_finite() => {
                let normalized = if num == 0.0 { 0.0 } else { num };
                numeric_bits.insert(normalized.to_bits());
            }
            _ => {
                all_numeric = false;
                break;
            }
        }
    }
    if all_numeric {
        return numeric_bits.len();
    }
    let unique: HashSet<&str> = non_null.into_iter().collect();
    unique.len()
}

fn compare_table(csv_path: &Path, expected: &Value) -> Outcome<Value> {
    let filename = csv_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if !csv_path.is_file() {
        return Ok(json!({
            "errors": [format!("archivo ausente: {filename}")],
        }));
    }
    let raw = read_bounded_bytes(csv_path, MAX_CSV_BYTES, LABEL)?;
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .from_reader(raw.as_slice());
    let actual_columns: Vec<String> = reader
        .headers()
        .map_err(|error| Failure::new(format!("{LABEL} CSV header error: {error}")))?
        .iter()
        .map(str::to_owned)
        .collect();
    let mut rows = Vec::new();
    for record in reader.records() {
        rows.push(record.map_err(|error| Failure::new(format!("{LABEL} CSV row error: {error}")))?);
    }

    let mut errors = Vec::new();
    let expected_rows = json_int(expected.get("rowCount"), "rowCount")?;
    if rows.len() as i64 != expected_rows {
        errors.push(format!(
            "rowCount esperado={expected_rows} actual={}",
            rows.len()
        ));
    }

    let expected_columns: Vec<String> = expected
        .get("columns")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::raised("ValueError", "columns debe ser una lista"))?
        .iter()
        .map(|col| match col.as_str() {
            Some(text) => text.to_owned(),
            None => col.to_string(),
        })
        .collect();
    if actual_columns != expected_columns {
        errors.push(format!(
            "columns esperado={} actual={}",
            py_str_list(&expected_columns),
            py_str_list(&actual_columns)
        ));
    }

    if let Some(sums) = expected.get("numericSums").and_then(Value::as_object) {
        for (column, expected_val) in sums {
            let Some(col_idx) = actual_columns.iter().position(|col| col == column) else {
                errors.push(format!("numericSums columna ausente={column}"));
                continue;
            };
            let expected_sum = json_float(Some(expected_val), "numericSums")?;
            let actual_sum: f64 = rows
                .iter()
                .filter_map(|row| row.get(col_idx))
                .filter_map(|cell| {
                    let trimmed = cell.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    trimmed
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                })
                .sum();
            if !is_close(actual_sum, expected_sum, 1e-9, 1e-6) {
                errors.push(format!(
                    "numericSums.{column} esperado={expected_val} actual={actual_sum}"
                ));
            }
        }
    }

    if let Some(non_null) = expected.get("nonNull").and_then(Value::as_object) {
        for (column, expected_val) in non_null {
            let Some(col_idx) = actual_columns.iter().position(|col| col == column) else {
                errors.push(format!("nonNull columna ausente={column}"));
                continue;
            };
            let expected_count = json_int(Some(expected_val), "nonNull")?;
            let actual_count = rows
                .iter()
                .filter(|row| row.get(col_idx).is_some_and(|cell| !is_pandas_na(cell)))
                .count() as i64;
            if actual_count != expected_count {
                errors.push(format!(
                    "nonNull.{column} esperado={expected_count} actual={actual_count}"
                ));
            }
        }
    }

    if let Some(distinct) = expected.get("distinct").and_then(Value::as_object) {
        for (column, expected_val) in distinct {
            let Some(col_idx) = actual_columns.iter().position(|col| col == column) else {
                errors.push(format!("distinct columna ausente={column}"));
                continue;
            };
            let expected_count = json_int(Some(expected_val), "distinct")?;
            let actual_count = count_distinct(&rows, col_idx) as i64;
            if actual_count != expected_count {
                errors.push(format!(
                    "distinct.{column} esperado={expected_count} actual={actual_count}"
                ));
            }
        }
    }

    Ok(json!({
        "path": csv_path.to_string_lossy(),
        "rowCount": rows.len(),
        "columns": actual_columns,
        "errors": errors,
    }))
}

pub fn validate_migration_oracle(
    manifest_path: &Path,
    migration_root: &Path,
    source_path: Option<&Path>,
) -> Outcome<Value> {
    let resolved_manifest =
        fs::canonicalize(manifest_path).map_err(|error| Failure::io(manifest_path, &error))?;
    let resolved_root =
        fs::canonicalize(migration_root).map_err(|error| Failure::io(migration_root, &error))?;
    let manifest_raw = read_bounded_bytes(&resolved_manifest, MAX_MANIFEST_BYTES, LABEL)?;
    let manifest_text = decode_utf8_strip_bom(&manifest_raw, LABEL)?;
    let manifest: Value = serde_json::from_str(&manifest_text).map_err(|error| {
        Failure::new(format!(
            "Invalid JSON in {}: {error}",
            resolved_manifest.display()
        ))
    })?;
    if manifest.get("schemaVersion").and_then(Value::as_i64) != Some(1) {
        return Err(Failure::raised(
            "ValueError",
            "schemaVersion de oracle no soportada",
        ));
    }

    let data_dir = semantic_data_directory(&resolved_root)?;
    let mut table_reports = Map::new();
    if let Some(tables) = manifest.get("tables").and_then(Value::as_object) {
        for (filename, expected) in tables {
            let report = compare_table(&data_dir.join(filename), expected)?;
            table_reports.insert(filename.clone(), report);
        }
    }

    let source_report = match source_path {
        Some(path) => {
            let resolved_source =
                fs::canonicalize(path).map_err(|error| Failure::io(path, &error))?;
            let raw = read_bounded_bytes(&resolved_source, MAX_SOURCE_BYTES, LABEL)?;
            let actual_hash = sha256_upper_hex(&raw);
            let mut expected_hashes = HashSet::new();
            if let Some(source_meta) = manifest.get("source").and_then(Value::as_object) {
                if let Some(sha) = source_meta.get("sha256").and_then(Value::as_str)
                    && !sha.is_empty()
                {
                    expected_hashes.insert(sha.to_ascii_uppercase());
                }
                if let Some(workbooks) = source_meta.get("workbooks").and_then(Value::as_array) {
                    for workbook in workbooks {
                        if let Some(sha) = workbook.get("sha256").and_then(Value::as_str)
                            && !sha.is_empty()
                        {
                            expected_hashes.insert(sha.to_ascii_uppercase());
                        }
                    }
                }
            }
            let verified = expected_hashes.contains(&actual_hash);
            Some(json!({
                "path": resolved_source.to_string_lossy(),
                "sha256": actual_hash,
                "verified": verified,
            }))
        }
        None => None,
    };

    let tables_match = !table_reports.is_empty()
        && table_reports.values().all(|report| {
            report
                .get("errors")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        });
    let source_ok = source_report
        .as_ref()
        .is_none_or(|report| report.get("verified").and_then(Value::as_bool) == Some(true));
    let success = tables_match && source_ok;

    let mut report = Map::new();
    report.insert("schemaVersion".to_owned(), json!(1));
    report.insert(
        "manifest".to_owned(),
        Value::String(resolved_manifest.to_string_lossy().into_owned()),
    );
    report.insert(
        "migrationRoot".to_owned(),
        Value::String(resolved_root.to_string_lossy().into_owned()),
    );
    report.insert("success".to_owned(), Value::Bool(success));
    report.insert("tables".to_owned(), Value::Object(table_reports));
    if let Some(source) = source_report {
        report.insert("source".to_owned(), source);
    }
    Ok(Value::Object(report))
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools validate-migration-oracle",
        "Valida los datos materializados de una migracion contra un oracle publico.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let report = validate_migration_oracle(
        Path::new(matches.text("--manifest")),
        Path::new(matches.text("--migration-root")),
        matches.get("--source").map(Path::new),
    )?;
    let rendered = json_pretty(&report)?;
    if let Some(report_path) = matches.get("--report") {
        write_text_file(Path::new(report_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    let success = report
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(if success { 0 } else { 1 })
}
