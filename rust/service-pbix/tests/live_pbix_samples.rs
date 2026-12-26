use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use arrow_array::{Array, Float64Array, Int64Array, StringArray};
use dataviz_service_pbix::{
    HydrationLimits, PbixImportOptions, PbixRejectionCode, decode_model_cache_sync,
    decode_pbix_model_sync, hash_archive, import_pbix_report_layout_sync,
    import_pbix_with_security_sync, import_powerbi_pbix_partial_sync,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

fn samples_dir() -> PathBuf {
    PathBuf::from(std::env::var("DATAVIZ_TEST_PBIX_DIR").expect("DATAVIZ_TEST_PBIX_DIR"))
}

fn sort_json_keys(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(sort_json_keys).collect()),
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| (k, sort_json_keys(v)))
                .collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn canonical_json_sha256<T: serde::Serialize>(item: &T) -> String {
    let raw_val = serde_json::to_value(item).expect("to_value");
    let sorted = sort_json_keys(raw_val);
    let encoded = serde_json::to_vec(&sorted).expect("to_vec");
    hex::encode(Sha256::digest(encoded))
}

fn sum_column_i64(path: &Path, col_name: &str) -> i64 {
    let file = File::open(path).expect("parquet");
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("builder")
        .build()
        .expect("reader");
    let mut total: i64 = 0;
    for batch in reader {
        let batch = batch.expect("batch");
        let col = batch
            .column_by_name(col_name)
            .expect("column")
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("Int64");
        for i in 0..col.len() {
            if !col.is_null(i) {
                total += col.value(i);
            }
        }
    }
    total
}

fn sum_column_f64(path: &Path, col_name: &str) -> f64 {
    let file = File::open(path).expect("parquet");
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("builder")
        .build()
        .expect("reader");
    let mut total: f64 = 0.0;
    for batch in reader {
        let batch = batch.expect("batch");
        let col = batch
            .column_by_name(col_name)
            .expect("column")
            .as_any()
            .downcast_ref::<Float64Array>()
            .expect("Float64");
        for i in 0..col.len() {
            if !col.is_null(i) {
                total += col.value(i);
            }
        }
    }
    total
}

#[test]
#[ignore = "requires PBIX samples"]
fn revenue_opportunities_matches_python_oracle() {
    let path = samples_dir().join("Revenue Opportunities.pbix");
    let mut file = File::open(&path).expect("open");
    let sha = hash_archive(&mut file).expect("hash");
    assert_eq!(
        sha,
        "cb7f7cf0d4c444c71ceedfae5276508fb761ccbc708c23ba92bd186ef2015d1d"
    );

    let out = decode_pbix_model_sync(&path, &HydrationLimits::default(), None).expect("decode");
    assert_eq!(out.typed_model.tables.len(), 7);
    assert_eq!(out.typed_model.relationships.len(), 7);
    assert_eq!(out.typed_model.expressions.len(), 4);
    assert_eq!(
        out.typed_model
            .relationships
            .iter()
            .filter(|r| !r.is_active)
            .count(),
        1
    );
    assert_eq!(
        out.typed_model
            .tables
            .iter()
            .map(|t| t.measures.len())
            .sum::<usize>(),
        4
    );

    let expected_rows = [
        ("Accounts", 357usize),
        ("Dates", 2034),
        ("Opportunities", 486),
        ("Partners", 101),
        ("Products", 25),
        ("Sales", 342_086),
        ("SalesStages", 5),
    ];
    for (name, rows) in expected_rows {
        assert_eq!(out.hydration.datasets[name].row_count, rows, "table={name}");
    }
    assert!(
        out.hydration.datasets["Sales"]
            .whole_day_columns
            .contains("Sales Date")
    );
    assert!(
        out.hydration.datasets["Sales"]
            .whole_day_columns
            .contains("Closed Date")
    );
    assert!(
        out.hydration.datasets["Dates"]
            .whole_day_columns
            .contains("Date")
    );

    let sales_file = File::open(&out.hydration.datasets["Sales"].parquet_path).expect("parquet");
    let reader = ParquetRecordBatchReaderBuilder::try_new(sales_file)
        .expect("builder")
        .build()
        .expect("reader");
    let mut opp_sum: i64 = 0;
    let mut rev_cents_sum: i128 = 0;
    let mut min_date: Option<String> = None;
    for batch in reader {
        let batch = batch.expect("batch");
        let opp = batch
            .column_by_name("Opportunity ID")
            .expect("Opportunity ID")
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("Int64");
        for i in 0..opp.len() {
            opp_sum += opp.value(i);
        }
        let rev = batch
            .column_by_name("ProductRevenue")
            .expect("ProductRevenue")
            .as_any()
            .downcast_ref::<Float64Array>()
            .expect("Float64");
        for i in 0..rev.len() {
            rev_cents_sum += (rev.value(i) * 10_000.0).round() as i128;
        }
        let dates = batch
            .column_by_name("Sales Date")
            .expect("Sales Date")
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("Utf8");
        for i in 0..dates.len() {
            let v = dates.value(i);
            if min_date.as_deref().is_none_or(|cur| v < cur) {
                min_date = Some(v.to_owned());
            }
        }
    }
    assert_eq!(opp_sum, 83_263_835);
    assert_eq!(rev_cents_sum, 102_620_663_917_299);
    assert_eq!(min_date.as_deref(), Some("2020-01-01T00:00:00"));
}

#[test]
#[ignore = "requires PBIX samples"]
fn supply_chain_matches_python_oracle_and_enforces_budgets() {
    let path = samples_dir().join("Supply Chain Sample.pbix");
    let mut file = File::open(&path).expect("open");
    let sha = hash_archive(&mut file).expect("hash");
    assert_eq!(
        sha,
        "dd55cac1348f80d546bfd71686f497917ae6eae4e4f7afd343061daf526a4d57"
    );

    let out = decode_pbix_model_sync(&path, &HydrationLimits::default(), None).expect("decode");
    assert_eq!(out.typed_model.tables.len(), 7);
    assert_eq!(out.typed_model.relationships.len(), 2);
    assert_eq!(out.typed_model.expressions.len(), 0);
    assert_eq!(
        out.typed_model
            .tables
            .iter()
            .map(|t| t.measures.len())
            .sum::<usize>(),
        4
    );

    let expected_rows = [
        ("Backorder Percentage", 246usize),
        ("DateTableTemplate_6de7953b-39de-41ab-b96b-cebbc3f3ccc1", 1),
        ("Explanations", 24),
        ("Logo", 1),
        ("Month", 12),
        ("Risk", 52_268),
        ("Supply Analytics", 45_222),
    ];
    for (name, rows) in expected_rows {
        assert_eq!(out.hydration.datasets[name].row_count, rows, "table={name}");
    }

    let sa_file =
        File::open(&out.hydration.datasets["Supply Analytics"].parquet_path).expect("parquet");
    let reader = ParquetRecordBatchReaderBuilder::try_new(sa_file)
        .expect("builder")
        .build()
        .expect("reader");
    let mut over_125 = 0usize;
    for batch in reader {
        let batch = batch.expect("batch");
        let col = batch
            .column_by_name("Manufactured (%)")
            .expect("Manufactured (%)")
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("Utf8");
        for i in 0..col.len() {
            if col.value(i) == ">125%" {
                over_125 += 1;
            }
        }
    }
    assert_eq!(over_125, 30_768);

    let bo_sum = sum_column_f64(
        &out.hydration.datasets["Backorder Percentage"].parquet_path,
        "Backorder %",
    );
    assert!((bo_sum - 12.467540282975811).abs() < 1e-12);

    let budget_cases = [
        (
            HydrationLimits {
                max_rows: 60_000,
                ..Default::default()
            },
            "max_rows",
        ),
        (
            HydrationLimits {
                max_cells: 700_000,
                ..Default::default()
            },
            "max_cells",
        ),
        (
            HydrationLimits {
                max_decoder_calls: 6,
                ..Default::default()
            },
            "max_tables",
        ),
        (
            HydrationLimits {
                max_output_bytes: 1024,
                ..Default::default()
            },
            "output_limit",
        ),
    ];
    for (limits, detail) in budget_cases {
        let err = decode_pbix_model_sync(&path, &limits, None).expect_err(detail);
        assert_eq!(err.code, PbixRejectionCode::Budget);
        assert_eq!(err.detail.as_deref(), Some(detail));
    }
}

#[test]
#[ignore = "requires PBIX samples"]
fn samples_partial_and_layout_match_python_canonical_hashes() {
    let dir = samples_dir();
    let cases = [
        (
            "Revenue Opportunities.pbix",
            "cb35bfdf20b6e5f9ee1a73edf8e9c74d9a29c12610e2cc7ab2684a75fe2036dd",
            "b108a5e25ce2d9b52339e8c42a635c3cab34277f52bba6138b10529a589ce277",
        ),
        (
            "Supply Chain Sample.pbix",
            "d07e09a2e045cfeffa96691222c267122fe37054b2b333699b83d05ea7a46a20",
            "3ff252a258923bd1016eaf64614e3435eb4b7ff925db8bccc616e90ef8b9d1ab",
        ),
    ];
    for (name, expected_partial, expected_layout) in cases {
        let path = dir.join(name);
        let partial = import_powerbi_pbix_partial_sync(&path, Some(&dir)).expect("partial");
        assert_eq!(
            canonical_json_sha256(&partial),
            expected_partial,
            "partial={name}"
        );

        let options = PbixImportOptions {
            workspace_root: Some(dir.clone()),
            ..Default::default()
        };
        let (layout, _) = import_pbix_report_layout_sync(&path, &options, true).expect("layout");
        assert_eq!(
            canonical_json_sha256(&layout),
            expected_layout,
            "layout={name}"
        );
    }
}

#[test]
#[ignore = "requires PBIX samples"]
fn samples_with_model_match_python_canonical_hashes() {
    let dir = samples_dir();
    let cases = [
        (
            "Revenue Opportunities.pbix",
            "f9f9f3a6fd71e399612ec9bcf5326dd62e4eb2490d85390f69b94bc49bc124c0",
        ),
        (
            "Supply Chain Sample.pbix",
            "1eb3d1a9c991165a20f3ae852ea51a7c5199843d90788330d1d64256e01266c6",
        ),
    ];
    for (name, expected) in cases {
        let options = PbixImportOptions {
            workspace_root: Some(dir.clone()),
            ..Default::default()
        };
        let output = import_pbix_with_security_sync(&dir.join(name), &options, None).expect("ast");
        assert_eq!(canonical_json_sha256(&output.ast), expected, "ast={name}");
    }
}

#[test]
#[ignore = "requires PBIX samples"]
fn samples_decode_the_same_from_a_raw_model_cache() {
    let folder = tempfile::tempdir().expect("tempdir");
    let cache = folder.path().join("cache.abf");
    let limits = HydrationLimits::default();
    for name in ["Revenue Opportunities.pbix", "Supply Chain Sample.pbix"] {
        let path = samples_dir().join(name);
        let mut archive = zip::ZipArchive::new(File::open(&path).expect("open")).expect("archive");
        let mut member = archive.by_name("DataModel").expect("model");
        let mut raw = File::create(&cache).expect("cache");
        std::io::copy(&mut member, &mut raw).expect("copy");
        drop(raw);
        let hashes = |output: dataviz_service_pbix::PbixModelOutput| -> BTreeMap<String, String> {
            let datasets = output.hydration.datasets.into_iter();
            datasets
                .map(|(name, dataset)| (name, dataset.file_sha256))
                .collect()
        };
        let packed = hashes(decode_pbix_model_sync(&path, &limits, None).expect("pbix"));
        let cached = hashes(decode_model_cache_sync(&cache, &limits, None).expect("raw cache"));
        assert!(!packed.is_empty());
        assert_eq!(cached, packed, "sample={name}");
    }
}

#[derive(Deserialize)]
struct ExpectedIntSum {
    table: String,
    column: String,
    expected: i64,
}

#[derive(Deserialize)]
struct ExpectedFloatSum {
    table: String,
    column: String,
    expected: f64,
    tol: f64,
}

#[derive(Deserialize)]
struct ExpectedPbixFile {
    path: String,
    partial_sha256: String,
    layout_sha256: String,
    table_count: usize,
    relationship_count: usize,
    expression_count: usize,
    measure_count: usize,
    rows: BTreeMap<String, usize>,
    sums_i64: Vec<ExpectedIntSum>,
    sums_f64: Vec<ExpectedFloatSum>,
}

#[test]
#[ignore = "requires private PBIX expected JSON"]
fn private_files_match_expected_values() {
    let manifest_path = PathBuf::from(
        std::env::var("DATAVIZ_TEST_PBIX_EXPECTED").expect("DATAVIZ_TEST_PBIX_EXPECTED"),
    );
    let raw = std::fs::read_to_string(&manifest_path).expect("read expected json");
    let entries: Vec<ExpectedPbixFile> = serde_json::from_str(&raw).expect("parse expected json");
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

    for entry in entries {
        let candidate = PathBuf::from(&entry.path);
        let path = if candidate.is_absolute() {
            candidate
        } else {
            repo_root.join(candidate)
        };
        let workspace_root = path.parent().expect("parent");

        let partial =
            import_powerbi_pbix_partial_sync(&path, Some(workspace_root)).expect("partial");
        assert_eq!(canonical_json_sha256(&partial), entry.partial_sha256);

        let options = PbixImportOptions {
            workspace_root: Some(workspace_root.to_path_buf()),
            ..Default::default()
        };
        let (layout, _) = import_pbix_report_layout_sync(&path, &options, true).expect("layout");
        assert_eq!(canonical_json_sha256(&layout), entry.layout_sha256);

        let out = decode_pbix_model_sync(&path, &HydrationLimits::default(), None).expect("decode");
        assert_eq!(out.typed_model.tables.len(), entry.table_count);
        assert_eq!(
            out.typed_model.relationships.len(),
            entry.relationship_count
        );
        assert_eq!(out.typed_model.expressions.len(), entry.expression_count);
        assert_eq!(
            out.typed_model
                .tables
                .iter()
                .map(|t| t.measures.len())
                .sum::<usize>(),
            entry.measure_count
        );
        assert_eq!(out.hydration.datasets.len(), entry.rows.len());
        for (name, rows) in &entry.rows {
            assert_eq!(out.hydration.datasets[name].row_count, *rows);
        }
        for sum in &entry.sums_i64 {
            let actual = sum_column_i64(
                &out.hydration.datasets[&sum.table].parquet_path,
                &sum.column,
            );
            assert_eq!(actual, sum.expected);
        }
        for sum in &entry.sums_f64 {
            let actual = sum_column_f64(
                &out.hydration.datasets[&sum.table].parquet_path,
                &sum.column,
            );
            assert!((actual - sum.expected).abs() < sum.tol);
        }
    }
}
