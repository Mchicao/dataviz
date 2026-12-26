mod synthetic_model;

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use arrow_array::{Array, Float64Array, Int64Array, StringArray};
use dataviz_service_pbix::is_valid_naive_temporal;
use dataviz_service_pbix::vertipaq::{ColumnSchemaEntry, DictionaryValues, parse_dictionary};
use dataviz_service_pbix::xmhuffman::{
    HuffmanTable, decode_page_raw, decompress_encode_array, swap_bytes,
};
use dataviz_service_pbix::xpress8;
use dataviz_service_pbix::{
    DecodeBudget, HydrationLimits, MetadataLimits, PbixRejectionCode, TempSqliteDb,
    decode_layout_bytes, decode_model_cache_sync, decode_pbix_model_sync, decode_scaled_value,
    extract_metadata, import_powerbi_pbix_partial_sync, invalid_measure_expression,
    is_allowed_diagnostic, prepare_scaled_offsets, sanitize_layout, sanitize_model,
    scan_dax_measure_references, verify_measures, verify_model_scan,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use synthetic_model::{
    DECIMAL, INTEGER, ModelColumn, NULL_ID, Storage, TEXT, integer_dictionary, pbix_archive,
    raw_model, read_column, text_dictionary,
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
        assert_eq!(out, expected);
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
    assert_eq!(mixed, mixed_expected);

    let mut chunked_expected = mixed_expected;
    chunked_expected.extend_from_slice(b"hello");
    let chunked = xpress8::decompress_chunked(
        &from_hex("86011e00ff7f002841410700ff494207001848454c4c4f20574f524c44205f000fcb0500050068656c6c6f"),
        395,
        &budget,
    )
    .expect("chunked");
    assert_eq!(chunked, chunked_expected);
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
    assert_eq!(two, vec![b"AB".to_vec(), b"C".to_vec()]);

    let single = decode_page_raw(&[0x00, 0x58], &enc_abc, &[0], 5, true, Some(0x04), &budget)
        .expect("decode single");
    assert_eq!(single, vec![b"A\x04B\x04C\x04".to_vec()]);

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
            "UPDATE Model SET DefaultMode = 1",
            PbixRejectionCode::Unsupported,
            "model_mode_direct_query",
        ),
        (
            "UPDATE Partition SET Mode = 1",
            PbixRejectionCode::Unsupported,
            "partition_mode_direct_query",
        ),
        (
            "UPDATE Partition SET Mode = 4",
            PbixRejectionCode::Unsupported,
            "partition_mode_dual",
        ),
        (
            "UPDATE Partition SET Type = 1, State = 3",
            PbixRejectionCode::Unsupported,
            "partition_state_no_data",
        ),
        (
            "UPDATE Partition SET Type = 1, PartitionStorageID = NULL",
            PbixRejectionCode::Invalid,
            "partition_record_count",
        ),
        (
            "UPDATE [Column] SET ExplicitDataType = 20",
            PbixRejectionCode::Unsupported,
            "column_data_type_variant",
        ),
        (
            "UPDATE [Column] SET State = 3",
            PbixRejectionCode::Unsupported,
            "column_state_no_data",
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
        (
            "INSERT INTO [Column] VALUES (11, 1, 'Calc', NULL, 2, 1, 6, 19, NULL, '[Broken] + 1', 0, 0, '', 2, NULL);
             INSERT INTO Measure VALUES (1, 1, 'Broken', 'SUM(Sales[Amount])', '', 0, 5);",
            PbixRejectionCode::Unsupported,
            "column_state_error",
        ),
        (
            "INSERT INTO [Table] VALUES (2, 'Empty', 0, 0, 0, 0);
             INSERT INTO Partition VALUES (20, 2, 'Empty', 4, 0, 1, 'let x = 1 in x', NULL);",
            PbixRejectionCode::Unsupported,
            "table_no_columns",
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
            (Some("Growth"), Some("measure_state_dependency_error")),
            (Some("Clock"), None),
            (Some("Picked"), Some("measure_calculation_group")),
        ]
    );
    assert_eq!(verify_measures(&extracted.model).expect("verify").len(), 3);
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
             INSERT INTO [Column] VALUES (11, 1, 'Calc', NULL, 2, 1, 6, 19, NULL, '{expression}', 0, 0, '', 2, NULL);"
        ))
        .expect("seed");
        extract_metadata(&conn, &default_meta_limits())
    };
    let mut model = extract("[Shifted] * 2").expect("extract").model;
    let column = model["tables"][0]["columns"]
        .as_array()
        .and_then(|columns| columns.iter().position(|column| column["name"] == "Calc"))
        .expect("column");
    assert_eq!(verify_measures(&model).expect("verify").len(), 3);
    for expression in [
        "[Broken]",
        "[Nested]",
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
    let _ = TempSqliteDb::open_memory_for_test(conn).expect("temp wrapper");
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
fn tenths_magnitude_and_naive_temporal_checks() {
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

    assert!(is_valid_naive_temporal("2024-03-15T00:00:00"));
    assert!(is_valid_naive_temporal("2024-02-29T23:59:59.999999"));
    assert!(!is_valid_naive_temporal("2024-03-15T00:00:00+00:00"));
    assert!(!is_valid_naive_temporal("2024-03-15T00:00:00Z"));
    assert!(!is_valid_naive_temporal("2023-02-29T00:00:00"));
    assert!(!is_valid_naive_temporal("2024-03-15 00:00:00"));
    assert!(!is_valid_naive_temporal("2024-03-15"));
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
fn corrupt_model_and_partial_import_behave_safely() {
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

    let ast = import_powerbi_pbix_partial_sync(&path, Some(dir.path())).expect("partial");
    assert_eq!(ast.metadata["mode"], Value::String("partial".to_owned()));
    assert!(
        ast.metadata["unsupported_elements"]
            .as_array()
            .expect("unsupported")
            .iter()
            .any(|item| item["status"] == "unsupported_data_model")
    );

    let (utf16_text, enc) = decode_layout_bytes(&[0xff, 0xfe, b'{', 0, b'}', 0]).expect("utf16");
    assert_eq!(utf16_text, "{}");
    assert_eq!(enc, "utf-16-bom");

    assert!(is_allowed_diagnostic(
        PbixRejectionCode::Security,
        "security_role"
    ));
    assert!(!is_allowed_diagnostic(
        PbixRejectionCode::Security,
        "ClientRole"
    ));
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
    assert_eq!(cached.file_sha256, packed.file_sha256);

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

#[test]
fn dictionary_pages_must_hold_the_strings_they_declare() {
    let parse = |pages: &[(&[&str], u64)]| {
        parse_dictionary(&text_dictionary(pages), &default_budget()).map_err(|error| error.detail)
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
fn sanitize_layout_matches_python_json_dumps() {
    let layout = json!({
        "sections": [
            {
                "visualContainers": [
                    {
                        "config": "{\"title\": \"Año — café\", \"password\": \"synthetic_marker_secret\", \"count\": 42, \"unit\": 1.0, \"big\": 100000.0, \"tiny\": 1e-05, \"huge\": 1e+20, \"neg_zero\": -0.0, \"items\": [true, false, null, \"a\\nb\\t\\\"c\\\\d\"]}"
                    }
                ]
            }
        ]
    });
    let safe = sanitize_layout(&layout).expect("sanitize layout");
    let config = safe["sections"][0]["visualContainers"][0]["config"]
        .as_str()
        .expect("config str");
    assert_eq!(
        config,
        "{\"title\": \"Año — café\", \"password\": \"[REDACTED]\", \"count\": 42, \"unit\": 1.0, \"big\": 100000.0, \"tiny\": 1e-05, \"huge\": 1e+20, \"neg_zero\": -0.0, \"items\": [true, false, null, \"a\\nb\\t\\\"c\\\\d\"]}"
    );
}
