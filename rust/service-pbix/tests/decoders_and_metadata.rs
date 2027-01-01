mod synthetic_model;

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use arrow_array::{Array, Float64Array, Int64Array, StringArray};
use dataviz_service_pbix::vertipaq::{ColumnSchemaEntry, DictionaryValues, parse_dictionary};
use dataviz_service_pbix::xmhuffman::{
    HuffmanTable, decode_page_raw, decompress_encode_array, swap_bytes,
};
use dataviz_service_pbix::xpress8;
use dataviz_service_pbix::{
    DecodeBudget, HydrationLimits, MetadataLimits, PbixRejectionCode, TempSqliteDb,
    decode_layout_bytes, decode_model_cache_sync, decode_pbix_model_sync, decode_scaled_value,
    extract_metadata, invalid_measure_expression, prepare_scaled_offsets, sanitize_model,
    scan_dax_measure_references, verify_measures, verify_model_scan,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use synthetic_model::{
    BitPacked, DECIMAL, INTEGER, ModelColumn, NULL_ID, Storage, TEXT, integer_dictionary,
    pbix_archive, raw_model, raw_model_with_packed, read_column, text_dictionary,
};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn default_budget() -> DecodeBudget {
    DecodeBudget::new(&HydrationLimits::default()).expect("budget")
}

fn from_hex(s: &str) -> Vec<u8> {
    hex::decode(s).expect("hex")
}

fn base_metadata_conn() -> Connection {
    let conn = Connection::open_in_memory().expect("in-memory sqlite");
    conn.execute_batch(
        "CREATE TABLE Role (ID INTEGER, Name TEXT, ModelPermission INTEGER);
         CREATE TABLE RoleMembership (ID INTEGER);
         CREATE TABLE TablePermission (
             ID INTEGER, RoleID INTEGER, TableID INTEGER, FilterExpression TEXT,
             MetadataPermission INTEGER
         );
         CREATE TABLE ColumnPermission (ID INTEGER, TablePermissionID INTEGER);
         CREATE TABLE Model (DefaultMode INTEGER);
         CREATE TABLE CalculationGroup (ID INTEGER, TableID INTEGER);
         CREATE TABLE [Table] (
             ID INTEGER, Name TEXT, IsHidden INTEGER, IsPrivate INTEGER,
             ShowAsVariationsOnly INTEGER, SystemFlags INTEGER
         );
         CREATE TABLE [Column] (
             ID INTEGER, TableID INTEGER, ExplicitName TEXT, InferredName TEXT, Type INTEGER,
             State INTEGER, ExplicitDataType INTEGER, InferredDataType INTEGER, SourceColumn TEXT,
             Expression TEXT, IsHidden INTEGER, IsKey INTEGER, FormatString TEXT,
             SummarizeBy INTEGER, SortByColumnID INTEGER
         );
         CREATE TABLE Partition (
             ID INTEGER, TableID INTEGER, Name TEXT, Type INTEGER, Mode INTEGER, State INTEGER,
             QueryDefinition TEXT, PartitionStorageID INTEGER
         );
         CREATE TABLE PartitionStorage (ID INTEGER, StoragePosition INTEGER, SegmentMapStorageID INTEGER);
         CREATE TABLE SegmentMapStorage (ID INTEGER, RecordCount INTEGER);
         CREATE TABLE Measure (
             ID INTEGER, TableID INTEGER, Name TEXT, Expression TEXT, FormatString TEXT,
             IsHidden INTEGER, State INTEGER
         );
         CREATE TABLE Expression (ID INTEGER, Name TEXT, Kind INTEGER, Expression TEXT);
         CREATE TABLE Relationship (
             ID INTEGER, Name TEXT, Type INTEGER, State INTEGER, IsActive INTEGER,
             CrossFilteringBehavior INTEGER, FromTableID INTEGER, FromColumnID INTEGER,
             FromCardinality INTEGER, ToTableID INTEGER, ToColumnID INTEGER, ToCardinality INTEGER,
             JoinOnDateBehavior INTEGER
         );
         INSERT INTO Model VALUES (0);
         INSERT INTO [Table] VALUES (1, 'Sales', 0, 0, 0, 0);
         INSERT INTO [Column] VALUES (10, 1, 'Amount', NULL, 1, 1, 6, 19, 'Amount', NULL, 0, 0, '', 3, NULL);
         INSERT INTO SegmentMapStorage VALUES (100, 5);
         INSERT INTO PartitionStorage VALUES (10, 0, 100);
         INSERT INTO Partition VALUES (10, 1, 'Sales', 4, 0, 1, 'let s = 1 in s', 10);",
    )
    .expect("seed schema");
    conn
}

fn default_meta_limits() -> MetadataLimits {
    MetadataLimits {
        max_tables: 10,
        max_rows: 1000,
        max_cells: 5000,
    }
}

#[test]
fn xpress8_matches_python_vectors() {
    let budget = default_budget();
    let cases = [
        ("ffffff3f414107000ffe", vec![b'A'; 281]),
        ("ffffff3f414107000fff1501", vec![b'A'; 282]),
        ("ffffff3f414107000fffe303", vec![b'A'; 1000]),
    ];
    for (hex_in, expected) in cases {
        let out = xpress8::decompress(&from_hex(hex_in), expected.len(), &budget).expect("decode");
        assert_eq!(*out, expected);
        assert_eq!(budget.current_allocated(), expected.len());
    }

    let mut mixed_expected = vec![b'A'; 100];
    mixed_expected.extend(vec![b'B'; 50]);
    for _ in 0..20 {
        mixed_expected.extend_from_slice(b"HELLO WORLD ");
    }
    let mixed = xpress8::decompress(
        &from_hex("ff7f002841410700ff494207001848454c4c4f20574f524c44205f000fcb"),
        390,
        &budget,
    )
    .expect("mixed");
    assert_eq!(*mixed, mixed_expected);
    drop(mixed);
    assert_eq!(budget.current_allocated(), 0);

    let mut chunked_expected = mixed_expected;
    chunked_expected.extend_from_slice(b"hello");
    let chunked = xpress8::decompress_chunked(
        &from_hex("86011e00ff7f002841410700ff494207001848454c4c4f20574f524c44205f000fcb0500050068656c6c6f"),
        395,
        &budget,
    )
    .expect("chunked");
    assert_eq!(*chunked, chunked_expected);
}

#[test]
fn xpress8_rejects_malformed_inputs() {
    let budget = default_budget();
    assert!(xpress8::decompress(&from_hex("3fffffff414107000fff1401"), 281, &budget).is_err());
    assert!(xpress8::decompress(&from_hex("000000800700"), 10, &budget).is_err());
    assert!(xpress8::decompress(&from_hex("0000"), 10, &budget).is_err());
    assert!(xpress8::decompress_chunked(&from_hex("0000050068656c6c6f"), 5, &budget).is_err());
}

#[test]
fn xmhuffman_matches_python_vectors() {
    let budget = default_budget();
    let mut enc = [0u8; 128];
    enc[0] = 0x12;
    enc[1] = 0x34;
    let lens = decompress_encode_array(&enc).expect("lens");
    assert_eq!(&lens[..4], &[2, 1, 4, 3]);

    assert_eq!(swap_bytes(b"ABCDE"), from_hex("4241444345"));

    let enc_abc = from_hex(
        "0000000000000000000000000000000000000000000000000000000000000000102200000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
    );
    let table = HuffmanTable::build(&enc_abc).expect("table");
    assert_eq!(table.max_len(), 2);
    assert_eq!(table.entries(), &[16641, 16641, 16898, 17154]);

    let two = decode_page_raw(&[0x00, 0x58], &enc_abc, &[0, 3], 5, true, None, &budget)
        .expect("decode 2");
    assert_eq!(*two, vec![b"AB".to_vec(), b"C".to_vec()]);

    let single = decode_page_raw(&[0x00, 0x58], &enc_abc, &[0], 5, true, Some(0x04), &budget)
        .expect("decode single");
    assert_eq!(*single, vec![b"A\x04B\x04C\x04".to_vec()]);

    assert!(decode_page_raw(&[0x00, 0x58], &enc_abc, &[4, 2], 5, true, None, &budget).is_err());
    assert!(decode_page_raw(&[0x00, 0x58], &enc_abc, &[0], 17, true, None, &budget).is_err());
}

#[test]
fn model_roles_are_extracted_with_their_filters() {
    let conn = base_metadata_conn();
    conn.execute_batch(
        "INSERT INTO Role VALUES (1, 'West', 2);
         INSERT INTO Role VALUES (2, 'Everyone', 2);
         INSERT INTO Role VALUES (3, 'NoColumns', 2);
         INSERT INTO Role VALUES (4, 'Refreshers', 3);
         INSERT INTO Role VALUES (5, 'Admins', 5);
         INSERT INTO Role VALUES (6, 'Unknown', 9);
         INSERT INTO RoleMembership VALUES (1);
         INSERT INTO TablePermission VALUES (1, 1, 1, '[Amount] > 5', 0);
         INSERT INTO TablePermission VALUES (2, 3, 1, NULL, 0);
         INSERT INTO ColumnPermission VALUES (1, 2);",
    )
    .expect("seed roles");
    let extracted = extract_metadata(&conn, &default_meta_limits()).expect("extract");
    assert_eq!(
        extracted.model["roles"],
        serde_json::json!([
            {"name": "West", "modelPermission": "read", "tablePermissions": [
                {"name": "Sales", "filterExpression": "[Amount] > 5"}]},
            {"name": "Everyone", "modelPermission": "read", "tablePermissions": []},
            {"name": "NoColumns", "modelPermission": "read", "objectPermissions": true,
             "tablePermissions": [{"name": "Sales", "filterExpression": ""}]},
            {"name": "Refreshers", "modelPermission": "readRefresh", "tablePermissions": []},
            {"name": "Admins", "modelPermission": "administrator", "tablePermissions": []},
            {"name": "Unknown", "modelPermission": "none", "tablePermissions": []},
        ])
    );
    let open = extract_metadata(&base_metadata_conn(), &default_meta_limits()).expect("extract");
    assert!(open.model.get("roles").is_none());
}

#[test]
fn metadata_rejections_match_python_diagnostics() {
    let cases = [
        (
            "INSERT INTO Role VALUES (1, NULL, 2)",
            PbixRejectionCode::Security,
            "security_role",
        ),
        (
            "INSERT INTO TablePermission VALUES (1, 9, 1, '[Amount] > 5', 0)",
            PbixRejectionCode::Security,
            "security_table_permission",
        ),
        (
            "UPDATE Partition SET Type = 1, PartitionStorageID = NULL",
            PbixRejectionCode::Invalid,
            "partition_record_count",
        ),
        (
            "UPDATE [Column] SET ExplicitDataType = 20",
            PbixRejectionCode::Unsupported,
            "model_no_data_tables",
        ),
        (
            "INSERT INTO Measure VALUES (1, 999, 'Orphan', 'SUM(Sales[Amount])', '', 0, 1)",
            PbixRejectionCode::Invalid,
            "measure_unknown_table",
        ),
        (
            "INSERT INTO Measure VALUES (1, 1, '   ', 'SUM(Sales[Amount])', '', 0, 1)",
            PbixRejectionCode::Invalid,
            "empty_text",
        ),
        (
            "INSERT INTO Measure VALUES (1, 1, 'Amount', 'SUM(Sales[Amount])', '', 0, 1)",
            PbixRejectionCode::Invalid,
            "duplicate_name",
        ),
    ];

    for (sql, expected_code, expected_detail) in cases {
        let conn = base_metadata_conn();
        conn.execute_batch(sql).expect("mutate");
        let err = extract_metadata(&conn, &default_meta_limits()).expect_err(expected_detail);
        assert_eq!(err.code, expected_code, "sql={sql}");
        assert_eq!(err.detail.as_deref(), Some(expected_detail), "sql={sql}");
    }
}

#[test]
fn tables_without_stored_rows_wait_for_a_connection() {
    for change in [
        "UPDATE Model SET DefaultMode = 1; UPDATE Partition SET Mode = 2",
        "UPDATE Partition SET Mode = 1",
        "UPDATE Partition SET Mode = 5, Type = 5",
        "UPDATE Partition SET State = 3; UPDATE [Column] SET State = 3",
    ] {
        let conn = base_metadata_conn();
        conn.execute_batch(change).expect("mutate");
        let extracted = extract_metadata(&conn, &default_meta_limits()).expect(change);
        assert_eq!(extracted.counts, [0], "{change}");
        let table = &extracted.model["tables"][0];
        assert_eq!(table["partitions"][0]["mode"], "external", "{change}");
        assert_eq!(table["columns"][0]["name"], "Amount", "{change}");
    }
    let stored = extract_metadata(&base_metadata_conn(), &default_meta_limits()).expect("extract");
    assert_eq!(stored.model["tables"][0]["partitions"][0]["mode"], "import");
}

#[test]
fn a_column_or_table_that_cannot_be_read_is_left_out() {
    let conn = base_metadata_conn();
    conn.execute_batch(
        "INSERT INTO [Column] VALUES (11, 1, 'Calc', NULL, 2, 5, 6, 19, NULL, '1/0', 0, 0, '', 2, NULL);
         INSERT INTO [Column] VALUES (12, 1, 'Mixed', NULL, 1, 1, 20, 19, 'Mixed', NULL, 0, 0, '', 2, NULL);
         INSERT INTO [Table] VALUES (2, 'Empty', 0, 0, 0, 0);
         INSERT INTO Partition VALUES (20, 2, 'Empty', 4, 0, 1, 'let x = 1 in x', NULL);",
    )
    .expect("mutate");
    let extracted = extract_metadata(&conn, &default_meta_limits()).expect("extract");
    let tables = extracted.model["tables"].as_array().unwrap();
    assert_eq!((tables.len(), extracted.counts.len()), (1, 1));
    assert_eq!(tables[0]["columns"].as_array().unwrap().len(), 1);
    assert_eq!(
        tables[0]["omittedColumns"],
        json!([{"name": "Calc", "dataType": "unavailable"}, {"name": "Mixed", "dataType": "mixed"}])
    );
}

#[test]
fn the_model_culture_is_kept_when_the_file_declares_one() {
    let conn = base_metadata_conn();
    let culture = |conn: &Connection| {
        let extracted = extract_metadata(conn, &default_meta_limits()).expect("extract");
        extracted.model.get("culture").cloned()
    };
    assert_eq!(culture(&conn), None);
    conn.execute_batch("ALTER TABLE Model ADD COLUMN Culture TEXT")
        .expect("column");
    assert_eq!(culture(&conn), None);
    conn.execute_batch("UPDATE Model SET Culture = 'en-US'")
        .expect("culture");
    assert_eq!(culture(&conn), Some("en-US".into()));
}

#[test]
fn calculation_groups_are_left_out_with_the_measures_that_use_them() {
    let conn = base_metadata_conn();
    conn.execute_batch(
        "INSERT INTO [Table] VALUES (2, 'Time Intelligence', 0, 0, 0, 0);
         INSERT INTO [Column] VALUES (20, 2, 'Calculation', NULL, 1, 1, 2, 19, 'Name', NULL, 0, 0, '', 2, NULL);
         INSERT INTO Partition VALUES (20, 2, 'Items', 6, 0, 1, NULL, NULL);
         INSERT INTO CalculationGroup VALUES (1, 2);
         INSERT INTO [Table] VALUES (3, 'Now', 0, 0, 0, 0);
         INSERT INTO [Column] VALUES (30, 3, 'Item', NULL, 1, 1, 2, 19, 'Name', NULL, 0, 0, '', 2, NULL);
         INSERT INTO Partition VALUES (30, 3, 'Items', 6, 0, 1, NULL, NULL);
         INSERT INTO CalculationGroup VALUES (2, 3);
         INSERT INTO Measure VALUES (1, 1, 'Total', 'SUM(Sales[Amount])', '', 0, 1);
         INSERT INTO Measure VALUES (2, 1, 'Last Year', 'CALCULATE([Total], ''time intelligence''[Calculation] = \"LY\")', '', 0, 1);
         INSERT INTO Measure VALUES (3, 1, 'Growth', '[Total] - [Last Year]', '', 0, 1);
         INSERT INTO Measure VALUES (4, 1, 'Clock', 'IF(NOW () > 0, [Total], 0) /* Now[Item] */', '', 0, 1);
         INSERT INTO Measure VALUES (5, 3, 'Picked', 'SELECTEDVALUE(Now[Item])', '', 0, 1);",
    )
    .expect("seed calculation groups");
    let extracted = extract_metadata(&conn, &default_meta_limits()).expect("extract");
    let tables = extracted.model["tables"].as_array().expect("tables");
    let names: Vec<&str> = tables.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, ["Sales", "Now"]);
    assert_eq!(tables[1]["columns"], serde_json::json!([]));
    assert_eq!(extracted.counts, [5, 0]);
    assert_eq!(
        extracted.model["calculationGroups"],
        serde_json::json!(["Time Intelligence", "Now"])
    );
    let reasons: Vec<_> = tables
        .iter()
        .flat_map(|table| table["measures"].as_array().expect("measures"))
        .map(|m| (m["name"].as_str(), m["invalidReason"].as_str()))
        .collect();
    assert_eq!(
        reasons,
        [
            (Some("Total"), None),
            (Some("Last Year"), Some("measure_calculation_group")),
            (Some("Growth"), Some("measure_calculation_group")),
            (Some("Clock"), None),
            (Some("Picked"), Some("measure_calculation_group")),
        ]
    );
    assert_eq!(verify_measures(&extracted.model).expect("verify").len(), 3);
    conn.execute_batch(
        "CREATE TABLE CalculationItem (ID INTEGER, CalculationGroupID INTEGER, Name TEXT, State INTEGER, Expression TEXT);
         CREATE TABLE CalculationExpression (ID INTEGER, CalculationGroupID INTEGER, Expression TEXT);
         INSERT INTO CalculationItem VALUES (1, 1, 'LY', 1, 'CALCULATE(SELECTEDMEASURE(), Sales[Amount] = 1)');
         INSERT INTO CalculationExpression VALUES (1, 2, 'SELECTEDMEASURE()');",
    )
    .expect("seed calculation items");
    let shown = |conn: &Connection| {
        let model = extract_metadata(conn, &default_meta_limits())
            .expect("extract")
            .model;
        let measures = model["tables"][0]["measures"].as_array().expect("measures");
        measures[1..3]
            .iter()
            .map(|m| m["expression"].as_str().expect("expression").to_owned())
            .collect::<Vec<_>>()
    };
    let converted = [
        "CALCULATE([Total], Sales[Amount] = 1)",
        "[Total] - [Last Year]",
    ];
    let refused = vec![r#"ERROR("pbix_invalid_measure:measure_calculation_group")"#; 2];
    assert_eq!(shown(&conn), converted);
    for change in [
        "UPDATE CalculationItem SET State = 5",
        "UPDATE CalculationItem SET State = 1; UPDATE CalculationExpression SET Expression = '0'",
    ] {
        conn.execute_batch(change).expect("change");
        assert_eq!(shown(&conn), refused);
    }
}

#[test]
fn a_stored_column_may_use_a_measure_left_out_with_its_calculation_group() {
    let extract = |expression: &str| {
        let conn = base_metadata_conn();
        conn.execute_batch(&format!(
            "INSERT INTO [Table] VALUES (2, 'Shift', 0, 0, 0, 0);
             INSERT INTO [Column] VALUES (20, 2, 'Item', NULL, 1, 1, 2, 19, 'Name', NULL, 0, 0, '', 2, NULL);
             INSERT INTO Partition VALUES (20, 2, 'Items', 6, 0, 1, NULL, NULL);
             INSERT INTO CalculationGroup VALUES (1, 2);
             INSERT INTO Measure VALUES (1, 1, 'Shifted', 'CALCULATE(1, Shift[Item] = \"A\")', '', 0, 1);
             INSERT INTO Measure VALUES (2, 1, 'Nested', '[Shifted] + 1', '', 0, 1);
             INSERT INTO Measure VALUES (3, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 5);
             INSERT INTO Measure VALUES (4, 1, 'Mixed', '[Nested] + [Broken]', '', 0, 1);
             INSERT INTO [Column] VALUES (11, 1, 'Calc', NULL, 2, 1, 6, 19, NULL, '{expression}', 0, 0, '', 2, NULL);"
        ))
        .expect("seed");
        extract_metadata(&conn, &default_meta_limits())
    };
    let mut model = extract("[Shifted] * 2").expect("extract").model;
    let nested = extract("[Nested] * 2").expect("extract").model;
    assert_eq!(verify_measures(&nested).expect("verify").len(), 4);
    let column = model["tables"][0]["columns"]
        .as_array()
        .and_then(|columns| columns.iter().position(|column| column["name"] == "Calc"))
        .expect("column");
    assert_eq!(verify_measures(&model).expect("verify").len(), 4);
    for expression in [
        "[Broken]",
        "[Mixed]",
        "[Shifted] + [Broken]",
        "[Shifted] + \"open",
    ] {
        let error = extract(expression).expect_err(expression);
        assert_eq!(error.detail.as_deref(), Some("column_state_error"));
        model["tables"][0]["columns"][column]["expression"] = json!(expression);
        let error = verify_measures(&model).expect_err(expression);
        assert_eq!(error.detail.as_deref(), Some("column_state_error"));
    }
}

#[test]
fn invalid_measures_neutralized_transitively() {
    let conn = base_metadata_conn();
    conn.execute_batch(
        "INSERT INTO [Column] VALUES (11, 1, 'CalcLocal', NULL, 2, 1, 6, 19, NULL, '[Amount] * 2', 0, 0, '', 2, NULL);
         INSERT INTO [Table] VALUES (2, '_Measures', 0, 0, 0, 0);
         INSERT INTO Partition VALUES (20, 2, '_Measures', 4, 0, 1, 'let m = 1 in m', NULL);
         INSERT INTO [Table] VALUES (3, 'O''Brien', 0, 0, 0, 0);
         INSERT INTO Partition VALUES (30, 3, 'O''Brien', 4, 0, 1, 'let m = 1 in m', NULL);
         INSERT INTO Measure VALUES (1, 2, 'Amount', 'SUM(Sales[Amount])', '', 0, 5);
         INSERT INTO Measure VALUES (2, 3, 'Bad]Metric', '1 + 1', '', 0, 10);
         INSERT INTO Measure VALUES (3, 1, 'DirectDep', '[Amount]', '', 0, 1);
         INSERT INTO Measure VALUES (4, 1, 'TransitiveDep', 'IFERROR([DirectDep], 0)', '', 0, 1);
         INSERT INTO Measure VALUES (5, 1, 'QualifiedDep', '''O''''Brien''[Bad]]Metric] + 1', '', 0, 1);
         INSERT INTO Measure VALUES (6, 1, 'VarReturnDep', 'VAR x = 1 RETURN [Bad]]Metric]', '', 0, 1);
         INSERT INTO Measure VALUES (7, 1, 'UnclosedDax', '1 + \"unterminated', '', 0, 1);
         INSERT INTO Measure VALUES (8, 1, 'CycleA', '[CycleB] + [Amount]', '', 0, 1);
         INSERT INTO Measure VALUES (9, 1, 'CycleB', '[CycleA]', '', 0, 1);
         INSERT INTO Measure VALUES (10, 1, 'ValidColumnSum', 'SUM(Sales[Amount])', '', 0, 1);
         INSERT INTO Measure VALUES (11, 1, 'ValidStringAndComment', '-- [Amount]
/* [Bad]]Metric] */ \"[Amount]\"', '', 0, 1);",
    )
    .expect("seed measures");

    let extracted = extract_metadata(&conn, &default_meta_limits()).expect("extract");
    assert_eq!(extracted.counts, vec![5, 0, 0]);
    let summary = verify_measures(&extracted.model).expect("verify");
    assert_eq!(summary.len(), 9);

    let mut by_name = std::collections::HashMap::new();
    for table in extracted.model["tables"].as_array().expect("tables") {
        for m in table["measures"].as_array().expect("measures") {
            by_name.insert(m["name"].as_str().expect("name").to_owned(), m.clone());
        }
    }
    assert_eq!(
        by_name["Amount"]["invalidReason"].as_str(),
        Some("measure_state_semantic_error")
    );
    assert_eq!(
        by_name["Bad]Metric"]["invalidReason"].as_str(),
        Some("measure_state_syntax_error")
    );
    for dep in [
        "DirectDep",
        "TransitiveDep",
        "QualifiedDep",
        "VarReturnDep",
        "UnclosedDax",
        "CycleA",
        "CycleB",
    ] {
        assert_eq!(
            by_name[dep]["invalidReason"].as_str(),
            Some("measure_state_dependency_error")
        );
        assert_eq!(
            by_name[dep]["expression"].as_str(),
            Some(
                invalid_measure_expression("measure_state_dependency_error")
                    .expect("expr")
                    .as_str()
            )
        );
    }
    assert!(by_name["ValidColumnSum"].get("invalidReason").is_none());
    assert!(
        by_name["ValidStringAndComment"]
            .get("invalidReason")
            .is_none()
    );

    let mut measures_cf = HashSet::new();
    measures_cf.insert("amount".to_owned());
    let mut cols_cf = HashSet::new();
    cols_cf.insert(("sales".to_owned(), "amount".to_owned()));
    assert_eq!(
        scan_dax_measure_references("SUM(Sales[Amount])", &measures_cf, &cols_cf, None),
        Some(HashSet::new())
    );
}

#[test]
fn power_of_ten_magnitudes_decode_exactly() {
    let entry = |data_type, base_id, magnitude| ColumnSchemaEntry {
        table_name: "T".to_owned(),
        column_name: "A".to_owned(),
        dictionary: None,
        dictionary_type: Some(2),
        hidx: None,
        idfs: vec![],
        data_type,
        base_id: Some(base_id),
        magnitude: Some(magnitude),
    };
    for (data_type, base_id, magnitude, scale) in [
        (6, 12.0, 0.01, 100),
        (6, 7.0, 0.001, 1_000),
        (6, 3.0, 1e-6, 1_000_000),
        (10, -2.0, 1e-6, 1_000_000),
        (6, 0.0, 1e-15, 1_000_000_000_000_000),
    ] {
        let offsets = prepare_scaled_offsets(&[entry(data_type, base_id, magnitude)]).unwrap();
        let offset = offsets["T"]["A"];
        assert_eq!(offset.scale, scale);
        assert_eq!(
            decode_scaled_value(5, offset).unwrap(),
            (5 + base_id as i64) * scale
        );
    }
    let huge = prepare_scaled_offsets(&[entry(6, 0.0, 1e-15)]).unwrap()["T"]["A"];
    assert!(decode_scaled_value(10_000, huge).is_err());
    for (data_type, magnitude) in [(6, 0.02), (6, 10.0), (10, 100.0), (6, 1e-16), (6, -0.1)] {
        let error = prepare_scaled_offsets(&[entry(data_type, 0.0, magnitude)]).unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("value_encoded_magnitude"));
    }
}

#[test]
fn binary_columns_are_omitted_with_their_references() {
    let conn = base_metadata_conn();
    conn.execute_batch(
        "INSERT INTO [Column] VALUES (11, 1, 'Photo', NULL, 1, 3, 17, 19, 'Photo', NULL, 0, 0, '', 2, NULL);
         INSERT INTO [Column] VALUES (12, 1, 'Label', NULL, 1, 1, 2, 19, 'Label', NULL, 0, 0, '', 2, 11);
         INSERT INTO [Column] VALUES (13, 1, 'Thumb', NULL, 1, 1, 1, 17, 'Thumb', NULL, 1, 0, '', 2, NULL);
         INSERT INTO Relationship VALUES (1, 'photos', 1, 1, 1, 1, 1, 11, 2, 1, 10, 1, 1);
         INSERT INTO Measure VALUES (1, 1, 'Photos', 'COUNTA(Sales[Photo])', '', 0, 1);",
    )
    .expect("seed binary columns");
    let model = extract_metadata(&conn, &default_meta_limits())
        .expect("extract")
        .model;
    let table = &model["tables"][0];
    let names: Vec<_> = table["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|column| column["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Amount", "Label"]);
    assert!(table["columns"][1].get("sortByColumn").is_none());
    assert_eq!(
        table["omittedColumns"],
        json!([
            {"name": "Photo", "dataType": "binary"},
            {"name": "Thumb", "dataType": "binary"},
        ])
    );
    assert_eq!(table["measures"].as_array().unwrap().len(), 1);
    assert_eq!(model["relationships"], json!([]));
    verify_measures(&model).expect("measures");
}

#[test]
fn a_tenths_magnitude_decodes_at_its_limits() {
    let base = 9_007_194_959_773_695_i64;
    let schema = vec![ColumnSchemaEntry {
        table_name: "T".to_owned(),
        column_name: "A".to_owned(),
        dictionary: None,
        dictionary_type: Some(2),
        hidx: None,
        idfs: vec![],
        data_type: 6,
        base_id: Some(base as f64),
        magnitude: Some(0.1),
    }];
    let offsets = prepare_scaled_offsets(&schema).expect("offsets");
    assert_eq!(
        decode_scaled_value(2, offsets["T"]["A"]).expect("min"),
        90_071_949_597_736_970
    );
    assert_eq!(
        decode_scaled_value(u64::from(u32::MAX), offsets["T"]["A"]).expect("max"),
        90_071_992_547_409_900
    );
    assert!(decode_scaled_value(u64::from(u32::MAX) + 1, offsets["T"]["A"]).is_err());
}

#[test]
fn sanitize_model_redacts_secrets_and_parameters() {
    let model = json!({
        "expressions": [{"name": "API Key", "expression": "\"synthetic_marker\""}],
        "tables": [
            {"partitions": [{"source": {"expression": "let Password=\"synthetic_marker\" in 0"}}]}
        ],
    });
    let (safe, report) = sanitize_model(&model).expect("sanitize");
    assert!(!safe.to_string().contains("synthetic_marker"));
    assert_eq!(report.status(), "warning");
    assert_eq!(report.redactions, 2);

    let (verified, merged) = verify_model_scan(&safe, &report).expect("verify");
    assert_eq!(verified, safe);
    assert_eq!(merged.redactions, 2);
}

#[test]
fn corrupt_model_is_refused_and_utf16_layout_decodes() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("synthetic_marker.pbix");
    {
        let file = File::create(&path).expect("create");
        let mut zip = ZipWriter::new(file);
        zip.start_file(
            "DataModel",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .expect("start");
        zip.write_all(b"synthetic_marker").expect("write");
        zip.finish().expect("finish");
    }
    let err =
        decode_pbix_model_sync(&path, &HydrationLimits::default(), None).expect_err("must fail");
    assert_eq!(err.code, PbixRejectionCode::Invalid);
    assert_eq!(err.reason, "pbix_model_invalid");

    let (utf16_text, enc) = decode_layout_bytes(&[0xff, 0xfe, b'{', 0, b'}', 0]).expect("utf16");
    assert_eq!(utf16_text, "{}");
    assert_eq!(enc, "utf-16-bom");
}

#[test]
fn a_raw_model_cache_decodes_like_the_same_model_in_a_pbix() {
    let raw = raw_model(
        &base_metadata_conn(),
        &[
            ModelColumn {
                name: "Amount",
                data_type: INTEGER,
                storage: Storage::Dictionary(integer_dictionary(&[70, -4])),
                runs: vec![(4, 2), (NULL_ID, 1), (3, 2)],
            },
            ModelColumn {
                name: "Region",
                data_type: TEXT,
                storage: Storage::Dictionary(text_dictionary(&[(&["West", ""], 2), (&["Año"], 1)])),
                runs: vec![(5, 3), (4, 1), (3, 1)],
            },
            ModelColumn {
                name: "Price",
                data_type: DECIMAL,
                storage: Storage::Encoded {
                    hierarchy: true,
                    base_id: -20_005.0,
                    magnitude: 1.0,
                },
                runs: vec![(5, 2), (NULL_ID, 1), (32_505, 2)],
            },
            ModelColumn {
                name: "Empty",
                data_type: TEXT,
                storage: Storage::Blank,
                runs: vec![(NULL_ID, 5)],
            },
        ],
    );
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("cache.abf");
    let pbix = dir.path().join("model.pbix");
    std::fs::write(&cache, &raw).expect("cache");
    std::fs::write(&pbix, pbix_archive(&raw)).expect("pbix");
    let limits = HydrationLimits::default();
    let from_cache = decode_model_cache_sync(&cache, &limits, None).expect("raw cache");
    let from_pbix = decode_pbix_model_sync(&pbix, &limits, None).expect("pbix");

    assert_eq!(from_cache.model, from_pbix.model);
    assert_eq!(from_cache.hydration.sources, from_pbix.hydration.sources);
    let [cached, packed] = [&from_cache, &from_pbix].map(|output| &output.hydration.datasets);
    assert!(cached.keys().eq(["Sales"]) && packed.keys().eq(["Sales"]));
    let (cached, packed) = (&cached["Sales"], &packed["Sales"]);
    assert_eq!(cached.schema, packed.schema);
    assert_eq!(cached.row_count, packed.row_count);
    let stored = |path: &Path| std::fs::read(path).expect("parquet");
    assert_eq!(stored(&cached.parquet_path), stored(&packed.parquet_path));

    let amounts = Int64Array::from(vec![Some(-4), Some(-4), None, Some(70), Some(70)]);
    assert_eq!(read_column(cached, "Amount").to_data(), amounts.to_data());
    let regions = StringArray::from(vec!["Año", "Año", "Año", "", "West"]);
    let found = read_column(cached, "Region");
    assert!(
        found
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap()
            .iter()
            .eq(regions.iter())
    );
    let prices = Float64Array::from(vec![Some(-2.0), Some(-2.0), None, Some(1.25), Some(1.25)]);
    assert_eq!(read_column(cached, "Price").to_data(), prices.to_data());
    assert_eq!(read_column(cached, "Empty").null_count(), 5);
}

#[test]
fn imported_layout_keeps_custom_roles_and_marks_only_whole_days() {
    let date = |name, magnitude| ModelColumn {
        name,
        data_type: 9,
        storage: Storage::Encoded {
            hierarchy: false,
            base_id: 45000.0,
            magnitude,
        },
        runs: vec![(3, 3), (7, 2)],
    };
    let raw = raw_model(
        &base_metadata_conn(),
        &[date("Day", 1.0), date("Moment", 2.0)],
    );
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("roles.pbix");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for (name, body) in [
        ("Report/definition/report.json", "{}"),
        (
            "Report/definition/pages/pages.json",
            r#"{"pageOrder":["p1"]}"#,
        ),
        ("Report/definition/pages/p1/page.json", r#"{"name":"p1"}"#),
        (
            "Report/definition/pages/p1/visuals/v1/visual.json",
            r#"{"name":"v1","position":{"x":1,"y":2},"visual":{"visualType":"gantt1"}}"#,
        ),
        (
            "Report/CustomVisuals/gantt1/resources/gantt1.pbiviz.json",
            r#"{"capabilities":{"dataRoles":[{"name":"task","kind":"Grouping"}]}}"#,
        ),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.start_file(
        "DataModel",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(&raw).unwrap();
    drop(zip.finish().unwrap());
    let imported =
        dataviz_service_pbix::import_pbix_with_security_sync(&path, &Default::default(), None)
            .unwrap();
    let root = imported.ast.root;
    let page = root.children[0]
        .children
        .iter()
        .find(|node| node.kind == "page")
        .unwrap();
    let visual = page
        .children
        .iter()
        .find(|node| node.kind == "visual")
        .unwrap();
    assert_eq!(
        visual.raw_payload.as_ref().unwrap()["dataRoles"],
        json!([{"name":"task","kind":"Grouping"}])
    );
    let fields = &root.children.last().unwrap().children[0].children;
    let marked = |name: &str| {
        fields
            .iter()
            .find(|field| field.name == name)
            .unwrap()
            .attributes
            .get("snapshot_whole_days")
    };
    assert_eq!(marked("Day"), Some(&Value::Bool(true)));
    assert_eq!(marked("Moment"), None);
}

#[test]
fn value_encoded_columns_decode_without_a_hierarchy_file() {
    let encoded = |name, data_type, base_id, magnitude| ModelColumn {
        name,
        data_type,
        storage: Storage::Encoded {
            hierarchy: false,
            base_id,
            magnitude,
        },
        runs: vec![(NULL_ID, 1), (3, 3), (7, 1)],
    };
    let raw = raw_model(
        &base_metadata_conn(),
        &[
            encoded("Whole", INTEGER, -5.0, 1.0),
            encoded("Scaled", INTEGER, -5.0, 0.01),
            encoded("Price", DECIMAL, -5.0, 0.001),
            ModelColumn {
                name: "Empty",
                data_type: INTEGER,
                storage: Storage::Blank,
                runs: vec![(NULL_ID, 5)],
            },
        ],
    );
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("cache.abf");
    std::fs::write(&cache, raw).expect("cache");
    let output =
        decode_model_cache_sync(&cache, &HydrationLimits::default(), None).expect("decode");
    let sales = &output.hydration.datasets["Sales"];
    for (name, low, high) in [("Whole", -2, 2), ("Scaled", -200, 200)] {
        let expected = Int64Array::from(vec![None, Some(low), Some(low), Some(low), Some(high)]);
        assert_eq!(read_column(sales, name).to_data(), expected.to_data());
    }
    let prices = Float64Array::from(vec![None, Some(-0.2), Some(-0.2), Some(-0.2), Some(0.2)]);
    assert_eq!(read_column(sales, "Price").to_data(), prices.to_data());
    assert_eq!(read_column(sales, "Empty").null_count(), 5);
}

fn sales_model(conn: &Connection) -> Vec<u8> {
    raw_model(
        conn,
        &[ModelColumn {
            name: "Region",
            data_type: TEXT,
            storage: Storage::Dictionary(text_dictionary(&[(&["West", "East"], 2)])),
            runs: vec![(3, 2), (4, 3)],
        }],
    )
}

#[test]
fn the_unpacked_model_counts_towards_the_memory_limit() {
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("cache.abf");
    let raw = sales_model(&base_metadata_conn());
    std::fs::write(&cache, &raw).expect("cache");
    let decode = |max_memory_bytes| {
        let limits = HydrationLimits {
            max_memory_bytes,
            ..HydrationLimits::default()
        };
        decode_model_cache_sync(&cache, &limits, None).map(|_| ())
    };
    decode(raw.len() + 4_096).expect("the model fits");
    let archive = dir.path().join("sales.pbix");
    std::fs::write(&archive, pbix_archive(&raw)).unwrap();
    let limits = HydrationLimits {
        max_memory_bytes: raw.len() + 4_096,
        ..HydrationLimits::default()
    };
    decode_pbix_model_sync(&archive, &limits, None)
        .expect("streamed archive fits the cache budget");
    let error = decode(raw.len()).expect_err("must be refused");
    assert_eq!(error.code, PbixRejectionCode::Budget);
    assert_eq!(error.detail.as_deref(), Some("MemoryError"));
}

#[test]
fn a_column_without_encoding_is_blank_only_when_its_ids_are() {
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("cache.abf");
    let decode = |id| {
        let raw = raw_model(
            &base_metadata_conn(),
            &[ModelColumn {
                name: "Lost",
                data_type: INTEGER,
                storage: Storage::Blank,
                runs: vec![(id, 5)],
            }],
        );
        std::fs::write(&cache, raw).expect("cache");
        decode_model_cache_sync(&cache, &HydrationLimits::default(), None)
    };
    let output = decode(NULL_ID).expect("blank");
    let lost = read_column(&output.hydration.datasets["Sales"], "Lost");
    assert_eq!(lost.null_count(), 5);
    let error = decode(3).map(|_| ()).expect_err("must be refused");
    assert_eq!(error.code, PbixRejectionCode::Unsupported);
    assert_eq!(
        error.detail.as_deref(),
        Some("column_values_without_encoding")
    );
}

#[test]
fn a_view_never_stands_in_for_a_metadata_table() {
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("cache.abf");
    let decode = |sql: &str| {
        let conn = base_metadata_conn();
        conn.execute_batch(sql).expect("view");
        std::fs::write(&cache, sales_model(&conn)).expect("cache");
        decode_model_cache_sync(&cache, &HydrationLimits::default(), None).map(|_| ())
    };
    decode("CREATE VIEW Unrelated AS SELECT 1").expect("an unread view is harmless");
    let error = decode(
        "DROP TABLE Expression;
         CREATE VIEW Expression AS WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n)
         SELECT x AS ID, 'n' || x AS Name, 0 AS Kind, '1' AS Expression FROM n;",
    )
    .expect_err("must be refused");
    assert_eq!(error.code, PbixRejectionCode::Invalid);
    assert_eq!(error.detail.as_deref(), Some("SQLError"));
}

#[test]
fn metadata_queries_stop_at_the_deadline() {
    let budget = DecodeBudget::new(&HydrationLimits {
        max_seconds: 0.2,
        ..HydrationLimits::default()
    })
    .expect("budget");
    let db = TempSqliteDb::open_from_bytes(&[], &budget).expect("open");
    let endless = db.conn().query_row(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n) SELECT COUNT(*) FROM n",
        [],
        |row| row.get::<_, i64>(0),
    );
    assert!(endless.is_err());
    let error = budget.check_deadline().expect_err("expired");
    assert_eq!(error.detail.as_deref(), Some("timeout"));
}

#[test]
fn dictionary_pages_must_hold_the_strings_they_declare() {
    let parse = |pages: &[(&[&str], u64)]| {
        parse_dictionary(&text_dictionary(pages), &default_budget())
            .map(|values| values.into_parts().0)
            .map_err(|error| error.detail)
    };
    let Ok(DictionaryValues::Strings(texts)) = parse(&[(&["a", ""], 2), (&[], 0), (&["b"], 1)])
    else {
        panic!("a consistent dictionary must be accepted");
    };
    assert_eq!(texts, ["a", "", "b"]);
    for declared in [1, 3] {
        let error = parse(&[(&["a", "b"], declared), (&["c"], 1)]).unwrap_err();
        assert_eq!(error.as_deref(), Some("vertipaq_page_strings"));
    }

    let mut stray = text_dictionary(&[(&["a"], 1)]);
    stray.truncate(stray.len() - 12);
    stray.extend(1_u64.to_le_bytes());
    stray.extend(8_u32.to_le_bytes());
    stray.extend([0_u32, 5].map(u32::to_le_bytes).concat());
    let error = parse_dictionary(&stray, &default_budget()).unwrap_err();
    assert_eq!(error.detail.as_deref(), Some("vertipaq_page_strings"));

    let mut compressed = 2_i32.to_le_bytes().to_vec();
    compressed.extend([0_u8; 24 + 8 + 1 + 8]);
    compressed.extend(1_u64.to_le_bytes());
    compressed.extend([0_u8; 8 + 1 + 8]);
    let declared = compressed.len();
    compressed.extend(0_u64.to_le_bytes());
    compressed.push(1);
    compressed.extend([0xdd_u8, 0xcc, 0xbb, 0xaa]);
    compressed.extend([0_u8; 4 + 4 + 8 + 4 + 128 + 8]);
    compressed.extend([0xcd_u8, 0xab, 0xcd, 0xab]);
    compressed.extend(0_u64.to_le_bytes());
    compressed.extend(8_u32.to_le_bytes());
    assert!(parse_dictionary(&compressed, &default_budget()).is_ok());
    compressed[declared] = 1;
    let error = parse_dictionary(&compressed, &default_budget()).unwrap_err();
    assert_eq!(error.detail.as_deref(), Some("vertipaq_page_strings"));
}

#[test]
fn a_raw_model_cache_is_refused_when_missing_damaged_or_too_large() {
    let dir = TempDir::new().expect("tempdir");
    let refused = |path: &Path| {
        let error = decode_model_cache_sync(path, &HydrationLimits::default(), None)
            .expect_err("must be refused");
        (error.code, error.detail.unwrap_or_default())
    };
    let invalid = |detail: &str| (PbixRejectionCode::Invalid, detail.to_owned());
    assert_eq!(
        refused(&dir.path().join("absent.abf")),
        invalid("invalid_path")
    );
    assert_eq!(refused(dir.path()), invalid("invalid_path"));
    let path = dir.path().join("cache.abf");
    std::fs::write(&path, b"model-cache").expect("write");
    assert_eq!(refused(&path), invalid("RuntimeError"));
    File::create(&path)
        .and_then(|file| file.set_len(256 * 1024 * 1024 + 1))
        .expect("resize");
    assert_eq!(
        refused(&path),
        (PbixRejectionCode::Budget, "output_limit".to_owned())
    );
}

#[test]
fn a_pbix_over_the_archive_limits_is_not_reported_as_damaged() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("model.pbix");
    let refused = |archive: &[u8]| {
        std::fs::write(&path, archive).expect("write");
        let error = decode_pbix_model_sync(&path, &HydrationLimits::default(), None)
            .expect_err("must be refused");
        (error.code, error.detail.unwrap_or_default())
    };
    let mut archive = pbix_archive(b"model");
    let declared_files = archive.len() - 12;
    archive[declared_files..declared_files + 2].copy_from_slice(&20_001_u16.to_le_bytes());
    assert_eq!(
        refused(&archive),
        (PbixRejectionCode::Budget, "output_limit".to_owned())
    );
    assert_eq!(
        refused(b"not an archive"),
        (PbixRejectionCode::Invalid, "BadZipFile".to_owned())
    );
}

#[test]
fn large_segment_decodes_across_windows_under_tight_memory_cap() {
    const TOTAL_ROWS: usize = 300_000;
    const PACKED_COUNT: usize = 103_410;
    let raw_for = |k: usize| -> u64 {
        if k.is_multiple_of(5) {
            0
        } else {
            (k % 15 + 1) as u64
        }
    };
    let mut words = vec![0_u64; PACKED_COUNT.div_ceil(16)];
    for k in 0..PACKED_COUNT {
        words[k / 16] |= raw_for(k) << ((k % 16) * 4);
    }
    let packed = BitPacked {
        bit_width: 4,
        count: PACKED_COUNT as u64,
        words,
    };
    let runs = vec![
        (10, 65_530),
        (u32::MAX, 30),
        (12, 65_500),
        (NULL_ID, 30),
        (15, 65_530),
        (u32::MAX - 30, 103_380),
    ];
    let dict_values: Vec<i64> = (1..=15).map(|n| n * 100).collect();
    let encoded_col = ModelColumn {
        name: "EncodedVal",
        data_type: INTEGER,
        storage: Storage::Encoded {
            hierarchy: false,
            base_id: -3.0,
            magnitude: 1.0,
        },
        runs: runs.clone(),
    };
    let dict_col = ModelColumn {
        name: "DictVal",
        data_type: INTEGER,
        storage: Storage::Dictionary(integer_dictionary(&dict_values)),
        runs,
    };
    let conn = base_metadata_conn();
    conn.execute(
        "UPDATE SegmentMapStorage SET RecordCount = ?1",
        [TOTAL_ROWS as i64],
    )
    .expect("count");
    let raw = raw_model_with_packed(
        &conn,
        &[(&encoded_col, Some(&packed)), (&dict_col, Some(&packed))],
    );
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("windowed.abf");
    std::fs::write(&cache, raw).expect("cache");
    let limits = HydrationLimits {
        max_memory_bytes: 7 * 1024 * 1024,
        ..HydrationLimits::default()
    };
    let out = decode_model_cache_sync(&cache, &limits, None).expect("windowed decode");
    let sales = &out.hydration.datasets["Sales"];
    assert_eq!(sales.row_count, TOTAL_ROWS);

    let expected_id = |r: usize| -> Option<u64> {
        if r < 65_530 {
            Some(10)
        } else if r < 65_560 {
            let raw = raw_for(r - 65_530);
            (raw != 0).then_some(raw + 2)
        } else if r < 131_060 {
            Some(12)
        } else if r < 131_090 {
            None
        } else if r < 196_620 {
            Some(15)
        } else {
            let raw = raw_for(30 + (r - 196_620));
            (raw != 0).then_some(raw + 2)
        }
    };

    let reader =
        ParquetRecordBatchReaderBuilder::try_new(File::open(&sales.parquet_path).expect("parquet"))
            .expect("builder")
            .build()
            .expect("reader");
    let mut row = 0usize;
    for batch in reader {
        let batch = batch.expect("batch");
        let enc = batch
            .column_by_name("EncodedVal")
            .expect("EncodedVal")
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("Int64");
        let dict = batch
            .column_by_name("DictVal")
            .expect("DictVal")
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("Int64");
        for i in 0..batch.num_rows() {
            let id = expected_id(row);
            let exp_enc = id.map(|v| v as i64 - 3);
            let exp_dict = id.map(|v| (v as i64 - 2) * 100);
            let got_enc = enc.is_valid(i).then(|| enc.value(i));
            let got_dict = dict.is_valid(i).then(|| dict.value(i));
            assert_eq!(got_enc, exp_enc, "EncodedVal row={row}");
            assert_eq!(got_dict, exp_dict, "DictVal row={row}");
            row += 1;
        }
    }
    assert_eq!(row, TOTAL_ROWS);
}

#[test]
#[ignore = "synthetic 1M x 40 memory measurement"]
fn synthetic_1m_by_40_numeric_model() {
    const NAMES: [&str; 40] = [
        "C00", "C01", "C02", "C03", "C04", "C05", "C06", "C07", "C08", "C09", "C10", "C11", "C12",
        "C13", "C14", "C15", "C16", "C17", "C18", "C19", "C20", "C21", "C22", "C23", "C24", "C25",
        "C26", "C27", "C28", "C29", "C30", "C31", "C32", "C33", "C34", "C35", "C36", "C37", "C38",
        "C39",
    ];
    let columns: Vec<ModelColumn> = NAMES
        .iter()
        .enumerate()
        .map(|(i, &name)| ModelColumn {
            name,
            data_type: INTEGER,
            storage: Storage::Encoded {
                hierarchy: false,
                base_id: i as f64,
                magnitude: 1.0,
            },
            runs: vec![
                (3 + i as u32, 250_000),
                (4 + i as u32, 250_000),
                (5 + i as u32, 250_000),
                (6 + i as u32, 250_000),
            ],
        })
        .collect();
    let conn = base_metadata_conn();
    conn.execute("UPDATE SegmentMapStorage SET RecordCount = 1000000", [])
        .expect("count");
    let raw = raw_model(&conn, &columns);
    let dir = TempDir::new().expect("tempdir");
    let cache = dir.path().join("1m40.abf");
    std::fs::write(&cache, raw).expect("cache");
    let out =
        decode_model_cache_sync(&cache, &HydrationLimits::default(), None).expect("decode 1M x 40");
    let sales = &out.hydration.datasets["Sales"];
    assert_eq!(sales.row_count, 1_000_000);
    let sha = hex::encode(Sha256::digest(
        std::fs::read(&sales.parquet_path).expect("parquet"),
    ));
    println!("rows={} parquet_sha256={sha}", sales.row_count);
}
