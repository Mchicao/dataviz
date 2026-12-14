use std::path::PathBuf;

use hyper_boundary::{
    BoundaryError, MType, Schema, consume_export, fnv1a64, normalize_csv_typed, parse_m_expression,
};
use std::io::BufWriter;

const FIXTURE_M: &str = r#"let
    Source = Csv.Document(File.Contents("C:\sidecar\orders.csv"), [Delimiter=",", Encoding=65001, QuoteStyle=QuoteStyle.Csv]),
    PromotedHeaders = Table.PromoteHeaders(Source, [PromoteAllScalars=true]),
    TypedColumns = Table.TransformColumnTypes(PromotedHeaders, {{"order_id", Int64.Type}, {"quantity", Int64.Type}, {"sales", type number}, {"region", type text}, {"discounted", type logical}, {"order_date", type date}}, "en-US")
in
    TypedColumns
"#;

const FIXTURE_CSV: &str = concat!(
    "order_id,quantity,sales,region,discounted,order_date\n",
    "1001,1,0.1,España,True,2024-01-02\n",
    "1002,,3.14,\"say \"\"hi\"\"\",False,2024-02-29\n",
    "1003,2,2.0,東京・大阪,,2023-12-31\n",
    "1004,4,-0.5,\"line\nbreak\",True,2024-06-15\n",
    "1005,,7.25,,False,2024-07-04\n",
    "1006,0,0.0,\"Ελλάδα, 🙂🚀\",True,2025-01-01\n",
);

const EXPECTED_NORMALIZED: &str = concat!(
    "0\u{1f}1001\u{1f}1\u{1f}3FB999999999999A\u{1f}España\u{1f}true\u{1f}2024-01-02\n",
    "1\u{1f}1002\u{1f}\u{0}\u{1f}40091EB851EB851F\u{1f}say \"hi\"\u{1f}false\u{1f}2024-02-29\n",
    "2\u{1f}1003\u{1f}2\u{1f}4000000000000000\u{1f}東京・大阪\u{1f}\u{0}\u{1f}2023-12-31\n",
    "3\u{1f}1004\u{1f}4\u{1f}BFE0000000000000\u{1f}line\nbreak\u{1f}true\u{1f}2024-06-15\n",
    "4\u{1f}1005\u{1f}\u{0}\u{1f}401D000000000000\u{1f}\u{1f}false\u{1f}2024-07-04\n",
    "5\u{1f}1006\u{1f}0\u{1f}0000000000000000\u{1f}Ελλάδα, 🙂🚀\u{1f}true\u{1f}2025-01-01\n",
);

fn fixture_schema() -> Schema {
    Schema::from_pairs(vec![
        ("order_id".to_string(), MType::Int64),
        ("quantity".to_string(), MType::Int64),
        ("sales".to_string(), MType::Number),
        ("region".to_string(), MType::Text),
        ("discounted".to_string(), MType::Logical),
        ("order_date".to_string(), MType::Date),
    ])
}

fn fixture_reader() -> csv::Reader<&'static [u8]> {
    csv::Reader::from_reader(FIXTURE_CSV.as_bytes())
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hyper-boundary-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parse_m_expression_extracts_path_and_ordered_types() {
    let expression = parse_m_expression(FIXTURE_M).unwrap();
    assert_eq!(expression.csv_path, r"C:\sidecar\orders.csv");
    assert_eq!(
        expression.columns,
        vec![
            ("order_id".to_string(), MType::Int64),
            ("quantity".to_string(), MType::Int64),
            ("sales".to_string(), MType::Number),
            ("region".to_string(), MType::Text),
            ("discounted".to_string(), MType::Logical),
            ("order_date".to_string(), MType::Date),
        ]
    );
}

#[test]
fn typeless_sidecar_expression_parses_with_no_columns() {
    let typeless = "let\n    Source = Csv.Document(File.Contents(\"x.csv\")),\n    PromotedHeaders = Table.PromoteHeaders(Source)\nin\n    PromotedHeaders";
    let expression = parse_m_expression(typeless).unwrap();
    assert_eq!(expression.csv_path, "x.csv");
    assert!(expression.columns.is_empty());
}

#[test]
fn m_quoted_paths_resolve_escaped_quotes() {
    let escaped =
        "let\n    Source = Csv.Document(File.Contents(\"C:\\wei\"\"rd.csv\"))\nin\n    Source";
    assert_eq!(
        parse_m_expression(escaped).unwrap().csv_path,
        "C:\\wei\"rd.csv"
    );
}

#[test]
fn m_expression_without_source_is_rejected() {
    assert!(matches!(
        parse_m_expression("let\n    X = 1\nin\n    X"),
        Err(BoundaryError::MissingCsvSource)
    ));
}

#[test]
fn typed_normalization_is_byte_stable_with_the_contract() {
    let mut reader = fixture_reader();
    let mut normalized: Vec<u8> = Vec::new();
    let report = normalize_csv_typed(&mut reader, &fixture_schema(), &mut normalized).unwrap();
    assert_eq!(report.row_count, 6);
    assert_eq!(String::from_utf8(normalized).unwrap(), EXPECTED_NORMALIZED);
    assert_eq!(report.fnv1a64, fnv1a64(EXPECTED_NORMALIZED.as_bytes()));
}

#[test]
fn unicode_quoting_and_null_ambiguity_survive_the_boundary() {
    let mut reader = fixture_reader();
    let mut normalized: Vec<u8> = Vec::new();
    normalize_csv_typed(&mut reader, &fixture_schema(), &mut normalized).unwrap();
    let text = String::from_utf8(normalized).unwrap();
    for fragment in [
        "España",
        "東京・大阪",
        "Ελλάδα, 🙂🚀",
        "line\nbreak",
        "say \"hi\"",
    ] {
        assert!(text.contains(fragment), "missing {fragment:?}");
    }
    let row4 = text
        .lines()
        .find(|line| line.starts_with("4\u{1f}"))
        .unwrap();
    assert!(row4.contains("\u{0}"));
    assert!(row4.contains("\u{1f}\u{1f}"));
}

#[test]
fn fnv1a64_matches_known_vectors() {
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
}

#[test]
fn header_mismatch_is_a_boundary_violation() {
    let mut schema = fixture_schema();
    schema.columns[0].0 = "order_ident".to_string();
    let mut reader = fixture_reader();
    let err = normalize_csv_typed(&mut reader, &schema, std::io::sink()).unwrap_err();
    assert!(matches!(err, BoundaryError::HeaderMismatch { .. }));
}

#[test]
fn values_outside_the_contract_are_rejected() {
    let bad_bool = FIXTURE_CSV
        .replace("España", "West")
        .replace("True,2024-01-02", "TRUE,2024-01-02");
    let mut reader = csv::Reader::from_reader(bad_bool.as_bytes());
    let err = normalize_csv_typed(&mut reader, &fixture_schema(), std::io::sink()).unwrap_err();
    assert!(matches!(err, BoundaryError::BadBool { .. }));

    let bad_int = FIXTURE_CSV.replacen("1001,1,", "1001,1.0,", 1);
    let mut reader = csv::Reader::from_reader(bad_int.as_bytes());
    let err = normalize_csv_typed(&mut reader, &fixture_schema(), std::io::sink()).unwrap_err();
    assert!(matches!(err, BoundaryError::BadInt { .. }));

    let bad_date = FIXTURE_CSV.replace("2024-01-02", "2024-1-2");
    let mut reader = csv::Reader::from_reader(bad_date.as_bytes());
    let err = normalize_csv_typed(&mut reader, &fixture_schema(), std::io::sink()).unwrap_err();
    assert!(matches!(err, BoundaryError::BadDate { .. }));
}

#[test]
fn consume_export_binds_m_source_to_the_csv_file() {
    let dir = temp_dir("e2e");
    let csv_path = dir.join("orders.csv");
    let m_path = dir.join("orders.m");
    std::fs::write(&csv_path, FIXTURE_CSV).unwrap();
    std::fs::write(&m_path, FIXTURE_M).unwrap();

    let (expression, report) = consume_export(&csv_path, &m_path, None).unwrap();
    assert_eq!(expression.csv_path, r"C:\sidecar\orders.csv");
    assert_eq!(report.row_count, 6);
    assert_eq!(report.fnv1a64, fnv1a64(EXPECTED_NORMALIZED.as_bytes()));

    let emitted = dir.join("normalized.txt");
    let (_, emitted_report) = consume_export(&csv_path, &m_path, Some(&emitted)).unwrap();
    assert_eq!(
        std::fs::read(&emitted).unwrap(),
        EXPECTED_NORMALIZED.as_bytes()
    );
    assert_eq!(emitted_report.row_count, 6);

    let other_m = dir.join("other.m");
    std::fs::write(
        &other_m,
        FIXTURE_M.replace(r"C:\sidecar\orders.csv", r"C:\sidecar\other.csv"),
    )
    .unwrap();
    let err = consume_export(&csv_path, &other_m, None).unwrap_err();
    assert!(matches!(err, BoundaryError::CsvPathMismatch { .. }));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn buffered_emit_matches_in_memory_stream() {
    let dir = temp_dir("buf");
    let csv_path = dir.join("orders.csv");
    let m_path = dir.join("orders.m");
    std::fs::write(&csv_path, FIXTURE_CSV).unwrap();
    std::fs::write(&m_path, FIXTURE_M).unwrap();
    let mut reader = fixture_reader();
    let mut writer = BufWriter::new(Vec::new());
    let direct = normalize_csv_typed(&mut reader, &fixture_schema(), &mut writer).unwrap();
    let (_, from_disk) = consume_export(&csv_path, &m_path, None).unwrap();
    assert_eq!(direct, from_disk);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_or_empty_column_names_cannot_silently_lose_cells() {
    for names in [["same", "same"], ["", "value"]] {
        let schema = Schema::from_pairs(
            names
                .iter()
                .map(|name| (name.to_string(), MType::Text))
                .collect(),
        );
        let input = format!("{},{}\nfirst,second\n", names[0], names[1]);
        let mut reader = csv::Reader::from_reader(input.as_bytes());
        let mut out = Vec::new();
        assert!(normalize_csv_typed(&mut reader, &schema, &mut out).is_err());
        assert!(out.is_empty());
    }
}

#[test]
fn flexible_csv_readers_still_reject_extra_cells() {
    let schema = Schema::from_pairs(vec![("value".into(), MType::Text)]);
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(b"value\nfirst,second\n".as_slice());
    assert!(normalize_csv_typed(&mut reader, &schema, std::io::sink()).is_err());
}

#[test]
fn validation_precedes_ordered_cell_conversion() {
    let schema = Schema::from_pairs(vec![
        ("z".into(), MType::Int64),
        ("a".into(), MType::Logical),
    ]);
    for (input, flexible, expected) in [
        ("a,z\ninvalid,invalid\n", false, "header"),
        ("z,a\ninvalid\n", false, "csv"),
        ("z,a\ninvalid\n", true, "arity"),
        ("z,a\ninvalid,invalid,extra\n", true, "arity"),
        ("z,a\ninvalid,invalid\n", false, "int"),
        ("z,a\n1,invalid\n", false, "bool"),
    ] {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(flexible)
            .from_reader(input.as_bytes());
        let mut out = Vec::new();
        let error = normalize_csv_typed(&mut reader, &schema, &mut out).unwrap_err();
        match expected {
            "header" => assert!(matches!(error, BoundaryError::HeaderMismatch { .. })),
            "csv" => assert!(matches!(error, BoundaryError::Csv(_))),
            "arity" => assert!(matches!(error, BoundaryError::InvalidRecordLength { .. })),
            "int" => assert!(matches!(error, BoundaryError::BadInt { column, value }
                if column == "z" && value == "invalid")),
            "bool" => assert!(matches!(error, BoundaryError::BadBool { column, value }
                if column == "a" && value == "invalid")),
            _ => unreachable!(),
        }
        assert!(out.is_empty());
    }
}

#[test]
fn ordered_cells_keep_nulls_float_bits_and_datetime_bytes() {
    let schema = Schema::from_pairs(vec![
        ("z".into(), MType::Text),
        ("a".into(), MType::Number),
        ("timestamp".into(), MType::Datetime),
        ("integer".into(), MType::Int64),
        ("date".into(), MType::Date),
        ("logical".into(), MType::Logical),
    ]);
    let input = "z,a,timestamp,integer,date,logical\r\n\"é,東京\",-0.0,2024-02-29T12:34:56,+00042,2024-02-29,False\r\n,,,,,\r\n";
    let expected = "0\x1fé,東京\x1f8000000000000000\x1f2024-02-29T12:34:56\x1f42\x1f2024-02-29\x1ffalse\n1\x1f\x1f\0\x1f\0\x1f\0\x1f\0\x1f\0\n";
    let mut reader = csv::Reader::from_reader(input.as_bytes());
    let mut out = Vec::new();
    let report = normalize_csv_typed(&mut reader, &schema, &mut out).unwrap();
    assert_eq!(out, expected.as_bytes());
    assert_eq!(report.row_count, 2);
    assert_eq!(report.fnv1a64, fnv1a64(expected.as_bytes()));
}

#[test]
fn malformed_m_delimiters_are_rejected() {
    for malformed in [
        FIXTURE_M.replace("orders.csv\")", "orders.csv\""),
        FIXTURE_M.replace("Int64.Type}, {\"quantity\"", "Int64.Type} {\"quantity\""),
        FIXTURE_M.replace("type date}},", "type date},},"),
        FIXTURE_M.replace("type date}}, \"en-US\")", "type date}}, \"en-US\""),
    ] {
        assert!(
            parse_m_expression(&malformed).is_err(),
            "accepted {malformed}"
        );
    }
}

#[test]
fn m_call_names_inside_literal_paths_do_not_replace_the_schema() {
    let input = FIXTURE_M.replace(
        r"C:\sidecar\orders.csv",
        r"C:\Table.TransformColumnTypes({\orders.csv",
    );
    assert_eq!(
        parse_m_expression(&input).unwrap().columns,
        fixture_schema().columns
    );
}

#[test]
fn failed_emit_preserves_previous_output_and_inputs() {
    let dir = temp_dir("failed-emit");
    let csv_path = dir.join("orders.csv");
    let m_path = dir.join("orders.m");
    let output = dir.join("normalized.txt");
    let bad_csv = FIXTURE_CSV.replace("1006,0,", "1006,not-int,");
    std::fs::write(&csv_path, &bad_csv).unwrap();
    std::fs::write(&m_path, FIXTURE_M).unwrap();
    std::fs::write(&output, "previous validated result").unwrap();
    assert!(consume_export(&csv_path, &m_path, Some(&output)).is_err());
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "previous validated result"
    );
    assert!(consume_export(&csv_path, &m_path, Some(&csv_path)).is_err());
    assert_eq!(std::fs::read_to_string(&csv_path).unwrap(), bad_csv);
    assert!(consume_export(&csv_path, &m_path, Some(&m_path)).is_err());
    assert_eq!(std::fs::read_to_string(&m_path).unwrap(), FIXTURE_M);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    std::fs::write(&csv_path, FIXTURE_CSV).unwrap();
    assert!(matches!(
        consume_export(&csv_path, &m_path, Some(&csv_path)),
        Err(BoundaryError::OutputIsInput(_))
    ));
    assert!(matches!(
        consume_export(&csv_path, &m_path, Some(&m_path)),
        Err(BoundaryError::OutputIsInput(_))
    ));
    consume_export(&csv_path, &m_path, Some(&output)).unwrap();
    assert_eq!(
        std::fs::read(&output).unwrap(),
        EXPECTED_NORMALIZED.as_bytes()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn int64_extremes_and_multiline_empty_records_keep_exact_bytes() {
    let schema = Schema::from_pairs(vec![
        ("integer".into(), MType::Int64),
        ("text".into(), MType::Text),
    ]);
    let input = "integer,text\r\n9007199254740993,\"line\r\nbreak\"\r\n9223372036854775807,\"\"\r\n-9223372036854775808,end\r\n";
    let expected = "0\u{1f}9007199254740993\u{1f}line\r\nbreak\n1\u{1f}9223372036854775807\u{1f}\n2\u{1f}-9223372036854775808\u{1f}end\n";
    let mut reader = csv::Reader::from_reader(input.as_bytes());
    let mut out = Vec::new();
    let report = normalize_csv_typed(&mut reader, &schema, &mut out).unwrap();
    assert_eq!(report.row_count, 3);
    assert_eq!(out, expected.as_bytes());
    assert_eq!(report.fnv1a64, fnv1a64(&out));
    let schema = Schema::from_pairs(vec![("text".into(), MType::Text)]);
    let mut reader = csv::Reader::from_reader(b"text\r\n\"\"\r\n".as_slice());
    let mut out = Vec::new();
    assert_eq!(
        normalize_csv_typed(&mut reader, &schema, &mut out)
            .unwrap()
            .row_count,
        1
    );
    assert_eq!(out, b"0\x1f\n");
}
