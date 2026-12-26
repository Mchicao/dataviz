use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use arrow_array::array::{
    BooleanArray, Float64Array, Int64Array, StringArray, TimestampMicrosecondArray,
};
use arrow_array::{Array, RecordBatch};
use arrow_schema::DataType;
use dataviz_service_core::external_source::{ColumnRef, Comparison, RowFilter, SourceLiteral};
use dataviz_service_hydration::{
    CancelToken, ColumnData, ConnectorLimits, LocalExcelConnector, MaterializeOptions, NodeKind,
    PackagedErrorKind, SOURCE_AST_SCHEMA_VERSION, SourceAst, SourceNode, TableauPackage,
    TypedTable, export_excel_table, federate_tables, generate_csv_m_expression, hyper_relation_sql,
    hyper_type_to_m, load_excel_sheets, logical_aliases, materialize_tableau_datasets,
    parse_hyper_bindings, parse_hyper_lookup_keys, select_member, tableau_serving_mode,
};
use hyperdb_api::TableName;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn write_stored_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut archive = Vec::new();
    let mut central = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let checksum = crc32(data);
        let size = data.len() as u32;
        let offset = archive.len() as u32;

        archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        archive.extend_from_slice(&20u16.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(&checksum.to_le_bytes());
        archive.extend_from_slice(&size.to_le_bytes());
        archive.extend_from_slice(&size.to_le_bytes());
        archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes());
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = archive.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    archive.extend_from_slice(&central);
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&cd_size.to_le_bytes());
    archive.extend_from_slice(&cd_offset.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());

    std::fs::write(path, archive).expect("write zip");
}

fn write_minimal_xlsx(path: &Path, sheets: &[(&str, &str)]) {
    let mut sheet_overrides = String::new();
    let mut sheet_entries = String::new();
    let mut rel_entries = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();

    for (idx, (name, sheet_xml)) in sheets.iter().enumerate() {
        let num = idx + 1;
        sheet_overrides.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{num}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
        sheet_entries.push_str(&format!(
            "<sheet name=\"{name}\" sheetId=\"{num}\" r:id=\"rId{num}\"/>"
        ));
        rel_entries.push_str(&format!(
            "<Relationship Id=\"rId{num}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{num}.xml\"/>"
        ));
        files.push((
            format!("xl/worksheets/sheet{num}.xml"),
            sheet_xml.as_bytes().to_vec(),
        ));
    }
    let styles_rid = sheets.len() + 1;
    rel_entries.push_str(&format!(
        "<Relationship Id=\"rId{styles_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>"
    ));

    let content_types = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>{sheet_overrides}</Types>"
    );
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>";
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{sheet_entries}</sheets></workbook>"
    );
    let workbook_rels = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{rel_entries}</Relationships>"
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><fonts count=\"1\"><font/></fonts><fills count=\"1\"><fill/></fills><borders count=\"1\"><border/></borders><cellStyleXfs count=\"1\"><xf/></cellStyleXfs><cellXfs count=\"2\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/><xf numFmtId=\"14\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/></cellXfs></styleSheet>";

    files.push(("[Content_Types].xml".to_owned(), content_types.into_bytes()));
    files.push(("_rels/.rels".to_owned(), root_rels.as_bytes().to_vec()));
    files.push(("xl/workbook.xml".to_owned(), workbook.into_bytes()));
    files.push((
        "xl/_rels/workbook.xml.rels".to_owned(),
        workbook_rels.into_bytes(),
    ));
    files.push(("xl/styles.xml".to_owned(), styles.as_bytes().to_vec()));

    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    write_stored_zip(path, &refs);
}

fn read_parquet_batches(path: &Path) -> Vec<RecordBatch> {
    let file = File::open(path).expect("open parquet");
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("parquet builder")
        .build()
        .expect("parquet reader");
    reader.map(|item| item.expect("parquet batch")).collect()
}

fn make_ast(datasources: Vec<SourceNode>) -> SourceAst {
    SourceAst {
        schema_version: SOURCE_AST_SCHEMA_VERSION.to_owned(),
        origin_kind: "tableau".to_owned(),
        root: SourceNode {
            node_id: "root".to_owned(),
            kind: NodeKind::Document,
            origin_kind: "tableau".to_owned(),
            origin_tag: "workbook".to_owned(),
            name: String::new(),
            attributes: Map::new(),
            raw_payload: None,
            children: datasources,
        },
        provenance: None,
        metadata: BTreeMap::new(),
    }
}

fn make_ds(node_id: &str, name: &str, attrs: Value, children: Vec<SourceNode>) -> SourceNode {
    SourceNode {
        node_id: node_id.to_owned(),
        kind: NodeKind::Datasource,
        origin_kind: "tableau".to_owned(),
        origin_tag: "datasource".to_owned(),
        name: name.to_owned(),
        attributes: attrs.as_object().cloned().unwrap_or_default(),
        raw_payload: None,
        children,
    }
}

fn make_field(node_id: &str, name: &str, datatype: &str) -> SourceNode {
    let mut attributes = Map::new();
    if !datatype.is_empty() {
        attributes.insert("datatype".to_owned(), json!(datatype));
    }
    SourceNode {
        node_id: node_id.to_owned(),
        kind: NodeKind::Field,
        origin_kind: "tableau".to_owned(),
        origin_tag: "column".to_owned(),
        name: name.to_owned(),
        attributes,
        raw_payload: None,
        children: Vec::new(),
    }
}

#[test]
fn serving_mode_matches_python_contracts() {
    let mixed = make_ast(vec![
        make_ds(
            "orders",
            "Orders",
            json!({"packaged_files": ["Data/orders.hyper"]}),
            vec![],
        ),
        make_ds("live", "Live", json!({}), vec![]),
    ]);
    assert_eq!(
        tableau_serving_mode(&mixed, Some(&BTreeSet::new())),
        "unavailable"
    );
    assert_eq!(
        tableau_serving_mode(&mixed, Some(&BTreeSet::from(["Orders".to_owned()]))),
        "mixed"
    );

    let pure_extract = make_ast(vec![make_ds(
        "orders",
        "Orders",
        json!({"packaged_files": ["Data/orders.hyper"]}),
        vec![],
    )]);
    assert_eq!(
        tableau_serving_mode(&pure_extract, Some(&BTreeSet::from(["Orders".to_owned()]))),
        "extract"
    );

    let pure_live = make_ast(vec![make_ds("live", "Live", json!({}), vec![])]);
    assert_eq!(tableau_serving_mode(&pure_live, None), "live");
    assert_eq!(
        tableau_serving_mode(&pure_live, Some(&BTreeSet::new())),
        "live"
    );

    let partial = make_ast(vec![
        make_ds(
            "orders",
            "Orders",
            json!({"packaged_files": ["Data/orders.hyper"]}),
            vec![],
        ),
        make_ds(
            "extra",
            "Extra",
            json!({"packaged_files": ["Data/extra.hyper"]}),
            vec![],
        ),
    ]);
    assert_eq!(
        tableau_serving_mode(&partial, Some(&BTreeSet::from(["Orders".to_owned()]))),
        "partial"
    );
    assert_eq!(
        tableau_serving_mode(&partial, Some(&BTreeSet::new())),
        "unavailable"
    );
}

#[test]
fn simple_and_nested_federation_preserve_keys_and_labels() {
    let mut frames = BTreeMap::new();
    frames.insert(
        "Orders".to_owned(),
        TypedTable::new(
            vec!["CustomerId".to_owned(), "Amount".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(1), Some(2)]),
                ColumnData::Int64(vec![Some(10), Some(20)]),
            ],
            2,
        ),
    );
    frames.insert(
        "Customers".to_owned(),
        TypedTable::new(
            vec!["CustomerId".to_owned(), "Region".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(1), Some(2)]),
                ColumnData::Utf8(vec![Some("West".to_owned()), Some("East".to_owned())]),
            ],
            2,
        ),
    );
    let left_join = json!({
        "kind": "join",
        "join": "left",
        "left": {"kind": "table", "name": "Orders"},
        "right": {"kind": "table", "name": "Customers"},
        "left_table": "Orders",
        "left_field": "CustomerId",
        "right_table": "Customers",
        "right_field": "CustomerId"
    });
    let joined = federate_tables(&frames, left_join.as_object(), None).expect("join");
    assert_eq!(
        joined.columns,
        vec!["CustomerId", "Amount", "CustomerId (Customers)", "Region"]
    );
    assert_eq!(joined.row_count, 2);

    let mut abc = BTreeMap::new();
    abc.insert(
        "A".to_owned(),
        TypedTable::new(
            vec!["id".to_owned(), "b_id".to_owned(), "a_value".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(1), Some(2)]),
                ColumnData::Int64(vec![Some(10), Some(20)]),
                ColumnData::Utf8(vec![Some("a1".to_owned()), Some("a2".to_owned())]),
            ],
            2,
        ),
    );
    abc.insert(
        "B".to_owned(),
        TypedTable::new(
            vec!["id".to_owned(), "b_value".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(10), Some(20)]),
                ColumnData::Utf8(vec![Some("b10".to_owned()), Some("b20".to_owned())]),
            ],
            2,
        ),
    );
    abc.insert(
        "C".to_owned(),
        TypedTable::new(
            vec!["id".to_owned(), "c_value".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(10), Some(999)]),
                ColumnData::Utf8(vec![Some("c10".to_owned()), Some("c999".to_owned())]),
            ],
            2,
        ),
    );
    let nested = json!({
        "kind": "join",
        "join": "inner",
        "left": {
            "kind": "join",
            "join": "inner",
            "left": {"kind": "table", "name": "A"},
            "right": {"kind": "table", "name": "B"},
            "left_table": "A",
            "left_field": "b_id",
            "right_table": "B",
            "right_field": "id"
        },
        "right": {"kind": "table", "name": "C"},
        "left_table": "B",
        "left_field": "id",
        "right_table": "C",
        "right_field": "id"
    });
    let nested_res = federate_tables(&abc, nested.as_object(), None).expect("nested");
    assert_eq!(
        nested_res.columns,
        vec![
            "id", "b_id", "a_value", "id (B)", "b_value", "id (C)", "c_value"
        ]
    );
    assert_eq!(nested_res.row_count, 1);

    let err = federate_tables(
        &abc,
        json!({"kind": "table", "name": "MissingAlias"}).as_object(),
        None,
    )
    .expect_err("missing alias must fail");
    assert!(err.message.contains("alias is absent"));
}

#[test]
fn full_outer_federation_and_row_limit_match_python() {
    let mut frames = BTreeMap::new();
    frames.insert(
        "A".to_owned(),
        TypedTable::new(
            vec!["id".to_owned(), "a_value".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(1), Some(2), None]),
                ColumnData::Utf8(vec![
                    Some("a1".to_owned()),
                    Some("a2".to_owned()),
                    Some("anull".to_owned()),
                ]),
            ],
            3,
        ),
    );
    frames.insert(
        "B".to_owned(),
        TypedTable::new(
            vec!["id".to_owned(), "b_value".to_owned()],
            vec![
                ColumnData::Int64(vec![Some(2), Some(3), None]),
                ColumnData::Utf8(vec![
                    Some("b2".to_owned()),
                    Some("b3".to_owned()),
                    Some("bnull".to_owned()),
                ]),
            ],
            3,
        ),
    );
    let spec = json!({
        "kind": "join",
        "join": "full",
        "left": {"kind": "table", "name": "A"},
        "right": {"kind": "table", "name": "B"},
        "left_table": "A",
        "left_field": "id",
        "right_table": "B",
        "right_field": "id"
    });
    let res = federate_tables(&frames, spec.as_object(), None).expect("full outer");
    assert_eq!(res.columns, vec!["id", "a_value", "id (B)", "b_value"]);
    assert_eq!(res.row_count, 5);

    let err = federate_tables(&frames, spec.as_object(), Some(4)).expect_err("row limit");
    assert!(err.message.contains("row limit"));
}

#[test]
fn materialize_csv_coerces_types_strips_bom_and_writes_parquet() {
    let temp = TempDir::new().expect("temp dir");
    let out_dir = temp.path().join("parquet");
    let csv_path = temp.path().join("orders.csv");
    std::fs::write(
        &csv_path,
        "\u{feff}OrderID,Region,Sales,Active,Raw\n1,West,120.5,true,\n2,  ,80.0,Yes,keep\n3.0,East, ,0,x\n",
    )
    .expect("write csv");

    let ast = make_ast(vec![make_ds(
        "orders",
        "Orders",
        json!({"packaged_files": ["orders.csv"]}),
        vec![
            make_field("f1", "[OrderID]", "integer"),
            make_field("f2", "[Region]", "string"),
            make_field("f3", "[Sales]", "real"),
            make_field("f4", "[Active]", "boolean"),
            make_field("f5", "[OrderID (table2)]", "integer"),
        ],
    )]);
    let pkg = TableauPackage {
        source_path: temp.path().join("typed.twb"),
        workbook_path: temp.path().join("typed.twb"),
        data_root: temp.path().to_path_buf(),
        artifact_hash: "deadbeef".to_owned(),
    };
    let datasets = materialize_tableau_datasets(&ast, &pkg, &MaterializeOptions::new(&out_dir))
        .expect("materialize csv");
    let ds = &datasets["Orders"];
    assert_eq!(ds.row_count, 3);
    assert_eq!(
        ds.schema
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["OrderID", "Region", "Sales", "Active", "Raw"]
    );
    let batches = read_parquet_batches(&ds.parquet_path);
    assert_eq!(batches.len(), 1);
    let batch = &batches[0];

    let order_ids = batch
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .expect("int64");
    assert_eq!(
        (order_ids.value(0), order_ids.value(1), order_ids.value(2)),
        (1, 2, 3)
    );

    let regions = batch
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .expect("utf8");
    assert_eq!(regions.value(0), "West");
    assert!(regions.is_null(1));
    assert_eq!(regions.value(2), "East");

    let sales = batch
        .column(2)
        .as_any()
        .downcast_ref::<Float64Array>()
        .expect("f64");
    assert_eq!(sales.value(0), 120.5);
    assert_eq!(sales.value(1), 80.0);
    assert!(sales.is_null(2));

    let active = batch
        .column(3)
        .as_any()
        .downcast_ref::<BooleanArray>()
        .expect("bool");
    assert!(active.value(0));
    assert!(active.value(1));
    assert!(!active.value(2));

    let raw = batch
        .column(4)
        .as_any()
        .downcast_ref::<StringArray>()
        .expect("raw utf8");
    assert!(!raw.is_null(0));
    assert_eq!(raw.value(0), "");
    assert_eq!(raw.value(1), "keep");
    assert_eq!(raw.value(2), "x");

    let mut alias_ds = make_ds(
        "ds",
        "Orders",
        json!({}),
        vec![
            make_field("a1", "[Sales (Orders 2)]", "real"),
            make_field("a2", "[Region (People)]", "string"),
            make_field("a3", "[Sales]", "real"),
        ],
    );
    let aliases = logical_aliases(&["Sales".to_owned(), "Sales2".to_owned()], &alias_ds);
    assert_eq!(
        aliases,
        BTreeMap::from([("Sales (Orders 2)".to_owned(), "Sales2".to_owned())])
    );
    alias_ds
        .attributes
        .insert("packaged_files".to_owned(), json!(["../escape.csv"]));
    assert!(select_member(temp.path(), &alias_ds).is_err());
}

#[test]
fn only_a_real_limit_stops_the_migration() {
    let temp = TempDir::new().expect("tempdir");
    write_minimal_xlsx(
        &temp.path().join("bad.xlsx"),
        &[(
            "row limit",
            "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
        )],
    );
    std::fs::write(temp.path().join("small.csv"), "a\n1\n2\n").expect("csv");
    let refused = load_excel_sheets(
        "Bad",
        &temp.path().join("bad.xlsx"),
        &["row limit".to_owned()],
        10,
    )
    .expect_err("broken sheet");
    assert!(refused.message.contains("row limit"));
    assert_eq!(refused.kind, PackagedErrorKind::Other);
    let ast = make_ast(vec![
        make_ds(
            "bad",
            "Bad",
            json!({"packaged_files": ["bad.xlsx"]}),
            vec![],
        ),
        make_ds(
            "small",
            "Small",
            json!({"packaged_files": ["small.csv"]}),
            vec![],
        ),
    ]);
    let package = TableauPackage {
        source_path: temp.path().join("book.twbx"),
        workbook_path: temp.path().join("book.twb"),
        data_root: temp.path().to_path_buf(),
        artifact_hash: "book".to_owned(),
    };
    let mut options = MaterializeOptions::new(temp.path().join("out"));
    let kept = materialize_tableau_datasets(&ast, &package, &options).expect("materialize");
    assert!(kept.keys().eq(["Small"]));
    options.max_rows = 1;
    let limited = materialize_tableau_datasets(&ast, &package, &options).expect_err("limit");
    assert_eq!(limited.message, "Datasource 'Small' exceeds the row limit");
}

#[test]
fn the_extract_the_workbook_names_is_read() {
    let temp = TempDir::new().expect("tempdir");
    for name in ["a.hyper", "b.hyper"] {
        std::fs::write(temp.path().join(name), "Hyper").expect("write extract");
    }
    let source = |attrs: Value| make_ds("ds", "Orders", attrs, vec![]);
    let chosen = |attrs: Value| select_member(temp.path(), &source(attrs));
    let name = |attrs: Value| {
        let path = chosen(attrs).expect("member").expect("extract");
        path.file_name().unwrap().to_str().unwrap().to_owned()
    };
    let files = ["a.hyper", "b.hyper"];
    assert_eq!(
        name(json!({"packaged_files": files, "extract_files": ["b.hyper"]})),
        "b.hyper"
    );
    assert_eq!(name(json!({"packaged_files": ["a.hyper"]})), "a.hyper");
    assert_eq!(
        name(json!({"packaged_files": ["a.hyper", "gone.hyper"], "extract_files": ["gone.hyper"]})),
        "a.hyper"
    );
    for unclear in [
        json!({"packaged_files": files}),
        json!({"packaged_files": files, "extract_files": files}),
        json!({"packaged_files": files, "extract_files": ["gone.hyper"]}),
    ] {
        let refusal = chosen(unclear.clone()).unwrap_err();
        assert!(refusal.message.contains("several packaged extracts"));
        let package = TableauPackage {
            source_path: temp.path().join("w.twbx"),
            workbook_path: temp.path().join("w.twb"),
            data_root: temp.path().to_owned(),
            artifact_hash: "w".to_owned(),
        };
        let options = MaterializeOptions::new(temp.path().join("out"));
        let datasets =
            materialize_tableau_datasets(&make_ast(vec![source(unclear)]), &package, &options);
        assert!(datasets.expect("the rest is migrated").is_empty());
    }
}

#[test]
fn packaged_rows_outside_a_data_source_filter_are_not_kept() {
    let temp = TempDir::new().expect("tempdir");
    std::fs::write(
        temp.path().join("orders.csv"),
        "OrderID,Region\n1,West\n2,East\n3,West\n",
    )
    .expect("write csv");
    let ast = make_ast(vec![make_ds(
        "orders",
        "Orders",
        json!({"packaged_files": ["orders.csv"]}),
        vec![
            make_field("f1", "[OrderID]", "integer"),
            make_field("f2", "[Region]", "string"),
        ],
    )]);
    let pkg = TableauPackage {
        source_path: temp.path().join("filtered.twb"),
        workbook_path: temp.path().join("filtered.twb"),
        data_root: temp.path().to_path_buf(),
        artifact_hash: "deadbeef".to_owned(),
    };
    let west = RowFilter::Compare {
        column: ColumnRef {
            relation: String::new(),
            column: "Region".to_owned(),
        },
        comparison: Comparison::Eq,
        literal: SourceLiteral::Text("West".to_owned()),
    };
    let mut options = MaterializeOptions::new(temp.path().join("parquet"));
    options.row_filters = BTreeMap::from([("Orders".to_owned(), vec![west])]);
    let datasets = materialize_tableau_datasets(&ast, &pkg, &options).expect("materialize");
    let ds = &datasets["Orders"];
    assert_eq!(ds.row_count, 2);
    let rows: usize = read_parquet_batches(&ds.parquet_path)
        .iter()
        .map(RecordBatch::num_rows)
        .sum();
    assert_eq!(rows, 2);
}

#[test]
fn hyper_helpers_and_m_expression_match_python() {
    assert_eq!(hyper_type_to_m("TIMESTAMP"), "type datetime");
    assert_eq!(hyper_type_to_m("DATE"), "type date");
    assert_eq!(hyper_type_to_m("BOOLEAN"), "type logical");
    assert_eq!(hyper_type_to_m("BIGINT"), "Int64.Type");
    assert_eq!(hyper_type_to_m("NUMERIC(18, 2)"), "type number");
    assert_eq!(hyper_type_to_m("TEXT"), "type text");
    assert_eq!(hyper_type_to_m("INTERVAL"), "type text");
    assert_eq!(hyper_type_to_m("TIME"), "type text");

    let raw_bindings = BTreeMap::from([("col".to_owned(), "[Tab]]le].[Col]]Name]".to_owned())]);
    let parsed = parse_hyper_bindings(&raw_bindings).expect("bindings");
    assert_eq!(parsed["col"], ("Tab]le".to_owned(), "Col]Name".to_owned()));
    let bad = BTreeMap::from([("x".to_owned(), "unqualified".to_owned())]);
    assert!(
        parse_hyper_bindings(&bad)
            .expect_err("bad binding")
            .message
            .contains("mapping is absent or ambiguous")
    );

    let graph = json!({
        "tag": "object-graph",
        "children": [{
            "tag": "relationships",
            "children": [{
                "tag": "relationship",
                "children": [
                    {
                        "tag": "expression",
                        "attrib": {"op": "="},
                        "children": [
                            {"tag": "expression", "attrib": {"op": "[Invoice]"}},
                            {"tag": "expression", "attrib": {"op": "[Ref]"}}
                        ]
                    },
                    {"tag": "first-end-point", "attrib": {"object-id": "Lines_A"}},
                    {"tag": "second-end-point", "attrib": {"object-id": "Flags_B"}}
                ]
            }]
        }]
    });
    let rel_bindings = BTreeMap::from([
        (
            "Invoice".to_owned(),
            ("Lines_A".to_owned(), "id".to_owned()),
        ),
        ("Ref".to_owned(), ("Flags_B".to_owned(), "id".to_owned())),
    ]);
    let lookups = parse_hyper_lookup_keys(&graph, "Lines_A", &rel_bindings);
    assert_eq!(
        lookups,
        BTreeMap::from([(
            "Flags_B".to_owned(),
            ("Invoice".to_owned(), "Ref".to_owned())
        )])
    );

    let unbound = BTreeMap::from([(
        "Invoice".to_owned(),
        ("Lines_A".to_owned(), "id".to_owned()),
    )]);
    assert!(parse_hyper_lookup_keys(&graph, "Lines_A", &unbound).is_empty());
    assert!(parse_hyper_lookup_keys(&graph, "Third", &rel_bindings).is_empty());

    let mut tables = BTreeMap::new();
    tables.insert(
        "orders".to_owned(),
        TableName::try_new("Orders")
            .unwrap()
            .with_schema("Extract")
            .unwrap(),
    );
    tables.insert(
        "returns".to_owned(),
        TableName::try_new("Returns")
            .unwrap()
            .with_schema("Extract")
            .unwrap(),
    );
    let aliases = BTreeMap::from([
        ("Orders".to_owned(), "t0".to_owned()),
        ("Returns".to_owned(), "t1".to_owned()),
    ]);
    let spec = json!({
        "kind": "join",
        "join": "left",
        "left": {"kind": "table", "name": "Orders"},
        "right": {"kind": "table", "name": "Returns"},
        "left_table": "Orders",
        "left_field": "Order ID",
        "right_table": "Returns",
        "right_field": "Order ID"
    });
    let sql = hyper_relation_sql(spec.as_object(), &tables, &aliases).expect("sql");
    assert_eq!(
        sql,
        "(\"Extract\".\"Orders\" AS \"t0\" LEFT JOIN \"Extract\".\"Returns\" AS \"t1\" ON \"t0\".\"Order ID\" = \"t1\".\"Order ID\")"
    );

    let temp = TempDir::new().expect("temp dir");
    let csv_path = temp.path().join("data \"quoted\".csv");
    let expr = generate_csv_m_expression(
        &csv_path,
        Some(&BTreeMap::from([
            ("Order Date".to_owned(), "type date".to_owned()),
            ("Sales".to_owned(), "type number".to_owned()),
        ])),
        Some(&BTreeMap::from([(
            "Order Date Year".to_owned(),
            "Order Date".to_owned(),
        )])),
        Some(&BTreeMap::from([(
            "Order Date Month".to_owned(),
            "Order Date".to_owned(),
        )])),
    );
    assert!(expr.contains("Csv.Document(File.Contents("));
    assert!(expr.contains("data \"\"quoted\"\".csv"));
    assert!(expr.contains("Table.TransformColumnTypes(PromotedHeaders, {{\"Order Date\", type date}, {\"Sales\", type number}}, \"en-US\")"));
    assert!(expr.contains("DerivedYear1 = Table.AddColumn(TypedColumns, \"Order Date Year\", each Date.Year([#\"Order Date\"]), Int64.Type)"));
    assert!(expr.contains("DerivedMonth1 = Table.AddColumn(DerivedYear1, \"Order Date Month\", each Date.StartOfMonth(Date.From([#\"Order Date\"])), type date)"));
}

#[test]
fn excel_connector_export_and_federation_match_python() {
    let temp = TempDir::new().expect("temp dir");
    let people_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>Ignore</t></is></c></row><row r=\"2\"><c r=\"A2\" t=\"n\"><v>1</v></c></row></sheetData></worksheet>";
    let orders_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>Order ID</t></is></c><c r=\"B1\" t=\"inlineStr\"><is><t>Sales</t></is></c><c r=\"C1\" t=\"inlineStr\"><is><t>Active</t></is></c><c r=\"D1\" t=\"inlineStr\"><is><t>Order Date</t></is></c><c r=\"E1\" t=\"inlineStr\"><is><t>Note</t></is></c></row><row r=\"2\"><c r=\"A2\" t=\"n\"><v>1</v></c><c r=\"B2\" t=\"n\"><v>10.5</v></c><c r=\"C2\" t=\"b\"><v>1</v></c><c r=\"D2\" s=\"1\" t=\"n\"><v>46082</v></c><c r=\"E2\" t=\"inlineStr\"><is><t>alpha</t></is></c></row><row r=\"3\"><c r=\"A3\" t=\"n\"><v>2</v></c><c r=\"B3\" t=\"n\"><v>20</v></c><c r=\"C3\" t=\"b\"><v>0</v></c><c r=\"D3\" s=\"1\" t=\"n\"><v>46083</v></c></row></sheetData></worksheet>";
    let xlsx_path = temp.path().join("book.xlsx");
    write_minimal_xlsx(
        &xlsx_path,
        &[("People", people_xml), ("Orders", orders_xml)],
    );

    let exported = export_excel_table(&xlsx_path, &temp.path().join("Orders.csv"), Some("Orders$"))
        .expect("export excel");
    let csv_text = std::fs::read_to_string(&exported.path).expect("read exported csv");
    assert_eq!(
        csv_text,
        "Order ID,Sales,Active,Order Date,Note\n1,10.5,True,2026-03-01,alpha\n2,20.0,False,2026-03-02,\n"
    );
    assert_eq!(
        exported.column_types,
        BTreeMap::from([
            ("Order ID".to_owned(), "Int64.Type".to_owned()),
            ("Sales".to_owned(), "type number".to_owned()),
            ("Active".to_owned(), "type logical".to_owned()),
            ("Order Date".to_owned(), "type datetime".to_owned()),
            ("Note".to_owned(), "type text".to_owned()),
        ])
    );

    let connector = LocalExcelConnector::new(
        temp.path(),
        "book.xlsx",
        Some("Orders".to_owned()),
        None,
        None,
    )
    .expect("connector");
    let info = connector.sheet_info().expect("sheet_info");
    assert_eq!(info.sheet_name, "Orders");
    assert_eq!(
        info.columns,
        vec!["Order ID", "Sales", "Active", "Order Date", "Note"]
    );
    let mat = connector
        .materialize(None, None, None)
        .expect("materialize");
    assert_eq!(mat.rows_emitted, 2);
    assert_eq!(mat.stopped_reason, "complete");
    assert_eq!(mat.schema.field(0).data_type(), &DataType::Int64);
    assert_eq!(mat.schema.field(1).data_type(), &DataType::Float64);
    assert_eq!(mat.schema.field(2).data_type(), &DataType::Boolean);
    assert!(matches!(
        mat.schema.field(3).data_type(),
        DataType::Timestamp(_, None)
    ));
    let dates = mat.batches[0]
        .column(3)
        .as_any()
        .downcast_ref::<TimestampMicrosecondArray>()
        .expect("dates");
    assert_eq!(
        chrono::DateTime::from_timestamp_micros(dates.value(0))
            .unwrap()
            .format("%Y-%m-%d")
            .to_string(),
        "2026-03-01"
    );

    let row_limited = connector
        .materialize(
            None,
            Some(&ConnectorLimits {
                max_rows: Some(1),
                max_seconds: None,
                batch_size: 10,
            }),
            None,
        )
        .expect("row limit");
    assert_eq!(row_limited.rows_emitted, 1);
    assert_eq!(row_limited.stopped_reason, "row_limit");

    let cancel = CancelToken::new();
    cancel.cancel();
    let cancelled = connector
        .materialize(None, None, Some(&cancel))
        .expect("cancelled");
    assert_eq!(cancelled.rows_emitted, 0);
    assert_eq!(cancelled.stopped_reason, "cancelled");

    let formula_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>name</t></is></c><c r=\"B1\" t=\"inlineStr\"><is><t>computed</t></is></c></row><row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>a</t></is></c><c r=\"B2\"><f>1+1</f></c></row><row r=\"3\"><c r=\"A3\" t=\"inlineStr\"><is><t>b</t></is></c><c r=\"B3\" t=\"e\"><f>1/0</f><v>#DIV/0!</v></c></row></sheetData></worksheet>";
    let formula_path = temp.path().join("formula.xlsx");
    write_minimal_xlsx(&formula_path, &[("Data", formula_xml)]);
    let formula_conn =
        LocalExcelConnector::new(temp.path(), "formula.xlsx", None, None, None).expect("formula");
    let formula_mat = formula_conn
        .materialize(None, None, None)
        .expect("formula mat");
    let computed = formula_mat.batches[0]
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .expect("computed");
    assert!(computed.is_null(0));
    assert_eq!(computed.value(1), "#DIV/0!");

    std::fs::write(temp.path().join("legacy.xls"), b"fake").unwrap();
    std::fs::write(temp.path().join("macro.xlsm"), b"fake").unwrap();
    assert!(LocalExcelConnector::new(temp.path(), "../outside.xlsx", None, None, None).is_err());
    assert!(LocalExcelConnector::new(temp.path(), "legacy.xls", None, None, None).is_err());
    assert!(LocalExcelConnector::new(temp.path(), "macro.xlsm", None, None, None).is_err());
    assert!(LocalExcelConnector::new(temp.path(), "book.xlsx", None, Some(10), None).is_err());

    let ast_json = make_ast(vec![make_ds(
        "excel_ds",
        "Book",
        json!({"packaged_files": ["book.xlsx"], "federation": {"kind": "table", "name": "Orders$"}}),
        vec![],
    )]);
    let pkg = TableauPackage {
        source_path: PathBuf::from("book.twb"),
        workbook_path: PathBuf::from("book.twb"),
        data_root: temp.path().to_path_buf(),
        artifact_hash: "abc".to_owned(),
    };
    let out_dir = temp.path().join("excel_out");
    let materialized =
        materialize_tableau_datasets(&ast_json, &pkg, &MaterializeOptions::new(&out_dir))
            .expect("materialize excel");
    assert_eq!(materialized["Book"].row_count, 2);
}
