use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use arrow_array::array::{
    Date32Array, Decimal128Array, Float64Array, Int16Array, Int32Array, Int64Array, StringArray,
    TimestampMicrosecondArray,
};
use arrow_array::{Array, RecordBatch};
use chrono::NaiveDate;
use dataviz_service_hydration::{
    MaterializeOptions, MaterializedDataset, NodeKind, SOURCE_AST_SCHEMA_VERSION, SourceAst,
    SourceNode, TableauPackage, materialize_tableau_datasets,
};
use hyperdb_api::{Connection, CreateMode, HyperProcess, Parameters};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Map, json};
use tempfile::TempDir;
use zip::ZipArchive;

fn read_i64_at(array: &Arc<dyn Array>, idx: usize) -> i64 {
    if let Some(arr) = array.as_any().downcast_ref::<Int64Array>() {
        arr.value(idx)
    } else if let Some(arr) = array.as_any().downcast_ref::<Int32Array>() {
        i64::from(arr.value(idx))
    } else if let Some(arr) = array.as_any().downcast_ref::<Int16Array>() {
        i64::from(arr.value(idx))
    } else {
        panic!("unexpected integer arrow type: {:?}", array.data_type());
    }
}

fn hyperd_path() -> PathBuf {
    let raw = std::env::var("DATAVIZ_TEST_HYPERD_PATH")
        .expect("DATAVIZ_TEST_HYPERD_PATH must point to hyperd");
    PathBuf::from(raw)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("rust dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn extract_twbx(twbx: &Path, dest: &Path) {
    ZipArchive::new(File::open(twbx).expect("open twbx"))
        .expect("read twbx archive")
        .extract(dest)
        .expect("extract twbx archive");
}

fn superstore_ast() -> SourceAst {
    let object_graph = json!({
        "tag": "object-graph",
        "children": [
            {
                "tag": "relationships",
                "children": [
                    {
                        "tag": "relationship",
                        "children": [
                            {
                                "tag": "expression",
                                "attrib": {"op": "="},
                                "children": [
                                    {"tag": "expression", "attrib": {"op": "[Region]"}},
                                    {"tag": "expression", "attrib": {"op": "[Region (People)]"}}
                                ]
                            },
                            {"tag": "first-end-point", "attrib": {"object-id": "Orders_ECFCA1FB690A41FE803BC071773BA862"}},
                            {"tag": "second-end-point", "attrib": {"object-id": "People_D73023733B004CC1B3CB1ACF62F4A965"}}
                        ]
                    },
                    {
                        "tag": "relationship",
                        "children": [
                            {
                                "tag": "expression",
                                "attrib": {"op": "="},
                                "children": [
                                    {"tag": "expression", "attrib": {"op": "[Order ID]"}},
                                    {"tag": "expression", "attrib": {"op": "[Order ID (Returns)]"}}
                                ]
                            },
                            {"tag": "first-end-point", "attrib": {"object-id": "Orders_ECFCA1FB690A41FE803BC071773BA862"}},
                            {"tag": "second-end-point", "attrib": {"object-id": "Returns_2AA0FE4D737A4F63970131D0E7480A03"}}
                        ]
                    }
                ]
            }
        ]
    });

    let bindings = json!({
        "Data/Extracts/Sample _ Superstore.hyper": {
            "Category": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Category]",
            "City": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[City]",
            "Country/Region": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Country/Region]",
            "Customer Name": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Customer Name]",
            "Discount": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Discount]",
            "Order Date": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Order Date]",
            "Order ID (Returns)": "[Returns_2AA0FE4D737A4F63970131D0E7480A03].[Order ID]",
            "Order ID": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Order ID]",
            "Person": "[People_D73023733B004CC1B3CB1ACF62F4A965].[Person]",
            "Postal Code": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Postal Code]",
            "Product Name": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Product Name]",
            "Profit": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Profit]",
            "Quantity": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Quantity]",
            "Region (People)": "[People_D73023733B004CC1B3CB1ACF62F4A965].[Region]",
            "Region": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Region]",
            "Returned": "[Returns_2AA0FE4D737A4F63970131D0E7480A03].[Returned]",
            "Sales": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Sales]",
            "Segment": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Segment]",
            "Ship Date": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Ship Date]",
            "Ship Mode": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Ship Mode]",
            "State": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[State]",
            "Sub-Category": "[Orders_ECFCA1FB690A41FE803BC071773BA862].[Sub-Category]"
        }
    });

    let mut attrs = Map::new();
    attrs.insert(
        "packaged_files".to_owned(),
        json!(["Data/Extracts/Sample _ Superstore.hyper"]),
    );
    attrs.insert(
        "federation".to_owned(),
        json!({"kind": "table", "name": "Orders"}),
    );
    attrs.insert("extract_column_bindings".to_owned(), bindings);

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
            children: vec![SourceNode {
                node_id: "superstore".to_owned(),
                kind: NodeKind::Datasource,
                origin_kind: "tableau".to_owned(),
                origin_tag: "datasource".to_owned(),
                name: "Sample - Superstore".to_owned(),
                attributes: attrs,
                raw_payload: None,
                children: vec![SourceNode {
                    node_id: "og".to_owned(),
                    kind: NodeKind::Unknown,
                    origin_kind: "tableau".to_owned(),
                    origin_tag: "object-graph".to_owned(),
                    name: "object-graph".to_owned(),
                    attributes: Map::new(),
                    raw_payload: Some(object_graph),
                    children: Vec::new(),
                }],
            }],
        },
        provenance: None,
        metadata: Default::default(),
    }
}

#[test]
#[ignore = "requires hyperd"]
fn superstore_hyper_matches_python_totals_and_lookups() {
    superstore_totals(usize::MAX);
}

#[test]
#[ignore = "requires hyperd"]
fn superstore_hyper_exported_through_disk_keeps_the_same_values() {
    superstore_totals(0);
}

fn superstore_totals(spill_above: usize) {
    let temp = TempDir::new().expect("temp dir");
    let extract_dir = temp.path().join("pkg");
    let out_dir = temp.path().join("out");
    std::fs::create_dir_all(&extract_dir).expect("mkdir");
    let twbx = repo_root().join("Demos/Sample Superstore Dashboard.twbx");
    extract_twbx(&twbx, &extract_dir);

    let ast = superstore_ast();
    let pkg = TableauPackage {
        source_path: twbx,
        workbook_path: extract_dir.join("Sample Superstore Dashboard.twb"),
        data_root: extract_dir.clone(),
        artifact_hash: "superstore".to_owned(),
    };
    let mut options = MaterializeOptions::new(&out_dir);
    options.hyperd_path = Some(hyperd_path());
    options.spill_above = spill_above;

    let datasets = materialize_tableau_datasets(&ast, &pkg, &options).expect("materialize");
    let ds = &datasets["Sample - Superstore"];
    assert_eq!(ds.row_count, 9994);
    assert_eq!(ds.schema.len(), 22);

    let reader = ParquetRecordBatchReaderBuilder::try_new(
        File::open(&ds.parquet_path).expect("open parquet"),
    )
    .expect("builder")
    .build()
    .expect("reader");

    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
    let mut rows = 0usize;
    let mut sales_sum = 0.0f64;
    let mut profit_sum = 0.0f64;
    let mut quantity_sum = 0i64;
    let mut min_date: Option<NaiveDate> = None;
    let mut max_date: Option<NaiveDate> = None;
    let mut returned_yes = 0usize;
    let mut returned_order_ids = BTreeSet::new();

    for batch_res in reader {
        let batch = batch_res.expect("batch");
        let schema = batch.schema();
        let order_date = batch
            .column(schema.index_of("Order Date").unwrap())
            .as_any()
            .downcast_ref::<Date32Array>()
            .unwrap();
        let order_id = batch
            .column(schema.index_of("Order ID").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let order_id_ret = batch
            .column(schema.index_of("Order ID (Returns)").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let region = batch
            .column(schema.index_of("Region").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let region_people = batch
            .column(schema.index_of("Region (People)").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let person = batch
            .column(schema.index_of("Person").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let returned = batch
            .column(schema.index_of("Returned").unwrap())
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap();
        let sales = batch
            .column(schema.index_of("Sales").unwrap())
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        let profit = batch
            .column(schema.index_of("Profit").unwrap())
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        let quantity_col = batch.column(schema.index_of("Quantity").unwrap());
        assert_eq!(quantity_col.null_count(), 0);

        for idx in 0..batch.num_rows() {
            rows += 1;
            sales_sum += sales.value(idx);
            profit_sum += profit.value(idx);
            quantity_sum += read_i64_at(quantity_col, idx);
            let date = epoch
                .checked_add_signed(chrono::Duration::days(i64::from(order_date.value(idx))))
                .unwrap();
            min_date = Some(min_date.map_or(date, |d| d.min(date)));
            max_date = Some(max_date.map_or(date, |d| d.max(date)));
            assert!(!person.is_null(idx) && !person.value(idx).is_empty());
            assert_eq!(region_people.value(idx), region.value(idx));
            if !returned.is_null(idx) && returned.value(idx) == "Yes" {
                returned_yes += 1;
                returned_order_ids.insert(order_id.value(idx).to_owned());
                assert_eq!(order_id_ret.value(idx), order_id.value(idx));
            }
        }
    }

    assert_eq!(rows, 9994);
    assert_eq!(min_date, NaiveDate::from_ymd_opt(2017, 1, 3));
    assert_eq!(max_date, NaiveDate::from_ymd_opt(2020, 12, 30));
    assert!((sales_sum - 2_297_200.860_3).abs() < 1e-6);
    assert!((profit_sum - 286_397.021_7).abs() < 1e-6);
    assert_eq!(quantity_sum, 37_873);
    assert_eq!(returned_yes, 800);
    assert_eq!(returned_order_ids.len(), 296);
}

fn create_extract(path: &Path, logs: &Path, statements: &[&str]) {
    let mut settings = Parameters::new();
    settings.set("log_dir", logs.to_string_lossy());
    let process = HyperProcess::new(Some(&hyperd_path()), Some(&settings)).expect("hyperd");
    let connection =
        Connection::new(&process, path, CreateMode::CreateAndReplace).expect("connection");
    for sql in statements {
        connection.execute_command(sql).expect(sql);
    }
    drop(connection);
    process
        .shutdown_timeout(std::time::Duration::from_secs(5))
        .expect("shutdown");
}

fn materialized(folder: &Path, spill_above: usize) -> (MaterializedDataset, RecordBatch) {
    let mut ast = superstore_ast();
    let source = &mut ast.root.children[0];
    source.name = "Kinds".to_owned();
    source.children.clear();
    source.attributes.clear();
    source
        .attributes
        .insert("packaged_files".to_owned(), json!(["kinds.hyper"]));
    read_dataset(&ast, folder, spill_above)
}

fn read_dataset(
    ast: &SourceAst,
    folder: &Path,
    spill_above: usize,
) -> (MaterializedDataset, RecordBatch) {
    let package = TableauPackage {
        source_path: folder.join("kinds.twbx"),
        workbook_path: folder.join("kinds.twb"),
        data_root: folder.to_owned(),
        artifact_hash: "kinds".to_owned(),
    };
    let mut options = MaterializeOptions::new(folder.join(format!("out-{spill_above}")));
    options.hyperd_path = Some(hyperd_path());
    options.spill_above = spill_above;
    let mut found = materialize_tableau_datasets(ast, &package, &options).expect("materialize");
    let dataset = found.remove("Kinds").expect("dataset");
    let reader =
        ParquetRecordBatchReaderBuilder::try_new(File::open(&dataset.parquet_path).expect("open"))
            .expect("builder")
            .build()
            .expect("reader");
    let schema = arrow_array::RecordBatchReader::schema(&reader);
    let batches: Vec<RecordBatch> = reader.collect::<Result<_, _>>().expect("batches");
    let rows = arrow_select::concat::concat_batches(&schema, &batches).expect("one batch");
    (dataset, rows)
}

#[test]
#[ignore = "requires hyperd"]
fn the_base_relation_keeps_its_rows_when_a_lookup_comes_first() {
    let temp = TempDir::new().expect("temp dir");
    create_extract(
        &temp.path().join("pair.hyper"),
        temp.path(),
        &[
            "CREATE TABLE \"Dim\" (\"Key\" BIGINT, \"Label\" TEXT)",
            "INSERT INTO \"Dim\" VALUES (1, 'one'), (2, 'two')",
            "CREATE TABLE \"Fact\" (\"Key\" BIGINT, \"Amount\" BIGINT)",
            "INSERT INTO \"Fact\" VALUES (1, 10), (1, 20), (2, 30)",
        ],
    );
    let mut ast = superstore_ast();
    let source = &mut ast.root.children[0];
    source.name = "Kinds".to_owned();
    source.attributes = Map::from_iter([
        ("packaged_files".to_owned(), json!(["pair.hyper"])),
        (
            "federation".to_owned(),
            json!({"kind": "table", "name": "Fact"}),
        ),
        (
            "extract_column_bindings".to_owned(),
            json!({"pair.hyper": {
                "Key (Dim)": "[Dim].[Key]",
                "Label": "[Dim].[Label]",
                "Key": "[Fact].[Key]",
                "Amount": "[Fact].[Amount]",
            }}),
        ),
    ]);
    source.children[0].raw_payload = Some(json!({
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
                            {"tag": "expression", "attrib": {"op": "[Key (Dim)]"}},
                            {"tag": "expression", "attrib": {"op": "[Key]"}}
                        ]
                    },
                    {"tag": "first-end-point", "attrib": {"object-id": "Dim"}},
                    {"tag": "second-end-point", "attrib": {"object-id": "Fact"}}
                ]
            }]
        }]
    }));
    let (dataset, rows) = read_dataset(&ast, temp.path(), usize::MAX);
    assert_eq!(dataset.row_count, 3);
    assert!(dataset.omitted_columns.is_empty());
    let column = |name: &str| {
        rows.column(rows.schema().index_of(name).expect(name))
            .clone()
    };
    let amounts = column("Amount");
    let labels = column("Label");
    let labels = labels.as_any().downcast_ref::<StringArray>().expect("text");
    let mut pairs: Vec<_> = (0..rows.num_rows())
        .map(|row| (read_i64_at(&amounts, row), labels.value(row)))
        .collect();
    pairs.sort_unstable();
    assert_eq!(pairs, [(10, "one"), (20, "one"), (30, "two")]);
}

#[test]
#[ignore = "requires hyperd"]
fn unusual_types_are_stored_and_binary_columns_are_left_out() {
    let temp = TempDir::new().expect("temp dir");
    create_extract(
        &temp.path().join("kinds.hyper"),
        temp.path(),
        &[
            "CREATE TABLE \"Kinds\" (\"id\" BIGINT, \"raw\" BYTES, \"hour\" TIME, \"span\" INTERVAL, \"zoned\" TIMESTAMP WITH TIME ZONE)",
            "INSERT INTO \"Kinds\" VALUES (1, 'a'::BYTES, TIME '01:02:03', INTERVAL '1 month -2 days 3 hours', TIMESTAMP WITH TIME ZONE '1970-01-01 03:00:01+03'), (2, NULL, TIME '01:02:03.000004', NULL, NULL)",
        ],
    );
    for spill_above in [0, usize::MAX] {
        let (dataset, rows) = materialized(temp.path(), spill_above);
        let types: Vec<_> = dataset
            .schema
            .iter()
            .map(|column| (column.name.as_str(), column.data_type.as_str()))
            .collect();
        assert_eq!(
            types,
            [
                ("id", "int64"),
                ("hour", "string"),
                ("span", "string"),
                ("zoned", "timestamptz(UTC)"),
            ]
        );
        assert_eq!(dataset.omitted_columns, ["raw"]);
        let texts = |column: usize| -> Vec<Option<String>> {
            let values = rows.column(column).as_any().downcast_ref::<StringArray>();
            values
                .expect("text")
                .iter()
                .map(|value| value.map(ToOwned::to_owned))
                .collect()
        };
        assert_eq!(
            texts(1),
            [Some("01:02:03".into()), Some("01:02:03.000004".into())]
        );
        assert_eq!(texts(2), [Some("P1M-2DT3H".into()), None]);
        let zoned = rows
            .column(3)
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .expect("moment");
        assert_eq!((zoned.value(0), zoned.is_null(1)), (1_000_000, true));
    }
}

#[test]
#[ignore = "requires hyperd"]
fn decimals_keep_their_digits_and_scale() {
    let temp = TempDir::new().expect("temp dir");
    create_extract(
        &temp.path().join("kinds.hyper"),
        temp.path(),
        &[
            "CREATE TABLE \"Kinds\" (\"amount\" NUMERIC(18, 2))",
            "INSERT INTO \"Kinds\" VALUES (-900719925474099.30), (0.01), (NULL)",
        ],
    );
    for spill_above in [0, usize::MAX] {
        let (dataset, rows) = materialized(temp.path(), spill_above);
        assert_eq!(dataset.schema[0].data_type, "decimal(18,2)");
        let amounts = rows
            .column(0)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .expect("decimal");
        let found: Vec<_> = (0..amounts.len())
            .map(|row| amounts.is_valid(row).then(|| amounts.value_as_string(row)))
            .collect();
        assert_eq!(
            found,
            [
                Some("-900719925474099.30".to_owned()),
                Some("0.01".to_owned()),
                None
            ]
        );
    }
}

#[test]
#[ignore = "requires hyperd"]
fn an_empty_extract_keeps_its_types() {
    let temp = TempDir::new().expect("temp dir");
    create_extract(
        &temp.path().join("kinds.hyper"),
        temp.path(),
        &["CREATE TABLE \"Kinds\" (\"id\" BIGINT, \"price\" NUMERIC(18, 2))"],
    );
    let (dataset, rows) = materialized(temp.path(), usize::MAX);
    assert_eq!((dataset.row_count, rows.num_rows()), (0, 0));
    let types: Vec<_> = dataset
        .schema
        .iter()
        .map(|column| (column.name.as_str(), column.data_type.as_str()))
        .collect();
    assert_eq!(types, [("id", "int64"), ("price", "decimal(18,2)")]);
}

#[test]
#[ignore = "requires hyperd"]
fn rows_keep_the_order_of_the_extract() {
    let temp = TempDir::new().expect("temp dir");
    create_extract(
        &temp.path().join("kinds.hyper"),
        temp.path(),
        &[
            "CREATE TABLE \"Kinds\" (\"id\" BIGINT)",
            "INSERT INTO \"Kinds\" SELECT (CAST(i AS BIGINT) * 7919) % 300007 FROM generate_series(1, 300000) AS s(i)",
        ],
    );
    let (first, in_memory) = materialized(temp.path(), usize::MAX);
    let (second, through_disk) = materialized(temp.path(), 0);
    assert_eq!((first.row_count, second.row_count), (300_000, 300_000));
    assert_eq!(in_memory, through_disk);
}
